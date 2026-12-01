//! Cost tracking and storage.

use crate::adapters::usage::Usage;
use crate::budget::limiter::{BudgetError, UnknownModelPolicy};
use crate::budget::models::{CostRecord, UsageStats};
use crate::budget::pricing::{ModelPricing, ModelRates};
use async_trait::async_trait;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use thiserror::Error;
use tokio::sync::RwLock;
use tracing::warn;

/// Clamp a [`Usage`] token count to a non-negative `usize`.
fn to_usize(tokens: i64) -> usize {
    usize::try_from(tokens).unwrap_or(0)
}

/// Build a record of `usage`, plus `thinking_tokens` priced as output, at `rates`.
fn priced_record(
    session_id: &str,
    agent_name: &str,
    model: &str,
    usage: &Usage,
    thinking_tokens: usize,
    rates: &ModelRates,
) -> CostRecord {
    let cost = rates.cost(usage);
    let thinking_cost = thinking_tokens as f64 / 1_000_000.0 * rates.tier_for(usage).output;
    let mut record = CostRecord::new(
        session_id.to_string(),
        agent_name.to_string(),
        model.to_string(),
        to_usize(usage.prompt_tokens),
        to_usize(usage.completion_tokens),
        thinking_tokens,
        cost.total() + thinking_cost,
        thinking_cost,
    );
    record.cache_read_tokens = to_usize(usage.cache_read_tokens);
    record.cache_creation_tokens = to_usize(usage.cache_creation_tokens);
    record.cache_read_cost = cost.cache_read;
    record.cache_creation_cost = cost.cache_write;
    record
}

/// Add `"unknown_model_policy": policy` to record metadata.
fn tag_unknown_model(
    metadata: Option<serde_json::Value>,
    policy: UnknownModelPolicy,
) -> serde_json::Value {
    let mut metadata = metadata.unwrap_or_else(|| json!({}));
    if let Some(obj) = metadata.as_object_mut() {
        obj.insert("unknown_model_policy".to_string(), json!(policy.as_str()));
    }
    metadata
}

/// Cost storage errors.
#[derive(Error, Debug)]
pub enum StorageError {
    #[error("record not found: {0}")]
    NotFound(String),

    #[error("storage error: {0}")]
    Other(String),
}

pub type StorageResult<T> = Result<T, StorageError>;

/// Abstract cost storage interface.
#[async_trait]
pub trait CostStorage: Send + Sync {
    /// Save a cost record.
    async fn save(&self, record: &CostRecord) -> StorageResult<()>;

    /// Get all records for a session.
    async fn get_session_records(&self, session_id: &str) -> StorageResult<Vec<CostRecord>>;

    /// Get all records for an agent.
    async fn get_agent_records(&self, agent_name: &str) -> StorageResult<Vec<CostRecord>>;

    /// Get all records.
    async fn get_all_records(&self) -> StorageResult<Vec<CostRecord>>;

    /// Delete all records for a session.
    async fn delete_session(&self, session_id: &str) -> StorageResult<usize>;

    /// Delete all records.
    async fn clear(&self) -> StorageResult<usize>;
}

/// In-memory cost storage.
#[derive(Clone)]
pub struct InMemoryCostStorage {
    records: Arc<RwLock<Vec<CostRecord>>>,
}

impl InMemoryCostStorage {
    /// Create a new in-memory storage.
    pub fn new() -> Self {
        Self {
            records: Arc::new(RwLock::new(Vec::new())),
        }
    }
}

impl Default for InMemoryCostStorage {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl CostStorage for InMemoryCostStorage {
    async fn save(&self, record: &CostRecord) -> StorageResult<()> {
        let mut records = self.records.write().await;
        records.push(record.clone());
        Ok(())
    }

    async fn get_session_records(&self, session_id: &str) -> StorageResult<Vec<CostRecord>> {
        let records = self.records.read().await;
        Ok(records
            .iter()
            .filter(|r| r.session_id == session_id)
            .cloned()
            .collect())
    }

    async fn get_agent_records(&self, agent_name: &str) -> StorageResult<Vec<CostRecord>> {
        let records = self.records.read().await;
        Ok(records
            .iter()
            .filter(|r| r.agent_name == agent_name)
            .cloned()
            .collect())
    }

    async fn get_all_records(&self) -> StorageResult<Vec<CostRecord>> {
        let records = self.records.read().await;
        Ok(records.clone())
    }

