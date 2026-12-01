"""
Budget limiter middleware for cost enforcement.

Middleware that enforces cost budgets and stops agent execution
when budgets are exceeded.
"""

import contextlib
import contextvars
import functools
import logging
from collections.abc import AsyncIterator, Awaitable, Callable
from typing import Any

from ..interfaces import METADATA_KEY_GEN_AI_SYSTEM, Agent, Message, usage_from_message
from .tracker import CostTracker

logger = logging.getLogger(__name__)

# How to price a response from a model with no known price.
UNKNOWN_MODEL_ERROR = "error"
"""Record at the highest known rates, then raise UnknownModelError. Default under a hard cap."""
UNKNOWN_MODEL_DEFAULT_PRICE = "default_price"
"""Record at the "default" rates and log a warning (the only behaviour before 0.92.5)."""
UNKNOWN_MODEL_MAX_KNOWN_PRICE = "max_known_price"
"""Record at the highest known rates and log a warning."""

_POLICIES = (UNKNOWN_MODEL_ERROR, UNKNOWN_MODEL_DEFAULT_PRICE, UNKNOWN_MODEL_MAX_KNOWN_PRICE)

# The BudgetLimiter wrappings the current call is already inside. A call that
# re-enters the same wrapped agent (process -> process_with, or a stream that
# calls process) passes through, so it is checked and recorded once (#1150).
_ACTIVE_WRAPPINGS: contextvars.ContextVar[frozenset[object]] = contextvars.ContextVar(
    "agenkit_budget_active_wrappings", default=frozenset()
)


class BudgetExceededError(Exception):
    """Raised when budget is exceeded."""

    pass


class UnknownModelError(Exception):
    """
    A response came from a model with no known price under ``unknown_model_policy="error"``.

    The call's usage has already been recorded at the highest known rates
    (``ModelPricing.max_rates()``), so the budget stays conservative. Price the
    model with ``tracker.model_pricing.set_rates(...)`` to clear the error.
    """

    def __init__(self, model: str):
        self.model = model
        super().__init__(
            f"budget: no price for model {model!r}; set one with "
            "tracker.model_pricing.set_rates() or choose another unknown_model_policy "
            "(its usage was recorded at the highest known rates)"
        )


async def _record_response_cost(
    tracker: CostTracker, policy: str, session_id: str, agent_name: str, response: Message
) -> None:
    """
    Record the cost of a response's token usage.

    Usage is read through :func:`agenkit.interfaces.usage_from_message`, which
    accepts both key conventions (``prompt_tokens``/``completion_tokens`` and
    ``input_tokens``/``output_tokens``). Before 0.92.5 only
    ``prompt_tokens``/``completion_tokens`` were read, so native Anthropic
    responses recorded $0 (#1131). Prompt-cache reads and writes are priced
    too.

    Raises:
        UnknownModelError: after recording, when ``policy`` is ``"error"`` and
            the model has no known price.
    """
    usage, ok = usage_from_message(response)
    if not ok:
        logger.debug("No usage metadata in response, skipping cost recording")
        return

    model = response.metadata.get("model") or "unknown"
    metadata = {"message_id": response.metadata.get("message_id"), "model": model}
    system = response.metadata.get(METADATA_KEY_GEN_AI_SYSTEM)

    pricing = tracker.model_pricing
    # A local model (Ollama, #1148) is free: $0 and never UnknownModelError.
    rates = pricing.rates(model, system=system if isinstance(system, str) else None)
    known = rates is not None
    if rates is None:
        metadata["unknown_model_policy"] = policy
        if policy == UNKNOWN_MODEL_DEFAULT_PRICE:
            rates = pricing.default_rates()
        else:
            rates = pricing.max_rates()
        if policy != UNKNOWN_MODEL_ERROR:
            logger.warning(f"Unknown model '{model}', recording cost with {policy} pricing")

    await tracker._record_usage_at(session_id, agent_name, model, usage, rates, metadata)
    if not known and policy == UNKNOWN_MODEL_ERROR:
        raise UnknownModelError(model)


