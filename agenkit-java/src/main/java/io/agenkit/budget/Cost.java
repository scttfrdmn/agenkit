package io.agenkit.budget;

import io.agenkit.adapters.TokenUsage;

import java.util.LinkedHashMap;
import java.util.Map;

/**
 * The cost of one request, broken down by token category.
 *
 * <p>{@link #totalCost()} includes prompt-cache reads and writes.
 *
 * @param model the model ID the request was recorded under
 * @param inputTokens uncached input tokens
 * @param outputTokens output tokens
 * @param cacheReadTokens prompt tokens served from a provider prompt cache
 * @param cacheCreationTokens prompt tokens written to a provider prompt cache
 * @param inputCost cost of the input tokens ($)
 * @param outputCost cost of the output tokens ($)
 * @param cacheReadCost cost of the cache-read tokens ($)
 * @param cacheCreationCost cost of the cache-write tokens ($)
 */
public record Cost(
        String model,
        long inputTokens,
        long outputTokens,
        long cacheReadTokens,
        long cacheCreationTokens,
        double inputCost,
        double outputCost,
        double cacheReadCost,
        double cacheCreationCost) {

    /**
     * Prices one request's usage at the given rates.
     *
     * @param model the model ID to record
     * @param usage the request's token usage
     * @param rates the rates to apply (see {@link ModelRates#forUsage(TokenUsage)})
     * @return the cost breakdown
     */
    public static Cost of(String model, TokenUsage usage, ModelRates rates) {
        ModelRates r = rates.forUsage(usage);
        return new Cost(
                model,
                usage.promptTokens(),
                usage.completionTokens(),
                usage.cacheReadTokens(),
                usage.cacheCreationTokens(),
                perMillion(usage.promptTokens(), r.input()),
                perMillion(usage.completionTokens(), r.output()),
                perMillion(usage.cacheReadTokens(), r.cacheRead()),
                perMillion(usage.cacheCreationTokens(), r.cacheWrite()));
    }

    /** Total cost in dollars, including cache reads and writes. */
    public double totalCost() {
        return inputCost + outputCost + cacheReadCost + cacheCreationCost;
    }

    /** Returns the record as a map with snake_case keys, for serialization. */
    public Map<String, Object> toMap() {
        Map<String, Object> m = new LinkedHashMap<>();
        m.put("model", model);
        m.put("input_tokens", inputTokens);
        m.put("output_tokens", outputTokens);
        m.put("cache_read_tokens", cacheReadTokens);
        m.put("cache_creation_tokens", cacheCreationTokens);
        m.put("input_cost", inputCost);
        m.put("output_cost", outputCost);
        m.put("cache_read_cost", cacheReadCost);
        m.put("cache_creation_cost", cacheCreationCost);
        m.put("total_cost", totalCost());
        return m;
    }

    private static double perMillion(long tokens, double ratePerMillion) {
        return tokens / 1_000_000.0 * ratePerMillion;
    }
}
