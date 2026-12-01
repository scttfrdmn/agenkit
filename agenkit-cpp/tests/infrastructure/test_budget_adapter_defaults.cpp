/**
 * @file test_budget_adapter_defaults.cpp
 * @brief Every adapter's default model prices under a hard cap (#1149), and
 *        local models are free (#1148).
 *
 * The free-system cases run the real OllamaAgent and LiteLLMAgent against a
 * local stand-in server, so the system metadata comes from the adapters
 * themselves. Metadata keys are spelled as literals so this file also builds
 * against a tree without the fix.
 */

#include <gtest/gtest.h>
#include <httplib.h>

#include <memory>
#include <string>
#include <thread>
#include <utility>
#include <vector>

#include "agenkit/adapters/bedrock_agent.hpp"
#include "agenkit/adapters/claude_agent.hpp"
#include "agenkit/adapters/gemini_agent.hpp"
#include "agenkit/adapters/litellm_agent.hpp"
#include "agenkit/adapters/ollama_agent.hpp"
#include "agenkit/adapters/openai_agent.hpp"
#include "agenkit/core/agent.hpp"
#include "agenkit/infrastructure/budget/budget.hpp"

using agenkit::core::Agent;
using agenkit::core::AgentError;
using agenkit::core::Message;
using agenkit::core::Result;
using nlohmann::json;
using namespace agenkit::adapters;
using namespace agenkit::infrastructure::budget;

namespace {

constexpr int kMillion = 1000000;

/// A hard cap with the default (error) unknown-model policy
BudgetConfig hard_cap() {
    BudgetConfig config;
    config.global_budget = 1000.0;
    config.action = "error";
    return config;
}

std::shared_ptr<CostTracker> make_tracker() {
    return std::make_shared<CostTracker>(std::make_shared<ModelPricing>());
}

/// Returns one fixed response, the shape an adapter builds
class FixedResponseAgent : public Agent {
public:
    explicit FixedResponseAgent(Message response) : response_(std::move(response)) {}

    std::string name() const override { return "fixed"; }

    std::future<Result<Message, AgentError>> process(Message /*message*/) override {
        return agenkit::core::make_ready_future(Result<Message, AgentError>::ok(response_));
    }

private:
    Message response_;
};

Message response_for(const std::string& model, const std::string& system = "") {
    auto response = Message::with_text("assistant", "ok");
    response.with_metadata("model", model);
    response.with_metadata("usage", json{{"prompt_tokens", kMillion},
                                         {"completion_tokens", kMillion}});
    if (!system.empty()) {
        response.with_metadata("gen_ai_system", system);
    }
    return response;
}

Result<Message, AgentError> call(const std::shared_ptr<Agent>& agent,
                                 const std::shared_ptr<CostTracker>& tracker) {
    BudgetLimiter limiter(agent, tracker, hard_cap());
    return limiter.process(Message::with_text("user", "hi")).get();
}

/// A local HTTP server standing in for Ollama or a LiteLLM proxy
class StandInServer {
public:
    StandInServer() : port_(server_.bind_to_any_port("127.0.0.1")) {
        thread_ = std::thread([this] { server_.listen_after_bind(); });
        server_.wait_until_ready();
    }

    ~StandInServer() {
        server_.stop();
        thread_.join();
    }

    StandInServer(const StandInServer&) = delete;
    StandInServer& operator=(const StandInServer&) = delete;

    httplib::Server& server() { return server_; }

    std::string url() const { return "http://127.0.0.1:" + std::to_string(port_); }

private:
    httplib::Server server_;
    int port_;
    std::thread thread_;
};

void reply_json(httplib::Response& res, const json& body) {
    res.set_content(body.dump(), "application/json");
}

}  // namespace

// ============================================================================
// Guard: every adapter's default model is priced (#1149)
// ============================================================================

struct DefaultCase {
    const char* adapter;
    std::string model;
};

