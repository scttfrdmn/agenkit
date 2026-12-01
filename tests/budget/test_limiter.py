"""
Tests for BudgetLimiter and BudgetWarning cost recording (#1131).

Before the fix, the limiter read only ``prompt_tokens``/``completion_tokens``,
so the native Anthropic adapter's ``input_tokens``/``output_tokens`` recorded
0 tokens, and current Claude and Bedrock model IDs fell back to $0.01/M. A hard
budget never fired for either.
"""

import json
from typing import Any

import pytest

from agenkit.budget import (
    BudgetExceededError,
    BudgetLimiter,
    BudgetWarning,
    CostTracker,
    ModelPricing,
    UnknownModelError,
)
from agenkit.interfaces import METADATA_KEY_GEN_AI_SYSTEM, Agent, Message, Usage


class UsageAgent(Agent):
    """Returns a fixed model and usage dict, as an LLM adapter does."""

    def __init__(self, model: str, usage: dict[str, Any], system: str | None = None):
        self._model = model
        self._usage = usage
        self._system = system

    @property
    def name(self) -> str:
        return "usage-agent"

    @property
    def capabilities(self) -> list[str]:
        return []

    async def process(self, message: Message) -> Message:
        metadata: dict[str, Any] = {"model": self._model, "usage": self._usage}
        if self._system is not None:
            metadata[METADATA_KEY_GEN_AI_SYSTEM] = self._system
        return Message(role="agent", content="ok", metadata=metadata)


def _msg() -> Message:
    return Message(role="user", content="hi")


# Usage shapes taken from agenkit/adapters/llm/*.py.
ADAPTER_SHAPES = [
    pytest.param(
        "claude-sonnet-5",
        {"input_tokens": 1_000_000, "output_tokens": 1_000_000},
        12.00,
        id="anthropic-input_tokens",
    ),
    pytest.param(
        "us.anthropic.claude-sonnet-5",
        {"prompt_tokens": 1_000_000, "completion_tokens": 1_000_000, "total_tokens": 2_000_000},
        12.00,
        id="bedrock-inference-profile",
    ),
    pytest.param(
        "global.anthropic.claude-opus-5-5",
        {
            "input_tokens": 1_000_000,
            "output_tokens": 0,
            "cache_read_input_tokens": 1_000_000,
            "cache_creation_input_tokens": 1_000_000,
        },
        4.00 + 0.20 + 5.00,
        id="anthropic-with-cache",
    ),
    pytest.param(
        "gpt-4o",
        {"prompt_tokens": 1_000_000, "completion_tokens": 1_000_000},
        12.50,
        id="openai",
    ),
    pytest.param(
        # OpenAIAdapter reports the served, dated model ID. Before the ISO-date
        # rule it was unknown, so the default hard cap raised UnknownModelError
        # on every OpenAI response.
        "gpt-4o-2024-08-06",
        {"prompt_tokens": 1_000_000, "completion_tokens": 1_000_000},
        12.50,
        id="openai-dated-served-model",
    ),
    pytest.param(
        "gemini-pro",
        {"prompt_tokens": 1_000_000, "completion_tokens": 1_000_000},
        2.00,
        id="gemini",
    ),
    pytest.param(
        "claude-sonnet-5",
        json.loads(json.dumps({"input_tokens": 1e6, "output_tokens": 1e6})),
        12.00,
        id="remote-json-floats",
    ),
]


@pytest.mark.asyncio
@pytest.mark.parametrize(("model", "usage", "expected"), ADAPTER_SHAPES)
async def test_records_cost_for_every_adapter_usage_shape(model, usage, expected):
    tracker = CostTracker()
    agent = BudgetLimiter(tracker, global_budget=1000, action="error")(UsageAgent(model, usage))

    await agent.process(_msg())

    assert await tracker.get_global_cost() == pytest.approx(expected)


