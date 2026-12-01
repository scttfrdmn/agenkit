using Agenkit.Adapters;

namespace Agenkit.Budget;

/// <summary>
/// Tracks cumulative token usage and cost across requests.
/// </summary>
public class CostTracker
{
    private readonly Lock _gate = new();
    private long _totalInputTokens;
    private long _totalOutputTokens;
    private long _totalCacheReadTokens;
    private long _totalCacheCreationTokens;
    private decimal _totalCostUsd;

    /// <summary>
    /// Creates a CostTracker for the given model.
    /// </summary>
    /// <param name="model">
    /// Model priced by <see cref="Record"/>, and by <see cref="BudgetLimiter"/> when a
    /// response carries no <c>model</c> metadata.
    /// </param>
    /// <param name="pricing">Pricing table; a new table with the built-in rates when null.</param>
    public CostTracker(string model, ModelPricing? pricing = null)
    {
        Model = model;
        Pricing = pricing ?? new ModelPricing();
    }

    /// <summary>The model this tracker was created for.</summary>
    public string Model { get; }

    /// <summary>
    /// The tracker's pricing table. Use <see cref="ModelPricing.SetRates"/> on it to price
    /// models that are not in the built-in table.
    /// </summary>
    public ModelPricing Pricing { get; }

    /// <summary>Total input (non-cached prompt) tokens consumed.</summary>
    public long TotalInputTokens
    {
        get { lock (_gate) return _totalInputTokens; }
    }

    /// <summary>Total completion tokens consumed.</summary>
    public long TotalOutputTokens
    {
        get { lock (_gate) return _totalOutputTokens; }
    }

    /// <summary>Total prompt tokens served from a provider prompt cache.</summary>
    public long TotalCacheReadTokens
    {
        get { lock (_gate) return _totalCacheReadTokens; }
    }

    /// <summary>Total prompt tokens written to a provider prompt cache.</summary>
    public long TotalCacheCreationTokens
    {
        get { lock (_gate) return _totalCacheCreationTokens; }
    }

    /// <summary>Total cost in USD, cache reads and writes included.</summary>
    public decimal TotalCostUsd
    {
        get { lock (_gate) return _totalCostUsd; }
    }

    /// <summary>
    /// Records token usage for a single request of <see cref="Model"/>. An unknown model is
    /// priced at <see cref="ModelPricing.DefaultRates"/>.
    /// </summary>
    public void Record(long inputTokens, long outputTokens) =>
        RecordUsage(new TokenUsage(inputTokens, outputTokens, inputTokens + outputTokens, 0, 0));

    /// <summary>
    /// Records the cost of one response's token usage, including prompt-cache reads and
    /// writes. A free model (<see cref="ModelPricing.IsFree"/>) costs $0 unless
    /// <see cref="ModelPricing.SetRates"/> priced it, and an unknown model is priced at
    /// <see cref="ModelPricing.DefaultRates"/>; <see cref="BudgetLimiter"/> applies its
    /// <see cref="UnknownModelPolicy"/> instead.
    /// </summary>
    /// <param name="usage">Usage, typically from <see cref="TokenUsage.FromMessage"/>.</param>
    /// <param name="model">Model ID; <see cref="Model"/> when null or empty.</param>
    /// <returns>The cost record.</returns>
    public CostRecord RecordUsage(TokenUsage usage, string? model = null)
    {
        ArgumentNullException.ThrowIfNull(usage);

        var id = string.IsNullOrEmpty(model) ? Model : model;
        return RecordAt(id, usage, Pricing.RatesOrDefault(id), unknownModelPolicy: null);
    }

    /// <summary>Records usage priced at the given rates.</summary>
    internal CostRecord RecordAt(string model, TokenUsage usage, ModelRates rates, UnknownModelPolicy? unknownModelPolicy)
    {
        var cost = rates.CostOf(usage);
        var record = new CostRecord(
            model,
            usage.PromptTokens,
            usage.CompletionTokens,
            usage.CacheReadTokens,
            usage.CacheCreationTokens,
            cost.Input,
            cost.Output,
            cost.CacheRead,
            cost.CacheWrite)
        {
            UnknownModelPolicy = unknownModelPolicy,
        };

        lock (_gate)
        {
            _totalInputTokens += record.InputTokens;
            _totalOutputTokens += record.OutputTokens;
            _totalCacheReadTokens += record.CacheReadTokens;
            _totalCacheCreationTokens += record.CacheCreationTokens;
            _totalCostUsd += record.TotalCost;
        }

        return record;
    }

    /// <summary>Resets all counters.</summary>
    public void Reset()
    {
        lock (_gate)
        {
            _totalInputTokens = 0;
            _totalOutputTokens = 0;
            _totalCacheReadTokens = 0;
            _totalCacheCreationTokens = 0;
            _totalCostUsd = 0m;
        }
    }
}

/// <summary>The cost of one request, in US dollars.</summary>
/// <param name="Model">Model ID the cost was recorded for.</param>
/// <param name="InputTokens">Non-cached prompt tokens.</param>
/// <param name="OutputTokens">Completion tokens.</param>
/// <param name="CacheReadTokens">Prompt tokens served from a provider prompt cache.</param>
/// <param name="CacheCreationTokens">Prompt tokens written to a provider prompt cache.</param>
/// <param name="InputCost">Cost of <paramref name="InputTokens"/>.</param>
/// <param name="OutputCost">Cost of <paramref name="OutputTokens"/>.</param>
/// <param name="CacheReadCost">Cost of <paramref name="CacheReadTokens"/>.</param>
/// <param name="CacheCreationCost">Cost of <paramref name="CacheCreationTokens"/>.</param>
public sealed record CostRecord(
    string Model,
    long InputTokens,
    long OutputTokens,
    long CacheReadTokens,
    long CacheCreationTokens,
    decimal InputCost,
    decimal OutputCost,
    decimal CacheReadCost,
    decimal CacheCreationCost)
{
    /// <summary>Total cost, cache reads and writes included.</summary>
    public decimal TotalCost => InputCost + OutputCost + CacheReadCost + CacheCreationCost;

    /// <summary>
    /// The policy that priced an unknown model, or null when the model has a known price.
    /// </summary>
    public UnknownModelPolicy? UnknownModelPolicy { get; init; }

    /// <summary>When the cost was recorded.</summary>
    public DateTimeOffset Timestamp { get; init; } = DateTimeOffset.UtcNow;
}
