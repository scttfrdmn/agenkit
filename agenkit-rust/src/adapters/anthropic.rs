//! Anthropic Claude API adapter.
//!
//! This module provides an adapter for calling Anthropic's Claude API via HTTP.
//! Supports every Claude model (Opus, Sonnet and Haiku) with both completion and streaming.
use crate::core::{Agent, AgentError, CallOptions, Message, OptionsAgent};
use async_trait::async_trait;
use futures::stream::Stream;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(feature = "native")]
use reqwest::Client;

/// Configuration for Anthropic Claude API calls.
///
/// The `temperature`, `top_p` and `top_k` fields are deprecated and ignored:
/// newer Anthropic API versions reject them with HTTP 400 even at their
/// defaults, so the adapter never sends them (#1071). Setting one to a
/// non-default value logs a `tracing` warning once, when the agent is built.
#[derive(Debug, Clone)]
pub struct AnthropicConfig {
    /// API key (required) - get from https://console.anthropic.com/
    pub api_key: String,

    /// Model to use (default: claude-sonnet-5-5, [`models::SONNET_5_5`])
    pub model: String,

    /// Maximum tokens to generate (default: 4096)
    pub max_tokens: i32,

    /// Deprecated and ignored (default: 1.0). Never sent to the API (#1071).
    #[deprecated(
        note = "ignored: the Anthropic API rejects `temperature`; it is no longer sent (#1071)"
    )]
    pub temperature: f64,

    /// Deprecated and ignored (default: 1.0). Never sent to the API (#1071).
    #[deprecated(
        note = "ignored: the Anthropic API rejects `top_p`; it is no longer sent (#1071)"
    )]
    pub top_p: f64,

    /// Deprecated and ignored (default: 5). Never sent to the API (#1071).
    #[deprecated(
        note = "ignored: the Anthropic API rejects `top_k`; it is no longer sent (#1071)"
    )]
    pub top_k: i32,

    /// API endpoint (default: Anthropic production)
    pub api_base: String,

    /// API version (default: 2023-06-01)
    pub api_version: String,

    /// Request timeout in seconds (default: 60)
    pub timeout_seconds: u64,
}

// The deprecated sampling fields still need default values (#1071).
#[allow(deprecated)]
impl Default for AnthropicConfig {
    fn default() -> Self {
        Self {
            api_key: std::env::var("ANTHROPIC_API_KEY").unwrap_or_default(),
            model: models::SONNET_5_5.to_string(),
            max_tokens: 4096,
            temperature: 1.0,
            top_p: 1.0,
            top_k: 5,
            api_base: "https://api.anthropic.com".to_string(),
            api_version: "2023-06-01".to_string(),
            timeout_seconds: 60,
        }
    }
}

/// Anthropic message format.
#[derive(Debug, Serialize)]
struct ClaudeMessage {
    role: String,
    content: String,
}

/// Anthropic messages request.
#[derive(Debug, Serialize)]
struct MessagesRequest {
    model: String,
    max_tokens: i32,
    messages: Vec<ClaudeMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream: Option<bool>,
    /// Anthropic's Messages API has no `seed` parameter at all — see
    /// `process_with`, which warns and drops `CallOptions.seed` rather than
    /// putting it here (#818). There are deliberately no `temperature`,
    /// `top_p` or `top_k` fields either: newer API versions reject them with
    /// HTTP 400 even at their defaults (#1071).
    #[serde(skip_serializing_if = "Option::is_none")]
    stop_sequences: Option<Vec<String>>,
}

/// Anthropic messages response.
#[derive(Debug, Deserialize)]
struct MessagesResponse {
    id: String,
    #[serde(rename = "type")]
    // Not consumed: present to document the wire format (#778).
    #[allow(dead_code)]
    response_type: String,
    role: String,
    content: Vec<ContentBlock>,
    model: String,
    stop_reason: Option<String>,
    usage: Usage,
}

