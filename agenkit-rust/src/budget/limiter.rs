//! Budget limiting middleware for enforcing cost constraints.

use crate::adapters::usage::usage_from_message;
use crate::adapters::METADATA_KEY_GEN_AI_SYSTEM;
use crate::budget::tracker::CostTracker;
use crate::core::{Agent, AgentError, IntrospectionResult, Message};
use async_trait::async_trait;
use serde_json::json;
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;
use thiserror::Error;
use tracing::{debug, warn};

/// Budget limit errors.
#[derive(Error, Debug)]
pub enum BudgetError {
    #[error("session budget exceeded: ${0:.4} >= ${1:.4}")]
    SessionLimitExceeded(f64, f64),

    #[error("agent budget exceeded: ${0:.4} >= ${1:.4}")]
    AgentLimitExceeded(f64, f64),

    #[error("global budget exceeded: ${0:.4} >= ${1:.4}")]
    GlobalLimitExceeded(f64, f64),

    #[error("budget tracking error: {0}")]
    TrackingError(String),

    /// A response came from a model with no known price under
    /// [`UnknownModelPolicy::Error`]. The call's usage has already been recorded
    /// at the highest known rates ([`ModelPricing::max_rates`]), so the budget
    /// stays conservative. Price the model with
    /// [`ModelPricing::set_rates`] (via [`CostTracker::pricing`]) to clear it.
    ///
    /// [`ModelPricing::max_rates`]: crate::budget::ModelPricing::max_rates
    /// [`ModelPricing::set_rates`]: crate::budget::ModelPricing::set_rates
    #[error(
        "budget: no price for model {model:?}; set one with CostTracker::pricing().set_rates() \
         or choose another UnknownModelPolicy (its usage was recorded at the highest known rates)"
    )]
    UnknownModel { model: String },

    /// The wrapped agent failed.
    #[error(transparent)]
    Agent(#[from] AgentError),
}

/// Converts for the [`Agent`] trait path. Exceeded limits keep their pre-#1131
/// form, `ProcessingError("Budget limit exceeded: ...")`; an unknown model is a
/// `ConfigurationError` naming the model; the wrapped agent's own errors pass
/// through unchanged.
impl From<BudgetError> for AgentError {
    fn from(err: BudgetError) -> Self {
        match err {
            BudgetError::Agent(e) => e,
            BudgetError::UnknownModel { .. } => AgentError::ConfigurationError(err.to_string()),
            other => AgentError::ProcessingError(format!("Budget limit exceeded: {}", other)),
        }
    }
}

/// How [`BudgetLimiter`] prices a response from a model with no known price.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnknownModelPolicy {
    /// Record the usage at the highest known rates, then fail the call with
    /// [`BudgetError::UnknownModel`]. The default when the action is
    /// [`BudgetAction::Error`]: a hard cap must not silently price a model at
    /// near zero.
    Error,
    /// Record the usage at [`ModelPricing::default_rates`] ($0.01 per 1M
    /// tokens) and log a warning. The default for the other actions.
    ///
    /// [`ModelPricing::default_rates`]: crate::budget::ModelPricing::default_rates
    DefaultPrice,
    /// Record the usage at the highest known rates and log a warning.
    MaxKnownPrice,
}

impl UnknownModelPolicy {
    /// The policy used when none is set: `Error` for a hard cap
    /// ([`BudgetAction::Error`]), `DefaultPrice` otherwise.
    pub fn default_for(action: &BudgetAction) -> Self {
        match action {
            BudgetAction::Error => Self::Error,
            BudgetAction::Warning | BudgetAction::SwitchModel(_) => Self::DefaultPrice,
        }
    }

    /// The policy's name, as accepted by [`FromStr`].
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::DefaultPrice => "default_price",
            Self::MaxKnownPrice => "max_known_price",
        }
    }
}

impl fmt::Display for UnknownModelPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for UnknownModelPolicy {
    type Err = String;

    /// Parse `"error"`, `"default_price"` or `"max_known_price"`.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "error" => Ok(Self::Error),
            "default_price" => Ok(Self::DefaultPrice),
            "max_known_price" => Ok(Self::MaxKnownPrice),
            _ => Err(format!(
                "unknown_model_policy must be 'error', 'default_price' or 'max_known_price', got: {}",
                s
            )),
        }
    }
}

/// Budget enforcement action.
#[derive(Debug, Clone, PartialEq)]
pub enum BudgetAction {
    /// Raise an error when limit exceeded
    Error,
    /// Log a warning when limit exceeded
    Warning,
    /// Switch to a cheaper model when limit exceeded
    SwitchModel(String),
}

impl FromStr for BudgetAction {
    type Err = String;

