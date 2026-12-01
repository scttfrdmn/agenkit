using System.Text.Json;
using Agenkit.Adapters;
using Agenkit.Budget;
using Agenkit.Core;
using Agenkit.Patterns;
using Agenkit.Tests.Helpers;

namespace Agenkit.Tests.Budget;

/// <summary>
/// Runs the usage each C# LLM adapter really reports through BudgetLimiter (#1131). The
/// limiter used to ignore it, estimate tokens from the request text, and price every
/// current Claude model at $0, so a hard budget never fired.
/// </summary>
public class BudgetLimiterUsageTests
{
    private const long Million = 1_000_000;

    private static string AnthropicBody(string model, long input, long output, string cacheRead, string cacheCreation) => $$"""
        {
          "id": "msg_01", "type": "message", "role": "assistant", "model": "{{model}}",
          "content": [{"type": "text", "text": "ok"}],
          "stop_reason": "end_turn", "stop_sequence": null,
          "usage": {
            "input_tokens": {{input}}, "output_tokens": {{output}},
            "cache_read_input_tokens": {{cacheRead}}, "cache_creation_input_tokens": {{cacheCreation}},
            "service_tier": "standard"
          }
        }
        """;

    private static string OpenAiBody(string model, long prompt, long completion) => $$"""
        {
          "id": "chatcmpl-1", "object": "chat.completion", "model": "{{model}}",
          "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
          "usage": {
            "prompt_tokens": {{prompt}}, "completion_tokens": {{completion}}, "total_tokens": {{prompt + completion}},
            "prompt_tokens_details": {"cached_tokens": 0}
          }
        }
        """;

    private static IAgent AnthropicAgent(string model, string body) =>
        new ConversationalAgent(new ConversationalAgentConfig(
            new AnthropicAdapter("test-key", model, new HttpClient(new StubHttpHandler(body)))));

    private static IAgent OpenAiAgent(string model, string body) =>
        new ConversationalAgent(new ConversationalAgentConfig(
            new OpenAiAdapter("test-key", model, new HttpClient(new StubHttpHandler(body)))));

    /// <summary>Metadata as it arrives from a remote agent: every value is a JsonElement.</summary>
    private static IReadOnlyDictionary<string, object> JsonRoundTrip(string json) =>
        JsonSerializer.Deserialize<Dictionary<string, object>>(json)!;

    [Theory]
    [InlineData("0", "0", "12.00")]
    [InlineData("1000000", "1000000", "14.70")] // + $0.20 cache read, + $2.50 5m cache write
    [InlineData("null", "null", "12.00")]
    public async Task AnthropicAdapter_ResponseUsage_IsRecorded(string cacheRead, string cacheCreation, string expected)
    {
        var tracker = new CostTracker("claude-sonnet-5");
        var limiter = new BudgetLimiter(
            AnthropicAgent("claude-sonnet-5", AnthropicBody("claude-sonnet-5", Million, Million, cacheRead, cacheCreation)),
            tracker,
            1000m);

        await limiter.ProcessAsync(Message.NewMessage("user", "hi"));

        tracker.TotalCostUsd.Should().Be(decimal.Parse(expected, System.Globalization.CultureInfo.InvariantCulture));
    }

    [Fact]
    public async Task OpenAiAdapter_ResponseUsage_IsRecorded()
    {
        var tracker = new CostTracker("gpt-4o");
        var limiter = new BudgetLimiter(
            OpenAiAgent("gpt-4o", OpenAiBody("gpt-4o-2024-08-06", Million, Million)),
            tracker,
            1000m);

        await limiter.ProcessAsync(Message.NewMessage("user", "hi"));

        // gpt-4o in the C# table: $5 input, $15 output per 1M.
        tracker.TotalCostUsd.Should().Be(20.00m);
    }

