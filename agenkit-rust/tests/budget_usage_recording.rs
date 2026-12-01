//! #1131: `BudgetLimiter` records the cost of every adapter's real usage shape.
//!
//! Before #1131 the Rust limiter checked limits and forwarded the call, but
//! never recorded a cost, so a hard budget never fired. These tests use only API
//! that existed before the fix (`BudgetLimiter::new`, `Agent::process`,
//! `process_with_session`, `CostTracker::get_*_cost`), so they also compile
//! against the unfixed limiter, and fail there.

use agenkit::budget::limiter::BudgetAction;
use agenkit::budget::{BudgetConfig, BudgetLimiter, CostTracker};
use agenkit::core::{Agent, AgentError, Message};
use async_trait::async_trait;
use serde_json::{json, Value};

/// Returns a fixed `model` and `usage`, as an LLM adapter puts them in
/// response metadata.
struct AdapterLike {
    model: &'static str,
    usage: Value,
}

#[async_trait]
impl Agent for AdapterLike {
    fn name(&self) -> &str {
        "assistant"
    }

    async fn process(&self, _message: Message) -> Result<Message, AgentError> {
        let mut response = Message::with_text("assistant", "ok");
        response
            .metadata
            .insert("model".to_string(), json!(self.model));
        response
            .metadata
            .insert("usage".to_string(), self.usage.clone());
        Ok(response)
    }
}

fn budget(session: Option<f64>, global: Option<f64>) -> BudgetConfig {
    BudgetConfig {
        session_limit: session,
        agent_limit: None,
        global_limit: global,
        action: BudgetAction::Error,
        warning_threshold: 0.8,
    }
}

fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

const M: i32 = 1_000_000;

/// Key names and value types as each adapter in `src/adapters` emits them. The
/// adapters serialize `i32` counts, so they arrive as JSON integers.
fn adapter_shapes() -> Vec<(&'static str, &'static str, Value, f64)> {
    vec![
        (
            // anthropic.rs: input_tokens/output_tokens/total_tokens, model from the response
            "anthropic",
            "claude-sonnet-5",
            json!({"input_tokens": M, "output_tokens": M, "total_tokens": 2 * M}),
            12.00,
        ),
        (
            // bedrock.rs: prompt/completion/total, plus cache counts when caching is active;
            // model is the configured inference-profile ID
            "bedrock",
            "us.anthropic.claude-sonnet-5",
            json!({
                "prompt_tokens": M, "completion_tokens": M, "total_tokens": 2 * M,
                "cache_read_tokens": M, "cache_creation_tokens": M,
            }),
            2.00 + 10.00 + 0.20 + 2.50,
        ),
        (
            "bedrock without cache",
            "us.anthropic.claude-sonnet-5",
            json!({"prompt_tokens": M, "completion_tokens": M, "total_tokens": 2 * M}),
            12.00,
        ),
        (
            // openai.rs: prompt/completion/total, model from the response
            "openai",
            "gpt-4o",
            json!({"prompt_tokens": M, "completion_tokens": M, "total_tokens": 2 * M}),
            12.50,
        ),
        (
            // The dated ID the OpenAI API actually returns in `model`, priced as
            // gpt-4o rather than failing as an unknown model under the hard cap
            "openai (dated snapshot ID)",
            "gpt-4o-2024-08-06",
            json!({"prompt_tokens": M, "completion_tokens": M, "total_tokens": 2 * M}),
            12.50,
        ),
        (
            // gemini.rs: prompt_token_count etc. mapped to prompt/completion/total
            "gemini",
            "gemini-pro",
            json!({"prompt_tokens": M, "completion_tokens": M, "total_tokens": 2 * M}),
            2.00,
        ),
        (
            // ollama.rs: prompt_eval_count/eval_count mapped to prompt/completion/total
            "ollama",
            "gpt-3.5-turbo",
            json!({"prompt_tokens": M, "completion_tokens": M, "total_tokens": 2 * M}),
            2.00,
        ),
        (
            // litellm.rs: prompt/completion/total, model from the response
            "litellm",
            "gpt-4-turbo",
            json!({"prompt_tokens": M, "completion_tokens": M, "total_tokens": 2 * M}),
            40.00,
        ),
        (
            // openai_compatible.rs: prompt/completion/total, model from the response
            "openai-compatible",
            "gpt-3.5-turbo",
            json!({"prompt_tokens": M, "completion_tokens": M, "total_tokens": 2 * M}),
            2.00,
        ),
        (
            // Float counts, as a remote agent's JSON may carry them
            "remote (float values)",
            "us.anthropic.claude-sonnet-5",
            json!({"prompt_tokens": 1_000_000.0, "completion_tokens": 1_000_000.0}),
            12.00,
        ),
        (
            // Anthropic's raw cache key names
            "anthropic raw cache keys",
            "claude-sonnet-5",
            json!({
                "input_tokens": M, "output_tokens": 0,
                "cache_read_input_tokens": M, "cache_creation_input_tokens": M,
            }),
            2.00 + 0.20 + 2.50,
        ),
    ]
}

