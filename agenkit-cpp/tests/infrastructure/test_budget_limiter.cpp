/**
 * @file test_budget_limiter.cpp
 * @brief BudgetLimiter: real adapter usage is recorded, budgets trip, and
 *        unknown models are handled by policy (#1131).
 */

#include <gtest/gtest.h>

#include <memory>
#include <stdexcept>
#include <string>
#include <utility>
#include <vector>

#include "agenkit/core/agent.hpp"
#include "agenkit/infrastructure/budget/budget.hpp"

using agenkit::core::Agent;
using agenkit::core::AgentError;
using agenkit::core::AgentErrorType;
using agenkit::core::Message;
using agenkit::core::Result;
using nlohmann::json;
using namespace agenkit::infrastructure::budget;

namespace {

constexpr double kEps = 1e-9;

/// Returns a fixed model and usage object, the shape an LLM adapter puts in
/// response metadata. A null usage leaves the key out.
class UsageAgent : public Agent {
public:
    UsageAgent(std::string model, json usage)
        : model_(std::move(model)), usage_(std::move(usage)) {}

    std::string name() const override { return "usage-agent"; }

    std::future<Result<Message, AgentError>> process(Message /*message*/) override {
        ++calls;
        auto response = Message::with_text("assistant", "ok");
        if (!model_.empty()) {
            response.with_metadata("model", model_);
        }
        if (!usage_.is_null()) {
            response.with_metadata("usage", usage_);
        }
        return agenkit::core::make_ready_future(Result<Message, AgentError>::ok(response));
    }

    int calls = 0;

private:
    std::string model_;
    json usage_;
};

class FailingAgent : public Agent {
public:
    std::string name() const override { return "failing-agent"; }

    std::future<Result<Message, AgentError>> process(Message /*message*/) override {
        return agenkit::core::make_ready_future(Result<Message, AgentError>::err(
            AgentError(AgentErrorType::Transport, "connection refused")));
    }
};

struct Harness {
    std::shared_ptr<CostTracker> tracker;
    std::shared_ptr<UsageAgent> inner;
    std::shared_ptr<BudgetLimiter> limiter;
};

Harness make(const std::string& model, json usage, BudgetConfig config) {
    Harness h;
    h.tracker = std::make_shared<CostTracker>(std::make_shared<ModelPricing>());
    h.inner = std::make_shared<UsageAgent>(model, std::move(usage));
    h.limiter = std::make_shared<BudgetLimiter>(h.inner, h.tracker, std::move(config));
    return h;
}

BudgetConfig hard_global(double budget) {
    BudgetConfig config;
    config.global_budget = budget;
    config.action = "error";
    return config;
}

Result<Message, AgentError> call(BudgetLimiter& limiter, const std::string& session = "") {
    auto message = Message::with_text("user", "hi");
    if (!session.empty()) {
        message.with_metadata("session_id", session);
    }
    return limiter.process(std::move(message)).get();
}

}  // namespace

// ============================================================================
// Every adapter's real usage shape records a non-zero cost
// ============================================================================

struct ShapeCase {
    const char* adapter;
    std::string model;
    json usage;
    double want;
};

