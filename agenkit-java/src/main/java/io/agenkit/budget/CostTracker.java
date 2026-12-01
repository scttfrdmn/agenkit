package io.agenkit.budget;

import io.agenkit.adapters.TokenUsage;

import java.util.concurrent.atomic.AtomicLong;
import java.util.concurrent.atomic.AtomicReference;

/**
 * Tracks cumulative LLM usage costs, including prompt-cache reads and writes.
 *
 * <p>Each tracker owns a {@link ModelPricing} table; price models that are not
 * in the built-in table with {@code tracker.getPricing().setRates(...)}.
 */
public final class CostTracker {

    private final AtomicLong totalInputTokens = new AtomicLong(0);
    private final AtomicLong totalOutputTokens = new AtomicLong(0);
    private final AtomicLong totalCacheReadTokens = new AtomicLong(0);
    private final AtomicLong totalCacheCreationTokens = new AtomicLong(0);
    private final AtomicReference<Double> totalCostUsd = new AtomicReference<>(0.0);
    private final String model;
    private final ModelPricing pricing = new ModelPricing();

    /**
     * @param model the model used by {@link #record(int, int)}, and the fallback
     *     model for responses that do not name one (may be null)
     */
    public CostTracker(String model) {
        this.model = model;
    }

    /**
     * Records input and output tokens for the tracker's model. Unknown models
     * use the {@code "default"} rates, as {@link #recordUsage} does.
     */
    public void record(int inputTokens, int outputTokens) {
        recordUsage(model, new TokenUsage(inputTokens, outputTokens, (long) inputTokens + outputTokens, 0, 0));
    }

    /**
     * Records the cost of one response's token usage, including prompt-cache
     * reads and writes. Free model IDs ({@link ModelPricing#isFree}) cost $0
     * unless {@code setRates} priced them, and unknown models use the
     * {@code "default"} rates; {@link BudgetLimiter} applies its
     * {@link UnknownModelPolicy} instead.
     *
     * <pre>{@code
     * TokenUsage.fromMessage(response).ifPresent(u ->
     *         tracker.recordUsage("us.anthropic.claude-sonnet-5", u));
     * }</pre>
     *
     * @param model the model ID (matched exactly, then normalized)
     * @param usage the response's token usage
     * @return the recorded cost
     */
    public Cost recordUsage(String model, TokenUsage usage) {
        return recordUsageAt(model, usage, pricing.ratesOrDefault(model));
    }

    /** Records usage priced at the given rates. */
    Cost recordUsageAt(String model, TokenUsage usage, ModelRates rates) {
        Cost cost = Cost.of(model, usage, rates);
        totalInputTokens.addAndGet(cost.inputTokens());
        totalOutputTokens.addAndGet(cost.outputTokens());
        totalCacheReadTokens.addAndGet(cost.cacheReadTokens());
        totalCacheCreationTokens.addAndGet(cost.cacheCreationTokens());
        double total = cost.totalCost();
        totalCostUsd.updateAndGet(prev -> prev + total);
        return cost;
    }

    /** The tracker's pricing table. */
    public ModelPricing getPricing() { return pricing; }

    /** The tracker's configured model, or null. */
    public String getModel() { return model; }

    public long getTotalInputTokens() { return totalInputTokens.get(); }
    public long getTotalOutputTokens() { return totalOutputTokens.get(); }
    public long getTotalCacheReadTokens() { return totalCacheReadTokens.get(); }
    public long getTotalCacheCreationTokens() { return totalCacheCreationTokens.get(); }
    public double getTotalCostUsd() { return totalCostUsd.get(); }

    public void reset() {
        totalInputTokens.set(0);
        totalOutputTokens.set(0);
        totalCacheReadTokens.set(0);
        totalCacheCreationTokens.set(0);
        totalCostUsd.set(0.0);
    }
}
