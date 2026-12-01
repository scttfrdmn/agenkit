#pragma once

#include <chrono>
#include <cstdint>
#include <map>
#include <memory>
#include <optional>
#include <string>
#include <vector>
#include <nlohmann/json.hpp>

#include "agenkit/adapters/usage.hpp"

namespace agenkit {
namespace infrastructure {
namespace budget {

/// Cost record - Immutable record of single API call cost
///
/// Tracks token usage and calculated costs for one LLM API call.
/// All costs in USD.
struct CostRecord {
    /// Unique record identifier (UUID v4)
    std::string record_id;

    /// Session identifier (groups related interactions)
    std::string session_id;

    /// Agent name/identifier
    std::string agent_name;

    /// Model name (e.g., "claude-sonnet-4", "gpt-4")
    std::string model;

    /// Timestamp (UTC)
    std::chrono::system_clock::time_point timestamp;

    /// Input/prompt tokens, excluding prompt-cache tokens
    int input_tokens = 0;

    /// Output/completion tokens
    int output_tokens = 0;

    /// Thinking tokens (for o3, Claude extended thinking)
    int thinking_tokens = 0;

    /// Input cost in USD
    double input_cost = 0.0;

    /// Output cost in USD
    double output_cost = 0.0;

    /// Thinking cost in USD
    double thinking_cost = 0.0;

    /// Total cost in USD (input + output + thinking + cache read + cache write)
    double total_cost = 0.0;

    /// Optional metadata (message_id, endpoint, etc.)
    std::optional<nlohmann::json> metadata;

    /// Prompt tokens served from a provider prompt cache
    int cache_read_tokens = 0;

    /// Prompt tokens written to a provider prompt cache
    int cache_creation_tokens = 0;

    /// Cache read cost in USD
    double cache_read_cost = 0.0;

    /// Cache write cost in USD
    double cache_creation_cost = 0.0;

    /// Get total token count (input + output + thinking; cache tokens are
    /// reported separately in cache_read_tokens and cache_creation_tokens)
    int total_tokens() const {
        return input_tokens + output_tokens + thinking_tokens;
    }

    /// Serialize to JSON
    nlohmann::json to_json() const;

    /// Deserialize from JSON
    static CostRecord from_json(const nlohmann::json& j);

    /// Generate UUID v4
    static std::string generate_uuid();
};

/// Cost of one request by category, in USD
struct UsageCost {
    double input = 0.0;
    double output = 0.0;
    double cache_read = 0.0;
    double cache_write = 0.0;

    /// Sum of all categories
    double total() const {
        return input + output + cache_read + cache_write;
    }
};

/// Price of one model, in USD per 1 million tokens
///
/// cache_read and cache_write price prompt-cache hits and 5-minute cache
/// writes (Anthropic, including Anthropic models on Bedrock). Zero means
/// "derive from input" using the standard multipliers: 0.1x for reads, 1.25x
/// for writes. One-hour cache writes cost more (2x) and cannot be told apart
/// in reported usage, so they are priced as 5-minute writes.
///
/// long_context, when set, replaces all rates for a request whose prompt
/// (input + cache read + cache write tokens) exceeds long_context_threshold.
/// Claude Haiku 5.5 is priced this way above 100,000 prompt tokens.
struct ModelRates {
    double input = 0.0;
    double output = 0.0;
    double cache_read = 0.0;
    double cache_write = 0.0;

    std::int64_t long_context_threshold = 0;
    std::shared_ptr<const ModelRates> long_context;

    /// These rates with derived cache rates filled in
    ModelRates effective() const;

    /// Price one request's usage. Prompt tokens are taken to exclude cache
    /// tokens, as Anthropic and Bedrock report them.
    UsageCost cost(const adapters::Usage& usage) const;
};

/// Model pricing information
struct PricingInfo {
    /// Model name
    std::string model;

    /// Provider name (openai, anthropic, google)
    std::string provider;

