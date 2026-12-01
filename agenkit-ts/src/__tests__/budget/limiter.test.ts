import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { Agent, Message } from '../../core/interfaces';
import { CostTracker, MemoryStorage } from '../../budget/tracker';
import {
  BudgetLimiter,
  BudgetExceededError,
  BudgetConfig,
  UnknownModelError,
  UnknownModelPolicy,
} from '../../budget/limiter';
import { AnthropicAdapter } from '../../adapters/anthropic';
import { BedrockAdapter } from '../../adapters/bedrock';
import { GeminiAdapter } from '../../adapters/gemini';
import { LiteLLMAdapter } from '../../adapters/litellm';
import { OllamaAdapter } from '../../adapters/ollama';
import { OpenAIAdapter } from '../../adapters/openai';
import { AnthropicAgent } from '../../llm/anthropic';
import { OpenAIAgent } from '../../llm/openai';
import { OpenAICompatibleAgent } from '../../llm/openai-compatible';

// ── helpers ──────────────────────────────────────────────────────────────────

class MockAgent {
  readonly name = 'mock_agent';

  async process(message: Message): Promise<Message> {
    return { role: 'assistant', content: `echo: ${message.content}` };
  }
}

/** Returns a fixed model and usage, in the shape an LLM adapter reports. */
class UsageAgent implements Agent {
  readonly name = 'usage-agent';

  constructor(
    private readonly model: string,
    private readonly usage: Record<string, unknown>,
  ) {}

  async process(_message: Message): Promise<Message> {
    return { role: 'agent', content: 'ok', metadata: { model: this.model, usage: this.usage } };
  }
}

/** Replace an adapter's private SDK client with a mock. */
function setClient(adapter: object, client: unknown): void {
  (adapter as { client: unknown }).client = client;
}

/** A mocked fetch Response carrying `body` as JSON. */
function jsonResponse(body: unknown): Response {
  return { ok: true, status: 200, json: async () => body } as Response;
}

const M = 1_000_000;
const user = (): Message => ({ role: 'user', content: 'hi' });

/** Anthropic Messages API response, as the SDK returns it. */
function anthropicResponse(model: string): Record<string, unknown> {
  return {
    id: 'msg_1',
    type: 'message',
    role: 'assistant',
    content: [{ type: 'text', text: 'ok' }],
    model,
    stop_reason: 'end_turn',
    usage: { input_tokens: M, output_tokens: M },
  };
}

/** OpenAI Chat Completions response, as the SDK (or LiteLLM) returns it. */
function openaiResponse(model: string): Record<string, unknown> {
  return {
    id: 'chatcmpl-1',
    model,
    choices: [{ index: 0, message: { role: 'assistant', content: 'ok' }, finish_reason: 'stop' }],
    usage: { prompt_tokens: M, completion_tokens: M, total_tokens: 2 * M },
  };
}

/** A BedrockAdapter (default modelId us.anthropic.claude-sonnet-5) returning `usage`. */
function bedrockAdapter(usage: Record<string, number>, modelId?: string): BedrockAdapter {
  const adapter = new BedrockAdapter(modelId ? { modelId } : {});
  setClient(adapter, {
    send: vi.fn().mockResolvedValue({
      output: { message: { role: 'assistant', content: [{ text: 'ok' }] } },
      stopReason: 'end_turn',
      usage,
    }),
  });
  return adapter;
}

function limit(
  agent: Agent,
  config: BudgetConfig,
): { limiter: BudgetLimiter; tracker: CostTracker } {
  const tracker = new CostTracker(new MemoryStorage());
  return { limiter: new BudgetLimiter(agent, tracker, config), tracker };
}

// ── tests ─────────────────────────────────────────────────────────────────────

