using System.Text.Json;
using Agenkit.Adapters;
using Agenkit.Core;
using Microsoft.Extensions.Logging;
using Microsoft.Extensions.Logging.Abstractions;

namespace Agenkit.Budget;

/// <summary>
/// How <see cref="BudgetLimiter"/> prices a response from a model with no known price.
/// </summary>
public enum UnknownModelPolicy
{
    /// <summary>
    /// Record the usage at the highest known rates (<see cref="ModelPricing.MaxRates"/>), then
    /// fail the call with <see cref="UnknownModelException"/>. The default: a hard cap must
    /// not silently price a model at zero.
    /// </summary>
    Error,

    /// <summary>
    /// Record the usage at <see cref="ModelPricing.DefaultRates"/> ($0.01 per 1M tokens) and
    /// log a warning.
    /// </summary>
    DefaultPrice,

    /// <summary>Record the usage at the highest known rates and log a warning.</summary>
    MaxKnownPrice,
}

/// <summary>
/// Wraps an agent and throws when the cost budget is exceeded.
/// </summary>
/// <remarks>
/// After each call the limiter records the response's cost from its usage metadata, read
/// through <see cref="TokenUsage.FromMessage"/> (both the <c>prompt_tokens</c>/<c>completion_tokens</c>
/// and the <c>input_tokens</c>/<c>output_tokens</c> conventions, plus prompt-cache reads and
/// writes). The model is the response's <c>model</c> metadata, else
/// <see cref="CostTracker.Model"/>, else <c>"unknown"</c>. Only when a response carries no
/// usage are tokens estimated from the request text. The limiter used to estimate every
/// call and price unknown models at $0, so the budget never tripped (#1131).
/// A free response (<see cref="ModelPricing.IsFree"/>: its
/// <see cref="ModelPricing.GenAiSystemMetadataKey"/> metadata is <c>ollama</c> or
/// <c>ollama_chat</c>, or its model is a LiteLLM <c>ollama/</c> ID) records its tokens at
/// $0 and never raises
/// <see cref="UnknownModelException"/> (#1148), unless <see cref="ModelPricing.SetRates"/>
/// priced its model: explicit rates come first, then the free rule, then the built-in table.
/// </remarks>
public partial class BudgetLimiter : IAgent
{
    private const string UnknownModel = "unknown";

    private readonly IAgent _inner;
    private readonly CostTracker _tracker;
    private readonly decimal _budgetUsd;
    private readonly Func<Message, (long input, long output)> _tokenEstimator;
    private readonly ILogger _logger;

    /// <inheritdoc />
    public string Name => _inner.Name;

    /// <inheritdoc />
    public IReadOnlyList<string> Capabilities => _inner.Capabilities;

    /// <summary>Remaining budget in USD.</summary>
    public decimal RemainingBudget => _budgetUsd - _tracker.TotalCostUsd;

    /// <summary>How a response from a model with no known price is recorded.</summary>
    public UnknownModelPolicy UnknownModelPolicy { get; }

    /// <summary>Creates a BudgetLimiter.</summary>
    /// <param name="inner">Agent to wrap.</param>
    /// <param name="tracker">Cost tracker instance.</param>
    /// <param name="budgetUsd">Maximum allowed spend in USD.</param>
    /// <param name="tokenEstimator">
    /// Estimates (input, output) tokens from the request, used only when a response carries
    /// no usage metadata. Defaults to characters / 4 for input and half that for output.
    /// </param>
    /// <param name="unknownModelPolicy">How to price a response from a model with no known price.</param>
    /// <param name="logger">Receives the unknown-model warnings; none when null.</param>
    public BudgetLimiter(
        IAgent inner,
        CostTracker tracker,
        decimal budgetUsd,
        Func<Message, (long input, long output)>? tokenEstimator = null,
        UnknownModelPolicy unknownModelPolicy = UnknownModelPolicy.Error,
        ILogger? logger = null)
    {
        ArgumentNullException.ThrowIfNull(inner);
        ArgumentNullException.ThrowIfNull(tracker);
        if (budgetUsd <= 0)
            throw new ArgumentOutOfRangeException(nameof(budgetUsd), "budget must be positive");
        if (!Enum.IsDefined(unknownModelPolicy))
            throw new ArgumentOutOfRangeException(nameof(unknownModelPolicy), unknownModelPolicy, "unknown model policy is not defined");

        _inner = inner;
        _tracker = tracker;
        _budgetUsd = budgetUsd;
        _tokenEstimator = tokenEstimator ?? DefaultEstimator;
        _logger = logger ?? NullLogger.Instance;
        UnknownModelPolicy = unknownModelPolicy;
    }

