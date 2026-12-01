/**
 * @file claude_agent.hpp
 * @brief Anthropic Claude API adapter
 *
 * Adapter for calling Anthropic's Claude API via HTTP.
 * Supports Claude 3 Opus, Sonnet, and Haiku models.
 *
 * @see https://docs.anthropic.com/claude/reference/messages_post
 */

#ifndef AGENKIT_ADAPTERS_CLAUDE_AGENT_HPP
#define AGENKIT_ADAPTERS_CLAUDE_AGENT_HPP

#include "agenkit/core/agent.hpp"
#include "agenkit/core/call_options.hpp"
#include "agenkit/core/message.hpp"
#include <atomic>
#include <string>
#include <memory>
#include <functional>

namespace agenkit {
namespace adapters {

/**
 * @brief Configuration for Claude API calls
 */
struct ClaudeConfig {
    /// API key (required) - get from https://console.anthropic.com/
    std::string api_key;

    /// Model to use (default: claude-sonnet-5-5)
    std::string model{"claude-sonnet-5-5"};

    /// Maximum tokens to generate (default: 4096)
    int max_tokens{4096};

    /**
     * @deprecated Ignored and never sent (#1071). Anthropic API version
     * 2026-10-21 rejects `temperature`, `top_p` and `top_k` with HTTP 400,
     * even at their defaults; omitting them yields the provider default
     * (1.0). Setting a value other than 1.0 logs a one-time warning to
     * std::cerr. Kept so existing code still compiles; it will be removed
     * in a future release.
     */
    double temperature{1.0};

    /// API endpoint (default: Anthropic production)
    std::string api_base{"https://api.anthropic.com"};

    /// API version (default: 2023-06-01)
    std::string api_version{"2023-06-01"};

    /// Request timeout in milliseconds (default: 60000)
    std::chrono::milliseconds timeout{60000};
};

/**
 * @brief Agent adapter for Anthropic Claude API
 *
 * This adapter wraps the Anthropic Claude API, converting Agent messages
 * to Claude API calls and responses back to Agent messages.
 *
 * Features:
 * - Supports the Claude models (Opus, Sonnet, Haiku)
 * - Async message processing
 * - Configurable max tokens (sampling parameters are not sent; see
 *   ClaudeConfig::temperature)
 * - Error handling with typed errors
 *
 * @par Example
 * @code
 * ClaudeConfig config;
 * config.api_key = std::getenv("ANTHROPIC_API_KEY");
 * config.model = ClaudeModels::SONNET_5_5;
 *
 * ClaudeAgent claude(config);
 * auto msg = Message::with_text("user", "What is the capital of France?");
 * auto future = claude.process(std::move(msg));
 * auto result = future.get();
 *
 * if (result.is_ok()) {
 *     std::cout << result.unwrap().content_as_str() << std::endl;
 * }
 * @endcode
 */
class ClaudeAgent : public core::Agent, public core::OptionsAgent {
public:
    /**
     * @brief Construct a Claude agent with configuration
     *
     * @param config Configuration including API key and model
     * @throws std::invalid_argument if api_key is empty
     */
    explicit ClaudeAgent(ClaudeConfig config);

    /**
     * @brief Get agent name
     * @return "claude"
     */
    std::string name() const override;

    /**
     * @brief Process message through Claude API
     *
     * Converts message to Claude API format, makes HTTP request,
     * and converts response back to Agent message format.
     *
     * @param message Input message (role and content)
     * @return Future with Result containing response or error
     */
    std::future<core::Result<core::Message, core::AgentError>>
    process(core::Message message) override;

    /**
     * @brief Process a message, forwarding per-call options to the Claude API
     *
     * Same as process(), except that `options.max_tokens` overrides the
     * config default when set, and `options.stop` is translated to
     * Anthropic's `stop_sequences` (the Messages API has no `stop` field).
     * `options.temperature` and `options.top_p` are deprecated for this
     * adapter and never sent: Anthropic API version 2026-10-21 rejects them
     * with HTTP 400 (#1071). Setting either logs a warning to std::cerr once
     * per ClaudeAgent instance.
     * `options.seed` has no Anthropic equivalent — the Messages API exposes no
     * sampling-seed parameter — so a caller who sets one is warned rather than
     * left to discover, via non-reproducible output, that it had no effect.
     *
     * @param message Input message (role and content)
     * @param options Per-call options; unset fields fall back to config
     * @return Future with Result containing response or error
     */
    std::future<core::Result<core::Message, core::AgentError>>
    process_with(core::Message message, const core::CallOptions& options) override;

    /**
     * @brief Get agent capabilities
     * @return List of capabilities: ["llm", "text-generation", "claude"]
     */
    std::vector<std::string> capabilities() const override;

