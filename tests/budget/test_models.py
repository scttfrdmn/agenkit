"""
Tests for ModelPricing.
"""

import pytest

from agenkit.budget.models import ModelPricing, cost_of, normalize_model_id
from agenkit.interfaces import Usage


def test_calculate_input_cost():
    """Test calculating input token cost."""
    pricing = ModelPricing()

    # Claude Sonnet 4: $3.00 per 1M input tokens
    cost = pricing.calculate("claude-sonnet-4", 100000, "input")
    assert abs(cost - 0.30) < 0.001  # $0.30 for 100K tokens


def test_calculate_output_cost():
    """Test calculating output token cost."""
    pricing = ModelPricing()

    # Claude Sonnet 4: $15.00 per 1M output tokens
    cost = pricing.calculate("claude-sonnet-4", 100000, "output")
    assert abs(cost - 1.50) < 0.001  # $1.50 for 100K tokens


def test_calculate_expensive_model():
    """Test calculating cost for expensive model (Opus 4)."""
    pricing = ModelPricing()

    # Claude Opus 4: $15/$75 per 1M tokens
    input_cost = pricing.calculate("claude-opus-4", 100000, "input")
    output_cost = pricing.calculate("claude-opus-4", 100000, "output")

    assert abs(input_cost - 1.50) < 0.001  # $1.50
    assert abs(output_cost - 7.50) < 0.001  # $7.50


def test_calculate_cheap_model():
    """Test calculating cost for cheap model (Haiku 3)."""
    pricing = ModelPricing()

    # Claude Haiku 3: $0.25/$1.25 per 1M tokens
    input_cost = pricing.calculate("claude-haiku-3", 100000, "input")
    output_cost = pricing.calculate("claude-haiku-3", 100000, "output")

    assert abs(input_cost - 0.025) < 0.001  # $0.025
    assert abs(output_cost - 0.125) < 0.001  # $0.125


def test_calculate_unknown_model():
    """Test calculating cost for unknown model (uses default)."""
    pricing = ModelPricing()

    cost = pricing.calculate("unknown-model", 100000, "input")
    # Should use default: $0.01 per 1M tokens
    assert abs(cost - 0.001) < 0.0001


def test_calculate_invalid_direction():
    """Test invalid direction raises ValueError."""
    pricing = ModelPricing()

    with pytest.raises(ValueError, match="direction must be"):
        pricing.calculate("claude-sonnet-4", 1000, "invalid")


def test_calculate_zero_tokens():
    """Test calculating cost for zero tokens."""
    pricing = ModelPricing()

    cost = pricing.calculate("claude-sonnet-4", 0, "input")
    assert cost == 0.0


def test_get_model_pricing():
    """Test getting pricing for specific model."""
    pricing = ModelPricing()

    rates = pricing.get_model_pricing("claude-sonnet-4")
    assert rates == {"input": 3.00, "output": 15.00}


def test_get_model_pricing_unknown():
    """Test getting pricing for unknown model."""
    pricing = ModelPricing()

    rates = pricing.get_model_pricing("unknown-model")
    assert rates is None


def test_list_models():
    """Test listing all supported models."""
    pricing = ModelPricing()

    models = pricing.list_models()

    # Should include major models
    assert "claude-sonnet-4" in models
    assert "claude-opus-4" in models
    assert "gpt-4o" in models
    assert "o3" in models

    # Should not include default
    assert "default" not in models


def test_update_pricing():
    """Test updating pricing for a model."""
    ModelPricing.update_pricing("test-model", 1.0, 5.0)

    pricing = ModelPricing()
    input_cost = pricing.calculate("test-model", 1000000, "input")
    output_cost = pricing.calculate("test-model", 1000000, "output")

    assert abs(input_cost - 1.0) < 0.001
    assert abs(output_cost - 5.0) < 0.001


