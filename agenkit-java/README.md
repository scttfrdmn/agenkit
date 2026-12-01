# agenkit-java

Java implementation of [agenkit](https://github.com/scttfrdmn/agenkit) — a minimal, composable toolkit for building AI agents.

## Requirements

- Java 17+ (compatible with Java 21 LTS)
- Maven 3.8+

## Quick Start

```bash
cd agenkit-java
mvn test        # run all 200+ tests
mvn package     # build the jar
```

## Installation

```xml
<dependency>
  <groupId>io.agenkit</groupId>
  <artifactId>agenkit</artifactId>
  <!-- See pom.xml for the current version (previously hardcoded here as 0.72.0,
       which drifted 17 releases stale -- see #874) -->
  <version>0.89.0</version>
</dependency>
```

## Usage

```java
import io.agenkit.adapters.OpenAiAdapter;
import io.agenkit.core.Message;
import io.agenkit.patterns.ConversationalAgent;

var llm = new OpenAiAdapter(System.getenv("OPENAI_API_KEY"), "gpt-6-luna");
var agent = new ConversationalAgent("assistant", llm);

Message response = agent.process(Message.of("user", "Hello!")).get();
System.out.println(response.contentString());
```

## Features

### 18 Agent Patterns

| Pattern | Description |
|---------|-------------|
| `ConversationalAgent` | Maintains conversation history |
| `ReActAgent` | Reasoning + tool use (ReAct framework) |
| `PlanningAgent` | Creates and executes multi-step plans |
| `ReflectionAgent` | Self-critique and iterative refinement |
| `RouterAgent` | Classifies and routes to sub-agents |
| `SupervisorAgent` | Hierarchical task decomposition |
| `CollaborativeAgent` | Peer consensus via synthesis |
| `HumanInLoopAgent` | Human approval gates |
| `FallbackAgent` | Sequential fallback chain |
| `AutonomousAgent` | Goal-driven autonomous loops |
| `OrchestrationAgent` | Sequential / parallel / router orchestration |
| `MultiAgentOrchestrator` | Multi-agent coordination |
| `ReasoningWithToolsAgent` | Chain-of-thought with tools |
| `MemoryAugmentedAgent` | Pluggable memory integration |
| `TaskAgent` | One-shot lifecycle management |
| `SequentialAgent` | Pipeline composition |
| `ParallelAgent` | Fan-out composition |
| `ConditionalAgent` | Predicate-based routing |

### 8 Middleware (Decorator Pattern)

```java
Agent agent = AgentBuilder.wrap(new MyAgent())
    .withRetry(3)
    .withTimeout(Duration.ofSeconds(30))
    .withCircuitBreaker()
    .withCaching()
    .withRateLimit(100)
    .withMetrics()
    .build();
```

### Memory Systems

- `EphemeralMemory` — in-memory, session-scoped
- `MemoryHierarchy` — 3-tier (working / episodic / semantic)
- `VectorMemory` — keyword-similarity retrieval

### LLM Adapters

- `OpenAiAdapter` — OpenAI Chat Completions API
- `AnthropicAdapter` — Anthropic Messages API
- `MockAdapter` — Testing and development

Both real adapters set `metadata["model"]` and `metadata["usage"]`; read usage with `TokenUsage.fromMessage`.

### Budget

`BudgetLimiter` is a hard cap: once spend reaches the budget, calls fail with
`BudgetExceededException`. Each response's cost is recorded from its reported
usage, including prompt-cache reads and writes (only responses with no usage
are estimated from characters / 4). Bedrock and dated IDs such as
`us.anthropic.claude-sonnet-5` resolve to their base model's price.

A model with no known price fails the call with `UnknownModelException` after
its usage is recorded at the highest known rates. Price it, or choose another
`UnknownModelPolicy` (`DEFAULT_PRICE`, `MAX_KNOWN_PRICE`):

```java
BudgetLimiter limiter = new BudgetLimiter(agent, 10.00, "claude-sonnet-5-5");
limiter.getCostTracker().getPricing()
        .setRates("my-local-model", new ModelRates(0, 0)); // exact IDs take precedence

new BudgetLimiter(agent, 10.00, "claude-sonnet-5-5", UnknownModelPolicy.MAX_KNOWN_PRICE);
```

## Examples

```bash
# Basic conversational agent
cd examples/basic && mvn exec:java

# ReAct agent with tools
cd examples/react-agent && mvn exec:java

# Middleware composition
cd examples/middleware && mvn exec:java

# Streaming
cd examples/streaming && mvn exec:java
```

## Architecture

```
io.agenkit
├── core/          # Agent, StreamingAgent, Tool, Message, ToolResult, IntrospectionResult
├── patterns/      # 15 agent patterns
├── composition/   # SequentialAgent, ParallelAgent, ConditionalAgent
├── middleware/    # 8 middleware + AgentBuilder
├── memory/        # Memory interface + 3 implementations
├── adapters/      # LlmClient + OpenAI/Anthropic/Mock adapters
├── safety/        # InputValidator, OutputValidator, PermissionChecker, AuditLogger
├── observability/ # TracingAgent, MetricsCollector
├── budget/        # ModelPricing, ModelRates, CostTracker, Cost, BudgetLimiter, UnknownModelPolicy
├── evaluation/    # Metric, Evaluator, Benchmark
└── checkpointing/ # CheckpointManager, DurableAgent
```
