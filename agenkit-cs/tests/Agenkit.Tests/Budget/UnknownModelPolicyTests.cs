using Agenkit.Adapters;
using Agenkit.Budget;
using Agenkit.Core;
using Agenkit.Tests.Helpers;
using Microsoft.Extensions.Logging;

namespace Agenkit.Tests.Budget;

public class UnknownModelPolicyTests
{
    private const long Million = 1_000_000;

    private static UsageAgent PromptOnly(string? model, long promptTokens) =>
        new(model, new Dictionary<string, object> { ["prompt_tokens"] = promptTokens });

    [Fact]
    public void DefaultPolicy_IsError()
    {
        var limiter = new BudgetLimiter(new MockAgent(), new CostTracker("gpt-4o"), 1m);
        limiter.UnknownModelPolicy.Should().Be(UnknownModelPolicy.Error);
    }

    [Fact]
    public async Task UnknownModel_UnderHardCap_FailsAndRecordsAtMaxKnownRates()
    {
        const string model = "meta.llama3-1-70b-instruct-v1:0";
        var tracker = new CostTracker(model);
        var limiter = new BudgetLimiter(
            new UsageAgent(model, new Dictionary<string, object> { ["prompt_tokens"] = 1_000_000, ["completion_tokens"] = 0 }),
            tracker,
            100m);

        var thrown = await limiter.Invoking(l => l.ProcessAsync(Message.NewMessage("user", "hi")))
            .Should().ThrowAsync<UnknownModelException>();
        thrown.Which.Model.Should().Be(model);

        // Recorded at the highest known input rate ($15/M), not the $0.01/M default.
        tracker.TotalCostUsd.Should().Be(15.00m);
    }

    [Theory]
    [InlineData(UnknownModelPolicy.DefaultPrice, "0.01")]
    [InlineData(UnknownModelPolicy.MaxKnownPrice, "15.00")]
    public async Task NonErrorPolicies_RecordAndContinue(UnknownModelPolicy policy, string expected)
    {
        var tracker = new CostTracker("local-model");
        var limiter = new BudgetLimiter(PromptOnly("local-model", Million), tracker, 100m, unknownModelPolicy: policy);

        var response = await limiter.ProcessAsync(Message.NewMessage("user", "hi"));

        response.ContentString().Should().Be("ok");
        tracker.TotalCostUsd.Should().Be(decimal.Parse(expected, System.Globalization.CultureInfo.InvariantCulture));
    }

    [Theory]
    [InlineData(UnknownModelPolicy.DefaultPrice, 1)]
    [InlineData(UnknownModelPolicy.MaxKnownPrice, 1)]
    [InlineData(UnknownModelPolicy.Error, 0)] // the exception is the signal
    public async Task NonErrorPolicies_LogAWarning(UnknownModelPolicy policy, int expectedWarnings)
    {
        var logger = new ListLogger();
        var limiter = new BudgetLimiter(
            PromptOnly("local-model", Million), new CostTracker("local-model"), 100m, unknownModelPolicy: policy, logger: logger);

        try
        {
            await limiter.ProcessAsync(Message.NewMessage("user", "hi"));
        }
        catch (UnknownModelException)
        {
            // Expected under UnknownModelPolicy.Error.
        }

        logger.Warnings.Should().HaveCount(expectedWarnings);
        logger.Warnings.Should().AllSatisfy(w => w.Should().Contain("local-model"));
    }

    [Fact]
    public async Task SettingRatesForTheModel_ClearsUnknownModelError()
    {
        var tracker = new CostTracker("local-model");
        tracker.Pricing.SetRates("local-model", new ModelRates()); // a free local model
        var limiter = new BudgetLimiter(PromptOnly("local-model", Million), tracker, 100m);

        await limiter.ProcessAsync(Message.NewMessage("user", "hi"));

        tracker.TotalCostUsd.Should().Be(0m);
        tracker.TotalInputTokens.Should().Be(Million);
    }

    [Fact]
    public void UndefinedPolicy_Throws()
    {
        var act = () => new BudgetLimiter(new MockAgent(), new CostTracker("gpt-4o"), 1m, unknownModelPolicy: (UnknownModelPolicy)42);
        act.Should().Throw<ArgumentOutOfRangeException>();
    }

    [Fact]
    public async Task ResponseModel_TakesPrecedenceOverTrackerModel()
    {
        var tracker = new CostTracker("gpt-4o");
        var limiter = new BudgetLimiter(
            new UsageAgent("us.anthropic.claude-sonnet-5", new Dictionary<string, object> { ["input_tokens"] = Million, ["output_tokens"] = Million }),
            tracker,
            100m);

        await limiter.ProcessAsync(Message.NewMessage("user", "hi"));

        tracker.TotalCostUsd.Should().Be(12.00m);
    }

