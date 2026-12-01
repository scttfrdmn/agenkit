using System.Net;
using System.Text;
using System.Text.Json;
using Agenkit.Adapters;
using Agenkit.Budget;
using Agenkit.Core;
using Agenkit.Patterns;
using Agenkit.Tests.Helpers;

namespace Agenkit.Tests.Budget;

/// <summary>
/// Every adapter's default model is priced (#1149), and local inference is free (#1148).
/// Since #1131 a hard cap raises <see cref="UnknownModelException"/> for an unpriced model,
/// so an unpriced default, or an Ollama model, failed every call.
/// </summary>
public class FreeSystemsAndDefaultsTests
{
    private const long Million = 1_000_000;

    /// <summary>Answers with <c>bodyFor(requested model)</c> and remembers the requested model.</summary>
    private sealed class ModelEchoHandler(Func<string, string> bodyFor) : HttpMessageHandler
    {
        public string? RequestedModel { get; private set; }

        protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancellationToken)
        {
            var json = await request.Content!.ReadAsStringAsync(cancellationToken);
            using var doc = JsonDocument.Parse(json);
            RequestedModel = doc.RootElement.GetProperty("model").GetString();
            return new HttpResponseMessage(HttpStatusCode.OK)
            {
                Content = new StringContent(bodyFor(RequestedModel!), Encoding.UTF8, "application/json")
            };
        }
    }

    private static string AnthropicBody(string model) => $$"""
        {"model": "{{model}}", "content": [{"type": "text", "text": "ok"}],
         "usage": {"input_tokens": {{Million}}, "output_tokens": {{Million}} } }
        """;

    private static string OpenAiBody(string model) => $$"""
        {"model": "{{model}}", "choices": [{"message": {"role": "assistant", "content": "ok"} }],
         "usage": {"prompt_tokens": {{Million}}, "completion_tokens": {{Million}}, "total_tokens": {{2 * Million}} } }
        """;

    /// <summary>Every C# LLM adapter, built with its default model.</summary>
    public static TheoryData<string, Func<HttpClient, ILlmClient>, Func<string, string>, string> DefaultAdapters => new()
    {
        { "AnthropicAdapter", http => new AnthropicAdapter("test-key", httpClient: http), AnthropicBody, "claude-sonnet-5-5" },
        { "OpenAiAdapter", http => new OpenAiAdapter("test-key", httpClient: http), OpenAiBody, "gpt-6-luna" },
    };

    [Theory]
    [MemberData(nameof(DefaultAdapters))]
    public async Task AdapterDefaultModel_IsPricedUnderHardCap(
        string adapter, Func<HttpClient, ILlmClient> create, Func<string, string> bodyFor, string expectedDefault)
    {
        var handler = new ModelEchoHandler(bodyFor);
        var tracker = new CostTracker("");
        var limiter = new BudgetLimiter(
            new ConversationalAgent(new ConversationalAgentConfig(create(new HttpClient(handler)))),
            tracker,
            1000m,
            unknownModelPolicy: UnknownModelPolicy.Error);

        await limiter.ProcessAsync(Message.NewMessage("user", "hi"));

        handler.RequestedModel.Should().Be(expectedDefault, because: adapter);
        new ModelPricing().TryGetRates(handler.RequestedModel!, out _).Should().BeTrue(
            because: $"{adapter}'s default model '{handler.RequestedModel}' must be priced");
        tracker.TotalCostUsd.Should().BeGreaterThan(0m, because: adapter);
    }

    [Theory]
    [InlineData("gpt-6-luna", "0.60")] // $0.10 input + $0.50 output
    [InlineData("gemini-3.6-flash", "9.00")] // $1.50 input + $7.50 output
    public void NewPriceRows_ArePriced(string model, string expected)
    {
        ModelPricing.CalculateCost(model, Million, Million)
            .Should().Be(decimal.Parse(expected, System.Globalization.CultureInfo.InvariantCulture));
    }

    [Theory]
    [InlineData("gpt-6-luna", "0.01")]
    [InlineData("gemini-3.6-flash", "0.15")]
    public void NewPriceRows_HaveCacheReadRates(string model, string expected)
    {
        new ModelPricing().TryGetRates(model, out var rates).Should().BeTrue();
        rates!.CacheRead.Should().Be(decimal.Parse(expected, System.Globalization.CultureInfo.InvariantCulture));
    }

    public static TheoryData<string, IReadOnlyDictionary<string, object>> FreeResponses => new()
    {
        {
            "Ollama default model with gen_ai_system=ollama",
            new Dictionary<string, object>
            {
                ["model"] = "llama2",
                ["gen_ai_system"] = "ollama",
                ["usage"] = new Dictionary<string, object> { ["prompt_tokens"] = Million, ["completion_tokens"] = Million },
            }
        },
        {
            "system matched ignoring case",
            new Dictionary<string, object>
            {
                ["model"] = "llama3.3",
                ["gen_ai_system"] = "Ollama",
                ["usage"] = new Dictionary<string, object> { ["prompt_tokens"] = Million, ["completion_tokens"] = Million },
            }
        },
        {
            "gen_ai_system=ollama_chat with a bare model ID",
            new Dictionary<string, object>
            {
                ["model"] = "llama2",
                ["gen_ai_system"] = "ollama_chat",
                ["usage"] = new Dictionary<string, object> { ["prompt_tokens"] = Million, ["completion_tokens"] = Million },
            }
        },
        {
            "remote agent: JSON round trip",
            JsonSerializer.Deserialize<Dictionary<string, object>>(
                """{"model": "llama2", "gen_ai_system": "ollama", "usage": {"prompt_tokens": 1000000, "completion_tokens": 1000000}}""")!
        },
        {
            "LiteLLM ollama/ model ID, no system",
            new Dictionary<string, object>
            {
                ["model"] = "ollama/llama2",
                ["usage"] = new Dictionary<string, object> { ["prompt_tokens"] = Million, ["completion_tokens"] = Million },
            }
        },
        {
            "LiteLLM ollama_chat/ model ID, no system",
            new Dictionary<string, object>
            {
                ["model"] = "ollama_chat/llama2",
                ["usage"] = new Dictionary<string, object> { ["prompt_tokens"] = Million, ["completion_tokens"] = Million },
            }
        },
    };

    [Theory]
    [MemberData(nameof(FreeResponses))]
    public async Task FreeResponse_UnderHardCap_RecordsZeroAndDoesNotRaise(string shape, IReadOnlyDictionary<string, object> metadata)
    {
        var tracker = new CostTracker("");
        var limiter = new BudgetLimiter(new UsageAgent(metadata), tracker, 0.01m, unknownModelPolicy: UnknownModelPolicy.Error);

        // Twice: a charge on the first call would exhaust the $0.01 budget before the second.
        await limiter.ProcessAsync(Message.NewMessage("user", "1"));
        await limiter.ProcessAsync(Message.NewMessage("user", "2"));

        tracker.TotalCostUsd.Should().Be(0m, because: shape);
        tracker.TotalInputTokens.Should().Be(2 * Million, because: shape);
        tracker.TotalOutputTokens.Should().Be(2 * Million, because: shape);
    }

    [Fact]
    public void FreeModelId_CostsZeroOutsideTheLimiter()
    {
        ModelPricing.CalculateCost("ollama/llama2", Million, Million).Should().Be(0m);
        new CostTracker("ollama_chat/llama2").RecordUsage(new TokenUsage(Million, Million, 2 * Million, 0, 0))
            .TotalCost.Should().Be(0m);
    }

    /// <summary>Precedence: explicit SetRates rates, then the free rule, then the built-in table.</summary>
    [Theory]
    [InlineData("llama2", "ollama")] // free by system
    [InlineData("ollama/llama2", null)] // free by LiteLLM prefix
    public async Task FreeResponse_WithExplicitRates_IsChargedThoseRates(string model, string? system)
    {
        var tracker = new CostTracker("");
        tracker.Pricing.SetRates(model, new ModelRates { Input = 1.00m, Output = 2.00m }); // e.g. a metered GPU host
        var metadata = new Dictionary<string, object>
        {
            ["model"] = model,
            ["usage"] = new Dictionary<string, object> { ["prompt_tokens"] = Million, ["completion_tokens"] = Million },
        };
        if (system is not null)
            metadata["gen_ai_system"] = system;
        var limiter = new BudgetLimiter(new UsageAgent(metadata), tracker, 1000m, unknownModelPolicy: UnknownModelPolicy.Error);

        await limiter.ProcessAsync(Message.NewMessage("user", "hi"));

        tracker.TotalCostUsd.Should().Be(3.00m);
        tracker.Pricing.CostOf(model, new TokenUsage(Million, Million, 2 * Million, 0, 0)).Total.Should().Be(3.00m);
    }

    [Theory]
    [InlineData("ollama", null, true)]
    [InlineData(" OLLAMA ", null, true)]
    [InlineData("ollama_chat", "llama2", true)]
    [InlineData(null, "ollama/llama2", true)]
    [InlineData(null, "OLLAMA_CHAT/llama2", true)]
    [InlineData("openai", "llama2", false)]
    [InlineData(null, "llama2", false)]
    [InlineData(null, "my-ollama/llama2", false)]
    [InlineData(null, null, false)]
    public void IsFree_MatchesSystemOrLiteLlmPrefix(string? system, string? model, bool expected) =>
        ModelPricing.IsFree(model, system).Should().Be(expected);

    public static TheoryData<string, IReadOnlyDictionary<string, object>> CloudResponses => new()
    {
        {
            "unknown cloud model",
            new Dictionary<string, object>
            {
                ["model"] = "gemini-2.0-flash", // shut down 2026-06-01, not in the table
                ["usage"] = new Dictionary<string, object> { ["prompt_tokens"] = Million, ["completion_tokens"] = Million },
            }
        },
        {
            "local model ID served by a cloud system",
            new Dictionary<string, object>
            {
                ["model"] = "llama2",
                ["gen_ai_system"] = "openai",
                ["usage"] = new Dictionary<string, object> { ["prompt_tokens"] = Million, ["completion_tokens"] = Million },
            }
        },
        {
            "local model ID with no system",
            new Dictionary<string, object>
            {
                ["model"] = "llama2",
                ["usage"] = new Dictionary<string, object> { ["prompt_tokens"] = Million, ["completion_tokens"] = Million },
            }
        },
    };

    [Theory]
    [MemberData(nameof(CloudResponses))]
    public async Task UnknownCloudModel_UnderHardCap_StillRaises(string shape, IReadOnlyDictionary<string, object> metadata)
    {
        var tracker = new CostTracker("");
        var limiter = new BudgetLimiter(new UsageAgent(metadata), tracker, 1000m, unknownModelPolicy: UnknownModelPolicy.Error);

        await limiter.Invoking(l => l.ProcessAsync(Message.NewMessage("user", "hi")))
            .Should().ThrowAsync<UnknownModelException>(because: shape);
        tracker.TotalCostUsd.Should().BeGreaterThan(0m, because: shape);
    }
}
