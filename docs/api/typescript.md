# TypeScript API Reference

**Package:** `agenkit-ts`
**Node.js:** 22+ / modern bundlers
**TypeScript:** 5.0+

---

## Core Types

### `Message`

```typescript
// src/core/index.ts

interface Message {
    role: string;
    content: string;
    metadata: Record<string, unknown>;
}
```

`role` is typically `"user"`, `"assistant"`, or `"system"`. Token usage from LLM adapters is stored in `metadata` as flat keys: `input_tokens`, `output_tokens`, `total_tokens`, `stop_reason`.

### `Agent` (interface)

```typescript
interface Agent {
    process(message: Message): Promise<Message>;
    name(): string;
    capabilities(): string[];
}
```

All adapters, patterns, and middleware implement this interface.

### `Tool`

```typescript
interface Tool {
    name: string;
    description: string;
    parameters: Record<string, unknown>;  // JSON Schema
    execute(args: Record<string, unknown>): Promise<unknown>;
}
```

---

## LLM Adapters

**Module:** `agenkit-ts/src/adapters`

### `AnthropicClient`

```typescript
new AnthropicClient({
    model?: string;       // default: "claude-sonnet-5-5"
    apiKey: string;       // or ANTHROPIC_API_KEY env var
    maxTokens?: number;   // default: 4096
    temperature?: number; // default: 1.0
})
```

Implements `Agent`. Response metadata fields: `input_tokens`, `output_tokens`, `total_tokens`, `stop_reason`.

### `OpenAIClient`

```typescript
new OpenAIClient({
    model?: string;       // default: "gpt-6-luna"
    apiKey: string;       // or OPENAI_API_KEY env var
    maxTokens?: number;   // default: 4096
    temperature?: number; // default: 0.7
})
```

### Additional Adapters

| Class | Notes |
|-------|-------|
| `BedrockClient` | AWS Bedrock |
| `GeminiClient` | Google Gemini |
| `OllamaClient` | Local Ollama |
| `LiteLLMClient` | LiteLLM proxy |

---

## Patterns

**Module:** `agenkit-ts/src/patterns`

All pattern constructors accept an options object. `agent` is always the underlying `Agent`.

| Class | Key Options |
|-------|-------------|
| `ReflectionAgent` | `agent`, `maxIterations?: number` |
| `ReactAgent` | `agent`, `tools: Tool[]` |
| `AgentsAsToolsAgent` | `agent`, `subAgents: Agent[]` |
| `OrchestrationAgent` | `orchestrator: Agent`, `workers: Agent[]` |
| `ReasoningWithToolsAgent` | `agent`, `tools: Tool[]`, `maxSteps?: number` |
| `ConversationalAgent` | `agent`, `memory?: Memory` |
| `TaskAgent` | `agent`, `taskDescription: string` |
| `MultiagentAgent` | `agents: Agent[]` |
| `PlanningAgent` | `planner: Agent`, `executor: Agent` |
| `AutonomousAgent` | `agent`, `maxIterations?: number`, `stopCondition?: (msg: Message) => boolean` |
| `SequentialAgent` | `agents: Agent[]` |
| `ParallelAgent` | `agents: Agent[]`, `aggregator?: (results: Message[]) => Message` |
| `RouterAgent` | `router: Agent`, `routes: Record<string, Agent>` |
| `FallbackAgent` | `primary: Agent`, `fallbacks: Agent[]` |
| `CollaborativeAgent` | `agents: Agent[]`, `coordinator: Agent` |
| `HumanInLoopAgent` | `agent`, `approvalCallback: (msg: Message) => Promise<boolean>` |
| `SupervisorAgent` | `supervisor: Agent`, `workers: Agent[]` |
| `WorkingMemoryAgent` | `agent`, `memory: Memory` |

---

## Middleware

**Module:** `agenkit-ts/src/middleware`

All middleware classes accept an `agent: Agent` as their first argument and implement `Agent`.

### `RetryMiddleware`

```typescript
new RetryMiddleware(agent: Agent, {
    maxAttempts?: number;   // default: 3
    backoffFactor?: number; // default: 2.0
    retryOn?: (error: Error) => boolean;
})
```

### `TimeoutMiddleware`

```typescript
new TimeoutMiddleware(agent: Agent, {
    timeoutMs: number;
})
```

### `RateLimiter`

```typescript
new RateLimiter(agent: Agent, {
    requestsPerMinute: number;
    burst?: number;
})
```

### `CircuitBreaker`

```typescript
new CircuitBreaker(agent: Agent, {
    failureThreshold?: number;  // default: 5
    recoveryTimeoutMs?: number; // default: 60000
})
```

### `BatchingMiddleware`

```typescript
new BatchingMiddleware(agent: Agent, {
    maxBatchSize?: number; // default: 10
    maxWaitMs?: number;    // default: 100
})
```

### `CachingMiddleware`

```typescript
new CachingMiddleware(agent: Agent, {
    ttlMs?: number;        // undefined = no expiry
    storage?: CacheStorage;
})
```

### `MetricsMiddleware`

```typescript
new MetricsMiddleware(agent: Agent, {
    collector?: MetricsCollector;
})
```

---

## Memory

**Module:** `agenkit-ts/src/memory`

### `Memory` (interface)