    async fn delete_session(&self, session_id: &str) -> StorageResult<usize> {
        let mut records = self.records.write().await;
        let before = records.len();
        records.retain(|r| r.session_id != session_id);
        Ok(before - records.len())
    }

    async fn clear(&self) -> StorageResult<usize> {
        let mut records = self.records.write().await;
        let count = records.len();
        records.clear();
        Ok(count)
    }
}

/// Cost tracker for recording and querying costs.
#[derive(Clone)]
pub struct CostTracker {
    storage: Arc<dyn CostStorage>,
    pricing: ModelPricing,
}

impl CostTracker {
    /// Create a new cost tracker with in-memory storage.
    pub fn new() -> Self {
        Self {
            storage: Arc::new(InMemoryCostStorage::new()),
            pricing: ModelPricing::new(),
        }
    }

    /// Create a new cost tracker with custom storage and pricing.
    pub fn with_storage_and_pricing(storage: Arc<dyn CostStorage>, pricing: ModelPricing) -> Self {
        Self { storage, pricing }
    }

    /// The tracker's model pricing. Clones of a [`ModelPricing`] share one
    /// table, so this is how to price models that are not in the default table:
    ///
    /// ```
    /// use agenkit::budget::{CostTracker, ModelRates};
    ///
    /// # #[tokio::main] async fn main() {
    /// let tracker = CostTracker::new();
    /// tracker.pricing().set_rates("llama3:70b", ModelRates::default()).await; // free local model
    /// # }
    /// ```
    pub fn pricing(&self) -> &ModelPricing {
        &self.pricing
    }

    /// Record the cost of one response's token usage, including prompt-cache
    /// reads and writes.
    ///
    /// This is [`record_system_usage`](Self::record_system_usage) with no
    /// system: the model is matched exactly, then after
    /// [`normalize_model_id`](crate::budget::normalize_model_id), and a LiteLLM
    /// Ollama route such as `ollama/llama2` is free unless you priced it
    /// ([`FREE_MODEL_PREFIXES`](crate::budget::FREE_MODEL_PREFIXES), #1148). A
    /// model with no known price is recorded according to `policy`, and its
    /// record's metadata gets `"unknown_model_policy"`. Under
    /// [`UnknownModelPolicy::Error`] the usage is recorded at
    /// [`ModelPricing::max_rates`] and then [`BudgetError::UnknownModel`] is
    /// returned.
    ///
    /// # Example
    ///
    /// ```
    /// use agenkit::adapters::Usage;
    /// use agenkit::budget::{CostTracker, UnknownModelPolicy};
    ///
    /// # #[tokio::main] async fn main() {
    /// let tracker = CostTracker::new();
    /// let usage = Usage { prompt_tokens: 1_000_000, completion_tokens: 1_000_000, ..Usage::default() };
    /// let record = tracker
    ///     .record_usage("s1", "assistant", "us.anthropic.claude-sonnet-5", &usage,
    ///                   UnknownModelPolicy::Error, None)
    ///     .await
    ///     .unwrap();
    /// assert!((record.cost - 12.00).abs() < 1e-9);
    /// # }
    /// ```
    pub async fn record_usage(
        &self,
        session_id: &str,
        agent_name: &str,
        model: &str,
        usage: &Usage,
        policy: UnknownModelPolicy,
        metadata: Option<serde_json::Value>,
    ) -> Result<CostRecord, BudgetError> {
        self.record_system_usage(session_id, agent_name, None, model, usage, policy, metadata)
            .await
    }