def test_estimate_conversation_cost():
    """Test estimating cost for a conversation."""
    pricing = ModelPricing()

    cost = pricing.estimate_conversation_cost(
        "claude-sonnet-4", num_turns=100, avg_input_tokens=1000, avg_output_tokens=500
    )

    # 100 turns * 1000 input = 100K input tokens = $0.30
    # 100 turns * 500 output = 50K output tokens = $0.75
    # Total = $1.05
    assert abs(cost - 1.05) < 0.01


def test_compare_models():
    """Test comparing costs across models."""
    pricing = ModelPricing()

    comparison = pricing.compare_models(
        ["claude-haiku-3", "claude-sonnet-4", "claude-opus-4"],
        input_tokens=100000,
        output_tokens=50000,
    )

    # Verify all models included
    assert "claude-haiku-3" in comparison
    assert "claude-sonnet-4" in comparison
    assert "claude-opus-4" in comparison

    # Verify cost ordering (haiku cheapest, opus most expensive)
    assert comparison["claude-haiku-3"] < comparison["claude-sonnet-4"]
    assert comparison["claude-sonnet-4"] < comparison["claude-opus-4"]


def test_free_model():
    """Test calculating cost for free model."""
    pricing = ModelPricing()

    input_cost = pricing.calculate("gemini-2.0-flash-exp", 100000, "input")
    output_cost = pricing.calculate("gemini-2.0-flash-exp", 100000, "output")

    assert input_cost == 0.0
    assert output_cost == 0.0


def test_realistic_30_hour_scenario():
    """Test realistic cost estimate for 30-hour autonomous agent."""
    pricing = ModelPricing()

    # Scenario: 30-hour agent, 1000 requests
    # Average 10K input + 5K output per request
    total_input = 1000 * 10000  # 10M tokens
    total_output = 1000 * 5000  # 5M tokens

    # Claude Opus 4 (expensive)
    opus_cost = pricing.calculate("claude-opus-4", total_input, "input") + pricing.calculate(
        "claude-opus-4", total_output, "output"
    )

    # Should be $150 + $375 = $525
    assert abs(opus_cost - 525.0) < 1.0

    # Claude Sonnet 4 (medium)
    sonnet_cost = pricing.calculate("claude-sonnet-4", total_input, "input") + pricing.calculate(
        "claude-sonnet-4", total_input, "output"
    )

    # Should be much cheaper
    assert sonnet_cost < opus_cost


# --- #1131: current Claude and Bedrock IDs, cache and long-context pricing ---


@pytest.mark.parametrize(
    ("model_id", "expected"),
    [
        ("claude-sonnet-5", "claude-sonnet-5"),
        ("us.anthropic.claude-sonnet-5", "claude-sonnet-5"),
        ("eu.anthropic.claude-opus-5-5", "claude-opus-5-5"),
        ("global.anthropic.claude-sonnet-5-5", "claude-sonnet-5-5"),
        ("anthropic.claude-sonnet-4-5-20250929-v1:0", "claude-sonnet-4-5"),
        ("claude-sonnet-4-20250514", "claude-sonnet-4"),
        ("claude-opus-4-5@20251101", "claude-opus-4-5"),
        (
            "arn:aws:bedrock:us-east-1:123456789012:inference-profile/global.anthropic.claude-opus-5-5",
            "claude-opus-5-5",
        ),
        ("meta.llama3-1-70b-instruct-v1:0", "meta.llama3-1-70b-instruct"),
        ("gpt-4o-2024-08-06", "gpt-4o"),
        ("o3-2025-04-16", "o3"),
    ],
)
def test_normalize_model_id(model_id, expected):
    assert normalize_model_id(model_id) == expected


@pytest.mark.parametrize(
    "model_id",
    ["claude-sonnet-5", "us.anthropic.claude-sonnet-5", "global.anthropic.claude-sonnet-5"],
)
def test_rates_resolve_current_and_bedrock_ids(model_id):
    rates = ModelPricing().rates(model_id)
    assert rates is not None
    assert (rates.input, rates.output) == (2.00, 10.00)


def test_rates_unknown_and_default():
    pricing = ModelPricing()
    assert pricing.rates("default") is None
    assert pricing.rates("meta.llama3-1-70b-instruct-v1:0") is None