    [Fact]
    public async Task ResponseWithoutModel_IsPricedAsTrackerModel()
    {
        var tracker = new CostTracker("claude-sonnet-5");
        var limiter = new BudgetLimiter(
            new UsageAgent(null, new Dictionary<string, object> { ["input_tokens"] = Million, ["output_tokens"] = Million }),
            tracker,
            100m);

        await limiter.ProcessAsync(Message.NewMessage("user", "hi"));

        tracker.TotalCostUsd.Should().Be(12.00m);
    }

    [Fact]
    public async Task NoModelAnywhere_IsUnknown()
    {
        var limiter = new BudgetLimiter(PromptOnly(null, Million), new CostTracker(""), 100m);

        var thrown = await limiter.Invoking(l => l.ProcessAsync(Message.NewMessage("user", "hi")))
            .Should().ThrowAsync<UnknownModelException>();
        thrown.Which.Model.Should().Be("unknown");
    }

    [Fact]
    public async Task ResponseWithoutUsage_FallsBackToEstimate()
    {
        var tracker = new CostTracker("gpt-4o");
        var limiter = new BudgetLimiter(new MockAgent("ok"), tracker, 100m);

        await limiter.ProcessAsync(Message.NewMessage("user", "abcdefgh")); // 8 chars: 2 input, 1 output

        tracker.TotalInputTokens.Should().Be(2);
        tracker.TotalOutputTokens.Should().Be(1);
        tracker.TotalCostUsd.Should().Be((2 * 5.00m + 1 * 15.00m) / Million);
    }

    [Fact]
    public async Task ResponseWithoutUsage_UnknownTrackerModel_AppliesPolicy()
    {
        var tracker = new CostTracker("claude-3-5-sonnet-20241022"); // retired, not in the table
        var limiter = new BudgetLimiter(new MockAgent("ok"), tracker, 100m);

        await limiter.Invoking(l => l.ProcessAsync(Message.NewMessage("user", "abcdefgh")))
            .Should().ThrowAsync<UnknownModelException>();
        tracker.TotalCostUsd.Should().Be((2 * 15.00m + 1 * 75.00m) / Million);
    }

    [Fact]
    public async Task CustomEstimator_IsIgnoredWhenResponseHasUsage()
    {
        var tracker = new CostTracker("claude-sonnet-5");
        var limiter = new BudgetLimiter(
            new UsageAgent("claude-sonnet-5", new Dictionary<string, object> { ["input_tokens"] = Million, ["output_tokens"] = Million }),
            tracker,
            100m,
            tokenEstimator: _ => (1, 1));

        await limiter.ProcessAsync(Message.NewMessage("user", "hi"));

        tracker.TotalCostUsd.Should().Be(12.00m);
    }

    [Fact]
    public void RecordUsage_CarriesCacheBreakdown()
    {
        var tracker = new CostTracker("unused");

        var record = tracker.RecordUsage(
            new TokenUsage(PromptTokens: Million, CompletionTokens: 0, TotalTokens: Million, CacheReadTokens: Million, CacheCreationTokens: Million),
            "global.anthropic.claude-opus-5-5");

        // Opus 5.5: $4 input, $0.20 cache read, $5 5m cache write.
        record.Model.Should().Be("global.anthropic.claude-opus-5-5");
        record.InputCost.Should().Be(4.00m);
        record.CacheReadCost.Should().Be(0.20m);
        record.CacheCreationCost.Should().Be(5.00m);
        record.TotalCost.Should().Be(9.20m);
        record.CacheReadTokens.Should().Be(Million);
        record.CacheCreationTokens.Should().Be(Million);
        record.UnknownModelPolicy.Should().BeNull();

        tracker.TotalCostUsd.Should().Be(9.20m);
        tracker.TotalCacheReadTokens.Should().Be(Million);
        tracker.TotalCacheCreationTokens.Should().Be(Million);
    }

    [Fact]
    public void RecordUsage_UnknownModel_UsesDefaultPrice()
    {
        var tracker = new CostTracker("local-model");
        var record = tracker.RecordUsage(new TokenUsage(Million, Million, 2 * Million, 0, 0));
        record.TotalCost.Should().Be(0.02m);
    }

    private sealed class ListLogger : ILogger
    {
        public List<string> Warnings { get; } = new();

        public IDisposable? BeginScope<TState>(TState state) where TState : notnull => null;

        public bool IsEnabled(LogLevel logLevel) => true;

        public void Log<TState>(LogLevel logLevel, EventId eventId, TState state, Exception? exception, Func<TState, Exception?, string> formatter)
        {
            if (logLevel == LogLevel.Warning)
                Warnings.Add(formatter(state, exception));
        }
    }
}
