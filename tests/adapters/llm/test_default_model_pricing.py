"""
Every LLM adapter's default model must be priced, or free (#1148, #1149).

Since #1131, a hard-capped ``BudgetLimiter`` (``action="error"``, which defaults
to ``unknown_model_policy="error"``) raises ``UnknownModelError`` on any model
with no price. An unpriced default therefore breaks the adapter under a hard cap
out of the box; that is how Ollama's ``llama2`` failed every call. Each case
builds the adapter with no model argument, runs one mocked completion through a
hard-capped limiter, and checks what was recorded.

Each case skips when its SDK is not installed.
"""

import inspect
from collections.abc import Callable
from unittest.mock import AsyncMock, MagicMock, patch

import pytest

from agenkit.adapters.llm.base import LLM
from agenkit.budget import BudgetLimiter, CostTracker
from agenkit.interfaces import Agent, Message

TOKENS = 1_000_000


class LLMAgent(Agent):
    """Sends one message to an LLM adapter, as a minimal agent does."""

    def __init__(self, llm: LLM):
        self.llm = llm

    @property
    def name(self) -> str:
        return "llm-agent"

    async def process(self, message: Message) -> Message:
        return await self.llm.complete([message])


def _anthropic() -> LLM:
    pytest.importorskip("anthropic")
    from agenkit.adapters.llm.anthropic import AnthropicLLM

    llm = AnthropicLLM(api_key="test-key")
    response = MagicMock()
    response.content = [MagicMock(text="ok")]
    response.usage = MagicMock(input_tokens=TOKENS, output_tokens=TOKENS)
    response.stop_reason = "end_turn"
    response.id = "msg_test"
    response.model = llm.model
    llm._client = AsyncMock()
    llm._client.messages.create = AsyncMock(return_value=response)
    return llm


def _bedrock() -> LLM:
    pytest.importorskip("boto3")
    from agenkit.adapters.llm.bedrock import BedrockLLM

    llm = BedrockLLM()
    llm._client.converse = MagicMock(
        return_value={
            "output": {"message": {"role": "assistant", "content": [{"text": "ok"}]}},
            "stopReason": "end_turn",
            "usage": {"inputTokens": TOKENS, "outputTokens": TOKENS, "totalTokens": 2 * TOKENS},
        }
    )
    return llm


def _openai() -> LLM:
    pytest.importorskip("openai")
    from agenkit.adapters.llm.openai import OpenAILLM

    llm = OpenAILLM(api_key="test-key")
    response = MagicMock()
    response.choices = [MagicMock(message=MagicMock(content="ok"), finish_reason="stop")]
    response.usage = MagicMock(
        prompt_tokens=TOKENS, completion_tokens=TOKENS, total_tokens=2 * TOKENS
    )
    response.model = llm.model
    response.id = "chatcmpl_test"
    llm._client = AsyncMock()
    llm._client.chat.completions.create = AsyncMock(return_value=response)
    return llm


def _gemini() -> LLM:
    pytest.importorskip("google.genai")
    from agenkit.adapters.llm.gemini import GeminiLLM

    llm = GeminiLLM(api_key="test-key")
    response = MagicMock()
    response.text = "ok"
    response.usage_metadata = MagicMock(
        prompt_token_count=TOKENS, candidates_token_count=TOKENS, total_token_count=2 * TOKENS
    )
    response.candidates = [MagicMock(finish_reason="STOP")]
    client = MagicMock()
    client.aio = AsyncMock()
    client.aio.models.generate_content = AsyncMock(return_value=response)
    llm._client = client
    return llm


def _ollama() -> LLM:
    pytest.importorskip("ollama")
    from agenkit.adapters.llm.ollama import OllamaLLM

    llm = OllamaLLM()
    llm._client.chat = AsyncMock(
        return_value={
            "model": llm.model,
            "message": {"role": "assistant", "content": "ok"},
            "prompt_eval_count": TOKENS,
            "eval_count": TOKENS,
        }
    )
    return llm


# (adapter built with its default model, expected cost of TOKENS in + TOKENS out)
DEFAULT_MODEL_ADAPTERS = [
    pytest.param(_anthropic, "claude-sonnet-5-5", 12.00, id="anthropic"),
    pytest.param(_bedrock, "us.anthropic.claude-sonnet-5-5", 12.00, id="bedrock"),
    pytest.param(_openai, "gpt-6-luna", 0.60, id="openai"),
    pytest.param(_gemini, "gemini-3.6-flash", 9.00, id="gemini"),
    pytest.param(_ollama, "llama2", 0.00, id="ollama-free"),
]


@pytest.mark.asyncio
@pytest.mark.parametrize(("build", "default_model", "expected"), DEFAULT_MODEL_ADAPTERS)
async def test_default_model_is_priced_under_hard_cap(
    build: Callable[[], LLM], default_model: str, expected: float
):
    llm = build()
    assert llm.model == default_model
    tracker = CostTracker()
    agent = BudgetLimiter(tracker, global_budget=100, action="error")(LLMAgent(llm))

    # Raises UnknownModelError if the default has no price.
    await agent.process(Message(role="user", content="hi"))

    [cost] = tracker.storage.costs  # type: ignore[attr-defined]
    assert cost.input_tokens == TOKENS
    assert cost.output_tokens == TOKENS
    assert cost.total_cost == pytest.approx(expected)


@pytest.mark.parametrize(
    ("sdk", "module", "cls"),
    [
        pytest.param("litellm", "litellm", "LiteLLMLLM", id="litellm"),
        pytest.param("openai", "openai_compatible", "OpenAICompatibleLLM", id="openai-compatible"),
    ],
)
def test_adapters_without_a_default_model_require_one(sdk: str, module: str, cls: str):
    """If one of these gains a default, add it to DEFAULT_MODEL_ADAPTERS."""
    pytest.importorskip(sdk)
    adapter = getattr(__import__(f"agenkit.adapters.llm.{module}", fromlist=[cls]), cls)

    assert inspect.signature(adapter).parameters["model"].default is inspect.Parameter.empty


@pytest.mark.asyncio
@pytest.mark.parametrize("model", ["ollama/llama2", "ollama_chat/llama2"])
async def test_litellm_ollama_model_is_free_under_hard_cap(model: str):
    pytest.importorskip("litellm")
    from agenkit.adapters.llm.litellm import LiteLLMLLM

    response = MagicMock()
    response.choices = [MagicMock(message=MagicMock(content="ok"))]
    response.model = model
    response.usage = MagicMock(
        prompt_tokens=TOKENS, completion_tokens=TOKENS, total_tokens=2 * TOKENS
    )
    tracker = CostTracker()
    agent = BudgetLimiter(tracker, global_budget=100, action="error")(
        LLMAgent(LiteLLMLLM(model=model))
    )

    with patch("litellm.acompletion", new=AsyncMock(return_value=response)):
        await agent.process(Message(role="user", content="hi"))

    [cost] = tracker.storage.costs  # type: ignore[attr-defined]
    assert cost.input_tokens == TOKENS
    assert cost.total_cost == 0.0