@pytest.mark.asyncio
async def test_hard_budget_fires_for_anthropic_responses():
    """The #1131 reproduction: native Anthropic usage under a $0.50 hard cap."""
    tracker = CostTracker()
    agent = BudgetLimiter(tracker, global_budget=0.50, action="error")(
        UsageAgent("claude-sonnet-5", {"input_tokens": 1_000_000, "output_tokens": 1_000_000})
    )

    await agent.process(_msg())
    assert await tracker.get_global_cost() == pytest.approx(12.00)

    with pytest.raises(BudgetExceededError):
        await agent.process(_msg())


@pytest.mark.asyncio
async def test_unknown_model_under_hard_cap_raises_and_records_conservatively():
    tracker = CostTracker()
    agent = BudgetLimiter(tracker, global_budget=100, action="error")(
        UsageAgent("meta.llama3-1-70b-instruct-v1:0", {"prompt_tokens": 1_000_000})
    )

    with pytest.raises(UnknownModelError) as exc:
        await agent.process(_msg())

    assert exc.value.model == "meta.llama3-1-70b-instruct-v1:0"
    # Recorded at the highest known input rate ($15/M), not the $0.01/M default.
    assert await tracker.get_global_cost() == pytest.approx(15.00)


# Local inference is free (#1148). Before the fix every one of these raised
# UnknownModelError under a hard cap and recorded $15/M input.
LOCAL_RESPONSES = [
    pytest.param("llama2", "ollama", id="ollama-adapter-default"),
    pytest.param("llama3.3:latest", "Ollama", id="system-case-insensitive"),
    pytest.param("ollama/llama2", None, id="litellm-ollama-prefix"),
    pytest.param("ollama_chat/llama2", "ollama_chat", id="litellm-ollama_chat-prefix"),
    # LiteLLM stamps the route prefix as the system; the model alone is not free.
    pytest.param("llama2", "ollama_chat", id="ollama_chat-system-bare-model"),
]


@pytest.mark.asyncio
@pytest.mark.parametrize(("model", "system"), LOCAL_RESPONSES)
async def test_local_model_is_free_under_hard_cap(model, system):
    tracker = CostTracker()
    agent = BudgetLimiter(tracker, global_budget=0.50, action="error")(
        UsageAgent(model, {"prompt_tokens": 1_000_000, "completion_tokens": 1_000_000}, system)
    )

    await agent.process(_msg())
    await agent.process(_msg())  # $0 so far, so the cap has not fired

    costs = tracker.storage.costs
    assert [c.total_cost for c in costs] == [0.0, 0.0]
    # Tokens are still recorded; only the cost is zero.
    assert costs[0].input_tokens == 1_000_000
    assert costs[0].output_tokens == 1_000_000
    assert "unknown_model_policy" not in costs[0].metadata


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("model", "system"),
    [
        pytest.param("gpt-7-preview", "openai", id="unknown-cloud-model"),
        pytest.param("llama2", None, id="local-model-name-without-ollama-system"),
        pytest.param("llama2", "aws.bedrock", id="local-model-name-on-cloud-provider"),
    ],
)
async def test_unknown_cloud_model_still_raises_under_hard_cap(model, system):
    """Negative control for #1148: only the Ollama marker makes a model free."""
    tracker = CostTracker()
    agent = BudgetLimiter(tracker, global_budget=100, action="error")(
        UsageAgent(model, {"prompt_tokens": 1_000_000}, system)
    )

    with pytest.raises(UnknownModelError):
        await agent.process(_msg())

    assert await tracker.get_global_cost() == pytest.approx(15.00)


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("priced_as", "model", "system"),
    [
        pytest.param("llama2", "llama2", "ollama", id="ollama-system"),
        pytest.param("ollama/llama2", "ollama/llama2", None, id="litellm-prefix"),
        # set_rates on the base name also covers a dated or prefixed ID.
        pytest.param("llama2", "llama2-20260101", "ollama", id="normalized"),
    ],
)
async def test_user_rates_beat_free_systems(priced_as, model, system):
    """Rates the user set win over the free rule (#1148): explicit, then free, then table."""
    tracker = CostTracker()
    tracker.model_pricing.set_rates(priced_as, 1.00, 2.00)  # e.g. a paid GPU host
    agent = BudgetLimiter(tracker, global_budget=100, action="error")(
        UsageAgent(model, {"prompt_tokens": 1_000_000, "completion_tokens": 1_000_000}, system)
    )

    await agent.process(_msg())

    assert await tracker.get_global_cost() == pytest.approx(3.00)


