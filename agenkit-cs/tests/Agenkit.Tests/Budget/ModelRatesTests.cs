using Agenkit.Adapters;
using Agenkit.Budget;

namespace Agenkit.Tests.Budget;

public class ModelRatesTests
{
    private const long Million = 1_000_000;

    [Theory]
    [InlineData("claude-sonnet-5", "claude-sonnet-5")]
    [InlineData("us.anthropic.claude-sonnet-5", "claude-sonnet-5")]
    [InlineData("eu.anthropic.claude-opus-5-5", "claude-opus-5-5")]
    [InlineData("apac.anthropic.claude-haiku-4-5", "claude-haiku-4-5")]
    [InlineData("global.anthropic.claude-sonnet-5-5", "claude-sonnet-5-5")]
    [InlineData("anthropic.claude-sonnet-4-5-20250929-v1:0", "claude-sonnet-4-5")]
    [InlineData("us.anthropic.claude-opus-4-1-20250805-v1:0", "claude-opus-4-1")]
    [InlineData("claude-sonnet-4-20250514", "claude-sonnet-4")]
    [InlineData("claude-opus-4-5@20251101", "claude-opus-4-5")]
    [InlineData("arn:aws:bedrock:us-east-1:123456789012:inference-profile/global.anthropic.claude-opus-5-5", "claude-opus-5-5")]
    [InlineData("meta.llama3-1-70b-instruct-v1:0", "meta.llama3-1-70b-instruct")]
    [InlineData("gpt-4o", "gpt-4o")]
    [InlineData("gpt-4o-2024-08-06", "gpt-4o")] // OpenAI snapshot date (C# addition)
    [InlineData("o3-2025-04-16", "o3")]
    public void NormalizeModelId_ReducesToPricingKey(string id, string expected) =>
        ModelPricing.NormalizeModelId(id).Should().Be(expected);

    [Theory]
    [InlineData("claude-sonnet-5")]
    [InlineData("us.anthropic.claude-sonnet-5")]
    [InlineData("global.anthropic.claude-sonnet-5")]
    [InlineData("arn:aws:bedrock:us-west-2:1:inference-profile/us.anthropic.claude-sonnet-5")]
    [InlineData("Claude-Sonnet-5")] // C# lookup ignores case, as it always has
    public void TryGetRates_ResolvesBedrockAndDatedIds(string id)
    {
        new ModelPricing().TryGetRates(id, out var rates).Should().BeTrue();
        rates!.Input.Should().Be(2.00m);
        rates.Output.Should().Be(10.00m);
    }

    [Theory]
    [InlineData("default")]
    [InlineData("DEFAULT")]
    [InlineData("meta.llama3-1-70b-instruct-v1:0")]
    [InlineData("claude-3-5-sonnet-20241022")]
    public void TryGetRates_UnknownModels(string id) =>
        new ModelPricing().TryGetRates(id, out _).Should().BeFalse();

    [Fact]
    public void SetRates_ExactIdBeatsNormalizedMatch()
    {
        var pricing = new ModelPricing();
        pricing.SetRates("us.anthropic.claude-sonnet-5", new ModelRates { Input = 2.20m, Output = 11.00m });

        pricing.TryGetRates("us.anthropic.claude-sonnet-5", out var exact).Should().BeTrue();
        pricing.TryGetRates("claude-sonnet-5", out var baseRates).Should().BeTrue();
        exact!.Input.Should().Be(2.20m);
        baseRates!.Input.Should().Be(2.00m);
    }

    [Fact]
    public void SetRates_IsPerInstance()
    {
        var pricing = new ModelPricing();
        pricing.SetRates("local-model", new ModelRates { Input = 1m, Output = 1m });

        new ModelPricing().TryGetRates("local-model", out _).Should().BeFalse();
        ModelPricing.KnownModels.Should().NotContain("local-model");
        pricing.ListModels().Should().Contain("local-model");
    }

    [Fact]
    public void CalculateCost_UsesNormalizedRates() =>
        ModelPricing.CalculateCost("us.anthropic.claude-opus-5-5", 0, Million).Should().Be(20.00m);

    [Fact]
    public void CostOf_PricesCacheTokens()
    {
        new ModelPricing().TryGetRates("claude-sonnet-5", out var rates).Should().BeTrue();

        var cost = rates!.CostOf(new TokenUsage(Million, Million, 2 * Million, Million, Million));

        // Sonnet 5: $2 input, $10 output, $0.20 cache read, $2.50 5m cache write.
        cost.Should().Be(new UsageCost(Input: 2.00m, Output: 10.00m, CacheRead: 0.20m, CacheWrite: 2.50m));
        cost.Total.Should().Be(14.70m);
    }

    [Fact]
    public void CostOf_DerivesCacheRatesWhenUnset()
    {
        var cost = new ModelRates { Input = 10.00m, Output = 20.00m }
            .CostOf(new TokenUsage(0, 0, 0, Million, Million));

        cost.CacheRead.Should().Be(1.00m);   // 0.1x input
        cost.CacheWrite.Should().Be(12.50m); // 1.25x input
    }

    [Fact]
    public void Haiku55_LongContextTier()
    {
        new ModelPricing().TryGetRates("claude-haiku-5-5", out var rates).Should().BeTrue();

        // A prompt of exactly 100,000 tokens is standard tier.
        var standard = rates!.CostOf(new TokenUsage(100_000, Million, 0, 0, 0));
        standard.Output.Should().Be(0.50m);

        // Cache tokens count toward prompt length: 60k input + 50k cache read > 100k.
        var longContext = rates.CostOf(new TokenUsage(60_000, Million, 0, 50_000, 0));
        longContext.Input.Should().Be(60_000 * 0.50m / Million);
        longContext.Output.Should().Be(2.50m);
        longContext.CacheRead.Should().Be(50_000 * 0.05m / Million);
    }

    [Fact]
    public void MaxRates_CoversLongContextAndCache()
    {
        // Highest list prices in the table: Opus 4/4.1 input $15, output $75,
        // cache write $18.75, cache read $1.50.
        new ModelPricing().MaxRates().Should().Be(
            new ModelRates { Input = 15.00m, Output = 75.00m, CacheWrite = 18.75m, CacheRead = 1.50m });
    }

    [Fact]
    public void DefaultRates_AreOneCentPerMillion()
    {
        var rates = new ModelPricing().DefaultRates;
        rates.Input.Should().Be(0.01m);
        rates.Output.Should().Be(0.01m);
    }
}
