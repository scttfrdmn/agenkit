package io.agenkit.budget;

import com.fasterxml.jackson.core.type.TypeReference;
import com.fasterxml.jackson.databind.ObjectMapper;
import io.agenkit.adapters.TokenUsage;
import io.agenkit.core.Agent;
import io.agenkit.core.IntrospectionResult;
import io.agenkit.core.Message;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.Arguments;
import org.junit.jupiter.params.provider.CsvSource;
import org.junit.jupiter.params.provider.MethodSource;

import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.stream.Stream;

import static org.assertj.core.api.Assertions.*;

/**
 * Local inference is free (#1148), and the new default-model price rows exist
 * (#1149). Since #1131 a hard cap fails an unpriced model with
 * {@link UnknownModelException}, so every call to an Ollama model failed and
 * was recorded at the highest known rates.
 */
class FreeSystemsTest {

    private static final long M = 1_000_000L;

    /** Returns a response carrying fixed metadata, as an LLM adapter would. */
    private record MetadataAgent(Map<String, Object> metadata) implements Agent {
        @Override public String getName() { return "metadata-agent"; }
        @Override public List<String> getCapabilities() { return List.of(); }
        @Override public IntrospectionResult introspect() {
            return new IntrospectionResult(getName(), getCapabilities(), null, null, null);
        }

        @Override
        public CompletableFuture<Message> process(Message message) {
            Message response = Message.of("assistant", "ok");
            for (Map.Entry<String, Object> e : metadata.entrySet()) {
                response = response.withMetadata(e.getKey(), e.getValue());
            }
            return CompletableFuture.completedFuture(response);
        }
    }

    private static Map<String, Object> usage() {
        return Map.of("prompt_tokens", M, "completion_tokens", M);
    }

