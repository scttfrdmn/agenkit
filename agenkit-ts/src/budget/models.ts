/**
 * Model pricing data for LLM cost tracking.
 *
 * Rates are per 1 million tokens. Claude prices are Anthropic's first-party
 * list prices as published on 2026-11-30
 * (https://platform.claude.com/docs/en/about-claude/pricing).
 */

import { Usage } from '../llm/usage';

/**
 * Price of one model, in dollars per 1 million tokens.
 *
 * `cacheRead` and `cacheWrite` price prompt-cache hits and 5-minute cache
 * writes (Anthropic, including Anthropic models on Bedrock). When omitted they
 * are derived from `input` with the standard multipliers: 0.1x for reads,
 * 1.25x for writes. One-hour cache writes cost more (2x) and cannot be told
 * apart in reported usage, so they are priced as 5-minute writes.
 *
 * `longContext`, when set, replaces all rates for a request whose prompt
 * (input + cache read + cache write tokens) exceeds `longContextThreshold`.
 * Claude Haiku 5.5 is priced this way above 100,000 prompt tokens.
 */
export interface ModelRates {
  input: number;
  output: number;
  cacheRead?: number;
  cacheWrite?: number;
  longContextThreshold?: number;
  longContext?: ModelRates;
}

/** Per-category cost of one request, in dollars. */
export interface UsageCost {
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
  total: number;
}

/** Return `rates` with derived cache rates filled in (long-context tier too). */
function effective(rates: ModelRates): ModelRates {
  return {
    ...rates,
    cacheRead: rates.cacheRead ?? rates.input * 0.1,
    cacheWrite: rates.cacheWrite ?? rates.input * 1.25,
    ...(rates.longContext ? { longContext: effective(rates.longContext) } : {}),
  };
}

/**
 * Price one request's usage at `rates`.
 *
 * Prompt tokens are taken to exclude cache tokens, as Anthropic and Bedrock
 * report them. The long-context tier applies when input + cache read + cache
 * write tokens exceed `longContextThreshold`.
 *
 * Example:
 *   const rates = new ModelPricing().rates('claude-sonnet-5')!;
 *   costOfUsage(rates, usage).total;
 */
export function costOfUsage(rates: ModelRates, usage: Usage): UsageCost {
  const prompt = usage.promptTokens + usage.cacheReadTokens + usage.cacheCreationTokens;
  const threshold = rates.longContextThreshold ?? 0;
  const r = effective(
    rates.longContext && threshold > 0 && prompt > threshold ? rates.longContext : rates,
  );
  const perToken = (tokens: number, price: number): number => (tokens / 1_000_000) * price;
  const cost = {
    input: perToken(usage.promptTokens, r.input),
    output: perToken(usage.completionTokens, r.output),
    cacheRead: perToken(usage.cacheReadTokens, r.cacheRead ?? 0),
    cacheWrite: perToken(usage.cacheCreationTokens, r.cacheWrite ?? 0),
  };
  return { ...cost, total: cost.input + cost.output + cost.cacheRead + cost.cacheWrite };
}

// Trailing snapshot date (claude-sonnet-4-20250514), Bedrock model version
// (-v1:0, -v2) and OpenAI dated snapshot (gpt-4o-2024-08-06).
const DATE_SUFFIX = /-\d{8}$/;
const VERSION_SUFFIX = /-v\d+(:\d+)?$/;
const OPENAI_DATE_SUFFIX = /-\d{4}-\d{2}-\d{2}$/;
const ANTHROPIC_PREFIX = 'anthropic.';

/**
 * Reduce a provider-specific model ID to the base model name used as a
 * pricing key.
 *
 * Strips, in order: an ARN prefix (keeping the part after the last `/`), a
 * Vertex `@version` suffix, anything up to and including a Bedrock
 * `anthropic.` provider prefix (which also removes geo prefixes such as `us.`,
 * `eu.`, `apac.` and `global.`), a Bedrock version suffix such as `-v1:0`, a
 * trailing 8-digit snapshot date, and a trailing OpenAI `-YYYY-MM-DD` snapshot
 * date (the OpenAI adapters report the dated served ID). Mirrors Go's
 * `budget.NormalizeModelID`, plus the OpenAI date rule.
 *
 * Example:
 *   normalizeModelId('us.anthropic.claude-sonnet-5');              // 'claude-sonnet-5'
 *   normalizeModelId('anthropic.claude-sonnet-4-5-20250929-v1:0'); // 'claude-sonnet-4-5'
 *   normalizeModelId('claude-opus-4-5@20251101');                  // 'claude-opus-4-5'
 *   normalizeModelId('gpt-4o-2024-08-06');                         // 'gpt-4o'
 */
