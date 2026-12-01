//! OpenAI API adapter.
//!
//! This module provides an adapter for calling OpenAI's GPT API via HTTP.
//! Supports GPT-6 Luna (the default), GPT-4o and other OpenAI chat models.
use crate::core::{Agent, AgentError, CallOptions, Message, OptionsAgent};
use async_trait::async_trait;
use futures::Stream;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::pin::Pin;

#[cfg(feature = "native")]
use reqwest::Client;

/// Configuration for OpenAI API calls.
#[derive(Debug, Clone)]
pub struct OpenAIConfig {
    /// API key (required) - get from https://platform.openai.com/api-keys
    pub api_key: String,

    /// Model to use (default: gpt-4o, [`models::GPT_4O`])
    pub model: String,

    /// Maximum tokens to generate (default: 4096)
    pub max_tokens: i32,

    /// Temperature 0-2 (default: 0.7)
    pub temperature: f64,

    /// Top P sampling (default: 1.0)
    pub top_p: f64,

    /// Frequency penalty -2.0 to 2.0 (default: 0.0)
    pub frequency_penalty: f64,

    /// Presence penalty -2.0 to 2.0 (default: 0.0)
    pub presence_penalty: f64,

    /// API endpoint (default: OpenAI production)
    pub api_base: String,

    /// Request timeout in seconds (default: 60)
    pub timeout_seconds: u64,
}

impl Default for OpenAIConfig {
    fn default() -> Self {
        Self {
            api_key: std::env::var("OPENAI_API_KEY").unwrap_or_default(),
            model: models::GPT_4O.to_string(),
            max_tokens: 4096,
            temperature: 0.7,
            top_p: 1.0,
            frequency_penalty: 0.0,
            presence_penalty: 0.0,
            api_base: "https://api.openai.com".to_string(),
            timeout_seconds: 60,
        }
    }
}

/// OpenAI chat completion request message.
#[derive(Debug, Serialize)]
struct ChatMessage {
    role: String,
    content: String,
}

/// OpenAI chat completion request.
#[derive(Debug, Serialize)]
struct ChatCompletionRequest {
    model: String,
    messages: Vec<ChatMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    frequency_penalty: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    presence_penalty: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    seed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop: Option<Vec<String>>,
}

/// OpenAI chat completion response.
#[derive(Debug, Deserialize)]
struct ChatCompletionResponse {
    id: String,
    model: String,
    choices: Vec<Choice>,
    usage: Usage,
}

#[derive(Debug, Deserialize)]
struct Choice {
    message: ResponseMessage,
    finish_reason: String,
}

#[derive(Debug, Deserialize)]
struct ResponseMessage {
    role: String,
    content: String,
}

#[derive(Debug, Deserialize)]
struct Usage {
    prompt_tokens: i32,
    completion_tokens: i32,
    total_tokens: i32,
}

/// Agent adapter for OpenAI API.
///
/// This adapter wraps the OpenAI Chat Completions API, converting Agent messages
/// to OpenAI API calls and responses back to Agent messages.
///
/// # Features
/// - Supports all OpenAI chat models; see [`models`]
/// - Async message processing
/// - Configurable temperature, top_p, and penalties
/// - Error handling with typed errors
///
/// # Example
/// ```no_run
/// use agenkit::adapters::openai::{OpenAIAgent, OpenAIConfig};
/// use agenkit::core::{Agent, Message};
///
/// #[tokio::main]
/// async fn main() -> Result<(), Box<dyn std::error::Error>> {
///     let config = OpenAIConfig {
///         api_key: std::env::var("OPENAI_API_KEY")?,
///         model: "gpt-4o".to_string(),
///         ..Default::default()
///     };
///
///     let agent = OpenAIAgent::new(config);
///     let msg = Message::with_text("user", "What is the capital of France?");
///     let response = agent.process(msg).await?;
///
///     println!("{}", response.content_as_str().unwrap_or(""));
///     Ok(())
/// }
/// ```
pub struct OpenAIAgent {
    config: OpenAIConfig,
    #[cfg(feature = "native")]
    client: Client,
}

