package io.agenkit.budget;

/**
 * Thrown by a {@link BudgetLimiter} with {@link UnknownModelPolicy#ERROR} when a
 * response comes from a model with no known price.
 *
 * <p>The call's usage has already been recorded at the highest known rates
 * ({@link ModelPricing#maxRates()}), so the budget stays conservative. Price the
 * model with {@code limiter.getCostTracker().getPricing().setRates(...)} to clear
 * the error, or choose another {@link UnknownModelPolicy}.
 */
public final class UnknownModelException extends RuntimeException {

    private static final long serialVersionUID = 1L;

    private final String model;

    public UnknownModelException(String model) {
        super("budget: no price for model '" + model + "'; set one with "
                + "CostTracker.getPricing().setRates or choose another UnknownModelPolicy "
                + "(its usage was recorded at the highest known rates)");
        this.model = model;
    }

    /** The model ID that has no known price. */
    public String getModel() {
        return model;
    }
}