    /// Record the cost of one response from `system` (its
    /// [`METADATA_KEY_GEN_AI_SYSTEM`](crate::adapters::METADATA_KEY_GEN_AI_SYSTEM)
    /// metadata, if any), priced by [`ModelPricing::rates_for`]: your own
    /// rates for the model, else $0 for a free system such as Ollama
    /// ([`is_free`](crate::budget::is_free), #1148), else the built-in table,
    /// else `policy`, as in [`record_usage`](Self::record_usage). A free
    /// response records its tokens and never fails with
    /// [`BudgetError::UnknownModel`].
    /// [`BudgetLimiter`](crate::budget::BudgetLimiter) calls this after every
    /// wrapped call.
    ///
    /// # Example
    ///
    /// ```
    /// use agenkit::adapters::Usage;
    /// use agenkit::budget::{CostTracker, UnknownModelPolicy};
    ///
    /// # #[tokio::main] async fn main() {
    /// let tracker = CostTracker::new();
    /// let usage = Usage { prompt_tokens: 1_000, completion_tokens: 500, ..Usage::default() };
    /// let record = tracker
    ///     .record_system_usage("s1", "local", Some("ollama"), "llama2", &usage,
    ///                          UnknownModelPolicy::Error, None)
    ///     .await
    ///     .unwrap();
    /// assert_eq!((record.cost, record.input_tokens), (0.0, 1_000));
    /// # }
    /// ```
    // `record_usage`'s arguments plus the system; see `CostRecord::new` (#778).
    #[allow(clippy::too_many_arguments)]
    pub async fn record_system_usage(
        &self,
        session_id: &str,
        agent_name: &str,
        system: Option<&str>,
        model: &str,
        usage: &Usage,
        policy: UnknownModelPolicy,
        metadata: Option<serde_json::Value>,
    ) -> Result<CostRecord, BudgetError> {
        let (rates, known) = match self.pricing.rates_for(system, model).await {
            Some(rates) => (rates, true),
            None => {
                let rates = match policy {
                    UnknownModelPolicy::DefaultPrice => self.pricing.default_rates(),
                    UnknownModelPolicy::Error | UnknownModelPolicy::MaxKnownPrice => {
                        self.pricing.max_rates().await
                    }
                };
                if policy != UnknownModelPolicy::Error {
                    warn!(
                        "Unknown model '{}', recording cost with {} pricing",
                        model, policy
                    );
                }
                (rates, false)
            }
        };

        let mut record = priced_record(session_id, agent_name, model, usage, 0, &rates);
        record.metadata = if known {
            metadata
        } else {
            Some(tag_unknown_model(metadata, policy))
        };
        self.storage
            .save(&record)
            .await
            .map_err(|e| BudgetError::TrackingError(e.to_string()))?;

        if !known && policy == UnknownModelPolicy::Error {
            return Err(BudgetError::UnknownModel {
                model: model.to_string(),
            });
        }
        Ok(record)
    }

    /// Record a cost with automatic calculation.
    ///
    /// The model is matched exactly, then after
    /// [`normalize_model_id`](crate::budget::normalize_model_id). Thinking
    /// tokens are priced at the output rate.
    ///
    /// An unknown model is an error, as it was before #1131, but it is now
    /// handled as [`UnknownModelPolicy::Error`]: the tokens are recorded at
    /// [`ModelPricing::max_rates`] first, so a budget built on these records
    /// stays conservative. Before #1131 nothing was recorded. Use
    /// [`record_usage`](Self::record_usage) to choose another policy, or
    /// [`ModelPricing::set_rates`] to price the model.
    // Mirrors `CostRecord::new`'s field list; see the note there (#778).
    #[allow(clippy::too_many_arguments)]
    pub async fn record_cost(
        &self,
        session_id: &str,
        agent_name: &str,
        model: &str,
        input_tokens: usize,
        output_tokens: usize,
        thinking_tokens: usize,
        metadata: Option<serde_json::Value>,
    ) -> Result<String, String> {
        let usage = Usage {
            prompt_tokens: i64::try_from(input_tokens).unwrap_or(i64::MAX),
            completion_tokens: i64::try_from(output_tokens).unwrap_or(i64::MAX),
            ..Usage::default()
        };
        let (rates, known) = match self.pricing.rates(model).await {
            Some(rates) => (rates, true),
            None => (self.pricing.max_rates().await, false),
        };

        let mut record = priced_record(
            session_id,
            agent_name,
            model,
            &usage,
            thinking_tokens,
            &rates,
        );
        record.metadata = if known {
            metadata
        } else {
            Some(tag_unknown_model(metadata, UnknownModelPolicy::Error))
        };

        // Save record
        self.storage
            .save(&record)
            .await
            .map_err(|e| e.to_string())?;

        if !known {
            return Err(BudgetError::UnknownModel {
                model: model.to_string(),
            }
            .to_string());
        }
        Ok(record.record_id)
    }

