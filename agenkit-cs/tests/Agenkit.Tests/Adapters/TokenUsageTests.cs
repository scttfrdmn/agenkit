using System.Text.Json;
using Agenkit.Adapters;
using Agenkit.Core;

namespace Agenkit.Tests.Adapters;

public class TokenUsageTests
{
    private static Message MsgWith(Dictionary<string, object> usage) =>
        Message.NewMessage("assistant", "hi").WithMetadata("usage", usage);

    [Fact]
    public void FromMessage_NullWhenNoUsage()
    {
        TokenUsage.FromMessage(null).Should().BeNull();
        TokenUsage.FromMessage(Message.NewMessage("assistant", "hi")).Should().BeNull();
    }

    [Fact]
    public void FromMessage_PromptCompletionConvention()
    {
        var u = TokenUsage.FromMessage(MsgWith(new()
        {
            ["prompt_tokens"] = 10, ["completion_tokens"] = 5, ["total_tokens"] = 15
        }));
        u.Should().NotBeNull();
        u!.PromptTokens.Should().Be(10);
        u.CompletionTokens.Should().Be(5);
        u.TotalTokens.Should().Be(15);
    }

    [Fact]
    public void FromMessage_AnthropicConventionDerivesTotal()
    {
        var u = TokenUsage.FromMessage(MsgWith(new()
        {
            ["input_tokens"] = 30, ["output_tokens"] = 7
        }));
        u.Should().NotBeNull();
        u!.PromptTokens.Should().Be(30);
        u.CompletionTokens.Should().Be(7);
        u.TotalTokens.Should().Be(37);
    }

    [Fact]
    public void FromMessage_NormalizedCacheKeys()
    {
        var u = TokenUsage.FromMessage(MsgWith(new()
        {
            ["prompt_tokens"] = 1000, ["completion_tokens"] = 50, ["total_tokens"] = 1050,
            ["cache_read_tokens"] = 900, ["cache_creation_tokens"] = 100
        }));
        u.Should().NotBeNull();
        u!.CacheReadTokens.Should().Be(900);
        u.CacheCreationTokens.Should().Be(100);
    }

    [Fact]
    public void FromMessage_RawProviderCacheAliases()
    {
        var u = TokenUsage.FromMessage(MsgWith(new()
        {
            ["input_tokens"] = 20, ["output_tokens"] = 4,
            ["cache_read_input_tokens"] = 15, ["cache_creation_input_tokens"] = 5
        }));
        u.Should().Be(new TokenUsage(20, 4, 24, 15, 5));
    }

    [Fact]
    public void FromMessage_IgnoresNonNumeric()
    {
        var u = TokenUsage.FromMessage(MsgWith(new()
        {
            ["prompt_tokens"] = "x", ["completion_tokens"] = 5
        }));
        u.Should().NotBeNull();
        u!.PromptTokens.Should().Be(0);
        u.CompletionTokens.Should().Be(5);
    }

    [Fact]
    public void FromMessage_JsonRoundTripWithNonIntegralNumbers()
    {
        // A JSON round trip can turn counts into 1000000.0 or 1e6; GetInt64 rejects both.
        var usage = JsonSerializer.Deserialize<JsonElement>(
            """{"input_tokens": 1000000.0, "output_tokens": 1e6, "cache_read_input_tokens": 3}""");
        var u = TokenUsage.FromMessage(Message.NewMessage("assistant", "hi").WithMetadata("usage", usage));
        u.Should().Be(new TokenUsage(1_000_000, 1_000_000, 2_000_000, 3, 0));
    }

    [Fact]
    public void FromMessage_DictionaryOfJsonElements()
    {
        var meta = JsonSerializer.Deserialize<Dictionary<string, object>>(
            """{"usage": {"prompt_tokens": 10, "completion_tokens": 5}}""")!;
        var u = TokenUsage.FromMessage(new Message("assistant", "hi", meta));
        u.Should().Be(new TokenUsage(10, 5, 15, 0, 0));
    }

    [Fact]
    public void FromMessage_TypedDictionaries()
    {
        var longs = new Dictionary<string, long> { ["input_tokens"] = 7, ["output_tokens"] = 3 };
        TokenUsage.FromMessage(Message.NewMessage("assistant", "hi").WithMetadata("usage", longs))
            .Should().Be(new TokenUsage(7, 3, 10, 0, 0));

        var ints = new Dictionary<string, int> { ["prompt_tokens"] = 4, ["cache_write_tokens"] = 2 };
        TokenUsage.FromMessage(Message.NewMessage("assistant", "hi").WithMetadata("usage", ints))
            .Should().Be(new TokenUsage(4, 0, 4, 0, 2));
    }

    [Fact]
    public void FromMessage_AnyNumericType()
    {
        var u = TokenUsage.FromMessage(MsgWith(new()
        {
            ["prompt_tokens"] = 10u,
            ["completion_tokens"] = 5ul,
            ["cache_read_tokens"] = 4.9m,
            ["cache_creation_tokens"] = (ushort)2,
            ["total_tokens"] = 21f
        }));
        u.Should().Be(new TokenUsage(10, 5, 21, 4, 2));
    }

    [Fact]
    public void FromMessage_IgnoresNonFiniteNumbers()
    {
        var u = TokenUsage.FromMessage(MsgWith(new() { ["prompt_tokens"] = double.NaN, ["completion_tokens"] = 5 }));
        u!.PromptTokens.Should().Be(0);
    }
}
