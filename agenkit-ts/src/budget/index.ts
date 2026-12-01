/**
 * Budget management for cost tracking and control.
 *
 * This package provides tools for tracking LLM costs and enforcing budgets,
 * essential for managing expenses in long-running autonomous agents.
 *
 * Classes:
 *   ModelPricing: Pricing data for LLM models (Claude list prices of 2026-11-30)
 *   normalizeModelId: Reduce Bedrock/Vertex/dated model IDs to a pricing key
 *   Cost: Single cost record interface
 *   CostTracker: Track costs per session, agent, and globally
 *   Storage: Abstract interface for cost storage backends
 *   MemoryStorage: In-memory cost storage implementation
 *   InMemoryStorage: Deprecated alias for MemoryStorage
 *   BudgetLimiter: Agent wrapper that enforces budgets and records each response's cost
 *
 * Example:
 *   import { BudgetLimiter, CostTracker } from '@agenkit/core';
 *
 *   // Enforce a $10 session budget; the limiter records each response's cost
 *   const tracker = new CostTracker();
 *   const limited = new BudgetLimiter(agent, tracker, {
 *     sessionLimit: 10.0,
 *     onBudgetExceeded: 'error',
 *   });
 *   await limited.process({ role: 'user', content: 'hi', metadata: { session_id: 'session-123' } });
 *
 *   // Get session cost
 *   const cost = await tracker.getSessionCost('session-123');
 *   console.log(`Session cost: $${cost.toFixed(2)}`);
 */

export { ModelPricing, ModelRates, UsageCost, costOfUsage, normalizeModelId } from './models';
export { Cost, costToDict, Storage, MemoryStorage, InMemoryStorage, CostTracker } from './tracker';
export {
  BudgetConfig,
  BudgetExceededError,
  BudgetWarning,
  BudgetLimiter,
  UnknownModelError,
  UnknownModelPolicy,
} from './limiter';
