//! LiteLLM proxy adapter for universal LLM access.
//!
//! Provides integration with LiteLLM, a universal LLM gateway that offers
//! an OpenAI-compatible API for 100+ LLM providers. Supports both completion
//! and streaming modes.
use crate::adapters::METADATA_KEY_GEN_AI_SYSTEM;
use crate::core::{Agent, AgentError, CallOptions, Message, OptionsAgent};
use async_trait::async_trait;
use futures::Stream;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::pin::Pin;

#[cfg(feature = "native")]
use reqwest::Client;

/// Configuration for LiteLLM adapter.
#[derive(Debug, Clone)]
pub struct LiteLLMConfig {
    /// LiteLLM proxy base URL (default: http://localhost:4000)
    pub base_url: String,

    /// Model identifier in LiteLLM format
    /// (default: gpt-6-luna, [`models::GPT_6_LUNA`]).
    /// Examples: "gpt-6-luna", "claude-sonnet-5-5", "bedrock/us.anthropic.claude-sonnet-5-5",
    /// "ollama/llama2" (a local model: free under a budget, #1148)
    pub model: String,

    /// API key for LiteLLM proxy authentication (optional)
    pub api_key: Option<String>,

    /// Temperature for sampling (0.0 - 2.0)
    pub temperature: Option<f32>,

    /// Maximum tokens to generate
    pub max_tokens: Option<u32>,

    /// Top-p sampling parameter
    pub top_p: Option<f32>,

    /// Request timeout in seconds (default: 60)
    pub timeout_seconds: u64,
}

impl Default for LiteLLMConfig {
    fn default() -> Self {
        Self {
            base_url: "http://localhost:4000".to_string(),
            model: models::GPT_6_LUNA.to_string(),
            api_key: None,
            temperature: Some(0.7),
            max_tokens: Some(1024),
            top_p: Some(1.0),
            timeout_seconds: 60,
        }
    }
}

/// LiteLLM chat message format (OpenAI-compatible).
#[derive(Debug, Serialize, Deserialize)]
struct LiteLLMMessage {
    role: String,
    content: String,
}

/// LiteLLM chat completion request.
#[derive(Debug, Serialize)]
struct LiteLLMRequest {
    model: String,
    messages: Vec<LiteLLMMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream: Option<bool>,
    /// LiteLLM's proxy normalizes `seed`/`stop` to whatever the routed provider
    /// supports, forwarding as-is (#818).
    #[serde(skip_serializing_if = "Option::is_none")]
    seed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop: Option<Vec<String>>,
}

/// LiteLLM chat completion response.
#[derive(Debug, Deserialize)]
struct LiteLLMResponse {
    id: String,
    model: String,
    choices: Vec<LiteLLMChoice>,
    usage: LiteLLMUsage,
}

#[derive(Debug, Deserialize)]
struct LiteLLMChoice {
    message: LiteLLMMessage,
    finish_reason: String,
}

#[derive(Debug, Deserialize)]
struct LiteLLMUsage {
    prompt_tokens: i32,
    completion_tokens: i32,
    total_tokens: i32,
}

/// Agent adapter for LiteLLM proxy.
///
/// This adapter wraps the LiteLLM proxy API, providing access to 100+ LLM providers
/// through an OpenAI-compatible interface.
///
/// # Features
/// - Support for 100+ LLM providers through LiteLLM proxy
/// - OpenAI-compatible API
/// - Configurable temperature, top_p, and max_tokens
/// - Error handling with typed errors
/// - Optional API key authentication
///
/// # Example
/// ```no_run
/// use agenkit::adapters::litellm::{LiteLLMAdapter, LiteLLMConfig};
/// use agenkit::core::{Agent, Message};
///
/// #[tokio::main]
/// async fn main() -> Result<(), Box<dyn std::error::Error>> {
///     let config = LiteLLMConfig {
///         base_url: "http://localhost:4000".to_string(),
///         model: "gpt-6-luna".to_string(),
///         ..Default::default()
///     };
///
///     let adapter = LiteLLMAdapter::new(config);
///     let msg = Message::with_text("user", "What is the capital of France?");
///     let response = adapter.process(msg).await?;
///
///     println!("{}", response.content_as_str().unwrap_or(""));
///     Ok(())
/// }
/// ```
pub struct LiteLLMAdapter {
    config: LiteLLMConfig,
    #[cfg(feature = "native")]
    client: Client,
}

