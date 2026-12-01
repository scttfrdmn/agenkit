using Agenkit.Adapters;
using Agenkit.Core;
using Agenkit.Tests.Helpers;

namespace Agenkit.Tests.Adapters;

public class MockAdapterTests
{
    [Fact]
    public async Task ChatAsync_ReturnsMockResponse()
    {
        var adapter = new MockAdapter("hello there");
        var response = await adapter.ChatAsync(new[] { Message.NewMessage("user", "hi") });
        response.ContentString().Should().Be("hello there");
        response.Role.Should().Be("assistant");
    }

    [Fact]
    public async Task ChatAsync_SequentialResponses_ReturnsInOrder()
    {
        var adapter = new MockAdapter(new[] { "first", "second", "third" });
        var msg = new[] { Message.NewMessage("user", "test") };

        var r1 = await adapter.ChatAsync(msg);
        var r2 = await adapter.ChatAsync(msg);
        var r3 = await adapter.ChatAsync(msg);

        r1.ContentString().Should().Be("first");
        r2.ContentString().Should().Be("second");
        r3.ContentString().Should().Be("third");
    }

    [Fact]
    public async Task ChatAsync_AfterSequenceExhausted_ReturnsFallback()
    {
        var adapter = new MockAdapter(new[] { "only" });
        var msg = new[] { Message.NewMessage("user", "test") };

        await adapter.ChatAsync(msg); // "only"
        var r2 = await adapter.ChatAsync(msg); // falls back to ""
        r2.ContentString().Should().Be("");
    }

    [Fact]
    public async Task ChatAsync_TracksCallCount()
    {
        var adapter = new MockAdapter("ok");
        var msg = new[] { Message.NewMessage("user", "t") };
        await adapter.ChatAsync(msg);
        await adapter.ChatAsync(msg);
        adapter.CallCount.Should().Be(2);
    }

    [Fact]
    public async Task ChatAsync_CancelledToken_ThrowsOperationCancelled()
    {
        var adapter = new MockAdapter("ok");
        using var cts = new CancellationTokenSource();
        cts.Cancel();

        await adapter.Invoking(a => a.ChatAsync(new[] { Message.NewMessage("user", "t") }, cts.Token))
            .Should().ThrowAsync<OperationCanceledException>();
    }
}

public class HttpAdapterMetadataTests
{
    private static readonly Message[] Hi = { Message.NewMessage("user", "hi") };

    [Fact]
    public async Task Anthropic_ReportsServedModelAndUsage()
    {
        const string body = """
            {"model": "claude-sonnet-5-20261001", "content": [{"type": "text", "text": "ok"}],
             "usage": {"input_tokens": 12, "output_tokens": 3, "cache_read_input_tokens": 100, "cache_creation_input_tokens": 50}}
            """;
        using var adapter = new AnthropicAdapter("key", "claude-sonnet-5", new HttpClient(new StubHttpHandler(body)));

        var response = await adapter.ChatAsync(Hi);

        response.Metadata!["model"].Should().Be("claude-sonnet-5-20261001");
        TokenUsage.FromMessage(response).Should().Be(new TokenUsage(12, 3, 15, 100, 50));
    }

    [Fact]
    public async Task Anthropic_NullCacheCountsAndMissingModel()
    {
        const string body = """
            {"content": [{"type": "text", "text": "ok"}],
             "usage": {"input_tokens": 12, "output_tokens": 3, "cache_read_input_tokens": null, "cache_creation_input_tokens": null}}
            """;
        using var adapter = new AnthropicAdapter("key", "claude-sonnet-5", new HttpClient(new StubHttpHandler(body)));

        var response = await adapter.ChatAsync(Hi);

        response.Metadata!["model"].Should().Be("claude-sonnet-5");
        TokenUsage.FromMessage(response).Should().Be(new TokenUsage(12, 3, 15, 0, 0));
    }

    [Fact]
    public async Task OpenAi_ReportsConfiguredModelAndUsage()
    {
        const string body = """
            {"model": "gpt-4o-2024-08-06", "choices": [{"message": {"role": "assistant", "content": "ok"}}],
             "usage": {"prompt_tokens": 20, "completion_tokens": 4, "total_tokens": 24, "prompt_tokens_details": {"cached_tokens": 16}}}
            """;
        using var adapter = new OpenAiAdapter("key", "gpt-4o", new HttpClient(new StubHttpHandler(body)));

        var response = await adapter.ChatAsync(Hi);

        // The dated snapshot ID would not resolve in the budget price table.
        response.Metadata!["model"].Should().Be("gpt-4o");
        // cached_tokens are already part of prompt_tokens, so no cache count is reported.
        TokenUsage.FromMessage(response).Should().Be(new TokenUsage(20, 4, 24, 0, 0));
    }

    [Fact]
    public async Task OpenAi_NoUsage_ReportsModelOnly()
    {
        const string body = """{"choices": [{"message": {"role": "assistant", "content": "ok"}}]}""";
        using var adapter = new OpenAiAdapter("key", "gpt-4o", new HttpClient(new StubHttpHandler(body)));

        var response = await adapter.ChatAsync(Hi);

        response.Metadata!.Should().ContainKey("model");
        TokenUsage.FromMessage(response).Should().BeNull();
    }
}