    /// Record a cost with explicit cost value.
    // Mirrors `CostRecord::new`'s field list; see the note there (#778).
    #[allow(clippy::too_many_arguments)]
    pub async fn record_cost_explicit(
        &self,
        session_id: &str,
        agent_name: &str,
        model: &str,
        input_tokens: usize,
        output_tokens: usize,
        thinking_tokens: usize,
        cost: f64,
        thinking_cost: f64,
        metadata: Option<serde_json::Value>,
    ) -> Result<String, String> {
        let mut record = CostRecord::new(
            session_id.to_string(),
            agent_name.to_string(),
            model.to_string(),
            input_tokens,
            output_tokens,
            thinking_tokens,
            cost,
            thinking_cost,
        );

        if let Some(metadata) = metadata {
            record = record.with_metadata(metadata);
        }

        self.storage
            .save(&record)
            .await
            .map_err(|e| e.to_string())?;

        Ok(record.record_id)
    }

    /// Get total cost for a session.
    pub async fn get_session_cost(&self, session_id: &str) -> Result<f64, String> {
        let records = self
            .storage
            .get_session_records(session_id)
            .await
            .map_err(|e| e.to_string())?;

        Ok(records.iter().map(|r| r.cost).sum())
    }

    /// Get total cost for an agent.
    pub async fn get_agent_cost(&self, agent_name: &str) -> Result<f64, String> {
        let records = self
            .storage
            .get_agent_records(agent_name)
            .await
            .map_err(|e| e.to_string())?;

        Ok(records.iter().map(|r| r.cost).sum())
    }

    /// Get global total cost.
    pub async fn get_global_cost(&self) -> Result<f64, String> {
        let records = self
            .storage
            .get_all_records()
            .await
            .map_err(|e| e.to_string())?;

        Ok(records.iter().map(|r| r.cost).sum())
    }

    /// Get usage stats for a session.
    pub async fn get_session_stats(&self, session_id: &str) -> Result<UsageStats, String> {
        let records = self
            .storage
            .get_session_records(session_id)
            .await
            .map_err(|e| e.to_string())?;

        let mut stats = UsageStats::new();
        for record in records {
            stats.add_record(&record);
        }

        Ok(stats)
    }

    /// Get usage stats for an agent.
    pub async fn get_agent_stats(&self, agent_name: &str) -> Result<UsageStats, String> {
        let records = self
            .storage
            .get_agent_records(agent_name)
            .await
            .map_err(|e| e.to_string())?;

        let mut stats = UsageStats::new();
        for record in records {
            stats.add_record(&record);
        }

        Ok(stats)
    }

    /// Get global usage stats.
    pub async fn get_global_stats(&self) -> Result<UsageStats, String> {
        let records = self
            .storage
            .get_all_records()
            .await
            .map_err(|e| e.to_string())?;

        let mut stats = UsageStats::new();
        stats.enable_agent_tracking();

        for record in records {
            stats.add_record(&record);
        }

        Ok(stats)
    }

    /// Get all session costs.
    pub async fn get_all_session_costs(&self) -> Result<HashMap<String, f64>, String> {
        let records = self
            .storage
            .get_all_records()
            .await
            .map_err(|e| e.to_string())?;

        let mut session_costs = HashMap::new();
        for record in records {
            *session_costs
                .entry(record.session_id.clone())
                .or_insert(0.0) += record.cost;
        }

        Ok(session_costs)
    }

    /// Get all agent costs.
    pub async fn get_all_agent_costs(&self) -> Result<HashMap<String, f64>, String> {
        let records = self
            .storage
            .get_all_records()
            .await
            .map_err(|e| e.to_string())?;

        let mut agent_costs = HashMap::new();
        for record in records {
            *agent_costs.entry(record.agent_name.clone()).or_insert(0.0) += record.cost;
        }

        Ok(agent_costs)
    }

    /// Clear all costs for a session.
    pub async fn clear_session(&self, session_id: &str) -> Result<usize, String> {
        self.storage
            .delete_session(session_id)
            .await
            .map_err(|e| e.to_string())
    }

    /// Clear all costs.
    pub async fn clear_all(&self) -> Result<usize, String> {
        self.storage.clear().await.map_err(|e| e.to_string())
    }
}

impl Default for CostTracker {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_cost_tracker_basic() {
        let tracker = CostTracker::new();

        let record_id = tracker
            .record_cost("session-1", "agent-1", "gpt-4", 1000, 500, 0, None)
            .await
            .unwrap();

        assert!(!record_id.is_empty());

