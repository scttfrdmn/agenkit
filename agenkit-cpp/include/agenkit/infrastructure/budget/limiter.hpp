#pragma once

/// @file limiter.hpp
/// @brief BudgetLimiter - agent decorator that enforces cost budgets
///
/// Checks the session, agent and global budgets before each call, and after
/// each call records the response's real token usage (read through
/// adapters::usage_from_message, so every adapter's usage shape is priced,
/// including prompt-cache reads and writes).
///
/// @code
/// auto tracker = std::make_shared<CostTracker>(std::make_shared<ModelPricing>());
/// BudgetConfig config;
/// config.global_budget = 10.00;  // $10, hard cap
/// auto limited = std::make_shared<BudgetLimiter>(claude_agent, tracker, config);
///
/// auto result = limited->process(message).get();
/// if (result.is_err()) {
///     // BudgetExceededError or UnknownModelError (as a core::AgentError),
///     // or the wrapped agent's own error
/// }
/// @endcode

#include "agenkit/core/agent.hpp"
#include "agenkit/core/errors.hpp"
#include "agenkit/core/message.hpp"
#include "agenkit/core/result.hpp"
#include "agenkit/infrastructure/budget/models.hpp"
#include "agenkit/infrastructure/budget/tracker.hpp"
#include <future>
#include <memory>
#include <optional>
#include <string>
#include <vector>

namespace agenkit {
namespace infrastructure {
namespace budget {

/// A budget was exceeded under action "error"
class BudgetExceededError : public core::AgentError {
public:
    explicit BudgetExceededError(const std::string& message)
        : core::AgentError(core::AgentErrorType::ProcessingError, message) {}
};

/// A response came from a model with no known price under
/// UnknownModelPolicy::Error
///
/// The call's usage has already been recorded at the highest known rates
/// (ModelPricing::max_rates), so the budget stays conservative. Price the
/// model with tracker->pricing()->set_rates() to clear the error.
class UnknownModelError : public core::AgentError {
public:
    explicit UnknownModelError(const std::string& model);

    /// The model ID that has no price
    const std::string& model() const noexcept { return model_; }

private:
    std::string model_;
};

/// Agent decorator that enforces cost budgets
///
/// Before each call, the session (message metadata "session_id", default
/// "default"), agent and global budgets are checked. After each call, the
/// response's usage metadata is recorded at the price of the model named in
/// its "model" metadata ("unknown" when absent). Responses without usage
/// metadata are not recorded.
///
/// Rates are chosen in this order:
/// 1. rates set for the model with ModelPricing::set_rates()
/// 2. $0 for a free system: adapters::METADATA_KEY_GEN_AI_SYSTEM metadata in
///    FREE_SYSTEMS ("ollama", as OllamaAgent stamps), or a model starting with
///    one of FREE_MODEL_PREFIXES (LiteLLM's "ollama/llama2")
/// 3. the built-in price table
/// 4. the unknown-model policy
///
/// Actions on budget exceeded:
/// - "error": fail the call with BudgetExceededError
/// - "warning": log a warning and continue
///
/// process() follows the Result convention of the other middleware: these
/// errors arrive as the core::AgentError in Result::err (message and type
/// preserved, the subclass sliced). check_budgets() and record_response()
/// throw them as typed exceptions for callers that want UnknownModelError's
/// model().
///
/// Streaming is not wrapped: process_stream() reports "not supported"
/// rather than bypass the budget.
///
/// Thread-safe if the CostTracker's storage is. Concurrent calls can each
/// pass the pre-call check, so a budget can be overshot by the calls already
/// in flight.
class BudgetLimiter : public core::Agent {
public:
    /// @param agent Agent to wrap
    /// @param tracker Cost tracker to check and record against
    /// @param config Budgets, action and unknown-model policy
    /// @throws std::invalid_argument on a null agent or tracker, or an action
    ///         other than "error" or "warning"
    BudgetLimiter(
        std::shared_ptr<core::Agent> agent,
        std::shared_ptr<CostTracker> tracker,
        BudgetConfig config = BudgetConfig::default_config()
    );

    std::string name() const override {
        return "budget_limiter(" + agent_->name() + ")";
    }

    std::vector<std::string> capabilities() const override {
        return agent_->capabilities();
    }

    std::future<core::Result<core::Message, core::AgentError>>
    process(core::Message message) override;

    /// Check all budgets for a call
    ///
    /// @throws BudgetExceededError when a budget is exceeded and action is "error"
    void check_budgets(const std::string& session_id, const std::string& agent_name) const;

    /// Record the cost of a response's token usage
    ///
    /// @return The cost record, or std::nullopt when the response carries no
    ///         usage metadata
    /// @throws UnknownModelError after recording, when the model has no known
    ///         price, the response is not from a free system, and the policy
    ///         is UnknownModelPolicy::Error
    std::optional<CostRecord> record_response(
        const std::string& session_id,
        const std::string& agent_name,
        const core::Message& response
    );

    /// The resolved unknown-model policy
    UnknownModelPolicy unknown_model_policy() const noexcept { return policy_; }

    /// The configuration
    const BudgetConfig& config() const noexcept { return config_; }

    /// The cost tracker
    const std::shared_ptr<CostTracker>& tracker() const noexcept { return tracker_; }

private:
    std::shared_ptr<core::Agent> agent_;
    std::shared_ptr<CostTracker> tracker_;
    BudgetConfig config_;
    UnknownModelPolicy policy_;

    void handle_budget_exceeded(const std::string& message) const;
};

} // namespace budget
} // namespace infrastructure
} // namespace agenkit