#[derive(Debug, Deserialize)]
struct ContentBlock {
    #[serde(rename = "type")]
    // Not consumed: present to document the wire format (#778).
    #[allow(dead_code)]
    block_type: String,
    text: String,
}

#[derive(Debug, Deserialize)]
struct Usage {
    input_tokens: i32,
    output_tokens: i32,
}

/// Streaming event from Anthropic API.
#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
#[allow(dead_code)]
enum StreamEvent {
    #[serde(rename = "message_start")]
    MessageStart { message: MessageStart },
    #[serde(rename = "content_block_start")]
    ContentBlockStart {
        index: i32,
        content_block: ContentBlockStart,
    },
    #[serde(rename = "content_block_delta")]
    ContentBlockDelta { index: i32, delta: Delta },
    #[serde(rename = "content_block_stop")]
    ContentBlockStop { index: i32 },
    #[serde(rename = "message_delta")]
    MessageDelta { delta: MessageDeltaData },
    #[serde(rename = "message_stop")]
    MessageStop,
    #[serde(rename = "ping")]
    Ping,
}

#[derive(Debug, Deserialize)]
// Fields present in the API's JSON but not consumed here. Kept because they
// document the wire format and because removing them from a `Deserialize` struct
// changes what shapes are accepted. `StreamEvent` above carries the same allow.
#[allow(dead_code)]
struct MessageStart {
    id: String,
    #[serde(rename = "type")]
    message_type: String,
    role: String,
    content: Vec<Value>,
    model: String,
    usage: Usage,
}

#[derive(Debug, Deserialize)]
// Only reached via `StreamEvent::ContentBlockStart`, which this adapter skips; the
// fields document the wire format (#778).
#[allow(dead_code)]
struct ContentBlockStart {
    #[serde(rename = "type")]
    block_type: String,
    text: String,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
enum Delta {
    #[serde(rename = "text_delta")]
    TextDelta { text: String },
}

#[derive(Debug, Deserialize)]
// Only reached via `StreamEvent::MessageDelta`, which this adapter skips; the fields
// document the wire format (#778).
#[allow(dead_code)]
struct MessageDeltaData {
    stop_reason: Option<String>,
    usage: Option<Usage>,
}

/// Agent adapter for Anthropic Claude API.
///
/// This adapter wraps the Anthropic Messages API, converting Agent messages
/// to Claude API calls and responses back to Agent messages.
///
/// # Features
/// - Supports all Claude models (Opus, Sonnet, Haiku); see [`models`]
/// - Async message processing
/// - Configurable model and max tokens (sampling parameters are not sent; #1071)
/// - Error handling with typed errors
///
/// # Example
/// ```no_run
/// use agenkit::adapters::anthropic::{AnthropicAgent, AnthropicConfig};
/// use agenkit::core::{Agent, Message};
///
/// #[tokio::main]
/// async fn main() -> Result<(), Box<dyn std::error::Error>> {
///     let config = AnthropicConfig {
///         api_key: std::env::var("ANTHROPIC_API_KEY")?,
///         model: "claude-sonnet-5-5".to_string(),
///         ..Default::default()
///     };
///
///     let agent = AnthropicAgent::new(config);
///     let msg = Message::with_text("user", "What is the capital of France?");
///     let response = agent.process(msg).await?;
///
///     println!("{}", response.content_as_str().unwrap_or(""));
///     Ok(())
/// }
/// ```
pub struct AnthropicAgent {
    config: AnthropicConfig,
    /// Whether the `CallOptions` temperature/top_p warning has been emitted,
    /// so it is logged once per agent rather than on every call (#1071).
    warned_call_sampling: AtomicBool,
    #[cfg(feature = "native")]
    client: Client,
}

impl AnthropicAgent {
    /// Create a new Anthropic agent with configuration.
    ///
    /// # Arguments
    /// * `config` - Configuration including API key and model
    ///
    /// # Panics
    /// Panics if API key is empty or `max_tokens` is not positive.
    ///
    /// The deprecated `temperature`, `top_p` and `top_k` fields are not
    /// validated; a non-default value logs a warning and is ignored (#1071).
    pub fn new(config: AnthropicConfig) -> Self {
        // Validate API key
        if config.api_key.is_empty() {
            panic!("Anthropic API key cannot be empty");
        }

        // Validate max_tokens (must be positive)
        if config.max_tokens <= 0 {
            panic!("max_tokens must be positive, got {}", config.max_tokens);
        }

        Self::warn_config_sampling_ignored(&config);

        #[cfg(feature = "native")]
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(config.timeout_seconds))
            .build()
            .expect("Failed to create HTTP client");

