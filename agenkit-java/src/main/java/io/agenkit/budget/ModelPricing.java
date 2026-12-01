package io.agenkit.budget;

import org.slf4j.Logger;
import org.slf4j.LoggerFactory;

import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Optional;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;
import java.util.regex.Pattern;

/**
 * Pricing data for LLM models, in dollars per 1 million tokens.
 *
 * <p>Claude prices are Anthropic's first-party list prices as published on
 * 2026-11-30 (https://platform.claude.com/docs/en/about-claude/pricing), with
 * per-model prompt-cache rates and the Claude Haiku 5.5 tier above 100,000
 * prompt tokens. The Claude rows match Go's {@code budget.NewModelPricing}.
 *
 * <p>Model IDs are matched exactly first, then after
 * {@link #normalizeModelId(String)}, so Bedrock inference-profile IDs such as
 * {@code us.anthropic.claude-sonnet-5} and dated IDs such as
 * {@code claude-sonnet-4-20250514} resolve to their base model. Bedrock and
 * other cloud platforms set their own prices: regional and multi-region
 * Bedrock endpoints for Claude 4.5 and later cost about 10% more than global
 * ones. Call {@link #setRates(String, ModelRates)} with the exact ID you use
 * when the list price is not what you pay; an exact ID takes precedence.
 *
 * <p>Local inference is free: a response from one of the {@link #FREE_SYSTEMS},
 * or with a model ID starting with one of the {@link #FREE_MODEL_PREFIXES},
 * costs $0 and is never an unknown model (#1148). See {@link #isFree(String, String)}.
 * Rates set with {@code setRates} take precedence over this rule, and it takes
 * precedence over the built-in table.
 *
 * <p>Each instance has its own table, so {@code setRates} affects only that
 * instance (for example {@code limiter.getCostTracker().getPricing()}). The
 * static {@link #getPricing(String)} and {@link #calculateCost(String, int, int)}
 * read the built-in table.
 *
 * <pre>{@code
 * ModelPricing pricing = new ModelPricing();
 * pricing.setRates("us.anthropic.claude-sonnet-5", new ModelRates(2.20, 11.00, 0.22, 2.75));
 * }</pre>
 */
public final class ModelPricing {

    private static final Logger log = LoggerFactory.getLogger(ModelPricing.class);

    /** Key of the fallback rates. Never a known model. */
    private static final String DEFAULT_KEY = "default";

    /** Trailing snapshot date: claude-sonnet-4-20250514. */
    private static final Pattern DATE_SUFFIX = Pattern.compile("-\\d{8}$");
    /** Trailing Bedrock model version: -v1:0, -v2. */
    private static final Pattern VERSION_SUFFIX = Pattern.compile("-v\\d+(:\\d+)?$");
    /** Trailing OpenAI snapshot date: gpt-4o-2024-08-06. */
    private static final Pattern DASHED_DATE_SUFFIX = Pattern.compile("-\\d{4}-\\d{2}-\\d{2}$");

    /**
     * The response metadata key naming the provider that served it
     * (OpenTelemetry {@code gen_ai.system}), spelled as Python's
     * {@code METADATA_KEY_GEN_AI_SYSTEM} and Go's {@code agenkit.MetadataKeyGenAISystem}.
     */
    public static final String GEN_AI_SYSTEM_METADATA_KEY = "gen_ai_system";

    /**
     * Providers whose responses cost nothing (local inference), in lower case.
     * Matched ignoring case against a response's
     * {@link #GEN_AI_SYSTEM_METADATA_KEY} metadata.
     */
    public static final Set<String> FREE_SYSTEMS = Set.of("ollama", "ollama_chat");

    /**
     * Model ID prefixes that LiteLLM routes to a free provider
     * ({@code ollama/llama2}), in lower case. Matched ignoring case.
     */
    public static final List<String> FREE_MODEL_PREFIXES = List.of("ollama/", "ollama_chat/");