    /// Input cost per million tokens (USD)
    double input_cost_per_million = 0.0;

    /// Output cost per million tokens (USD)
    double output_cost_per_million = 0.0;

    /// Optional metadata
    std::optional<nlohmann::json> metadata;

    /// Cache read cost per million tokens (USD)
    double cache_read_cost_per_million = 0.0;

    /// 5-minute cache write cost per million tokens (USD)
    double cache_write_cost_per_million = 0.0;
};

/// Usage statistics
struct UsageStats {
    /// Total cost in USD
    double total_cost;

    /// Total number of requests
    int total_requests;

    /// Total input tokens
    int total_input_tokens;

    /// Total output tokens
    int total_output_tokens;

    /// Total thinking tokens
    int total_thinking_tokens;

    /// Total tokens (input + output + thinking)
    int total_tokens;

    /// Average cost per request
    double avg_cost_per_request;

    /// Average tokens per request
    double avg_tokens_per_request;

    /// Cost breakdown by model (optional)
    std::optional<std::map<std::string, double>> by_model;

    /// Serialize to JSON
    nlohmann::json to_json() const;
};

/// Model cost comparison result
struct ModelComparison {
    std::string model;
    double estimated_cost;
    double cost_difference;  // relative to cheapest
    double cost_ratio;       // relative to cheapest (1.0 = cheapest)
};

/// How a BudgetLimiter prices a response from a model with no known price
enum class UnknownModelPolicy {
    /// Record the usage at the highest known rates (ModelPricing::max_rates),
    /// then fail the call with UnknownModelError. Default when action is "error".
    Error,
    /// Record the usage at the "default" rates and log a warning. Default
    /// otherwise.
    DefaultPrice,
    /// Record the usage at the highest known rates and log a warning.
    MaxKnownPrice,
};

/// "error", "default_price" or "max_known_price"
std::string to_string(UnknownModelPolicy policy);

/// Budget configuration (see BudgetLimiter)
struct BudgetConfig {
    /// Per-session budget in USD (optional)
    std::optional<double> session_budget;

    /// Per-agent budget in USD (optional)
    std::optional<double> agent_budget;

    /// Global budget in USD (optional)
    std::optional<double> global_budget;

    /// Action when a budget is exceeded: "error" (fail the call with
    /// BudgetExceededError) or "warning" (log and continue)
    std::string action = "error";

    /// Optional agent name override
    std::optional<std::string> agent_name_override;

    /// How to price a response from a model with no known price. nullopt
    /// means Error when action is "error" (a hard cap must not silently price
    /// a model at near zero) and DefaultPrice otherwise.
    std::optional<UnknownModelPolicy> unknown_model_policy;

    /// Create default config
    static BudgetConfig default_config() {
        return BudgetConfig{};
    }

    /// Create config with session budget
    static BudgetConfig with_session_budget(double budget) {
        BudgetConfig config;
        config.session_budget = budget;
        return config;
    }

    /// Create config with all budgets
    static BudgetConfig with_budgets(
        std::optional<double> session,
        std::optional<double> agent,
        std::optional<double> global
    ) {
        BudgetConfig config;
        config.session_budget = session;
        config.agent_budget = agent;
        config.global_budget = global;
        return config;
    }
};

/// Budget warning configuration
struct BudgetWarningConfig {
    /// Per-session budget in USD (optional)
    std::optional<double> session_budget;

    /// Per-agent budget in USD (optional)
    std::optional<double> agent_budget;

    /// Global budget in USD (optional)
    std::optional<double> global_budget;

    /// Warning thresholds (e.g., 0.5, 0.75, 0.9 for 50%, 75%, 90%)
    std::vector<double> warning_thresholds = {0.5, 0.75, 0.9};

    /// Optional agent name override
    std::optional<std::string> agent_name_override;
};

} // namespace budget
} // namespace infrastructure
} // namespace agenkit