    /**
     * @brief Get current configuration
     * @return Reference to config
     */
    const ClaudeConfig& config() const;

    /**
     * @brief Update configuration
     * @param config New configuration
     */
    void set_config(const ClaudeConfig& config);

    /**
     * @brief Build the outgoing Messages API request body
     *
     * Exposed publicly so tests can assert on the exact JSON sent to Claude
     * without a live HTTP call. Sampling parameters (`temperature`, `top_p`,
     * from config or options) are never added (#1071). `options.seed`, if
     * set, is never added to the returned body (proving the drop rather than merely the absence of a crash);
     * a caller should check for that via process_with()'s warning side effect,
     * not via this method, which builds the request only.
     *
     * @param messages JSON array of messages
     * @param options Per-call options; unset fields fall back to config
     * @return Request body JSON, not yet sent
     */
    nlohmann::json build_request_body(const nlohmann::json& messages, const core::CallOptions& options) const;

    /**
     * @brief Stream completion chunks from Claude API
     *
     * Streams response text as it arrives from the API using Server-Sent Events (SSE).
     * The callback function is invoked for each text chunk received.
     *
     * @param message Input message (role and content)
     * @param callback Function called for each chunk: (const std::string& text) -> void
     *                 Returns false to stop streaming early
     * @return Result indicating success or error
     *
     * @par Example
     * @code
     * auto msg = Message::with_text("user", "Count to 10");
     * auto result = claude.stream(std::move(msg), [](const std::string& chunk) {
     *     std::cout << chunk << std::flush;
     *     return true;  // Continue streaming
     * });
     * @endcode
     */
    core::Result<void, core::AgentError>
    stream(core::Message message, std::function<bool(const std::string&)> callback);

private:
    /// Copyable one-shot flag so ClaudeAgent stays copyable (a copy re-arms it).
    struct WarnOnceFlag {
        std::atomic<bool> fired{false};
        WarnOnceFlag() = default;
        WarnOnceFlag(const WarnOnceFlag& /*other*/) noexcept {}
        WarnOnceFlag& operator=(const WarnOnceFlag& /*other*/) noexcept { return *this; }
        /// True only on the first call for this instance.
        bool first() noexcept { return !fired.exchange(true); }
    };

    ClaudeConfig config_;
    WarnOnceFlag sampling_warning_;

    /**
     * @brief Warn (once per instance) that a deprecated sampling param was ignored
     * @param param Parameter name, e.g. "temperature"
     */
    void warn_sampling_param_ignored(const char* param);

    /**
     * @brief Make HTTP request to Claude API
     * @param messages JSON array of messages
     * @param options Per-call options; unset fields fall back to config
     * @return JSON response or error
     */
    core::Result<nlohmann::json, core::AgentError>
    call_api(const nlohmann::json& messages, const core::CallOptions& options);

    /**
     * @brief Convert Agent message to Claude API format
     */
    nlohmann::json message_to_json(const core::Message& message);

    /**
     * @brief Convert Claude API response to Agent message
     */
    core::Message json_to_message(const nlohmann::json& response);
};

/**
 * @brief Claude model IDs
 */
namespace ClaudeModels {
    /// Claude Opus 5.5 - the current Opus
    constexpr const char* OPUS_5_5 = "claude-opus-5-5";

    /// Claude Sonnet 5.5 - the current Sonnet, and ClaudeConfig's default
    constexpr const char* SONNET_5_5 = "claude-sonnet-5-5";

    /// Claude Haiku 5.5 - the current Haiku
    constexpr const char* HAIKU_5_5 = "claude-haiku-5-5";

    /// Claude Sonnet 4.6, despite the name
    [[deprecated("names claude-sonnet-4-6, an older model; use ClaudeModels::SONNET_5_5")]]
    constexpr const char* SONNET_4 = "claude-sonnet-4-6";

    /// Claude Sonnet 3.5 v2 (retired)
    [[deprecated("claude-3-5-sonnet-20241022 is retired; use ClaudeModels::SONNET_5_5")]]
    constexpr const char* SONNET_3_5_V2 = "claude-3-5-sonnet-20241022";

    /// Claude Sonnet 3.5 (retired)
    [[deprecated("claude-3-5-sonnet-20240620 is retired; use ClaudeModels::SONNET_5_5")]]
    constexpr const char* SONNET_3_5 = "claude-3-5-sonnet-20240620";

    /// Claude Haiku 3.5 (retired)
    [[deprecated("claude-3-5-haiku-20241022 is retired; use ClaudeModels::HAIKU_5_5")]]
    constexpr const char* HAIKU_3_5 = "claude-3-5-haiku-20241022";
}

} // namespace adapters
} // namespace agenkit

#endif // AGENKIT_ADAPTERS_CLAUDE_AGENT_HPP