    /** The all-zero rates of a free response. */
    static final ModelRates FREE_RATES = new ModelRates(0, 0);

    private static final Map<String, ModelRates> BUILT_IN_RATES = builtInRates();
    private static final ModelPricing BUILT_IN = new ModelPricing();

    private final Map<String, ModelRates> prices = new ConcurrentHashMap<>(BUILT_IN_RATES);

    /** The rates set with {@link #setRates}; these win over the free rule. */
    private final Map<String, ModelRates> userPrices = new ConcurrentHashMap<>();

    /** Creates a pricing table initialized with the built-in rates. */
    public ModelPricing() {}

    /** Claude rates in the column order of Anthropic's price list: input, output, 5m cache write, cache read. */
    private static ModelRates claude(double input, double output, double cacheWrite, double cacheRead) {
        return new ModelRates(input, output, cacheRead, cacheWrite);
    }

    private static Map<String, ModelRates> builtInRates() {
        ModelRates haiku55 = claude(0.10, 0.50, 0.125, 0.01)
                .withLongContext(100_000, claude(0.50, 2.50, 0.625, 0.05));

        Map<String, ModelRates> m = new LinkedHashMap<>();
        // OpenAI
        m.put("gpt-6-luna", new ModelRates(0.10, 0.50, 0.01, 0));
        m.put("gpt-4o", new ModelRates(5.0, 15.0));
        m.put("gpt-4o-mini", new ModelRates(0.15, 0.60));
        m.put("gpt-4-turbo", new ModelRates(10.0, 30.0));
        m.put("gpt-3.5-turbo", new ModelRates(0.50, 1.50));

        // Anthropic: input, output, 5m cache write, cache read
        m.put("claude-fable-5-2", claude(8.00, 40.00, 10.00, 0.20));
        m.put("claude-mythos-5-2", claude(8.00, 40.00, 10.00, 0.20));
        m.put("claude-fable-5-1", claude(10.00, 50.00, 12.50, 0.25));
        m.put("claude-mythos-5-1", claude(10.00, 50.00, 12.50, 0.25));
        m.put("claude-fable-5", claude(10.00, 50.00, 12.50, 1.00));
        m.put("claude-mythos-5", claude(10.00, 50.00, 12.50, 1.00));
        m.put("claude-opus-5-5", claude(4.00, 20.00, 5.00, 0.20));
        m.put("claude-opus-5", claude(5.00, 25.00, 6.25, 0.50));
        m.put("claude-opus-4-8", claude(5.00, 25.00, 6.25, 0.50));
        m.put("claude-opus-4-7", claude(5.00, 25.00, 6.25, 0.50));
        m.put("claude-opus-4-6", claude(5.00, 25.00, 6.25, 0.50));
        m.put("claude-opus-4-5", claude(5.00, 25.00, 6.25, 0.50));
        m.put("claude-opus-4-1", claude(15.00, 75.00, 18.75, 1.50));
        m.put("claude-opus-4", claude(15.00, 75.00, 18.75, 1.50));
        m.put("claude-opus-4-0", claude(15.00, 75.00, 18.75, 1.50));
        m.put("claude-sonnet-5-5", claude(2.00, 10.00, 2.50, 0.10));
        m.put("claude-sonnet-5", claude(2.00, 10.00, 2.50, 0.20));
        m.put("claude-sonnet-4-6", claude(3.00, 15.00, 3.75, 0.30));
        m.put("claude-sonnet-4-5", claude(3.00, 15.00, 3.75, 0.30));
        m.put("claude-sonnet-4.5", claude(3.00, 15.00, 3.75, 0.30));
        m.put("claude-sonnet-4", claude(3.00, 15.00, 3.75, 0.30));
        m.put("claude-sonnet-4-0", claude(3.00, 15.00, 3.75, 0.30));
        m.put("claude-haiku-5-5", haiku55);
        m.put("claude-haiku-4-5", claude(1.00, 5.00, 1.25, 0.10));
        m.put("claude-haiku-3", new ModelRates(0.25, 1.25));

        // Google: the rates from 2027-01-01 (0.75/3.75 until then), so a hard cap never under-counts.
        m.put("gemini-3.6-flash", new ModelRates(1.50, 7.50, 0.15, 0));

        // Generic fallback, used only for unknown models (see UnknownModelPolicy)
        m.put(DEFAULT_KEY, new ModelRates(0.01, 0.01));
        return Map.copyOf(m);
    }

