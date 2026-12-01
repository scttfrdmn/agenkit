/**
 * Budget limiting middleware for cost control.
 *
 * Wraps an agent with budget enforcement: budgets are checked before each call
 * and the response's cost is recorded after it, so a hard cap stops the next
 * call once spending reaches it. Supports per-session, per-agent, and global
 * budgets with configurable actions when limits are reached.
 *
 * Modeled on the Go and Python BudgetLimiter implementations for cross-language
 * parity.
 *
 * Example:
 *   const tracker = new CostTracker();
 *   const limiter = new BudgetLimiter(myAgent, tracker, {
 *     sessionLimit: 10.00,
 *     onBudgetExceeded: 'error',
 *   });
 *   const response = await limiter.process(message);
 */

import { Agent, Message, METADATA_KEY_GEN_AI_SYSTEM } from '../core/interfaces';
import { usageFromMessage } from '../llm/usage';
import { ModelRates, isFree } from './models';
import { CostTracker } from './tracker';

/**
 * How {@link BudgetLimiter} prices a response from a model with no known price
 * (a free system's response, such as Ollama's, costs $0 unless you set rates
 * for its model, and never reaches this policy; see `isFree`):
 * - 'error': record the usage at the highest known rates
 *   (`ModelPricing.maxRates()`), then throw {@link UnknownModelError}.
 *   Default when onBudgetExceeded is 'error'.
 * - 'default_price': record at the "default" rates and log a warning. Default
 *   otherwise.
 * - 'max_known_price': record at the highest known rates and log a warning.
 */
export type UnknownModelPolicy = 'error' | 'default_price' | 'max_known_price';

const UNKNOWN_MODEL_POLICIES: readonly string[] = ['error', 'default_price', 'max_known_price'];

/** Rates for a free system's response: tokens are recorded, cost is $0. */
const FREE_RATES: ModelRates = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };

/**
 * Configuration for budget enforcement.
 */
export interface BudgetConfig {
  /** Maximum cost per session in USD (undefined = unlimited) */
  sessionLimit?: number;

  /** Maximum cost per agent across all sessions in USD (undefined = unlimited) */
  agentLimit?: number;

  /** Maximum global cost in USD (undefined = unlimited) */
  globalLimit?: number;

  /**
   * Fraction of budget at which a warning is issued (0–1, default 0.8).
   * Only applies when onBudgetExceeded is 'warning'.
   */
  warningThreshold?: number;

  /**
   * Action to take when a budget is exceeded:
   * - 'error': throw BudgetExceededError (default)
   * - 'warning': log a warning and continue
   * - 'switch_model': set metadata.model to switchToModel and continue
   */
  onBudgetExceeded?: 'error' | 'warning' | 'switch_model';

  /** Model to switch to when onBudgetExceeded is 'switch_model' */
  switchToModel?: string;

  /**
   * How to price a response from a model with no known price (see
   * {@link UnknownModelPolicy}). Undefined means 'error' when
   * onBudgetExceeded is 'error' (a hard cap must not silently price a model
   * at near zero) and 'default_price' otherwise.
   */
  unknownModelPolicy?: UnknownModelPolicy;
}

/**
 * Thrown when a budget is exceeded and onBudgetExceeded is 'error'.
 */
export class BudgetExceededError extends Error {
  constructor(
    message: string,
    public readonly level: 'session' | 'agent' | 'global',
    public readonly current: number,
    public readonly limit: number,
  ) {
    super(message);
    this.name = 'BudgetExceededError';
  }
}

/**
 * Thrown by a {@link BudgetLimiter} with unknownModelPolicy 'error' when a
 * response comes from a model with no known price.
 *
 * The call's usage has already been recorded at the highest known rates, so
 * the budget stays conservative. Price the model with
 * `tracker.pricing.setRates(model, rates)` to clear the error.
 */
export class UnknownModelError extends Error {
  constructor(public readonly model: string) {
    super(
      `budget: no price for model '${model}'; set one with tracker.pricing.setRates() ` +
        'or choose another unknownModelPolicy (its usage was recorded at the highest known rates)',
    );
    this.name = 'UnknownModelError';
  }
}

/**
 * Carries budget warning details when onBudgetExceeded is 'warning' and the
 * warningThreshold has been reached.
 */
export class BudgetWarning {
  constructor(
    public readonly level: 'session' | 'agent' | 'global',
    public readonly current: number,
    public readonly limit: number,
    public readonly threshold: number,
  ) {}

  toString(): string {
    const pct = Math.round((this.current / this.limit) * 100);
    return (
      `BudgetWarning[${this.level}]: $${this.current.toFixed(4)} / $${this.limit.toFixed(2)}` +
      ` (${pct}% — threshold ${Math.round(this.threshold * 100)}%)`
    );
  }
}

