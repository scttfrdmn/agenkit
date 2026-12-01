package llm

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"strings"
	"sync"

	"github.com/scttfrdmn/agenkit/agenkit-go/agenkit"
)

// AnthropicLLM is an adapter for Anthropic's Claude models.
//
// Implements the Agenkit LLM interface for Claude models.
// Supports both completion and streaming.
//
// Example:
//
//	llm := NewAnthropicLLM("sk-ant-...", "claude-sonnet-5-5")
//	messages := []*agenkit.Message{
//	    agenkit.NewMessage("user", "Hello!"),
//	}
//	response, err := llm.Complete(ctx, messages)
//	if err != nil {
//	    log.Fatal(err)
//	}
//	fmt.Println(response.ContentString())
//
// Streaming example:
//
//	stream, err := llm.Stream(ctx, messages)
//	if err != nil {
//	    log.Fatal(err)
//	}
//	for chunk := range stream {
//	    fmt.Print(chunk.ContentString())
//	}
//
// Provider-specific options:
//
//	response, err := llm.Complete(
//	    ctx,
//	    messages,
//	    WithMaxTokens(1024),
//	)
//
// Sampling parameters: the Anthropic API (version 2026-10-21 and later) rejects
// temperature, top_p and top_k with HTTP 400, so this adapter never sends them
// (#1071). WithTemperature and WithTopP are accepted for source compatibility
// with other providers but are ignored here; the first call that sets either
// logs a single slog.Warn per adapter instance. Omitting them yields the API
// defaults (temperature 1.0).
type AnthropicLLM struct {
	apiKey     string
	model      string
	baseURL    string
	httpClient *http.Client

	// samplingWarnOnce ensures the ignored-sampling-params warning is logged
	// at most once per adapter instance.
	samplingWarnOnce sync.Once
}

// AnthropicOption is a functional option for configuring AnthropicLLM.
type AnthropicOption func(*AnthropicLLM)

// WithBaseURL overrides the Anthropic API base URL.
//
// Use this to point at an Anthropic-compatible proxy, a corporate gateway,
// or a self-hosted inference server.
//
// Example:
//
//	llm := NewAnthropicLLM("key", "claude-sonnet-5-5", WithBaseURL("https://my-proxy.internal/v1"))
func WithBaseURL(baseURL string) AnthropicOption {
	return func(a *AnthropicLLM) {
		a.baseURL = baseURL
	}
}

// NewAnthropicLLM creates a new Anthropic LLM adapter.
//
// Parameters:
//   - apiKey: Anthropic API key
//   - model: Model identifier (e.g., "claude-sonnet-5-5")
//   - opts: Optional AnthropicOptions (e.g., WithBaseURL)
//
// Example:
//
//	llm := NewAnthropicLLM("sk-ant-...", "claude-sonnet-5-5")
//	llm := NewAnthropicLLM("key", "claude-sonnet-5-5", WithBaseURL("https://proxy.internal/v1"))
func NewAnthropicLLM(apiKey, model string, opts ...AnthropicOption) *AnthropicLLM {
	if model == "" {
		model = "claude-sonnet-5-5"
	}
	a := &AnthropicLLM{
		apiKey:     apiKey,
		model:      model,
		baseURL:    "https://api.anthropic.com/v1",
		httpClient: &http.Client{},
	}
	for _, opt := range opts {
		opt(a)
	}
	return a
}

// Model returns the model identifier.
func (a *AnthropicLLM) Model() string {
	return a.model
}

// anthropicRequest is the request structure for Anthropic's Messages API.
//
// temperature, top_p and top_k are intentionally absent: the Anthropic API
// rejects them (#1071), so they can never be serialized into a request.
type anthropicRequest struct {
	Model     string                 `json:"model"`
	Messages  []anthropicMessage     `json:"messages"`
	MaxTokens int                    `json:"max_tokens"`
	System    string                 `json:"system,omitempty"`
	Stream    bool                   `json:"stream,omitempty"`
	Extra     map[string]interface{} `json:"-"` // Not serialized directly
}