```typescript
interface Memory {
    add(message: Message): Promise<void>;
    history(): Promise<Message[]>;
    clear(): Promise<void>;
}
```

### Implementations

| Class | Constructor | Notes |
|-------|-------------|-------|
| `InMemoryStore` | `new InMemoryStore(maxMessages?: number)` | Ephemeral |
| `RedisMemory` | `new RedisMemory({ host, port, key })` | Persistent |
| `VectorMemory` | `new VectorMemory({ store: VectorStore })` | Semantic search |
| `HierarchicalMemory` | `new HierarchicalMemory({ short, long: Memory })` | Two-tier |
| `EndlessMemory` | `new EndlessMemory(base: Memory)` | No eviction |

---

## Checkpointing

**Module:** `agenkit-ts/src/checkpointing`

### `CheckpointManager`

```typescript
new CheckpointManager({
    storage: CheckpointStorage;
    agentId: string;
    autoSave?: boolean; // default: true
})

save(state: AgentState): Promise<string>        // returns checkpointId
load(checkpointId: string): Promise<AgentState>
list(): Promise<CheckpointMeta[]>
delete(checkpointId: string): Promise<void>
```

### `CheckpointStorage` (interface)

```typescript
interface CheckpointStorage {
    write(id: string, data: Uint8Array): Promise<void>;
    read(id: string): Promise<Uint8Array>;
    list(): Promise<string[]>;
    remove(id: string): Promise<void>;
}
```

`LocalStorage` (filesystem) is the built-in implementation. `S3Storage` is available separately.

### `DurableAgent`

```typescript
new DurableAgent(agent: Agent, manager: CheckpointManager)
```

Wraps an agent with automatic checkpoint save/restore.

---

## Reasoning Techniques

**Module:** `agenkit-ts/src/techniques/reasoning`

| Class | Key Options |
|-------|-------------|
| `ChainOfThoughtAgent` | `agent`, `steps?: number` |
| `TreeOfThoughtAgent` | `agent`, `branches?: number`, `depth?: number`, `evaluator?: Agent` |
| `SelfConsistencyAgent` | `agent`, `samples?: number`, `aggregation?: string` |
| `GraphOfThoughtAgent` | `agent`, `maxNodes?: number` |
| `PlanAndSolveAgent` | `planner: Agent`, `solver: Agent` |
| `LeastToMostAgent` | `agent`, `maxSubproblems?: number` |

---

## Budget

**Module:** `agenkit-ts/src/budget`

### `BudgetLimiter`

```typescript
interface BudgetConfig {
    sessionLimit?: number;      // dollars; undefined = unlimited
    agentLimit?: number;
    globalLimit?: number;
    onBudgetExceeded?: 'error' | 'warning' | 'switch_model'; // default 'error'
    warningThreshold?: number;  // 0-1, default 0.8 ('warning' action)
    switchToModel?: string;     // required for 'switch_model'
    // 'error', 'default_price' or 'max_known_price'; undefined means 'error'
    // when onBudgetExceeded is 'error', else 'default_price'.
    unknownModelPolicy?: UnknownModelPolicy;
}

new BudgetLimiter(agent: Agent, tracker: CostTracker, config: BudgetConfig) // implements Agent
process(message: Message): Promise<Message>
getRemainingBudget(sessionId?: string, agentName?: string): Promise<Record<string, number | null>>
```

The limiter checks budgets before each call and records the response's cost afterwards. Usage is read with `usageFromMessage`, so every adapter's usage shape is priced, including prompt-cache reads and writes; the model is `response.metadata.model`. A response without usage records nothing. A response from a model with no known price is handled by `unknownModelPolicy`. Under a hard cap the default is `'error'`: the usage is recorded at the highest known rates and the call throws `UnknownModelError`.

Before #1131 the limiter recorded nothing, so callers had to call `tracker.recordCost()` themselves. Remove such calls for responses that go through a limiter, or each response is counted twice.

### `CostTracker` and `ModelPricing`

```typescript
new CostTracker(storage?: Storage) // default MemoryStorage
recordUsage({ sessionId, agentName, model, usage, rates?, metadata? }): Promise<Cost>
recordCost({ sessionId, agentName, model, inputTokens, outputTokens, thinkingTokens?, metadata? }): Promise<Cost>
get pricing(): ModelPricing
getSessionCost / getAgentCost / getGlobalCost(...): Promise<number>

normalizeModelId(id: string): string // us.anthropic.claude-sonnet-5 -> claude-sonnet-5
pricing.rates(model: string): ModelRates | undefined
pricing.setRates(model: string, rates: ModelRates): void
```

Claude prices are Anthropic's first-party list prices. Bedrock inference-profile, dated and Vertex `@` IDs resolve to their base model, and an exact ID set with `setRates` takes precedence. Use `setRates` with the exact Bedrock ID or application inference profile ARN you call when you pay a different price; regional Bedrock endpoints cost about 10% more than global ones.

---

## Errors

| Class | Thrown when |
|-------|-------------|
| `AgentError` | Base class |
| `AdapterError` | LLM API call fails |
| `TimeoutError` | Agent exceeds timeout |
| `CircuitOpenError` | Circuit breaker is open |
| `BudgetExceededError` | Cost budget exceeded |
| `UnknownModelError` | `BudgetLimiter` saw a model with no known price under `unknownModelPolicy: 'error'` |
| `CheckpointError` | Save / load fails |
