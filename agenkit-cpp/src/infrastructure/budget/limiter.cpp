#include "agenkit/infrastructure/budget/limiter.hpp"
#include "agenkit/adapters/usage.hpp"
#include <iomanip>
#include <iostream>
#include <sstream>
#include <stdexcept>
#include <utility>

namespace agenkit {
namespace infrastructure {
namespace budget {

namespace {

std::string dollars(double amount) {
    std::ostringstream out;
    out << '$' << std::fixed << std::setprecision(2) << amount;
    return out.str();
}

/// The string value of a metadata key, or std::nullopt when absent, not a
/// string, or empty.
std::optional<std::string> metadata_string(const core::Message& message, const char* key) {
    const nlohmann::json& metadata = message.metadata();
    auto it = metadata.find(key);
    if (it == metadata.end() || !it->is_string()) {
        return std::nullopt;
    }
    std::string value = it->get<std::string>();
    if (value.empty()) {
        return std::nullopt;
    }
    return value;
}

} // namespace

UnknownModelError::UnknownModelError(const std::string& model)
    : core::AgentError(
          core::AgentErrorType::ProcessingError,
          "budget: no price for model '" + model +
              "'; set one with CostTracker::pricing()->set_rates() or choose another "
              "UnknownModelPolicy (its usage was recorded at the highest known rates)"),
      model_(model) {}

BudgetLimiter::BudgetLimiter(
    std::shared_ptr<core::Agent> agent,
    std::shared_ptr<CostTracker> tracker,
    BudgetConfig config
) : agent_(std::move(agent)),
    tracker_(std::move(tracker)),
    config_(std::move(config)),
    policy_(UnknownModelPolicy::DefaultPrice) {
    if (!agent_) {
        throw std::invalid_argument("agent must not be null");
    }
    if (!tracker_) {
        throw std::invalid_argument("tracker must not be null");
    }
    if (config_.action != "error" && config_.action != "warning") {
        throw std::invalid_argument(
            "action must be 'error' or 'warning', got: " + config_.action);
    }
    // A hard cap must not silently price an unknown model at near zero.
    policy_ = config_.unknown_model_policy.value_or(
        config_.action == "error" ? UnknownModelPolicy::Error : UnknownModelPolicy::DefaultPrice);
}

std::future<core::Result<core::Message, core::AgentError>>
BudgetLimiter::process(core::Message message) {
    using MessageResult = core::Result<core::Message, core::AgentError>;

    const std::string agent_name = config_.agent_name_override.value_or(agent_->name());
    const std::string session_id = metadata_string(message, "session_id").value_or("default");

    try {
        check_budgets(session_id, agent_name);
    } catch (const BudgetExceededError& e) {
        return core::make_ready_future(MessageResult::err(e));
    }

    MessageResult result = agent_->process(std::move(message)).get();
    if (result.is_err()) {
        return core::make_ready_future(std::move(result));
    }

    try {
        record_response(session_id, agent_name, result.unwrap());
    } catch (const UnknownModelError& e) {
        return core::make_ready_future(MessageResult::err(e));
    } catch (const std::exception& e) {
        std::cerr << "WARNING: Failed to record cost: " << e.what() << "\n";
    }

    return core::make_ready_future(std::move(result));
}

void BudgetLimiter::check_budgets(
    const std::string& session_id,
    const std::string& agent_name
) const {
    if (config_.session_budget) {
        const double current = tracker_->get_session_cost(session_id);
        if (current >= *config_.session_budget) {
            handle_budget_exceeded("Session budget " + dollars(*config_.session_budget) +
                                   " exceeded (current: " + dollars(current) + ")");
        }
    }

    if (config_.agent_budget) {
        const double current = tracker_->get_agent_cost(agent_name);
        if (current >= *config_.agent_budget) {
            handle_budget_exceeded("Agent '" + agent_name + "' budget " +
                                   dollars(*config_.agent_budget) +
                                   " exceeded (current: " + dollars(current) + ")");
        }
    }

    if (config_.global_budget) {
        const double current = tracker_->get_global_cost();
        if (current >= *config_.global_budget) {
            handle_budget_exceeded("Global budget " + dollars(*config_.global_budget) +
                                   " exceeded (current: " + dollars(current) + ")");
        }
    }
}

void BudgetLimiter::handle_budget_exceeded(const std::string& message) const {
    if (config_.action == "error") {
        throw BudgetExceededError(message);
    }
    std::cerr << "WARNING: Budget exceeded: " << message << "\n";
}

std::optional<CostRecord> BudgetLimiter::record_response(
    const std::string& session_id,
    const std::string& agent_name,
    const core::Message& response
) {
    // Both key conventions (prompt_tokens/completion_tokens and
    // input_tokens/output_tokens), any numeric type, and the cache keys.
    const std::optional<adapters::Usage> usage = adapters::usage_from_message(response);
    if (!usage) {
        return std::nullopt;
    }

    const std::string model = metadata_string(response, "model").value_or("unknown");

    nlohmann::json metadata = {{"model", model}};
    const nlohmann::json& response_metadata = response.metadata();
    auto message_id = response_metadata.find("message_id");
    if (message_id != response_metadata.end()) {
        metadata["message_id"] = *message_id;
    }

    const std::optional<std::string> system =
        metadata_string(response, adapters::METADATA_KEY_GEN_AI_SYSTEM);
    if (system) {
        metadata[adapters::METADATA_KEY_GEN_AI_SYSTEM] = *system;
    }

    // Explicit rates win, then free systems (#1148), then the built-in table.
    const std::shared_ptr<ModelPricing> pricing = tracker_->pricing();
    std::optional<ModelRates> rates = pricing->custom_rates(model);
    if (!rates && (is_free_model(model) || (system && is_free_system(*system)))) {
        rates = ModelRates{};  // local inference costs nothing
    }
    if (!rates) {
        rates = pricing->rates(model);
    }
    const bool known = rates.has_value();
    if (!known) {
        metadata["unknown_model_policy"] = to_string(policy_);
        rates = (policy_ == UnknownModelPolicy::DefaultPrice) ? pricing->default_rates()
                                                              : pricing->max_rates();
        if (policy_ != UnknownModelPolicy::Error) {
            std::cerr << "WARNING: Unknown model '" << model << "', recording cost with "
                      << to_string(policy_) << " pricing\n";
        }
    }

    CostRecord record =
        tracker_->record_usage_at(session_id, agent_name, model, *usage, *rates, metadata);
    if (!known && policy_ == UnknownModelPolicy::Error) {
        throw UnknownModelError(model);
    }
    return record;
}

} // namespace budget
} // namespace infrastructure
} // namespace agenkit
