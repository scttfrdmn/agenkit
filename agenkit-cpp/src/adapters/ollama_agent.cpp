/**
 * @file ollama_agent.cpp
 * @brief Implementation of Ollama local LLM adapter
 */

#include "agenkit/adapters/ollama_agent.hpp"
#include "agenkit/adapters/usage.hpp"
#include "agenkit/adapters/validation.hpp"
#include "agenkit/core/sse_parser.hpp"
#include <httplib.h>
#include <nlohmann/json.hpp>
#include <stdexcept>
#include <sstream>

namespace agenkit {
namespace adapters {

using json = nlohmann::json;

OllamaAgent::OllamaAgent(OllamaConfig config)
    : config_(std::move(config))
{
    if (config_.model.empty()) {
        throw std::invalid_argument("Ollama model cannot be empty");
    }

    // Validate LLM parameters
    // Note: Ollama accepts temperature >= 0.0, but we validate 0-2 for consistency
    LLMParameterValidator::validate_temperature(config_.temperature);
}

std::string OllamaAgent::name() const {
    return "ollama";
}

std::future<core::Result<core::Message, core::AgentError>>
OllamaAgent::process(core::Message message) {
    return process_with(std::move(message), core::CallOptions{});
}

std::future<core::Result<core::Message, core::AgentError>>
OllamaAgent::process_with(core::Message message, const core::CallOptions& options) {
    // Convert message to Ollama API format
    json messages = json::array();
    messages.push_back(message_to_json(message));

    // Make API call
    auto result = call_api(messages, options);

    if (result.is_err()) {
        return core::make_ready_future(
            core::Result<core::Message, core::AgentError>::err(result.unwrap_err())
        );
    }

    // Convert response to message
    auto response_json = result.unwrap();
    auto response_msg = json_to_message(response_json);

    return core::make_ready_future(
        core::Result<core::Message, core::AgentError>::ok(std::move(response_msg))
    );
}

std::vector<std::string> OllamaAgent::capabilities() const {
    return {"llm", "text-generation", "ollama", "local"};
}

const OllamaConfig& OllamaAgent::config() const {
    return config_;
}

void OllamaAgent::set_config(const OllamaConfig& config) {
    if (config.model.empty()) {
        throw std::invalid_argument("Ollama model cannot be empty");
    }

    // Validate LLM parameters
    LLMParameterValidator::validate_temperature(config.temperature);

    config_ = config;
}

bool OllamaAgent::is_available() const {
    try {
        httplib::Client client(config_.host);
        client.set_read_timeout(5, 0);  // 5 second timeout

        auto response = client.Get("/api/tags");
        return response && response->status == 200;
    } catch (...) {
        return false;
    }
}

std::vector<std::string> OllamaAgent::list_models() const {
    std::vector<std::string> models;

    try {
        httplib::Client client(config_.host);
        client.set_read_timeout(5, 0);

        auto response = client.Get("/api/tags");
        if (!response || response->status != 200) {
            return models;
        }

        auto json_response = json::parse(response->body);
        if (json_response.contains("models") && json_response["models"].is_array()) {
            for (const auto& model : json_response["models"]) {
                if (model.contains("name")) {
                    models.push_back(model["name"].get<std::string>());
                }
            }
        }
    } catch (...) {
        // Return empty vector on any error
    }

    return models;
}

json OllamaAgent::build_request_body(const json& messages, const core::CallOptions& options) const {
    // Build request body
    json request_body = {
        {"model", config_.model},
        {"messages", messages},
        {"stream", config_.stream}
    };

    // Add optional parameters, letting a per-call option override the config
    // value when set. Ollama's Options schema supports `seed` and `stop`
    // natively under those exact keys, so both are a straight passthrough.
    double temperature = options.temperature.value_or(config_.temperature);
    json ollama_options;
    bool has_options = false;

    if (temperature >= 0.0) {
        ollama_options["temperature"] = temperature;
        has_options = true;
    }
    if (options.seed.has_value()) {
        ollama_options["seed"] = options.seed.value();
        has_options = true;
    }
    if (options.stop.has_value()) {
        ollama_options["stop"] = options.stop.value();
        has_options = true;
    }

    if (has_options) {
        request_body["options"] = ollama_options;
    }

    if (!config_.system.empty()) {
        request_body["system"] = config_.system;
    }

    return request_body;
}

core::Result<nlohmann::json, core::AgentError>
OllamaAgent::call_api(const json& messages, const core::CallOptions& options) {
    try {
        // Parse host URL
        httplib::Client client(config_.host);
        client.set_read_timeout(std::chrono::duration_cast<std::chrono::seconds>(config_.timeout).count(), 0);

        json request_body = build_request_body(messages, options);

        // Set headers
        httplib::Headers headers = {
            {"Content-Type", "application/json"}
        };

        // Make request to /api/chat endpoint
        auto response = client.Post("/api/chat", headers,
                                   request_body.dump(),
                                   "application/json");

        if (!response) {
            return core::Result<json, core::AgentError>::err(
                core::AgentError(
                    core::AgentErrorType::Transport,
                    "Failed to connect to Ollama at " + config_.host
                )
            );
        }

        if (response->status != 200) {
            std::string error_msg = "Ollama API error (" +
                                   std::to_string(response->status) + "): " +
                                   response->body;
            return core::Result<json, core::AgentError>::err(
                core::AgentError(
                    core::AgentErrorType::Http,
                    error_msg
                )
            );
        }

        // Parse response
        json response_json = json::parse(response->body);
        return core::Result<json, core::AgentError>::ok(response_json);

    } catch (const json::exception& e) {
        return core::Result<json, core::AgentError>::err(
            core::AgentError(
                core::AgentErrorType::Serialization,
                std::string("JSON error: ") + e.what()
            )
        );
    } catch (const std::exception& e) {
        return core::Result<json, core::AgentError>::err(
            core::AgentError(
                core::AgentErrorType::Internal,
                std::string("Unexpected error: ") + e.what()
            )
        );
    }
}

json OllamaAgent::message_to_json(const core::Message& message) {
    return {
        {"role", message.role()},
        {"content", message.content_as_str()}
    };
}

core::Message OllamaAgent::json_to_message(const json& response) {
    // Extract text from Ollama response
    // Response format: { "message": {"role": "assistant", "content": "..."}, ... }
    std::string text;

    if (response.contains("message") && response["message"].is_object()) {
        const auto& message = response["message"];
        if (message.contains("content")) {
            text = message["content"].get<std::string>();
        }
    }

    auto msg = core::Message::with_text("assistant", text);

    // Ollama runs locally, so BudgetLimiter prices this response at $0 (#1148).
    msg.with_metadata(METADATA_KEY_GEN_AI_SYSTEM, "ollama");

    // Add metadata from response
    if (response.contains("model")) {
        msg.with_metadata("model", response["model"]);
    }
    if (response.contains("created_at")) {
        msg.with_metadata("created_at", response["created_at"]);
    }
    if (response.contains("done") && response["done"].is_boolean()) {
        msg.with_metadata("done", response["done"]);
    }

    // Add timing and token info if available
    if (response.contains("total_duration")) {
        msg.with_metadata("total_duration_ns", response["total_duration"]);
    }
    // Token counts are kept at the top level for compatibility and also nested
    // under "usage", where usage_from_message() (and so BudgetLimiter) reads
    // every adapter's usage (#1131).
    json usage = json::object();
    if (response.contains("prompt_eval_count")) {
        msg.with_metadata("prompt_tokens", response["prompt_eval_count"]);
        usage["prompt_tokens"] = response["prompt_eval_count"];
    }
    if (response.contains("eval_count")) {
        msg.with_metadata("completion_tokens", response["eval_count"]);
        usage["completion_tokens"] = response["eval_count"];
    }
    if (!usage.empty()) {
        msg.with_metadata("usage", usage);
    }

    return msg;
}

// Note (#818): stream() intentionally does not take a CallOptions, same
// rationale as OpenAIAgent::stream — #818 scopes per-call options to
// process()/process_with().
core::Result<void, core::AgentError>
OllamaAgent::stream(core::Message message, std::function<bool(const std::string&)> callback) {
    try {
        // Convert message to Ollama API format
        json messages = json::array();
        messages.push_back(message_to_json(message));

        // Parse host URL
        httplib::Client client(config_.host);
        client.set_read_timeout(std::chrono::duration_cast<std::chrono::seconds>(config_.timeout).count(), 0);

        // Build request body with stream=true
        json request_body = {
            {"model", config_.model},
            {"messages", messages},
            {"stream", true}
        };

        // Add optional parameters
        if (config_.temperature >= 0.0) {
            request_body["options"] = {
                {"temperature", config_.temperature}
            };
        }

        if (!config_.system.empty()) {
            request_body["system"] = config_.system;
        }

        // Set headers
        httplib::Headers headers = {
            {"Content-Type", "application/json"}
        };

        // Enable streaming — Ollama returns NDJSON with one JSON object per line.
        // Each line has {"message": {"role": "assistant", "content": "<chunk>"}, "done": false}
        // The final line has "done": true.

        // Use httplib Request with content_receiver for true NDJSON streaming
        httplib::Request req;
        req.method = "POST";
        req.path = "/api/chat";
        req.headers = headers;
        req.body = request_body.dump();
        req.set_header("Content-Type", "application/json");

        core::SseParser parser;

        req.content_receiver = [&](const char* data, size_t data_length,
                                   uint64_t /*offset*/, uint64_t /*total*/) -> bool {
            return parser.feed(data, data_length, core::SseParser::Mode::NDJSON,
                [&](const std::string& json_str) -> bool {
                    try {
                        auto chunk = json::parse(json_str);
                        if (chunk.contains("message")) {
                            const auto& msg_obj = chunk["message"];
                            if (msg_obj.contains("content") && msg_obj["content"].is_string()) {
                                std::string content = msg_obj["content"].get<std::string>();
                                if (!content.empty()) {
                                    callback(content);
                                }
                            }
                        }
                    } catch (const json::exception&) {
                        // skip malformed chunks
                    }
                    return true;
                });
        };

        httplib::Response res;
        httplib::Error err = httplib::Error::Success;
        if (!client.send(req, res, err)) {
            return core::Result<void, core::AgentError>::err(
                core::AgentError(
                    core::AgentErrorType::Transport,
                    "failed to connect to Ollama for streaming at " + config_.host + ": " +
                    httplib::to_string(err)
                )
            );
        }

        if (res.status != 200) {
            return core::Result<void, core::AgentError>::err(
                core::AgentError(
                    core::AgentErrorType::Http,
                    "Ollama streaming error (" + std::to_string(res.status) + "): " + res.body
                )
            );
        }

        return core::Result<void, core::AgentError>::ok();

    } catch (const std::exception& e) {
        return core::Result<void, core::AgentError>::err(
            core::AgentError(
                core::AgentErrorType::Internal,
                std::string("Streaming error: ") + e.what()
            )
        );
    }
}

} // namespace adapters
} // namespace agenkit
