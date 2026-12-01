"""
Anthropic Claude adapter for Agenkit.

This module provides an adapter for Anthropic's Claude models using the
official anthropic Python SDK.
"""

from collections.abc import AsyncIterator
from typing import Any

from agenkit.adapters.llm.base import LLM
from agenkit.interfaces import (
    METADATA_KEY_GEN_AI_SYSTEM,
    METADATA_KEY_REQUEST_MODEL,
    METADATA_KEY_RESPONSE_MODEL,
    Message,
)

try:
    from anthropic import AsyncAnthropic
except ImportError as e:
    raise ImportError(
        "The anthropic package is required to use AnthropicLLM. "
        "Install it with: pip install agenkit[anthropic]"
    ) from e


class AnthropicLLM(LLM):
    """
    Anthropic Claude adapter.

    Wraps the official Anthropic SDK to provide a consistent Agenkit interface
    for Claude models. Supports both completion and streaming.

    Args:
        api_key: Anthropic API key. If not provided, will use ANTHROPIC_API_KEY
            environment variable.
        model: Model identifier (default: claude-sonnet-5-5)
        **client_kwargs: Additional arguments passed to AsyncAnthropic client

    Example:
        >>> from agenkit.adapters.llm import AnthropicLLM
        >>> from agenkit import Message
        >>>
        >>> llm = AnthropicLLM(api_key="...")
        >>> messages = [Message(role="user", content="Hello!")]
        >>> response = await llm.complete(messages)
        >>> print(response.content)

    Streaming example:
        >>> async for chunk in llm.stream(messages):
        ...     print(chunk.content, end="", flush=True)

    Provider-specific options:
        >>> response = await llm.complete(
        ...     messages,
        ...     max_tokens=1024,
        ...     stop_sequences=["Human:", "Assistant:"]
        ... )

    ``temperature``, ``top_p`` and ``top_k`` are deprecated and ignored with a
    warning: Anthropic API version 2026-10-21 (the default from ``anthropic``
    2.0) rejects sampling parameters on every model.
    """

    def __init__(
        self,
        api_key: str | None = None,
        model: str = "claude-sonnet-5-5",
        **client_kwargs: Any,
    ):
        """Initialize Anthropic LLM adapter."""
        self._client = AsyncAnthropic(api_key=api_key, **client_kwargs)
        self._model = model

    @property
    def model(self) -> str:
        """Return the model identifier."""
        return self._model

    async def complete(
        self,
        messages: list[Message],
        temperature: float | None = None,
        max_tokens: int = 4096,
        **kwargs: Any,
    ) -> Message:
        """
        Generate a completion from Claude.

        Args:
            messages: Conversation history as Agenkit Messages
            temperature: Deprecated and ignored (warns if set); see class docs
            max_tokens: Maximum tokens to generate
            **kwargs: Additional Anthropic API options (stop_sequences, metadata, etc.)

        Returns:
            Response as Agenkit Message with metadata including:
            - model: Model used
            - usage: Input and output token counts
            - stop_reason: Why generation stopped

        Example:
            >>> messages = [
            ...     Message(role="system", content="You are a helpful assistant."),
            ...     Message(role="user", content="What is 2+2?")
            ... ]
            >>> response = await llm.complete(messages)
            >>> print(response.content)
            >>> print(response.metadata["usage"])
        """
        # Validate parameters
        self._validate_llm_params(None, max_tokens, **kwargs)
        kwargs = self._translate_options(kwargs, temperature)

        # Convert Agenkit Messages to Anthropic format
        anthropic_messages = self._convert_messages(messages)

        # Extract system message if present
        system_message = self._extract_system_message(messages)

        # Call Anthropic API
        response = await self._client.messages.create(
            model=self._model,
            messages=anthropic_messages,
            max_tokens=max_tokens,
            system=system_message or "",
            **kwargs,
        )

        # Convert response to Agenkit Message.
        #
        # GenAI semconv promotion (#782): response.model is the model
        # Anthropic actually served, which can differ from the requested
        # alias (e.g. "claude-sonnet-5" resolving to a dated snapshot) — both
        # request and response model are recorded, even when equal, so a
        # consumer can detect a mismatch instead of assuming the invariant
        # holds (docs/OTEL_CONVENTION.md).
        return Message(
            role="agent",
            content=response.content[0].text,
            metadata={
                "model": self._model,
                "usage": {
                    "input_tokens": response.usage.input_tokens,
                    "output_tokens": response.usage.output_tokens,
                },
                "stop_reason": response.stop_reason,
                "id": response.id,
                METADATA_KEY_GEN_AI_SYSTEM: "anthropic",
                METADATA_KEY_REQUEST_MODEL: self._model,
                METADATA_KEY_RESPONSE_MODEL: response.model,
            },
        )

    async def stream(
        self,
        messages: list[Message],
        temperature: float | None = None,
        max_tokens: int = 4096,
        **kwargs: Any,
    ) -> AsyncIterator[Message]:
        """
        Stream completion chunks from Claude.

        Args:
            messages: Conversation history as Agenkit Messages
            temperature: Deprecated and ignored (warns if set); see class docs
            max_tokens: Maximum tokens to generate
            **kwargs: Additional Anthropic API options

        Yields:
            Message chunks as they arrive from Claude

        Example:
            >>> messages = [Message(role="user", content="Count to 5")]
            >>> async for chunk in llm.stream(messages):
            ...     print(chunk.content, end="", flush=True)
        """
        # Validate parameters
        self._validate_llm_params(None, max_tokens, **kwargs)
        kwargs = self._translate_options(kwargs, temperature)

        # Convert messages
        anthropic_messages = self._convert_messages(messages)
        system_message = self._extract_system_message(messages)

        # Stream from Anthropic API
        async with self._client.messages.stream(
            model=self._model,
            messages=anthropic_messages,
            max_tokens=max_tokens,
            system=system_message or "",
            **kwargs,
        ) as stream:
            async for chunk in stream.text_stream:
                yield Message(
                    role="agent",
                    content=chunk,
                    metadata={"streaming": True, "model": self._model},
                )

    def _convert_messages(self, messages: list[Message]) -> list[dict[str, str]]:
        """
        Convert Agenkit Messages to Anthropic format.

        Anthropic expects:
        - role: "user" or "assistant"
        - content: str

        System messages are handled separately via the system parameter.
        """
        anthropic_messages = []
        for msg in messages:
            # Skip system messages (handled separately)
            if msg.role == "system":
                continue

            # Map roles
            role = "user" if msg.role == "user" else "assistant"

            anthropic_messages.append({"role": role, "content": str(msg.content)})

        return anthropic_messages

    def _translate_options(
        self, kwargs: dict[str, Any], temperature: float | None = None
    ) -> dict[str, Any]:
        """
        Translate portable :class:`~agenkit.CallOptions` fields to Anthropic's names.

        ``stop`` (the portable field, set via ``CallOptions.stop``) maps to
        Anthropic's ``stop_sequences`` — the Messages API has no parameter named
        ``stop``, so forwarding it unchanged would raise ``TypeError`` at the SDK
        boundary rather than reach the request.

        ``seed`` has no Anthropic equivalent: the Messages API does not expose a
        sampling seed at all, so a caller who set one for reproducibility is
        warned rather than left to discover — empirically, via non-reproducible
        output — that the option was dropped (#818, the same defect as #801's
        ``temperature``).

        ``temperature``, ``top_p`` and ``top_k`` are dropped and warned about the
        same way: API version 2026-10-21 returns 400 for any of them, on every
        model (#1071).

        Args:
            kwargs: Rendered ``CallOptions`` kwargs (from ``to_kwargs()``) plus any
                other provider kwargs the caller passed directly.
            temperature: The explicit ``temperature`` argument, if any.

        Returns:
            ``kwargs`` with ``stop`` renamed to ``stop_sequences`` and ``seed`` and
            sampling parameters removed (after warning, if they were set).
        """
        kwargs = dict(kwargs)
        if temperature is not None:
            kwargs["temperature"] = temperature
        if "stop" in kwargs:
            kwargs["stop_sequences"] = kwargs.pop("stop")
        if "seed" in kwargs:
            kwargs.pop("seed")
            self._warn_unsupported_option(
                "seed", "the Anthropic Messages API has no sampling-seed parameter"
            )
        for option in ("temperature", "top_p", "top_k"):
            if kwargs.pop(option, None) is not None:
                self._warn_unsupported_option(
                    option,
                    "Anthropic API version 2026-10-21 rejects sampling parameters "
                    "(deprecated; will be removed)",
                )
        return kwargs

    def _extract_system_message(self, messages: list[Message]) -> str | None:
        """
        Extract system message content if present.

        Anthropic handles system messages separately from the conversation.
        """
        for msg in messages:
            if msg.role == "system":
                return str(msg.content)
        return None

    def unwrap(self) -> AsyncAnthropic:
        """
        Get the underlying Anthropic client.

        Returns:
            The AsyncAnthropic client for direct API access

        Example:
            >>> llm = AnthropicLLM()
            >>> client = llm.unwrap()
            >>> # Use Anthropic-specific features
            >>> response = await client.messages.create(...)
        """
        return self._client