    static Stream<Arguments> freeResponses() throws Exception {
        ObjectMapper mapper = new ObjectMapper();
        return Stream.of(
                Arguments.of("Ollama default model with gen_ai_system=ollama",
                        Map.of("model", "llama2", "gen_ai_system", "ollama", "usage", usage())),
                Arguments.of("system matched ignoring case",
                        Map.of("model", "llama3.3", "gen_ai_system", "Ollama", "usage", usage())),
                Arguments.of("gen_ai_system=ollama_chat with a bare model ID",
                        Map.of("model", "llama2", "gen_ai_system", "ollama_chat", "usage", usage())),
                Arguments.of("remote agent: JSON round trip",
                        mapper.readValue("""
                                {"model":"llama2","gen_ai_system":"ollama",
                                 "usage":{"prompt_tokens":1000000,"completion_tokens":1000000}}
                                """, new TypeReference<Map<String, Object>>() {})),
                Arguments.of("LiteLLM ollama/ model ID, no system",
                        Map.of("model", "ollama/llama2", "usage", usage())),
                Arguments.of("LiteLLM ollama_chat/ model ID, no system",
                        Map.of("model", "ollama_chat/llama2", "usage", usage())));
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("freeResponses")
    void freeResponseUnderHardCapRecordsZeroAndDoesNotFail(String shape, Map<String, Object> metadata)
            throws Exception {
        BudgetLimiter limiter = new BudgetLimiter(new MetadataAgent(metadata), 0.01, null, UnknownModelPolicy.ERROR);

        // Twice: any charge on the first call would exhaust the $0.01 budget before the second.
        limiter.process(Message.of("user", "1")).get();
        limiter.process(Message.of("user", "2")).get();

        CostTracker tracker = limiter.getCostTracker();
        assertThat(tracker.getTotalCostUsd()).as(shape).isZero();
        assertThat(tracker.getTotalInputTokens()).as(shape).isEqualTo(2 * M);
        assertThat(tracker.getTotalOutputTokens()).as(shape).isEqualTo(2 * M);
    }

    @Test
    void freeModelIdCostsZeroOutsideTheLimiter() {
        assertThat(ModelPricing.calculateCost("ollama/llama2", 1_000_000, 1_000_000)).isZero();
        assertThat(ModelPricing.getPricing("ollama_chat/llama2")).containsExactly(0.0, 0.0);
        assertThat(new CostTracker(null).recordUsage("ollama/llama2", new TokenUsage(M, M, 2 * M, 0, 0))
                .totalCost()).isZero();
    }

    /** Precedence: rates set with setRates, then the free rule, then the built-in table. */
    @ParameterizedTest
    @CsvSource(nullValues = "null", value = {
            "llama2, ollama",       // free by system
            "ollama/llama2, null",  // free by LiteLLM prefix
    })
    void freeResponseWithExplicitRatesIsChargedThoseRates(String model, String system) throws Exception {
        Map<String, Object> metadata = new HashMap<>(Map.of("model", model, "usage", usage()));
        if (system != null) {
            metadata.put("gen_ai_system", system);
        }
        BudgetLimiter limiter = new BudgetLimiter(new MetadataAgent(metadata), 1000.0, null, UnknownModelPolicy.ERROR);
        limiter.getCostTracker().getPricing().setRates(model, new ModelRates(1.00, 2.00)); // e.g. a metered GPU host

        limiter.process(Message.of("user", "hi")).get();

        assertThat(limiter.getCostTracker().getTotalCostUsd()).isCloseTo(3.00, within(1e-9));
        assertThat(limiter.getCostTracker().recordUsage(model, new TokenUsage(M, M, 2 * M, 0, 0)).totalCost())
                .isCloseTo(3.00, within(1e-9));
    }

    @ParameterizedTest
    @CsvSource(nullValues = "null", value = {
            "ollama, null, true",
            "' OLLAMA ', null, true",
            "ollama_chat, llama2, true",
            "null, ollama/llama2, true",
            "null, OLLAMA_CHAT/llama2, true",
            "openai, llama2, false",
            "null, llama2, false",
            "null, my-ollama/llama2, false",
            "null, null, false",
    })
    void isFreeMatchesSystemOrLiteLlmPrefix(String system, String model, boolean expected) {
        assertThat(ModelPricing.isFree(model, system)).isEqualTo(expected);
    }

    static Stream<Arguments> cloudResponses() {
        return Stream.of(
                // gemini-2.0-flash shut down 2026-06-01 and is not in the table.
                Arguments.of("unknown cloud model", Map.of("model", "gemini-2.0-flash", "usage", usage())),
                Arguments.of("local model ID served by a cloud system",
                        Map.of("model", "llama2", "gen_ai_system", "openai", "usage", usage())),
                Arguments.of("local model ID with no system", Map.of("model", "llama2", "usage", usage())));
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("cloudResponses")
    void unknownCloudModelUnderHardCapStillFails(String shape, Map<String, Object> metadata) {
        BudgetLimiter limiter = new BudgetLimiter(new MetadataAgent(metadata), 1000.0, null, UnknownModelPolicy.ERROR);

        assertThatThrownBy(() -> limiter.process(Message.of("user", "hi")).get())
                .as(shape)
                .cause()
                .isInstanceOf(UnknownModelException.class);
        assertThat(limiter.getCostTracker().getTotalCostUsd()).as(shape).isPositive();
    }

    @ParameterizedTest
    @CsvSource({
            "gpt-6-luna, 0.10, 0.50, 0.01",
            // Google's rates from 2027-01-01, the higher of its two published prices.
            "gemini-3.6-flash, 1.50, 7.50, 0.15",
    })
    void newPriceRowsArePricedUnderHardCap(String model, double input, double output, double cacheRead)
            throws Exception {
        ModelRates rates = new ModelPricing().rates(model).orElseThrow();
        assertThat(rates.input()).isEqualTo(input);
        assertThat(rates.output()).isEqualTo(output);
        assertThat(rates.cacheRead()).isEqualTo(cacheRead);

        BudgetLimiter limiter = new BudgetLimiter(
                new MetadataAgent(Map.of("model", model, "usage", usage())), 1000.0, null, UnknownModelPolicy.ERROR);
        limiter.process(Message.of("user", "hi")).get();
        assertThat(limiter.getCostTracker().getTotalCostUsd()).isCloseTo(input + output, within(1e-9));
    }
}
