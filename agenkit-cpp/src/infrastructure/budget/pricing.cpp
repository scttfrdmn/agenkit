#include "agenkit/infrastructure/budget/pricing.hpp"
#include <algorithm>
#include <cctype>
#include <iostream>
#include <limits>
#include <mutex>
#include <shared_mutex>

namespace agenkit {
namespace infrastructure {
namespace budget {

namespace {

/// Provider recorded for rates set with ModelPricing::set_rates()
constexpr const char* kCustomProvider = "custom";

/// Input and output rates; cache rates are derived from input.
ModelRates io_rates(double input, double output) {
    ModelRates r;
    r.input = input;
    r.output = output;
    return r;
}

/// Input, output and cache-read rates; the cache-write rate is derived.
ModelRates io_cache_rates(double input, double output, double cache_read) {
    ModelRates r = io_rates(input, output);
    r.cache_read = cache_read;
    return r;
}

bool iequals(std::string_view a, std::string_view b) {
    return a.size() == b.size() &&
           std::equal(a.begin(), a.end(), b.begin(), [](char x, char y) {
               return std::tolower(static_cast<unsigned char>(x)) ==
                      std::tolower(static_cast<unsigned char>(y));
           });
}

/// Rates for a Claude model with an explicit cache price list, in the order
/// Anthropic publishes them: input, output, 5-minute cache write, cache read.
ModelRates claude(double input, double output, double cache_write, double cache_read) {
    ModelRates r = io_rates(input, output);
    r.cache_write = cache_write;
    r.cache_read = cache_read;
    return r;
}

bool all_digits(std::string_view s) {
    return !s.empty() && std::all_of(s.begin(), s.end(), [](char c) {
        return std::isdigit(static_cast<unsigned char>(c)) != 0;
    });
}

/// Strip a trailing Bedrock model version: "-v1:0", "-v2".
std::string_view strip_version_suffix(std::string_view id) {
    const auto pos = id.rfind("-v");
    if (pos == std::string_view::npos) {
        return id;
    }
    const std::string_view version = id.substr(pos + 2);
    const auto colon = version.find(':');
    if (!all_digits(version.substr(0, colon))) {
        return id;
    }
    if (colon != std::string_view::npos && !all_digits(version.substr(colon + 1))) {
        return id;
    }
    return id.substr(0, pos);
}

/// Strip a trailing 8-digit snapshot date: "claude-sonnet-4-20250514".
std::string_view strip_date_suffix(std::string_view id) {
    constexpr std::size_t kDateLength = 8;
    if (id.size() > kDateLength && id[id.size() - kDateLength - 1] == '-' &&
        all_digits(id.substr(id.size() - kDateLength))) {
        return id.substr(0, id.size() - kDateLength - 1);
    }
    return id;
}

/// Strip a trailing OpenAI-style snapshot date: "gpt-4o-2024-08-06".
std::string_view strip_iso_date_suffix(std::string_view id) {
    constexpr std::size_t kDateLength = 10;  // YYYY-MM-DD
    if (id.size() <= kDateLength || id[id.size() - kDateLength - 1] != '-') {
        return id;
    }
    const std::string_view date = id.substr(id.size() - kDateLength);
    if (all_digits(date.substr(0, 4)) && date[4] == '-' && all_digits(date.substr(5, 2)) &&
        date[7] == '-' && all_digits(date.substr(8, 2))) {
        return id.substr(0, id.size() - kDateLength - 1);
    }
    return id;
}

std::string_view trim(std::string_view s) {
    auto is_space = [](char c) { return std::isspace(static_cast<unsigned char>(c)) != 0; };
    while (!s.empty() && is_space(s.front())) {
        s.remove_prefix(1);
    }
    while (!s.empty() && is_space(s.back())) {
        s.remove_suffix(1);
    }
    return s;
}

} // namespace

std::string normalize_model_id(std::string_view id) {
    id = trim(id);
    if (id.substr(0, 4) == "arn:") {
        const auto slash = id.rfind('/');
        if (slash != std::string_view::npos) {
            id = id.substr(slash + 1);
        }
    }
    const auto at = id.find('@');
    if (at != std::string_view::npos) {
        id = id.substr(0, at);
    }
    constexpr std::string_view kAnthropic = "anthropic.";
    const auto provider = id.find(kAnthropic);
    if (provider != std::string_view::npos) {
        id = id.substr(provider + kAnthropic.size());
    }
    id = strip_version_suffix(id);
    id = strip_date_suffix(id);
    // OpenAI-compatible adapters report the dated served ID; without this a
    // hard-cap limiter would fail every OpenAI response as an unknown model.
    id = strip_iso_date_suffix(id);
    return std::string(id);
}

bool is_free_system(std::string_view system) {
    system = trim(system);
    return std::any_of(FREE_SYSTEMS.begin(), FREE_SYSTEMS.end(),
                       [system](std::string_view name) { return iequals(system, name); });
}

bool is_free_model(std::string_view model) {
    model = trim(model);
    return std::any_of(FREE_MODEL_PREFIXES.begin(), FREE_MODEL_PREFIXES.end(),
                       [model](std::string_view prefix) {
                           return iequals(model.substr(0, prefix.size()), prefix);
                       });
}

ModelPricing::ModelPricing() {
    initialize_default_pricing();
}

void ModelPricing::initialize_default_pricing() {
    auto add = [this](const std::string& model, const std::string& provider, ModelRates rates) {
        pricing_data_[model] = Entry{provider, std::move(rates)};
    };

    // OpenAI models (November 2025 pricing)
    add("gpt-4o", "openai", io_rates(2.50, 10.00));
    add("gpt-4-turbo", "openai", io_rates(10.00, 30.00));
    add("gpt-3.5-turbo", "openai", io_rates(0.50, 1.50));
    add("o3", "openai", io_rates(10.00, 40.00));
    add("o3-mini", "openai", io_rates(1.10, 4.40));
    add("gpt-6-luna", "openai", io_cache_rates(0.10, 0.50, 0.01));

    // Anthropic: input, output, 5m cache write, cache read
    ModelRates haiku55 = claude(0.10, 0.50, 0.125, 0.01);
    haiku55.long_context_threshold = 100000;
    haiku55.long_context = std::make_shared<const ModelRates>(claude(0.50, 2.50, 0.625, 0.05));

    add("claude-fable-5-2", "anthropic", claude(8.00, 40.00, 10.00, 0.20));
    add("claude-mythos-5-2", "anthropic", claude(8.00, 40.00, 10.00, 0.20));
    add("claude-fable-5-1", "anthropic", claude(10.00, 50.00, 12.50, 0.25));
    add("claude-mythos-5-1", "anthropic", claude(10.00, 50.00, 12.50, 0.25));
    add("claude-fable-5", "anthropic", claude(10.00, 50.00, 12.50, 1.00));
    add("claude-mythos-5", "anthropic", claude(10.00, 50.00, 12.50, 1.00));
    add("claude-opus-5-5", "anthropic", claude(4.00, 20.00, 5.00, 0.20));
    add("claude-opus-5", "anthropic", claude(5.00, 25.00, 6.25, 0.50));
    add("claude-opus-4-8", "anthropic", claude(5.00, 25.00, 6.25, 0.50));
    add("claude-opus-4-7", "anthropic", claude(5.00, 25.00, 6.25, 0.50));
    add("claude-opus-4-6", "anthropic", claude(5.00, 25.00, 6.25, 0.50));
    add("claude-opus-4-5", "anthropic", claude(5.00, 25.00, 6.25, 0.50));
    add("claude-opus-4-1", "anthropic", claude(15.00, 75.00, 18.75, 1.50));
    add("claude-opus-4", "anthropic", claude(15.00, 75.00, 18.75, 1.50));
    add("claude-opus-4-0", "anthropic", claude(15.00, 75.00, 18.75, 1.50));
    add("claude-sonnet-5-5", "anthropic", claude(2.00, 10.00, 2.50, 0.10));
    add("claude-sonnet-5", "anthropic", claude(2.00, 10.00, 2.50, 0.20));
    add("claude-sonnet-4-6", "anthropic", claude(3.00, 15.00, 3.75, 0.30));
    add("claude-sonnet-4-5", "anthropic", claude(3.00, 15.00, 3.75, 0.30));
    add("claude-sonnet-4.5", "anthropic", claude(3.00, 15.00, 3.75, 0.30));
    add("claude-sonnet-4", "anthropic", claude(3.00, 15.00, 3.75, 0.30));
    add("claude-sonnet-4-0", "anthropic", claude(3.00, 15.00, 3.75, 0.30));
    add("claude-haiku-5-5", "anthropic", haiku55);
    add("claude-haiku-4-5", "anthropic", claude(1.00, 5.00, 1.25, 0.10));
    add("claude-haiku-3", "anthropic", io_rates(0.25, 1.25));

    // Google models (November 2025 pricing)
    add("gemini-2.0-flash-exp", "google", io_rates(0.00, 0.00));  // Free tier
    add("gemini-pro", "google", io_rates(0.50, 1.50));
    // Google's rate from 2027-01-01 (0.75/3.75 until then): a cap must not under-count.
    add("gemini-3.6-flash", "google", io_cache_rates(1.50, 7.50, 0.15));

    // Generic fallback, used only for unknown models (see UnknownModelPolicy)
    add("default", "unknown", io_rates(0.01, 0.01));
}

const ModelPricing::Entry* ModelPricing::lookup(const std::string& model) const {
    if (model != "default") {
        auto it = pricing_data_.find(model);
        if (it != pricing_data_.end()) {
            return &it->second;
        }
    }
    const std::string normalized = normalize_model_id(model);
    if (normalized != "default") {
        auto it = pricing_data_.find(normalized);
        if (it != pricing_data_.end()) {
            return &it->second;
        }
    }
    return nullptr;
}

double ModelPricing::calculate(
    const std::string& model,
    int tokens,
    const std::string& direction
) const {
    ModelRates rates;
    bool known = false;
    {
        std::shared_lock lock(mutex_);
        const Entry* entry = lookup(model);
        known = entry != nullptr;
        rates = known ? entry->rates : pricing_data_.at("default").rates;
    }
    if (!known) {
        std::cerr << "WARNING: Unknown model '" << model << "', using default pricing\n";
    }

    double cost_per_million = (direction == "input") ? rates.input : rates.output;
    return (static_cast<double>(tokens) / 1000000.0) * cost_per_million;
}

std::optional<ModelRates> ModelPricing::rates(const std::string& model) const {
    std::shared_lock lock(mutex_);
    const Entry* entry = lookup(model);
    if (entry == nullptr) {
        return std::nullopt;
    }
    return entry->rates;
}

std::optional<ModelRates> ModelPricing::custom_rates(const std::string& model) const {
    std::shared_lock lock(mutex_);
    const Entry* entry = lookup(model);
    if (entry == nullptr || entry->provider != kCustomProvider) {
        return std::nullopt;
    }
    return entry->rates;
}

ModelRates ModelPricing::default_rates() const {
    std::shared_lock lock(mutex_);
    return pricing_data_.at("default").rates;
}

ModelRates ModelPricing::max_rates() const {
    std::shared_lock lock(mutex_);

    ModelRates out;
    auto consider = [&out](const ModelRates& rates) {
        const ModelRates r = rates.effective();
        out.input = std::max(out.input, r.input);
        out.output = std::max(out.output, r.output);
        out.cache_read = std::max(out.cache_read, r.cache_read);
        out.cache_write = std::max(out.cache_write, r.cache_write);
    };
    for (const auto& [model, entry] : pricing_data_) {
        if (model == "default") {
            continue;
        }
        consider(entry.rates);
        if (entry.rates.long_context) {
            consider(*entry.rates.long_context);
        }
    }
    return out;
}

void ModelPricing::set_rates(const std::string& model, ModelRates rates) {
    std::unique_lock lock(mutex_);
    pricing_data_[model] = Entry{kCustomProvider, std::move(rates)};
}

PricingInfo ModelPricing::get_model_pricing(const std::string& model) const {
    std::shared_lock lock(mutex_);

    const Entry* entry = lookup(model);
    if (entry == nullptr) {
        // Default pricing with the requested model name
        entry = &pricing_data_.at("default");
    }
    const ModelRates r = entry->rates.effective();

    PricingInfo info;
    info.model = model;
    info.provider = entry->provider;
    info.input_cost_per_million = r.input;
    info.output_cost_per_million = r.output;
    info.cache_read_cost_per_million = r.cache_read;
    info.cache_write_cost_per_million = r.cache_write;
    return info;
}

std::vector<std::string> ModelPricing::list_models() const {
    std::shared_lock lock(mutex_);

    std::vector<std::string> models;
    models.reserve(pricing_data_.size());

    for (const auto& pair : pricing_data_) {
        if (pair.first != "default") {
            models.push_back(pair.first);
        }
    }

    std::sort(models.begin(), models.end());
    return models;
}

void ModelPricing::update_pricing(
    const std::string& model,
    double input_cost,
    double output_cost
) {
    set_rates(model, io_rates(input_cost, output_cost));
}

double ModelPricing::estimate_conversation_cost(
    const std::string& model,
    int turns,
    int avg_input_tokens,
    int avg_output_tokens
) const {
    double input_cost = calculate(model, turns * avg_input_tokens, "input");
    double output_cost = calculate(model, turns * avg_output_tokens, "output");
    return input_cost + output_cost;
}

std::map<std::string, double> ModelPricing::compare_models(
    const std::vector<std::string>& models,
    int input_tokens,
    int output_tokens
) const {
    std::map<std::string, double> comparison;

    for (const auto& model : models) {
        double input_cost = calculate(model, input_tokens, "input");
        double output_cost = calculate(model, output_tokens, "output");
        comparison[model] = input_cost + output_cost;
    }

    return comparison;
}

std::vector<ModelComparison> ModelPricing::compare_models_detailed(
    const std::vector<std::string>& models,
    int input_tokens,
    int output_tokens
) const {
    auto costs = compare_models(models, input_tokens, output_tokens);

    // Find cheapest
    double min_cost = std::numeric_limits<double>::max();
    for (const auto& pair : costs) {
        min_cost = std::min(min_cost, pair.second);
    }

    // Build comparison results
    std::vector<ModelComparison> results;
    for (const auto& pair : costs) {
        results.push_back(ModelComparison{
            pair.first,
            pair.second,
            pair.second - min_cost,
            pair.second / min_cost
        });
    }

    // Sort by cost (ascending)
    std::sort(results.begin(), results.end(),
        [](const ModelComparison& a, const ModelComparison& b) {
            return a.estimated_cost < b.estimated_cost;
        });

    return results;
}

} // namespace budget
} // namespace infrastructure
} // namespace agenkit
