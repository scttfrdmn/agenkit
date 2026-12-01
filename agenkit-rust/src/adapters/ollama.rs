//! Ollama API adapter.
//!
//! This module provides an adapter for calling Ollama's local LLM API.
//! Supports all Ollama models including Llama, Mistral, and others.
use crate::adapters::METADATA_KEY_GEN_AI_SYSTEM;
use crate::core::{Agent, AgentError, CallOptions, Message, OptionsAgent};
use async_trait::async_trait;
use futures::Stream;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::pin::Pin;

#[cfg(feature = "native")]
use reqwest::Client;

/// The [`METADATA_KEY_GEN_AI_SYSTEM`] value on every Ollama response. It is
/// one of the [`FREE_SYSTEMS`](crate::budget::FREE_SYSTEMS), so a
/// [`BudgetLimiter`](crate::budget::BudgetLimiter) records Ollama calls at $0
/// (#1148).
pub const GEN_AI_SYSTEM: &str = "ollama";

/// Configuration for Ollama API calls.
#[derive(Debug, Clone)]
pub struct OllamaConfig {
    /// Model to use (default: llama2)
    pub model: String,

    /// Temperature 0-2 (default: 0.7)
    pub temperature: f64,

    /// API endpoint (default: local Ollama)
    pub api_base: String,

    /// Request timeout in seconds (default: 120)
    pub timeout_seconds: u64,
}

impl Default for OllamaConfig {
    fn default() -> Self {
        Self {
            model: "llama2".to_string(),
            temperature: 0.7,
            api_base: "http://localhost:11434".to_string(),
            timeout_seconds: 120,
        }
    }
}

/// Ollama chat message.
#[derive(Debug, Serialize)]
struct OllamaMessage {
    role: String,
    content: String,
}

/// Ollama chat request.
#[derive(Debug, Serialize)]
struct ChatRequest {
    model: String,
    messages: Vec<OllamaMessage>,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    options: Option<ChatOptions>,
}

#[derive(Debug, Serialize)]
struct ChatOptions {
    temperature: f64,
    /// Ollama's `options` object supports both natively (the real Python Ollama
    /// SDK's `Options` TypedDict lists both `seed` and `stop` as keys) (#818).
    #[serde(skip_serializing_if = "Option::is_none")]
    seed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop: Option<Vec<String>>,
}

/// Ollama chat response.
#[derive(Debug, Deserialize)]
struct ChatResponse {
    model: String,
    message: ResponseMessage,
    // Not consumed: non-streaming responses are always complete. Kept because it
    // documents the wire format (#778).
    #[allow(dead_code)]
    done: bool,
    #[serde(default)]
    total_duration: Option<u64>,
    #[serde(default)]
    prompt_eval_count: Option<i32>,
    #[serde(default)]
    eval_count: Option<i32>,
}

#[derive(Debug, Deserialize)]
struct ResponseMessage {
    role: String,
    content: String,
}

/// Agent adapter for Ollama API.
///
/// This adapter wraps the Ollama Chat API, enabling use of local LLM models
/// through Ollama's simple HTTP interface.
///
/// # Features
/// - Supports all Ollama models (Llama, Mistral, etc.)
/// - Local inference (no API key required)
/// - Async message processing
/// - Configurable temperature
///
/// # Example
/// ```no_run
/// use agenkit::adapters::ollama::{OllamaAgent, OllamaConfig};
/// use agenkit::core::{Agent, Message};
///
/// #[tokio::main]
/// async fn main() -> Result<(), Box<dyn std::error::Error>> {
///     let config = OllamaConfig {
///         model: "llama2".to_string(),
///         ..Default::default()
///     };
///
///     let agent = OllamaAgent::new(config);
///     let msg = Message::with_text("user", "What is the capital of France?");
///     let response = agent.process(msg).await?;
///
///     println!("{}", response.content_as_str().unwrap_or(""));
///     Ok(())
/// }
/// ```
pub struct OllamaAgent {
    config: OllamaConfig,
    #[cfg(feature = "native")]
    client: Client,
}