    /**
     * Reduces a provider-specific model ID to the base model name used as a
     * pricing key. Strips, in order: an ARN prefix (keeping the part after the
     * last {@code /}), a Vertex {@code @version} suffix, anything up to and
     * including a Bedrock {@code anthropic.} provider prefix (which also removes
     * geo prefixes such as {@code us.}, {@code eu.}, {@code apac.} and
     * {@code global.}), a Bedrock version suffix such as {@code -v1:0}, a
     * trailing 8-digit snapshot date, and a trailing OpenAI-style
     * {@code -YYYY-MM-DD} snapshot date. The first five steps mirror Go's
     * {@code budget.NormalizeModelID}.
     *
     * <pre>
     * us.anthropic.claude-sonnet-5               -&gt; claude-sonnet-5
     * anthropic.claude-sonnet-4-5-20250929-v1:0  -&gt; claude-sonnet-4-5
     * claude-opus-4-5@20251101                   -&gt; claude-opus-4-5
     * gpt-4o-2024-08-06                          -&gt; gpt-4o
     * arn:aws:bedrock:us-east-1:1:inference-profile/global.anthropic.claude-opus-5-5
     *                                            -&gt; claude-opus-5-5
     * </pre>
     *
     * @param id a model ID (null is treated as empty)
     * @return the normalized ID
     */
    public static String normalizeModelId(String id) {
        if (id == null) {
            return "";
        }
        String s = id.strip();
        if (s.startsWith("arn:")) {
            int slash = s.lastIndexOf('/');
            if (slash >= 0) {
                s = s.substring(slash + 1);
            }
        }
        int at = s.indexOf('@');
        if (at >= 0) {
            s = s.substring(0, at);
        }
        int provider = s.indexOf("anthropic.");
        if (provider >= 0) {
            s = s.substring(provider + "anthropic.".length());
        }
        s = VERSION_SUFFIX.matcher(s).replaceAll("");
        s = DATE_SUFFIX.matcher(s).replaceAll("");
        return DASHED_DATE_SUFFIX.matcher(s).replaceAll("");
    }

    /**
     * Returns the rates for a model, matching exactly first and then by
     * {@link #normalizeModelId(String)}. {@code "default"} is never a known model.
     *
     * @param model a model ID
     * @return the rates, or empty when the model has no known price
     */
    public Optional<ModelRates> rates(String model) {
        return lookup(prices, model);
    }

    /**
     * Returns the rates a response from {@code model}, served by {@code system},
     * is charged at. In order of precedence: rates set with {@link #setRates};
     * $0 for a free response ({@link #isFree(String, String)}); the built-in
     * table. Empty for an unknown model.
     */
    Optional<ModelRates> responseRates(String model, String system) {
        Optional<ModelRates> explicit = lookup(userPrices, model);
        if (explicit.isPresent()) {
            return explicit;
        }
        return isFree(model, system) ? Optional.of(FREE_RATES) : rates(model);
    }

    /** Matches exactly, then by {@link #normalizeModelId(String)}; {@code "default"} is never a model. */
    private static Optional<ModelRates> lookup(Map<String, ModelRates> table, String model) {
        if (model == null) {
            return Optional.empty();
        }
        if (!DEFAULT_KEY.equals(model)) {
            ModelRates exact = table.get(model);
            if (exact != null) {
                return Optional.of(exact);
            }
        }
        String normalized = normalizeModelId(model);
        if (DEFAULT_KEY.equals(normalized)) {
            return Optional.empty();
        }
        return Optional.ofNullable(table.get(normalized));
    }