export function normalizeModelId(id: string): string {
  let out = id.trim();
  if (out.startsWith('arn:')) {
    const slash = out.lastIndexOf('/');
    if (slash >= 0) {
      out = out.slice(slash + 1);
    }
  }
  const at = out.indexOf('@');
  if (at >= 0) {
    out = out.slice(0, at);
  }
  const marker = out.indexOf(ANTHROPIC_PREFIX);
  if (marker >= 0) {
    out = out.slice(marker + ANTHROPIC_PREFIX.length);
  }
  return out.replace(VERSION_SUFFIX, '').replace(DATE_SUFFIX, '').replace(OPENAI_DATE_SUFFIX, '');
}

/** Rates for a Claude model with an explicit cache price list. */
function claude(input: number, output: number, cacheWrite: number, cacheRead: number): ModelRates {
  return { input, output, cacheWrite, cacheRead };
}

/** Key of the fallback rates; never a known model. */
const DEFAULT_KEY = 'default';

/**
 * GenAI systems whose responses cost nothing: local inference servers (#1148).
 * `ollama_chat` is the system `LiteLLMAdapter` reports for LiteLLM's
 * `ollama_chat/` route.
 *
 * A response is free when its `gen_ai_system` metadata
 * (`METADATA_KEY_GEN_AI_SYSTEM`) is one of these, compared case-insensitively,
 * or when its model ID starts with one of {@link FREE_MODEL_PREFIXES}. Rates
 * the user sets for a model still win (see {@link ModelPricing.explicitRates}).
 * #1152 will generate this list from specs/pricing.json.
 */
export const FREE_SYSTEMS: ReadonlySet<string> = new Set(['ollama', 'ollama_chat']);

/** LiteLLM model-ID route prefixes for free systems, as in `ollama/llama2`. */
export const FREE_MODEL_PREFIXES: readonly string[] = ['ollama/', 'ollama_chat/'];

/**
 * Whether a response from `system` reporting `model` is free (#1148): the
 * system is in {@link FREE_SYSTEMS}, or the model ID has a LiteLLM route prefix
 * in {@link FREE_MODEL_PREFIXES}. Both comparisons ignore case.
 *
 * Example:
 *   isFree('llama2', 'ollama');      // true
 *   isFree('ollama/llama2');         // true
 *   isFree('gpt-6-luna', 'openai');  // false
 */
export function isFree(model: string, system?: string): boolean {
  if (system !== undefined && FREE_SYSTEMS.has(system.toLowerCase())) {
    return true;
  }
  const id = model.toLowerCase();
  return FREE_MODEL_PREFIXES.some((prefix) => id.startsWith(prefix));
}

/**
 * Pricing data for LLM models.
 *
 * All prices are per 1 million tokens. Model IDs are matched exactly first,
 * then after {@link normalizeModelId}, so Bedrock inference-profile IDs such as
 * `us.anthropic.claude-sonnet-5` and dated IDs such as
 * `claude-sonnet-4-20250514` resolve to their base model. Bedrock and other
 * cloud platforms set their own prices (regional and multi-region Bedrock
 * endpoints for Claude 4.5 and later cost about 10% more than global ones);
 * call {@link ModelPricing.setRates} with the exact ID you use when the list
 * price is not what you pay.
 *
 * Example:
 *   const pricing = new ModelPricing();
 *   const cost = pricing.calculate('claude-sonnet-5', 10000, 'input');
 *   console.log(`Cost: $${cost.toFixed(4)}`);
 *   // Cost: $0.0200
 */
