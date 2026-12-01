package io.agenkit.adapters;

import com.fasterxml.jackson.databind.ObjectMapper;
import io.agenkit.budget.BudgetLimiter;
import io.agenkit.core.Agent;
import io.agenkit.core.IntrospectionResult;
import io.agenkit.core.Message;
import org.junit.jupiter.api.Test;

import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;

import static org.assertj.core.api.Assertions.*;

/**
 * Parses canned provider responses with the real adapter code and runs the
 * resulting messages through BudgetLimiter, so the usage shape under test is
 * exactly what the adapters emit (#1131).
 */
class AdapterBudgetTest {

    private static final ObjectMapper MAPPER = new ObjectMapper();

    /** An agent that returns a fixed response, as an LlmClient-backed agent would. */
    private record FixedAgent(Message response) implements Agent {
        @Override public String getName() { return "fixed"; }
        @Override public List<String> getCapabilities() { return List.of(); }
        @Override public CompletableFuture<Message> process(Message message) {
            return CompletableFuture.completedFuture(response);
        }
        @Override public IntrospectionResult introspect() {
            return new IntrospectionResult(getName(), getCapabilities(), null, null, null);
        }
    }

    private static double spentAfterOneCall(Message response) throws Exception {
        BudgetLimiter limiter = new BudgetLimiter(new FixedAgent(response), 1000.0, null);
        limiter.process(Message.of("user", "hi")).get();
        return limiter.getCostTracker().getTotalCostUsd();
    }

    @Test
    void anthropicResponseIsPricedFromReportedUsage() throws Exception {
        Message response = AnthropicAdapter.toMessage(MAPPER.readTree("""
                {"id":"msg_1","model":"claude-sonnet-5","content":[{"type":"text","text":"hi"}],
                 "usage":{"input_tokens":1000000,"output_tokens":1000000,
                          "cache_read_input_tokens":1000000,"cache_creation_input_tokens":1000000}}
                """), "claude-sonnet-5");

        assertThat(response.getMetadata()).containsEntry("model", "claude-sonnet-5");
        assertThat(response.getMetadata().get("usage")).isInstanceOf(Map.class);
        // Sonnet 5: $2 input + $10 output + $0.20 cache read + $2.50 cache write.
        assertThat(spentAfterOneCall(response)).isCloseTo(14.70, within(1e-9));
    }

    @Test
    void anthropicModelFallsBackToResponseModel() throws Exception {
        Message response = AnthropicAdapter.toMessage(MAPPER.readTree("""
                {"model":"claude-sonnet-5","content":[{"type":"text","text":"hi"}],
                 "usage":{"input_tokens":1000000,"output_tokens":1000000}}
                """), null);

        assertThat(response.getMetadata()).containsEntry("model", "claude-sonnet-5");
        assertThat(spentAfterOneCall(response)).isCloseTo(12.00, within(1e-9));
    }

    @Test
    void openAiResponseIsPricedFromReportedUsage() throws Exception {
        // The response names a dated snapshot; the requested alias is what the table prices.
        Message response = OpenAiAdapter.toMessage(MAPPER.readTree("""
                {"model":"gpt-4o-2024-08-06","choices":[{"message":{"role":"assistant","content":"hi"}}],
                 "usage":{"prompt_tokens":1000000,"completion_tokens":1000000,"total_tokens":2000000}}
                """), "gpt-4o");

        assertThat(response.contentString()).isEqualTo("hi");
        assertThat(response.getMetadata()).containsEntry("model", "gpt-4o");
        assertThat(TokenUsage.fromMessage(response))
                .contains(new TokenUsage(1_000_000, 1_000_000, 2_000_000, 0, 0));
        // Java's table prices gpt-4o at $5/$15.
        assertThat(spentAfterOneCall(response)).isCloseTo(20.00, within(1e-9));
    }
}