impl LiteLLMAdapter {
    /// Create a new LiteLLM adapter with configuration.
    ///
    /// # Arguments
    /// * `config` - Configuration including base URL and model
    pub fn new(config: LiteLLMConfig) -> Self {
        #[cfg(feature = "native")]
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(config.timeout_seconds))
            .build()
            .expect("failed to create HTTP client");

        Self {
            config,
            #[cfg(feature = "native")]
            client,
        }
    }

    /// Call LiteLLM API with messages.
    #[cfg(feature = "native")]
    async fn call_api(
        &self,
        messages: Vec<LiteLLMMessage>,
        options: &CallOptions,
    ) -> Result<LiteLLMResponse, AgentError> {
        let request = LiteLLMRequest {
            model: self.config.model.clone(),
            messages,
            temperature: self.config.temperature,
            max_tokens: self.config.max_tokens,
            top_p: self.config.top_p,
            stream: None,
            seed: options.seed,
            stop: options.stop.clone(),
        };

        let url = format!("{}/chat/completions", self.config.base_url);

        let mut req = self
            .client
            .post(&url)
            .header("Content-Type", "application/json")
            .json(&request);

        if let Some(api_key) = &self.config.api_key {
            req = req.header("Authorization", format!("Bearer {}", api_key));
        }

        let response = req.send().await.map_err(AgentError::Http)?;

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response
                .text()
                .await
                .unwrap_or_else(|_| "unknown error".to_string());
            return Err(AgentError::Transport(format!(
                "LiteLLM API error ({}): {}",
                status, error_text
            )));
        }

        response
            .json::<LiteLLMResponse>()
            .await
            .map_err(AgentError::Http)
    }

    /// Convert Agent message to LiteLLM format.
    fn message_to_litellm_message(&self, message: &Message) -> LiteLLMMessage {
        let role = match message.role.as_str() {
            "system" | "user" => message.role.clone(),
            _ => "assistant".to_string(),
        };

        LiteLLMMessage {
            role,
            content: message.content_as_str().unwrap_or("").to_string(),
        }
    }

    /// The `<provider>/` prefix LiteLLM routes the configured model by (`"ollama"`
    /// from `"ollama/llama2"`), or `"litellm"` for a bare model name, where
    /// LiteLLM infers the provider from the name. Python's and Go's LiteLLM
    /// adapters stamp the same value.
    fn gen_ai_system(&self) -> &str {
        match self.config.model.split_once('/') {
            Some((prefix, _)) if !prefix.is_empty() => prefix,
            _ => "litellm",
        }
    }

    /// Convert LiteLLM response to Agent message.
    ///
    /// The response is stamped with [`METADATA_KEY_GEN_AI_SYSTEM`] = the
    /// configured model's route prefix, so a [`BudgetLimiter`] prices an Ollama
    /// route at $0 even when the proxy reports the model without its prefix
    /// (#1148).
    ///
    /// [`BudgetLimiter`]: crate::budget::BudgetLimiter
    fn response_to_message(&self, response: LiteLLMResponse) -> Message {
        let content = if !response.choices.is_empty() {
            response.choices[0].message.content.clone()
        } else {
            String::new()
        };

        let mut msg = Message::with_text("assistant", &content);

        // Add metadata
        msg.metadata
            .insert("litellm_message_id".to_string(), json!(response.id));
        msg.metadata
            .insert("model".to_string(), json!(response.model));
        msg.metadata.insert(
            METADATA_KEY_GEN_AI_SYSTEM.to_string(),
            json!(self.gen_ai_system()),
        );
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

    /// Stream completion from LiteLLM proxy.
    ///
    /// Returns a stream of Message chunks as they arrive from the API.
    #[cfg(feature = "native")]
    pub async fn stream(
        &self,
        message: Message,
    ) -> Pin<Box<dyn Stream<Item = Result<Message, AgentError>> + Send>> {
        let litellm_message = self.message_to_litellm_message(&message);

        match self.stream_api_impl(vec![litellm_message]).await {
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
                "LiteLLM adapter requires 'native' feature for streaming".to_string(),
            ))
        }))
    }

    /// Internal streaming implementation.
    #[cfg(feature = "native")]
    async fn stream_api_impl(
        &self,
        messages: Vec<LiteLLMMessage>,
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

        if let Some(temperature) = self.config.temperature {
            request_body["temperature"] = json!(temperature);
        }
        if let Some(max_tokens) = self.config.max_tokens {
            request_body["max_tokens"] = json!(max_tokens);
        }
        if let Some(top_p) = self.config.top_p {
            request_body["top_p"] = json!(top_p);
        }

        let mut request = client
            .post(format!("{}/chat/completions", self.config.base_url))
            .header("Content-Type", "application/json")
            .json(&request_body);

        // Add API key if provided
        if let Some(api_key) = &self.config.api_key {
            request = request.header("Authorization", format!("Bearer {}", api_key));
        }

        let response = request
            .send()
            .await
            .map_err(|e| AgentError::Transport(e.to_string()))?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(AgentError::Transport(format!(
                "LiteLLM API error ({}): {}",
                status, body
            )));
        }

        // Collect full response body (pseudo-streaming)
        let body = response
            .text()
            .await
            .map_err(|e| AgentError::Transport(e.to_string()))?;

        // Parse SSE stream (OpenAI-compatible format)
        let mut chunks = Vec::new();
        for line in body.lines() {
            if line.is_empty() || !line.starts_with("data: ") {
                continue;
            }

            let json_str = &line[6..]; // Skip "data: "

            if json_str == "[DONE]" {
                break;
            }

            let chunk_json: serde_json::Value = serde_json::from_str(json_str)?;

            // Extract text from choices[0].delta.content
            if let Some(choices) = chunk_json["choices"].as_array() {
                if let Some(choice) = choices.first() {
                    if let Some(delta) = choice["delta"].as_object() {
                        if let Some(content) = delta.get("content") {
                            if let Some(text) = content.as_str() {
                                let mut msg = Message::with_text("assistant", text);
                                msg.metadata.insert("streaming".to_string(), json!(true));
                                msg.metadata.insert(
                                    METADATA_KEY_GEN_AI_SYSTEM.to_string(),
                                    json!(self.gen_ai_system()),
                                );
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
impl Agent for LiteLLMAdapter {
    fn name(&self) -> &str {
        "litellm"
    }

    async fn process(&self, message: Message) -> Result<Message, AgentError> {
        self.process_with(message, &CallOptions::new()).await
    }

    fn capabilities(&self) -> Vec<String> {
        vec![
            "llm".to_string(),
            "text-generation".to_string(),
            "litellm".to_string(),
            "universal-gateway".to_string(),
        ]
    }

    fn as_options_agent(&self) -> Option<&dyn OptionsAgent> {
        Some(self)
    }
}

#[async_trait]
impl OptionsAgent for LiteLLMAdapter {
    #[cfg(feature = "native")]
    async fn process_with(
        &self,
        message: Message,
        options: &CallOptions,
    ) -> Result<Message, AgentError> {
        let litellm_message = self.message_to_litellm_message(&message);
        let response = self.call_api(vec![litellm_message], options).await?;
        Ok(self.response_to_message(response))
    }

    #[cfg(not(feature = "native"))]
    async fn process_with(
        &self,
        _message: Message,
        _options: &CallOptions,
    ) -> Result<Message, AgentError> {
        Err(AgentError::Transport(
            "LiteLLM adapter requires 'native' feature".to_string(),
        ))
    }
}

/// Common LiteLLM model identifiers.
pub mod models {
    // OpenAI models

    /// GPT-6 Luna - the adapter's default (#1149).
    pub const GPT_6_LUNA: &str = "gpt-6-luna";
    pub const GPT_4: &str = "gpt-4";
    #[deprecated(note = "OpenAI shut gpt-4-turbo down on 2026-10-23; use `GPT_6_LUNA` (#1149)")]
    pub const GPT_4_TURBO: &str = "gpt-4-turbo";
    #[deprecated(note = "OpenAI shuts gpt-4o down on 2027-01-14; use `GPT_6_LUNA` (#1149)")]
    pub const GPT_4O: &str = "gpt-4o";
    pub const GPT_4O_MINI: &str = "gpt-4o-mini";
    #[deprecated(note = "OpenAI shut gpt-3.5-turbo down on 2026-10-23; use `GPT_6_LUNA` (#1149)")]
    pub const GPT_3_5_TURBO: &str = "gpt-3.5-turbo";

    // Anthropic models
    pub const CLAUDE_SONNET_5_5: &str = "claude-sonnet-5-5";
    pub const CLAUDE_HAIKU_5_5: &str = "claude-haiku-5-5";
    pub const CLAUDE_OPUS_5_5: &str = "claude-opus-5-5";
    #[deprecated(
        note = "Claude 3.5 Sonnet was retired on 2025-10-28; use `CLAUDE_SONNET_5_5` (#1149)"
    )]
    pub const CLAUDE_3_5_SONNET: &str = "claude-3-5-sonnet-20241022";
    #[deprecated(note = "Claude 3 Opus was retired on 2026-01-05; use `CLAUDE_OPUS_5_5` (#1149)")]
    pub const CLAUDE_3_OPUS: &str = "claude-3-opus-20240229";
    #[deprecated(note = "Claude 3 Haiku was retired on 2026-04-20; use `CLAUDE_HAIKU_5_5` (#1149)")]
    pub const CLAUDE_3_HAIKU: &str = "claude-3-haiku-20240307";

    // Bedrock models (prefix with bedrock/; US cross-region inference profiles)
    pub const BEDROCK_CLAUDE_SONNET_5_5: &str = "bedrock/us.anthropic.claude-sonnet-5-5";
    pub const BEDROCK_CLAUDE_HAIKU_5_5: &str = "bedrock/us.anthropic.claude-haiku-5-5";
    #[deprecated(note = "Claude 3.5 Sonnet is retired; use `BEDROCK_CLAUDE_SONNET_5_5` (#1149)")]
    pub const BEDROCK_CLAUDE_3_5_SONNET: &str = "bedrock/anthropic.claude-3-5-sonnet-20241022-v2:0";
    #[deprecated(note = "Claude 3 Haiku is retired; use `BEDROCK_CLAUDE_HAIKU_5_5` (#1149)")]
    pub const BEDROCK_CLAUDE_3_HAIKU: &str = "bedrock/anthropic.claude-3-haiku-20240307-v1:0";

    // Gemini models (prefix with gemini/)
    pub const GEMINI_3_6_FLASH: &str = "gemini/gemini-3.6-flash";
    #[deprecated(note = "gemini-pro is no longer served; use `GEMINI_3_6_FLASH` (#1149)")]
    pub const GEMINI_PRO: &str = "gemini/gemini-pro";
    #[deprecated(note = "gemini-2.0-flash-exp is no longer served; use `GEMINI_3_6_FLASH` (#1149)")]
    pub const GEMINI_2_FLASH: &str = "gemini/gemini-2.0-flash-exp";

    // Ollama models (prefix with ollama/): local, so a BudgetLimiter records
    // them at $0 (`crate::budget::FREE_MODEL_PREFIXES`, #1148).
    pub const OLLAMA_LLAMA2: &str = "ollama/llama2";
    pub const OLLAMA_MISTRAL: &str = "ollama/mistral";
}

#[cfg(all(test, feature = "native"))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_litellm_adapter_creation() {
        let config = LiteLLMConfig::default();
        let adapter = LiteLLMAdapter::new(config);
        assert_eq!(adapter.name(), "litellm");
    }

    #[tokio::test]
    async fn test_litellm_adapter_capabilities() {
        let config = LiteLLMConfig::default();
        let adapter = LiteLLMAdapter::new(config);
        let caps = adapter.capabilities();
        assert!(caps.contains(&"llm".to_string()));
        assert!(caps.contains(&"litellm".to_string()));
        assert!(caps.contains(&"universal-gateway".to_string()));
    }

    #[test]
    fn test_litellm_config_default() {
        let config = LiteLLMConfig::default();
        assert_eq!(config.base_url, "http://localhost:4000");
        assert_eq!(config.model, "gpt-6-luna");
        assert_eq!(config.model, models::GPT_6_LUNA);
        assert_eq!(config.timeout_seconds, 60);
        assert_eq!(config.temperature, Some(0.7));
        assert_eq!(config.max_tokens, Some(1024));
        assert_eq!(config.top_p, Some(1.0));
    }

    #[test]
    fn test_litellm_config_custom() {
        let config = LiteLLMConfig {
            base_url: "http://custom:8000".to_string(),
            model: "gpt-4".to_string(),
            api_key: Some("test-key".to_string()),
            temperature: Some(0.9),
            max_tokens: Some(2048),
            top_p: Some(0.95),
            timeout_seconds: 120,
        };
        assert_eq!(config.base_url, "http://custom:8000");
        assert_eq!(config.model, "gpt-4");
        assert_eq!(config.api_key, Some("test-key".to_string()));
        assert_eq!(config.temperature, Some(0.9));
    }

    #[test]
    fn test_message_to_litellm_message() {
        let config = LiteLLMConfig::default();
        let adapter = LiteLLMAdapter::new(config);

        let msg = Message::with_text("user", "Hello");
        let litellm_msg = adapter.message_to_litellm_message(&msg);
        assert_eq!(litellm_msg.role, "user");
        assert_eq!(litellm_msg.content, "Hello");
    }

    #[test]
    fn test_message_role_conversion() {
        let config = LiteLLMConfig::default();
        let adapter = LiteLLMAdapter::new(config);

        // Test system role
        let system_msg = Message::with_text("system", "You are helpful");
        let litellm_msg = adapter.message_to_litellm_message(&system_msg);
        assert_eq!(litellm_msg.role, "system");

        // Test user role
        let user_msg = Message::with_text("user", "Hello");
        let litellm_msg = adapter.message_to_litellm_message(&user_msg);
        assert_eq!(litellm_msg.role, "user");

        // Test assistant role
        let assistant_msg = Message::with_text("assistant", "Hi");
        let litellm_msg = adapter.message_to_litellm_message(&assistant_msg);
        assert_eq!(litellm_msg.role, "assistant");

        // Test agent role (maps to assistant)
        let agent_msg = Message::with_text("agent", "Response");
        let litellm_msg = adapter.message_to_litellm_message(&agent_msg);
        assert_eq!(litellm_msg.role, "assistant");
    }

    #[test]
    fn test_response_to_message() {
        let config = LiteLLMConfig::default();
        let adapter = LiteLLMAdapter::new(config);

        let response = LiteLLMResponse {
            id: "chatcmpl-123".to_string(),
            model: "gpt-6-luna".to_string(),
            choices: vec![LiteLLMChoice {
                message: LiteLLMMessage {
                    role: "assistant".to_string(),
                    content: "Hello!".to_string(),
                },
                finish_reason: "stop".to_string(),
            }],
            usage: LiteLLMUsage {
                prompt_tokens: 10,
                completion_tokens: 5,
                total_tokens: 15,
            },
        };

        let msg = adapter.response_to_message(response);
        assert_eq!(msg.role, "assistant");
        assert_eq!(msg.content_as_str(), Some("Hello!"));
        assert_eq!(msg.metadata.get("model").unwrap(), &json!("gpt-6-luna"));
        assert_eq!(msg.metadata.get("finish_reason").unwrap(), &json!("stop"));
        // A bare model name has no route prefix (Python and Go agree).
        assert_eq!(msg.metadata[METADATA_KEY_GEN_AI_SYSTEM], "litellm");
    }

    /// #1148: the route prefix is the gen_ai system, so an Ollama route is
    /// free even when the proxy reports the model without its prefix.
    #[test]
    fn test_gen_ai_system_is_the_route_prefix() {
        let cases = [
            ("ollama/llama2", "ollama"),
            ("ollama_chat/llama3", "ollama_chat"),
            ("bedrock/us.anthropic.claude-sonnet-5-5", "bedrock"),
            ("gemini/gemini-3.6-flash", "gemini"),
            ("gpt-6-luna", "litellm"),
            ("/llama2", "litellm"),
        ];
        for (model, want) in cases {
            let adapter = LiteLLMAdapter::new(LiteLLMConfig {
                model: model.to_string(),
                ..Default::default()
            });
            let response = LiteLLMResponse {
                id: "chatcmpl-1".to_string(),
                // What a proxy may report: the model without its route.
                model: model.rsplit('/').next().unwrap().to_string(),
                choices: vec![],
                usage: LiteLLMUsage {
                    prompt_tokens: 1,
                    completion_tokens: 1,
                    total_tokens: 2,
                },
            };
            let msg = adapter.response_to_message(response);
            assert_eq!(msg.metadata[METADATA_KEY_GEN_AI_SYSTEM], want, "{model}");
        }
    }

    #[test]
    fn test_model_constants() {
        assert_eq!(models::GPT_6_LUNA, "gpt-6-luna");
        assert_eq!(models::GPT_4, "gpt-4");
        assert_eq!(models::CLAUDE_SONNET_5_5, "claude-sonnet-5-5");
        assert_eq!(models::CLAUDE_HAIKU_5_5, "claude-haiku-5-5");
        assert_eq!(models::CLAUDE_OPUS_5_5, "claude-opus-5-5");
        assert_eq!(
            models::BEDROCK_CLAUDE_SONNET_5_5,
            "bedrock/us.anthropic.claude-sonnet-5-5"
        );
        assert_eq!(
            models::BEDROCK_CLAUDE_HAIKU_5_5,
            "bedrock/us.anthropic.claude-haiku-5-5"
        );
        assert_eq!(models::GEMINI_3_6_FLASH, "gemini/gemini-3.6-flash");
        assert_eq!(models::OLLAMA_LLAMA2, "ollama/llama2");
    }

    /// The retired IDs stay public, deprecated, with their values unchanged (#1149).
    #[test]
    #[allow(deprecated)]
    fn test_retired_model_constants_keep_their_values() {
        assert_eq!(models::GPT_4_TURBO, "gpt-4-turbo");
        assert_eq!(models::GPT_4O, "gpt-4o");
        assert_eq!(models::GPT_3_5_TURBO, "gpt-3.5-turbo");
        assert_eq!(models::CLAUDE_3_5_SONNET, "claude-3-5-sonnet-20241022");
        assert_eq!(models::CLAUDE_3_OPUS, "claude-3-opus-20240229");
        assert_eq!(models::CLAUDE_3_HAIKU, "claude-3-haiku-20240307");
        assert_eq!(
            models::BEDROCK_CLAUDE_3_5_SONNET,
            "bedrock/anthropic.claude-3-5-sonnet-20241022-v2:0"
        );
        assert_eq!(
            models::BEDROCK_CLAUDE_3_HAIKU,
            "bedrock/anthropic.claude-3-haiku-20240307-v1:0"
        );
        assert_eq!(models::GEMINI_PRO, "gemini/gemini-pro");
        assert_eq!(models::GEMINI_2_FLASH, "gemini/gemini-2.0-flash-exp");
    }

    #[tokio::test]
    async fn test_process_with_forwards_seed_and_stop() {
        // #818: LiteLLM's proxy normalizes seed/stop to whatever the routed
        // provider supports; the Rust adapter's job is to forward both
        // unconditionally, same as its OpenAI-shaped request already does for
        // temperature/max_tokens/top_p.
        let mut server = mockito::Server::new_async().await;

        let mock = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::PartialJson(json!({
                "seed": 42,
                "stop": ["\n", "END"],
            })))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "id": "chatcmpl-seeded",
                "model": "gpt-6-luna",
                "choices": [{
                    "message": {"role": "assistant", "content": "ok"},
                    "finish_reason": "stop"
                }],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
            }"#,
            )
            .create_async()
            .await;

        let config = LiteLLMConfig {
            base_url: server.url(),
            ..Default::default()
        };
        let adapter = LiteLLMAdapter::new(config);
        let options = CallOptions::new()
            .with_seed(42)
            .with_stop(vec!["\n".to_string(), "END".to_string()]);

        let response = adapter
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
            .mock("POST", "/chat/completions")
            .match_request(|request| {
                let body = request.utf8_lossy_body().unwrap_or_default();
                !body.contains("\"seed\"") && !body.contains("\"stop\"")
            })
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "id": "chatcmpl-noopts",
                "model": "gpt-6-luna",
                "choices": [{
                    "message": {"role": "assistant", "content": "ok"},
                    "finish_reason": "stop"
                }],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
            }"#,
            )
            .create_async()
            .await;

        let config = LiteLLMConfig {
            base_url: server.url(),
            ..Default::default()
        };
        let adapter = LiteLLMAdapter::new(config);

        let response = adapter
            .process(Message::with_text("user", "hello"))
            .await
            .unwrap();

        assert_eq!(response.content_as_str(), Some("ok"));
        mock.assert_async().await;
    }
}