impl OpenAIAgent {
    /// Create a new OpenAI agent with configuration.
    ///
    /// # Arguments
    /// * `config` - Configuration including API key and model
    ///
    /// # Panics
    /// Panics if API key is empty or if parameters are out of valid range
    pub fn new(config: OpenAIConfig) -> Self {
        // Validate API key
        if config.api_key.is_empty() {
            panic!("OpenAI API key cannot be empty");
        }

        // Validate temperature (0-2)
        if !(0.0..=2.0).contains(&config.temperature) {
            panic!(
                "temperature must be between 0 and 2, got {}",
                config.temperature
            );
        }

        // Validate max_tokens (must be positive)
        if config.max_tokens <= 0 {
            panic!("max_tokens must be positive, got {}", config.max_tokens);
        }

        // Validate top_p (0-1)
        if !(0.0..=1.0).contains(&config.top_p) {
            panic!("top_p must be between 0 and 1, got {}", config.top_p);
        }

        // Validate frequency_penalty (-2 to 2)
        if !(-2.0..=2.0).contains(&config.frequency_penalty) {
            panic!(
                "frequency_penalty must be between -2 and 2, got {}",
                config.frequency_penalty
            );
        }

        // Validate presence_penalty (-2 to 2)
        if !(-2.0..=2.0).contains(&config.presence_penalty) {
            panic!(
                "presence_penalty must be between -2 and 2, got {}",
                config.presence_penalty
            );
        }

        #[cfg(feature = "native")]
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(config.timeout_seconds))
            .build()
            .expect("Failed to create HTTP client");

        Self {
            config,
            #[cfg(feature = "native")]
            client,
        }
    }

    /// Call OpenAI API with messages.
    #[cfg(feature = "native")]
    async fn call_api(
        &self,
        messages: Vec<ChatMessage>,
        options: &CallOptions,
    ) -> Result<ChatCompletionResponse, AgentError> {
        let mut request = ChatCompletionRequest {
            model: self.config.model.clone(),
            messages,
            max_tokens: Some(self.config.max_tokens),
            temperature: None,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            seed: options.seed,
            stop: options.stop.clone(),
        };

        // Only include optional parameters if not default
        if (self.config.temperature - 0.7).abs() > f64::EPSILON {
            request.temperature = Some(self.config.temperature);
        }
        if (self.config.top_p - 1.0).abs() > f64::EPSILON {
            request.top_p = Some(self.config.top_p);
        }
        if self.config.frequency_penalty.abs() > f64::EPSILON {
            request.frequency_penalty = Some(self.config.frequency_penalty);
        }
        if self.config.presence_penalty.abs() > f64::EPSILON {
            request.presence_penalty = Some(self.config.presence_penalty);
        }

        let url = format!("{}/v1/chat/completions", self.config.api_base);

        let response = self
            .client
            .post(&url)
            .header("Authorization", format!("Bearer {}", self.config.api_key))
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
                "OpenAI API error ({}): {}",
                status, error_text
            )));
        }

        response
            .json::<ChatCompletionResponse>()
            .await
            .map_err(AgentError::Http)
    }

    /// Convert Agent message to OpenAI format.
    fn message_to_chat_message(&self, message: &Message) -> ChatMessage {
        ChatMessage {
            role: message.role.clone(),
            content: message.content_as_str().unwrap_or("").to_string(),
        }
    }

    /// Convert OpenAI response to Agent message.
    fn response_to_message(&self, response: ChatCompletionResponse) -> Message {
        let content = if !response.choices.is_empty() {
            response.choices[0].message.content.clone()
        } else {
            String::new()
        };

        let role = if !response.choices.is_empty() {
            response.choices[0].message.role.clone()
        } else {
            "assistant".to_string()
        };

        let mut msg = Message::with_text(&role, &content);

        // Add metadata
        msg.metadata
            .insert("openai_message_id".to_string(), json!(response.id));
        msg.metadata
            .insert("model".to_string(), json!(response.model));
        msg.metadata.insert(
            "usage".to_string(),
            json!({
                "prompt_tokens": response.usage.prompt_tokens,
                "completion_tokens": response.usage.completion_tokens,
                "total_tokens": response.usage.total_tokens,
            }),
        );

        if !response.choices.is_empty() {
            msg.metadata.insert(
                "finish_reason".to_string(),
                json!(response.choices[0].finish_reason),
            );
        }

        msg
    }

    /// Stream completion from OpenAI API.
    ///
    /// Returns a stream of Message chunks as they arrive from the API.
    #[cfg(feature = "native")]
    pub async fn stream(
        &self,
        message: Message,
    ) -> Pin<Box<dyn Stream<Item = Result<Message, AgentError>> + Send>> {
        let chat_message = self.message_to_chat_message(&message);

        match self.stream_api_impl(vec![chat_message]).await {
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
                "OpenAI adapter requires 'native' feature for streaming".to_string(),
            ))
        }))
    }

    /// Internal streaming implementation.
    ///
    /// Does not take `&CallOptions`: `stream()` is not part of the `Agent`/
    /// `OptionsAgent` contract this issue is about (#818 is scoped to `process`/
    /// `process_with`), and threading per-call options through the SSE path here
    /// would duplicate the same seed/stop wiring `call_api` already has for no
    /// caller that can reach it today.
    #[cfg(feature = "native")]
    async fn stream_api_impl(
        &self,
        messages: Vec<ChatMessage>,
    ) -> Result<Vec<Message>, AgentError> {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(self.config.timeout_seconds))
            .build()
            .map_err(|e| AgentError::Transport(e.to_string()))?;

        let mut request_body = serde_json::to_value(&ChatCompletionRequest {
            model: self.config.model.clone(),
            messages,
            max_tokens: Some(self.config.max_tokens),
            temperature: Some(self.config.temperature),
            top_p: Some(self.config.top_p),
            frequency_penalty: Some(self.config.frequency_penalty),
            presence_penalty: Some(self.config.presence_penalty),
            seed: None,
            stop: None,
        })?;

        // Add stream parameter
        request_body["stream"] = json!(true);

        let response = client
            .post(format!("{}/v1/chat/completions", self.config.api_base))
            .header("Authorization", format!("Bearer {}", self.config.api_key))
            .header("Content-Type", "application/json")
            .json(&request_body)
            .send()
            .await
            .map_err(|e| AgentError::Transport(e.to_string()))?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(AgentError::Transport(format!(
                "OpenAI API error ({}): {}",
                status, body
            )));
        }

        // Collect full response body first (pseudo-streaming)
        let body = response
            .text()
            .await
            .map_err(|e| AgentError::Transport(e.to_string()))?;

        // Parse SSE stream
        let mut chunks = Vec::new();
        for line in body.lines() {
            if line.is_empty() || !line.starts_with("data: ") {
                continue;
            }

            let json_str = &line[6..]; // Skip "data: "

            if json_str == "[DONE]" {
                break;
            }

            let chunk_json: Value = serde_json::from_str(json_str)?;

            // Extract text from choices[0].delta.content
            if let Some(choices) = chunk_json["choices"].as_array() {
                if let Some(choice) = choices.first() {
                    if let Some(delta) = choice["delta"].as_object() {
                        if let Some(content) = delta.get("content") {
                            if let Some(text) = content.as_str() {
                                let mut msg = Message::with_text("assistant", text);
                                msg.metadata.insert("streaming".to_string(), json!(true));
                                chunks.push(msg);
                            }
                        }
                    }
                }
            }
        }

        Ok(chunks)
    }
}