    public static TheoryData<string, string, IReadOnlyDictionary<string, object>, decimal> MetadataShapes => new()
    {
        {
            "Bedrock-style: int counts with normalized cache keys",
            "us.anthropic.claude-sonnet-5",
            new Dictionary<string, object>
            {
                ["model"] = "us.anthropic.claude-sonnet-5",
                ["usage"] = new Dictionary<string, object>
                {
                    ["prompt_tokens"] = 1_000_000, ["completion_tokens"] = 1_000_000, ["total_tokens"] = 2_000_000,
                    ["cache_read_tokens"] = 1_000_000, ["cache_creation_tokens"] = 1_000_000,
                },
            },
            2.00m + 10.00m + 0.20m + 2.50m
        },
        {
            "Anthropic native: input_tokens/output_tokens as long",
            "claude-sonnet-5",
            new Dictionary<string, object>
            {
                ["model"] = "claude-sonnet-5",
                ["usage"] = new Dictionary<string, object> { ["input_tokens"] = Million, ["output_tokens"] = Million },
            },
            12.00m
        },
        {
            "typed Dictionary<string, long>",
            "global.anthropic.claude-sonnet-5",
            new Dictionary<string, object>
            {
                ["model"] = "global.anthropic.claude-sonnet-5",
                ["usage"] = new Dictionary<string, long> { ["prompt_tokens"] = Million, ["completion_tokens"] = Million },
            },
            12.00m
        },
        {
            "remote agent: JSON round trip, integral numbers",
            "us.anthropic.claude-sonnet-5",
            JsonRoundTrip("""{"model": "us.anthropic.claude-sonnet-5", "usage": {"prompt_tokens": 1000000, "completion_tokens": 1000000}}"""),
            12.00m
        },
        {
            "OpenAI dated snapshot ID, priced as gpt-4o ($5/$15 in the C# table)",
            "gpt-4o-2024-08-06",
            new Dictionary<string, object>
            {
                ["model"] = "gpt-4o-2024-08-06",
                ["usage"] = new Dictionary<string, object>
                {
                    ["prompt_tokens"] = Million, ["completion_tokens"] = Million, ["total_tokens"] = 2 * Million,
                },
            },
            20.00m
        },
        {
            "remote agent: JSON round trip, floating-point numbers",
            "anthropic.claude-sonnet-5-v1:0",
            JsonRoundTrip("""{"model": "anthropic.claude-sonnet-5-v1:0", "usage": {"input_tokens": 1000000.0, "output_tokens": 1e6}}"""),
            12.00m
        },
    };

    [Theory]
    [MemberData(nameof(MetadataShapes))]
    public async Task UsageShapes_RecordNonZeroCost(string shape, string model, IReadOnlyDictionary<string, object> metadata, decimal expected)
    {
        var tracker = new CostTracker(model);
        var limiter = new BudgetLimiter(new UsageAgent(metadata), tracker, 1000m);

        await limiter.ProcessAsync(Message.NewMessage("user", "hi"));

        tracker.TotalCostUsd.Should().Be(expected, because: shape);
    }

    /// <summary>
    /// The #1131 reproduction: a $0.50 hard budget, 1M + 1M tokens of claude-sonnet-5 per
    /// call through the native Anthropic adapter. The limiter used to record a few
    /// characters' worth of tokens at $0 and never fail.
    /// </summary>
    [Fact]
    public async Task Issue1131Reproduction_SecondCallExceedsBudget()
    {
        var tracker = new CostTracker("claude-sonnet-5");
        var limiter = new BudgetLimiter(
            AnthropicAgent("claude-sonnet-5", AnthropicBody("claude-sonnet-5", Million, Million, "0", "0")),
            tracker,
            0.50m);

        await limiter.ProcessAsync(Message.NewMessage("user", "1"));
        tracker.TotalCostUsd.Should().Be(12.00m);

        await limiter.Invoking(l => l.ProcessAsync(Message.NewMessage("user", "2")))
            .Should().ThrowAsync<BudgetExceededException>();
    }
}