describe('BudgetLimiter', () => {
  let agent: MockAgent;
  let tracker: CostTracker;

  beforeEach(() => {
    agent = new MockAgent();
    tracker = new CostTracker(new MemoryStorage());
  });

  // ── constructor validation ──────────────────────────────────────────────

  it('should throw if switch_model action is used without switchToModel', () => {
    expect(
      () =>
        new BudgetLimiter(agent, tracker, {
          sessionLimit: 10,
          onBudgetExceeded: 'switch_model',
          // switchToModel omitted
        }),
    ).toThrow("switchToModel is required");
  });

  it('should create a limiter with valid switch_model config', () => {
    expect(
      () =>
        new BudgetLimiter(agent, tracker, {
          sessionLimit: 10,
          onBudgetExceeded: 'switch_model',
          switchToModel: 'claude-haiku-4-5',
        }),
    ).not.toThrow();
  });

  it('should expose the wrapped agent name', () => {
    const limiter = new BudgetLimiter(agent, tracker, {});
    expect(limiter.name).toBe('mock_agent');
  });

  // ── session limit ───────────────────────────────────────────────────────

  it('should enforce session limit — error action', async () => {
    const getSessionCost = vi.spyOn(tracker, 'getSessionCost').mockResolvedValue(10.01);
    const limiter = new BudgetLimiter(agent, tracker, {
      sessionLimit: 10.0,
      onBudgetExceeded: 'error',
    });

    const message: Message = {
      role: 'user',
      content: 'hello',
      metadata: { session_id: 'sess-1' },
    };

    await expect(limiter.process(message)).rejects.toThrow(BudgetExceededError);
    await expect(limiter.process(message)).rejects.toMatchObject({
      level: 'session',
    });

    getSessionCost.mockRestore();
  });

  it('should allow processing when session cost is below limit', async () => {
    const getSessionCost = vi.spyOn(tracker, 'getSessionCost').mockResolvedValue(5.0);
    const limiter = new BudgetLimiter(agent, tracker, {
      sessionLimit: 10.0,
      onBudgetExceeded: 'error',
    });

    const message: Message = { role: 'user', content: 'hello' };
    const response = await limiter.process(message);
    expect(response.role).toBe('assistant');

    getSessionCost.mockRestore();
  });

  // ── agent limit ─────────────────────────────────────────────────────────

  it('should enforce agent limit — error action', async () => {
    const getAgentCost = vi.spyOn(tracker, 'getAgentCost').mockResolvedValue(20.0);
    const limiter = new BudgetLimiter(agent, tracker, {
      agentLimit: 15.0,
      onBudgetExceeded: 'error',
    });

    const message: Message = { role: 'user', content: 'hello' };
    await expect(limiter.process(message)).rejects.toThrow(BudgetExceededError);
    await expect(limiter.process(message)).rejects.toMatchObject({ level: 'agent' });

    getAgentCost.mockRestore();
  });

  // ── global limit ────────────────────────────────────────────────────────

  it('should enforce global limit — error action', async () => {
    const getGlobalCost = vi.spyOn(tracker, 'getGlobalCost').mockResolvedValue(100.5);
    const limiter = new BudgetLimiter(agent, tracker, {
      globalLimit: 100.0,
      onBudgetExceeded: 'error',
    });

    const message: Message = { role: 'user', content: 'hello' };
    await expect(limiter.process(message)).rejects.toThrow(BudgetExceededError);
    await expect(limiter.process(message)).rejects.toMatchObject({ level: 'global' });

    getGlobalCost.mockRestore();
  });

  // ── warning action ──────────────────────────────────────────────────────

  it('should log warning and continue when warning action and budget exceeded', async () => {
    const getSessionCost = vi.spyOn(tracker, 'getSessionCost').mockResolvedValue(11.0);
    const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const limiter = new BudgetLimiter(agent, tracker, {
      sessionLimit: 10.0,
      onBudgetExceeded: 'warning',
    });

    const message: Message = { role: 'user', content: 'hello' };
    const response = await limiter.process(message);

    // Should still process
    expect(response.role).toBe('assistant');
    // Should have warned
    expect(warnSpy).toHaveBeenCalledWith(expect.stringContaining('Budget exceeded'));

    getSessionCost.mockRestore();
    warnSpy.mockRestore();
  });

  it('should emit warning at threshold even when limit not yet reached', async () => {
    // 90% of limit reached — threshold is 0.8 by default
    const getSessionCost = vi.spyOn(tracker, 'getSessionCost').mockResolvedValue(9.0);
    const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const limiter = new BudgetLimiter(agent, tracker, {
      sessionLimit: 10.0,
      onBudgetExceeded: 'warning',
      warningThreshold: 0.8,
    });

    const message: Message = { role: 'user', content: 'hello' };
    await limiter.process(message);

    expect(warnSpy).toHaveBeenCalledWith(expect.stringContaining('BudgetWarning[session]'));

    getSessionCost.mockRestore();
    warnSpy.mockRestore();
  });

  // ── switch_model action ─────────────────────────────────────────────────

  it('should set model in metadata when switch_model action triggers', async () => {
    const getSessionCost = vi.spyOn(tracker, 'getSessionCost').mockResolvedValue(11.0);
    const infoSpy = vi.spyOn(console, 'info').mockImplementation(() => {});
    const limiter = new BudgetLimiter(agent, tracker, {
      sessionLimit: 10.0,
      onBudgetExceeded: 'switch_model',
      switchToModel: 'claude-haiku-4-5',
    });

    const message: Message = { role: 'user', content: 'hello', metadata: {} };
    const response = await limiter.process(message);

    // Should still process
    expect(response.role).toBe('assistant');
    // Model should have been set in metadata
    expect(message.metadata!['model']).toBe('claude-haiku-4-5');

    getSessionCost.mockRestore();
    infoSpy.mockRestore();
  });

  // ── getRemainingBudget ──────────────────────────────────────────────────

  it('getRemainingBudget returns null for unconfigured limits', async () => {
    const limiter = new BudgetLimiter(agent, tracker, {
      sessionLimit: 10.0,
      // no agentLimit or globalLimit
    });
    vi.spyOn(tracker, 'getSessionCost').mockResolvedValue(3.0);

    const remaining = await limiter.getRemainingBudget('sess-1');
    expect(remaining['session']).toBeCloseTo(7.0);
    expect(remaining['agent']).toBeNull();
    expect(remaining['global']).toBeNull();
  });

  it('getRemainingBudget returns 0 when fully exhausted', async () => {
    const limiter = new BudgetLimiter(agent, tracker, {
      globalLimit: 50.0,
    });
    vi.spyOn(tracker, 'getGlobalCost').mockResolvedValue(55.0);

    const remaining = await limiter.getRemainingBudget();
    expect(remaining['global']).toBe(0);
  });
});