@pytest.mark.asyncio
async def test_update_pricing_beats_free_systems(monkeypatch):
    monkeypatch.setattr(ModelPricing, "PRICING", dict(ModelPricing.PRICING))
    monkeypatch.setattr(ModelPricing, "_USER_PRICED", set())
    ModelPricing.update_pricing("llama2", 1.00, 2.00)
    tracker = CostTracker()
    agent = BudgetLimiter(tracker, global_budget=100, action="error")(
        UsageAgent("llama2", {"prompt_tokens": 1_000_000, "completion_tokens": 1_000_000}, "ollama")
    )

    await agent.process(_msg())

    assert await tracker.get_global_cost() == pytest.approx(3.00)


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("action", "policy", "expected"),
    [
        pytest.param("error", "default_price", 0.01, id="hard-cap-explicit-default_price"),
        pytest.param("warning", None, 0.01, id="warning-defaults-to-default_price"),
        pytest.param("warning", "max_known_price", 15.00, id="max_known_price"),
    ],
)
async def test_unknown_model_policies(action, policy, expected):
    tracker = CostTracker()
    limiter = BudgetLimiter(tracker, global_budget=100, action=action, unknown_model_policy=policy)
    agent = limiter(UsageAgent("local-model", {"prompt_tokens": 1_000_000}))

    await agent.process(_msg())

    assert await tracker.get_global_cost() == pytest.approx(expected)


@pytest.mark.asyncio
async def test_pricing_a_model_clears_unknown_model_error():
    tracker = CostTracker()
    tracker.model_pricing.set_rates("local-model", 0.0, 0.0)  # a free local model
    agent = BudgetLimiter(tracker, global_budget=100, action="error")(
        UsageAgent("local-model", {"prompt_tokens": 1_000_000})
    )

    await agent.process(_msg())

    assert await tracker.get_global_cost() == 0.0


def test_invalid_unknown_model_policy():
    with pytest.raises(ValueError, match="unknown_model_policy"):
        BudgetLimiter(CostTracker(), action="error", unknown_model_policy="free")
    with pytest.raises(ValueError, match="unknown_model_policy"):
        BudgetWarning(CostTracker(), unknown_model_policy="error")


@pytest.mark.asyncio
async def test_budget_warning_records_anthropic_cost():
    """BudgetWarning had its own copy of the prompt_tokens-only extraction."""
    tracker = CostTracker()
    agent = BudgetWarning(tracker, global_budget=1)(
        UsageAgent("claude-sonnet-5", {"input_tokens": 1_000_000, "output_tokens": 1_000_000})
    )

    await agent.process(_msg())

    assert await tracker.get_global_cost() == pytest.approx(12.00)


@pytest.mark.asyncio
async def test_record_usage_carries_cache_breakdown():
    tracker = CostTracker()
    cost = await tracker.record_usage(
        "s",
        "a",
        "us.anthropic.claude-sonnet-5",
        Usage(
            prompt_tokens=1_000_000, cache_read_tokens=1_000_000, cache_creation_tokens=1_000_000
        ),
    )

    # Sonnet 5: $2 input, $0.20 cache read, $2.50 5m cache write.
    assert cost.input_cost == pytest.approx(2.00)
    assert cost.cache_read_cost == pytest.approx(0.20)
    assert cost.cache_creation_cost == pytest.approx(2.50)
    assert cost.total_cost == pytest.approx(4.70)
    assert cost.to_dict()["cache_read_tokens"] == 1_000_000
