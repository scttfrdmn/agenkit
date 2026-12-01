//! #1148/#1149: every adapter's default model works under a hard budget cap.
//!
//! Since #1131 a hard-capped `BudgetLimiter` (`BudgetAction::Error`, so
//! `UnknownModelPolicy::Error`) fails every response from a model with no known
//! price. These tests run each adapter with its default configuration under such
//! a cap: the call must succeed because the default is priced or, for local
//! models, free (#1148). Where an adapter's endpoint is configurable, the real
//! adapter talks to a mock server that echoes the requested model back, so the
//! model and metadata priced are the ones the adapter produces.
//!
//! The tests use only API that existed before #1148/#1149, so they also compile
//! against the unfixed crate, and fail there.
#![cfg(feature = "native")]

use agenkit::adapters::{
    AnthropicAgent, AnthropicConfig, BedrockConfig, GeminiAdapter, GeminiConfig, LiteLLMAdapter,
    LiteLLMConfig, OllamaAgent, OllamaConfig, OpenAIAgent, OpenAIConfig,
};
use agenkit::budget::limiter::BudgetAction;
use agenkit::budget::{
    BudgetConfig, BudgetError, BudgetLimiter, CostStorage, CostTracker, InMemoryCostStorage,
    ModelPricing, ModelRates,
};
use agenkit::core::{Agent, AgentError, Message};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::Arc;

const M: i64 = 1_000_000;

/// A hard cap: `BudgetAction::Error`, whose unknown-model policy is `Error`.
fn hard_cap() -> BudgetConfig {
    BudgetConfig {
        session_limit: None,
        agent_limit: None,
        global_limit: Some(1_000.0),
        action: BudgetAction::Error,
        warning_threshold: 0.8,
    }
}

/// What a hard-capped call recorded.
struct Outcome {
    result: Result<Message, BudgetError>,
    cost: f64,
    input_tokens: usize,
    output_tokens: usize,
    /// The record was priced as an unknown model.
    unknown: bool,
}

async fn run_hard_capped<A: Agent + 'static>(agent: A) -> Outcome {
    run_hard_capped_with(agent, ModelPricing::new()).await
}

async fn run_hard_capped_with<A: Agent + 'static>(agent: A, pricing: ModelPricing) -> Outcome {
    let storage = InMemoryCostStorage::new();
    let tracker = CostTracker::with_storage_and_pricing(Arc::new(storage.clone()), pricing);
    let limiter = BudgetLimiter::new(agent, "agent".to_string(), tracker.clone(), hard_cap());
    let result = limiter
        .process_with_budget(&Message::with_text("user", "hi"), "s")
        .await;

    let records = storage.get_all_records().await.unwrap();
    assert_eq!(records.len(), 1, "one call, one record: {records:?}");
    let record = &records[0];
    Outcome {
        result,
        cost: tracker.get_global_cost().await.unwrap(),
        input_tokens: record.input_tokens,
        output_tokens: record.output_tokens,
        unknown: record
            .metadata
            .as_ref()
            .is_some_and(|m| m.get("unknown_model_policy").is_some()),
    }
}

/// The `model` field of a JSON request body.
fn requested_model(request: &mockito::Request) -> String {
    let body: Value = serde_json::from_slice(request.body().unwrap()).unwrap();
    body["model"].as_str().unwrap().to_string()
}

/// A mock server answering `POST path` with `respond(requested model)`.
async fn echo_server(
    path: &str,
    respond: fn(&str) -> Value,
) -> (mockito::ServerGuard, mockito::Mock) {
    let mut server = mockito::Server::new_async().await;
    let mock = server
        .mock("POST", path)
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body_from_request(move |request| {
            respond(&requested_model(request)).to_string().into_bytes()
        })
        .create_async()
        .await;
    (server, mock)
}

fn anthropic_response(model: &str) -> Value {
    json!({
        "id": "msg_1", "type": "message", "role": "assistant",
        "content": [{"type": "text", "text": "ok"}],
        "model": model, "stop_reason": "end_turn",
        "usage": {"input_tokens": M, "output_tokens": M},
    })
}

