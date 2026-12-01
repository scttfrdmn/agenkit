package io.agenkit.budget;

import io.agenkit.adapters.TokenUsage;
import org.junit.jupiter.api.Test;

import java.util.Map;

import static org.assertj.core.api.Assertions.*;

/** Price table, model-ID normalization and cost calculation; mirrors Go's models_test.go. */
class ModelPricingTest {

    private static TokenUsage usage(long prompt, long completion, long cacheRead, long cacheWrite) {
        return new TokenUsage(prompt, completion, prompt + completion, cacheRead, cacheWrite);
    }

    @Test
    void normalizeModelId() {
        Map<String, String> cases = Map.ofEntries(
                Map.entry("claude-sonnet-5", "claude-sonnet-5"),
                Map.entry("us.anthropic.claude-sonnet-5", "claude-sonnet-5"),
                Map.entry("eu.anthropic.claude-opus-5-5", "claude-opus-5-5"),
                Map.entry("apac.anthropic.claude-haiku-4-5", "claude-haiku-4-5"),
                Map.entry("global.anthropic.claude-sonnet-5-5", "claude-sonnet-5-5"),
                Map.entry("anthropic.claude-sonnet-4-5-20250929-v1:0", "claude-sonnet-4-5"),
                Map.entry("us.anthropic.claude-opus-4-1-20250805-v1:0", "claude-opus-4-1"),
                Map.entry("claude-sonnet-4-20250514", "claude-sonnet-4"),
                Map.entry("claude-opus-4-5@20251101", "claude-opus-4-5"),
                Map.entry("arn:aws:bedrock:us-east-1:123456789012:inference-profile/global.anthropic.claude-opus-5-5",
                        "claude-opus-5-5"),
                Map.entry("meta.llama3-1-70b-instruct-v1:0", "meta.llama3-1-70b-instruct"),
                Map.entry("gpt-4o", "gpt-4o"),
                // OpenAI-style dashed snapshot dates
                Map.entry("gpt-4o-2024-08-06", "gpt-4o"),
                Map.entry("gpt-4o-mini-2024-07-18", "gpt-4o-mini"),
                Map.entry("o3-2025-04-16", "o3"));
        cases.forEach((in, want) ->
                assertThat(ModelPricing.normalizeModelId(in)).as("normalizeModelId(%s)", in).isEqualTo(want));
    }

    @Test
    void ratesResolvesBedrockAndDatedIds() {
        ModelPricing p = new ModelPricing();
        for (String id : new String[]{
                "claude-sonnet-5",
                "us.anthropic.claude-sonnet-5",
                "global.anthropic.claude-sonnet-5",
                "arn:aws:bedrock:us-west-2:1:inference-profile/us.anthropic.claude-sonnet-5"}) {
            ModelRates r = p.rates(id).orElseThrow(() -> new AssertionError("rates(" + id + ") unknown"));
            assertThat(r.input()).as(id).isEqualTo(2.00);
            assertThat(r.output()).as(id).isEqualTo(10.00);
        }
        assertThat(p.rates("default")).as("\"default\" is the fallback, not a model").isEmpty();
        assertThat(p.rates("meta.llama3-1-70b-instruct-v1:0")).isEmpty();
        assertThat(p.rates(null)).isEmpty();
    }

    @Test
    void setRatesExactIdBeatsNormalizedMatch() {
        ModelPricing p = new ModelPricing();
        p.setRates("us.anthropic.claude-sonnet-5", new ModelRates(2.20, 11.00));

        assertThat(p.rates("us.anthropic.claude-sonnet-5").orElseThrow().input()).isEqualTo(2.20);
        assertThat(p.rates("claude-sonnet-5").orElseThrow().input()).isEqualTo(2.00);
        assertThat(new ModelPricing().rates("us.anthropic.claude-sonnet-5").orElseThrow().input())
                .as("setRates is per instance").isEqualTo(2.00);
    }

    @Test
    void calculateCostUsesNormalizedRates() {
        assertThat(ModelPricing.calculateCost("us.anthropic.claude-opus-5-5", 0, 1_000_000))
                .isCloseTo(20.00, within(1e-9));
    }

    @Test
    void calculateCostOfUnknownModelUsesDefaultPrice() {
        assertThat(ModelPricing.calculateCost("no-such-model", 1_000_000, 0)).isCloseTo(0.01, within(1e-9));
        assertThat(ModelPricing.getPricing("no-such-model")).containsExactly(0.01, 0.01);
    }