        Self {
            config,
            warned_call_sampling: AtomicBool::new(false),
            #[cfg(feature = "native")]
            client,
        }
    }

    /// Stream completion chunks from Claude.
    ///
    /// Returns a stream of Message chunks as text arrives from the API.
    /// Note: Currently collects full response before streaming for simplicity.
    ///
    /// # Arguments
    /// * `message` - Input message to process
    ///
    /// # Returns
    /// Stream of Message chunks containing incremental text
    ///
    /// # Example
    /// ```no_run
    /// use agenkit::adapters::anthropic::{AnthropicAgent, AnthropicConfig};
    /// use agenkit::core::{Agent, Message};
    /// use futures::stream::StreamExt;
    ///
    /// #[tokio::main]
    /// async fn main() -> Result<(), Box<dyn std::error::Error>> {
    ///     let config = AnthropicConfig {
    ///         api_key: std::env::var("ANTHROPIC_API_KEY")?,
    ///         ..Default::default()
    ///     };
    ///
    ///     let agent = AnthropicAgent::new(config);
    ///     let msg = Message::with_text("user", "Count to 5");
    ///
    ///     let mut stream = agent.stream(msg).await;
    ///     while let Some(chunk) = stream.next().await {
    ///         let chunk = chunk?;
    ///         print!("{}", chunk.content_as_str().unwrap_or(""));
    ///     }
    ///     Ok(())
    /// }
    /// ```
    #[cfg(feature = "native")]
    pub async fn stream(
        &self,
        message: Message,
    ) -> Pin<Box<dyn Stream<Item = Result<Message, AgentError>> + Send>> {
        let (system, messages) = self.message_to_claude_message(&message);

        match self.stream_api_impl(messages, system).await {
            Ok(chunks) => Box::pin(futures::stream::iter(chunks.into_iter().map(Ok))),
            Err(e) => Box::pin(futures::stream::once(async move { Err(e) })),
        }
    }

    #[cfg(not(feature = "native"))]
    pub async fn stream(
        &self,
        _message: Message,
    ) -> Pin<Box<dyn Stream<Item = Result<Message, AgentError>> + Send>> {
        Box::pin(futures::stream::once(async {
            Err(AgentError::Transport(
                "Anthropic adapter requires 'native' feature for streaming".to_string(),
            ))
        }))
    }

    /// Warn that the Anthropic Messages API has no `seed` parameter.
    ///
    /// Anthropic's API has nowhere to put a sampling seed — unlike `stop`, which
    /// maps onto the real `stop_sequences` field, there is no translation to fall
    /// back to. Silently ignoring `CallOptions.seed` would recreate the #818
    /// defect this method exists to avoid: a caller who asked for reproducible
    /// sampling gets a successful call that is not reproducible, with nothing to
    /// tell them why.
    fn warn_seed_unsupported(options: &CallOptions) {
        if options.seed.is_some() {
            tracing::warn!(
                "CallOptions.seed is not supported by the Anthropic Messages API and was not sent"
            );
        }
    }