// Key names and value types are taken from src/adapters/*.cpp. Adapters that
// pass the provider's JSON through (Claude, OpenAI, OpenAI-compatible, LiteLLM)
// or copy values out of it (Gemini, Ollama) hold parsed JSON numbers, which
// nlohmann stores as unsigned integers; Bedrock assigns the AWS SDK's int.
TEST(BudgetLimiterTest, RecordsCostForEveryAdapterUsageShape) {
    const std::vector<ShapeCase> cases = {
        {
            // claude_agent.cpp: the raw Messages API usage object
            "claude", "claude-sonnet-5",
            json::parse(R"({"input_tokens": 1000000, "output_tokens": 1000000,
                            "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0})"),
            12.00,
        },
        {
            // claude_agent.cpp with prompt caching active
            "claude (cache)", "claude-sonnet-5",
            json::parse(R"({"input_tokens": 1000000, "output_tokens": 1000000,
                            "cache_creation_input_tokens": 1000000,
                            "cache_read_input_tokens": 1000000})"),
            2.00 + 10.00 + 0.20 + 2.50,
        },
        {
            // bedrock_agent.cpp: int from the AWS SDK, model is config_.model
            "bedrock", "us.anthropic.claude-sonnet-5",
            json{{"prompt_tokens", int{1000000}}, {"completion_tokens", int{1000000}},
                 {"total_tokens", int{2000000}}, {"cache_read_tokens", int{1000000}},
                 {"cache_creation_tokens", int{1000000}}},
            2.00 + 10.00 + 0.20 + 2.50,
        },
        {
            // openai_agent.cpp: the raw Chat Completions usage object
            "openai", "gpt-4o",
            json::parse(R"({"prompt_tokens": 1000000, "completion_tokens": 1000000,
                            "total_tokens": 2000000})"),
            12.50,
        },
        {
            // openai_agent.cpp copies response["model"], the dated served ID,
            // which must price as gpt-4o rather than fail as unknown
            "openai (dated model ID)", "gpt-4o-2024-08-06",
            json::parse(R"({"prompt_tokens": 1000000, "completion_tokens": 1000000,
                            "total_tokens": 2000000})"),
            12.50,
        },
        {
            // openai_compatible_agent.cpp and litellm_agent.cpp: same shape
            "openai-compatible / litellm", "gpt-3.5-turbo",
            json::parse(R"({"prompt_tokens": 1000000, "completion_tokens": 1000000,
                            "total_tokens": 2000000})"),
            2.00,
        },
        {
            // gemini_agent.cpp: copied from usageMetadata into snake_case keys
            "gemini", "gemini-pro",
            json::parse(R"({"prompt_tokens": 1000000, "completion_tokens": 1000000,
                            "total_tokens": 2000000})"),
            2.00,
        },
        {
            // ollama_agent.cpp: prompt_eval_count/eval_count, now also nested
            // under "usage" (a priced model stands in for a local one)
            "ollama", "gpt-3.5-turbo",
            json::parse(R"({"prompt_tokens": 1000000, "completion_tokens": 1000000})"),
            2.00,
        },
        {
            // a remote agent's metadata after a JSON round trip with floats
            "remote (float)", "us.anthropic.claude-sonnet-5",
            json{{"prompt_tokens", 1000000.0}, {"completion_tokens", 1000000.0}},
            12.00,
        },
    };

    for (const auto& tc : cases) {
        SCOPED_TRACE(tc.adapter);
        auto h = make(tc.model, tc.usage, hard_global(1000.0));

        auto result = call(*h.limiter);
        ASSERT_TRUE(result.is_ok()) << result.unwrap_err().message();
        EXPECT_NEAR(h.tracker->get_global_cost(), tc.want, kEps);
    }
}

TEST(BudgetLimiterTest, RecordedCostCarriesModelAndCacheBreakdown) {
    auto h = make("us.anthropic.claude-sonnet-5",
                  json{{"prompt_tokens", 1000000}, {"completion_tokens", 1000000},
                       {"cache_read_tokens", 1000000}, {"cache_creation_tokens", 1000000}},
                  hard_global(1000.0));
    ASSERT_TRUE(call(*h.limiter, "s1").is_ok());

    auto records = h.tracker->query();
    ASSERT_EQ(records.size(), 1u);
    const auto& r = records[0];
    EXPECT_EQ(r.session_id, "s1");
    EXPECT_EQ(r.agent_name, "usage-agent");
    EXPECT_EQ(r.model, "us.anthropic.claude-sonnet-5");
    EXPECT_NEAR(r.input_cost, 2.00, kEps);
    EXPECT_NEAR(r.output_cost, 10.00, kEps);
    EXPECT_NEAR(r.cache_read_cost, 0.20, kEps);
    EXPECT_NEAR(r.cache_creation_cost, 2.50, kEps);
    EXPECT_NEAR(r.total_cost, 14.70, kEps);
    ASSERT_TRUE(r.metadata.has_value());
    EXPECT_EQ((*r.metadata)["model"], "us.anthropic.claude-sonnet-5");
}

// ============================================================================
// Reproduction: a hard cap trips
// ============================================================================

// The #1131 reproduction: Bedrock usage under a $0.50 hard global budget.
// Before the fix there was no C++ limiter, and tracking this model ID priced
// it at the $0.01/M default.
TEST(BudgetLimiterTest, Issue1131ReproductionGlobalBudget) {
    auto h = make("us.anthropic.claude-sonnet-5",
                  json{{"prompt_tokens", 1000000}, {"completion_tokens", 1000000},
                       {"total_tokens", 2000000}},
                  hard_global(0.50));

    auto first = call(*h.limiter);
    ASSERT_TRUE(first.is_ok());
    EXPECT_NEAR(h.tracker->get_global_cost(), 12.00, kEps);

    auto second = call(*h.limiter);
    ASSERT_TRUE(second.is_err());
    EXPECT_EQ(second.unwrap_err().message(), "Global budget $0.50 exceeded (current: $12.00)");
    EXPECT_EQ(h.inner->calls, 1) << "the wrapped agent ran after the budget was spent";
}

