package io.agenkit.budget;

import io.agenkit.adapters.TokenUsage;
import io.agenkit.budget.BudgetLimiterUsageTest.UsageAgent;
import io.agenkit.core.Message;
import io.agenkit.helpers.MockAgent;
import org.junit.jupiter.api.Test;

import java.util.Map;

import static org.assertj.core.api.Assertions.*;

class BudgetManagerTest {

    @Test
    void processSucceedsWithinBudget() throws Exception {
        MockAgent inner = new MockAgent("agent", "response");
        BudgetLimiter limiter = new BudgetLimiter(inner, 1.0, "gpt-4o-mini");

        Message response = limiter.process(Message.of("user", "hello")).get();
        assertThat(response.contentString()).isEqualTo("response");
    }

    @Test
    void responseIncludesCostMetadata() throws Exception {
        MockAgent inner = new MockAgent("agent", "result");
        BudgetLimiter limiter = new BudgetLimiter(inner, 1.0, "gpt-4o-mini");

        Message response = limiter.process(Message.of("user", "test input")).get();
        assertThat(response.getMetadata()).containsKey("cost_usd");
        assertThat(response.getMetadata()).containsKey("budget_remaining");
    }

    @Test
    void getNameIncludesBudgetSuffix() {
        MockAgent inner = new MockAgent("my-agent");
        BudgetLimiter limiter = new BudgetLimiter(inner, 0.5, "gpt-4o-mini");
        assertThat(limiter.getName()).contains("budget");
    }

    @Test
    void remainingBudgetStartsAtMax() {
        MockAgent inner = new MockAgent("agent", "ok");
        BudgetLimiter limiter = new BudgetLimiter(inner, 2.0, "gpt-4o-mini");
        assertThat(limiter.getRemainingBudget()).isEqualTo(2.0);
    }

    @Test
    void remainingBudgetDecreasesAfterCall() throws Exception {
        MockAgent inner = new MockAgent("agent", "ok");
        BudgetLimiter limiter = new BudgetLimiter(inner, 1.0, "gpt-4o-mini");

        limiter.process(Message.of("user", "hello world")).get();

        assertThat(limiter.getRemainingBudget()).isLessThan(1.0);
    }

    @Test
    void exceedingBudgetThrowsException() throws Exception {
        MockAgent inner = new MockAgent("agent", "costly");
        // Extremely small budget
        BudgetLimiter limiter = new BudgetLimiter(inner, 0.0, "gpt-4o");

        assertThatThrownBy(() -> limiter.process(Message.of("user", "query")).get())
                .hasCauseInstanceOf(BudgetExceededException.class)
                .hasMessageContaining("budget");
    }

    @Test
    void introspectIncludesBudgetState() {
        MockAgent inner = new MockAgent("agent", "ok");
        BudgetLimiter limiter = new BudgetLimiter(inner, 5.0, "gpt-4o-mini");
        var state = limiter.introspect().getState();
        assertThat(state).containsKey("maxBudgetUsd");
        assertThat(state).containsKey("spentUsd");
        assertThat(state).containsKey("remainingUsd");
    }

    @Test
    void costTrackerStartsAtZero() {
        CostTracker tracker = new CostTracker("gpt-4o-mini");
        assertThat(tracker.getTotalCostUsd()).isEqualTo(0.0);
        assertThat(tracker.getTotalInputTokens()).isEqualTo(0L);
        assertThat(tracker.getTotalOutputTokens()).isEqualTo(0L);
    }

    @Test
    void costTrackerRecordsTokens() {
        CostTracker tracker = new CostTracker("gpt-4o-mini");
        tracker.record(1000, 500);
        assertThat(tracker.getTotalInputTokens()).isEqualTo(1000L);
        assertThat(tracker.getTotalOutputTokens()).isEqualTo(500L);
        assertThat(tracker.getTotalCostUsd()).isGreaterThan(0.0);
    }