// anthropicMessage is a message in Anthropic's format.
type anthropicMessage struct {
	Role    string `json:"role"`
	Content string `json:"content"`
}

// anthropicResponse is the response structure from Anthropic's Messages API.
type anthropicResponse struct {
	ID           string                  `json:"id"`
	Type         string                  `json:"type"`
	Role         string                  `json:"role"`
	Content      []anthropicContentBlock `json:"content"`
	Model        string                  `json:"model"`
	StopReason   string                  `json:"stop_reason"`
	StopSequence *string                 `json:"stop_sequence,omitempty"`
	Usage        anthropicUsage          `json:"usage"`
}

// anthropicContentBlock represents a content block in the response.
type anthropicContentBlock struct {
	Type string `json:"type"`
	Text string `json:"text"`
}

// anthropicUsage contains token usage information.
type anthropicUsage struct {
	InputTokens  int `json:"input_tokens"`
	OutputTokens int `json:"output_tokens"`
}

// anthropicStreamEvent represents a server-sent event in the stream.
type anthropicStreamEvent struct {
	Type         string                 `json:"type"`
	Message      *anthropicResponse     `json:"message,omitempty"`
	Index        int                    `json:"index,omitempty"`
	ContentBlock *anthropicContentBlock `json:"content_block,omitempty"`
	Delta        *anthropicDelta        `json:"delta,omitempty"`
	Usage        *anthropicUsage        `json:"usage,omitempty"`
}

// anthropicDelta represents a streaming delta.
type anthropicDelta struct {
	Type       string `json:"type"`
	Text       string `json:"text,omitempty"`
	StopReason string `json:"stop_reason,omitempty"`
}

// Complete generates a completion from Claude.
//
// Parameters:
//   - ctx: Context for cancellation and deadlines
//   - messages: Conversation history as Agenkit Messages
//   - opts: Options like max_tokens. Temperature and top_p are ignored (with a
//     one-time warning) because the Anthropic API rejects them; see AnthropicLLM.
//
// Returns:
//   - Response as Agenkit Message with metadata including:
//   - model: Model used
//   - usage: Input and output token counts
//   - stop_reason: Why generation stopped
//
// Example:
//
//	messages := []*agenkit.Message{
//	    agenkit.NewMessage("system", "You are a helpful assistant."),
//	    agenkit.NewMessage("user", "What is 2+2?"),
//	}
//	response, err := llm.Complete(ctx, messages, WithMaxTokens(256))
//	if err != nil {
//	    log.Fatal(err)
//	}
//	fmt.Println(response.ContentString())
//	fmt.Printf("Usage: %+v\n", response.Metadata["usage"])
func (a *AnthropicLLM) Complete(ctx context.Context, messages []*agenkit.Message, opts ...CallOption) (*agenkit.Message, error) {
	// Build options
	options := BuildCallOptions(opts...)

	// Convert messages and extract system message
	anthropicMessages, systemMessage := a.convertMessages(messages)

	// Build request
	req := anthropicRequest{
		Model:     a.model,
		Messages:  anthropicMessages,
		MaxTokens: 4096, // Default
		System:    systemMessage,
	}

	// Apply options. Temperature and TopP are deliberately not forwarded (#1071).
	a.warnIgnoredSampling(options)
	if options.MaxTokens != nil {
		req.MaxTokens = *options.MaxTokens
	}

	// Make HTTP request
	resp, err := a.makeRequest(ctx, req)
	if err != nil {
		return nil, err
	}
	defer func() { _ = resp.Body.Close() }()

	// Parse response
	var anthropicResp anthropicResponse
	if err := json.NewDecoder(resp.Body).Decode(&anthropicResp); err != nil {
		return nil, fmt.Errorf("failed to decode response: %w", err)
	}

	// Extract content; Content field holds the text for backward compatibility.
	// When multiple blocks are present (tool_use, vision), all text blocks are joined
	// and the raw block list is stored in Metadata["content_blocks"] for consumers
	// that need the full structured response.
	var content string
	if len(anthropicResp.Content) > 0 {
		var textParts []string
		for _, block := range anthropicResp.Content {
			if block.Type == "text" && block.Text != "" {
				textParts = append(textParts, block.Text)
			}
		}
		content = strings.Join(textParts, "")
	}

	// Convert to Agenkit Message
	response := agenkit.NewMessage("agent", content)
	response.Metadata["model"] = a.model
	response.Metadata["usage"] = map[string]interface{}{
		"input_tokens":  anthropicResp.Usage.InputTokens,
		"output_tokens": anthropicResp.Usage.OutputTokens,
	}
	response.Metadata["stop_reason"] = anthropicResp.StopReason
	response.Metadata["id"] = anthropicResp.ID

	// GenAI semconv promotion (#782): gen_ai.system, gen_ai.request.model, and
	// gen_ai.response.model. anthropicResp.Model is the model the API actually
	// served, which can differ from the requested alias (e.g. "claude-sonnet-5-5"
	// resolving to a dated snapshot) — both are recorded, even when equal, so a
	// consumer can detect a mismatch instead of assuming the invariant holds.
	response.Metadata[agenkit.MetadataKeyGenAISystem] = "anthropic"
	response.Metadata[agenkit.MetadataKeyRequestModel] = a.model
	response.Metadata[agenkit.MetadataKeyResponseModel] = anthropicResp.Model

	// Store content_blocks for multimodal consumers when multiple blocks present
	if len(anthropicResp.Content) > 1 {
		blocks := make([]interface{}, len(anthropicResp.Content))
		for i, b := range anthropicResp.Content {
			blocks[i] = map[string]interface{}{
				"type": b.Type,
				"text": b.Text,
			}
		}
		response.Metadata["content_blocks"] = blocks
	}

	return response, nil
}