class BudgetLimiter:
    """
    Middleware that enforces cost budgets.

    Stops agent execution when budget exceeded. Supports per-session,
    per-agent, and global budgets.

    Actions on budget exceeded:
    - "error": Raise BudgetExceededError
    - "warning": Log warning and continue
    - "switch_model": Switch to cheaper model (requires model_switcher)

    Example:
        >>> tracker = CostTracker()
        >>> limiter = BudgetLimiter(
        ...     tracker,
        ...     session_budget=10.00,  # $10 per session
        ...     action="error"
        ... )
        >>> wrapped_agent = limiter(my_agent)
        >>> # Agent will raise BudgetExceededError if session exceeds $10
    """

    def __init__(
        self,
        tracker: CostTracker,
        session_budget: float | None = None,  # $ per session
        agent_budget: float | None = None,  # $ per agent
        global_budget: float | None = None,  # $ global
        action: str = "error",  # "error", "warning", "switch_model"
        model_switcher: Callable[[str], str] | None = None,  # For switch_model action
        agent_name: str | None = None,  # Override agent name for tracking
        unknown_model_policy: str | None = None,  # "error", "default_price", "max_known_price"
    ):
        """
        Initialize budget limiter.

        Args:
            tracker: CostTracker instance
            session_budget: Max $ per session (None = unlimited)
            agent_budget: Max $ per agent (None = unlimited)
            global_budget: Max $ globally (None = unlimited)
            action: Action when budget exceeded ("error", "warning", "switch_model")
            model_switcher: Function to switch models (str -> str) for switch_model action
            agent_name: Override agent name for tracking (defaults to agent.name if available)
            unknown_model_policy: How to price a response from a model with no
                known price: "error" (record at the highest known rates, then
                raise UnknownModelError), "default_price" or "max_known_price".
                None means "error" when action is "error" (a hard cap must not
                silently price a model at near zero) and "default_price"
                otherwise.
        """
        self.tracker = tracker
        self.session_budget = session_budget
        self.agent_budget = agent_budget
        self.global_budget = global_budget
        self.action = action
        self.model_switcher = model_switcher
        self.agent_name_override = agent_name

        if action not in ("error", "warning", "switch_model"):
            raise ValueError(f"action must be 'error', 'warning', or 'switch_model', got: {action}")

        if action == "switch_model" and model_switcher is None:
            raise ValueError("model_switcher required when action='switch_model'")

        if unknown_model_policy is None:
            unknown_model_policy = (
                UNKNOWN_MODEL_ERROR if action == "error" else UNKNOWN_MODEL_DEFAULT_PRICE
            )
        if unknown_model_policy not in _POLICIES:
            raise ValueError(
                "unknown_model_policy must be 'error', 'default_price' or "
                f"'max_known_price', got: {unknown_model_policy}"
            )
        self.unknown_model_policy = unknown_model_policy

    def __call__(self, agent: Agent) -> Agent:
        """
        Wrap agent with budget enforcement.

        Wraps ``process``, and ``process_with`` and ``stream`` when the agent
        has them (#1150). A call is checked against the budgets before it runs
        and its cost recorded once after. A stream is checked before its first
        chunk and recorded once when it ends, from the last chunk that carries
        usage metadata, including when it fails or is closed midway. A call
        that re-enters the same wrapped agent, such as a ``process`` that
        delegates to ``process_with``, is checked and recorded only once.

        Args:
            agent: Agent to wrap

        Returns:
            Wrapped agent with budget enforcement
        """
        # Get agent name
        agent_name = self.agent_name_override or getattr(agent, "name", "unknown")
        # Marks calls already inside this wrapping (see _ACTIVE_WRAPPINGS).
        wrapping = object()

        # Wrap process method
        original_process = agent.process

        @functools.wraps(original_process)
        async def wrapped_process(message: Message) -> Message:
            return await self._enforce(
                wrapping, agent_name, message, lambda: original_process(message)
            )

        # Replace process method
        agent.process = wrapped_process

        original_process_with = getattr(agent, "process_with", None)
        if original_process_with is not None:

            @functools.wraps(original_process_with)
            async def wrapped_process_with(message: Message, *args: Any, **kwargs: Any) -> Message:
                return await self._enforce(
                    wrapping,
                    agent_name,
                    message,
                    lambda: original_process_with(message, *args, **kwargs),
                )

            agent.process_with = wrapped_process_with  # type: ignore[method-assign]

        original_stream = getattr(agent, "stream", None)
        if original_stream is not None:
            # A plain function returning the generator, so closing the stream
            # the caller holds closes the enforcing generator itself.
            @functools.wraps(original_stream)
            def wrapped_stream(
                message: Message, *args: Any, **kwargs: Any
            ) -> AsyncIterator[Message]:
                return self._enforce_stream(
                    wrapping,
                    agent_name,
                    message,
                    lambda: original_stream(message, *args, **kwargs),
                )

            agent.stream = wrapped_stream  # type: ignore[method-assign]

        return agent

    async def _enforce(
        self,
        wrapping: object,
        agent_name: str,
        message: Message,
        call: Callable[[], Awaitable[Message]],
    ) -> Message:
        """Check budgets, run one call, record its cost."""
        active = _ACTIVE_WRAPPINGS.get()
        if wrapping in active:
            return await call()

        session_id = message.metadata.get("session_id", "default")
        await self._check_budgets(session_id, agent_name)
        token = _ACTIVE_WRAPPINGS.set(active | {wrapping})
        try:
            response = await call()
        finally:
            _ACTIVE_WRAPPINGS.reset(token)
        await self._record_cost(session_id, agent_name, response)
        return response

    async def _enforce_stream(
        self,
        wrapping: object,
        agent_name: str,
        message: Message,
        open_stream: Callable[[], AsyncIterator[Message]],
    ) -> AsyncIterator[Message]:
        """
        Check budgets before the first chunk; record usage once, when the stream ends.

        Providers report a stream's usage once on its final chunk, or
        cumulatively on each chunk, so the last chunk with usage metadata
        holds the total. A stream with no usage metadata records nothing, as
        ``process`` does for a response without usage.
        """
        # A stream re-entered from inside this wrapping passes straight through.
        enforce = wrapping not in _ACTIVE_WRAPPINGS.get()
        session_id = message.metadata.get("session_id", "default")
        if enforce:
            await self._check_budgets(session_id, agent_name)
        stream = aiter(open_stream())
        last_usage: Message | None = None
        try:
            while True:
                # Mark this wrapping only while the inner stream runs: an async
                # generator shares its caller's context, so a mark left set
                # across a yield would exempt the caller's own later calls.
                token = _ACTIVE_WRAPPINGS.set(_ACTIVE_WRAPPINGS.get() | {wrapping})
                try:
                    chunk = await anext(stream)
                except StopAsyncIteration:
                    break
                finally:
                    _ACTIVE_WRAPPINGS.reset(token)
                if enforce and usage_from_message(chunk)[1]:
                    last_usage = chunk
                yield chunk
        except BaseException:
            # Failed, cancelled or closed midway: record the usage seen so far,
            # without letting UnknownModelError replace the original exception.
            if last_usage is not None:
                with contextlib.suppress(UnknownModelError):
                    await self._record_cost(session_id, agent_name, last_usage)
            raise
        finally:
            aclose = getattr(stream, "aclose", None)
            if aclose is not None:
                await aclose()

        if last_usage is not None:
            await self._record_cost(session_id, agent_name, last_usage)

    async def _check_budgets(self, session_id: str, agent_name: str) -> None:
        """Check all budgets before processing."""

        # Check session budget
        if self.session_budget is not None:
            current_cost = await self.tracker.get_session_cost(session_id)
            if current_cost >= self.session_budget:
                await self._handle_budget_exceeded(
                    f"Session budget ${self.session_budget:.2f} exceeded (current: ${current_cost:.2f})",
                    session_id=session_id,
                )

        # Check agent budget
        if self.agent_budget is not None:
            current_cost = await self.tracker.get_agent_cost(agent_name)
            if current_cost >= self.agent_budget:
                await self._handle_budget_exceeded(
                    f"Agent '{agent_name}' budget ${self.agent_budget:.2f} exceeded (current: ${current_cost:.2f})",
                    agent_name=agent_name,
                )

        # Check global budget
        if self.global_budget is not None:
            current_cost = await self.tracker.get_global_cost()
            if current_cost >= self.global_budget:
                await self._handle_budget_exceeded(
                    f"Global budget ${self.global_budget:.2f} exceeded (current: ${current_cost:.2f})"
                )

    async def _handle_budget_exceeded(
        self, message: str, session_id: str | None = None, agent_name: str | None = None
    ) -> None:
        """Handle budget exceeded based on action."""

        if self.action == "error":
            raise BudgetExceededError(message)

        elif self.action == "warning":
            logger.warning(f"Budget exceeded: {message}")

        elif self.action == "switch_model":
            # Model switching handled by optimizer, just log
            logger.info(f"Budget threshold reached: {message}")

    async def _record_cost(self, session_id: str, agent_name: str, response: Message) -> None:
        """Record cost from response metadata (see _record_response_cost)."""
        await _record_response_cost(
            self.tracker, self.unknown_model_policy, session_id, agent_name, response
        )

    async def get_remaining_budget(
        self, session_id: str | None = None, agent_name: str | None = None
    ) -> dict[str, float | None]:
        """
        Get remaining budget(s).

        Args:
            session_id: Session identifier for session budget
            agent_name: Agent name for agent budget

        Returns:
            Dict with remaining budgets (None = unlimited)

        Example:
            >>> limiter = BudgetLimiter(tracker, session_budget=10.0)
            >>> remaining = await limiter.get_remaining_budget("session-1")
            >>> print(remaining)
            {"session": 8.50, "agent": None, "global": None}
        """
        remaining = {"session": None, "agent": None, "global": None}

        # Session budget
        if self.session_budget is not None and session_id:
            current = await self.tracker.get_session_cost(session_id)
            remaining["session"] = max(0.0, self.session_budget - current)

        # Agent budget
        if self.agent_budget is not None and agent_name:
            current = await self.tracker.get_agent_cost(agent_name)
            remaining["agent"] = max(0.0, self.agent_budget - current)

        # Global budget
        if self.global_budget is not None:
            current = await self.tracker.get_global_cost()
            remaining["global"] = max(0.0, self.global_budget - current)

        return remaining


