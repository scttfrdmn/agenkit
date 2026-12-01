/**
 * @file openai_agent.hpp
 * @brief OpenAI API adapter
 *
 * Adapter for calling OpenAI's GPT API via HTTP.
 * Supports gpt-6-luna and the other OpenAI chat models.
 *
 * @see https://platform.openai.com/docs/api-reference/chat
 */

#ifndef AGENKIT_ADAPTERS_OPENAI_AGENT_HPP
#define AGENKIT_ADAPTERS_OPENAI_AGENT_HPP

#include "agenkit/core/agent.hpp"
#include "agenkit/core/call_options.hpp"
#include "agenkit/core/message.hpp"
#include <string>
#include <memory>
#include <functional>

namespace agenkit {
namespace adapters {

/**
 * @brief Configuration for OpenAI API calls
 */
struct OpenAIConfig {
    /// API key (required) - get from https://platform.openai.com/api-keys
    std::string api_key;

    /// Model to use (default: gpt-6-luna)
    std::string model{"gpt-6-luna"};

    /// Maximum tokens to generate (default: 4096)
    int max_tokens{4096};

    /// Temperature 0-2 (default: 0.7)
    double temperature{0.7};

    /// Top P sampling (default: 1.0)
    double top_p{1.0};

    /// Frequency penalty -2.0 to 2.0 (default: 0.0)
    double frequency_penalty{0.0};

    /// Presence penalty -2.0 to 2.0 (default: 0.0)
    double presence_penalty{0.0};

    /// API endpoint (default: OpenAI production)
    std::string api_base{"https://api.openai.com"};

    /// Request timeout in milliseconds (default: 60000)
    std::chrono::milliseconds timeout{60000};
};

/**
 * @brief Agent adapter for OpenAI API
 *
 * This adapter wraps the OpenAI Chat Completions API, converting Agent messages
 * to OpenAI API calls and responses back to Agent messages.
 *
 * Features:
 * - Supports the OpenAI chat models (gpt-6-luna by default)
 * - Async message processing
 * - Configurable temperature, top_p, and penalties
 * - Error handling with typed errors
 *
 * @par Example
 * @code
 * OpenAIConfig config;
 * config.api_key = std::getenv("OPENAI_API_KEY");
 * config.model = OpenAIModels::GPT_6_LUNA;
 *
 * OpenAIAgent gpt(config);
 * auto msg = Message::with_text("user", "What is the capital of France?");
 * auto future = gpt.process(std::move(msg));
 * auto result = future.get();
 *
 * if (result.is_ok()) {
 *     std::cout << result.unwrap().content_as_str() << std::endl;
 * }
 * @endcode
 */
class OpenAIAgent : public core::Agent, public core::OptionsAgent {
public:
    /**
     * @brief Construct an OpenAI agent with configuration
     *
     * @param config Configuration including API key and model
     * @throws std::invalid_argument if api_key is empty
     */
    explicit OpenAIAgent(OpenAIConfig config);

    /**
     * @brief Get agent name
     * @return "openai"
     */
    std::string name() const override;

    /**
     * @brief Process message through OpenAI API
     *
     * Converts message to OpenAI API format, makes HTTP request,
     * and converts response back to Agent message format.
     *
     * @param message Input message (role and content)
     * @return Future with Result containing response or error
     */
    std::future<core::Result<core::Message, core::AgentError>>
    process(core::Message message) override;

    /**
     * @brief Process a message, forwarding per-call options to the OpenAI API
     *
     * Same as process(), except that `options` (temperature, max_tokens, top_p,
     * seed, stop) are threaded into the outgoing request body, overriding the
     * corresponding config default when set. OpenAI's Chat Completions API
     * supports `seed` and `stop` natively, so both are forwarded unchanged.
     *
     * @param message Input message (role and content)
     * @param options Per-call options; unset fields fall back to config
     * @return Future with Result containing response or error
     */
    std::future<core::Result<core::Message, core::AgentError>>
    process_with(core::Message message, const core::CallOptions& options) override;

    /**
     * @brief Stream response from OpenAI API
     *
     * Makes a streaming request to OpenAI and invokes callback for each text chunk.
     * Callback can return false to stop streaming early.
     *
     * @param message Input message (role and content)
     * @param callback Function called with each text chunk (return false to stop)
     * @return Result indicating success or error
     */
    core::Result<void, core::AgentError>
    stream(core::Message message, std::function<bool(const std::string&)> callback);

    /**
     * @brief Get agent capabilities
     * @return List of capabilities: ["llm", "text-generation", "openai"]
     */
    std::vector<std::string> capabilities() const override;

    /**
     * @brief Get current configuration
     * @return Reference to config
     */
    const OpenAIConfig& config() const;

    /**
     * @brief Update configuration
     * @param config New configuration
     */
    void set_config(const OpenAIConfig& config);

    /**
     * @brief Build the outgoing Chat Completions request body
     *
     * Exposed publicly (alongside message_to_json/json_to_message) so tests
     * can assert on the exact JSON sent to OpenAI without a live HTTP call or
     * a mock server. Per-call `options` values, when set, override the
     * corresponding config default; `seed` and `stop` have no config-level
     * equivalent and are only present when the caller sets them.
     *
     * @param messages JSON array of messages
     * @param options Per-call options; unset fields fall back to config
     * @return Request body JSON, not yet sent
     */
    nlohmann::json build_request_body(const nlohmann::json& messages, const core::CallOptions& options) const;

private:
    OpenAIConfig config_;

    /**
     * @brief Make HTTP request to OpenAI API
     * @param messages JSON array of messages
     * @param options Per-call options; unset fields fall back to config
     * @return JSON response or error
     */
    core::Result<nlohmann::json, core::AgentError>
    call_api(const nlohmann::json& messages, const core::CallOptions& options);

    /**
     * @brief Convert Agent message to OpenAI API format
     */
    nlohmann::json message_to_json(const core::Message& message);

    /**
     * @brief Convert OpenAI API response to Agent message
     */
    core::Message json_to_message(const nlohmann::json& response);
};

/**
 * @brief OpenAI model IDs
 */
namespace OpenAIModels {
    /// GPT-6 Luna - OpenAI's replacement for gpt-4o, and OpenAIConfig's default
    constexpr const char* GPT_6_LUNA = "gpt-6-luna";

    /// GPT-4 Turbo (shut down 2026-10-23)
    [[deprecated("gpt-4-turbo was shut down on 2026-10-23; use OpenAIModels::GPT_6_LUNA")]]
    constexpr const char* GPT_4_TURBO = "gpt-4-turbo";

    /// GPT-4 - High capability, 8k context
    constexpr const char* GPT_4 = "gpt-4";

    /// GPT-4o (deprecated by OpenAI, shuts down 2027-01-14)
    [[deprecated("gpt-4o shuts down on 2027-01-14; use OpenAIModels::GPT_6_LUNA")]]
    constexpr const char* GPT_4O = "gpt-4o";

    /// GPT-4o Mini - Fast and affordable
    constexpr const char* GPT_4O_MINI = "gpt-4o-mini";

    /// GPT-3.5 Turbo (shut down 2026-10-23)
    [[deprecated("gpt-3.5-turbo was shut down on 2026-10-23; use OpenAIModels::GPT_6_LUNA")]]
    constexpr const char* GPT_3_5_TURBO = "gpt-3.5-turbo";
}

} // namespace adapters
} // namespace agenkit

#endif // AGENKIT_ADAPTERS_OPENAI_AGENT_HPP