    /// <inheritdoc />
    /// <exception cref="BudgetExceededException">The budget has been spent.</exception>
    /// <exception cref="UnknownModelException">
    /// Under <see cref="UnknownModelPolicy.Error"/>, the response came from a model with no
    /// known price. Its cost has been recorded.
    /// </exception>
    public async Task<Message> ProcessAsync(Message message, CancellationToken ct = default)
    {
        var spent = _tracker.TotalCostUsd;
        if (spent >= _budgetUsd)
            throw new BudgetExceededException(_budgetUsd, spent);

        var response = await _inner.ProcessAsync(message, ct).ConfigureAwait(false);
        RecordCost(message, response);
        return response;
    }

    /// <inheritdoc />
    public IntrospectionResult Introspect() => new(
        Name,
        _inner.Capabilities,
        State: new Dictionary<string, object>
        {
            ["budget_usd"] = _budgetUsd,
            ["spent_usd"] = _tracker.TotalCostUsd,
            ["remaining_usd"] = RemainingBudget
        });

    private void RecordCost(Message request, Message response)
    {
        var usage = TokenUsage.FromMessage(response) ?? EstimateUsage(request);
        var model = ResolveModel(response);
        var pricing = _tracker.Pricing;

        // Rates set with SetRates, then $0 for a free response, then the built-in table.
        var system = MetadataString(response, ModelPricing.GenAiSystemMetadataKey);
        if (pricing.TryGetResponseRates(model, system, out var rates))
        {
            _tracker.RecordAt(model, usage, rates, unknownModelPolicy: null);
            return;
        }

        var fallback = UnknownModelPolicy == UnknownModelPolicy.DefaultPrice
            ? pricing.DefaultRates
            : pricing.MaxRates();
        if (UnknownModelPolicy != UnknownModelPolicy.Error)
            LogUnknownModel(_logger, model, UnknownModelPolicy);

        _tracker.RecordAt(model, usage, fallback, UnknownModelPolicy);
        if (UnknownModelPolicy == UnknownModelPolicy.Error)
            throw new UnknownModelException(model);
    }

    private TokenUsage EstimateUsage(Message request)
    {
        var (input, output) = _tokenEstimator(request);
        return new TokenUsage(input, output, input + output, 0, 0);
    }

    private string ResolveModel(Message response)
    {
        var id = MetadataString(response, "model");
        if (!string.IsNullOrWhiteSpace(id))
            return id;

        return string.IsNullOrWhiteSpace(_tracker.Model) ? UnknownModel : _tracker.Model;
    }

    /// <summary>Reads a string metadata value, also from a remote agent's JSON; null otherwise.</summary>
    private static string? MetadataString(Message response, string key)
    {
        if (response.Metadata is null || !response.Metadata.TryGetValue(key, out var raw))
            return null;

        return raw switch
        {
            string s => s,
            JsonElement { ValueKind: JsonValueKind.String } json => json.GetString(),
            _ => null
        };
    }

    [LoggerMessage(Level = LogLevel.Warning, Message = "Unknown model '{Model}', recording cost with {Policy} pricing")]
    private static partial void LogUnknownModel(ILogger logger, string model, UnknownModelPolicy policy);

    private static (long input, long output) DefaultEstimator(Message m)
    {
        // Rough estimate: 1 token ≈ 4 characters
        var inputTokens = Math.Max(1, m.ContentString().Length / 4);
        return (inputTokens, inputTokens / 2);
    }
}