fn openai_response(model: &str) -> Value {
    json!({
        "id": "chatcmpl-1", "object": "chat.completion", "model": model,
        "choices": [{
            "index": 0, "finish_reason": "stop",
            "message": {"role": "assistant", "content": "ok"},
        }],
        "usage": {"prompt_tokens": M, "completion_tokens": M, "total_tokens": 2 * M},
    })
}

fn ollama_response(model: &str) -> Value {
    json!({
        "model": model, "done": true,
        "message": {"role": "assistant", "content": "ok"},
        "prompt_eval_count": M, "eval_count": M,
    })
}

async fn anthropic_default() -> Outcome {
    let (server, mock) = echo_server("/v1/messages", anthropic_response).await;
    let agent = AnthropicAgent::new(AnthropicConfig {
        api_key: "test-key".to_string(),
        api_base: server.url(),
        ..Default::default()
    });
    let outcome = run_hard_capped(agent).await;
    mock.assert_async().await;
    outcome
}

async fn openai_with(model: Option<&str>) -> Outcome {
    let (server, mock) = echo_server("/v1/chat/completions", openai_response).await;
    let mut config = OpenAIConfig {
        api_key: "test-key".to_string(),
        api_base: server.url(),
        ..Default::default()
    };
    if let Some(model) = model {
        config.model = model.to_string();
    }
    let outcome = run_hard_capped(OpenAIAgent::new(config)).await;
    mock.assert_async().await;
    outcome
}

/// An OpenAI-shaped response reporting the model without its LiteLLM route
/// (`llama2` for `ollama/llama2`), as a proxy may.
fn openai_response_without_route(model: &str) -> Value {
    openai_response(model.split_once('/').map_or(model, |(_, bare)| bare))
}

async fn litellm_with(model: Option<&str>) -> Outcome {
    litellm_answered_by(model, openai_response).await
}

async fn litellm_answered_by(model: Option<&str>, respond: fn(&str) -> Value) -> Outcome {
    let (server, mock) = echo_server("/chat/completions", respond).await;
    let mut config = LiteLLMConfig {
        base_url: server.url(),
        ..Default::default()
    };
    if let Some(model) = model {
        config.model = model.to_string();
    }
    let outcome = run_hard_capped(LiteLLMAdapter::new(config)).await;
    mock.assert_async().await;
    outcome
}

async fn ollama_default() -> Outcome {
    ollama_default_with(ModelPricing::new()).await
}

async fn ollama_default_with(pricing: ModelPricing) -> Outcome {
    let (server, mock) = echo_server("/api/chat", ollama_response).await;
    let agent = OllamaAgent::new(OllamaConfig {
        api_base: server.url(),
        ..Default::default()
    });
    let outcome = run_hard_capped_with(agent, pricing).await;
    mock.assert_async().await;
    outcome
}

/// Stands in for an adapter whose endpoint cannot be pointed at a mock
/// server. Gemini and Bedrock both report their configured model as
/// `metadata["model"]` and stamp no system key, so this is what they produce.
struct ConfiguredModel(String);

#[async_trait]
impl Agent for ConfiguredModel {
    fn name(&self) -> &str {
        "configured"
    }

    async fn process(&self, _message: Message) -> Result<Message, AgentError> {
        let mut response = Message::with_text("assistant", "ok");
        response.metadata.insert("model".to_string(), json!(self.0));
        response.metadata.insert(
            "usage".to_string(),
            json!({"prompt_tokens": M, "completion_tokens": M, "total_tokens": 2 * M}),
        );
        Ok(response)
    }
}