        let session_cost = tracker.get_session_cost("session-1").await.unwrap();
        assert!(session_cost > 0.0);
    }

    #[tokio::test]
    async fn test_multiple_sessions() {
        let tracker = CostTracker::new();

        tracker
            .record_cost("session-1", "agent-1", "gpt-4", 1000, 500, 0, None)
            .await
            .unwrap();

        tracker
            .record_cost("session-2", "agent-1", "gpt-3.5-turbo", 2000, 1000, 0, None)
            .await
            .unwrap();

        let session1_cost = tracker.get_session_cost("session-1").await.unwrap();
        let session2_cost = tracker.get_session_cost("session-2").await.unwrap();
        let global_cost = tracker.get_global_cost().await.unwrap();

        assert!(session1_cost > session2_cost); // GPT-4 is more expensive
        assert!((global_cost - (session1_cost + session2_cost)).abs() < 0.001);
    }

    #[tokio::test]
    async fn test_agent_costs() {
        let tracker = CostTracker::new();

        tracker
            .record_cost("session-1", "agent-1", "gpt-4", 1000, 500, 0, None)
            .await
            .unwrap();

        tracker
            .record_cost("session-2", "agent-1", "gpt-4", 1000, 500, 0, None)
            .await
            .unwrap();

        tracker
            .record_cost("session-1", "agent-2", "gpt-3.5-turbo", 1000, 500, 0, None)
            .await
            .unwrap();

        let agent1_cost = tracker.get_agent_cost("agent-1").await.unwrap();
        let agent2_cost = tracker.get_agent_cost("agent-2").await.unwrap();

        assert!(agent1_cost > agent2_cost);
    }

    #[tokio::test]
    async fn test_usage_stats() {
        let tracker = CostTracker::new();

        tracker
            .record_cost("session-1", "agent-1", "gpt-4", 1000, 500, 0, None)
            .await
            .unwrap();

        tracker
            .record_cost("session-1", "agent-1", "gpt-3.5-turbo", 2000, 1000, 0, None)
            .await
            .unwrap();

        let stats = tracker.get_session_stats("session-1").await.unwrap();

        assert_eq!(stats.total_calls, 2);
        assert_eq!(stats.total_input_tokens, 3000);
        assert_eq!(stats.total_output_tokens, 1500);
        assert_eq!(stats.by_model.len(), 2);
    }

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[tokio::test]
    async fn test_record_usage_carries_cache_breakdown() {
        let tracker = CostTracker::new();
        let usage = Usage {
            prompt_tokens: 1_000_000,
            cache_read_tokens: 1_000_000,
            cache_creation_tokens: 1_000_000,
            ..Usage::default()
        };
        let record = tracker
            .record_usage(
                "s",
                "a",
                "global.anthropic.claude-opus-5-5",
                &usage,
                UnknownModelPolicy::Error,
                None,
            )
            .await
            .unwrap();

        // Opus 5.5: $4 input, $0.20 cache read, $5 5m cache write.
        assert!(approx(record.cache_read_cost, 0.20), "{record:?}");
        assert!(approx(record.cache_creation_cost, 5.00), "{record:?}");
        assert!(approx(record.cost, 4.00 + 0.20 + 5.00), "{record:?}");
        assert_eq!(record.input_tokens, 1_000_000);
        assert_eq!(record.cache_read_tokens, 1_000_000);
        assert_eq!(record.cache_creation_tokens, 1_000_000);

        let dict = record.to_dict();
        assert_eq!(dict["cache_read_tokens"], 1_000_000);
        assert_eq!(dict["cache_creation_cost"], 5.00);
        assert!(approx(tracker.get_global_cost().await.unwrap(), 9.20));
    }

    #[tokio::test]
    async fn test_record_usage_tags_unknown_model() {
        let tracker = CostTracker::new();
        let usage = Usage {
            prompt_tokens: 1_000_000,
            ..Usage::default()
        };
        let record = tracker
            .record_usage(
                "s",
                "a",
                "local-model",
                &usage,
                UnknownModelPolicy::DefaultPrice,
                Some(json!({"model": "local-model"})),
            )
            .await
            .unwrap();
        assert!(approx(record.cost, 0.01), "{record:?}");
        let metadata = record.metadata.unwrap();
        assert_eq!(metadata["unknown_model_policy"], "default_price");
        assert_eq!(metadata["model"], "local-model");
    }

