# Multi-LLM Cost Optimizer

Intelligent LLM routing system that optimizes costs while maintaining quality by routing requests to appropriate models based on complexity.

## Overview

Demonstrates **cost-optimized LLM routing** with automatic complexity classification, intelligent model selection, and fallback strategies.

**Key Features:**
- **Complexity Classification**: Automatically classifies requests (simple/medium/complex/critical)
- **Smart Routing**: Routes to optimal model based on complexity and cost
- **Cost Tracking**: Monitors spending and calculates savings
- **Fallback Support**: Automatic fallback to alternative models on failure
- **Budget Management**: Optional budget limits

## Quick Start

```bash
cd examples/e2e/llm-optimizer

# Run demo
python3 main.py

# Interactive mode
python3 main.py interactive
```

## How It Works

1. **Classify**: Analyze request complexity
2. **Route**: Select optimal model (balancing cost vs quality)
3. **Execute**: Call selected LLM with fallback support
4. **Track**: Record costs and metrics

## Model Configuration

| Model | Cost/1K tokens | Quality | Use Case |
|-------|---------------|---------|----------|
| claude-opus-5-5 | $0.020 | 9.5/10 | Critical requests |
| claude-sonnet-5-5 | $0.010 | 9.0/10 | Complex requests |
| gpt-4o-mini | $0.0006 | 7.5/10 | Standard requests |
| llama-2-70b | $0.0002 | 6.5/10 | Simple requests |

Costs are the list output-token price per 1K tokens (self-hosted Llama is a nominal figure).

## Routing Logic

- **Simple** (< 50 tokens, basic queries) → llama-2-70b ($0.0002/1K)
- **Medium** (50-200 tokens, standard) → gpt-4o-mini ($0.0006/1K)
- **Complex** (> 200 tokens, analysis) → claude-sonnet-5-5 ($0.010/1K)
- **Critical** (medical, legal, financial) → claude-opus-5-5 ($0.020/1K)

## Example Output

```
======================================================================
REQUEST: What is Python?
======================================================================
Complexity: simple (confidence: 0.85)
Reasoning: Short prompt (3 tokens) or simple keywords
Primary Model: llama-2-70b
Estimated Cost: $0.000001
✓ Success with llama-2-70b (800ms, $0.000001)

======================================================================
COST OPTIMIZATION SUMMARY
======================================================================
Total Requests: 5
Total Cost: $0.000323
Avg Cost/Request: $0.000065
Success Rate: 100.0%

Cost Analysis:
  If all requests used claude-opus-5-5: $0.000760
  Actual cost with routing: $0.000323
  💰 Savings: $0.000437 (57.5% reduction)
```

## Programmatic Usage

```python
from llm_optimizer import ComplexityClassifier, CostTracker, LLMRouter

# Initialize
classifier = ComplexityClassifier()
cost_tracker = CostTracker()
router = LLMRouter(classifier, cost_tracker, budget_limit=10.0)

# Execute with automatic routing
response = await router.execute("Explain quantum computing")

# Get statistics
stats = cost_tracker.get_stats()
print(f"Total cost: ${stats['total_cost']:.6f}")
print(f"Requests: {stats['total_requests']}")
```

## Components

### ComplexityClassifier
Classifies request complexity using heuristics:
- Token count
- Keyword analysis
- Context length
- Domain detection (medical, legal, etc.)

### LLMRouter
Routes requests to optimal model:
- Considers complexity classification
- Checks budget constraints
- Selects best cost/quality balance
- Handles fallbacks automatically

### CostTracker
Tracks usage and costs:
- Per-request metrics
- Model-level aggregation
- Cost savings calculation
- Success rate monitoring

## Production Enhancements

**Current (Demo):**
- Heuristic classification
- Mock LLM calls
- Fixed model configs

**Production:**
- ML-based complexity classifier
- Real API integrations (OpenAI, Anthropic, etc.)
- Dynamic pricing from APIs
- Caching layer
- Rate limiting
- Load balancing

## Extending

### Add Custom Models

```python
from llm_optimizer import LLMModel, MODELS

MODELS["custom-model"] = LLMModel(
    name="custom-model",
    cost_per_1k_tokens=0.005,
    max_tokens=8192,
    quality_score=8.0,
    latency_ms=1000,
    provider="custom",
)
```

### Custom Routing Logic

```python
class CustomRouter(LLMRouter):
    def route(self, prompt, context=None):
        # Your custom routing logic
        if "urgent" in prompt.lower():
            return RoutingDecision(
                primary_model="claude-opus-5-5",
                fallback_models=["claude-sonnet-5-5"],
                reasoning="Urgent request",
                estimated_cost=0.02,
            )
        return super().route(prompt, context)
```

## Cost Savings

Typical savings: **70-90%** compared to always using premium models

Example scenarios (1K tokens per query):
- 100 simple queries: Save $1.98 (llama-2 vs claude-opus-5-5)
- 100 medium queries: Save $1.94 (gpt-4o-mini vs claude-opus-5-5)
- Mixed workload: Save 80%+ on average

---

**Built with AgentKit** - Production-grade multi-agent framework for Python
