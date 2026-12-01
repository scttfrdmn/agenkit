#include "agenkit/infrastructure/budget/models.hpp"
#include <random>
#include <sstream>
#include <iomanip>

namespace agenkit {
namespace infrastructure {
namespace budget {

std::string CostRecord::generate_uuid() {
    // Simple UUID v4 generation
    std::random_device rd;
    std::mt19937_64 gen(rd());
    std::uniform_int_distribution<uint64_t> dis;

    uint64_t a = dis(gen);
    uint64_t b = dis(gen);

    // Set version to 4
    b = (b & 0xFFFFFFFFFFFF0FFFULL) | 0x0000000000004000ULL;
    // Set variant to RFC4122
    b = (b & 0x3FFFFFFFFFFFFFFFULL) | 0x8000000000000000ULL;

    std::ostringstream oss;
    oss << std::hex << std::setfill('0')
        << std::setw(8) << (a >> 32)
        << "-"
        << std::setw(4) << ((a >> 16) & 0xFFFF)
        << "-"
        << std::setw(4) << (a & 0xFFFF)
        << "-"
        << std::setw(4) << (b >> 48)
        << "-"
        << std::setw(12) << (b & 0xFFFFFFFFFFFFULL);

    return oss.str();
}

nlohmann::json CostRecord::to_json() const {
    nlohmann::json j;
    j["record_id"] = record_id;
    j["session_id"] = session_id;
    j["agent_name"] = agent_name;
    j["model"] = model;

    // Timestamp as milliseconds since epoch
    auto ms = std::chrono::duration_cast<std::chrono::milliseconds>(
        timestamp.time_since_epoch()
    ).count();
    j["timestamp"] = ms;

    j["input_tokens"] = input_tokens;
    j["output_tokens"] = output_tokens;
    j["thinking_tokens"] = thinking_tokens;
    j["input_cost"] = input_cost;
    j["output_cost"] = output_cost;
    j["thinking_cost"] = thinking_cost;
    j["cache_read_tokens"] = cache_read_tokens;
    j["cache_creation_tokens"] = cache_creation_tokens;
    j["cache_read_cost"] = cache_read_cost;
    j["cache_creation_cost"] = cache_creation_cost;
    j["total_cost"] = total_cost;

    if (metadata.has_value()) {
        j["metadata"] = metadata.value();
    } else {
        j["metadata"] = nullptr;
    }

    return j;
}

CostRecord CostRecord::from_json(const nlohmann::json& j) {
    CostRecord record;
    record.record_id = j["record_id"].get<std::string>();
    record.session_id = j["session_id"].get<std::string>();
    record.agent_name = j["agent_name"].get<std::string>();
    record.model = j["model"].get<std::string>();

    // Parse timestamp
    int64_t ms = j["timestamp"].get<int64_t>();
    record.timestamp = std::chrono::system_clock::time_point(
        std::chrono::milliseconds(ms)
    );

    record.input_tokens = j["input_tokens"].get<int>();
    record.output_tokens = j["output_tokens"].get<int>();
    record.thinking_tokens = j["thinking_tokens"].get<int>();
    record.input_cost = j["input_cost"].get<double>();
    record.output_cost = j["output_cost"].get<double>();
    record.thinking_cost = j["thinking_cost"].get<double>();
    // Cache fields were added for #1131; records serialized before then lack them.
    record.cache_read_tokens = j.value("cache_read_tokens", 0);
    record.cache_creation_tokens = j.value("cache_creation_tokens", 0);
    record.cache_read_cost = j.value("cache_read_cost", 0.0);
    record.cache_creation_cost = j.value("cache_creation_cost", 0.0);
    record.total_cost = j["total_cost"].get<double>();

    if (!j["metadata"].is_null()) {
        record.metadata = j["metadata"];
    }

    return record;
}

ModelRates ModelRates::effective() const {
    ModelRates r = *this;
    if (r.cache_read == 0.0) {
        r.cache_read = r.input * 0.1;
    }
    if (r.cache_write == 0.0) {
        r.cache_write = r.input * 1.25;
    }
    return r;
}

UsageCost ModelRates::cost(const adapters::Usage& usage) const {
    const std::int64_t prompt =
        usage.prompt_tokens + usage.cache_read_tokens + usage.cache_creation_tokens;
    const ModelRates& tier =
        (long_context && long_context_threshold > 0 && prompt > long_context_threshold)
            ? *long_context
            : *this;
    const ModelRates r = tier.effective();

    auto per_token = [](std::int64_t tokens, double rate) {
        return static_cast<double>(tokens) / 1000000.0 * rate;
    };
    UsageCost c;
    c.input = per_token(usage.prompt_tokens, r.input);
    c.output = per_token(usage.completion_tokens, r.output);
    c.cache_read = per_token(usage.cache_read_tokens, r.cache_read);
    c.cache_write = per_token(usage.cache_creation_tokens, r.cache_write);
    return c;
}

std::string to_string(UnknownModelPolicy policy) {
    switch (policy) {
        case UnknownModelPolicy::Error:
            return "error";
        case UnknownModelPolicy::DefaultPrice:
            return "default_price";
        case UnknownModelPolicy::MaxKnownPrice:
            return "max_known_price";
    }
    return "unknown";
}

nlohmann::json UsageStats::to_json() const {
    nlohmann::json j;
    j["total_cost"] = total_cost;
    j["total_requests"] = total_requests;
    j["total_input_tokens"] = total_input_tokens;
    j["total_output_tokens"] = total_output_tokens;
    j["total_thinking_tokens"] = total_thinking_tokens;
    j["total_tokens"] = total_tokens;
    j["avg_cost_per_request"] = avg_cost_per_request;
    j["avg_tokens_per_request"] = avg_tokens_per_request;

    if (by_model.has_value()) {
        j["by_model"] = by_model.value();
    } else {
        j["by_model"] = nullptr;
    }

    return j;
}

} // namespace budget
} // namespace infrastructure
} // namespace agenkit