// ── cost recording (#1131) ────────────────────────────────────────────────────
//
// Before #1131 process() checked budgets and forwarded, and never recorded a
// cost, so no budget moved unless the caller called recordCost by hand. And
// the price table had no current Claude or Bedrock IDs, so the adapters'
// defaults fell back to $0.01/M.

interface ShapeCase {
  adapter: string;
  make: () => Agent;
  /** Rates to set on the tracker first, for models with no list price. */
  rates?: { model: string; input: number; output: number };
  want: number;
}

// Each adapter case runs the real adapter with its SDK client (or fetch)
// mocked to return the provider's response, so the usage keys and value types
// are exactly what the adapter emits.
const ADAPTER_SHAPES: ShapeCase[] = [
  {
    adapter: 'adapters/bedrock.ts (Converse usage with prompt cache)',
    make: () =>
      bedrockAdapter({
        inputTokens: M,
        outputTokens: M,
        totalTokens: 2 * M,
        cacheReadInputTokens: M,
        cacheWriteInputTokens: M,
      }),
    // Sonnet 5: $2 input, $10 output, $0.20 cache read, $2.50 5m cache write
    want: 2.0 + 10.0 + 0.2 + 2.5,
  },
  {
    adapter: 'adapters/bedrock.ts (inference-profile ID, no cache)',
    make: () => bedrockAdapter({ inputTokens: M, outputTokens: M, totalTokens: 2 * M }),
    want: 12.0,
  },
  {
    adapter: 'adapters/anthropic.ts (usage.prompt_tokens)',
    make: () => {
      const a = new AnthropicAdapter({ apiKey: 'test-key' });
      setClient(a, {
        messages: { create: vi.fn().mockResolvedValue(anthropicResponse('claude-sonnet-5')) },
      });
      return a;
    },
    want: 12.0,
  },
  {
    adapter: 'llm/anthropic.ts (flat input_tokens/output_tokens, no usage object)',
    make: () => {
      const a = new AnthropicAgent({ apiKey: 'test-key' });
      setClient(a, {
        messages: { create: vi.fn().mockResolvedValue(anthropicResponse('claude-sonnet-5')) },
      });
      return a;
    },
    want: 12.0,
  },
  {
    adapter: 'adapters/openai.ts (usage.prompt_tokens)',
    make: () => {
      const a = new OpenAIAdapter({ apiKey: 'test-key' });
      setClient(a, {
        chat: { completions: { create: vi.fn().mockResolvedValue(openaiResponse('gpt-4o')) } },
      });
      return a;
    },
    want: 12.5,
  },
  {
    // The API reports the dated snapshot it served, not the requested alias.
    adapter: 'adapters/openai.ts (dated served ID gpt-4o-2024-08-06)',
    make: () => {
      const a = new OpenAIAdapter({ apiKey: 'test-key', model: 'gpt-4o' });
      setClient(a, {
        chat: {
          completions: {
            create: vi.fn().mockResolvedValue(openaiResponse('gpt-4o-2024-08-06')),
          },
        },
      });
      return a;
    },
    want: 12.5,
  },
  {
    adapter: 'llm/openai.ts (flat input_tokens/output_tokens)',
    make: () => {
      const a = new OpenAIAgent({ apiKey: 'test-key' });
      setClient(a, {
        chat: { completions: { create: vi.fn().mockResolvedValue(openaiResponse('gpt-4o')) } },
      });
      return a;
    },
    want: 12.5,
  },
  {
    adapter: 'llm/openai-compatible.ts',
    make: () => {
      const a = new OpenAICompatibleAgent({
        baseURL: 'http://localhost:8000/v1',
        model: 'gpt-3.5-turbo',
      });
      setClient(a, {
        chat: {
          completions: { create: vi.fn().mockResolvedValue(openaiResponse('gpt-3.5-turbo')) },
        },
      });
      return a;
    },
    want: 2.0,
  },
  {
    adapter: 'adapters/gemini.ts (usageMetadata counts)',
    make: () => {
      const a = new GeminiAdapter({ apiKey: 'test-key', model: 'gemini-pro' });
      const response = {
        candidates: [{ content: { parts: [{ text: 'ok' }] }, finishReason: 'STOP' }],
        usageMetadata: { promptTokenCount: M, candidatesTokenCount: M, totalTokenCount: 2 * M },
      };
      setClient(a, {
        getGenerativeModel: () => ({
          startChat: () => ({ sendMessage: vi.fn().mockResolvedValue({ response }) }),
        }),
      });
      return a;
    },
    want: 2.0,
  },
  {
    adapter: 'adapters/litellm.ts',
    make: () => {
      vi.spyOn(globalThis, 'fetch').mockResolvedValue(
        jsonResponse(openaiResponse('gpt-3.5-turbo')),
      );
      return new LiteLLMAdapter({ model: 'gpt-3.5-turbo' });
    },
    want: 2.0,
  },
  {
    adapter: 'adapters/ollama.ts (local model priced with setRates)',
    make: () => {
      vi.spyOn(globalThis, 'fetch').mockResolvedValue(
        jsonResponse({
          model: 'llama3',
          created_at: '2026-11-30T00:00:00Z',
          message: { role: 'assistant', content: 'ok' },
          done: true,
          prompt_eval_count: M,
          eval_count: M,
        }),
      );
      return new OllamaAdapter({ model: 'llama3' });
    },
    rates: { model: 'llama3', input: 0.5, output: 1.5 },
    want: 2.0,
  },
  {
    adapter: 'raw Anthropic usage with cache aliases (Opus 5.5 global profile)',
    make: () =>
      new UsageAgent('global.anthropic.claude-opus-5-5', {
        input_tokens: M,
        output_tokens: 0,
        cache_read_input_tokens: M,
        cache_creation_input_tokens: M,
      }),
    want: 4.0 + 0.2 + 5.0,
  },
  {
    adapter: 'a gateway reporting numeric strings',
    make: () =>
      new UsageAgent('us.anthropic.claude-sonnet-5', {
        prompt_tokens: '1000000',
        completion_tokens: '1000000',
      }),
    want: 12.0,
  },
];