/// The model each adapter sends when the caller does not choose one
std::vector<DefaultCase> cloud_adapter_defaults() {
    ClaudeConfig claude;
    claude.api_key = "test-key";
    OpenAIConfig openai;
    openai.api_key = "test-key";
    GeminiConfig gemini;
    gemini.api_key = "test-key";
    return {
        {"ClaudeAgent", ClaudeAgent(claude).config().model},
        {"OpenAIAgent", OpenAIAgent(openai).config().model},
        {"GeminiAgent", GeminiAgent(gemini).config().model},
        {"LiteLLMAgent", LiteLLMAgent(LiteLLMConfig{}).config().model},
        // BedrockAgent cannot be constructed without the AWS SDK, and its
        // response "model" is config_.model, so the config default is what
        // it reports.
        {"BedrockAgent", BedrockConfig{}.model},
        // OpenAICompatibleAgent is left out: its default ("llama-2-7b" on a
        // self-hosted vLLM-style server) is neither priced nor a free system.
        // OllamaAgent is covered end to end below.
    };
}

TEST(BudgetAdapterDefaultsTest, EveryCloudAdapterDefaultIsPricedUnderAHardCap) {
    for (const auto& tc : cloud_adapter_defaults()) {
        SCOPED_TRACE(std::string(tc.adapter) + " default " + tc.model);
        auto tracker = make_tracker();
        EXPECT_TRUE(tracker->pricing()->rates(tc.model).has_value());

        auto result = call(std::make_shared<FixedResponseAgent>(response_for(tc.model)), tracker);
        ASSERT_TRUE(result.is_ok()) << result.unwrap_err().message();
        EXPECT_GT(tracker->get_global_cost(), 0.0);
    }
}

// The OpenAI and LiteLLM defaults stay on gpt-4o in v0.92.7: gpt-6-luna is a
// reasoning model, and these adapters' max_tokens and temperature defaults
// are not yet verified against it.
TEST(BudgetAdapterDefaultsTest, OpenAIStyleDefaultsAreGpt4oAtListRates) {
    EXPECT_EQ(OpenAIConfig{}.model, "gpt-4o");
    EXPECT_EQ(LiteLLMConfig{}.model, "gpt-4o");

    auto gpt4o = std::make_shared<ModelPricing>()->rates("gpt-4o");
    ASSERT_TRUE(gpt4o.has_value());
    EXPECT_DOUBLE_EQ(gpt4o->input, 2.50);
    EXPECT_DOUBLE_EQ(gpt4o->output, 10.00);
}

TEST(BudgetAdapterDefaultsTest, NewRowsArePricedAtListRates) {
    auto pricing = std::make_shared<ModelPricing>();

    // Not a default yet, but priced so callers can choose it under a cap
    auto luna = pricing->rates("gpt-6-luna");
    ASSERT_TRUE(luna.has_value());
    EXPECT_DOUBLE_EQ(luna->input, 0.10);
    EXPECT_DOUBLE_EQ(luna->output, 0.50);
    EXPECT_DOUBLE_EQ(luna->effective().cache_read, 0.01);

    // Google's 2027 rate, not the lower 2026 one, so a cap never under-counts
    auto flash = pricing->rates("gemini-3.6-flash");
    ASSERT_TRUE(flash.has_value());
    EXPECT_DOUBLE_EQ(flash->input, 1.50);
    EXPECT_DOUBLE_EQ(flash->output, 7.50);
    EXPECT_DOUBLE_EQ(flash->effective().cache_read, 0.15);

    // The Bedrock inference profile resolves to the first-party Sonnet 5.5 row
    auto bedrock = pricing->rates("us.anthropic.claude-sonnet-5-5");
    ASSERT_TRUE(bedrock.has_value());
    EXPECT_DOUBLE_EQ(bedrock->input, 2.00);
    EXPECT_DOUBLE_EQ(bedrock->output, 10.00);
}

// ============================================================================
// Free systems (#1148)
// ============================================================================