/// Guard (#1149): every adapter's default model prices under a hard cap,
/// without `UnknownModelError`, or is free.
///
/// `OpenAICompatibleAgent` is not covered: its default model, `llama-2-7b`,
/// is a placeholder for whatever a self-hosted vLLM/llama.cpp/SGLang server
/// serves, and those systems are not in `FREE_SYSTEMS` (only Ollama is, #1148).
#[tokio::test]
async fn every_adapter_default_model_prices_under_a_hard_cap() {
    // Gemini and Bedrock call fixed Google and AWS endpoints; build the Gemini
    // adapter to show its default config is usable, then price what it reports.
    let gemini = GeminiConfig {
        api_key: "test-key".to_string(),
        ..Default::default()
    };
    GeminiAdapter::new(gemini.clone()).expect("default Gemini config builds an adapter");
    let bedrock = BedrockConfig::default();

    let outcomes = [
        ("anthropic", anthropic_default().await),
        ("openai", openai_with(None).await),
        ("litellm", litellm_with(None).await),
        ("ollama", ollama_default().await),
        (
            "gemini",
            run_hard_capped(ConfiguredModel(gemini.model)).await,
        ),
        (
            "bedrock",
            run_hard_capped(ConfiguredModel(bedrock.model)).await,
        ),
    ];

    let mut failures = Vec::new();
    for (adapter, outcome) in &outcomes {
        if let Err(err) = &outcome.result {
            failures.push(format!("{adapter}: {err}"));
        } else if outcome.unknown {
            failures.push(format!("{adapter}: recorded as an unknown model"));
        }
    }
    assert!(
        failures.is_empty(),
        "default models that a hard cap rejects:\n{}",
        failures.join("\n")
    );
}

/// #1148: the Ollama adapter's default model (`llama2`) costs $0 under a hard
/// cap and does not fail; its tokens are still recorded.
#[tokio::test]
async fn ollama_default_model_is_free_under_a_hard_cap() {
    let outcome = ollama_default().await;
    assert!(outcome.result.is_ok(), "{:?}", outcome.result.err());
    assert_eq!(outcome.cost, 0.0);
    assert!(!outcome.unknown, "a free model is not an unknown one");
    assert_eq!(outcome.input_tokens, 1_000_000);
    assert_eq!(outcome.output_tokens, 1_000_000);
}

/// #1148 precedence: rates you set for a local model win over the free rule.
#[tokio::test]
async fn ollama_model_with_user_rates_is_charged_them() {
    let pricing = ModelPricing::new();
    pricing.set_rates("llama2", ModelRates::new(1.0, 2.0)).await;
    let outcome = ollama_default_with(pricing).await;
    assert!(outcome.result.is_ok(), "{:?}", outcome.result.err());
    assert!(
        (outcome.cost - 3.0).abs() < 1e-9,
        "recorded {}",
        outcome.cost
    );
    assert!(!outcome.unknown);
}

/// #1148: a LiteLLM route to Ollama (`ollama/llama2`) costs $0 under a hard cap.
#[tokio::test]
async fn litellm_ollama_route_is_free_under_a_hard_cap() {
    for model in ["ollama/llama2", "ollama_chat/llama3"] {
        let outcome = litellm_with(Some(model)).await;
        assert!(
            outcome.result.is_ok(),
            "{model}: {:?}",
            outcome.result.err()
        );
        assert_eq!(outcome.cost, 0.0, "{model}");
        assert!(!outcome.unknown, "{model}");
        assert_eq!(outcome.input_tokens, 1_000_000, "{model}");
    }
}

/// #1148: an Ollama route stays free when the proxy reports the bare model
/// (`llama2`): the adapter stamps the route prefix as the gen_ai system.
#[tokio::test]
async fn litellm_ollama_route_is_free_when_the_proxy_drops_the_prefix() {
    for model in ["ollama/llama2", "ollama_chat/llama3"] {
        let outcome = litellm_answered_by(Some(model), openai_response_without_route).await;
        assert!(
            outcome.result.is_ok(),
            "{model}: {:?}",
            outcome.result.err()
        );
        assert_eq!(outcome.cost, 0.0, "{model}");
        assert!(!outcome.unknown, "{model}");
    }
}

/// Negative control: an unknown cloud model still fails under a hard cap, and
/// is recorded at the highest known rates.
#[tokio::test]
async fn unknown_cloud_model_still_fails_under_a_hard_cap() {
    for (adapter, outcome) in [
        ("openai", openai_with(Some("gpt-99-imaginary")).await),
        ("litellm", litellm_with(Some("gpt-99-imaginary")).await),
    ] {
        match &outcome.result {
            Err(BudgetError::UnknownModel { model }) => {
                assert_eq!(model, "gpt-99-imaginary", "{adapter}")
            }
            other => panic!("{adapter}: want BudgetError::UnknownModel, got {other:?}"),
        }
        assert!(outcome.unknown, "{adapter}");
        assert!(outcome.cost > 0.0, "{adapter}: recorded ${}", outcome.cost);
    }
}