    /// Parse action from string.
    ///
    /// Accepts `"error"`, `"warning"`, or `"switch:<model>"`.
    ///
    /// This was an inherent `BudgetAction::from_str` shadowing the standard trait
    /// method (#778). The signature is unchanged, so `BudgetAction::from_str(s)` still
    /// compiles for callers with `std::str::FromStr` in scope, and `s.parse()` now
    /// works too.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "error" => Ok(BudgetAction::Error),
            "warning" => Ok(BudgetAction::Warning),
            s if s.starts_with("switch:") => {
                let model = s.strip_prefix("switch:").unwrap();
                Ok(BudgetAction::SwitchModel(model.to_string()))
            }
            _ => Err(format!("Unknown budget action: {}", s)),
        }
    }
}

/// Budget limiter configuration.
#[derive(Debug, Clone)]
pub struct BudgetConfig {
    /// Session budget limit (USD)
    pub session_limit: Option<f64>,

    /// Agent budget limit (USD)
    pub agent_limit: Option<f64>,

    /// Global budget limit (USD)
    pub global_limit: Option<f64>,

    /// Action to take when limit exceeded
    pub action: BudgetAction,

    /// Warning threshold (percentage of limit, 0.0-1.0)
    pub warning_threshold: f64,
}

impl Default for BudgetConfig {
    fn default() -> Self {
        Self {
            session_limit: Some(10.0),
            agent_limit: Some(100.0),
            global_limit: Some(500.0),
            action: BudgetAction::Error,
            warning_threshold: 0.8,
        }
    }
}

/// Budget configuration builder.
pub struct BudgetConfigBuilder {
    config: BudgetConfig,
}

impl BudgetConfigBuilder {
    /// Create a new builder.
    pub fn new() -> Self {
        Self {
            config: BudgetConfig::default(),
        }
    }

    /// Set session limit.
    pub fn session_limit(mut self, limit: f64) -> Self {
        self.config.session_limit = Some(limit);
        self
    }

    /// Set agent limit.
    pub fn agent_limit(mut self, limit: f64) -> Self {
        self.config.agent_limit = Some(limit);
        self
    }

    /// Set global limit.
    pub fn global_limit(mut self, limit: f64) -> Self {
        self.config.global_limit = Some(limit);
        self
    }

    /// Set action.
    ///
    /// An unrecognised action string is ignored and the previous action kept. That is
    /// deliberate for a builder that cannot return an error, but it is silent, so it
    /// is logged -- otherwise a typo like `"warn"` leaves the default `Error` action
    /// in place with no indication (#778).
    pub fn action(mut self, action: &str) -> Self {
        match action.parse::<BudgetAction>() {
            Ok(parsed) => self.config.action = parsed,
            Err(err) => warn!("ignoring invalid budget action: {}", err),
        }
        self
    }

    /// Set warning threshold.
    pub fn warning_threshold(mut self, threshold: f64) -> Self {
        self.config.warning_threshold = threshold;
        self
    }

    /// Build the configuration.
    pub fn build(self) -> BudgetConfig {
        self.config
    }
}

impl Default for BudgetConfigBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// Budget limiter middleware.
///
/// Before each call it checks the session, agent and global limits; after each
/// call it records the response's cost in the tracker. Usage is read from the
/// response's `metadata["usage"]` with [`usage_from_message`], so every
/// adapter's shape is priced (`prompt_tokens`/`completion_tokens`, Anthropic's
/// `input_tokens`/`output_tokens`, and prompt-cache reads and writes), and the
/// model from `metadata["model"]` (`"unknown"` when absent). A response with no
/// usage records nothing. Before #1131 the limiter recorded nothing at all, so
/// limits only fired for costs recorded by hand with
/// [`CostTracker::record_cost`]; if you did that around a `BudgetLimiter`,
/// stop, or each call is counted twice.
///
/// A model with no known price is handled by the limiter's
/// [`UnknownModelPolicy`]; see [`with_unknown_model_policy`](Self::with_unknown_model_policy).
/// A response from a free system ([`is_free`]: `metadata["gen_ai_system"]`
/// is `"ollama"`, as the Ollama adapter sets it, or the model is a LiteLLM
/// `ollama/` route) records its tokens at $0 and never fails as an unknown
/// model, even under a hard cap, unless you set rates for its model, which
/// win (#1148; see [`ModelPricing::rates_for`]).
///
/// [`is_free`]: crate::budget::is_free
/// [`ModelPricing::rates_for`]: crate::budget::ModelPricing::rates_for
///
/// # Example
///
/// ```
/// use agenkit::budget::{BudgetAction, BudgetConfig, BudgetError, BudgetLimiter, CostTracker};
/// use agenkit::core::{Agent, AgentError, Message};
/// use serde_json::json;
///
/// # struct Llm;
/// # #[async_trait::async_trait]
/// # impl Agent for Llm {
/// #     fn name(&self) -> &str { "llm" }
/// #     async fn process(&self, _m: Message) -> Result<Message, AgentError> {
/// #         let mut r = Message::with_text("assistant", "ok");
/// #         r.metadata.insert("model".into(), json!("us.anthropic.claude-sonnet-5"));
/// #         r.metadata.insert("usage".into(), json!({"prompt_tokens": 1_000_000, "completion_tokens": 1_000_000}));
/// #         Ok(r)
/// #     }
/// # }
/// # #[tokio::main] async fn main() {
/// let tracker = CostTracker::new();
/// let config = BudgetConfig {
///     session_limit: None,
///     agent_limit: None,
///     global_limit: Some(0.50),
///     action: BudgetAction::Error,
///     warning_threshold: 0.8,
/// };
/// let limiter = BudgetLimiter::new(Llm, "llm".to_string(), tracker.clone(), config);
///
/// let msg = Message::with_text("user", "hi");
/// limiter.process_with_budget(&msg, "s1").await.unwrap(); // records $12.00
/// assert!(matches!(
///     limiter.process_with_budget(&msg, "s1").await,
///     Err(BudgetError::GlobalLimitExceeded(..))
/// ));
/// # }
/// ```
pub struct BudgetLimiter<A: Agent> {
    agent: Arc<A>,
    agent_name: String,
    tracker: CostTracker,
    config: BudgetConfig,
    unknown_model_policy: UnknownModelPolicy,
}

