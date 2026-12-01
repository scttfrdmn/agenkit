using System.Collections.Frozen;
using System.Diagnostics.CodeAnalysis;
using System.Text.RegularExpressions;
using Agenkit.Adapters;

namespace Agenkit.Budget;

/// <summary>
/// Pricing data for LLM models, in US dollars per 1 million tokens.
/// </summary>
/// <remarks>
/// <para>
/// Claude prices are Anthropic's first-party list prices as published on 2026-11-30
/// (https://platform.claude.com/docs/en/about-claude/pricing), with per-model cache rates
/// and the Claude Haiku 5.5 long-context tier. The table matches the Go reference
/// (<c>agenkit-go/budget/models.go</c>).
/// </para>
/// <para>
/// Model IDs are matched exactly first, then after <see cref="NormalizeModelId"/>, so
/// Bedrock inference-profile IDs such as <c>us.anthropic.claude-sonnet-5</c> and dated IDs
/// such as <c>claude-sonnet-4-20250514</c> resolve to their base model. Matching ignores
/// case. <c>"default"</c> is the fallback price for unknown models, never a known model.
/// Bedrock and other cloud platforms set their own prices: regional and multi-region
/// Bedrock endpoints for Claude 4.5 and later cost about 10% more than global ones. Call
/// <see cref="SetRates"/> with the exact ID you use when the list price is not what you pay.
/// </para>
/// <para>
/// Local inference is free: a response from one of the <see cref="FreeSystems"/>, or with a
/// model ID starting with one of the <see cref="FreeModelPrefixes"/>, costs $0 and is never
/// an unknown model (#1148). Rates set with <see cref="SetRates"/> take precedence over this
/// rule, and it takes precedence over the built-in table.
/// </para>
/// <para>
/// Each instance holds its own table (see <see cref="CostTracker.Pricing"/>), so
/// <see cref="SetRates"/> affects only that instance. The static <see cref="CalculateCost"/>
/// and <see cref="KnownModels"/> always use the built-in table.
/// </para>
/// </remarks>
public sealed partial class ModelPricing
{
    private const string DefaultKey = "default";

    private static readonly ModelPricing BuiltIn = new();

    /// <summary>
    /// The response metadata key naming the provider that served it (OpenTelemetry
    /// <c>gen_ai.system</c>), spelled as in Python's <c>METADATA_KEY_GEN_AI_SYSTEM</c> and
    /// Go's <c>agenkit.MetadataKeyGenAISystem</c>.
    /// </summary>
    public const string GenAiSystemMetadataKey = "gen_ai_system";

    /// <summary>
    /// Providers whose responses cost nothing (local inference), matched ignoring case
    /// against a response's <see cref="GenAiSystemMetadataKey"/> metadata.
    /// </summary>
    public static FrozenSet<string> FreeSystems { get; } =
        new[] { "ollama", "ollama_chat" }.ToFrozenSet(StringComparer.OrdinalIgnoreCase);

    /// <summary>
    /// Model ID prefixes that LiteLLM routes to a free provider (<c>ollama/llama2</c>),
    /// matched ignoring case.
    /// </summary>
    public static IReadOnlyList<string> FreeModelPrefixes { get; } = ["ollama/", "ollama_chat/"];

    /// <summary>The all-zero rates of a free response.</summary>
    internal static ModelRates FreeRates { get; } = new();

    private readonly Lock _gate = new();
    private readonly Dictionary<string, ModelRates> _rates;

    // The subset of _rates set through SetRates; these win over the free rule.
    private readonly Dictionary<string, ModelRates> _userRates = new(StringComparer.OrdinalIgnoreCase);

