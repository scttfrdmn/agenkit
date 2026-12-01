package io.agenkit.budget;

/**
 * Thrown by {@link BudgetLimiter} when a call is attempted after the budget has
 * been spent.
 */
public final class BudgetExceededException extends RuntimeException {

    private static final long serialVersionUID = 1L;

    private final double limitUsd;
    private final double spentUsd;

    public BudgetExceededException(double limitUsd, double spentUsd) {
        super("budget exceeded: $" + String.format("%.4f", limitUsd)
                + " limit, spent $" + String.format("%.4f", spentUsd));
        this.limitUsd = limitUsd;
        this.spentUsd = spentUsd;
    }

    /** The budget, in dollars. */
    public double getLimitUsd() {
        return limitUsd;
    }

    /** The amount spent when the call was refused, in dollars. */
    public double getSpentUsd() {
        return spentUsd;
    }
}
