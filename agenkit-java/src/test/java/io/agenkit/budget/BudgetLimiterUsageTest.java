package io.agenkit.budget;

import com.fasterxml.jackson.core.type.TypeReference;
import com.fasterxml.jackson.databind.ObjectMapper;
import io.agenkit.core.Agent;
import io.agenkit.core.IntrospectionResult;
import io.agenkit.core.Message;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.Arguments;
import org.junit.jupiter.params.provider.MethodSource;

import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.stream.Stream;

import static org.assertj.core.api.Assertions.*;

/**
 * BudgetLimiter records the cost of the usage adapters actually report (#1131).
 * Before the fix it estimated characters / 4 from the request and response
 * text, so 1M+1M-token responses recorded about $0 and a hard budget never
 * tripped.
 */
class BudgetLimiterUsageTest {

    /** Returns a fixed model and usage map, the shape an LLM adapter puts in response metadata. */
    static final class UsageAgent implements Agent {
        private final String model;
        private final Map<String, Object> usage;

        UsageAgent(String model, Map<String, Object> usage) {
            this.model = model;
            this.usage = usage;
        }

        @Override public String getName() { return "usage-agent"; }
        @Override public List<String> getCapabilities() { return List.of(); }
        @Override public IntrospectionResult introspect() {
            return new IntrospectionResult(getName(), getCapabilities(), null, null, null);
        }

        @Override
        public CompletableFuture<Message> process(Message message) {
            Message response = Message.of("assistant", "ok").withMetadata("usage", usage);
            if (model != null) {
                response = response.withMetadata("model", model);
            }
            return CompletableFuture.completedFuture(response);
        }
    }

    static double spent(BudgetLimiter limiter) {
        return (double) limiter.introspect().getState().get("spentUsd");
    }

    /** Returns m after a JSON encode/decode, as a remote agent's metadata arrives (Integer values). */
    static Map<String, Object> jsonRoundTrip(Map<String, Object> m) throws Exception {
        ObjectMapper mapper = new ObjectMapper();
        return mapper.readValue(mapper.writeValueAsString(m), new TypeReference<Map<String, Object>>() {});
    }

    static Stream<Arguments> adapterUsageShapes() throws Exception {
        long m = 1_000_000L;
        return Stream.of(
                // AnthropicAdapter: input_tokens/output_tokens/total_tokens as Long
                Arguments.of("anthropic", "claude-sonnet-5",
                        Map.of("input_tokens", m, "output_tokens", m, "total_tokens", 2 * m),
                        12.00),
                // AnthropicAdapter with prompt caching: normalized cache keys as Long
                Arguments.of("anthropic + cache", "us.anthropic.claude-sonnet-5",
                        Map.of("input_tokens", m, "output_tokens", m, "total_tokens", 2 * m,
                                "cache_read_tokens", m, "cache_creation_tokens", m),
                        2.00 + 10.00 + 0.20 + 2.50),
                // Raw Anthropic API usage passed through by a custom agent (Integer, provider cache aliases)
                Arguments.of("anthropic raw", "claude-sonnet-5",
                        Map.of("input_tokens", 1_000_000, "output_tokens", 1_000_000,
                                "cache_read_input_tokens", 1_000_000, "cache_creation_input_tokens", 1_000_000),
                        2.00 + 10.00 + 0.20 + 2.50),
                // OpenAiAdapter: prompt_tokens/completion_tokens/total_tokens as Long
                Arguments.of("openai", "gpt-4o",
                        Map.of("prompt_tokens", m, "completion_tokens", m, "total_tokens", 2 * m),
                        5.00 + 15.00),
                // OpenAI-compatible response naming a dated snapshot: priced as gpt-4o, no UnknownModelException
                Arguments.of("openai (dated snapshot)", "gpt-4o-2024-08-06",
                        Map.of("prompt_tokens", m, "completion_tokens", m, "total_tokens", 2 * m),
                        5.00 + 15.00),
                // Bedrock-style usage under an inference-profile ID (Integer)
                Arguments.of("bedrock", "us.anthropic.claude-sonnet-5",
                        Map.of("prompt_tokens", 1_000_000, "completion_tokens", 1_000_000, "total_tokens", 2_000_000),
                        12.00),
                // Remote agent: JSON round-trip through Jackson (Integer)
                Arguments.of("remote (JSON round-trip)", "us.anthropic.claude-sonnet-5",
                        jsonRoundTrip(Map.of("prompt_tokens", m, "completion_tokens", m)),
                        12.00),
                // Remote agent from a JavaScript peer (Double)
                Arguments.of("remote (Double)", "global.anthropic.claude-sonnet-5",
                        Map.of("input_tokens", 1_000_000.0, "output_tokens", 1_000_000.0),
                        12.00));
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("adapterUsageShapes")
    void recordsCostForEveryAdapterUsageShape(String adapter, String model, Map<String, Object> usage,
                                              double want) throws Exception {
        BudgetLimiter limiter = new BudgetLimiter(new UsageAgent(model, usage), 1000.0, "claude-sonnet-5");

        limiter.process(Message.of("user", "hi")).get();

        assertThat(spent(limiter)).isCloseTo(want, within(1e-9));
    }

    /**
     * The #1114/#1131 reproduction: 1M+1M tokens on claude-sonnet-5 under a
     * $0.50 hard budget. Before the fix the call recorded ~$0 and the second
     * call went through.
     */
    @Test
    void issue1131Reproduction() throws Exception {
        BudgetLimiter limiter = new BudgetLimiter(
                new UsageAgent("us.anthropic.claude-sonnet-5",
                        Map.of("prompt_tokens", 1_000_000, "completion_tokens", 1_000_000,
                                "total_tokens", 2_000_000)),
                0.50, "claude-sonnet-5");

        limiter.process(Message.of("user", "1")).get();
        assertThat(spent(limiter)).isCloseTo(12.00, within(1e-9));

        assertThatThrownBy(() -> limiter.process(Message.of("user", "2")).get())
                .hasCauseInstanceOf(BudgetExceededException.class)
                .hasMessageContaining("budget exceeded");
    }
}