#[tokio::test]
async fn records_cost_for_every_adapter_usage_shape() {
    let mut failures = Vec::new();
    for (adapter, model, usage, want) in adapter_shapes() {
        let tracker = CostTracker::new();
        let limiter = BudgetLimiter::new(
            AdapterLike { model, usage },
            "assistant".to_string(),
            tracker.clone(),
            budget(None, Some(1000.0)),
        );

        if let Err(err) = limiter.process(Message::with_text("user", "hi")).await {
            failures.push(format!("{adapter}: process failed: {err}"));
            continue;
        }
        let got = tracker.get_global_cost().await.unwrap();
        if !approx(got, want) {
            failures.push(format!("{adapter}: recorded ${got:.4}, want ${want:.4}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The #1131 reproduction: a $0.50 hard global budget. The first 1M + 1M call on
/// claude-sonnet-5 costs $12.00; the second must fail. Before the fix the first
/// call recorded $0 and every later call went through.
#[tokio::test]
async fn hard_global_budget_fires_on_the_second_call() {
    let tracker = CostTracker::new();
    let limiter = BudgetLimiter::new(
        AdapterLike {
            model: "claude-sonnet-5",
            usage: json!({"input_tokens": M, "output_tokens": M}),
        },
        "assistant".to_string(),
        tracker.clone(),
        budget(None, Some(0.50)),
    );

    limiter
        .process(Message::with_text("user", "1"))
        .await
        .expect("first call is under budget");
    let recorded = tracker.get_global_cost().await.unwrap();
    assert!(
        approx(recorded, 12.00),
        "after one call: ${recorded:.4} recorded, want $12.00"
    );

    match limiter.process(Message::with_text("user", "2")).await {
        Err(AgentError::ProcessingError(msg)) => assert!(
            msg.contains("Budget limit exceeded: global budget exceeded"),
            "{msg}"
        ),
        other => panic!("second call: want the budget-exceeded error, got {other:?}"),
    }
}

/// The same with a session budget and the Bedrock shape and ID.
#[tokio::test]
async fn hard_session_budget_fires_on_the_second_call() {
    let tracker = CostTracker::new();
    let limiter = BudgetLimiter::new(
        AdapterLike {
            model: "us.anthropic.claude-sonnet-5",
            usage: json!({"prompt_tokens": M, "completion_tokens": M, "total_tokens": 2 * M}),
        },
        "assistant".to_string(),
        tracker.clone(),
        budget(Some(0.50), None),
    );
    let msg = Message::with_text("user", "hi");

    limiter
        .process_with_session(&msg, "user-1")
        .await
        .expect("first call is under budget");
    let recorded = tracker.get_session_cost("user-1").await.unwrap();
    assert!(
        approx(recorded, 12.00),
        "after one call: ${recorded:.4} recorded, want $12.00"
    );

    match limiter.process_with_session(&msg, "user-1").await {
        Err(AgentError::ProcessingError(msg)) => assert!(
            msg.contains("Budget limit exceeded: session budget exceeded"),
            "{msg}"
        ),
        other => panic!("second call: want the budget-exceeded error, got {other:?}"),
    }
    // Another session is unaffected.
    assert!(limiter.process_with_session(&msg, "user-2").await.is_ok());
}
