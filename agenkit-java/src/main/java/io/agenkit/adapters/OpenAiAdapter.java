package io.agenkit.adapters;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import com.fasterxml.jackson.databind.node.ArrayNode;
import com.fasterxml.jackson.databind.node.ObjectNode;
import io.agenkit.core.Message;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;

import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.time.Duration;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;

/**
 * LLM client for OpenAI-compatible APIs.
 */
public final class OpenAiAdapter implements LlmClient {

    private static final Logger log = LoggerFactory.getLogger(OpenAiAdapter.class);

    private final String apiKey;
    private final String model;
    private final String baseUrl;
    private final HttpClient httpClient;
    private final ObjectMapper objectMapper;

    public OpenAiAdapter(String apiKey, String model) {
        this(apiKey, model, "https://api.openai.com/v1");
    }

    public OpenAiAdapter(String apiKey, String model, String baseUrl) {
        this.apiKey = apiKey;
        this.model = model;
        this.baseUrl = baseUrl;
        this.httpClient = HttpClient.newBuilder()
                .connectTimeout(Duration.ofSeconds(30))
                .build();
        this.objectMapper = new ObjectMapper();
    }

    @Override
    public CompletableFuture<Message> complete(List<Message> messages) {
        try {
            ObjectNode body = objectMapper.createObjectNode();
            body.put("model", model);

            ArrayNode messagesNode = body.putArray("messages");
            for (Message msg : messages) {
                ObjectNode msgNode = messagesNode.addObject();
                msgNode.put("role", msg.getRole());
                msgNode.put("content", msg.contentString());
            }

            String requestBody = objectMapper.writeValueAsString(body);
            HttpRequest request = HttpRequest.newBuilder()
                    .uri(URI.create(baseUrl + "/chat/completions"))
                    .header("Content-Type", "application/json")
                    .header("Authorization", "Bearer " + apiKey)
                    .POST(HttpRequest.BodyPublishers.ofString(requestBody))
                    .timeout(Duration.ofSeconds(60))
                    .build();

            return httpClient.sendAsync(request, HttpResponse.BodyHandlers.ofString())
                    .thenApply(response -> {
                        try {
                            return toMessage(objectMapper.readTree(response.body()), model);
                        } catch (Exception e) {
                            log.error("failed to parse OpenAI response: {}", e.getMessage());
                            return Message.of("assistant", "Error: failed to parse response");
                        }
                    });
        } catch (Exception e) {
            return CompletableFuture.failedFuture(e);
        }
    }

    /**
     * Converts a Chat Completions response body to an assistant message.
     *
     * <p>Sets {@code metadata["model"]} (the requested model, else the
     * response's model: responses name dated snapshots such as
     * {@code gpt-4o-2024-08-06} that the price table does not list) and, when
     * the response reports usage, {@code metadata["usage"]} with Long
     * {@code prompt_tokens}, {@code completion_tokens} and {@code total_tokens}.
     * OpenAI's {@code prompt_tokens} already include cached tokens, so no cache
     * counts are reported (pricing them separately would count them twice).
     */
    static Message toMessage(JsonNode root, String requestedModel) {
        String content = root.at("/choices/0/message/content").asText("");
        String model = requestedModel != null && !requestedModel.isBlank()
                ? requestedModel
                : root.path("model").asText("");
        Message message = Message.of("assistant", content).withMetadata("model", model);

        JsonNode usage = root.get("usage");
        if (usage != null && usage.isObject()) {
            long promptTokens = usage.path("prompt_tokens").asLong(0);
            long completionTokens = usage.path("completion_tokens").asLong(0);
            long totalTokens = usage.path("total_tokens").asLong(promptTokens + completionTokens);
            Map<String, Object> usageMeta = new HashMap<>();
            usageMeta.put("prompt_tokens", promptTokens);
            usageMeta.put("completion_tokens", completionTokens);
            usageMeta.put("total_tokens", totalTokens);
            message = message.withMetadata("usage", usageMeta);
        }
        return message;
    }

    @Override
    public String getModel() { return model; }
}