    /// <summary>Creates a pricing table holding the built-in rates.</summary>
    public ModelPricing()
    {
        var haiku55 = Claude(0.10m, 0.50m, 0.125m, 0.01m) with
        {
            LongContextThreshold = 100_000,
            LongContext = Claude(0.50m, 2.50m, 0.625m, 0.05m),
        };

        _rates = new Dictionary<string, ModelRates>(StringComparer.OrdinalIgnoreCase)
        {
            // OpenAI
            ["gpt-6-luna"] = new() { Input = 0.10m, Output = 0.50m, CacheRead = 0.01m },
            ["gpt-4o"] = Rates(5.00m, 15.00m),
            ["gpt-4o-mini"] = Rates(0.15m, 0.60m),
            ["gpt-4-turbo"] = Rates(10.00m, 30.00m),
            ["gpt-3.5-turbo"] = Rates(0.50m, 1.50m),

            // Anthropic: input, output, 5m cache write, cache read
            ["claude-fable-5-2"] = Claude(8.00m, 40.00m, 10.00m, 0.20m),
            ["claude-mythos-5-2"] = Claude(8.00m, 40.00m, 10.00m, 0.20m),
            ["claude-fable-5-1"] = Claude(10.00m, 50.00m, 12.50m, 0.25m),
            ["claude-mythos-5-1"] = Claude(10.00m, 50.00m, 12.50m, 0.25m),
            ["claude-fable-5"] = Claude(10.00m, 50.00m, 12.50m, 1.00m),
            ["claude-mythos-5"] = Claude(10.00m, 50.00m, 12.50m, 1.00m),
            ["claude-opus-5-5"] = Claude(4.00m, 20.00m, 5.00m, 0.20m),
            ["claude-opus-5"] = Claude(5.00m, 25.00m, 6.25m, 0.50m),
            ["claude-opus-4-8"] = Claude(5.00m, 25.00m, 6.25m, 0.50m),
            ["claude-opus-4-7"] = Claude(5.00m, 25.00m, 6.25m, 0.50m),
            ["claude-opus-4-6"] = Claude(5.00m, 25.00m, 6.25m, 0.50m),
            ["claude-opus-4-5"] = Claude(5.00m, 25.00m, 6.25m, 0.50m),
            ["claude-opus-4-1"] = Claude(15.00m, 75.00m, 18.75m, 1.50m),
            ["claude-opus-4"] = Claude(15.00m, 75.00m, 18.75m, 1.50m),
            ["claude-opus-4-0"] = Claude(15.00m, 75.00m, 18.75m, 1.50m),
            ["claude-sonnet-5-5"] = Claude(2.00m, 10.00m, 2.50m, 0.10m),
            ["claude-sonnet-5"] = Claude(2.00m, 10.00m, 2.50m, 0.20m),
            ["claude-sonnet-4-6"] = Claude(3.00m, 15.00m, 3.75m, 0.30m),
            ["claude-sonnet-4-5"] = Claude(3.00m, 15.00m, 3.75m, 0.30m),
            ["claude-sonnet-4.5"] = Claude(3.00m, 15.00m, 3.75m, 0.30m),
            ["claude-sonnet-4"] = Claude(3.00m, 15.00m, 3.75m, 0.30m),
            ["claude-sonnet-4-0"] = Claude(3.00m, 15.00m, 3.75m, 0.30m),
            ["claude-haiku-5-5"] = haiku55,
            ["claude-haiku-4-5"] = Claude(1.00m, 5.00m, 1.25m, 0.10m),
            ["claude-haiku-3"] = Rates(0.25m, 1.25m),

            // Google: the rates from 2027-01-01 (0.75/3.75 until then), so a hard cap never under-counts.
            ["gemini-3.6-flash"] = new() { Input = 1.50m, Output = 7.50m, CacheRead = 0.15m },

            // Generic fallback, used only for unknown models (see UnknownModelPolicy)
            [DefaultKey] = Rates(0.01m, 0.01m),
        };
    }

    /// <summary>
    /// Returns the cost in USD of <paramref name="inputTokens"/> prompt tokens and
    /// <paramref name="outputTokens"/> completion tokens of <paramref name="model"/>, at the
    /// built-in rates. Unknown models are priced at the <c>"default"</c> rate ($0.01 per 1M
    /// tokens); they used to cost $0.
    /// </summary>
    public static decimal CalculateCost(string model, long inputTokens, long outputTokens) =>
        BuiltIn.CostOf(model, new TokenUsage(inputTokens, outputTokens, inputTokens + outputTokens, 0, 0)).Total;

    /// <summary>Returns the model IDs in the built-in table (excluding <c>"default"</c>).</summary>
    public static IReadOnlyList<string> KnownModels => BuiltIn.ListModels();

    /// <summary>
    /// Returns true when a response costs nothing: its <paramref name="system"/> (the
    /// <see cref="GenAiSystemMetadataKey"/> metadata) is one of the <see cref="FreeSystems"/>,
    /// or <paramref name="model"/> starts with one of the <see cref="FreeModelPrefixes"/>.
    /// Rates set with <see cref="SetRates"/> for the model still take precedence.
    /// </summary>
    /// <param name="model">The model ID, or null.</param>
    /// <param name="system">The provider that served the response, or null.</param>
    public static bool IsFree(string? model, string? system = null) =>
        (system is not null && FreeSystems.Contains(system.Trim())) ||
        (model is not null && FreeModelPrefixes.Any(p => model.TrimStart().StartsWith(p, StringComparison.OrdinalIgnoreCase)));

