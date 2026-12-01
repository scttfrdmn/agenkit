using System.Net.Http.Headers;
using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;
using Agenkit.Core;

namespace Agenkit.Adapters;

/// <summary>
/// HTTP REST client for the OpenAI Chat Completions API.
/// Uses HttpClient directly — no SDK dependency.
/// </summary>
public class OpenAiAdapter : ILlmClient, IDisposable
{
    private readonly HttpClient _http;
    private readonly string _model;
    private bool _disposed;

    private static readonly JsonSerializerOptions JsonOpts = new()
    {
        PropertyNamingPolicy = JsonNamingPolicy.SnakeCaseLower,
        DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull
    };

    /// <summary>Creates an OpenAI adapter.</summary>
    /// <param name="apiKey">OpenAI API key.</param>
    /// <param name="model">Model name; defaults to "gpt-6-luna".</param>
    /// <param name="httpClient">Optional custom HttpClient.</param>
    public OpenAiAdapter(string apiKey, string model = "gpt-6-luna", HttpClient? httpClient = null)
    {
        if (string.IsNullOrWhiteSpace(apiKey))
            throw new ArgumentException("api key cannot be empty", nameof(apiKey));

        _model = model;
        _http = httpClient ?? new HttpClient();
        _http.BaseAddress ??= new Uri("https://api.openai.com/");
        _http.DefaultRequestHeaders.Authorization =
            new AuthenticationHeaderValue("Bearer", apiKey);
    }

    /// <inheritdoc />
    public async Task<Message> ChatAsync(IList<Message> messages, CancellationToken ct = default)
    {
        var payload = new
        {
            model = _model,
            messages = messages.Select(m => new { role = m.Role, content = m.ContentString() }).ToList()
        };

        var json = JsonSerializer.Serialize(payload, JsonOpts);
        using var content = new StringContent(json, Encoding.UTF8, "application/json");
        using var response = await _http.PostAsync("v1/chat/completions", content, ct).ConfigureAwait(false);
        response.EnsureSuccessStatusCode();

        var body = await response.Content.ReadAsStringAsync(ct).ConfigureAwait(false);
        using var doc = JsonDocument.Parse(body);
        var text = doc.RootElement
            .GetProperty("choices")[0]
            .GetProperty("message")
            .GetProperty("content")
            .GetString() ?? "";

        // Report the configured model, the ID the caller chose and priced, rather than the
        // response's dated snapshot ID ("gpt-4o-2024-08-06").
        var message = Message.NewMessage("assistant", text).WithMetadata("model", _model);

        // Surface token usage so metering layers can read it via TokenUsage.FromMessage.
        // prompt_tokens already includes cached prompt tokens
        // (usage.prompt_tokens_details.cached_tokens), so no cache count is reported:
        // budget pricing treats cache tokens as additional to prompt tokens.
        if (doc.RootElement.TryGetProperty("usage", out var usage) &&
            usage.ValueKind == JsonValueKind.Object)
        {
            var promptTokens = ReadCount(usage, "prompt_tokens") ?? 0;
            var completionTokens = ReadCount(usage, "completion_tokens") ?? 0;
            message = message.WithMetadata("usage", new Dictionary<string, object>
            {
                ["prompt_tokens"] = promptTokens,
                ["completion_tokens"] = completionTokens,
                ["total_tokens"] = ReadCount(usage, "total_tokens") ?? promptTokens + completionTokens
            });
        }

        return message;
    }

    /// <summary>Reads an integer count, or null when it is absent, null or not a number.</summary>
    private static long? ReadCount(JsonElement usage, string key) =>
        usage.TryGetProperty(key, out var el) && el.ValueKind == JsonValueKind.Number && el.TryGetInt64(out var n)
            ? n
            : null;

    /// <inheritdoc />
    public void Dispose()
    {
        if (_disposed) return;
        _disposed = true;
        _http.Dispose();
    }
}