/**
 * Budget-enforcing agent wrapper.
 *
 * Checks budgets before each call to `process()`. On budget exceeded:
 * - 'error' action: throws BudgetExceededError
 * - 'warning' action: logs a warning and continues
 * - 'switch_model' action: adds/overwrites metadata.model and continues
 *
 * After each call it records the response's cost on the tracker, from the
 * usage the adapter put in `response.metadata` (read with `usageFromMessage`,
 * so both `prompt_tokens`/`completion_tokens` and `input_tokens`/`output_tokens`
 * are understood, nested under `usage` or flat), priced for
 * `response.metadata.model` including prompt-cache reads and writes. A
 * response without usage metadata records nothing.
 *
 * Rates are chosen in this order (#1148):
 * 1. rates you set for the model (`tracker.pricing.setRates()` or
 *    `ModelPricing.updatePricing()`; see `ModelPricing.explicitRates`);
 * 2. $0 for a free system: `gen_ai_system` metadata `ollama`, or a LiteLLM
 *    `ollama/` or `ollama_chat/` model ID (see `isFree`). Its tokens are still
 *    recorded and it never throws {@link UnknownModelError};
 * 3. the built-in price table;
 * 4. the unknownModelPolicy.
 *
 * So a paid, hosted Ollama-compatible endpoint is charged once you price its
 * model.
 *
 * **Behaviour change (#1131):** the limiter used to record nothing, so a
 * caller had to call `tracker.recordCost()` by hand for budgets to move. It now
 * records every response itself. If you also record those responses by hand,
 * remove that call, or each response is counted twice.
 *
 * Example:
 *   const tracker = new CostTracker();
 *   const limiter = new BudgetLimiter(myAgent, tracker, {
 *     sessionLimit: 5.00,
 *     onBudgetExceeded: 'error',
 *   });
 *
 *   try {
 *     const response = await limiter.process(message);
 *   } catch (e) {
 *     if (e instanceof BudgetExceededError) {
 *       console.log(`Budget exceeded: ${e.message}`);
 *     }
 *   }
 */
export class BudgetLimiter implements Agent {
  private readonly action: 'error' | 'warning' | 'switch_model';
  private readonly warningThreshold: number;
  private readonly unknownModelPolicy: UnknownModelPolicy;

  constructor(
    private readonly agent: Agent,
    private readonly tracker: CostTracker,
    private readonly config: BudgetConfig,
  ) {
    this.action = config.onBudgetExceeded ?? 'error';
    this.warningThreshold = config.warningThreshold ?? 0.8;

    if (this.action === 'switch_model' && !config.switchToModel) {
      throw new Error("switchToModel is required when onBudgetExceeded is 'switch_model'");
    }

    const policy =
      config.unknownModelPolicy ?? (this.action === 'error' ? 'error' : 'default_price');
    if (!UNKNOWN_MODEL_POLICIES.includes(policy)) {
      throw new Error(
        `unknownModelPolicy must be 'error', 'default_price' or 'max_known_price', got: ${policy}`,
      );
    }
    this.unknownModelPolicy = policy;
  }

  get name(): string {
    return this.agent.name;
  }

  /**
   * Process a message with budget enforcement.
   *
   * Extracts session_id from message.metadata when present. Checks configured
   * budget limits before forwarding to the wrapped agent, then records the
   * response's cost (see the class description). Don't also record the
   * response with `tracker.recordCost()`: that counts it twice.
   *
   * @throws BudgetExceededError when limit exceeded and action is 'error'
   * @throws UnknownModelError when the response's model has no known price and
   *   unknownModelPolicy is 'error' (its cost is recorded first)
   */
  async process(message: Message): Promise<Message> {
    const sessionId = (message.metadata?.['session_id'] as string) ?? 'default';
    const agentName = this.agent.name;

    await this.checkBudgets(sessionId, agentName, message);

    const response = await this.agent.process(message);

    try {
      await this.recordResponseCost(sessionId, agentName, response);
    } catch (e) {
      if (e instanceof UnknownModelError) {
        throw e;
      }
      console.warn(`WARNING: Failed to record cost: ${e instanceof Error ? e.message : String(e)}`);
    }

    return response;
  }