TEST(BudgetLimiterTest, Issue1131ReproductionSessionBudget) {
    BudgetConfig config;
    config.session_budget = 0.50;
    auto h = make("claude-sonnet-5", json{{"input_tokens", 1000000}, {"output_tokens", 1000000}},
                  config);

    ASSERT_TRUE(call(*h.limiter, "a").is_ok());
    EXPECT_NEAR(h.tracker->get_session_cost("a"), 12.00, kEps);

    auto again = call(*h.limiter, "a");
    ASSERT_TRUE(again.is_err());
    EXPECT_NE(again.unwrap_err().message().find("Session budget $0.50 exceeded"), std::string::npos);

    // Another session has its own budget.
    EXPECT_TRUE(call(*h.limiter, "b").is_ok());
}

TEST(BudgetLimiterTest, AgentBudgetUsesOverrideName) {
    BudgetConfig config;
    config.agent_budget = 0.50;
    config.agent_name_override = "planner";
    auto h = make("claude-sonnet-5", json{{"input_tokens", 1000000}, {"output_tokens", 1000000}},
                  config);

    ASSERT_TRUE(call(*h.limiter).is_ok());
    EXPECT_NEAR(h.tracker->get_agent_cost("planner"), 12.00, kEps);

    auto again = call(*h.limiter);
    ASSERT_TRUE(again.is_err());
    EXPECT_NE(again.unwrap_err().message().find("Agent 'planner' budget $0.50 exceeded"),
              std::string::npos);
}

TEST(BudgetLimiterTest, CheckBudgetsThrowsTypedError) {
    auto h = make("claude-sonnet-5", json{{"input_tokens", 1000000}, {"output_tokens", 1000000}},
                  hard_global(0.50));
    ASSERT_TRUE(call(*h.limiter).is_ok());
    EXPECT_THROW(h.limiter->check_budgets("default", "usage-agent"), BudgetExceededError);
}

TEST(BudgetLimiterTest, WarningActionContinuesPastBudget) {
    BudgetConfig config;
    config.global_budget = 0.50;
    config.action = "warning";
    auto h = make("claude-sonnet-5", json{{"input_tokens", 1000000}, {"output_tokens", 1000000}},
                  config);

    EXPECT_TRUE(call(*h.limiter).is_ok());
    EXPECT_TRUE(call(*h.limiter).is_ok());
    EXPECT_NEAR(h.tracker->get_global_cost(), 24.00, kEps);
}

// ============================================================================
// Unknown-model policy
// ============================================================================

TEST(BudgetLimiterTest, UnknownModelUnderHardCapFailsAndRecordsConservatively) {
    const std::string model = "meta.llama3-1-70b-instruct-v1:0";
    auto h = make(model, json{{"prompt_tokens", 1000000}, {"completion_tokens", 0}},
                  hard_global(100.0));
    EXPECT_EQ(h.limiter->unknown_model_policy(), UnknownModelPolicy::Error);

    auto result = call(*h.limiter);
    ASSERT_TRUE(result.is_err());
    EXPECT_EQ(result.unwrap_err().message(), UnknownModelError(model).message());
    EXPECT_NE(result.unwrap_err().message().find(model), std::string::npos);

    // Recorded at the highest known input rate ($15/M), not the $0.01/M default.
    EXPECT_NEAR(h.tracker->get_global_cost(), 15.00, kEps);
    auto records = h.tracker->query();
    ASSERT_EQ(records.size(), 1u);
    EXPECT_EQ((*records[0].metadata)["unknown_model_policy"], "error");
}

TEST(BudgetLimiterTest, RecordResponseThrowsTypedUnknownModelError) {
    const std::string model = "meta.llama3-1-70b-instruct-v1:0";
    auto h = make(model, json{{"prompt_tokens", 1000000}}, hard_global(100.0));
    auto response = Message::with_text("assistant", "ok");
    response.with_metadata("model", model);
    response.with_metadata("usage", json{{"prompt_tokens", 1000000}});

    try {
        h.limiter->record_response("s", "a", response);
        FAIL() << "record_response did not throw UnknownModelError";
    } catch (const UnknownModelError& e) {
        EXPECT_EQ(e.model(), model);
    }
    EXPECT_NEAR(h.tracker->get_global_cost(), 15.00, kEps);
}