    @Test
    void costTrackerResetClearsAllCounters() {
        CostTracker tracker = new CostTracker("gpt-4o-mini");
        tracker.record(2000, 1000);
        tracker.recordUsage("claude-sonnet-5", new TokenUsage(10, 10, 20, 5, 5));
        tracker.reset();
        assertThat(tracker.getTotalCostUsd()).isEqualTo(0.0);
        assertThat(tracker.getTotalInputTokens()).isEqualTo(0L);
        assertThat(tracker.getTotalOutputTokens()).isEqualTo(0L);
        assertThat(tracker.getTotalCacheReadTokens()).isEqualTo(0L);
        assertThat(tracker.getTotalCacheCreationTokens()).isEqualTo(0L);
    }

    // --- usage and unknown models (#1131) ---

    private static UsageAgent promptOnly(String model) {
        return new UsageAgent(model, Map.of("prompt_tokens", 1_000_000, "completion_tokens", 0));
    }

    @Test
    void recordsReportedUsageInsteadOfEstimate() throws Exception {
        BudgetLimiter limiter = new BudgetLimiter(
                new UsageAgent("claude-sonnet-5", Map.of("input_tokens", 1_000_000L, "output_tokens", 1_000_000L)),
                100.0, "gpt-4o-mini");

        Message response = limiter.process(Message.of("user", "hello")).get();

        CostTracker tracker = limiter.getCostTracker();
        assertThat(tracker.getTotalInputTokens()).isEqualTo(1_000_000L);
        assertThat(tracker.getTotalOutputTokens()).isEqualTo(1_000_000L);
        assertThat(tracker.getTotalCostUsd()).isCloseTo(12.00, within(1e-9));
        assertThat((double) response.getMetadata().get("cost_usd")).isCloseTo(12.00, within(1e-9));
    }

    @Test
    void estimatesFromCharactersOnlyWhenResponseHasNoUsage() throws Exception {
        // "hello world" is 11 characters -> 2 estimated input tokens; "ok" -> 0 output tokens.
        BudgetLimiter limiter = new BudgetLimiter(new MockAgent("agent", "ok"), 1.0, "gpt-4o-mini");

        limiter.process(Message.of("user", "hello world")).get();

        assertThat(limiter.getCostTracker().getTotalInputTokens()).isEqualTo(2L);
        assertThat(limiter.getCostTracker().getTotalCostUsd()).isCloseTo(2 * 0.15 / 1_000_000, within(1e-15));
    }

    @Test
    void responseWithoutModelIsPricedAtConfiguredModel() throws Exception {
        BudgetLimiter limiter = new BudgetLimiter(
                new UsageAgent(null, Map.of("prompt_tokens", 1_000_000, "completion_tokens", 1_000_000)),
                100.0, "claude-sonnet-5");

        limiter.process(Message.of("user", "hi")).get();

        assertThat(limiter.getCostTracker().getTotalCostUsd()).isCloseTo(12.00, within(1e-9));
    }

    @Test
    void unknownModelUnderHardCapFailsAndRecordsConservatively() {
        BudgetLimiter limiter = new BudgetLimiter(promptOnly("meta.llama3-1-70b-instruct-v1:0"), 100.0, "gpt-4o-mini");
        assertThat(limiter.getUnknownModelPolicy()).isEqualTo(UnknownModelPolicy.ERROR);

        assertThatThrownBy(() -> limiter.process(Message.of("user", "hi")).get())
                .cause()
                .isInstanceOfSatisfying(UnknownModelException.class,
                        e -> assertThat(e.getModel()).isEqualTo("meta.llama3-1-70b-instruct-v1:0"));
        // Recorded at the highest known input rate ($15/M), not the $0.01/M default.
        assertThat(limiter.getCostTracker().getTotalCostUsd()).isCloseTo(15.00, within(1e-9));
    }

    @Test
    void noModelAnywhereIsUnknown() {
        BudgetLimiter limiter = new BudgetLimiter(promptOnly(null), 100.0, null);

        assertThatThrownBy(() -> limiter.process(Message.of("user", "hi")).get())
                .cause()
                .isInstanceOfSatisfying(UnknownModelException.class,
                        e -> assertThat(e.getModel()).isEqualTo("unknown"));
    }