#[async_trait]
impl Agent for OpenAIAgent {
    fn name(&self) -> &str {
        "openai"
    }

    async fn process(&self, message: Message) -> Result<Message, AgentError> {
        self.process_with(message, &CallOptions::new()).await
    }

    fn capabilities(&self) -> Vec<String> {
        vec![
            "llm".to_string(),
            "text-generation".to_string(),
            "openai".to_string(),
        ]
    }

    fn as_options_agent(&self) -> Option<&dyn OptionsAgent> {
        Some(self)
    }
}

#[async_trait]
impl OptionsAgent for OpenAIAgent {
    #[cfg(feature = "native")]
    async fn process_with(
        &self,
        message: Message,
        options: &CallOptions,
    ) -> Result<Message, AgentError> {
        let chat_message = self.message_to_chat_message(&message);
        let response = self.call_api(vec![chat_message], options).await?;
        Ok(self.response_to_message(response))
    }

    #[cfg(not(feature = "native"))]
    async fn process_with(
        &self,
        _message: Message,
        _options: &CallOptions,
    ) -> Result<Message, AgentError> {
        Err(AgentError::Transport(
            "OpenAI adapter requires 'native' feature".to_string(),
        ))
    }
}

/// OpenAI model IDs (November 2026).
pub mod models {
    /// GPT-6 Luna - OpenAI's listed replacement for GPT-4o, and the default from
    /// v0.92.8 (#1190). It is a reasoning model: this adapter still sends
    /// `max_tokens` and `temperature`, which it may reject.
    pub const GPT_6_LUNA: &str = "gpt-6-luna";

    /// GPT-4 - High capability, 8k context
    pub const GPT_4: &str = "gpt-4";

    /// GPT-4o - the adapter's default until v0.92.8 (#1190). OpenAI shuts it
    /// down on 2027-01-14.
    pub const GPT_4O: &str = "gpt-4o";

    /// GPT-4o Mini - Fast and affordable
    pub const GPT_4O_MINI: &str = "gpt-4o-mini";

