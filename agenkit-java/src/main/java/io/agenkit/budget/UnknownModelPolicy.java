package io.agenkit.budget;

import java.util.Locale;

/**
 * How {@link BudgetLimiter} prices a response from a model with no known price.
 */
public enum UnknownModelPolicy {

    /**
     * Record the usage at the highest known rates ({@link ModelPricing#maxRates()}),
     * then fail the call with {@link UnknownModelException}. The default, because
     * {@link BudgetLimiter} is a hard cap and must not silently price a model at
     * near zero.
     */
    ERROR("error"),

    /**
     * Record the usage at the {@code "default"} rates ({@link ModelPricing#defaultRates()})
     * and log a warning.
     */
    DEFAULT_PRICE("default_price"),

    /** Record the usage at the highest known rates and log a warning. */
    MAX_KNOWN_PRICE("max_known_price");

    private final String value;

    UnknownModelPolicy(String value) {
        this.value = value;
    }

    /** The policy's cross-language name: {@code error}, {@code default_price} or {@code max_known_price}. */
    public String value() {
        return value;
    }

    /**
     * Parses a policy from its cross-language name (case-insensitive).
     *
     * @param value {@code error}, {@code default_price} or {@code max_known_price}
     * @return the policy
     * @throws IllegalArgumentException for any other value
     */
    public static UnknownModelPolicy fromValue(String value) {
        if (value != null) {
            String v = value.strip().toLowerCase(Locale.ROOT);
            for (UnknownModelPolicy p : values()) {
                if (p.value.equals(v)) {
                    return p;
                }
            }
        }
        throw new IllegalArgumentException(
                "unknown_model_policy must be 'error', 'default_price' or 'max_known_price', got: " + value);
    }
}