export class ModelPricing {
  // Shared price table (per 1M tokens). updatePricing() writes here.
  private static readonly PRICING = new Map<string, ModelRates>([
    // OpenAI
    ['gpt-6-luna', { input: 0.1, output: 0.5, cacheRead: 0.01 }],
    ['gpt-4o', { input: 2.5, output: 10.0 }],
    ['gpt-4-turbo', { input: 10.0, output: 30.0 }],
    ['gpt-3.5-turbo', { input: 0.5, output: 1.5 }],
    ['o3', { input: 5.0, output: 15.0 }],
    ['o3-mini', { input: 1.0, output: 3.0 }],

    // Anthropic: input, output, 5m cache write, cache read
    ['claude-fable-5-2', claude(8.0, 40.0, 10.0, 0.2)],
    ['claude-mythos-5-2', claude(8.0, 40.0, 10.0, 0.2)],
    ['claude-fable-5-1', claude(10.0, 50.0, 12.5, 0.25)],
    ['claude-mythos-5-1', claude(10.0, 50.0, 12.5, 0.25)],
    ['claude-fable-5', claude(10.0, 50.0, 12.5, 1.0)],
    ['claude-mythos-5', claude(10.0, 50.0, 12.5, 1.0)],
    ['claude-opus-5-5', claude(4.0, 20.0, 5.0, 0.2)],
    ['claude-opus-5', claude(5.0, 25.0, 6.25, 0.5)],
    ['claude-opus-4-8', claude(5.0, 25.0, 6.25, 0.5)],
    ['claude-opus-4-7', claude(5.0, 25.0, 6.25, 0.5)],
    ['claude-opus-4-6', claude(5.0, 25.0, 6.25, 0.5)],
    ['claude-opus-4-5', claude(5.0, 25.0, 6.25, 0.5)],
    ['claude-opus-4-1', claude(15.0, 75.0, 18.75, 1.5)],
    ['claude-opus-4', claude(15.0, 75.0, 18.75, 1.5)],
    ['claude-opus-4-0', claude(15.0, 75.0, 18.75, 1.5)],
    ['claude-sonnet-5-5', claude(2.0, 10.0, 2.5, 0.1)],
    ['claude-sonnet-5', claude(2.0, 10.0, 2.5, 0.2)],
    ['claude-sonnet-4-6', claude(3.0, 15.0, 3.75, 0.3)],
    ['claude-sonnet-4-5', claude(3.0, 15.0, 3.75, 0.3)],
    ['claude-sonnet-4.5', claude(3.0, 15.0, 3.75, 0.3)],
    ['claude-sonnet-4', claude(3.0, 15.0, 3.75, 0.3)],
    ['claude-sonnet-4-0', claude(3.0, 15.0, 3.75, 0.3)],
    [
      'claude-haiku-5-5',
      {
        ...claude(0.1, 0.5, 0.125, 0.01),
        longContextThreshold: 100_000,
        longContext: claude(0.5, 2.5, 0.625, 0.05),
      },
    ],
    ['claude-haiku-4-5', claude(1.0, 5.0, 1.25, 0.1)],
    ['claude-haiku-3', { input: 0.25, output: 1.25 }],

    // Google
    // Google's rates from 2027-01-01 (0.75/3.75 until then): a hard cap never under-counts.
    ['gemini-3.6-flash', { input: 1.5, output: 7.5, cacheRead: 0.15 }],
    ['gemini-2.0-flash-exp', { input: 0.0, output: 0.0 }], // Free tier
    ['gemini-pro', { input: 0.5, output: 1.5 }],

    // Generic fallback, used only for unknown models (see BudgetLimiter's
    // unknownModelPolicy)
    [DEFAULT_KEY, { input: 0.01, output: 0.01 }],
  ]);

  // Shared-table keys written by updatePricing() rather than the list above.
  private static readonly UPDATED = new Set<string>();

  // Per-instance rates from setRates(); checked before the shared table.
  private readonly overrides = new Map<string, ModelRates>();

  /** Rates stored under exactly `key` (instance overrides first), if any. */
  private exact(key: string): ModelRates | undefined {
    if (key === DEFAULT_KEY) {
      return undefined;
    }
    return this.overrides.get(key) ?? ModelPricing.PRICING.get(key);
  }