TEST(BudgetLimiterTest, MissingModelIsUnknown) {
    auto h = make("", json{{"prompt_tokens", 1000000}}, hard_global(100.0));
    auto result = call(*h.limiter);
    ASSERT_TRUE(result.is_err());
    EXPECT_EQ(result.unwrap_err().message(), UnknownModelError("unknown").message());
}

TEST(BudgetLimiterTest, UnknownModelPolicies) {
    struct Case {
        const char* name;
        std::string action;
        std::optional<UnknownModelPolicy> policy;
        double want;
    };
    const std::vector<Case> cases = {
        {"hard cap, explicit DefaultPrice", "error", UnknownModelPolicy::DefaultPrice, 0.01},
        {"warning action defaults to DefaultPrice", "warning", std::nullopt, 0.01},
        {"MaxKnownPrice", "warning", UnknownModelPolicy::MaxKnownPrice, 15.00},
        {"hard cap, explicit MaxKnownPrice", "error", UnknownModelPolicy::MaxKnownPrice, 15.00},
    };
    for (const auto& tc : cases) {
        SCOPED_TRACE(tc.name);
        BudgetConfig config;
        config.global_budget = 100.0;
        config.action = tc.action;
        config.unknown_model_policy = tc.policy;
        auto h = make("local-model", json{{"prompt_tokens", 1000000}}, config);

        auto result = call(*h.limiter);
        ASSERT_TRUE(result.is_ok()) << result.unwrap_err().message();
        EXPECT_NEAR(h.tracker->get_global_cost(), tc.want, kEps);
    }
}

TEST(BudgetLimiterTest, PricingAModelClearsUnknownModelError) {
    auto h = make("local-model", json{{"prompt_tokens", 1000000}}, hard_global(100.0));
    h.tracker->pricing()->set_rates("local-model", ModelRates{});  // a free local model

    auto result = call(*h.limiter);
    ASSERT_TRUE(result.is_ok()) << result.unwrap_err().message();
    EXPECT_DOUBLE_EQ(h.tracker->get_global_cost(), 0.0);
}

TEST(BudgetLimiterTest, DefaultPolicyFollowsAction) {
    BudgetConfig warning;
    warning.action = "warning";
    EXPECT_EQ(make("m", json(), hard_global(1.0)).limiter->unknown_model_policy(),
              UnknownModelPolicy::Error);
    EXPECT_EQ(make("m", json(), warning).limiter->unknown_model_policy(),
              UnknownModelPolicy::DefaultPrice);
}

TEST(BudgetLimiterTest, PolicyNames) {
    EXPECT_EQ(to_string(UnknownModelPolicy::Error), "error");
    EXPECT_EQ(to_string(UnknownModelPolicy::DefaultPrice), "default_price");
    EXPECT_EQ(to_string(UnknownModelPolicy::MaxKnownPrice), "max_known_price");
}

// ============================================================================
// Construction and pass-through
// ============================================================================

TEST(BudgetLimiterTest, RejectsInvalidConstruction) {
    auto tracker = std::make_shared<CostTracker>(std::make_shared<ModelPricing>());
    auto agent = std::make_shared<UsageAgent>("m", json());

    BudgetConfig switch_model;
    switch_model.action = "switch_model";
    EXPECT_THROW(BudgetLimiter(agent, tracker, switch_model), std::invalid_argument);
    EXPECT_THROW(BudgetLimiter(nullptr, tracker), std::invalid_argument);
    EXPECT_THROW(BudgetLimiter(agent, nullptr), std::invalid_argument);
}

TEST(BudgetLimiterTest, NoUsageRecordsNothing) {
    auto h = make("claude-sonnet-5", json(), hard_global(1.0));
    EXPECT_TRUE(call(*h.limiter).is_ok());
    EXPECT_EQ(h.tracker->count(), 0u);
}

TEST(BudgetLimiterTest, InnerErrorPassesThroughUnrecorded) {
    auto tracker = std::make_shared<CostTracker>(std::make_shared<ModelPricing>());
    BudgetLimiter limiter(std::make_shared<FailingAgent>(), tracker, hard_global(1.0));

    auto result = call(limiter);
    ASSERT_TRUE(result.is_err());
    EXPECT_EQ(result.unwrap_err().type(), AgentErrorType::Transport);
    EXPECT_EQ(result.unwrap_err().message(), "connection refused");
    EXPECT_EQ(tracker->count(), 0u);
}

TEST(BudgetLimiterTest, NameWrapsInnerAgent) {
    auto h = make("m", json(), hard_global(1.0));
    EXPECT_EQ(h.limiter->name(), "budget_limiter(usage-agent)");
}