// The #1148 reproduction: OllamaAgent with its default model behind a hard
// cap. Before the fix every call failed with UnknownModelError and recorded a
// charge at the highest known rates.
TEST(BudgetAdapterDefaultsTest, OllamaDefaultModelIsFreeUnderAHardCap) {
    StandInServer ollama;
    ollama.server().Post("/api/chat", [](const httplib::Request& req, httplib::Response& res) {
        reply_json(res, {{"model", json::parse(req.body).at("model")},
                         {"message", {{"role", "assistant"}, {"content", "ok"}}},
                         {"done", true},
                         {"prompt_eval_count", kMillion},
                         {"eval_count", kMillion}});
    });

    OllamaConfig config;
    config.host = ollama.url();
    ASSERT_EQ(config.model, "llama3.3");
    auto agent = std::make_shared<OllamaAgent>(config);
    auto tracker = make_tracker();

    for (int i = 0; i < 2; ++i) {
        auto result = call(agent, tracker);
        ASSERT_TRUE(result.is_ok()) << result.unwrap_err().message();
        EXPECT_EQ(result.unwrap().metadata().value("gen_ai_system", ""), "ollama");
    }

    EXPECT_DOUBLE_EQ(tracker->get_global_cost(), 0.0);
    auto records = tracker->query();
    ASSERT_EQ(records.size(), 2u) << "free calls must still be recorded";
    EXPECT_EQ(records[0].model, "llama3.3");
    EXPECT_EQ(records[0].input_tokens, kMillion);
    EXPECT_EQ(records[0].output_tokens, kMillion);
    EXPECT_DOUBLE_EQ(records[0].total_cost, 0.0);
}

TEST(BudgetAdapterDefaultsTest, LiteLLMOllamaModelIsFreeUnderAHardCap) {
    // The proxy may report the model with or without LiteLLM's routing prefix;
    // either way the adapter stamps the prefix as the system.
    struct Case {
        std::string configured;
        std::string reported;
    };
    const std::vector<Case> cases = {
        {LiteLLMModels::OLLAMA_LLAMA2, "ollama/llama2"},
        {LiteLLMModels::OLLAMA_LLAMA2, "llama2"},
        {"ollama_chat/llama3.3", "llama3.3"},
    };
    for (const auto& tc : cases) {
        SCOPED_TRACE(tc.configured + ", proxy reports " + tc.reported);
        StandInServer proxy;
        proxy.server().Post("/chat/completions",
                            [reported = tc.reported](const httplib::Request&,
                                                     httplib::Response& res) {
            reply_json(res, {{"id", "chatcmpl-1"},
                             {"model", reported},
                             {"choices", {{{"message", {{"role", "assistant"}, {"content", "ok"}}},
                                           {"finish_reason", "stop"}}}},
                             {"usage", {{"prompt_tokens", kMillion},
                                        {"completion_tokens", kMillion},
                                        {"total_tokens", 2 * kMillion}}}});
        });

        LiteLLMConfig config;
        config.base_url = proxy.url();
        config.model = tc.configured;
        auto tracker = make_tracker();

        auto result = call(std::make_shared<LiteLLMAgent>(config), tracker);
        ASSERT_TRUE(result.is_ok()) << result.unwrap_err().message();
        EXPECT_EQ(result.unwrap().metadata().value("gen_ai_system", ""),
                  tc.configured.substr(0, tc.configured.find('/')));
        EXPECT_DOUBLE_EQ(tracker->get_global_cost(), 0.0);
        ASSERT_EQ(tracker->count(), 1u);
        EXPECT_EQ(tracker->query()[0].input_tokens, kMillion);
    }
}

TEST(BudgetAdapterDefaultsTest, LiteLLMOllamaModelIDsAreFreeWithoutSystemMetadata) {
    for (const std::string model : {"ollama/llama2", "ollama_chat/llama3.3", "Ollama/Mistral"}) {
        SCOPED_TRACE(model);
        auto tracker = make_tracker();
        auto result = call(std::make_shared<FixedResponseAgent>(response_for(model)), tracker);
        ASSERT_TRUE(result.is_ok()) << result.unwrap_err().message();
        EXPECT_DOUBLE_EQ(tracker->get_global_cost(), 0.0);
        EXPECT_EQ(tracker->count(), 1u);
    }
}

// LiteLLM's ollama_chat route is free by its system alone, with a bare model ID
TEST(BudgetAdapterDefaultsTest, OllamaChatSystemWithBareModelIsFree) {
    auto tracker = make_tracker();
    auto result = call(
        std::make_shared<FixedResponseAgent>(response_for("llama3.3", "ollama_chat")), tracker);
    ASSERT_TRUE(result.is_ok()) << result.unwrap_err().message();
    EXPECT_DOUBLE_EQ(tracker->get_global_cost(), 0.0);
    EXPECT_EQ(tracker->count(), 1u);
}

