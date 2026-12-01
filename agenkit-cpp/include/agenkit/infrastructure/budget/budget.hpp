#pragma once

/// @file budget.hpp
/// @brief Budget tracking and cost management system
///
/// The budget tracking system provides:
///
/// 1. **Cost Tracking** - Record and query LLM API costs
/// 2. **Model Pricing** - Centralized pricing database, with prompt-cache rates
/// 3. **Budget Analytics** - Statistics and cost breakdowns
/// 4. **Multi-level Queries** - Per-session, per-agent, and global costs
/// 5. **Budget Enforcement** - BudgetLimiter, an agent decorator
///
/// # Architecture
///
/// The system has four layers:
///
/// - **Models**: Data structures (CostRecord, ModelRates, PricingInfo, UsageStats)
/// - **Pricing**: Centralized pricing database with Bedrock/Vertex ID normalization
/// - **Tracker**: Recording and querying with flexible storage backends
/// - **Limiter**: BudgetLimiter, which records each response's real usage
///
/// # Enforcing a Budget
///
/// ```cpp
/// BudgetConfig config;
/// config.global_budget = 10.00;  // hard cap: action "error" is the default
/// auto limited = std::make_shared<BudgetLimiter>(llm_agent, tracker, config);
///
/// // Each response's metadata["usage"] is recorded at the price of
/// // metadata["model"]; once $10 is spent, calls fail with a
/// // BudgetExceededError. A model with no known price fails the call with
/// // UnknownModelError under a hard cap (after recording its usage at the
/// // highest known rates); price it with tracker->pricing()->set_rates().
/// auto result = limited->process(message).get();
/// ```
///
/// # Basic Usage
///
/// ```cpp
/// #include <agenkit/infrastructure/budget/budget.hpp>
///
/// // 1. Create components
/// auto pricing = std::make_shared<ModelPricing>();
/// auto tracker = std::make_shared<CostTracker>(pricing);
///
/// // 2. Record costs
/// tracker->record_cost(
///     "session-123",          // session_id
///     "my-agent",             // agent_name
///     "claude-sonnet-4",      // model
///     1000,                   // input_tokens
///     500                     // output_tokens
/// );
///
/// // 3. Query costs
/// double session_cost = tracker->get_session_cost("session-123");
/// double agent_cost = tracker->get_agent_cost("my-agent");
/// double global_cost = tracker->get_global_cost();
///
/// // 4. Get statistics
/// auto stats = tracker->get_statistics("session-123");
/// std::cout << "Total cost: $" << stats.total_cost << "\n";
/// std::cout << "Total tokens: " << stats.total_tokens << "\n";
/// ```
///
/// # Model Pricing
///
/// Pre-configured pricing (per 1M tokens):
///
/// **OpenAI (November 2025):**
/// - gpt-4o: $2.50 in / $10.00 out
/// - gpt-4-turbo: $10.00 in / $30.00 out
/// - gpt-3.5-turbo: $0.50 in / $1.50 out
/// - o3: $10.00 in / $40.00 out
/// - o3-mini: $1.10 in / $4.40 out
/// - gpt-6-luna: $0.10 in / $0.50 out / $0.01 cache read
///
/// **Anthropic (list prices, 2026-11-30; in / out / 5m cache write / cache read):**
/// - claude-opus-5-5: $4.00 / $20.00 / $5.00 / $0.20
/// - claude-sonnet-5: $2.00 / $10.00 / $2.50 / $0.20
/// - claude-haiku-5-5: $0.10 / $0.50 / $0.125 / $0.01, and $0.50 / $2.50 /
///   $0.625 / $0.05 above a 100,000-token prompt
/// - claude-opus-4 / 4-1: $15.00 / $75.00 / $18.75 / $1.50
/// - ...and the other current Claude models (see ModelPricing::list_models())
///
/// Bedrock and Vertex IDs (us.anthropic.claude-sonnet-5,
/// anthropic.claude-sonnet-4-5-20250929-v1:0, claude-opus-4-5@20251101) and
/// dated OpenAI IDs (gpt-4o-2024-08-06) resolve to their base model via
/// normalize_model_id(); an exact ID set with
/// ModelPricing::set_rates() takes precedence.
///
/// **Google (November 2025):**
/// - gemini-2.0-flash-exp: Free
/// - gemini-pro: $0.50 in / $1.50 out
/// - gemini-3.6-flash: $1.50 in / $7.50 out / $0.15 cache read (Google's
///   rate from 2027-01-01, so a cap never under-counts)
///
/// **Free systems:** BudgetLimiter records a response from a local model at
/// $0 and never raises UnknownModelError for it: its gen_ai_system metadata
/// is in FREE_SYSTEMS ("ollama", "ollama_chat"), or its model starts with one
/// of FREE_MODEL_PREFIXES ("ollama/", "ollama_chat/"). Rates set for the
/// model with ModelPricing::set_rates() still take precedence.
///
/// # Cost Analysis
///
/// ```cpp
/// // Get cost breakdown by model
/// auto breakdown = tracker->get_breakdown("session-123");
/// for (const auto& [model, cost] : breakdown) {
///     std::cout << model << ": $" << cost << "\n";
/// }
///
/// // Get top sessions
/// auto top_sessions = tracker->get_top_sessions(10);
/// for (const auto& [session_id, cost] : top_sessions) {
///     std::cout << session_id << ": $" << cost << "\n";
/// }
///
/// // Compare model costs
/// std::vector<std::string> models = {
///     "claude-haiku-3", "claude-sonnet-4", "claude-opus-4"
/// };
/// auto comparison = pricing->compare_models_detailed(models, 1000, 500);
/// ```
///
/// # Thinking Tokens
///
/// For models supporting extended reasoning (o3, Claude 4):
///
/// ```cpp
/// tracker->record_cost(
///     session_id,
///     agent_name,
///     "o3",
///     1000,      // input_tokens
///     500,       // output_tokens
///     3000       // thinking_tokens
/// );
/// ```
///
/// # Custom Storage
///
/// Implement CostStorage interface for custom backends:
///
/// ```cpp
/// class DatabaseCostStorage : public CostStorage {
/// public:
///     void store(const CostRecord& record) override {
///         // Store to database
///     }
///
///     std::vector<CostRecord> query(...) override {
///         // Query from database
///     }
/// };
///
/// auto storage = std::make_unique<DatabaseCostStorage>();
/// auto tracker = std::make_shared<CostTracker>(pricing, std::move(storage));
/// ```
///
/// # Thread Safety
///
/// All components are thread-safe:
/// - ModelPricing uses std::shared_mutex for concurrent reads
/// - CostTracker delegates to storage implementation
/// - InMemoryCostStorage uses std::shared_mutex
///
/// # Error Handling
///
/// All operations use exceptions for error handling:
/// - Unknown model names fall back to "default" pricing with a logged
///   warning (BudgetLimiter applies its UnknownModelPolicy instead)
/// - Empty queries return empty vectors
/// - Division by zero protected in statistics
///
/// # Performance Characteristics
///
/// | Operation             | InMemory      |
/// |-----------------------|---------------|
/// | record_cost           | O(1)          |
/// | get_session_cost      | O(n)          |
/// | get_agent_cost        | O(n)          |
/// | get_global_cost       | O(n)          |
/// | get_top_sessions      | O(n log n)    |
/// | get_statistics        | O(n)          |
///
/// Where n = total number of cost records
///
/// # Integration Points
///
/// Budget tracking integrates with:
/// - **Checkpointing**: Store cost metadata in checkpoints
/// - **Observability**: Log costs in traces
/// - **Middleware**: Track costs per request
/// - **Memory Systems**: Budget token usage

#include "agenkit/infrastructure/budget/models.hpp"
#include "agenkit/infrastructure/budget/pricing.hpp"
#include "agenkit/infrastructure/budget/tracker.hpp"
#include "agenkit/infrastructure/budget/limiter.hpp"
