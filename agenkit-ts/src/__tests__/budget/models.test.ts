/**
 * Tests for model pricing, ID normalization and usage-based cost records (#1131).
 *
 * Expected numbers mirror Go's agenkit-go/budget/models_test.go.
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import {
  FREE_MODEL_PREFIXES,
  FREE_SYSTEMS,
  ModelPricing,
  ModelRates,
  costOfUsage,
  isFree,
  normalizeModelId,
} from '../../budget/models';
import { CostTracker, costToDict } from '../../budget/tracker';
import { Usage } from '../../llm/usage';

const M = 1_000_000;

function usage(u: Partial<Usage>): Usage {
  return {
    promptTokens: 0,
    completionTokens: 0,
    totalTokens: 0,
    cacheReadTokens: 0,
    cacheCreationTokens: 0,
    ...u,
  };
}

function knownRates(pricing: ModelPricing, model: string): ModelRates {
  const r = pricing.rates(model);
  if (!r) {
    throw new Error(`no rates for ${model}`);
  }
  return r;
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe('normalizeModelId', () => {
  it.each([
    ['claude-sonnet-5', 'claude-sonnet-5'],
    ['us.anthropic.claude-sonnet-5', 'claude-sonnet-5'],
    ['eu.anthropic.claude-opus-5-5', 'claude-opus-5-5'],
    ['apac.anthropic.claude-haiku-4-5', 'claude-haiku-4-5'],
    ['global.anthropic.claude-sonnet-5-5', 'claude-sonnet-5-5'],
    ['anthropic.claude-sonnet-4-5-20250929-v1:0', 'claude-sonnet-4-5'],
    ['us.anthropic.claude-opus-4-1-20250805-v1:0', 'claude-opus-4-1'],
    ['claude-sonnet-4-20250514', 'claude-sonnet-4'],
    ['claude-opus-4-5@20251101', 'claude-opus-4-5'],
    [
      'arn:aws:bedrock:us-east-1:123456789012:inference-profile/global.anthropic.claude-opus-5-5',
      'claude-opus-5-5',
    ],
    ['meta.llama3-1-70b-instruct-v1:0', 'meta.llama3-1-70b-instruct'],
    ['gpt-4o', 'gpt-4o'],
    ['gpt-4o-2024-08-06', 'gpt-4o'],
    ['o3-2025-04-16', 'o3'],
  ])('%s -> %s', (input, want) => {
    expect(normalizeModelId(input)).toBe(want);
  });
});

describe('ModelPricing', () => {
  it.each([
    'claude-sonnet-5',
    'us.anthropic.claude-sonnet-5',
    'global.anthropic.claude-sonnet-5',
    'arn:aws:bedrock:us-west-2:1:inference-profile/us.anthropic.claude-sonnet-5',
  ])('rates(%s) resolves to Sonnet 5', (id) => {
    const r = knownRates(new ModelPricing(), id);
    expect(r.input).toBe(2.0);
    expect(r.output).toBe(10.0);
  });

  it('"default" and unpriced Bedrock models are not known', () => {
    const p = new ModelPricing();
    expect(p.rates('default')).toBeUndefined();
    expect(p.rates('meta.llama3-1-70b-instruct-v1:0')).toBeUndefined();
  });

  it('prototype property names are not models', () => {
    const p = new ModelPricing();
    expect(p.rates('constructor')).toBeUndefined();
    expect(p.rates('toString')).toBeUndefined();
  });

  it('setRates for an exact ID beats the normalized match, only for that ID', () => {
    const p = new ModelPricing();
    p.setRates('us.anthropic.claude-sonnet-5', { input: 2.2, output: 11.0 });

    expect(knownRates(p, 'us.anthropic.claude-sonnet-5').input).toBe(2.2);
    expect(knownRates(p, 'claude-sonnet-5').input).toBe(2.0);
  });

  it('setRates affects only its own instance', () => {
    const a = new ModelPricing();
    a.setRates('local-model', { input: 1, output: 1 });

    expect(a.rates('local-model')).toBeDefined();
    expect(a.listModels()).toContain('local-model');
    expect(new ModelPricing().rates('local-model')).toBeUndefined();
  });

  it('calculate uses normalized rates', () => {
    expect(new ModelPricing().calculate('us.anthropic.claude-opus-5-5', M, 'output')).toBeCloseTo(
      20.0,
      9,
    );
  });

  it('calculate keeps the default price for an unknown model, with a warning', () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    expect(new ModelPricing().calculate('no-such-model', M, 'input')).toBeCloseTo(0.01, 9);
    expect(warn).toHaveBeenCalledWith(expect.stringContaining("Unknown model 'no-such-model'"));
  });

  it('costOfUsage prices cache tokens (Sonnet 5)', () => {
    const c = costOfUsage(
      knownRates(new ModelPricing(), 'claude-sonnet-5'),
      usage({ promptTokens: M, completionTokens: M, cacheReadTokens: M, cacheCreationTokens: M }),
    );
    // Sonnet 5: $2 input, $10 output, $0.20 cache read, $2.50 5m cache write.
    expect(c.input).toBeCloseTo(2.0, 9);
    expect(c.output).toBeCloseTo(10.0, 9);
    expect(c.cacheRead).toBeCloseTo(0.2, 9);
    expect(c.cacheWrite).toBeCloseTo(2.5, 9);
    expect(c.total).toBeCloseTo(14.7, 9);
  });

  it('costOfUsage derives cache rates when unset', () => {
    const c = costOfUsage(
      { input: 10.0, output: 20.0 },
      usage({ cacheReadTokens: M, cacheCreationTokens: M }),
    );
    expect(c.cacheRead).toBeCloseTo(1.0, 9); // 0.1x input
    expect(c.cacheWrite).toBeCloseTo(12.5, 9); // 1.25x input
  });

  it('Opus 5.5 global profile: 1M input + 1M cache read + 1M cache write', () => {
    const c = costOfUsage(
      knownRates(new ModelPricing(), 'global.anthropic.claude-opus-5-5'),
      usage({ promptTokens: M, cacheReadTokens: M, cacheCreationTokens: M }),
    );
    expect(c.input).toBeCloseTo(4.0, 9);
    expect(c.cacheRead).toBeCloseTo(0.2, 9);
    expect(c.cacheWrite).toBeCloseTo(5.0, 9);
    expect(c.total).toBeCloseTo(9.2, 9);
  });

  it('Haiku 5.5 switches to long-context rates above a 100,000-token prompt', () => {
    const r = knownRates(new ModelPricing(), 'claude-haiku-5-5');

    const short = costOfUsage(r, usage({ promptTokens: 100_000, completionTokens: M }));
    expect(short.output).toBeCloseTo(0.5, 9); // exactly 100,000: standard tier

    // Cache tokens count toward prompt length: 60k input + 50k cache read > 100k.
    const long = costOfUsage(
      r,
      usage({ promptTokens: 60_000, cacheReadTokens: 50_000, completionTokens: M }),
    );
    expect(long.output).toBeCloseTo(2.5, 9);
    expect(long.input).toBeCloseTo((60_000 / M) * 0.5, 9);
    expect(long.cacheRead).toBeCloseTo((50_000 / M) * 0.05, 9);
  });

  it('maxRates covers long-context tiers and cache prices', () => {
    // Highest list prices in the table: Opus 4/4.1 input $15, output $75,
    // cache write $18.75, cache read $1.50.
    expect(new ModelPricing().maxRates()).toEqual({
      input: 15.0,
      output: 75.0,
      cacheRead: 1.5,
      cacheWrite: 18.75,
    });
  });

  it('getModelPricing includes cache rates and resolves Bedrock IDs', () => {
    const p = new ModelPricing();
    const got = p.getModelPricing('us.anthropic.claude-opus-5-5');
    expect(got?.input).toBeCloseTo(4.0, 9);
    expect(got?.output).toBeCloseTo(20.0, 9);
    expect(got?.cacheRead).toBeCloseTo(0.2, 9);
    expect(got?.cacheWrite).toBeCloseTo(5.0, 9);
    expect(p.getModelPricing('no-such-model')).toBeUndefined();
  });

  it.each([
    // [model ID, input, output, cache read]
    ['gpt-6-luna', 0.1, 0.5, 0.01],
    ['gpt-6-luna-2026-09-30', 0.1, 0.5, 0.01], // dated served ID
    ['gemini-3.6-flash', 1.5, 7.5, 0.15], // Google's 2027-01-01 rates
  ])('prices the current OpenAI and Gemini default %s (#1149)', (id, input, output, cacheRead) => {
    expect(new ModelPricing().getModelPricing(id)).toMatchObject({ input, output, cacheRead });
  });

  it('corrects the pre-#1131 Claude rows', () => {
    const p = new ModelPricing();
    expect(p.getModelPricing('claude-opus-4-5')).toMatchObject({ input: 5.0, output: 25.0 });
    expect(p.getModelPricing('claude-haiku-4-5')).toMatchObject({ input: 1.0, output: 5.0 });
    expect(p.listModels()).not.toContain('default');
  });
});

describe('isFree (#1148)', () => {
  it("lists Ollama and LiteLLM's ollama_chat route as the free systems", () => {
    expect([...FREE_SYSTEMS]).toEqual(['ollama', 'ollama_chat']);
    expect(FREE_MODEL_PREFIXES).toEqual(['ollama/', 'ollama_chat/']);
  });

  it.each<[string, string | undefined, boolean]>([
    ['llama2', 'ollama', true],
    ['llama2', 'OLLAMA', true],
    ['anything', 'Ollama', true],
    ['ollama/llama2', undefined, true],
    ['ollama_chat/llama3.3', undefined, true],
    ['OLLAMA/llama2', 'litellm', true],
    ['llama2', undefined, false],
    ['llama3.3', 'ollama_chat', true],
    ['llama3.3', 'OLLAMA_CHAT', true],
    ['llama2', 'vllm', false],
    ['gpt-6-luna', 'openai', false],
    ['openrouter/ollama/llama2', undefined, false],
    ['ollama-llama2', undefined, false],
  ])('isFree(%s, %s) is %s', (model, system, want) => {
    expect(isFree(model, system)).toBe(want);
  });

  it('explicitRates holds only rates the user set (#1148 precedence)', () => {
    vi.spyOn(console, 'log').mockImplementation(() => {});
    const p = new ModelPricing();
    expect(p.explicitRates('claude-sonnet-5')).toBeUndefined(); // built-in only
    expect(p.explicitRates('llama3')).toBeUndefined();
    expect(p.explicitRates('default')).toBeUndefined();

    p.setRates('llama3', { input: 0.5, output: 1.5 });
    p.setRates('claude-sonnet-5', { input: 2.2, output: 11.0 });
    expect(p.explicitRates('llama3')).toMatchObject({ input: 0.5, output: 1.5, cacheRead: 0.05 });
    expect(p.explicitRates('us.anthropic.claude-sonnet-5')?.input).toBe(2.2); // normalized
    expect(new ModelPricing().explicitRates('llama3')).toBeUndefined(); // per instance

    ModelPricing.updatePricing('models-test-hosted-llama', 1.0, 2.0); // class-wide
    expect(new ModelPricing().explicitRates('models-test-hosted-llama')).toMatchObject({
      input: 1.0,
      output: 2.0,
    });
  });

  it('free systems are not priced models', () => {
    const p = new ModelPricing();
    expect(p.rates('llama2')).toBeUndefined();
    expect(p.maxRates()).toEqual({ input: 15.0, output: 75.0, cacheRead: 1.5, cacheWrite: 18.75 });
  });
});

describe('CostTracker.recordUsage', () => {
  it('records the cache breakdown on the cost', async () => {
    const tracker = new CostTracker();
    const cost = await tracker.recordUsage({
      sessionId: 's',
      agentName: 'a',
      model: 'global.anthropic.claude-opus-5-5',
      usage: usage({ promptTokens: M, cacheReadTokens: M, cacheCreationTokens: M }),
    });

    // Opus 5.5: $4 input, $0.20 cache read, $5 5m cache write.
    expect(cost.inputCost).toBeCloseTo(4.0, 9);
    expect(cost.cacheReadCost).toBeCloseTo(0.2, 9);
    expect(cost.cacheCreationCost).toBeCloseTo(5.0, 9);
    expect(cost.totalCost).toBeCloseTo(9.2, 9);
    expect(costToDict(cost)).toMatchObject({ cacheReadTokens: M, cacheCreationCost: 5.0 });
    expect(await tracker.getSessionCost('s')).toBeCloseTo(9.2, 9);
  });

  it('prices at explicit rates when given', async () => {
    const tracker = new CostTracker();
    const cost = await tracker.recordUsage({
      sessionId: 's',
      agentName: 'a',
      model: 'anything',
      usage: usage({ promptTokens: M, completionTokens: M }),
      rates: { input: 1.0, output: 2.0 },
    });
    expect(cost.totalCost).toBeCloseTo(3.0, 9);
  });

  it('uses the default price for an unknown model, with a warning', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const tracker = new CostTracker();
    const cost = await tracker.recordUsage({
      sessionId: 's',
      agentName: 'a',
      model: 'local-model',
      usage: usage({ promptTokens: M }),
    });
    expect(cost.totalCost).toBeCloseTo(0.01, 9);
    expect(warn).toHaveBeenCalledWith(expect.stringContaining("Unknown model 'local-model'"));
  });

  it('recordCost prices current Claude IDs and zeroes the cache fields', async () => {
    const tracker = new CostTracker();
    const cost = await tracker.recordCost({
      sessionId: 's',
      agentName: 'a',
      model: 'us.anthropic.claude-sonnet-5',
      inputTokens: M,
      outputTokens: M,
    });
    expect(cost.totalCost).toBeCloseTo(12.0, 9);
    expect(cost.cacheReadTokens).toBe(0);
    expect(cost.cacheCreationCost).toBe(0);
  });
});