class BudgetWarning:
    """
    Budget warning middleware (logs warnings at thresholds).

    Similar to BudgetLimiter but only warns at specified thresholds
    instead of stopping execution.

    Example:
        >>> warning = BudgetWarning(
        ...     tracker,
        ...     session_budget=10.00,
        ...     warning_thresholds=[0.5, 0.75, 0.9]  # Warn at 50%, 75%, 90%
        ... )
    """

    def __init__(
        self,
        tracker: CostTracker,
        session_budget: float | None = None,
        agent_budget: float | None = None,
        global_budget: float | None = None,
        warning_thresholds: list[float] | None = None,  # [0.5, 0.75, 0.9]
        agent_name: str | None = None,
        unknown_model_policy: str = UNKNOWN_MODEL_DEFAULT_PRICE,
    ):
        """
        Initialize budget warning middleware.

        ``unknown_model_policy`` is "default_price" or "max_known_price";
        "error" is not accepted because BudgetWarning never fails a call.
        """
        if unknown_model_policy not in (UNKNOWN_MODEL_DEFAULT_PRICE, UNKNOWN_MODEL_MAX_KNOWN_PRICE):
            raise ValueError(
                "BudgetWarning unknown_model_policy must be 'default_price' or "
                f"'max_known_price', got: {unknown_model_policy}"
            )
        self.unknown_model_policy = unknown_model_policy
        self.tracker = tracker
        self.session_budget = session_budget
        self.agent_budget = agent_budget
        self.global_budget = global_budget
        self.warning_thresholds = warning_thresholds or [0.5, 0.75, 0.9]
        self.agent_name_override = agent_name

        # Track which thresholds have been triggered
        self._session_warnings: dict[str, set[float]] = {}
        self._agent_warnings: dict[str, set[float]] = {}
        self._global_warnings: set[float] = set()

    def __call__(self, agent: Agent) -> Agent:
        """Wrap agent with budget warnings."""
        agent_name = self.agent_name_override or getattr(agent, "name", "unknown")
        original_process = agent.process

        @functools.wraps(original_process)
        async def wrapped_process(message: Message) -> Message:
            session_id = message.metadata.get("session_id", "default")

            # Check and log warnings
            await self._check_warnings(session_id, agent_name)

            # Process
            response = await original_process(message)

            # Record cost
            await _record_response_cost(
                self.tracker, self.unknown_model_policy, session_id, agent_name, response
            )

            return response

        agent.process = wrapped_process
        return agent

    async def _check_warnings(self, session_id: str, agent_name: str) -> None:
        """Check and log budget warnings."""

        # Session warnings
        if self.session_budget is not None:
            current = await self.tracker.get_session_cost(session_id)
            usage_pct = current / self.session_budget

            if session_id not in self._session_warnings:
                self._session_warnings[session_id] = set()

            for threshold in self.warning_thresholds:
                if usage_pct >= threshold and threshold not in self._session_warnings[session_id]:
                    logger.warning(
                        f"Session {session_id} at {usage_pct * 100:.0f}% of budget "
                        f"(${current:.2f} / ${self.session_budget:.2f})"
                    )
                    self._session_warnings[session_id].add(threshold)

        # Agent warnings
        if self.agent_budget is not None:
            current = await self.tracker.get_agent_cost(agent_name)
            usage_pct = current / self.agent_budget

            if agent_name not in self._agent_warnings:
                self._agent_warnings[agent_name] = set()

            for threshold in self.warning_thresholds:
                if usage_pct >= threshold and threshold not in self._agent_warnings[agent_name]:
                    logger.warning(
                        f"Agent {agent_name} at {usage_pct * 100:.0f}% of budget "
                        f"(${current:.2f} / ${self.agent_budget:.2f})"
                    )
                    self._agent_warnings[agent_name].add(threshold)

        # Global warnings
        if self.global_budget is not None:
            current = await self.tracker.get_global_cost()
            usage_pct = current / self.global_budget

            for threshold in self.warning_thresholds:
                if usage_pct >= threshold and threshold not in self._global_warnings:
                    logger.warning(
                        f"Global cost at {usage_pct * 100:.0f}% of budget "
                        f"(${current:.2f} / ${self.global_budget:.2f})"
                    )
                    self._global_warnings.add(threshold)