TEST(BudgetAdapterDefaultsTest, OllamaSystemIsMatchedIgnoringCase) {
    auto tracker = make_tracker();
    auto result = call(std::make_shared<FixedResponseAgent>(response_for("qwen2.5:7b", "Ollama")),
                       tracker);
    ASSERT_TRUE(result.is_ok()) << result.unwrap_err().message();
    EXPECT_DOUBLE_EQ(tracker->get_global_cost(), 0.0);
}

// Explicit rates come first: a user who prices local inference (power,
// amortized hardware) is charged those rates, not $0.
TEST(BudgetAdapterDefaultsTest, ExplicitRatesWinOverTheFreeRule) {
    struct Case {
        const char* name;
        std::string model;
        std::string system;
    };
    const std::vector<Case> cases = {
        {"ollama system", "llama3.3", "ollama"},
        {"LiteLLM ollama/ prefix", "ollama/llama2", ""},
        {"LiteLLM ollama_chat/ prefix and ollama system", "ollama_chat/llama3.3", "ollama"},
    };
    for (const auto& tc : cases) {
        SCOPED_TRACE(tc.name);
        auto tracker = make_tracker();
        ModelRates rates;
        rates.input = 0.05;
        rates.output = 0.10;
        tracker->pricing()->set_rates(tc.model, rates);

        auto result = call(std::make_shared<FixedResponseAgent>(response_for(tc.model, tc.system)),
                           tracker);
        ASSERT_TRUE(result.is_ok()) << result.unwrap_err().message();
        EXPECT_DOUBLE_EQ(tracker->get_global_cost(), 0.15);
    }
}

TEST(BudgetAdapterDefaultsTest, ExplicitRatesWinForTheOllamaAdapter) {
    StandInServer ollama;
    ollama.server().Post("/api/chat", [](const httplib::Request& req, httplib::Response& res) {
        reply_json(res, {{"model", json::parse(req.body).at("model")},
                         {"message", {{"role", "assistant"}, {"content", "ok"}}},
                         {"done", true},
                         {"prompt_eval_count", kMillion},
                         {"eval_count", kMillion}});
    });
    OllamaConfig config;
    config.host = ollama.url();
    auto tracker = make_tracker();
    tracker->pricing()->update_pricing(config.model, 0.05, 0.10);

    auto result = call(std::make_shared<OllamaAgent>(config), tracker);
    ASSERT_TRUE(result.is_ok()) << result.unwrap_err().message();
    EXPECT_DOUBLE_EQ(tracker->get_global_cost(), 0.15);
}

// ============================================================================
// Negative controls: only free systems escape the unknown-model policy
// ============================================================================

TEST(BudgetAdapterDefaultsTest, UnknownCloudModelStillFailsUnderAHardCap) {
    struct Case {
        const char* name;
        std::string model;
        std::string system;
    };
    const std::vector<Case> cases = {
        {"unpriced OpenAI model", "gpt-7-preview", "openai"},
        {"unpriced Bedrock model", "meta.llama3-1-70b-instruct-v1:0", "aws.bedrock"},
        // A local-sounding model name is not enough: only the system says so
        {"llama model, no system", "llama3.3", ""},
        {"system that merely contains ollama", "llama3.3", "ollama-cloud"},
        {"ollama mid-ID, not a prefix", "openrouter/ollama/llama2", ""},
    };
    for (const auto& tc : cases) {
        SCOPED_TRACE(tc.name);
        auto tracker = make_tracker();
        auto result = call(std::make_shared<FixedResponseAgent>(response_for(tc.model, tc.system)),
                           tracker);
        ASSERT_TRUE(result.is_err());
        EXPECT_EQ(result.unwrap_err().message(), UnknownModelError(tc.model).message());
        // Recorded at the highest known input and output rates ($15 + $75)
        EXPECT_DOUBLE_EQ(tracker->get_global_cost(), 90.0);
    }
}