impl<A: Agent + 'static> BudgetLimiter<A> {
    /// Create a new budget limiter. The unknown-model policy defaults to
    /// [`UnknownModelPolicy::default_for`] the configured action.
    pub fn new(agent: A, agent_name: String, tracker: CostTracker, config: BudgetConfig) -> Self {
        let unknown_model_policy = UnknownModelPolicy::default_for(&config.action);
        Self {
            agent: Arc::new(agent),
            agent_name,
            tracker,
            config,
            unknown_model_policy,
        }
    }

    /// Set how a response from a model with no known price is recorded.
    ///
    /// # Example
    ///
    /// ```
    /// use agenkit::budget::{BudgetConfig, BudgetLimiter, CostTracker, UnknownModelPolicy};
    /// # use agenkit::core::{Agent, AgentError, Message};
    /// # struct Local;
    /// # #[async_trait::async_trait]
    /// # impl Agent for Local {
    /// #     fn name(&self) -> &str { "local" }
    /// #     async fn process(&self, m: Message) -> Result<Message, AgentError> { Ok(m) }
    /// # }
    ///
    /// let limiter = BudgetLimiter::new(Local, "local".into(), CostTracker::new(), BudgetConfig::default())
    ///     .with_unknown_model_policy(UnknownModelPolicy::MaxKnownPrice);
    /// assert_eq!(limiter.unknown_model_policy(), UnknownModelPolicy::MaxKnownPrice);
    /// ```
    pub fn with_unknown_model_policy(mut self, policy: UnknownModelPolicy) -> Self {
        self.unknown_model_policy = policy;
        self
    }

    /// The policy for responses from a model with no known price.
    pub fn unknown_model_policy(&self) -> UnknownModelPolicy {
        self.unknown_model_policy
    }

    /// Check if budget limits are exceeded.
    async fn check_limits(&self, session_id: &str) -> Result<(), BudgetError> {
        // Check session limit
        if let Some(session_limit) = self.config.session_limit {
            let session_cost = self
                .tracker
                .get_session_cost(session_id)
                .await
                .map_err(BudgetError::TrackingError)?;

            if session_cost >= session_limit {
                return Err(BudgetError::SessionLimitExceeded(
                    session_cost,
                    session_limit,
                ));
            }

            // Check warning threshold
            if session_cost >= session_limit * self.config.warning_threshold {
                warn!(
                    "Session {} approaching budget limit: ${:.4} / ${:.4}",
                    session_id, session_cost, session_limit
                );
            }
        }

        // Check agent limit
        if let Some(agent_limit) = self.config.agent_limit {
            let agent_cost = self
                .tracker
                .get_agent_cost(&self.agent_name)
                .await
                .map_err(BudgetError::TrackingError)?;

            if agent_cost >= agent_limit {
                return Err(BudgetError::AgentLimitExceeded(agent_cost, agent_limit));
            }

            // Check warning threshold
            if agent_cost >= agent_limit * self.config.warning_threshold {
                warn!(
                    "Agent {} approaching budget limit: ${:.4} / ${:.4}",
                    self.agent_name, agent_cost, agent_limit
                );
            }
        }

        // Check global limit
        if let Some(global_limit) = self.config.global_limit {
            let global_cost = self
                .tracker
                .get_global_cost()
                .await
                .map_err(BudgetError::TrackingError)?;

            if global_cost >= global_limit {
                return Err(BudgetError::GlobalLimitExceeded(global_cost, global_limit));
            }

            // Check warning threshold
            if global_cost >= global_limit * self.config.warning_threshold {
                warn!(
                    "Global budget approaching limit: ${:.4} / ${:.4}",
                    global_cost, global_limit
                );
            }
        }

        Ok(())
    }

    /// Handle budget exceeded based on action.
    fn handle_budget_exceeded(&self, error: BudgetError) -> Result<(), BudgetError> {
        match self.config.action {
            BudgetAction::Error => Err(error),
            BudgetAction::Warning => {
                warn!("Budget limit exceeded: {}", error);
                Ok(())
            }
            BudgetAction::SwitchModel(ref model) => {
                warn!("Budget limit exceeded, switching to model: {}", model);
                // In a real implementation, we would modify the message to use the cheaper model
                Ok(())
            }
        }
    }

    /// Record the cost of a response's token usage.
    ///
    /// Priced by [`CostTracker::record_system_usage`], so a free response
    /// ([`is_free`](crate::budget::is_free)) is recorded at $0 unless you
    /// priced its model. Returns
    /// [`BudgetError::UnknownModel`], after recording, when the policy is
    /// [`UnknownModelPolicy::Error`] and the model has no known price. Any
    /// other recording failure is logged, not returned: the call succeeded.
    async fn record_response_cost(
        &self,
        session_id: &str,
        response: &Message,
    ) -> Result<(), BudgetError> {
        let Some(usage) = usage_from_message(response) else {
            debug!("No usage metadata in response, skipping cost recording");
            return Ok(());
        };

        let model = response
            .metadata
            .get("model")
            .and_then(|m| m.as_str())
            .filter(|m| !m.is_empty())
            .unwrap_or("unknown");
        let system = response
            .metadata
            .get(METADATA_KEY_GEN_AI_SYSTEM)
            .and_then(|s| s.as_str());

        let mut metadata = json!({ "model": model });
        if let Some(message_id) = response.metadata.get("message_id") {
            metadata["message_id"] = message_id.clone();
        }
        if let Some(system) = system {
            metadata[METADATA_KEY_GEN_AI_SYSTEM] = json!(system);
        }

        match self
            .tracker
            .record_system_usage(
                session_id,
                &self.agent_name,
                system,
                model,
                &usage,
                self.unknown_model_policy,
                Some(metadata),
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(err @ BudgetError::UnknownModel { .. }) => Err(err),
            Err(err) => {
                warn!("Failed to record cost: {}", err);
                Ok(())
            }
        }
    }

    /// Process a message for a session, returning a typed [`BudgetError`].
    ///
    /// Checks the limits, calls the wrapped agent, then records the response's
    /// cost. The errors are a limit that was exceeded under
    /// [`BudgetAction::Error`], [`BudgetError::UnknownModel`] (the call's
    /// usage is recorded first), or the wrapped agent's own error as
    /// [`BudgetError::Agent`]. [`process_with_session`](Self::process_with_session)
    /// and [`Agent::process`] are the same call with the error converted to
    /// [`AgentError`].
    pub async fn process_with_budget(
        &self,
        message: &Message,
        session_id: &str,
    ) -> Result<Message, BudgetError> {
        // Check budget before processing
        if let Err(e) = self.check_limits(session_id).await {
            self.handle_budget_exceeded(e)?;
        }

        // Process message
        let response = self.agent.process(message.clone()).await?;

        // Record cost after processing
        self.record_response_cost(session_id, &response).await?;

        Ok(response)
    }

    /// Process message with session tracking.
    ///
    /// See [`process_with_budget`](Self::process_with_budget); errors are
    /// converted to [`AgentError`] as described on `From<BudgetError>`.
    pub async fn process_with_session(
        &self,
        message: &Message,
        session_id: &str,
    ) -> Result<Message, AgentError> {
        self.process_with_budget(message, session_id)
            .await
            .map_err(AgentError::from)
    }
}