describe('BudgetLimiter cost recording (#1131)', () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it.each(ADAPTER_SHAPES)('records the cost of $adapter', async ({ make, rates, want }) => {
    const { limiter, tracker } = limit(make(), { globalLimit: 1000, onBudgetExceeded: 'error' });
    if (rates) {
      tracker.pricing.setRates(rates.model, { input: rates.input, output: rates.output });
    }

    await limiter.process(user());

    expect(await tracker.getGlobalCost()).toBeCloseTo(want, 9);
  });

  it('reproduction: a $0.50 hard global budget stops the second Bedrock call', async () => {
    const { limiter, tracker } = limit(
      bedrockAdapter({ inputTokens: M, outputTokens: M, totalTokens: 2 * M }),
      { globalLimit: 0.5, onBudgetExceeded: 'error' },
    );

    await limiter.process(user());
    expect(await tracker.getGlobalCost()).toBeCloseTo(12.0, 9);

    await expect(limiter.process(user())).rejects.toBeInstanceOf(BudgetExceededError);
  });

  it('reproduction: a $0.50 hard session budget stops the second Anthropic call', async () => {
    const agent = new AnthropicAgent({ apiKey: 'test-key' });
    setClient(agent, {
      messages: { create: vi.fn().mockResolvedValue(anthropicResponse('claude-sonnet-5')) },
    });
    const { limiter, tracker } = limit(agent, { sessionLimit: 0.5, onBudgetExceeded: 'error' });
    const msg: Message = { role: 'user', content: 'hi', metadata: { session_id: 'sess-1' } };

    await limiter.process(msg);
    expect(await tracker.getSessionCost('sess-1')).toBeCloseTo(12.0, 9);

    await expect(limiter.process(msg)).rejects.toMatchObject({
      name: 'BudgetExceededError',
      level: 'session',
    });
  });

  it('records one cost per call, with session, agent, model and message id', async () => {
    const agent = new AnthropicAdapter({ apiKey: 'test-key' });
    setClient(agent, {
      messages: { create: vi.fn().mockResolvedValue(anthropicResponse('claude-sonnet-5')) },
    });
    const { limiter, tracker } = limit(agent, { globalLimit: 1000 });

    await limiter.process({ role: 'user', content: 'hi', metadata: { session_id: 'sess-1' } });

    const costs = await tracker.getRecentCosts();
    expect(costs).toHaveLength(1);
    expect(costs[0]).toMatchObject({
      sessionId: 'sess-1',
      agentName: agent.name,
      model: 'claude-sonnet-5',
      inputTokens: M,
      outputTokens: M,
      metadata: { model: 'claude-sonnet-5', message_id: 'msg_1' },
    });
  });

  it('records nothing for a response without usage metadata', async () => {
    const { limiter, tracker } = limit(new MockAgent(), { globalLimit: 1 });

    await limiter.process(user());

    expect(await tracker.getRecentCosts()).toEqual([]);
  });

  it('an unknown model under a hard cap fails the call and records at the highest known rates', async () => {
    const model = 'meta.llama3-1-70b-instruct-v1:0';
    const { limiter, tracker } = limit(
      bedrockAdapter({ inputTokens: M, outputTokens: 0, totalTokens: M }, model),
      { globalLimit: 100, onBudgetExceeded: 'error' },
    );

    const err = await limiter.process(user()).catch((e: unknown) => e);

    expect(err).toBeInstanceOf(UnknownModelError);
    expect((err as UnknownModelError).model).toBe(model);
    // Recorded at the highest known input rate ($15/M), not the $0.01/M default.
    expect(await tracker.getGlobalCost()).toBeCloseTo(15.0, 9);
  });

  it('a response with usage but no model is priced as "unknown"', async () => {
    const agent: Agent = {
      name: 'no-model',
      process: async () => ({
        role: 'agent',
        content: 'ok',
        metadata: { usage: { prompt_tokens: M } },
      }),
    };
    const { limiter } = limit(agent, { globalLimit: 100, onBudgetExceeded: 'error' });

    await expect(limiter.process(user())).rejects.toMatchObject({
      name: 'UnknownModelError',
      model: 'unknown',
    });
  });

  it.each<{ name: string; config: BudgetConfig; want: number }>([
    {
      name: 'hard cap, explicit default_price',
      config: { onBudgetExceeded: 'error', unknownModelPolicy: 'default_price' },
      want: 0.01,
    },
    {
      name: 'warning action defaults to default_price (the old fallback)',
      config: { onBudgetExceeded: 'warning' },
      want: 0.01,
    },
    {
      name: 'max_known_price',
      config: { onBudgetExceeded: 'warning', unknownModelPolicy: 'max_known_price' },
      want: 15.0,
    },
  ])('unknown model policy: $name', async ({ config, want }) => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const { limiter, tracker } = limit(new UsageAgent('local-model', { prompt_tokens: M }), {
      globalLimit: 100,
      ...config,
    });

    await limiter.process(user());

    expect(await tracker.getGlobalCost()).toBeCloseTo(want, 9);
    expect(warn).toHaveBeenCalledWith(expect.stringContaining("Unknown model 'local-model'"));
  });

  it('pricing the model with setRates clears the unknown-model error', async () => {
    const { limiter, tracker } = limit(new UsageAgent('local-model', { prompt_tokens: M }), {
      globalLimit: 100,
      onBudgetExceeded: 'error',
    });
    tracker.pricing.setRates('local-model', { input: 0, output: 0 }); // a free local model

    await expect(limiter.process(user())).resolves.toMatchObject({ content: 'ok' });
    expect(await tracker.getGlobalCost()).toBe(0);
  });

  it('rejects an invalid unknownModelPolicy', () => {
    expect(
      () =>
        new BudgetLimiter(new MockAgent(), new CostTracker(), {
          unknownModelPolicy: 'free' as UnknownModelPolicy,
        }),
    ).toThrow('unknownModelPolicy must be');
  });

  it('still returns the response when the cost cannot be stored', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const tracker = new CostTracker({
      store: async () => {
        throw new Error('disk full');
      },
      query: async () => [],
    });
    const limiter = new BudgetLimiter(
      new UsageAgent('claude-sonnet-5', { prompt_tokens: M }),
      tracker,
      { globalLimit: 100 },
    );

    await expect(limiter.process(user())).resolves.toMatchObject({ content: 'ok' });
    expect(warn).toHaveBeenCalledWith(expect.stringContaining('Failed to record cost: disk full'));
  });
});