    @Test
    void claudeOpus45IsPricedAtListPrice() {
        // Was $15/$75 before #1131; the list price is $5/$25.
        assertThat(ModelPricing.getPricing("claude-opus-4-5")).containsExactly(5.00, 25.00);
    }

    @Test
    void costPricesCacheTokens() {
        ModelRates r = new ModelPricing().rates("claude-sonnet-5").orElseThrow();
        Cost c = Cost.of("claude-sonnet-5", usage(1_000_000, 1_000_000, 1_000_000, 1_000_000), r);
        // Sonnet 5: $2 input, $10 output, $0.20 cache read, $2.50 5m cache write.
        assertThat(c.inputCost()).isCloseTo(2.00, within(1e-9));
        assertThat(c.outputCost()).isCloseTo(10.00, within(1e-9));
        assertThat(c.cacheReadCost()).isCloseTo(0.20, within(1e-9));
        assertThat(c.cacheCreationCost()).isCloseTo(2.50, within(1e-9));
        assertThat(c.totalCost()).isCloseTo(14.70, within(1e-9));
    }

    @Test
    void costDerivesCacheRatesWhenUnset() {
        Cost c = Cost.of("m", usage(0, 0, 1_000_000, 1_000_000), new ModelRates(10.00, 20.00));
        assertThat(c.cacheReadCost()).as("0.1x input").isCloseTo(1.00, within(1e-9));
        assertThat(c.cacheCreationCost()).as("1.25x input").isCloseTo(12.50, within(1e-9));
    }

    @Test
    void opus55CacheRates() {
        ModelRates r = new ModelPricing().rates("global.anthropic.claude-opus-5-5").orElseThrow();
        Cost c = Cost.of("global.anthropic.claude-opus-5-5", usage(1_000_000, 0, 1_000_000, 1_000_000), r);
        assertThat(c.inputCost()).isCloseTo(4.00, within(1e-9));
        assertThat(c.cacheReadCost()).isCloseTo(0.20, within(1e-9));
        assertThat(c.cacheCreationCost()).isCloseTo(5.00, within(1e-9));
    }

    @Test
    void haiku55LongContextTier() {
        ModelRates r = new ModelPricing().rates("claude-haiku-5-5").orElseThrow();

        Cost atThreshold = Cost.of("claude-haiku-5-5", usage(100_000, 1_000_000, 0, 0), r);
        assertThat(atThreshold.outputCost()).as("prompt of exactly 100,000: standard tier")
                .isCloseTo(0.50, within(1e-9));
        assertThat(atThreshold.inputCost()).isCloseTo(100_000 / 1_000_000.0 * 0.10, within(1e-12));

        // Cache tokens count toward prompt length: 60k input + 50k cache read > 100k.
        Cost over = Cost.of("claude-haiku-5-5", usage(60_000, 1_000_000, 50_000, 0), r);
        assertThat(over.outputCost()).as("long-context output").isCloseTo(2.50, within(1e-9));
        assertThat(over.inputCost()).isCloseTo(60_000 / 1_000_000.0 * 0.50, within(1e-12));
        assertThat(over.cacheReadCost()).isCloseTo(50_000 / 1_000_000.0 * 0.05, within(1e-12));

        Cost overWrite = Cost.of("claude-haiku-5-5", usage(60_000, 0, 0, 50_000), r);
        assertThat(overWrite.cacheCreationCost()).isCloseTo(50_000 / 1_000_000.0 * 0.625, within(1e-12));
    }

    @Test
    void maxRatesCoversLongContextAndCache() {
        ModelRates m = new ModelPricing().maxRates();
        // Highest list prices in the table: Opus 4/4.1 input $15, output $75,
        // cache write $18.75, cache read $1.50.
        assertThat(m.input()).isEqualTo(15.00);
        assertThat(m.output()).isEqualTo(75.00);
        assertThat(m.cacheWrite()).isEqualTo(18.75);
        assertThat(m.cacheRead()).isEqualTo(1.50);
    }

    @Test
    void maxRatesIncludesSetRates() {
        ModelPricing p = new ModelPricing();
        p.setRates("pricey", new ModelRates(1.00, 100.00));
        assertThat(p.maxRates().output()).isEqualTo(100.00);
    }
}