#[async_trait]
impl<A: Agent + 'static> Agent for BudgetLimiter<A> {
    fn name(&self) -> &str {
        &self.agent_name
    }

    fn capabilities(&self) -> Vec<String> {
        self.agent.capabilities()
    }

    fn introspect(&self) -> IntrospectionResult {
        let mut result = self.agent.introspect();
        result.metadata.insert(
            "budget_limiter".to_string(),
            serde_json::json!({
                "session_limit": self.config.session_limit,
                "agent_limit": self.config.agent_limit,
                "global_limit": self.config.global_limit,
                "action": format!("{:?}", self.config.action),
                "warning_threshold": self.config.warning_threshold,
                "unknown_model_policy": self.unknown_model_policy.as_str(),
            }),
        );
        result
    }

    async fn process(&self, message: Message) -> Result<Message, AgentError> {
        // Default session for Agent trait compatibility
        self.process_with_session(&message, "default").await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::pricing::ModelRates;
    use crate::budget::tracker::{CostStorage, InMemoryCostStorage};

    struct TestAgent;

    #[async_trait]
    impl Agent for TestAgent {
        fn name(&self) -> &str {
            "test"
        }

        async fn process(&self, _message: Message) -> Result<Message, AgentError> {
            Ok(Message::with_text("assistant", "response"))
        }
    }

    #[tokio::test]
    async fn test_budget_limiter_within_limits() {
        let tracker = CostTracker::new();

        // Record a small cost
        tracker
            .record_cost("session-1", "agent-1", "gpt-3.5-turbo", 100, 50, 0, None)
            .await
            .unwrap();

        let config = BudgetConfig {
            session_limit: Some(10.0),
            agent_limit: Some(100.0),
            global_limit: Some(500.0),
            action: BudgetAction::Error,
            warning_threshold: 0.8,
        };

        let agent = TestAgent;
        let limiter = BudgetLimiter::new(agent, "agent-1".to_string(), tracker, config);

        let msg = Message::with_text("user", "test");
        let result = limiter.process_with_session(&msg, "session-1").await;

        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_budget_limiter_session_exceeded() {
        let tracker = CostTracker::new();

        // Record a large cost that exceeds session limit
        tracker
            .record_cost_explicit(
                "session-1",
                "agent-1",
                "gpt-4",
                100000,
                50000,
                0,
                15.0,
                0.0,
                None,
            )
            .await
            .unwrap();

        let config = BudgetConfig {
            session_limit: Some(10.0),
            agent_limit: Some(100.0),
            global_limit: Some(500.0),
            action: BudgetAction::Error,
            warning_threshold: 0.8,
        };

        let agent = TestAgent;
        let limiter = BudgetLimiter::new(agent, "agent-1".to_string(), tracker, config);

        let msg = Message::with_text("user", "test");
        let result = limiter.process_with_session(&msg, "session-1").await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_budget_limiter_warning_action() {
        let tracker = CostTracker::new();

        // Record a large cost
        tracker
            .record_cost_explicit(
                "session-1",
                "agent-1",
                "gpt-4",
                100000,
                50000,
                0,
                15.0,
                0.0,
                None,
            )
            .await
            .unwrap();

        let config = BudgetConfig {
            session_limit: Some(10.0),
            agent_limit: Some(100.0),
            global_limit: Some(500.0),
            action: BudgetAction::Warning, // Warning instead of error
            warning_threshold: 0.8,
        };

        let agent = TestAgent;
        let limiter = BudgetLimiter::new(agent, "agent-1".to_string(), tracker, config);

        let msg = Message::with_text("user", "test");
        let result = limiter.process_with_session(&msg, "session-1").await;

        // Should succeed with warning action
        assert!(result.is_ok());
    }

    // --- #1131: recording usage and the unknown-model policy ---

    /// Returns a fixed model and usage, the shape an LLM adapter puts in
    /// response metadata.
    struct UsageAgent {
        model: Option<&'static str>,
        usage: Option<serde_json::Value>,
    }

    impl UsageAgent {
        fn new(model: &'static str, usage: serde_json::Value) -> Self {
            Self {
                model: Some(model),
                usage: Some(usage),
            }
        }
    }

    #[async_trait]
    impl Agent for UsageAgent {
        fn name(&self) -> &str {
            "usage-agent"
        }

        async fn process(&self, _message: Message) -> Result<Message, AgentError> {
            let mut response = Message::with_text("assistant", "ok");
            if let Some(model) = self.model {
                response.metadata.insert("model".to_string(), json!(model));
            }
            if let Some(usage) = &self.usage {
                response.metadata.insert("usage".to_string(), usage.clone());
            }
            Ok(response)
        }
    }

    struct FailingAgent;

    #[async_trait]
    impl Agent for FailingAgent {
        fn name(&self) -> &str {
            "failing"
        }

        async fn process(&self, _message: Message) -> Result<Message, AgentError> {
            Err(AgentError::Timeout("upstream".to_string()))
        }
    }

    fn global_budget(limit: f64, action: BudgetAction) -> BudgetConfig {
        BudgetConfig {
            session_limit: None,
            agent_limit: None,
            global_limit: Some(limit),
            action,
            warning_threshold: 0.8,
        }
    }

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    const LLAMA: &str = "meta.llama3-1-70b-instruct-v1:0";

    /// The Rust table keeps gpt-4 at its $30/M input list price, so that is the
    /// highest known input rate (Go's table tops out at Opus 4's $15).
    const MAX_INPUT_RATE: f64 = 30.00;

    #[tokio::test]
    async fn test_unknown_model_under_hard_cap_fails_and_records_conservatively() {
        let tracker = CostTracker::new();
        let agent = UsageAgent::new(
            LLAMA,
            json!({"prompt_tokens": 1_000_000, "completion_tokens": 0}),
        );
        let limiter = BudgetLimiter::new(
            agent,
            "usage-agent".to_string(),
            tracker.clone(),
            global_budget(100.0, BudgetAction::Error),
        );
        assert_eq!(limiter.unknown_model_policy(), UnknownModelPolicy::Error);

        let msg = Message::with_text("user", "hi");
        match limiter.process_with_budget(&msg, "s").await {
            Err(BudgetError::UnknownModel { model }) => assert_eq!(model, LLAMA),
            other => panic!("want BudgetError::UnknownModel, got {other:?}"),
        }
        // Recorded at the highest known input rate, not the $0.01/M default.
        let recorded = tracker.get_global_cost().await.unwrap();
        assert!(approx(recorded, MAX_INPUT_RATE), "recorded ${recorded}");

        // Through the Agent trait it is a ConfigurationError naming the model.
        match limiter.process(Message::with_text("user", "hi")).await {
            Err(AgentError::ConfigurationError(msg)) => assert!(msg.contains(LLAMA), "{msg}"),
            other => panic!("want AgentError::ConfigurationError, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_unknown_model_policies() {
        let cases = [
            (
                "hard cap, explicit default_price",
                BudgetAction::Error,
                Some(UnknownModelPolicy::DefaultPrice),
                0.01,
            ),
            (
                "warning action defaults to default_price",
                BudgetAction::Warning,
                None,
                0.01,
            ),
            (
                "max_known_price",
                BudgetAction::Warning,
                Some(UnknownModelPolicy::MaxKnownPrice),
                MAX_INPUT_RATE,
            ),
        ];
        for (name, action, policy, want) in cases {
            let tracker = CostTracker::new();
            let agent = UsageAgent::new("local-model", json!({"prompt_tokens": 1_000_000}));
            let mut limiter = BudgetLimiter::new(
                agent,
                "usage-agent".to_string(),
                tracker.clone(),
                global_budget(100.0, action),
            );
            if let Some(policy) = policy {
                limiter = limiter.with_unknown_model_policy(policy);
            }

            let result = limiter
                .process_with_budget(&Message::with_text("user", "hi"), "s")
                .await;
            assert!(result.is_ok(), "{name}: {result:?}");
            let recorded = tracker.get_global_cost().await.unwrap();
            assert!(
                approx(recorded, want),
                "{name}: recorded ${recorded}, want ${want}"
            );
        }
    }

    #[tokio::test]
    async fn test_pricing_a_model_clears_unknown_model_error() {
        let tracker = CostTracker::new();
        tracker
            .pricing()
            .set_rates("local-model", ModelRates::default()) // a free local model
            .await;
        let agent = UsageAgent::new("local-model", json!({"prompt_tokens": 1_000_000}));
        let limiter = BudgetLimiter::new(
            agent,
            "usage-agent".to_string(),
            tracker.clone(),
            global_budget(100.0, BudgetAction::Error),
        );

        let result = limiter
            .process_with_budget(&Message::with_text("user", "hi"), "s")
            .await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(tracker.get_global_cost().await.unwrap(), 0.0);
    }

    #[tokio::test]
    async fn test_missing_model_key_is_unknown() {
        let tracker = CostTracker::new();
        let agent = UsageAgent {
            model: None,
            usage: Some(json!({"prompt_tokens": 10, "completion_tokens": 10})),
        };
        let limiter = BudgetLimiter::new(
            agent,
            "usage-agent".to_string(),
            tracker,
            global_budget(100.0, BudgetAction::Error),
        );
        match limiter
            .process_with_budget(&Message::with_text("user", "hi"), "s")
            .await
        {
            Err(BudgetError::UnknownModel { model }) => assert_eq!(model, "unknown"),
            other => panic!("want BudgetError::UnknownModel, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_response_without_usage_records_nothing() {
        let tracker = CostTracker::new();
        let agent = UsageAgent {
            model: Some(LLAMA),
            usage: None,
        };
        let limiter = BudgetLimiter::new(
            agent,
            "usage-agent".to_string(),
            tracker.clone(),
            global_budget(100.0, BudgetAction::Error),
        );
        let result = limiter
            .process_with_budget(&Message::with_text("user", "hi"), "s")
            .await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(tracker.get_global_stats().await.unwrap().total_calls, 0);
    }

    #[tokio::test]
    async fn test_limits_and_agent_errors_keep_their_agent_error_form() {
        let tracker = CostTracker::new();
        tracker
            .record_cost_explicit("s", "a", "gpt-4", 0, 0, 0, 1.0, 0.0, None)
            .await
            .unwrap();
        let limiter = BudgetLimiter::new(
            TestAgent,
            "a".to_string(),
            tracker.clone(),
            global_budget(0.5, BudgetAction::Error),
        );
        let msg = Message::with_text("user", "hi");
        assert!(matches!(
            limiter.process_with_budget(&msg, "s").await,
            Err(BudgetError::GlobalLimitExceeded(..))
        ));
        match limiter.process_with_session(&msg, "s").await {
            Err(AgentError::ProcessingError(msg)) => {
                assert!(
                    msg.starts_with("Budget limit exceeded: global budget exceeded"),
                    "{msg}"
                )
            }
            other => panic!("want ProcessingError, got {other:?}"),
        }

        let failing = BudgetLimiter::new(
            FailingAgent,
            "f".to_string(),
            CostTracker::new(),
            global_budget(100.0, BudgetAction::Error),
        );
        assert!(matches!(
            failing.process_with_budget(&msg, "s").await,
            Err(BudgetError::Agent(AgentError::Timeout(_)))
        ));
        assert!(matches!(
            failing.process(msg).await,
            Err(AgentError::Timeout(_))
        ));
    }

    // --- #1148: local models are free, even under a hard cap ---

    /// Returns `model`, an optional `gen_ai_system` and 1M prompt + 1M
    /// completion tokens, as an LLM adapter puts them in response metadata.
    struct SystemAgent {
        system: Option<&'static str>,
        model: &'static str,
    }

    #[async_trait]
    impl Agent for SystemAgent {
        fn name(&self) -> &str {
            "system-agent"
        }

        async fn process(&self, _message: Message) -> Result<Message, AgentError> {
            let mut response = Message::with_text("assistant", "ok");
            response
                .metadata
                .insert("model".to_string(), json!(self.model));
            if let Some(system) = self.system {
                response
                    .metadata
                    .insert(METADATA_KEY_GEN_AI_SYSTEM.to_string(), json!(system));
            }
            response.metadata.insert(
                "usage".to_string(),
                json!({"prompt_tokens": 1_000_000, "completion_tokens": 1_000_000,
                       "cache_read_tokens": 500}),
            );
            Ok(response)
        }
    }

    async fn run_hard_capped(
        system: Option<&'static str>,
        model: &'static str,
    ) -> (
        Result<Message, BudgetError>,
        CostTracker,
        InMemoryCostStorage,
    ) {
        let storage = InMemoryCostStorage::new();
        let tracker = CostTracker::with_storage_and_pricing(
            Arc::new(storage.clone()),
            crate::budget::ModelPricing::new(),
        );
        let limiter = BudgetLimiter::new(
            SystemAgent { system, model },
            "system-agent".to_string(),
            tracker.clone(),
            global_budget(100.0, BudgetAction::Error),
        );
        assert_eq!(limiter.unknown_model_policy(), UnknownModelPolicy::Error);
        let result = limiter
            .process_with_budget(&Message::with_text("user", "hi"), "s")
            .await;
        (result, tracker, storage)
    }

    #[tokio::test]
    async fn test_free_responses_record_zero_under_hard_cap() {
        let cases = [
            ("Ollama adapter default", Some("ollama"), "llama2"),
            ("system key is case-insensitive", Some("Ollama"), "llama3.3"),
            (
                "LiteLLM ollama_chat system, bare model ID",
                Some("ollama_chat"),
                "llama2",
            ),
            ("LiteLLM ollama/ route", None, "ollama/llama2"),
            ("LiteLLM ollama_chat/ route", None, "ollama_chat/llama3"),
        ];
        for (name, system, model) in cases {
            let (result, tracker, storage) = run_hard_capped(system, model).await;
            assert!(result.is_ok(), "{name}: {result:?}");

            let stats = tracker.get_global_stats().await.unwrap();
            assert_eq!(stats.total_cost, 0.0, "{name}");
            // The tokens are still recorded; only the cost is zero.
            assert_eq!(stats.total_calls, 1, "{name}");
            assert_eq!(stats.total_input_tokens, 1_000_000, "{name}");
            assert_eq!(stats.total_output_tokens, 1_000_000, "{name}");

            let records = storage.get_all_records().await.unwrap();
            assert_eq!(records[0].cache_read_tokens, 500, "{name}");
            let metadata = records[0].metadata.as_ref().unwrap();
            assert!(
                metadata.get("unknown_model_policy").is_none(),
                "{name}: a free model is not an unknown one: {metadata}"
            );
            if let Some(system) = system {
                assert_eq!(metadata[METADATA_KEY_GEN_AI_SYSTEM], system, "{name}");
            }
        }
    }

    /// #1148 precedence: rates you set win over the free rule, for a free
    /// system and a free LiteLLM route alike.
    #[tokio::test]
    async fn test_free_response_with_user_rates_is_charged_them() {
        let cases = [
            ("Ollama system", Some("ollama"), "llama2"),
            ("LiteLLM ollama/ route", None, "ollama/llama2"),
        ];
        for (name, system, model) in cases {
            let tracker = CostTracker::new();
            tracker
                .pricing()
                .set_rates(model, ModelRates::new(1.0, 2.0))
                .await;
            let limiter = BudgetLimiter::new(
                SystemAgent { system, model },
                "system-agent".to_string(),
                tracker.clone(),
                global_budget(100.0, BudgetAction::Error),
            );
            let result = limiter
                .process_with_budget(&Message::with_text("user", "hi"), "s")
                .await;
            assert!(result.is_ok(), "{name}: {result:?}");
            // 1M input at $1 + 1M output at $2 (+ 500 cache-read tokens at the derived $0.10).
            let recorded = tracker.get_global_cost().await.unwrap();
            assert!(
                approx(recorded, 3.0 + 500.0 / 1_000_000.0 * 0.10),
                "{name}: recorded ${recorded}"
            );
        }
    }

    /// Negative control: only a free system or route is free.
    #[tokio::test]
    async fn test_unknown_cloud_and_unmarked_local_models_still_fail_under_hard_cap() {
        let cases = [
            ("unknown cloud model", Some("openai"), "gpt-99-imaginary"),
            ("local model name without the system key", None, "llama2"),
            ("look-alike prefix", None, "myollama/llama2"),
        ];
        for (name, system, model) in cases {
            let (result, tracker, _) = run_hard_capped(system, model).await;
            match result {
                Err(BudgetError::UnknownModel { model: got }) => assert_eq!(got, model, "{name}"),
                other => panic!("{name}: want BudgetError::UnknownModel, got {other:?}"),
            }
            let recorded = tracker.get_global_cost().await.unwrap();
            assert!(recorded > 0.0, "{name}: recorded ${recorded}");
        }
    }

    #[test]
    fn test_unknown_model_policy_parsing_and_defaults() {
        for policy in [
            UnknownModelPolicy::Error,
            UnknownModelPolicy::DefaultPrice,
            UnknownModelPolicy::MaxKnownPrice,
        ] {
            assert_eq!(policy.as_str().parse::<UnknownModelPolicy>(), Ok(policy));
            assert_eq!(policy.to_string(), policy.as_str());
        }
        assert!("free".parse::<UnknownModelPolicy>().is_err());

        assert_eq!(
            UnknownModelPolicy::default_for(&BudgetAction::Error),
            UnknownModelPolicy::Error
        );
        assert_eq!(
            UnknownModelPolicy::default_for(&BudgetAction::Warning),
            UnknownModelPolicy::DefaultPrice
        );
        assert_eq!(
            UnknownModelPolicy::default_for(&BudgetAction::SwitchModel("cheap".to_string())),
            UnknownModelPolicy::DefaultPrice
        );
    }

    #[test]
    fn test_introspect_reports_unknown_model_policy() {
        let limiter = BudgetLimiter::new(
            TestAgent,
            "a".to_string(),
            CostTracker::new(),
            global_budget(1.0, BudgetAction::Warning),
        )
        .with_unknown_model_policy(UnknownModelPolicy::MaxKnownPrice);
        let meta = &limiter.introspect().metadata["budget_limiter"];
        assert_eq!(meta["unknown_model_policy"], "max_known_price");
    }

    #[tokio::test]
    async fn test_budget_config_builder() {
        let config = BudgetConfigBuilder::new()
            .session_limit(5.0)
            .agent_limit(50.0)
            .global_limit(250.0)
            .action("warning")
            .warning_threshold(0.9)
            .build();

        assert_eq!(config.session_limit, Some(5.0));
        assert_eq!(config.agent_limit, Some(50.0));
        assert_eq!(config.global_limit, Some(250.0));
        assert_eq!(config.action, BudgetAction::Warning);
        assert_eq!(config.warning_threshold, 0.9);
    }
}