    /// <summary>
    /// Reduces a provider-specific model ID to the base model name used as a pricing key.
    /// </summary>
    /// <remarks>
    /// Strips, in order: an ARN prefix (keeping the part after the last <c>/</c>), a Vertex
    /// <c>@version</c> suffix, anything up to and including a Bedrock <c>anthropic.</c>
    /// provider prefix (which also removes geo prefixes such as <c>us.</c>, <c>eu.</c>,
    /// <c>apac.</c> and <c>global.</c>), a Bedrock version suffix such as <c>-v1:0</c>, a
    /// trailing 8-digit snapshot date, and a trailing OpenAI-style <c>-YYYY-MM-DD</c> snapshot
    /// date. Mirrors Go's <c>budget.NormalizeModelID</c>, plus the OpenAI date rule.
    /// <code>
    /// us.anthropic.claude-sonnet-5                -> claude-sonnet-5
    /// anthropic.claude-sonnet-4-5-20250929-v1:0   -> claude-sonnet-4-5
    /// claude-opus-4-5@20251101                    -> claude-opus-4-5
    /// gpt-4o-2024-08-06                           -> gpt-4o
    /// arn:aws:bedrock:us-east-1:1:inference-profile/global.anthropic.claude-opus-5-5
    ///                                             -> claude-opus-5-5
    /// </code>
    /// </remarks>
    public static string NormalizeModelId(string modelId)
    {
        ArgumentNullException.ThrowIfNull(modelId);

        const string provider = "anthropic.";
        var id = modelId.Trim();
        if (id.StartsWith("arn:", StringComparison.Ordinal))
        {
            var slash = id.LastIndexOf('/');
            if (slash >= 0)
                id = id[(slash + 1)..];
        }

        var at = id.IndexOf('@', StringComparison.Ordinal);
        if (at >= 0)
            id = id[..at];

        var marker = id.IndexOf(provider, StringComparison.Ordinal);
        if (marker >= 0)
            id = id[(marker + provider.Length)..];

        id = VersionSuffix().Replace(id, "");
        id = DateSuffix().Replace(id, "");
        return IsoDateSuffix().Replace(id, "");
    }

    /// <summary>
    /// Looks up the rates for <paramref name="model"/>, matching exactly first and then
    /// after <see cref="NormalizeModelId"/>. Returns false for unknown models and for
    /// <c>"default"</c>.
    /// </summary>
    public bool TryGetRates(string model, [NotNullWhen(true)] out ModelRates? rates)
    {
        ArgumentNullException.ThrowIfNull(model);

        lock (_gate)
            return Lookup(_rates, model, out rates);
    }

    /// <summary>
    /// Looks up the rates a response from <paramref name="model"/>, served by
    /// <paramref name="system"/>, is charged at. In order of precedence: rates set with
    /// <see cref="SetRates"/>; $0 for a free response (<see cref="IsFree"/>); the built-in
    /// table. Returns false for an unknown model.
    /// </summary>
    internal bool TryGetResponseRates(string model, string? system, [NotNullWhen(true)] out ModelRates? rates)
    {
        ArgumentNullException.ThrowIfNull(model);

        lock (_gate)
        {
            if (Lookup(_userRates, model, out rates))
                return true;
        }

        if (IsFree(model, system))
        {
            rates = FreeRates;
            return true;
        }

        return TryGetRates(model, out rates);
    }

    // Matches exactly, then after NormalizeModelId; "default" is never a model. Hold _gate.
    private static bool Lookup(Dictionary<string, ModelRates> table, string model, [NotNullWhen(true)] out ModelRates? rates)
    {
        if (!IsDefaultKey(model) && table.TryGetValue(model, out rates))
            return true;

        var normalized = NormalizeModelId(model);
        if (!IsDefaultKey(normalized) && table.TryGetValue(normalized, out rates))
            return true;

        rates = null;
        return false;
    }

    /// <summary>The fallback rates used for unknown models under <see cref="UnknownModelPolicy.DefaultPrice"/>.</summary>
    public ModelRates DefaultRates
    {
        get
        {
            lock (_gate)
                return _rates.TryGetValue(DefaultKey, out var rates) ? rates : new ModelRates();
        }
    }