    #[tokio::test]
    async fn test_record_cost_unknown_model_records_at_max_rates_then_errors() {
        let tracker = CostTracker::new();
        let err = tracker
            .record_cost("s", "a", "local-model", 1_000_000, 0, 0, None)
            .await
            .unwrap_err();
        assert!(err.contains("local-model"), "{err}");
        // gpt-4's $30/M is the highest known input rate in the Rust table.
        assert!(approx(tracker.get_global_cost().await.unwrap(), 30.00));
    }

    #[tokio::test]
    async fn test_record_cost_resolves_bedrock_ids_and_prices_thinking() {
        let tracker = CostTracker::new();
        tracker
            .record_cost(
                "s",
                "a",
                "us.anthropic.claude-sonnet-5",
                1_000_000,
                1_000_000,
                1_000_000,
                None,
            )
            .await
            .unwrap();
        let stats = tracker.get_session_stats("s").await.unwrap();
        // $2 input + $10 output + $10 thinking (at the output rate).
        assert!(approx(stats.total_cost, 22.00), "{stats:?}");
    }

    #[tokio::test]
    async fn test_clear_session() {
        let tracker = CostTracker::new();

        tracker
            .record_cost("session-1", "agent-1", "gpt-4", 1000, 500, 0, None)
            .await
            .unwrap();

        tracker
            .record_cost("session-2", "agent-1", "gpt-4", 1000, 500, 0, None)
            .await
            .unwrap();

        let deleted = tracker.clear_session("session-1").await.unwrap();
        assert_eq!(deleted, 1);

        let session1_cost = tracker.get_session_cost("session-1").await.unwrap();
        assert_eq!(session1_cost, 0.0);

        let session2_cost = tracker.get_session_cost("session-2").await.unwrap();
        assert!(session2_cost > 0.0);
    }

    // --- #1148: free systems ---

    #[tokio::test]
    async fn test_free_system_records_tokens_at_zero() {
        let tracker = CostTracker::new();
        let usage = Usage {
            prompt_tokens: 1_000_000,
            completion_tokens: 1_000_000,
            cache_read_tokens: 10,
            cache_creation_tokens: 20,
            ..Usage::default()
        };
        let record = tracker
            .record_system_usage(
                "s",
                "a",
                Some("ollama"),
                "llama2",
                &usage,
                UnknownModelPolicy::Error,
                None,
            )
            .await
            .unwrap();
        assert_eq!(record.cost, 0.0);
        assert_eq!(
            (record.input_tokens, record.output_tokens),
            (1_000_000, 1_000_000)
        );
        assert_eq!(
            (record.cache_read_tokens, record.cache_creation_tokens),
            (10, 20)
        );
        assert!(record.metadata.is_none(), "not tagged as an unknown model");
    }

    #[tokio::test]
    async fn test_free_system_with_user_rates_is_charged_them() {
        let tracker = CostTracker::new();
        tracker
            .pricing()
            .set_rates("llama2", ModelRates::new(1.0, 2.0))
            .await;
        let usage = Usage {
            prompt_tokens: 1_000_000,
            completion_tokens: 1_000_000,
            ..Usage::default()
        };
        let record = tracker
            .record_system_usage(
                "s",
                "a",
                Some("ollama"),
                "llama2",
                &usage,
                UnknownModelPolicy::Error,
                None,
            )
            .await
            .unwrap();
        assert!(approx(record.cost, 3.0), "{record:?}");
    }

    #[tokio::test]
    async fn test_litellm_ollama_routes_are_free_on_every_recording_path() {
        let tracker = CostTracker::new();
        let usage = Usage {
            prompt_tokens: 1_000_000,
            completion_tokens: 1_000_000,
            ..Usage::default()
        };
        let record = tracker
            .record_usage(
                "s",
                "a",
                "ollama/llama2",
                &usage,
                UnknownModelPolicy::Error,
                None,
            )
            .await
            .unwrap();
        assert_eq!(record.cost, 0.0);
        assert!(record.metadata.is_none(), "not tagged as an unknown model");

        tracker
            .record_cost(
                "s",
                "a",
                "ollama_chat/llama3",
                1_000_000,
                1_000_000,
                0,
                None,
            )
            .await
            .unwrap();
        assert_eq!(tracker.get_global_cost().await.unwrap(), 0.0);
    }
}