// Stream generates completion chunks from Claude.
//
// Parameters:
//   - ctx: Context for cancellation and deadlines
//   - messages: Conversation history as Agenkit Messages
//   - opts: Options like max_tokens. Temperature and top_p are ignored (with a
//     one-time warning) because the Anthropic API rejects them; see AnthropicLLM.
//
// Returns:
//   - Channel of Message chunks as they arrive from Claude
//   - Error if streaming cannot be initiated
//
// Example:
//
//	messages := []*agenkit.Message{
//	    agenkit.NewMessage("user", "Count to 10"),
//	}
//	stream, err := llm.Stream(ctx, messages)
//	if err != nil {
//	    log.Fatal(err)
//	}
//	for chunk := range stream {
//	    fmt.Print(chunk.ContentString())
//	}
func (a *AnthropicLLM) Stream(ctx context.Context, messages []*agenkit.Message, opts ...CallOption) (<-chan *agenkit.Message, error) {
	// Build options
	options := BuildCallOptions(opts...)

	// Convert messages
	anthropicMessages, systemMessage := a.convertMessages(messages)

	// Build request
	req := anthropicRequest{
		Model:     a.model,
		Messages:  anthropicMessages,
		MaxTokens: 4096, // Default
		System:    systemMessage,
		Stream:    true,
	}

	// Apply options. Temperature and TopP are deliberately not forwarded (#1071).
	a.warnIgnoredSampling(options)
	if options.MaxTokens != nil {
		req.MaxTokens = *options.MaxTokens
	}

	// Make HTTP request
	resp, err := a.makeRequest(ctx, req)
	if err != nil {
		return nil, err
	}

	// Create channel for messages
	messageChan := make(chan *agenkit.Message)

	// Start goroutine to read stream
	go func() {
		defer close(messageChan)
		defer func() { _ = resp.Body.Close() }()

		scanner := bufio.NewScanner(resp.Body)
		for scanner.Scan() {
			line := scanner.Text()

			// SSE format: "data: {...}"
			if !strings.HasPrefix(line, "data: ") {
				continue
			}

			// Remove "data: " prefix
			data := strings.TrimPrefix(line, "data: ")

			// Parse event
			var event anthropicStreamEvent
			if err := json.Unmarshal([]byte(data), &event); err != nil {
				continue
			}

			// Handle content_block_delta events
			if event.Type == "content_block_delta" && event.Delta != nil && event.Delta.Text != "" {
				chunk := agenkit.NewMessage("agent", event.Delta.Text)
				chunk.Metadata["streaming"] = true
				chunk.Metadata["model"] = a.model
				messageChan <- chunk
			}
		}

		if err := scanner.Err(); err != nil {
			// Send error message
			errorMsg := agenkit.NewMessage("agent", "")
			errorMsg.Metadata["error"] = err.Error()
			errorMsg.Metadata["streaming"] = true
			messageChan <- errorMsg
		}
	}()

	return messageChan, nil
}