    /// <summary>
    /// Returns, for each category, the highest effective rate of any known model, including
    /// long-context tiers and derived cache rates. Used to price unknown models
    /// conservatively.
    /// </summary>
    public ModelRates MaxRates()
    {
        decimal input = 0m, output = 0m, cacheRead = 0m, cacheWrite = 0m;

        void Consider(ModelRates rates)
        {
            rates = rates.WithDerivedCacheRates();
            input = Math.Max(input, rates.Input);
            output = Math.Max(output, rates.Output);
            cacheRead = Math.Max(cacheRead, rates.CacheRead);
            cacheWrite = Math.Max(cacheWrite, rates.CacheWrite);
        }

        lock (_gate)
        {
            foreach (var (model, rates) in _rates)
            {
                if (IsDefaultKey(model))
                    continue;
                Consider(rates);
                if (rates.LongContext is not null)
                    Consider(rates.LongContext);
            }
        }

        return new ModelRates { Input = input, Output = output, CacheRead = cacheRead, CacheWrite = cacheWrite };
    }

    /// <summary>
    /// Sets the full rates, including cache prices, for a model ID. An exact ID takes
    /// precedence over normalized matching, so this is how to price a Bedrock inference
    /// profile, an application inference profile ARN, a free local model, or any model not
    /// in the built-in table. Setting <c>"default"</c> changes the fallback price.
    /// </summary>
    /// <example>
    /// <code>
    /// tracker.Pricing.SetRates("us.anthropic.claude-sonnet-5",
    ///     new ModelRates { Input = 2.20m, Output = 11.00m, CacheWrite = 2.75m, CacheRead = 0.22m });
    /// </code>
    /// </example>
    public void SetRates(string model, ModelRates rates)
    {
        ArgumentNullException.ThrowIfNull(model);
        ArgumentNullException.ThrowIfNull(rates);

        lock (_gate)
        {
            _rates[model] = rates;
            _userRates[model] = rates;
        }
    }

    /// <summary>
    /// Prices one request's usage of <paramref name="model"/>. A free model (see
    /// <see cref="IsFree"/>) costs $0 unless <see cref="SetRates"/> priced it, and an unknown
    /// model uses <see cref="DefaultRates"/>; <see cref="BudgetLimiter"/> applies its
    /// <see cref="UnknownModelPolicy"/> instead.
    /// </summary>
    public UsageCost CostOf(string model, TokenUsage usage) => RatesOrDefault(model).CostOf(usage);

    /// <summary>
    /// Returns the rates <see cref="TryGetResponseRates"/> finds for <paramref name="model"/>,
    /// else <see cref="DefaultRates"/>.
    /// </summary>
    internal ModelRates RatesOrDefault(string model) =>
        TryGetResponseRates(model, system: null, out var rates) ? rates : DefaultRates;

    /// <summary>Returns the model IDs this instance prices (excluding <c>"default"</c>).</summary>
    public IReadOnlyList<string> ListModels()
    {
        lock (_gate)
            return _rates.Keys.Where(k => !IsDefaultKey(k)).ToList();
    }

    private static bool IsDefaultKey(string model) =>
        string.Equals(model, DefaultKey, StringComparison.OrdinalIgnoreCase);

    private static ModelRates Rates(decimal input, decimal output) =>
        new() { Input = input, Output = output };

    private static ModelRates Claude(decimal input, decimal output, decimal cacheWrite, decimal cacheRead) =>
        new() { Input = input, Output = output, CacheWrite = cacheWrite, CacheRead = cacheRead };

    // A trailing Bedrock model version (-v1:0, -v2) and snapshot date (claude-sonnet-4-20250514).
    [GeneratedRegex(@"-v[0-9]+(:[0-9]+)?\z", RegexOptions.CultureInvariant)]
    private static partial Regex VersionSuffix();

    [GeneratedRegex(@"-[0-9]{8}\z", RegexOptions.CultureInvariant)]
    private static partial Regex DateSuffix();

    // A trailing OpenAI snapshot date (gpt-4o-2024-08-06, o3-2025-04-16).
    [GeneratedRegex(@"-[0-9]{4}-[0-9]{2}-[0-9]{2}\z", RegexOptions.CultureInvariant)]
    private static partial Regex IsoDateSuffix();
}