impl OllamaAgent {
    /// Create a new Ollama agent with configuration.
    ///
    /// # Arguments
    /// * `config` - Configuration including model and endpoint
    pub fn new(config: OllamaConfig) -> Self {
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

    /// Call Ollama API with messages.
    #[cfg(feature = "native")]
    async fn call_api(
        &self,
        messages: Vec<OllamaMessage>,
        options: &CallOptions,
    ) -> Result<ChatResponse, AgentError> {
        let request = ChatRequest {
            model: self.config.model.clone(),
            messages,
            stream: false,
            options: Some(ChatOptions {
                temperature: self.config.temperature,
                seed: options.seed,
                stop: options.stop.clone(),
            }),
        };

        let url = format!("{}/api/chat", self.config.api_base);

        let response = self
            .client
            .post(&url)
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
                "Ollama API error ({}): {}",
                status, error_text
            )));
        }

        response
            .json::<ChatResponse>()
            .await
            .map_err(AgentError::Http)
    }

    /// Convert Agent message to Ollama format.
    fn message_to_ollama_message(&self, message: &Message) -> OllamaMessage {
        OllamaMessage {
            role: message.role.clone(),
            content: message.content_as_str().unwrap_or("").to_string(),
        }
    }

    /// Convert Ollama response to Agent message.
    ///
    /// The response is stamped with [`METADATA_KEY_GEN_AI_SYSTEM`] =
    /// [`GEN_AI_SYSTEM`], which is how a [`BudgetLimiter`] knows a local model
    /// costs nothing (#1148).
    ///
    /// [`BudgetLimiter`]: crate::budget::BudgetLimiter
    fn response_to_message(&self, response: ChatResponse) -> Message {
        let mut msg = Message::with_text(&response.message.role, &response.message.content);

        // Add metadata
        msg.metadata
            .insert("model".to_string(), json!(response.model));
        msg.metadata
            .insert(METADATA_KEY_GEN_AI_SYSTEM.to_string(), json!(GEN_AI_SYSTEM));

        if let Some(duration) = response.total_duration {
            msg.metadata
                .insert("total_duration_ns".to_string(), json!(duration));
        }

        if let (Some(prompt_tokens), Some(completion_tokens)) =
            (response.prompt_eval_count, response.eval_count)
        {
            msg.metadata.insert(
                "usage".to_string(),
                json!({
                    "prompt_tokens": prompt_tokens,
                    "completion_tokens": completion_tokens,
                    "total_tokens": prompt_tokens + completion_tokens,
                }),
            );
        }

        msg
    }

    /// Stream completion from Ollama API.
    ///
    /// Returns a stream of Message chunks as they arrive from the API.
    #[cfg(feature = "native")]
    pub async fn stream(
        &self,
        message: Message,
    ) -> Pin<Box<dyn Stream<Item = Result<Message, AgentError>> + Send>> {
        let ollama_message = self.message_to_ollama_message(&message);

        match self.stream_api_impl(vec![ollama_message]).await {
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
                "Ollama adapter requires 'native' feature for streaming".to_string(),
            ))
        }))
    }

    /// Internal streaming implementation.
    #[cfg(feature = "native")]
    async fn stream_api_impl(
        &self,
        messages: Vec<OllamaMessage>,
    ) -> Result<Vec<Message>, AgentError> {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(self.config.timeout_seconds))
            .build()
            .map_err(|e| AgentError::Transport(e.to_string()))?;

        let mut request_body = json!({
            "model": self.config.model,
            "messages": messages,
            "stream": true,
        });

        if self.config.temperature != 0.7 {
            request_body["temperature"] = json!(self.config.temperature);
        }

        let response = client
            .post(format!("{}/api/chat", self.config.api_base))
            .json(&request_body)
            .send()
            .await
            .map_err(|e| AgentError::Transport(e.to_string()))?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(AgentError::Transport(format!(
                "Ollama API error ({}): {}",
                status, body
            )));
        }

        // Collect full response body (pseudo-streaming)
        let body = response
            .text()
            .await
            .map_err(|e| AgentError::Transport(e.to_string()))?;

        // Parse newline-delimited JSON
        let mut chunks = Vec::new();
        for line in body.lines() {
            if line.is_empty() {
                continue;
            }

            let chunk_json: serde_json::Value = serde_json::from_str(line)?;

            // Extract text from message.content
            if let Some(message) = chunk_json["message"].as_object() {
                if let Some(content) = message.get("content") {
                    if let Some(text) = content.as_str() {
                        let mut msg = Message::with_text("assistant", text);
                        msg.metadata.insert("streaming".to_string(), json!(true));
                        msg.metadata
                            .insert(METADATA_KEY_GEN_AI_SYSTEM.to_string(), json!(GEN_AI_SYSTEM));
                        chunks.push(msg);
                    }
                }
            }
        }

        Ok(chunks)
    }
}

#[async_trait]
impl Agent for OllamaAgent {
    fn name(&self) -> &str {
        "ollama"
    }

    async fn process(&self, message: Message) -> Result<Message, AgentError> {
        self.process_with(message, &CallOptions::new()).await
    }

    fn capabilities(&self) -> Vec<String> {
        vec![
            "llm".to_string(),
            "text-generation".to_string(),
            "ollama".to_string(),
            "local".to_string(),
        ]
    }

