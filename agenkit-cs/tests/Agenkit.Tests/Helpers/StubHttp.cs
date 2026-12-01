using System.Net;
using System.Text;
using Agenkit.Core;

namespace Agenkit.Tests.Helpers;

/// <summary>HttpMessageHandler that answers every request with a fixed JSON body.</summary>
public sealed class StubHttpHandler(string jsonBody) : HttpMessageHandler
{
    /// <summary>Number of requests answered.</summary>
    public int CallCount { get; private set; }

    protected override Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancellationToken)
    {
        CallCount++;
        return Task.FromResult(new HttpResponseMessage(HttpStatusCode.OK)
        {
            Content = new StringContent(jsonBody, Encoding.UTF8, "application/json")
        });
    }
}

/// <summary>Agent that returns a fixed model and usage in its response metadata, as an LLM adapter does.</summary>
public sealed class UsageAgent(IReadOnlyDictionary<string, object> metadata) : IAgent
{
    /// <summary>Creates an agent whose responses carry <paramref name="model"/> (when not null) and <paramref name="usage"/>.</summary>
    public UsageAgent(string? model, object usage)
        : this(model is null
            ? new Dictionary<string, object> { ["usage"] = usage }
            : new Dictionary<string, object> { ["model"] = model, ["usage"] = usage })
    {
    }

    public string Name => "usage-agent";

    public IReadOnlyList<string> Capabilities => Array.Empty<string>();

    public Task<Message> ProcessAsync(Message message, CancellationToken ct = default) =>
        Task.FromResult(new Message("assistant", "ok", metadata, DateTimeOffset.UtcNow));

    public IntrospectionResult Introspect() => new(Name, Capabilities);
}
