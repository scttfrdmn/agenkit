# Cost Tracking & Budget Management

> **Status**: Production Ready
> **Python**: ✅ | **Go**: 🚧 Planned Q1 2026

## Overview

The Agenkit Budget System provides comprehensive cost tracking and budget management for LLM-powered autonomous agents. Essential for preventing runaway costs in long-running agents (30+ hour operations).

## Quick Start

```python
from agenkit.budget import CostTracker, BudgetLimiter

# Track costs
tracker = CostTracker()
await tracker.record_cost(
    "session-123", "assistant", "claude-sonnet-5-5", input_tokens=1000, output_tokens=500
)

# Enforce budget
limiter = BudgetLimiter(tracker, session_budget=10.00)
wrapped_agent = limiter(agent)
```

## Components

### 1. ModelPricing

Pricing data for major LLM providers:

- **Anthropic**: current Claude models at list prices as of 2026-11-30, with
  per-model prompt-cache rates and the Haiku 5.5 tier above 100K prompt tokens
- **OpenAI**: GPT-6 Luna, o3, o3-mini
- **Google**: Gemini 3.6 Flash

Bedrock inference-profile IDs (`us.anthropic.claude-sonnet-5`), ARNs, `-v1:0`
versions, snapshot dates and Vertex `@` IDs resolve to their base model
(`normalize_model_id`). Bedrock sets its own prices, so for exact Bedrock costs
price the exact ID you call:
`tracker.model_pricing.set_rates("us.anthropic.claude-sonnet-5-5", 2.20, 11.00)`.

### 2. CostTracker

Track costs per session, agent, and globally:

- Per-session cost tracking
- Per-agent cost tracking
- Cost breakdown by model
- Time-series cost data
- Multiple storage backends (InMemory, Redis, Postgres)

### 3. BudgetLimiter (Middleware)

Enforce cost budgets:

- Session budgets
- Agent budgets
- Global budgets
- Actions: error, warning, switch_model
- Reads each adapter's usage (`prompt_tokens` or `input_tokens`, plus
  cache reads and writes) via `usage_from_message`
- `unknown_model_policy` for responses from unpriced models: `"error"` (the
  default when `action="error"`: records at the highest known rates, then
  raises `UnknownModelError`), `"default_price"`, or `"max_known_price"`.
  Price local or custom models with `set_rates`.

### 4. ModelOptimizer

Intelligent model routing based on complexity:

- Simple queries → Cheap model (Haiku 5.5)
- Medium queries → Mid-tier (Sonnet 5.5)
- Complex queries → Expensive (Opus 5.5, o3)
- Heuristic or LLM-based complexity detection

## Real-World Scenario

**30-hour autonomous agent without budget control:**

```text
Processes: 1000 requests
Tokens: 10M input + 5M output
Model: Claude Opus 5.5
Cost: $40 (input) + $100 (output) = $140 💸
```

**With budget management:**

```python
tracker = CostTracker()
limiter = BudgetLimiter(tracker, session_budget=100.00, action="error")
optimizer = ModelOptimizer(cheap, medium, expensive)  # Route intelligently

# Cost: ~$14 (10x savings) ✅
```

## Examples

See `examples/budget/cost_tracking_demo.py` for:

1. Basic cost tracking
2. Budget enforcement
3. Cost analysis and reporting
4. Model cost comparison
5. 30-hour scenario simulation

## API Reference

### CostTracker

```python
tracker = CostTracker(storage=InMemoryStorage())

# Record cost
await tracker.record_cost(
    session_id="session-123",
    agent_name="assistant",
    model="claude-sonnet-5-5",
    input_tokens=1000,
    output_tokens=500,
    metadata={"request_id": "req-456"},
)

# Query costs
session_cost = await tracker.get_session_cost("session-123")
agent_cost = await tracker.get_agent_cost("assistant")
breakdown = await tracker.get_breakdown(session_id="session-123")
top_sessions = await tracker.get_top_sessions(limit=10)
```

### BudgetLimiter

```python
limiter = BudgetLimiter(
    tracker=tracker,
    session_budget=10.00,  # $10 per session
    agent_budget=50.00,  # $50 per agent
    global_budget=100.00,  # $100 total
    action="error",  # or "warning"
)

wrapped_agent = limiter(agent)
```

### ModelOptimizer

```python
optimizer = ModelOptimizer(
    cheap_model="claude-haiku-5-5",
    medium_model="claude-sonnet-5-5",
    expensive_model="claude-opus-5-5",
    llm_clients={
        "claude-haiku-5-5": haiku_client,
        "claude-sonnet-5-5": sonnet_client,
        "claude-opus-5-5": opus_client,
    },
    complexity_detector=HeuristicComplexityDetector(),
)

response = await optimizer.complete(messages)
print(response.metadata["selected_model"])  # Auto-selected based on complexity
```

## Testing

```bash
# Run tests (30 tests)
uv run pytest tests/budget/ -v

# Run example
python examples/budget/cost_tracking_demo.py
```

## Model Pricing (selected)

| Model | Input ($/1M tokens) | Output ($/1M tokens) |
|-------|---------------------|----------------------|
| Claude Opus 5.5 | $4.00 | $20.00 |
| Claude Sonnet 5 / 5.5 | $2.00 | $10.00 |
| Claude Haiku 5.5 (≤100K prompt) | $0.10 | $0.50 |
| GPT-6 Luna | $0.10 | $0.50 |
| o3 | $5.00 | $15.00 |
| Gemini 3.6 Flash | $1.50 | $7.50 |

The full table, including cache rates, is in `models.py`.

## Best Practices

1. **Always track costs** in production deployments
2. **Set session budgets** for user-facing agents ($1-$10)
3. **Set global budgets** for autonomous systems ($50-$100/day)
4. **Use ModelOptimizer** for cost savings (2-10x cheaper)
5. **Monitor top sessions** to identify expensive usage patterns
6. **Alert on budget warnings** before limits reached

## Related

- [Memory Systems](../memory/) - Context management for long-running agents
- [Agent Safety Framework](../safety/) - Security for autonomous agents
- [Checkpointing](../checkpointing/) - State management for long-running agents

## Contributing

Found pricing outdated? Submit a PR with updated rates!

```python
ModelPricing.update_pricing("new-model", 1.50, 5.00)  # class-wide
tracker.model_pricing.set_rates("new-model", 1.50, 5.00)  # one tracker
```