def test_calculate_uses_normalized_rates():
    assert ModelPricing().calculate(
        "us.anthropic.claude-opus-5-5", 1_000_000, "output"
    ) == pytest.approx(20.00)


def test_set_rates_exact_id_beats_normalized_and_is_per_instance():
    pricing = ModelPricing()
    pricing.set_rates("us.anthropic.claude-sonnet-5", 2.20, 11.00)

    assert pricing.rates("us.anthropic.claude-sonnet-5").input == 2.20
    assert pricing.rates("claude-sonnet-5").input == 2.00
    assert ModelPricing().rates("us.anthropic.claude-sonnet-5").input == 2.00


def test_cost_of_prices_cache_tokens():
    rates = ModelPricing().rates("claude-sonnet-5")
    c = cost_of(
        rates,
        Usage(
            prompt_tokens=1_000_000,
            completion_tokens=1_000_000,
            cache_read_tokens=1_000_000,
            cache_creation_tokens=1_000_000,
        ),
    )
    assert (c.input, c.output) == pytest.approx((2.00, 10.00))
    assert (c.cache_read, c.cache_write) == pytest.approx((0.20, 2.50))


def test_cache_rates_derived_when_not_listed():
    rates = ModelPricing().rates("claude-opus-4-6")  # no explicit cache entry
    assert (rates.cache_read, rates.cache_write) == pytest.approx((0.50, 6.25))


def test_haiku_5_5_long_context_tier():
    rates = ModelPricing().rates("claude-haiku-5-5")

    short = cost_of(rates, Usage(prompt_tokens=100_000, completion_tokens=1_000_000))
    assert short.output == pytest.approx(0.50)

    # Cache tokens count toward prompt length: 60k + 50k cache read > 100k.
    long = cost_of(
        rates, Usage(prompt_tokens=60_000, cache_read_tokens=50_000, completion_tokens=1_000_000)
    )
    assert long.output == pytest.approx(2.50)
    assert long.cache_read == pytest.approx(50_000 / 1_000_000 * 0.05)


def test_max_rates():
    m = ModelPricing().max_rates()
    # Opus 4 / 4.1: $15 input, $75 output, $18.75 cache write, $1.50 cache read.
    assert (m.input, m.output, m.cache_write, m.cache_read) == (15.00, 75.00, 18.75, 1.50)


# --- #1148 / #1149: new adapter defaults and free local models ---


@pytest.mark.parametrize(
    ("model_id", "expected"),
    [
        ("gpt-6-luna", (0.10, 0.50, 0.01)),
        ("gpt-6-luna-2026-11-01", (0.10, 0.50, 0.01)),  # dated served model
        # Google's rate from 2027-01-01, not the lower one before it.
        ("gemini-3.6-flash", (1.50, 7.50, 0.15)),
    ],
)
def test_new_default_model_rates(model_id, expected):
    rates = ModelPricing().rates(model_id)
    assert rates is not None
    assert (rates.input, rates.output, rates.cache_read) == pytest.approx(expected)


@pytest.mark.parametrize(
    ("model_id", "system", "free"),
    [
        ("llama2", "ollama", True),
        ("llama2", " OLLAMA ", True),
        ("ollama/llama2", None, True),
        ("Ollama_Chat/llama2", "ollama_chat", True),
        ("llama2", "ollama_chat", True),
        ("llama2", None, False),
        ("llama2", "aws.bedrock", False),
        ("claude-sonnet-5-5", "anthropic", False),
    ],
)
def test_is_free(model_id, system, free):
    pricing = ModelPricing()
    assert pricing.is_free(model_id, system) is free
    rates = pricing.rates(model_id, system=system)
    assert (rates is not None and rates.input == 0.0 and rates.output == 0.0) is free


def test_free_model_calculates_zero_without_warning(caplog):
    assert ModelPricing().calculate("ollama/llama2", 1_000_000, "output") == 0.0
    assert "Unknown model" not in caplog.text