    /** Returns the fallback rates used for unknown models under {@link UnknownModelPolicy#DEFAULT_PRICE}. */
    public ModelRates defaultRates() {
        return prices.get(DEFAULT_KEY);
    }

    /**
     * Returns true when a response costs nothing: its {@code system} (the
     * {@link #GEN_AI_SYSTEM_METADATA_KEY} metadata) is one of the
     * {@link #FREE_SYSTEMS}, or its model ID starts with one of the
     * {@link #FREE_MODEL_PREFIXES}, both ignoring case. Rates set with
     * {@link #setRates} for the model still take precedence.
     *
     * @param model the model ID (may be null)
     * @param system the provider that served the response (may be null)
     * @return whether the response is free
     */
    public static boolean isFree(String model, String system) {
        if (system != null && FREE_SYSTEMS.contains(system.strip().toLowerCase(Locale.ROOT))) {
            return true;
        }
        if (model == null) {
            return false;
        }
        String id = model.strip().toLowerCase(Locale.ROOT);
        return FREE_MODEL_PREFIXES.stream().anyMatch(id::startsWith);
    }

    /** Returns {@link #responseRates} for a model ID with no system, else {@link #defaultRates()}. */
    ModelRates ratesOrDefault(String model) {
        return responseRates(model, null).orElseGet(this::defaultRates);
    }

    /**
     * Returns, for each category, the highest effective rate of any known
     * model, long-context tiers included. Used to price unknown models
     * conservatively.
     */
    public ModelRates maxRates() {
        double input = 0;
        double output = 0;
        double cacheRead = 0;
        double cacheWrite = 0;
        for (Map.Entry<String, ModelRates> entry : prices.entrySet()) {
            if (DEFAULT_KEY.equals(entry.getKey())) {
                continue;
            }
            for (ModelRates tier = entry.getValue(); tier != null; tier = tier.longContext()) {
                ModelRates r = tier.effective();
                input = Math.max(input, r.input());
                output = Math.max(output, r.output());
                cacheRead = Math.max(cacheRead, r.cacheRead());
                cacheWrite = Math.max(cacheWrite, r.cacheWrite());
            }
        }
        return new ModelRates(input, output, cacheRead, cacheWrite);
    }

    /**
     * Sets the full rates for a model ID, including cache prices. An exact ID
     * takes precedence over normalized matching, so this is how to price a
     * Bedrock inference profile, an application inference profile ARN, or any
     * model not in the built-in table.
     *
     * @param model the exact model ID
     * @param rates its rates
     */
    public void setRates(String model, ModelRates rates) {
        if (model == null || rates == null) {
            throw new IllegalArgumentException("model and rates must not be null");
        }
        prices.put(model, rates);
        userPrices.put(model, rates);
    }

    /**
     * Returns {inputCostPer1MTokens, outputCostPer1MTokens} for a model from the
     * built-in table, matching exactly and then by {@link #normalizeModelId(String)}.
     * Free model IDs ({@link #isFree(String, String)}) return zeros. Unknown
     * models return the {@code "default"} rates ($0.01/$0.01 per 1M tokens;
     * before #1131 this was a silent $1/$3).
     */
    public static double[] getPricing(String model) {
        ModelRates r = BUILT_IN.ratesOrDefault(model);
        return new double[]{r.input(), r.output()};
    }

    /**
     * Computes input + output cost from the built-in table. Free model IDs
     * cost $0; unknown models use the {@code "default"} rates and log a
     * warning. Cache tokens are not priced here; use {@link Cost#of} for a
     * full breakdown.
     */
    public static double calculateCost(String model, int inputTokens, int outputTokens) {
        if (!isFree(model, null) && BUILT_IN.rates(model).isEmpty()) {
            log.warn("unknown model '{}', using default pricing", model);
        }
        double[] pricing = getPricing(model);
        return (pricing[0] * inputTokens + pricing[1] * outputTokens) / 1_000_000.0;
    }
}