    fn as_options_agent(&self) -> Option<&dyn OptionsAgent> {
        Some(self)
    }
}

#[async_trait]
impl OptionsAgent for OllamaAgent {
    #[cfg(feature = "native")]
    async fn process_with(
        &self,
        message: Message,
        options: &CallOptions,
    ) -> Result<Message, AgentError> {
        let ollama_message = self.message_to_ollama_message(&message);
        let response = self.call_api(vec![ollama_message], options).await?;
        Ok(self.response_to_message(response))
    }

    #[cfg(not(feature = "native"))]
    async fn process_with(
        &self,
        _message: Message,
        _options: &CallOptions,
    ) -> Result<Message, AgentError> {
        Err(AgentError::Transport(
            "Ollama adapter requires 'native' feature".to_string(),
        ))
    }
}

/// Popular Ollama models.
pub mod models {
    /// Llama 2 (7B) - General purpose
    pub const LLAMA2: &str = "llama2";

    /// Llama 2 (13B) - More capable
    pub const LLAMA2_13B: &str = "llama2:13b";

    /// Llama 3 (8B) - Latest Llama model
    pub const LLAMA3: &str = "llama3";

    /// Mistral (7B) - Fast and efficient
    pub const MISTRAL: &str = "mistral";

    /// CodeLlama (7B) - Code generation
    pub const CODELLAMA: &str = "codellama";

    /// Phi-2 (2.7B) - Small but capable
    pub const PHI2: &str = "phi";
}

#[cfg(all(test, feature = "native"))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_ollama_agent_creation() {
        let config = OllamaConfig::default();
        let agent = OllamaAgent::new(config);
        assert_eq!(agent.name(), "ollama");
    }

    #[tokio::test]
    async fn test_ollama_agent_capabilities() {
        let config = OllamaConfig::default();
        let agent = OllamaAgent::new(config);
        let caps = agent.capabilities();
        assert!(caps.contains(&"llm".to_string()));
        assert!(caps.contains(&"ollama".to_string()));
        assert!(caps.contains(&"local".to_string()));
    }

    /// #1148: the system key is what makes a BudgetLimiter price Ollama at $0.
    #[tokio::test]
    async fn test_response_is_stamped_with_gen_ai_system() {
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("POST", "/api/chat")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "model": "llama2",
                "message": {"role": "assistant", "content": "ok"},
                "done": true,
                "prompt_eval_count": 12,
                "eval_count": 3
            }"#,
            )
            .create_async()
            .await;

        let agent = OllamaAgent::new(OllamaConfig {
            api_base: server.url(),
            ..Default::default()
        });
        let response = agent
            .process(Message::with_text("user", "hello"))
            .await
            .unwrap();

        assert_eq!(response.metadata[METADATA_KEY_GEN_AI_SYSTEM], "ollama");
        assert_eq!(response.metadata["model"], "llama2");
        assert_eq!(response.metadata["usage"]["prompt_tokens"], 12);
        mock.assert_async().await;
    }

    #[test]
    fn test_default_model_is_llama2() {
        assert_eq!(OllamaConfig::default().model, models::LLAMA2);
    }

    #[tokio::test]
    async fn test_process_with_forwards_seed_and_stop() {
        // #818: Ollama's /api/chat `options` object supports seed/stop natively;
        // both must reach the outgoing request body.
        let mut server = mockito::Server::new_async().await;

        let mock = server
            .mock("POST", "/api/chat")
            .match_body(mockito::Matcher::PartialJson(json!({
                "options": {
                    "seed": 42,
                    "stop": ["\n", "END"],
                }
            })))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "model": "llama2",
                "message": {"role": "assistant", "content": "ok"},
                "done": true
            }"#,
            )
            .create_async()
            .await;

        let config = OllamaConfig {
            api_base: server.url(),
            ..Default::default()
        };
        let agent = OllamaAgent::new(config);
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
        let mut server = mockito::Server::new_async().await;

        let mock = server
            .mock("POST", "/api/chat")
            .match_request(|request| {
                let body = request.utf8_lossy_body().unwrap_or_default();
                !body.contains("\"seed\"") && !body.contains("\"stop\"")
            })
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "model": "llama2",
                "message": {"role": "assistant", "content": "ok"},
                "done": true
            }"#,
            )
            .create_async()
            .await;

        let config = OllamaConfig {
            api_base: server.url(),
            ..Default::default()
        };
        let agent = OllamaAgent::new(config);

        let response = agent
            .process(Message::with_text("user", "hello"))
            .await
            .unwrap();

        assert_eq!(response.content_as_str(), Some("ok"));
        mock.assert_async().await;
    }
}
