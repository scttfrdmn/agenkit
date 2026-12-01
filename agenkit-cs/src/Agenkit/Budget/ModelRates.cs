using Agenkit.Adapters;

namespace Agenkit.Budget;

/// <summary>
/// The price of one model, in US dollars per 1 million tokens.
/// </summary>
/// <remarks>
/// <para>
/// <see cref="CacheRead"/> and <see cref="CacheWrite"/> price prompt-cache hits and
/// 5-minute cache writes (Anthropic, including Anthropic models on Bedrock). Zero means
/// "derive from <see cref="Input"/>" with the standard multipliers: 0.1x for reads and
/// 1.25x for writes. One-hour cache writes cost more (2x input) and cannot be told apart
/// in reported usage, so they are priced as 5-minute writes.
/// </para>
/// <para>
/// <see cref="LongContext"/>, when set, replaces all rates for a request whose prompt
/// (input + cache read + cache write tokens) exceeds <see cref="LongContextThreshold"/>.
/// Claude Haiku 5.5 is priced this way above 100,000 prompt tokens.
/// </para>
/// <para>Mirrors the Go reference (<c>agenkit-go/budget/models.go</c>, <c>ModelRates</c>).</para>
/// </remarks>
public sealed record ModelRates
{
    private const decimal TokensPerUnit = 1_000_000m;

    /// <summary>Price per 1M input (prompt) tokens.</summary>
    public decimal Input { get; init; }

    /// <summary>Price per 1M output (completion) tokens.</summary>
    public decimal Output { get; init; }

    /// <summary>Price per 1M prompt-cache read tokens; 0 means 0.1 × <see cref="Input"/>.</summary>
    public decimal CacheRead { get; init; }

    /// <summary>Price per 1M 5-minute prompt-cache write tokens; 0 means 1.25 × <see cref="Input"/>.</summary>
    public decimal CacheWrite { get; init; }

    /// <summary>Prompt length above which <see cref="LongContext"/> applies; 0 disables the tier.</summary>
    public long LongContextThreshold { get; init; }

    /// <summary>Rates that replace these ones for prompts longer than <see cref="LongContextThreshold"/>.</summary>
    public ModelRates? LongContext { get; init; }

    /// <summary>Returns these rates with unset (zero) cache rates derived from <see cref="Input"/>.</summary>
    public ModelRates WithDerivedCacheRates() => this with
    {
        CacheRead = CacheRead == 0m ? Input * 0.1m : CacheRead,
        CacheWrite = CacheWrite == 0m ? Input * 1.25m : CacheWrite,
    };

    /// <summary>
    /// Prices one request's usage. Prompt tokens are taken to exclude cache tokens, as
    /// Anthropic and Bedrock report them.
    /// </summary>
    public UsageCost CostOf(TokenUsage usage)
    {
        ArgumentNullException.ThrowIfNull(usage);

        var prompt = usage.PromptTokens + usage.CacheReadTokens + usage.CacheCreationTokens;
        var rates = LongContext is not null && LongContextThreshold > 0 && prompt > LongContextThreshold
            ? LongContext
            : this;
        rates = rates.WithDerivedCacheRates();

        return new UsageCost(
            usage.PromptTokens * rates.Input / TokensPerUnit,
            usage.CompletionTokens * rates.Output / TokensPerUnit,
            usage.CacheReadTokens * rates.CacheRead / TokensPerUnit,
            usage.CacheCreationTokens * rates.CacheWrite / TokensPerUnit);
    }
}

/// <summary>The per-category cost of one request, in US dollars.</summary>
/// <param name="Input">Cost of the (non-cached) prompt tokens.</param>
/// <param name="Output">Cost of the completion tokens.</param>
/// <param name="CacheRead">Cost of the prompt-cache read tokens.</param>
/// <param name="CacheWrite">Cost of the prompt-cache write tokens.</param>
public readonly record struct UsageCost(decimal Input, decimal Output, decimal CacheRead, decimal CacheWrite)
{
    /// <summary>Sum of all categories.</summary>
    public decimal Total => Input + Output + CacheRead + CacheWrite;
}
