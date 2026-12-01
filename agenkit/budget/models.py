"""
Model pricing data for LLM cost tracking.

Rates are per 1 million tokens. Claude prices are Anthropic's first-party list
prices as published on 2026-11-30
(https://platform.claude.com/docs/en/about-claude/pricing).
"""

import logging
import re
from dataclasses import dataclass
from typing import ClassVar

from ..interfaces import Usage

logger = logging.getLogger(__name__)

# Trailing snapshot date (claude-sonnet-4-20250514) and Bedrock model version
# (-v1:0, -v2).
_DATE_SUFFIX = re.compile(r"-\d{8}$")
_VERSION_SUFFIX = re.compile(r"-v\d+(:\d+)?$")
# Trailing OpenAI snapshot date: gpt-4o-2024-08-06.
_ISO_DATE_SUFFIX = re.compile(r"-\d{4}-\d{2}-\d{2}$")


def normalize_model_id(model_id: str) -> str:
    """
    Reduce a provider-specific model ID to the base model name used as a pricing key.

    Strips, in order: an ARN prefix (keeping the part after the last ``/``), a
    Vertex ``@version`` suffix, anything up to and including a Bedrock
    ``anthropic.`` provider prefix (which also removes geo prefixes such as
    ``us.``, ``eu.``, ``apac.`` and ``global.``), a Bedrock version suffix such
    as ``-v1:0``, and a trailing snapshot date, either 8 digits
    (``claude-sonnet-4-20250514``) or OpenAI's ``YYYY-MM-DD``
    (``gpt-4o-2024-08-06``). Mirrors Go's
    ``budget.NormalizeModelID``.

    Example:
        >>> normalize_model_id("us.anthropic.claude-sonnet-5")
        'claude-sonnet-5'
        >>> normalize_model_id("anthropic.claude-sonnet-4-5-20250929-v1:0")
        'claude-sonnet-4-5'
    """
    model_id = model_id.strip()
    if model_id.startswith("arn:") and "/" in model_id:
        model_id = model_id.rsplit("/", 1)[1]
    model_id = model_id.split("@", 1)[0]
    marker = model_id.find("anthropic.")
    if marker >= 0:
        model_id = model_id[marker + len("anthropic.") :]
    model_id = _VERSION_SUFFIX.sub("", model_id)
    model_id = _DATE_SUFFIX.sub("", model_id)
    return _ISO_DATE_SUFFIX.sub("", model_id)


@dataclass(frozen=True)
class ModelRates:
    """
    Price of one model, in dollars per 1 million tokens.

    ``cache_read`` and ``cache_write`` price prompt-cache hits and 5-minute
    cache writes (Anthropic, including Anthropic models on Bedrock). One-hour
    cache writes cost more (2x input) and cannot be told apart in reported
    usage, so they are priced as 5-minute writes. ``long_context``, when set,
    replaces all rates for a request whose prompt (input + cache read + cache
    write tokens) exceeds ``long_context_threshold``.
    """

    input: float
    output: float
    cache_read: float
    cache_write: float
    long_context_threshold: int = 0
    long_context: "ModelRates | None" = None

    @classmethod
    def derived(cls, input_price: float, output_price: float) -> "ModelRates":
        """Rates with cache prices derived from input: 0.1x reads, 1.25x writes."""
        return cls(input_price, output_price, input_price * 0.1, input_price * 1.25)


_FREE_RATES = ModelRates(0.0, 0.0, 0.0, 0.0)


@dataclass(frozen=True)
class UsageCost:
    """Per-category cost of one request."""

    input: float = 0.0
    output: float = 0.0
    cache_read: float = 0.0
    cache_write: float = 0.0

    @property
    def total(self) -> float:
        return self.input + self.output + self.cache_read + self.cache_write