  /**
   * Record the cost of a response's token usage.
   *
   * The model ID is `response.metadata.model`, else "unknown". Rates you set
   * win, then a free system costs $0, then the built-in table; any other model
   * is handled by the unknownModelPolicy (see the class description).
   *
   * @throws UnknownModelError after recording, when the policy is 'error' and
   *   the model has no known price
   */
  private async recordResponseCost(
    sessionId: string,
    agentName: string,
    response: Message,
  ): Promise<void> {
    const [usage, ok] = usageFromMessage(response);
    if (!ok) {
      return;
    }

    const meta = response.metadata ?? {};
    const model =
      typeof meta['model'] === 'string' && meta['model'] !== '' ? meta['model'] : 'unknown';
    const metadata: Record<string, unknown> = { model };
    const messageId = meta['message_id'] ?? meta['id'];
    if (messageId !== undefined) {
      metadata['message_id'] = messageId;
    }

    const pricing = this.tracker.pricing;
    const policy = this.unknownModelPolicy;
    const system = meta[METADATA_KEY_GEN_AI_SYSTEM];
    const free = isFree(model, typeof system === 'string' ? system : undefined);
    let rates = pricing.explicitRates(model) ?? (free ? FREE_RATES : pricing.rates(model));
    const known = rates !== undefined;
    if (!rates) {
      metadata['unknown_model_policy'] = policy;
      rates = policy === 'default_price' ? pricing.defaultRates() : pricing.maxRates();
      if (policy !== 'error') {
        console.warn(`WARNING: Unknown model '${model}', recording cost with ${policy} pricing`);
      }
    }

    await this.tracker.recordUsage({ sessionId, agentName, model, usage, rates, metadata });
    if (!known && policy === 'error') {
      throw new UnknownModelError(model);
    }
  }

  /**
   * Return remaining budget for the given session and agent.
   *
   * A `null` value means unlimited (no limit configured).
   */
  async getRemainingBudget(
    sessionId = 'default',
    agentName?: string,
  ): Promise<Record<string, number | null>> {
    const name = agentName ?? this.agent.name;
    const result: Record<string, number | null> = {
      session: null,
      agent: null,
      global: null,
    };

    if (this.config.sessionLimit !== undefined) {
      const current = await this.tracker.getSessionCost(sessionId);
      result['session'] = Math.max(0, this.config.sessionLimit - current);
    }

    if (this.config.agentLimit !== undefined) {
      const current = await this.tracker.getAgentCost(name);
      result['agent'] = Math.max(0, this.config.agentLimit - current);
    }

    if (this.config.globalLimit !== undefined) {
      const current = await this.tracker.getGlobalCost();
      result['global'] = Math.max(0, this.config.globalLimit - current);
    }

    return result;
  }

  private async checkBudgets(
    sessionId: string,
    agentName: string,
    message: Message,
  ): Promise<void> {
    if (this.config.sessionLimit !== undefined) {
      const current = await this.tracker.getSessionCost(sessionId);
      if (current >= this.config.sessionLimit) {
        await this.handleExceeded(
          'session',
          current,
          this.config.sessionLimit,
          message,
        );
      } else if (
        this.action === 'warning' &&
        current / this.config.sessionLimit >= this.warningThreshold
      ) {
        const warning = new BudgetWarning(
          'session',
          current,
          this.config.sessionLimit,
          this.warningThreshold,
        );
        console.warn(warning.toString());
      }
    }

    if (this.config.agentLimit !== undefined) {
      const current = await this.tracker.getAgentCost(agentName);
      if (current >= this.config.agentLimit) {
        await this.handleExceeded(
          'agent',
          current,
          this.config.agentLimit,
          message,
        );
      } else if (
        this.action === 'warning' &&
        current / this.config.agentLimit >= this.warningThreshold
      ) {
        const warning = new BudgetWarning(
          'agent',
          current,
          this.config.agentLimit,
          this.warningThreshold,
        );
        console.warn(warning.toString());
      }
    }

    if (this.config.globalLimit !== undefined) {
      const current = await this.tracker.getGlobalCost();
      if (current >= this.config.globalLimit) {
        await this.handleExceeded(
          'global',
          current,
          this.config.globalLimit,
          message,
        );
      } else if (
        this.action === 'warning' &&
        current / this.config.globalLimit >= this.warningThreshold
      ) {
        const warning = new BudgetWarning(
          'global',
          current,
          this.config.globalLimit,
          this.warningThreshold,
        );
        console.warn(warning.toString());
      }
    }
  }

  private async handleExceeded(
    level: 'session' | 'agent' | 'global',
    current: number,
    limit: number,
    message: Message,
  ): Promise<void> {
    const msg = `${level} budget $${limit.toFixed(2)} exceeded (current: $${current.toFixed(4)})`;

    switch (this.action) {
      case 'error':
        throw new BudgetExceededError(msg, level, current, limit);
      case 'warning':
        console.warn(`WARNING: Budget exceeded: ${msg}`);
        break;
      case 'switch_model':
        console.info(`INFO: Budget threshold reached: ${msg}, switching to ${this.config.switchToModel}`);
        if (!message.metadata) {
          (message as { metadata: Record<string, unknown> }).metadata = {};
        }
        message.metadata!['model'] = this.config.switchToModel;
        break;
    }
  }
}