    /// Warn, once at construction, about deprecated config sampling fields.
    ///
    /// Newer Anthropic API versions reject `temperature`, `top_p` and `top_k`
    /// with HTTP 400 even at their defaults, so the adapter never sends them
    /// (#1071). A caller who set one to a non-default value would otherwise
    /// get default sampling with nothing telling them why.
    #[allow(deprecated)]
    fn warn_config_sampling_ignored(config: &AnthropicConfig) {
        let mut ignored = Vec::new();
        if (config.temperature - 1.0).abs() > f64::EPSILON {
            ignored.push("temperature");
        }
        if (config.top_p - 1.0).abs() > f64::EPSILON {
            ignored.push("top_p");
        }
        if config.top_k != 5 {
            ignored.push("top_k");
        }
        if !ignored.is_empty() {
            tracing::warn!(
                "AnthropicConfig {} is deprecated and ignored: the Anthropic API rejects \
                 sampling parameters, so they are not sent (#1071)",
                ignored.join(", ")
            );
        }
    }

    /// Warn, once per agent, that `CallOptions` temperature/top_p are ignored.
    ///
    /// Same reason as [`Self::warn_config_sampling_ignored`] (#1071). These
    /// were previously dropped silently, which is the #818 defect.
    fn warn_call_sampling_ignored(&self, options: &CallOptions) {
        if (options.temperature.is_some() || options.top_p.is_some())
            && !self.warned_call_sampling.swap(true, Ordering::Relaxed)
        {
            tracing::warn!(
                "CallOptions.temperature/top_p are not supported by the Anthropic adapter \
                 and were not sent: the Anthropic API rejects sampling parameters (#1071)"
            );
        }
    }

    /// Call Anthropic API with messages.
    #[cfg(feature = "native")]
    async fn call_api(
        &self,
        messages: Vec<ClaudeMessage>,
        system: Option<String>,
        options: &CallOptions,
    ) -> Result<MessagesResponse, AgentError> {
        Self::warn_seed_unsupported(options);
        self.warn_call_sampling_ignored(options);

        let request = MessagesRequest {
            model: self.config.model.clone(),
            max_tokens: self.config.max_tokens,
            messages,
            system,
            stream: None,
            stop_sequences: options.stop.clone(),
        };

        let url = format!("{}/v1/messages", self.config.api_base);

        let response = self
            .client
            .post(&url)
            .header("x-api-key", &self.config.api_key)
            .header("anthropic-version", &self.config.api_version)
            .header("Content-Type", "application/json")
            .json(&request)
            .send()
            .await
            .map_err(AgentError::Http)?;

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response
                .text()
                .await
                .unwrap_or_else(|_| "Unknown error".to_string());
            return Err(AgentError::Transport(format!(
                "Anthropic API error ({}): {}",
                status, error_text
            )));
        }