  /** Rates the user set under exactly `key`: setRates(), then updatePricing(). */
  private userSet(key: string): ModelRates | undefined {
    if (key === DEFAULT_KEY) {
      return undefined;
    }
    const updated = ModelPricing.UPDATED.has(key) ? ModelPricing.PRICING.get(key) : undefined;
    return this.overrides.get(key) ?? updated;
  }

  /**
   * Return the rates the user set explicitly for a model, with derived cache
   * rates filled in, or `undefined` if the user set none. Explicit rates come
   * from {@link ModelPricing.setRates} on this instance or the class-wide
   * {@link ModelPricing.updatePricing}; the built-in list never counts.
   * Matching is as for {@link ModelPricing.rates}.
   *
   * `BudgetLimiter` checks these before the free-systems rule (#1148), so a
   * paid, hosted Ollama-compatible endpoint is charged the rates you set.
   *
   * Example:
   *   const p = new ModelPricing();
   *   p.explicitRates('claude-sonnet-5');            // undefined: built-in only
   *   p.setRates('llama3', { input: 0.5, output: 1.5 });
   *   p.explicitRates('llama3')?.input;              // 0.5
   */
  explicitRates(model: string): ModelRates | undefined {
    const found = this.userSet(model) ?? this.userSet(normalizeModelId(model));
    return found ? effective(found) : undefined;
  }

  /**
   * Return the rates for a model, with derived cache rates filled in, or
   * `undefined` if the model is unknown.
   *
   * Matching is exact first, then by {@link normalizeModelId}. `"default"` is
   * never a known model.
   *
   * Example:
   *   new ModelPricing().rates('us.anthropic.claude-sonnet-5')?.input; // 2
   */
  rates(model: string): ModelRates | undefined {
    const found = this.exact(model) ?? this.exact(normalizeModelId(model));
    return found ? effective(found) : undefined;
  }

  /** Rates used for unknown models under the `default_price` policy. */
  defaultRates(): ModelRates {
    return effective(ModelPricing.PRICING.get(DEFAULT_KEY) ?? { input: 0.01, output: 0.01 });
  }