def cost_of(rates: ModelRates, usage: Usage) -> UsageCost:
    """
    Price one request's usage.

    Prompt tokens are taken to exclude cache tokens, as Anthropic and Bedrock
    report them.
    """
    prompt = usage.prompt_tokens + usage.cache_read_tokens + usage.cache_creation_tokens
    if rates.long_context is not None and 0 < rates.long_context_threshold < prompt:
        rates = rates.long_context

    def per(tokens: int, price: float) -> float:
        return tokens / 1_000_000 * price

    return UsageCost(
        input=per(usage.prompt_tokens, rates.input),
        output=per(usage.completion_tokens, rates.output),
        cache_read=per(usage.cache_read_tokens, rates.cache_read),
        cache_write=per(usage.cache_creation_tokens, rates.cache_write),
    )


class ModelPricing:
    """
    Pricing data for LLM models.

    All prices are per 1 million tokens. Model IDs are matched exactly first,
    then after :func:`normalize_model_id`, so Bedrock inference-profile IDs
    such as ``us.anthropic.claude-sonnet-5`` and dated IDs such as
    ``claude-sonnet-4-20250514`` resolve to their base model. Bedrock and other
    cloud platforms set their own prices (regional Bedrock endpoints for Claude
    4.5 and later cost about 10% more than global ones); use :meth:`set_rates`
    with the exact ID you call when the list price is not what you pay.
    Local models (``FREE_SYSTEMS``, ``FREE_MODEL_PREFIXES``) cost $0.

    Example:
        >>> pricing = ModelPricing()
        >>> cost = pricing.calculate("claude-sonnet-4", 10000, "input")
        >>> print(f"Cost: ${cost:.4f}")
        Cost: $0.0300
    """

    # Pricing data (per 1M tokens)
    PRICING = {
        # OpenAI
        "gpt-6-luna": {"input": 0.10, "output": 0.50},  # derived cache read 0.01 is the list rate
        "gpt-4o": {"input": 2.50, "output": 10.00},
        "gpt-4-turbo": {"input": 10.00, "output": 30.00},
        "gpt-3.5-turbo": {"input": 0.50, "output": 1.50},
        "o3": {"input": 5.00, "output": 15.00},
        "o3-mini": {"input": 1.00, "output": 3.00},
        # Anthropic (cache rates in CACHE_PRICING)
        "claude-fable-5-2": {"input": 8.00, "output": 40.00},
        "claude-mythos-5-2": {"input": 8.00, "output": 40.00},
        "claude-fable-5-1": {"input": 10.00, "output": 50.00},
        "claude-mythos-5-1": {"input": 10.00, "output": 50.00},
        "claude-fable-5": {"input": 10.00, "output": 50.00},
        "claude-mythos-5": {"input": 10.00, "output": 50.00},
        "claude-opus-5-5": {"input": 4.00, "output": 20.00},
        "claude-opus-5": {"input": 5.00, "output": 25.00},
        "claude-opus-4-8": {"input": 5.00, "output": 25.00},
        "claude-opus-4-7": {"input": 5.00, "output": 25.00},
        "claude-opus-4-6": {"input": 5.00, "output": 25.00},
        "claude-opus-4-5": {"input": 5.00, "output": 25.00},
        "claude-opus-4-1": {"input": 15.00, "output": 75.00},
        "claude-opus-4": {"input": 15.00, "output": 75.00},
        "claude-opus-4-0": {"input": 15.00, "output": 75.00},
        "claude-sonnet-5-5": {"input": 2.00, "output": 10.00},
        "claude-sonnet-5": {"input": 2.00, "output": 10.00},
        "claude-sonnet-4-6": {"input": 3.00, "output": 15.00},
        "claude-sonnet-4-5": {"input": 3.00, "output": 15.00},
        "claude-sonnet-4.5": {"input": 3.00, "output": 15.00},
        "claude-sonnet-4": {"input": 3.00, "output": 15.00},
        "claude-sonnet-4-0": {"input": 3.00, "output": 15.00},
        "claude-haiku-5-5": {"input": 0.10, "output": 0.50},
        "claude-haiku-4-5": {"input": 1.00, "output": 5.00},
        "claude-haiku-3": {"input": 0.25, "output": 1.25},
        # Google
        # Rate from 2027-01-01 (0.75/3.75 until then): higher, so a hard cap never under-counts.
        # The derived cache read, 0.15, is the list rate.
        "gemini-3.6-flash": {"input": 1.50, "output": 7.50},
        "gemini-2.0-flash-exp": {"input": 0.00, "output": 0.00},  # Free tier
        "gemini-pro": {"input": 0.50, "output": 1.50},
        # Generic fallback, used only for unknown models (see BudgetLimiter's
        # unknown_model_policy)
        "default": {"input": 0.01, "output": 0.01},
    }

    # Explicit cache prices: (5-minute cache write, cache read). Models absent
    # here derive them from input: 1.25x writes, 0.1x reads.
    CACHE_PRICING: dict[str, tuple[float, float]] = {
        "claude-fable-5-2": (10.00, 0.20),
        "claude-mythos-5-2": (10.00, 0.20),
        "claude-fable-5-1": (12.50, 0.25),
        "claude-mythos-5-1": (12.50, 0.25),
        "claude-fable-5": (12.50, 1.00),
        "claude-mythos-5": (12.50, 1.00),
        "claude-opus-5-5": (5.00, 0.20),
        "claude-sonnet-5-5": (2.50, 0.10),
        "claude-sonnet-5": (2.50, 0.20),
        "claude-haiku-5-5": (0.125, 0.01),
    }

    # Prompt-length tiers: model -> (threshold, rates above it). A request's
    # prompt length counts input, cache read and cache write tokens.
    LONG_CONTEXT_PRICING: dict[str, tuple[int, ModelRates]] = {
        "claude-haiku-5-5": (100_000, ModelRates(0.50, 2.50, 0.05, 0.625)),
    }

    # Local inference costs nothing (#1148). A response is free when its
    # provider (gen_ai_system metadata) is listed here, compared
    # case-insensitively, or its model ID has one of the LiteLLM routing
    # prefixes below. LiteLLM stamps its route prefix as the system, so an
    # ollama_chat/ route reports "ollama_chat". Rates the user set (set_rates,
    # update_pricing) take precedence over this; this takes precedence over
    # the built-in tables.
    FREE_SYSTEMS: frozenset[str] = frozenset({"ollama", "ollama_chat"})
    FREE_MODEL_PREFIXES: tuple[str, ...] = ("ollama/", "ollama_chat/")

    # PRICING keys added or changed by update_pricing().
    _USER_PRICED: ClassVar[set[str]] = set()

    def __init__(self) -> None:
        # Per-instance rates from set_rates(); checked before the shared tables.
        self._overrides: dict[str, ModelRates] = {}

    def _key(self, model: str) -> str | None:
        """Return the table key for model (exact, then normalized), or None."""
        if model != "default" and (model in self._overrides or model in self.PRICING):
            return model
        normalized = normalize_model_id(model)
        if normalized != "default" and (
            normalized in self._overrides or normalized in self.PRICING
        ):
            return normalized
        return None

    def _build_rates(self, key: str) -> ModelRates:
        if key in self._overrides:
            return self._overrides[key]
        base = self.PRICING[key]
        if key in self.CACHE_PRICING:
            write, read = self.CACHE_PRICING[key]
            rates = ModelRates(base["input"], base["output"], read, write)
        else:
            rates = ModelRates.derived(base["input"], base["output"])
        if key in self.LONG_CONTEXT_PRICING:
            threshold, long_rates = self.LONG_CONTEXT_PRICING[key]
            rates = ModelRates(
                rates.input,
                rates.output,
                rates.cache_read,
                rates.cache_write,
                long_context_threshold=threshold,
                long_context=long_rates,
            )
        return rates

    def is_free(self, model: str, system: str | None = None) -> bool:
        """
        Report whether a response costs nothing because it ran locally (#1148).

        Args:
            model: Model ID from the response.
            system: The response's provider, from its ``gen_ai_system``
                metadata (``agenkit.interfaces.METADATA_KEY_GEN_AI_SYSTEM``).

        Example:
            >>> ModelPricing().is_free("llama2", system="ollama")
            True
            >>> ModelPricing().is_free("ollama/llama2")
            True
        """
        if system is not None and system.strip().lower() in self.FREE_SYSTEMS:
            return True
        return model.strip().lower().startswith(self.FREE_MODEL_PREFIXES)

    def _user_rates(self, model: str) -> ModelRates | None:
        """Rates the user set for model with set_rates() or update_pricing(), or None."""
        for key in (model, normalize_model_id(model)):
            if key == "default":
                continue
            if key in self._overrides:
                return self._overrides[key]
            if key in self._USER_PRICED and key in self.PRICING:
                return self._build_rates(key)
        return None

    def rates(self, model: str, system: str | None = None) -> ModelRates | None:
        """
        Return full rates for a model, or None if it is unknown.

        Precedence: rates the user set (:meth:`set_rates`, then
        :meth:`update_pricing`), then zero rates for a free response (see
        :meth:`is_free`), then the built-in tables. Each is matched exactly
        first, then by :func:`normalize_model_id`.

        Args:
            model: Model ID.
            system: The response's provider, if known; see :meth:`is_free`.

        Example:
            >>> ModelPricing().rates("us.anthropic.claude-sonnet-5").input
            2.0
            >>> ModelPricing().rates("llama2", system="ollama").input
            0.0
        """
        user_rates = self._user_rates(model)
        if user_rates is not None:
            return user_rates
        if self.is_free(model, system):
            return _FREE_RATES
        key = self._key(model)
        return self._build_rates(key) if key is not None else None

    def default_rates(self) -> ModelRates:
        """Rates used for unknown models under the ``default_price`` policy."""
        base = self.PRICING["default"]
        return ModelRates(base["input"], base["output"], base["input"], base["input"])

    def max_rates(self) -> ModelRates:
        """
        Highest rate of any known model, per category, long-context tiers included.

        Used to price unknown models conservatively.
        """
        candidates: list[ModelRates] = []
        for key in {*self.PRICING, *self._overrides} - {"default"}:
            r = self._build_rates(key)
            candidates.append(r)
            if r.long_context is not None:
                candidates.append(r.long_context)
        return ModelRates(
            input=max(r.input for r in candidates),
            output=max(r.output for r in candidates),
            cache_read=max(r.cache_read for r in candidates),
            cache_write=max(r.cache_write for r in candidates),
        )

    def set_rates(
        self,
        model: str,
        input_price: float,
        output_price: float,
        cache_read: float | None = None,
        cache_write: float | None = None,
    ) -> None:
        """
        Set rates for a model ID on this instance, including cache prices.

        An exact ID takes precedence over normalized matching, so this is how to
        price a Bedrock inference profile, an application inference profile
        ARN, or any model not in the default table. Unset cache prices are
        derived from ``input_price``. Unlike the class-wide
        :meth:`update_pricing`, this affects only this instance (for example,
        one ``CostTracker``'s ``model_pricing``).

        Example:
            >>> tracker.model_pricing.set_rates("us.anthropic.claude-sonnet-5", 2.20, 11.00)
        """
        derived = ModelRates.derived(input_price, output_price)
        self._overrides[model] = ModelRates(
            input_price,
            output_price,
            derived.cache_read if cache_read is None else cache_read,
            derived.cache_write if cache_write is None else cache_write,
        )

    def calculate(
        self,
        model: str,
        tokens: int,
        direction: str,  # "input" or "output"
    ) -> float:
        """
        Calculate cost for tokens.

        Args:
            model: Model identifier (e.g., "claude-sonnet-4")
            tokens: Number of tokens
            direction: "input" or "output"

        Returns:
            Cost in dollars

        Example:
            >>> pricing = ModelPricing()
            >>> cost = pricing.calculate("claude-opus-4", 100000, "input")
            >>> print(f"${cost:.2f}")
            $1.50
        """
        if direction not in ("input", "output"):
            raise ValueError(f"direction must be 'input' or 'output', got: {direction}")

        rates = self.rates(model)
        if rates is None:
            logger.warning(f"Unknown model '{model}', using default pricing")
            rates = self.default_rates()

        price_per_million = rates.input if direction == "input" else rates.output
        return (tokens / 1_000_000) * price_per_million

    def get_model_pricing(self, model: str) -> dict | None:
        """
        Get pricing for specific model.

        Args:
            model: Model identifier

        Returns:
            Dict with "input" and "output" prices per 1M tokens, or None if the
            model is unknown. Use :meth:`rates` for cache and long-context
            prices.

        Example:
            >>> pricing = ModelPricing()
            >>> rates = pricing.get_model_pricing("claude-sonnet-4")
            >>> print(rates)
            {"input": 3.00, "output": 15.00}
        """
        rates = self.rates(model)
        if rates is None:
            return None
        return {"input": rates.input, "output": rates.output}

    def list_models(self) -> list[str]:
        """
        List all supported models.

        Returns:
            List of model identifiers

        Example:
            >>> pricing = ModelPricing()
            >>> models = pricing.list_models()
            >>> print(len(models))
            12
        """
        return [model for model in {**self.PRICING, **self._overrides} if model != "default"]

    @classmethod
    def update_pricing(cls, model: str, input_price: float, output_price: float) -> None:
        """
        Update pricing for model (for testing or custom deployments).

        Args:
            model: Model identifier
            input_price: Price per 1M input tokens
            output_price: Price per 1M output tokens

        Example:
            >>> ModelPricing.update_pricing("custom-model", 1.0, 5.0)
            >>> pricing = ModelPricing()
            >>> cost = pricing.calculate("custom-model", 1000000, "output")
            >>> print(f"${cost:.2f}")
            $5.00
        """
        cls.PRICING[model] = {"input": input_price, "output": output_price}
        cls._USER_PRICED.add(model)
        logger.info(
            f"Updated pricing for {model}: ${input_price}/M input, ${output_price}/M output"
        )

    def estimate_conversation_cost(
        self, model: str, num_turns: int, avg_input_tokens: int, avg_output_tokens: int
    ) -> float:
        """
        Estimate cost for a conversation.

        Args:
            model: Model identifier
            num_turns: Number of conversation turns
            avg_input_tokens: Average input tokens per turn
            avg_output_tokens: Average output tokens per turn

        Returns:
            Estimated total cost in dollars

        Example:
            >>> pricing = ModelPricing()
            >>> cost = pricing.estimate_conversation_cost(
            ...     "claude-sonnet-4",
            ...     num_turns=100,
            ...     avg_input_tokens=1000,
            ...     avg_output_tokens=500
            ... )
            >>> print(f"Estimated: ${cost:.2f}")
            Estimated: $1.05
        """
        total_input = num_turns * avg_input_tokens
        total_output = num_turns * avg_output_tokens

        input_cost = self.calculate(model, total_input, "input")
        output_cost = self.calculate(model, total_output, "output")

        return input_cost + output_cost

    def compare_models(
        self, models: list[str], input_tokens: int, output_tokens: int
    ) -> dict[str, float]:
        """
        Compare costs across different models.

        Args:
            models: List of model identifiers
            input_tokens: Number of input tokens
            output_tokens: Number of output tokens

        Returns:
            Dict mapping model to total cost

        Example:
            >>> pricing = ModelPricing()
            >>> comparison = pricing.compare_models(
            ...     ["claude-haiku-3", "claude-sonnet-4", "claude-opus-4"],
            ...     input_tokens=100000,
            ...     output_tokens=50000
            ... )
            >>> for model, cost in sorted(comparison.items(), key=lambda x: x[1]):
            ...     print(f"{model}: ${cost:.2f}")
            claude-haiku-3: $0.09
            claude-sonnet-4: $1.05
            claude-opus-4: $5.25
        """
        costs = {}
        for model in models:
            input_cost = self.calculate(model, input_tokens, "input")
            output_cost = self.calculate(model, output_tokens, "output")
            costs[model] = input_cost + output_cost

        return costs
