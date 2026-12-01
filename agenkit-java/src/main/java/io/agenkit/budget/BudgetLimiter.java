package io.agenkit.budget;

import io.agenkit.adapters.TokenUsage;
import io.agenkit.core.Agent;
import io.agenkit.core.IntrospectionResult;
import io.agenkit.core.Message;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;

import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Optional;
import java.util.concurrent.CompletableFuture;

/**
 * Agent wrapper that enforces a USD cost budget (a hard cap).
 *
 * <p>Before each call the limiter fails with {@link BudgetExceededException} once
 * the budget has been spent. After each call it records the response's cost:
 * <ul>
 *   <li>Usage is read with {@link TokenUsage#fromMessage(Message)}, which accepts
 *       both key conventions ({@code prompt_tokens}/{@code completion_tokens} and
 *       {@code input_tokens}/{@code output_tokens}), the cache keys, and any
 *       numeric value type. Prompt-cache reads and writes are priced. Only a
 *       response with no usage metadata falls back to estimating tokens as
 *       characters / 4. Before #1131 every call was estimated this way.</li>
 *   <li>The model is the response's {@code metadata["model"]}, else the
 *       configured model, else {@code "unknown"}.</li>
 *   <li>A free response ({@link ModelPricing#isFree}: its
 *       {@code metadata["gen_ai_system"]} is {@code ollama} or
 *       {@code ollama_chat}, or its model is a LiteLLM {@code ollama/} ID)
 *       records its tokens at $0 and never fails
 *       (#1148), unless {@link ModelPricing#setRates} priced its model:
 *       explicit rates come first, then the free rule, then the built-in
 *       table.</li>
 *   <li>A model with no known price is handled by the {@link UnknownModelPolicy}
 *       ({@link UnknownModelPolicy#ERROR} by default).</li>
 * </ul>
 *
 * <pre>{@code
 * BudgetLimiter limiter = new BudgetLimiter(agent, 10.00, "claude-sonnet-5");
 * limiter.getCostTracker().getPricing()
 *         .setRates("my-local-model", new ModelRates(0, 0)); // a free local model
 * }</pre>
 */
public final class BudgetLimiter implements Agent {

    private static final Logger log = LoggerFactory.getLogger(BudgetLimiter.class);

    private final Agent inner;
    private final double maxBudgetUsd;
    private final CostTracker costTracker;
    private final UnknownModelPolicy unknownModelPolicy;

    /** Creates a limiter with {@link UnknownModelPolicy#ERROR}. */
    public BudgetLimiter(Agent inner, double maxBudgetUsd, String model) {
        this(inner, maxBudgetUsd, model, UnknownModelPolicy.ERROR);
    }

    /**
     * @param inner the agent to wrap
     * @param maxBudgetUsd the budget, in dollars
     * @param model the fallback model for responses that do not name one (may be null)
     * @param unknownModelPolicy how to price a model with no known price
     *     (null means {@link UnknownModelPolicy#ERROR})
     */
    public BudgetLimiter(Agent inner, double maxBudgetUsd, String model, UnknownModelPolicy unknownModelPolicy) {
        this.inner = inner;
        this.maxBudgetUsd = maxBudgetUsd;
        this.costTracker = new CostTracker(model);
        this.unknownModelPolicy = unknownModelPolicy != null ? unknownModelPolicy : UnknownModelPolicy.ERROR;
    }

    @Override
    public String getName() { return inner.getName() + "[budget]"; }

    @Override
    public List<String> getCapabilities() { return inner.getCapabilities(); }

    /**
     * Processes the message if budget remains, then records the response's cost.
     *
     * <p>The returned future fails with {@link BudgetExceededException} when the
     * budget is already spent, and with {@link UnknownModelException} (after
     * recording at the highest known rates) when the response's model has no
     * known price under {@link UnknownModelPolicy#ERROR}.
     */
    @Override
    public CompletableFuture<Message> process(Message message) {
        double spent = costTracker.getTotalCostUsd();
        if (spent >= maxBudgetUsd) {
            return CompletableFuture.failedFuture(new BudgetExceededException(maxBudgetUsd, spent));
        }

        int estimatedInputTokens = message.contentString().length() / 4;
        return inner.process(message).thenApply(response -> {
            recordResponseCost(estimatedInputTokens, response);
            return response
                    .withMetadata("cost_usd", costTracker.getTotalCostUsd())
                    .withMetadata("budget_remaining",
                            maxBudgetUsd - costTracker.getTotalCostUsd());
        });
    }

    /**
     * Records the cost of one response.
     *
     * @throws UnknownModelException after recording, when the policy is
     *     {@link UnknownModelPolicy#ERROR} and the model has no known price
     */
    private void recordResponseCost(int estimatedInputTokens, Message response) {
        TokenUsage usage = TokenUsage.fromMessage(response).orElseGet(() -> {
            log.debug("no usage metadata in response, estimating tokens from characters");
            int estimatedOutputTokens = response.contentString().length() / 4;
            return new TokenUsage(estimatedInputTokens, estimatedOutputTokens,
                    (long) estimatedInputTokens + estimatedOutputTokens, 0, 0);
        });

        String model = modelOf(response);
        Object system = response.getMetadata().get(ModelPricing.GEN_AI_SYSTEM_METADATA_KEY);
        ModelPricing pricing = costTracker.getPricing();
        // Rates set with setRates, then $0 for a free response, then the built-in table.
        Optional<ModelRates> known = pricing.responseRates(model, system instanceof String s ? s : null);
        ModelRates rates;
        if (known.isPresent()) {
            rates = known.get();
        } else {
            rates = unknownModelPolicy == UnknownModelPolicy.DEFAULT_PRICE
                    ? pricing.defaultRates()
                    : pricing.maxRates();
            if (unknownModelPolicy != UnknownModelPolicy.ERROR) {
                log.warn("unknown model '{}', recording cost with {} pricing", model, unknownModelPolicy.value());
            }
        }

        costTracker.recordUsageAt(model, usage, rates);
        if (known.isEmpty() && unknownModelPolicy == UnknownModelPolicy.ERROR) {
            throw new UnknownModelException(model);
        }
    }

    private String modelOf(Message response) {
        Object model = response.getMetadata().get("model");
        if (model instanceof String s && !s.isBlank()) {
            return s;
        }
        String configured = costTracker.getModel();
        return configured != null && !configured.isBlank() ? configured : "unknown";
    }

    public double getRemainingBudget() {
        return maxBudgetUsd - costTracker.getTotalCostUsd();
    }

    /** The tracker that records this limiter's spend; use {@code getPricing().setRates} to price a model. */
    public CostTracker getCostTracker() { return costTracker; }

    /** The policy for models with no known price. */
    public UnknownModelPolicy getUnknownModelPolicy() { return unknownModelPolicy; }

    @Override
    public IntrospectionResult introspect() {
        Map<String, Object> state = new HashMap<>();
        state.put("maxBudgetUsd", maxBudgetUsd);
        state.put("spentUsd", costTracker.getTotalCostUsd());
        state.put("remainingUsd", getRemainingBudget());
        state.put("unknownModelPolicy", unknownModelPolicy.value());
        return new IntrospectionResult(getName(), getCapabilities(), null, state, null);
    }
}
