//! Agent adapters for LLM providers.
//!
//! This module provides adapters for connecting to various LLM providers
//! including OpenAI, Anthropic, Ollama, LiteLLM, Gemini, Bedrock, and
//! OpenAI-compatible services (vLLM, llama.cpp, SGLang, etc.).

/// Typed token usage normalization. No provider SDK dependency, so it is
/// available regardless of the `native` feature.
pub mod usage;
pub use usage::{usage_from_message, Usage};

/// `Message::metadata` key naming the provider system that produced a
/// response, e.g. `"ollama"`. The same string as Python's
/// `METADATA_KEY_GEN_AI_SYSTEM` and Go's `MetadataKeyGenAISystem`.
/// [`BudgetLimiter`](crate::budget::BudgetLimiter) prices a response from a
/// free system ([`FREE_SYSTEMS`](crate::budget::FREE_SYSTEMS)) at $0 (#1148).
pub const METADATA_KEY_GEN_AI_SYSTEM: &str = "gen_ai_system";

#[cfg(feature = "native")]
pub mod openai;

#[cfg(feature = "native")]
pub mod anthropic;

#[cfg(feature = "native")]
pub mod ollama;

#[cfg(feature = "native")]
pub mod litellm;

#[cfg(feature = "native")]
pub mod gemini;

#[cfg(feature = "native")]
pub mod bedrock;

#[cfg(feature = "native")]
pub mod openai_compatible;

#[cfg(feature = "native")]
pub use openai::{OpenAIAgent, OpenAIConfig};

#[cfg(feature = "native")]
pub use anthropic::{AnthropicAgent, AnthropicConfig};

#[cfg(feature = "native")]
pub use ollama::{OllamaAgent, OllamaConfig};

#[cfg(feature = "native")]
pub use litellm::{LiteLLMAdapter, LiteLLMConfig};

#[cfg(feature = "native")]
pub use gemini::{GeminiAdapter, GeminiConfig};

#[cfg(feature = "native")]
pub use bedrock::{BedrockAdapter, BedrockConfig};

#[cfg(feature = "native")]
pub use openai_compatible::{OpenAICompatibleAgent, OpenAICompatibleConfig};