    @Test
    void defaultPricePolicyRecordsFallbackPrice() throws Exception {
        BudgetLimiter limiter = new BudgetLimiter(promptOnly("local-model"), 100.0, null,
                UnknownModelPolicy.DEFAULT_PRICE);

        limiter.process(Message.of("user", "hi")).get();

        assertThat(limiter.getCostTracker().getTotalCostUsd()).isCloseTo(0.01, within(1e-9));
    }

    @Test
    void maxKnownPricePolicyRecordsMaxRates() throws Exception {
        BudgetLimiter limiter = new BudgetLimiter(promptOnly("local-model"), 100.0, null,
                UnknownModelPolicy.MAX_KNOWN_PRICE);

        limiter.process(Message.of("user", "hi")).get();

        assertThat(limiter.getCostTracker().getTotalCostUsd()).isCloseTo(15.00, within(1e-9));
    }

    @Test
    void pricingAModelClearsUnknownModelError() throws Exception {
        BudgetLimiter limiter = new BudgetLimiter(promptOnly("local-model"), 100.0, null);
        limiter.getCostTracker().getPricing().setRates("local-model", new ModelRates(0, 0)); // a free local model

        Message response = limiter.process(Message.of("user", "hi")).get();

        assertThat(response.contentString()).isEqualTo("ok");
        assertThat(limiter.getCostTracker().getTotalCostUsd()).isEqualTo(0.0);
    }

    @Test
    void unknownModelPolicyParsesCrossLanguageNames() {
        assertThat(UnknownModelPolicy.fromValue("error")).isEqualTo(UnknownModelPolicy.ERROR);
        assertThat(UnknownModelPolicy.fromValue("default_price")).isEqualTo(UnknownModelPolicy.DEFAULT_PRICE);
        assertThat(UnknownModelPolicy.fromValue("max_known_price")).isEqualTo(UnknownModelPolicy.MAX_KNOWN_PRICE);
        assertThatThrownBy(() -> UnknownModelPolicy.fromValue("free"))
                .isInstanceOf(IllegalArgumentException.class);
        assertThatThrownBy(() -> UnknownModelPolicy.fromValue(null))
                .isInstanceOf(IllegalArgumentException.class);
    }

    @Test
    void recordedCostCarriesCacheBreakdown() {
        CostTracker tracker = new CostTracker(null);

        Cost cost = tracker.recordUsage("global.anthropic.claude-opus-5-5",
                new TokenUsage(1_000_000, 0, 1_000_000, 1_000_000, 1_000_000));

        // Opus 5.5: $4 input, $0.20 cache read, $5 5m cache write.
        assertThat(cost.inputCost()).isCloseTo(4.00, within(1e-9));
        assertThat(cost.cacheReadCost()).isCloseTo(0.20, within(1e-9));
        assertThat(cost.cacheCreationCost()).isCloseTo(5.00, within(1e-9));
        assertThat(cost.totalCost()).isCloseTo(9.20, within(1e-9));
        assertThat(tracker.getTotalCostUsd()).isCloseTo(9.20, within(1e-9));
        assertThat(tracker.getTotalCacheReadTokens()).isEqualTo(1_000_000L);
        assertThat(tracker.getTotalCacheCreationTokens()).isEqualTo(1_000_000L);
        assertThat(cost.toMap())
                .containsEntry("cache_read_tokens", 1_000_000L)
                .containsEntry("cache_creation_cost", 5.00);
    }

    @Test
    void costTrackerRecordUsageUsesDefaultPriceForUnknownModel() {
        CostTracker tracker = new CostTracker(null);
        tracker.recordUsage("local-model", new TokenUsage(1_000_000, 0, 1_000_000, 0, 0));
        assertThat(tracker.getTotalCostUsd()).isCloseTo(0.01, within(1e-9));
    }
}
