package io.agenkit.budget;

import io.agenkit.adapters.TokenUsage;

/**
 * The price of one model, in dollars per 1 million tokens.
 *
 * <p>{@code cacheRead} and {@code cacheWrite} price prompt-cache hits and 5-minute
 * cache writes (Anthropic, including Anthropic models on Bedrock). Zero means
 * "derive from {@code input}" using the standard multipliers: 0.1x for reads,
 * 1.25x for writes. One-hour cache writes cost more (2x) and cannot be told
 * apart in reported usage, so they are priced as 5-minute writes.
 *
 * <p>{@code longContext}, when set, replaces all rates for a request whose
 * prompt (input + cache read + cache write tokens) exceeds
 * {@code longContextThreshold}. Claude Haiku 5.5 is priced this way above
 * 100,000 prompt tokens.
 *
 * <p>Mirrors Go's {@code budget.ModelRates}.
 *
 * @param input price per 1M uncached input tokens
 * @param output price per 1M output tokens
 * @param cacheRead price per 1M cache-read tokens (0 = 0.1 x input)
 * @param cacheWrite price per 1M 5-minute cache-write tokens (0 = 1.25 x input)
 * @param longContextThreshold prompt size above which {@code longContext} applies (0 = never)
 * @param longContext rates for prompts above the threshold, or null
 */
public record ModelRates(
        double input,
        double output,
        double cacheRead,
        double cacheWrite,
        long longContextThreshold,
        ModelRates longContext) {

    /** Rates with cache prices derived from {@code input}. */
    public ModelRates(double input, double output) {
        this(input, output, 0, 0, 0, null);
    }

    /** Rates with explicit cache prices and no long-context tier. */
    public ModelRates(double input, double output, double cacheRead, double cacheWrite) {
        this(input, output, cacheRead, cacheWrite, 0, null);
    }

    /** Returns a copy whose prompts above {@code threshold} tokens are priced at {@code rates}. */
    public ModelRates withLongContext(long threshold, ModelRates rates) {
        return new ModelRates(input, output, cacheRead, cacheWrite, threshold, rates);
    }

    /** Returns these rates with derived cache prices filled in (long-context tier unchanged). */
    public ModelRates effective() {
        return new ModelRates(
                input,
                output,
                cacheRead == 0 ? input * 0.1 : cacheRead,
                cacheWrite == 0 ? input * 1.25 : cacheWrite,
                longContextThreshold,
                longContext);
    }

    /**
     * Returns the effective rates that apply to one request's usage: the
     * long-context tier when the prompt exceeds the threshold, with derived
     * cache prices filled in. Prompt tokens are taken to exclude cache tokens,
     * as Anthropic and Bedrock report them.
     */
    public ModelRates forUsage(TokenUsage usage) {
        long prompt = usage.promptTokens() + usage.cacheReadTokens() + usage.cacheCreationTokens();
        if (longContext != null && longContextThreshold > 0 && prompt > longContextThreshold) {
            return longContext.effective();
        }
        return effective();
    }
}