    /// GPT-4 Turbo (shut down 2026-10-23).
    #[deprecated(note = "OpenAI shut gpt-4-turbo down on 2026-10-23; use `GPT_4O` (#1149)")]
    pub const GPT_4_TURBO: &str = "gpt-4-turbo";

    /// GPT-3.5 Turbo (shut down 2026-10-23).
    #[deprecated(note = "OpenAI shut gpt-3.5-turbo down on 2026-10-23; use `GPT_4O` (#1149)")]
    pub const GPT_3_5_TURBO: &str = "gpt-3.5-turbo";
}

#[cfg(all(test, feature = "native"))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_openai_agent_creation() {
        let config = OpenAIConfig {
            api_key: "test-key".to_string(),
            ..Default::default()
        };

        let agent = OpenAIAgent::new(config);
        assert_eq!(agent.name(), "openai");
    }

    #[tokio::test]
    async fn test_openai_agent_capabilities() {
        let config = OpenAIConfig {
            api_key: "test-key".to_string(),
            ..Default::default()
        };

        let agent = OpenAIAgent::new(config);
        let caps = agent.capabilities();
        assert!(caps.contains(&"llm".to_string()));
        assert!(caps.contains(&"openai".to_string()));
    }

    #[test]
    fn test_default_config_values() {
        let config = OpenAIConfig::default();
        assert_eq!(config.model, "gpt-4o");
        assert_eq!(config.model, models::GPT_4O);
        assert_eq!(config.max_tokens, 4096);
        assert!((config.temperature - 0.7).abs() < f64::EPSILON);
    }

    /// The retired and deprecated IDs stay public, deprecated, with their
    /// values unchanged (#1149).
    #[test]
    #[allow(deprecated)]
    fn test_model_constants() {
        assert_eq!(models::GPT_6_LUNA, "gpt-6-luna");
        assert_eq!(models::GPT_4O, "gpt-4o");
        assert_eq!(models::GPT_4_TURBO, "gpt-4-turbo");
        assert_eq!(models::GPT_3_5_TURBO, "gpt-3.5-turbo");
    }

    #[tokio::test]
    async fn test_successful_completion() {
        let mut server = mockito::Server::new_async().await;

        let mock = server
            .mock("POST", "/v1/chat/completions")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "id": "chatcmpl-test123",
                "object": "chat.completion",
                "model": "gpt-6-luna",
                "choices": [{
                    "message": {"role": "assistant", "content": "Paris is the capital of France."},
                    "finish_reason": "stop",
                    "index": 0
                }],
                "usage": {
                    "prompt_tokens": 15,
                    "completion_tokens": 10,
                    "total_tokens": 25
                }
            }"#,
            )
            .create_async()
            .await;

        let config = OpenAIConfig {
            api_key: "test-key".to_string(),
            api_base: server.url(),
            ..Default::default()
        };
        let agent = OpenAIAgent::new(config);
        let msg = Message::with_text("user", "What is the capital of France?");
        let response = agent.process(msg).await.unwrap();

        assert!(response.content_as_str().unwrap_or("").contains("Paris"));
        assert!(response.metadata.contains_key("model"));
        assert!(response.metadata.contains_key("finish_reason"));
        assert!(response.metadata.contains_key("usage"));
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn test_auth_error_handling() {
        let mut server = mockito::Server::new_async().await;

        let mock = server
            .mock("POST", "/v1/chat/completions")
            .with_status(401)
            .with_body(r#"{"error": {"type": "invalid_api_key", "message": "Invalid API key"}}"#)
            .create_async()
            .await;

        let config = OpenAIConfig {
            api_key: "invalid-key".to_string(),
            api_base: server.url(),
            ..Default::default()
        };
        let agent = OpenAIAgent::new(config);
        let msg = Message::with_text("user", "hello");
        assert!(agent.process(msg).await.is_err());
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn test_rate_limit_error_handling() {
        let mut server = mockito::Server::new_async().await;

        let mock = server
            .mock("POST", "/v1/chat/completions")
            .with_status(429)
            .with_body(
                r#"{"error": {"type": "rate_limit_exceeded", "message": "Rate limit exceeded"}}"#,
            )
            .create_async()
            .await;

        let config = OpenAIConfig {
            api_key: "test-key".to_string(),
            api_base: server.url(),
            ..Default::default()
        };
        let agent = OpenAIAgent::new(config);
        let msg = Message::with_text("user", "hello");
        assert!(agent.process(msg).await.is_err());
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn test_response_metadata_fields() {
        let mut server = mockito::Server::new_async().await;

        server
            .mock("POST", "/v1/chat/completions")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "id": "chatcmpl-abc",
                "object": "chat.completion",
                "model": "gpt-6-luna",
                "choices": [{
                    "message": {"role": "assistant", "content": "42"},
                    "finish_reason": "stop",
                    "index": 0
                }],
                "usage": {"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7}
            }"#,
            )
            .create_async()
            .await;

        let config = OpenAIConfig {
            api_key: "test-key".to_string(),
            api_base: server.url(),
            ..Default::default()
        };
        let agent = OpenAIAgent::new(config);
        let response = agent
            .process(Message::with_text("user", "What is 6*7?"))
            .await
            .unwrap();

        assert!(response.metadata.contains_key("openai_message_id"));
        assert!(response.metadata.contains_key("model"));
        assert!(response.metadata.contains_key("usage"));
        assert!(response.metadata.contains_key("finish_reason"));

        let usage = &response.metadata["usage"];
        assert!(usage.get("prompt_tokens").is_some());
        assert!(usage.get("completion_tokens").is_some());
        assert!(usage.get("total_tokens").is_some());
    }

    #[tokio::test]
    async fn test_message_response_role() {
        let mut server = mockito::Server::new_async().await;

        server
            .mock("POST", "/v1/chat/completions")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "id": "chatcmpl-role",
                "object": "chat.completion",
                "model": "gpt-6-luna",
                "choices": [{
                    "message": {"role": "assistant", "content": "Hello!"},
                    "finish_reason": "stop",
                    "index": 0
                }],
                "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}
            }"#,
            )
            .create_async()
            .await;

        let config = OpenAIConfig {
            api_key: "test-key".to_string(),
            api_base: server.url(),
            ..Default::default()
        };
        let agent = OpenAIAgent::new(config);
        let response = agent
            .process(Message::with_text("user", "Hello"))
            .await
            .unwrap();
        assert_eq!(response.role, "assistant");
    }

    #[tokio::test]
    async fn test_process_with_forwards_seed_and_stop() {
        // #818: seed/stop must reach the outgoing request body, not just live on
        // CallOptions. mockito's PartialJson matcher makes the mock itself the
        // assertion: if seed/stop are missing from the body, the mock never
        // matches and the call fails with a 501, not a passing "success".
        let mut server = mockito::Server::new_async().await;

        let mock = server
            .mock("POST", "/v1/chat/completions")
            .match_body(mockito::Matcher::PartialJson(json!({
                "seed": 42,
                "stop": ["\n", "END"],
            })))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "id": "chatcmpl-seeded",
                "object": "chat.completion",
                "model": "gpt-6-luna",
                "choices": [{
                    "message": {"role": "assistant", "content": "ok"},
                    "finish_reason": "stop",
                    "index": 0
                }],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
            }"#,
            )
            .create_async()
            .await;

        let config = OpenAIConfig {
            api_key: "test-key".to_string(),
            api_base: server.url(),
            ..Default::default()
        };
        let agent = OpenAIAgent::new(config);
        let options = CallOptions::new()
            .with_seed(42)
            .with_stop(vec!["\n".to_string(), "END".to_string()]);

        let response = agent
            .process_with(Message::with_text("user", "hello"), &options)
            .await
            .unwrap();

        assert_eq!(response.content_as_str(), Some("ok"));
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn test_process_does_not_forward_seed_or_stop_when_unset() {
        // The counterpart to the forwarding test: an empty CallOptions (the path
        // `process()` takes) must not send seed/stop keys at all.
        let mut server = mockito::Server::new_async().await;

        let mock = server
            .mock("POST", "/v1/chat/completions")
            .match_request(|request| {
                let body = request.utf8_lossy_body().unwrap_or_default();
                !body.contains("\"seed\"") && !body.contains("\"stop\"")
            })
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "id": "chatcmpl-noopts",
                "object": "chat.completion",
                "model": "gpt-6-luna",
                "choices": [{
                    "message": {"role": "assistant", "content": "ok"},
                    "finish_reason": "stop",
                    "index": 0
                }],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
            }"#,
            )
            .create_async()
            .await;

        let config = OpenAIConfig {
            api_key: "test-key".to_string(),
            api_base: server.url(),
            ..Default::default()
        };
        let agent = OpenAIAgent::new(config);

        let response = agent
            .process(Message::with_text("user", "hello"))
            .await
            .unwrap();

        assert_eq!(response.content_as_str(), Some("ok"));
        mock.assert_async().await;
    }
}