// warnIgnoredSampling logs a one-time warning when the caller set sampling
// parameters that the Anthropic API no longer accepts. The values are dropped
// from the request; the API applies its defaults instead.
func (a *AnthropicLLM) warnIgnoredSampling(options *CallOptions) {
	if options.Temperature == nil && options.TopP == nil {
		return
	}
	a.samplingWarnOnce.Do(func() {
		slog.Warn(
			"anthropic: temperature and top_p are not supported by the Anthropic API and are ignored; "+
				"the API default sampling is used instead (see #1071)",
			"model", a.model,
		)
	})
}

// convertMessages converts Agenkit Messages to Anthropic format.
//
// Anthropic expects:
//   - role: "user" or "assistant"
//   - content: string
//
// System messages are handled separately via the system parameter.
func (a *AnthropicLLM) convertMessages(messages []*agenkit.Message) ([]anthropicMessage, string) {
	var anthropicMessages []anthropicMessage
	var systemMessage string

	for _, msg := range messages {
		// Extract system message
		if msg.Role == "system" {
			systemMessage = msg.ContentString()
			continue
		}

		// Map roles
		var role string
		if msg.Role == "user" {
			role = "user"
		} else {
			role = "assistant"
		}

		anthropicMessages = append(anthropicMessages, anthropicMessage{
			Role:    role,
			Content: msg.ContentString(),
		})
	}

	return anthropicMessages, systemMessage
}

// makeRequest makes an HTTP request to the Anthropic API.
func (a *AnthropicLLM) makeRequest(ctx context.Context, req anthropicRequest) (*http.Response, error) {
	// Marshal request body
	body, err := json.Marshal(req)
	if err != nil {
		return nil, fmt.Errorf("failed to marshal request: %w", err)
	}

	// Create HTTP request
	httpReq, err := http.NewRequestWithContext(
		ctx,
		http.MethodPost,
		fmt.Sprintf("%s/messages", a.baseURL),
		bytes.NewReader(body),
	)
	if err != nil {
		return nil, fmt.Errorf("failed to create request: %w", err)
	}

	// Set headers
	httpReq.Header.Set("Content-Type", "application/json")
	httpReq.Header.Set("x-api-key", a.apiKey)
	httpReq.Header.Set("anthropic-version", "2023-06-01")

	// Make request
	resp, err := a.httpClient.Do(httpReq)
	if err != nil {
		return nil, fmt.Errorf("anthropic api error: %w", err)
	}

	// Check status code
	if resp.StatusCode != http.StatusOK {
		body, _ := io.ReadAll(resp.Body)
		_ = resp.Body.Close()
		return nil, fmt.Errorf("anthropic api error (status %d): %s", resp.StatusCode, string(body))
	}

	return resp, nil
}

// Unwrap returns the underlying HTTP client.
//
// Returns:
//
//	The *http.Client for direct API access
//
// Example:
//
//	llm := NewAnthropicLLM("sk-ant-...", "claude-sonnet-5-5")
//	client := llm.Unwrap().(*http.Client)
//	// Use for custom requests
func (a *AnthropicLLM) Unwrap() interface{} {
	return a.httpClient
}