        response
            .json::<MessagesResponse>()
            .await
            .map_err(AgentError::Http)
    }

    /// Stream completion from Anthropic API.
    ///
    /// Returns a stream of Message chunks as they arrive from Claude.
    /// Note: Currently collects full response before streaming for simplicity.
    /// Future versions may implement true chunk-by-chunk streaming.
    ///
    /// # Arguments
    /// * `messages` - Claude-formatted messages
    /// * `system` - Optional system message
    ///
    /// # Returns
    /// Stream of Message chunks containing incremental text
    #[cfg(feature = "native")]
    async fn stream_api_impl(
        &self,
        messages: Vec<ClaudeMessage>,
        system: Option<String>,
    ) -> Result<Vec<Message>, AgentError> {
        let request = MessagesRequest {
            model: self.config.model.clone(),
            max_tokens: self.config.max_tokens,
            messages,
            system,
            stream: Some(true),
            // Streaming is not part of the OptionsAgent contract this issue is
            // about (#818); see the equivalent decision in openai.rs.
            stop_sequences: None,
        };

        let url = format!("{}/v1/messages", self.config.api_base);

        let response = self
            .client
            .post(&url)
            .header("x-api-key", &self.config.api_key)
            .header("anthropic-version", &self.config.api_version)
            .header("Content-Type", "application/json")
            .json(&request)
            .send()
            .await
            .map_err(AgentError::Http)?;

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response
                .text()
                .await
                .unwrap_or_else(|_| "Unknown error".to_string());
            return Err(AgentError::Transport(format!(
                "Anthropic API error ({}): {}",
                status, error_text
            )));
        }

        // Parse Server-Sent Events (SSE)
        let bytes = response.bytes().await.map_err(AgentError::Http)?;
        let text = String::from_utf8_lossy(&bytes);

        let mut chunks = Vec::new();

        // Parse SSE format
        for line in text.lines() {
            if let Some(data) = line.strip_prefix("data: ") {
                // Skip [DONE] marker
                if data == "[DONE]" {
                    continue;
                }

                // Parse JSON event
                // `Delta` has a single variant, so destructuring it in the outer
                // pattern is equivalent and drops both an irrefutable inner `if let`
                // and the nesting clippy flagged (#778).
                if let Ok(StreamEvent::ContentBlockDelta {
                    delta: Delta::TextDelta { text },
                    ..
                }) = serde_json::from_str::<StreamEvent>(data)
                {
                    let mut msg = Message::with_text("agent", &text);
                    msg.metadata.insert("streaming".to_string(), json!(true));
                    msg.metadata
                        .insert("model".to_string(), json!(self.config.model));
                    chunks.push(msg);
                }
            }
        }

        Ok(chunks)
    }

    /// Convert Agent message to Claude format, extracting system prompt if present.
    fn message_to_claude_message(&self, message: &Message) -> (Option<String>, Vec<ClaudeMessage>) {
        let mut system = None;
        let mut messages = Vec::new();

        if message.role == "system" {
            system = message.content_as_str().map(|s| s.to_string());
        } else {
            messages.push(ClaudeMessage {
                role: message.role.clone(),
                content: message.content_as_str().unwrap_or("").to_string(),
            });
        }

        (system, messages)
    }

    /// Convert Claude response to Agent message.
    fn response_to_message(&self, response: MessagesResponse) -> Message {
        let content = if !response.content.is_empty() {
            response.content[0].text.clone()
        } else {
            String::new()
        };

        let mut msg = Message::with_text(&response.role, &content);

        // Add metadata
        msg.metadata
            .insert("claude_message_id".to_string(), json!(response.id));
        msg.metadata
            .insert("model".to_string(), json!(response.model));
        msg.metadata.insert(
            "usage".to_string(),
            json!({
                "input_tokens": response.usage.input_tokens,
                "output_tokens": response.usage.output_tokens,
                "total_tokens": response.usage.input_tokens + response.usage.output_tokens,
            }),
        );

        if let Some(stop_reason) = response.stop_reason {
            msg.metadata
                .insert("stop_reason".to_string(), json!(stop_reason));
        }

        msg
    }
}

#[async_trait]
impl Agent for AnthropicAgent {
    fn name(&self) -> &str {
        "anthropic"
    }

    async fn process(&self, message: Message) -> Result<Message, AgentError> {
        self.process_with(message, &CallOptions::new()).await
    }

    fn capabilities(&self) -> Vec<String> {
        vec![
            "llm".to_string(),
            "text-generation".to_string(),
            "anthropic".to_string(),
            "claude".to_string(),
        ]
    }

    fn as_options_agent(&self) -> Option<&dyn OptionsAgent> {
        Some(self)
    }
}

#[async_trait]
impl OptionsAgent for AnthropicAgent {
    #[cfg(feature = "native")]
    async fn process_with(
        &self,
        message: Message,
        options: &CallOptions,
    ) -> Result<Message, AgentError> {
        let (system, messages) = self.message_to_claude_message(&message);
        let response = self.call_api(messages, system, options).await?;
        Ok(self.response_to_message(response))
    }

    #[cfg(not(feature = "native"))]
    async fn process_with(
        &self,
        _message: Message,
        _options: &CallOptions,
    ) -> Result<Message, AgentError> {
        Err(AgentError::Transport(
            "Anthropic adapter requires 'native' feature".to_string(),
        ))
    }
}

/// Claude model IDs (November 2026).
pub mod models {
    /// Claude Sonnet 5.5 - the current Sonnet and the adapter's default (#1149).
    pub const SONNET_5_5: &str = "claude-sonnet-5-5";