  /**
   * Highest effective rate of any known model, per category, long-context
   * tiers included. Used to price unknown models conservatively.
   */
  maxRates(): ModelRates {
    const out = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };
    const consider = (r: ModelRates): void => {
      const e = effective(r);
      out.input = Math.max(out.input, e.input);
      out.output = Math.max(out.output, e.output);
      out.cacheRead = Math.max(out.cacheRead, e.cacheRead ?? 0);
      out.cacheWrite = Math.max(out.cacheWrite, e.cacheWrite ?? 0);
    };
    for (const table of [ModelPricing.PRICING, this.overrides]) {
      for (const [model, r] of table) {
        if (model === DEFAULT_KEY) {
          continue;
        }
        consider(r);
        if (r.longContext) {
          consider(r.longContext);
        }
      }
    }
    return out;
  }

  /**
   * Set the full rates for a model ID on this instance, including cache
   * prices. An exact ID takes precedence over normalized matching, so this is
   * how to price a Bedrock inference profile, an application inference profile
   * ARN, or any model not in the default table. Omitted cache prices are
   * derived from `input`. Unlike the class-wide {@link ModelPricing.updatePricing},
   * this affects only this instance (for example, one `CostTracker`'s
   * `pricing`).
   *
   * Example:
   *   tracker.pricing.setRates('us.anthropic.claude-sonnet-5', {
   *     input: 2.2, output: 11.0, cacheWrite: 2.75, cacheRead: 0.22,
   *   });
   */
  setRates(model: string, rates: ModelRates): void {
    this.overrides.set(model, { ...rates });
  }

  /**
   * Calculate cost for tokens.
   *
   * Unknown models use the "default" rates and log a warning; use
   * {@link ModelPricing.rates} to tell whether a model is known.
   *
   * Example:
   *   const pricing = new ModelPricing();
   *   const cost = pricing.calculate('claude-opus-5', 100000, 'input');
   *   console.log(`$${cost.toFixed(2)}`);
   *   // $0.50
   */
  calculate(model: string, tokens: number, direction: 'input' | 'output'): number {
    if (direction !== 'input' && direction !== 'output') {
      throw new Error(`direction must be 'input' or 'output', got: ${direction}`);
    }

    let rates = this.rates(model);
    if (!rates) {
      console.warn(`Unknown model '${model}', using default pricing`);
      rates = this.defaultRates();
    }

    const pricePerMillion = direction === 'input' ? rates.input : rates.output;
    return (tokens / 1_000_000) * pricePerMillion;
  }

  /**
   * Get pricing for specific model.
   *
   * Returns input, output, cache read and cache write prices per 1M tokens, or
   * undefined if the model is unknown. Matching is as for
   * {@link ModelPricing.rates}.
   *
   * Example:
   *   const pricing = new ModelPricing();
   *   const rates = pricing.getModelPricing('claude-sonnet-5');
   *   console.log(rates);
   *   // { input: 2, output: 10, cacheRead: 0.2, cacheWrite: 2.5 }
   */
  getModelPricing(
    model: string,
  ): { input: number; output: number; cacheRead: number; cacheWrite: number } | undefined {
    const r = this.rates(model);
    if (!r) {
      return undefined;
    }
    return {
      input: r.input,
      output: r.output,
      cacheRead: r.cacheRead ?? 0,
      cacheWrite: r.cacheWrite ?? 0,
    };
  }

  /**
   * List all supported models (excluding "default").
   *
   * Example:
   *   const pricing = new ModelPricing();
   *   const models = pricing.listModels();
   *   console.log(models.includes('claude-sonnet-5'));
   *   // true
   */
  listModels(): string[] {
    const models = new Set([...ModelPricing.PRICING.keys(), ...this.overrides.keys()]);
    models.delete(DEFAULT_KEY);
    return [...models];
  }

  /**
   * Update input and output pricing for a model on every instance (for
   * testing or custom deployments). Cache prices are derived from the input
   * price; use {@link ModelPricing.setRates} to set them explicitly on one
   * instance.
   *
   * Example:
   *   ModelPricing.updatePricing('custom-model', 1.0, 5.0);
   *   const pricing = new ModelPricing();
   *   const cost = pricing.calculate('custom-model', 1000000, 'output');
   *   console.log(`$${cost.toFixed(2)}`);
   *   // $5.00
   */
  static updatePricing(model: string, inputPrice: number, outputPrice: number): void {
    ModelPricing.PRICING.set(model, { input: inputPrice, output: outputPrice });
    ModelPricing.UPDATED.add(model);
    console.log(`Updated pricing for ${model}: $${inputPrice}/M input, $${outputPrice}/M output`);
  }

  /**
   * Estimate cost for a conversation.
   *
   * Example:
   *   const pricing = new ModelPricing();
   *   const cost = pricing.estimateConversationCost(
   *     'claude-sonnet-5',
   *     100,
   *     1000,
   *     500,
   *   );
   *   console.log(`Estimated: $${cost.toFixed(2)}`);
   *   // Estimated: $0.70
   */
  estimateConversationCost(
    model: string,
    numTurns: number,
    avgInputTokens: number,
    avgOutputTokens: number,
  ): number {
    const totalInput = numTurns * avgInputTokens;
    const totalOutput = numTurns * avgOutputTokens;

    const inputCost = this.calculate(model, totalInput, 'input');
    const outputCost = this.calculate(model, totalOutput, 'output');

    return inputCost + outputCost;
  }

  /**
   * Compare costs across different models.
   *
   * Example:
   *   const pricing = new ModelPricing();
   *   const comparison = pricing.compareModels(
   *     ['claude-haiku-4-5', 'claude-sonnet-5', 'claude-opus-5-5'],
   *     100000,
   *     50000,
   *   );
   *   for (const [model, cost] of Object.entries(comparison).sort((a, b) => a[1] - b[1])) {
   *     console.log(`${model}: $${cost.toFixed(2)}`);
   *   }
   *   // claude-haiku-4-5: $0.35
   *   // claude-sonnet-5: $0.70
   *   // claude-opus-5-5: $1.40
   */
  compareModels(
    models: string[],
    inputTokens: number,
    outputTokens: number,
  ): Record<string, number> {
    const costs: Record<string, number> = {};

    for (const model of models) {
      const inputCost = this.calculate(model, inputTokens, 'input');
      const outputCost = this.calculate(model, outputTokens, 'output');
      costs[model] = inputCost + outputCost;
    }

    return costs;
  }
}
