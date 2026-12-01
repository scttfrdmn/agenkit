#pragma once

#include "agenkit/infrastructure/budget/models.hpp"
#include <array>
#include <map>
#include <memory>
#include <optional>
#include <shared_mutex>
#include <string>
#include <string_view>
#include <vector>

namespace agenkit {
namespace infrastructure {
namespace budget {

/// Provider systems that run models locally and charge nothing (#1148)
///
/// A response whose system metadata (adapters::METADATA_KEY_GEN_AI_SYSTEM)
/// equals one of these, ignoring case, costs $0 and never raises
/// UnknownModelError. Its tokens are still recorded. Rates set for the model
/// with ModelPricing::set_rates() take precedence over this rule.
/// "ollama_chat" is the system LiteLLMAgent stamps for an "ollama_chat/..."
/// model.
inline constexpr std::array<std::string_view, 2> FREE_SYSTEMS = {"ollama", "ollama_chat"};

/// Model-ID prefixes LiteLLM uses to route to a free system (#1148)
///
/// A response whose model starts with one of these, ignoring case, is free
/// whatever its system metadata says.
inline constexpr std::array<std::string_view, 2> FREE_MODEL_PREFIXES = {"ollama/", "ollama_chat/"};

/// True when @p system is in FREE_SYSTEMS, ignoring case
bool is_free_system(std::string_view system);

/// True when @p model starts with one of FREE_MODEL_PREFIXES, ignoring case
bool is_free_model(std::string_view model);

/// Reduce a provider-specific model ID to the base model name used as a
/// pricing key.
///
/// Strips, in order: an ARN prefix (keeping the part after the last "/"), a
/// Vertex "@version" suffix, anything up to and including a Bedrock
/// "anthropic." provider prefix (which also removes geo prefixes such as
/// "us.", "eu.", "apac." and "global."), a Bedrock version suffix such as
/// "-v1:0", a trailing 8-digit snapshot date, and a trailing OpenAI-style
/// "-YYYY-MM-DD" snapshot date.
///
/// @code
/// normalize_model_id("us.anthropic.claude-sonnet-5");               // "claude-sonnet-5"
/// normalize_model_id("anthropic.claude-sonnet-4-5-20250929-v1:0");  // "claude-sonnet-4-5"
/// normalize_model_id("claude-opus-4-5@20251101");                   // "claude-opus-4-5"
/// normalize_model_id("gpt-4o-2024-08-06");                          // "gpt-4o"
/// @endcode
std::string normalize_model_id(std::string_view id);

/// Model pricing database
///
/// All prices are per 1 million tokens. Claude prices are Anthropic's
/// first-party list prices as published on 2026-11-30
/// (https://platform.claude.com/docs/en/about-claude/pricing).
///
/// Model IDs are matched exactly first, then after normalize_model_id(), so
/// Bedrock inference-profile IDs such as "us.anthropic.claude-sonnet-5" and
/// dated IDs such as "claude-sonnet-4-20250514" resolve to their base model.
/// Bedrock and other cloud platforms set their own prices: regional and
/// multi-region Bedrock endpoints for Claude 4.5 and later cost about 10% more
/// than global ones. Call set_rates() with the exact ID you use when the list
/// price is not what you pay.
///
/// Thread-safe for concurrent access.
class ModelPricing {
public:
    ModelPricing();

    /// Calculate cost for tokens at the model's standard input or output rate
    ///
    /// Unknown models use the "default" rates and log a warning.
    ///
    /// @param model Model name (exact or a Bedrock/Vertex/dated ID)
    /// @param tokens Token count
    /// @param direction "input" or "output"
    /// @return Cost in USD
    double calculate(
        const std::string& model,
        int tokens,
        const std::string& direction
    ) const;

    /// Rates for a model, matching exactly first and then by
    /// normalize_model_id(). "default" is never a known model.
    ///
    /// @param model Model name
    /// @return The rates, or std::nullopt when the model is unknown
    std::optional<ModelRates> rates(const std::string& model) const;

    /// Rates set with set_rates() or update_pricing(), matched as rates()
    /// matches. BudgetLimiter charges these ahead of the free-system rule.
    ///
    /// @param model Model name
    /// @return The rates, or std::nullopt when the model has no explicit rates
    std::optional<ModelRates> custom_rates(const std::string& model) const;

    /// Fallback rates used for unknown models under
    /// UnknownModelPolicy::DefaultPrice
    ModelRates default_rates() const;

    /// For each category, the highest effective rate of any known model
    /// (long-context tiers included). Used to price unknown models
    /// conservatively.
    ModelRates max_rates() const;

    /// Set the full rates for a model ID, including cache prices
    ///
    /// An exact ID takes precedence over normalized matching, so this is how
    /// to price a Bedrock inference profile, an application inference profile
    /// ARN, or any model not in the default table.
    ///
    /// @code
    /// ModelRates rates;
    /// rates.input = 2.20;
    /// rates.output = 11.00;
    /// pricing->set_rates("us.anthropic.claude-sonnet-5", rates);
    /// @endcode
    void set_rates(const std::string& model, ModelRates rates);

    /// Get pricing info for model
    ///
    /// @param model Model name (exact or a Bedrock/Vertex/dated ID)
    /// @return Pricing info, with effective cache rates (uses default if not found)
    PricingInfo get_model_pricing(const std::string& model) const;

    /// List all supported models
    ///
    /// @return Vector of model names
    std::vector<std::string> list_models() const;

    /// Update input and output pricing (for testing/custom deployments)
    ///
    /// Cache prices are derived from the input price; use set_rates() to set
    /// them explicitly.
    ///
    /// @param model Model name
    /// @param input_cost Input cost per million tokens
    /// @param output_cost Output cost per million tokens
    void update_pricing(
        const std::string& model,
        double input_cost,
        double output_cost
    );

    /// Estimate conversation cost
    ///
    /// @param model Model name
    /// @param turns Number of conversation turns
    /// @param avg_input_tokens Average input tokens per turn
    /// @param avg_output_tokens Average output tokens per turn
    /// @return Estimated total cost in USD
    double estimate_conversation_cost(
        const std::string& model,
        int turns,
        int avg_input_tokens,
        int avg_output_tokens
    ) const;

    /// Compare models by cost
    ///
    /// @param models Vector of model names to compare
    /// @param input_tokens Input token count
    /// @param output_tokens Output token count
    /// @return Map of model -> estimated cost
    std::map<std::string, double> compare_models(
        const std::vector<std::string>& models,
        int input_tokens,
        int output_tokens
    ) const;

    /// Get detailed cost comparison
    ///
    /// @param models Vector of model names to compare
    /// @param input_tokens Input token count
    /// @param output_tokens Output token count
    /// @return Vector of ModelComparison sorted by cost
    std::vector<ModelComparison> compare_models_detailed(
        const std::vector<std::string>& models,
        int input_tokens,
        int output_tokens
    ) const;

private:
    struct Entry {
        std::string provider;
        ModelRates rates;
    };

    mutable std::shared_mutex mutex_;
    std::map<std::string, Entry> pricing_data_;

    void initialize_default_pricing();

    /// Exact, then normalized match; nullptr when unknown. Caller holds mutex_.
    const Entry* lookup(const std::string& model) const;
};

} // namespace budget
} // namespace infrastructure
} // namespace agenkit