    /// Claude Haiku 5.5 - the current Haiku: fast and low-cost.
    pub const HAIKU_5_5: &str = "claude-haiku-5-5";

    /// Claude Opus 5.5 - the current Opus.
    pub const OPUS_5_5: &str = "claude-opus-5-5";

    /// Claude Sonnet 4 (retired 2026-06-15).
    #[deprecated(note = "Claude Sonnet 4 was retired on 2026-06-15; use `SONNET_5_5` (#1149)")]
    pub const SONNET_4: &str = "claude-sonnet-4-20250514";

    /// Claude 3.5 Sonnet v2 (retired 2025-10-28).
    #[deprecated(note = "Claude 3.5 Sonnet was retired on 2025-10-28; use `SONNET_5_5` (#1149)")]
    pub const SONNET_3_5_V2: &str = "claude-3-5-sonnet-20241022";

    /// Claude 3.5 Sonnet (retired 2025-10-28).
    #[deprecated(note = "Claude 3.5 Sonnet was retired on 2025-10-28; use `SONNET_5_5` (#1149)")]
    pub const SONNET_3_5: &str = "claude-3-5-sonnet-20240620";

    /// Claude 3.5 Haiku (retired 2026-02-19).
    #[deprecated(note = "Claude 3.5 Haiku was retired on 2026-02-19; use `HAIKU_5_5` (#1149)")]
    pub const HAIKU_3_5: &str = "claude-3-5-haiku-20241022";

    /// Claude 3 Opus (retired 2026-01-05).
    #[deprecated(note = "Claude 3 Opus was retired on 2026-01-05; use `OPUS_5_5` (#1149)")]
    pub const OPUS_3: &str = "claude-3-opus-20240229";
}

#[cfg(all(test, feature = "native"))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_anthropic_agent_creation() {
        let config = AnthropicConfig {
            api_key: "test-key".to_string(),
            ..Default::default()
        };

        let agent = AnthropicAgent::new(config);
        assert_eq!(agent.name(), "anthropic");
    }

    #[tokio::test]
    async fn test_anthropic_agent_capabilities() {
        let config = AnthropicConfig {
            api_key: "test-key".to_string(),
            ..Default::default()
        };

        let agent = AnthropicAgent::new(config);
        let caps = agent.capabilities();
        assert!(caps.contains(&"llm".to_string()));
        assert!(caps.contains(&"claude".to_string()));
    }

    #[test]
    #[allow(deprecated)]
    fn test_default_config_values() {
        let config = AnthropicConfig::default();
        assert_eq!(config.model, "claude-sonnet-5-5");
        assert_eq!(config.model, models::SONNET_5_5);
        assert_eq!(config.max_tokens, 4096);
        assert!((config.temperature - 1.0).abs() < f64::EPSILON);
        assert_eq!(config.api_version, "2023-06-01");
    }

    #[test]
    fn test_model_constants() {
        assert_eq!(models::SONNET_5_5, "claude-sonnet-5-5");
        assert_eq!(models::HAIKU_5_5, "claude-haiku-5-5");
        assert_eq!(models::OPUS_5_5, "claude-opus-5-5");
    }

    /// The retired IDs stay public, deprecated, with their values unchanged (#1149).
    #[test]
    #[allow(deprecated)]
    fn test_retired_model_constants_keep_their_values() {
        assert_eq!(models::SONNET_4, "claude-sonnet-4-20250514");
        assert_eq!(models::SONNET_3_5_V2, "claude-3-5-sonnet-20241022");
        assert_eq!(models::SONNET_3_5, "claude-3-5-sonnet-20240620");
        assert_eq!(models::HAIKU_3_5, "claude-3-5-haiku-20241022");
        assert_eq!(models::OPUS_3, "claude-3-opus-20240229");
    }

    #[tokio::test]
    async fn test_successful_completion() {
        let mut server = mockito::Server::new_async().await;

        let mock = server
            .mock("POST", "/v1/messages")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "id": "msg_test123",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": "Paris is the capital of France."}],
                "model": "claude-sonnet-5-5",
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 15, "output_tokens": 10}
            }"#,
            )
            .create_async()
            .await;

        let config = AnthropicConfig {
            api_key: "test-key".to_string(),
            api_base: server.url(),
            ..Default::default()
        };
        let agent = AnthropicAgent::new(config);
        let msg = Message::with_text("user", "What is the capital of France?");
        let response = agent.process(msg).await.unwrap();

        assert!(response.content_as_str().unwrap_or("").contains("Paris"));
        assert_eq!(response.metadata["model"], "claude-sonnet-5-5");
        assert!(response.metadata.contains_key("stop_reason"));
        assert!(response.metadata.contains_key("usage"));
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn test_auth_error_handling() {
        let mut server = mockito::Server::new_async().await;

        let mock = server
            .mock("POST", "/v1/messages")
            .with_status(401)
            .with_body(
                r#"{"error": {"type": "authentication_error", "message": "Invalid API key"}}"#,
            )
            .create_async()
            .await;

        let config = AnthropicConfig {
            api_key: "invalid-key".to_string(),
            api_base: server.url(),
            ..Default::default()
        };
        let agent = AnthropicAgent::new(config);
        let msg = Message::with_text("user", "hello");
        assert!(agent.process(msg).await.is_err());
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn test_rate_limit_error_handling() {
        let mut server = mockito::Server::new_async().await;

        let mock = server
            .mock("POST", "/v1/messages")
            .with_status(429)
            .with_body(
                r#"{"error": {"type": "rate_limit_error", "message": "Rate limit exceeded"}}"#,
            )
            .create_async()
            .await;

        let config = AnthropicConfig {
            api_key: "test-key".to_string(),
            api_base: server.url(),
            ..Default::default()
        };
        let agent = AnthropicAgent::new(config);
        let msg = Message::with_text("user", "hello");
        assert!(agent.process(msg).await.is_err());
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn test_response_metadata_fields() {
        let mut server = mockito::Server::new_async().await;

        server
            .mock("POST", "/v1/messages")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "id": "msg_abc",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": "42"}],
                "model": "claude-sonnet-5-5",
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 5, "output_tokens": 2}
            }"#,
            )
            .create_async()
            .await;

        let config = AnthropicConfig {
            api_key: "test-key".to_string(),
            api_base: server.url(),
            ..Default::default()
        };
        let agent = AnthropicAgent::new(config);
        let response = agent
            .process(Message::with_text("user", "What is 6*7?"))
            .await
            .unwrap();

        assert!(response.metadata.contains_key("claude_message_id"));
        assert!(response.metadata.contains_key("model"));
        assert!(response.metadata.contains_key("usage"));
        assert!(response.metadata.contains_key("stop_reason"));

        // Verify usage fields
        let usage = &response.metadata["usage"];
        assert!(usage.get("input_tokens").is_some());
        assert!(usage.get("output_tokens").is_some());
    }

    #[tokio::test]
    async fn test_system_message_handling() {
        let mut server = mockito::Server::new_async().await;

        server
            .mock("POST", "/v1/messages")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "id": "msg_sys",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": "I am a helpful assistant."}],
                "model": "claude-sonnet-5-5",
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 20, "output_tokens": 8}
            }"#,
            )
            .create_async()
            .await;

        let config = AnthropicConfig {
            api_key: "test-key".to_string(),
            api_base: server.url(),
            ..Default::default()
        };
        let agent = AnthropicAgent::new(config);
        // System messages are handled by mapping role
        let msg = Message::with_text("system", "You are a helpful assistant.");
        // System messages are extracted separately, not passed as user messages
        let response = agent.process(msg).await.unwrap();
        assert!(!response.content_as_str().unwrap_or("").is_empty());
    }

    #[tokio::test]
    async fn test_process_with_forwards_stop_as_stop_sequences() {
        // #818: CallOptions.stop must reach the wire as stop_sequences, the
        // Anthropic Messages API's real field name.
        let mut server = mockito::Server::new_async().await;

        let mock = server
            .mock("POST", "/v1/messages")
            .match_body(mockito::Matcher::PartialJson(json!({
                "stop_sequences": ["\n", "END"],
            })))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "id": "msg_stop",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": "ok"}],
                "model": "claude-sonnet-5-5",
                "stop_reason": "stop_sequence",
                "usage": {"input_tokens": 1, "output_tokens": 1}
            }"#,
            )
            .create_async()
            .await;

        let config = AnthropicConfig {
            api_key: "test-key".to_string(),
            api_base: server.url(),
            ..Default::default()
        };
        let agent = AnthropicAgent::new(config);
        let options = CallOptions::new().with_stop(vec!["\n".to_string(), "END".to_string()]);

        let response = agent
            .process_with(Message::with_text("user", "hello"), &options)
            .await
            .unwrap();

        assert_eq!(response.content_as_str(), Some("ok"));
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn test_process_with_drops_seed_without_sending_it() {
        // #818: Anthropic's Messages API has no seed parameter. A caller who sets
        // CallOptions.seed must not get an error and must not have a "seed" key
        // silently invented in the request either — this proves it's dropped, not
        // sent, without crashing (the warning itself is not independently
        // asserted here; matching on absence in the actual request body is the
        // part that catches a regression that starts sending it wrong).
        let mut server = mockito::Server::new_async().await;

        let mock = server
            .mock("POST", "/v1/messages")
            .match_request(|request| {
                let body = request.utf8_lossy_body().unwrap_or_default();
                !body.contains("\"seed\"")
            })
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "id": "msg_noseed",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": "ok"}],
                "model": "claude-sonnet-5-5",
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 1, "output_tokens": 1}
            }"#,
            )
            .create_async()
            .await;

        let config = AnthropicConfig {
            api_key: "test-key".to_string(),
            api_base: server.url(),
            ..Default::default()
        };
        let agent = AnthropicAgent::new(config);
        let options = CallOptions::new().with_seed(42);

        let response = agent
            .process_with(Message::with_text("user", "hello"), &options)
            .await
            .unwrap();

        assert_eq!(response.content_as_str(), Some("ok"));
        mock.assert_async().await;
    }

    #[tokio::test]
    #[allow(deprecated)]
    async fn test_sampling_params_never_sent_even_when_set() {
        // #1071: newer Anthropic API versions reject temperature/top_p/top_k with
        // HTTP 400 even at their defaults. Non-default config values and
        // CallOptions sampling values must be ignored (with a warning), never
        // sent, and must not panic — including values the old validation
        // rejected.
        let mut server = mockito::Server::new_async().await;

        let mock = server
            .mock("POST", "/v1/messages")
            .match_request(|request| {
                let body = request.utf8_lossy_body().unwrap_or_default();
                !body.contains("\"temperature\"")
                    && !body.contains("\"top_p\"")
                    && !body.contains("\"top_k\"")
            })
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "id": "msg_nosampling",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": "ok"}],
                "model": "claude-sonnet-5-5",
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 1, "output_tokens": 1}
            }"#,
            )
            .expect(3)
            .create_async()
            .await;

        let config = AnthropicConfig {
            api_key: "test-key".to_string(),
            api_base: server.url(),
            temperature: 3.0,
            top_p: 0.5,
            top_k: 0,
            ..Default::default()
        };
        let agent = AnthropicAgent::new(config);
        let options = CallOptions::new().with_temperature(0.2).with_top_p(0.9);

        // Twice with options (the second exercises the warn-once path), once without.
        for opts in [&options, &options, &CallOptions::new()] {
            let response = agent
                .process_with(Message::with_text("user", "hello"), opts)
                .await
                .unwrap();
            assert_eq!(response.content_as_str(), Some("ok"));
        }
        mock.assert_async().await;
    }
}
