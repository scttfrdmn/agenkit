//! Core Evaluation Framework
//!
//! Provides comprehensive evaluation capabilities for autonomous agents.
//!
//! Designed for measuring agent quality and performance, with special focus on
//! extreme-scale context evaluation (1M-25M+ tokens) for systems like endless.
//!
//! # Example
//!
//! ```no_run
//! use agenkit::evaluation::{Evaluator, EvaluationResult};
//! use agenkit::core::Agent;
//! use std::sync::Arc;
//! use std::collections::HashMap;
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! # let agent: Arc<dyn Agent> = todo!();
//! let evaluator = Evaluator::new(agent, vec![], None);
//!
//! let mut test_case = HashMap::new();
//! test_case.insert("input".to_string(), serde_json::json!("What is 2+2?"));
//! test_case.insert("expected".to_string(), serde_json::json!("4"));
//!
//! let result = evaluator.evaluate(vec![test_case], None).await?;
//! println!("Accuracy: {:.2}", result.success_rate());
//! # Ok(())
//! # }
//! ```

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use uuid::Uuid;

use crate::core::{Agent, AgentError, Message};
use crate::evaluation::benchmarks::TestCase;

/// Metric trait for evaluation metrics.
///
/// Metrics measure specific aspects of agent performance:
/// - Accuracy
/// - Latency
/// - Context usage
/// - Quality scores
#[async_trait]
pub trait Metric: Send + Sync {
    /// Returns the metric name.
    fn name(&self) -> &str;

    /// Measures metric for a single agent interaction.
    ///
    /// # Arguments
    ///
    /// * `agent` - The agent being evaluated
    /// * `input_message` - Input to the agent
    /// * `output_message` - Agent's response
    /// * `ctx` - Additional context (session history, etc.)
    ///
    /// # Returns
    ///
    /// Metric value (typically 0.0 to 1.0), or `f64::NAN` when there was nothing to
    /// measure (e.g. no `expected` for an accuracy metric). `aggregate` should
    /// exclude NaN entries and count them as `"unmeasured"` rather than score them.
    async fn measure(
        &self,
        agent: Arc<dyn Agent>,
        input_message: &Message,
        output_message: &Message,
        ctx: &HashMap<String, serde_json::Value>,
    ) -> Result<f64, AgentError>;

    /// Aggregates multiple measurements.
    ///
    /// # Arguments
    ///
    /// * `measurements` - List of individual measurements
    ///
    /// # Returns
    ///
    /// Aggregated statistics (mean, std, min, max, etc.)
    fn aggregate(&self, measurements: &[f64]) -> HashMap<String, f64>;
}

/// Result from an evaluation run.
///
/// Includes metrics, metadata, and analysis.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvaluationResult {
    /// Evaluation identifier
    pub evaluation_id: String,
    /// Agent name
    pub agent_name: String,
    /// Timestamp
    pub timestamp: DateTime<Utc>,

    /// Raw metrics per test
    pub metrics: HashMap<String, Vec<f64>>,
    /// Aggregated metrics (mean, std, etc.)
    pub aggregated_metrics: HashMap<String, HashMap<String, f64>>,

    /// Context information
    pub context_length: Option<usize>,
    pub compressed_length: Option<usize>,
    pub compression_ratio: Option<f64>,

    /// Quality scores
    pub accuracy: Option<f64>,
    pub quality_score: Option<f64>,

    /// Performance metrics
    pub avg_latency_ms: Option<f64>,
    pub p95_latency_ms: Option<f64>,

    /// Test details
    pub total_tests: usize,
    pub passed_tests: usize,
    pub failed_tests: usize,
    /// Cases with no `expected` to check against: neither passed nor failed, and
    /// excluded from [`success_rate`](Self::success_rate) (#827).
    #[serde(default)]
    pub unmeasured_tests: usize,

    /// Additional metadata
    pub metadata: HashMap<String, serde_json::Value>,
}

impl EvaluationResult {
    /// Calculates test success rate over the measured tests.
    ///
    /// Unmeasured tests (no `expected`) are excluded rather than counted as passes,
    /// so a run in which nothing was measured reports 0.0, with `unmeasured_tests`
    /// saying why.
    pub fn success_rate(&self) -> f64 {
        let measured = self.total_tests.saturating_sub(self.unmeasured_tests);
        if measured == 0 {
            return 0.0;
        }
        self.passed_tests as f64 / measured as f64
    }

    /// Converts result to dictionary.
    pub fn to_dict(&self) -> HashMap<String, serde_json::Value> {
        let mut result = HashMap::new();

        result.insert(
            "evaluation_id".to_string(),
            serde_json::json!(self.evaluation_id),
        );
        result.insert("agent_name".to_string(), serde_json::json!(self.agent_name));
        result.insert(
            "timestamp".to_string(),
            serde_json::json!(self.timestamp.to_rfc3339()),
        );
        result.insert("metrics".to_string(), serde_json::json!(self.metrics));
        result.insert(
            "aggregated_metrics".to_string(),
            serde_json::json!(self.aggregated_metrics),
        );
        result.insert(
            "total_tests".to_string(),
            serde_json::json!(self.total_tests),
        );
        result.insert(
            "passed_tests".to_string(),
            serde_json::json!(self.passed_tests),
        );
        result.insert(
            "failed_tests".to_string(),
            serde_json::json!(self.failed_tests),
        );
        result.insert(
            "unmeasured_tests".to_string(),
            serde_json::json!(self.unmeasured_tests),
        );
        result.insert(
            "success_rate".to_string(),
            serde_json::json!(self.success_rate()),
        );
        result.insert("metadata".to_string(), serde_json::json!(self.metadata));

        if let Some(val) = self.context_length {
            result.insert("context_length".to_string(), serde_json::json!(val));
        }
        if let Some(val) = self.compressed_length {
            result.insert("compressed_length".to_string(), serde_json::json!(val));
        }
        if let Some(val) = self.compression_ratio {
            result.insert("compression_ratio".to_string(), serde_json::json!(val));
        }
        if let Some(val) = self.accuracy {
            result.insert("accuracy".to_string(), serde_json::json!(val));
        }
        if let Some(val) = self.quality_score {
            result.insert("quality_score".to_string(), serde_json::json!(val));
        }
        if let Some(val) = self.avg_latency_ms {
            result.insert("avg_latency_ms".to_string(), serde_json::json!(val));
        }
        if let Some(val) = self.p95_latency_ms {
            result.insert("p95_latency_ms".to_string(), serde_json::json!(val));
        }

        result
    }
}

/// Checks whether an agent output satisfies a test case's `expected` value.
///
/// Delegates to [`TestCase::validate`] so the map form accepted by
/// [`Evaluator::evaluate`] and the struct form used by benchmarks cannot drift
/// apart. Reimplementing the comparison per call site is exactly how this core's
/// three-way divergence arose (#820).
///
/// Returns `None` for a test case with **no** `expected` (absent or JSON `null`):
/// there is nothing to check, so it is unmeasured. It used to pass, so a run that
/// never set `expected` reported `success_rate() == 1.0` (#827). A non-string
/// `expected` (a JSON number, say) is compared by its serialized form, matching the
/// `to_string()` fallback in `AccuracyMetric`.
fn check_test(output: &Message, test_case: &HashMap<String, serde_json::Value>) -> Option<bool> {
    let expected = match test_case.get("expected") {
        Some(serde_json::Value::String(s)) => s.clone(),
        None | Some(serde_json::Value::Null) => return None,
        Some(val) => val.to_string(),
    };

    let actual = output.content_as_str().unwrap_or("");
    Some(TestCase::new("", expected).validate(actual))
}

/// Core evaluation orchestrator.
///
/// Runs benchmarks, collects metrics, and aggregates results.
///
/// # Example
///
/// ```no_run
/// use agenkit::evaluation::Evaluator;
/// use agenkit::core::Agent;
/// use std::sync::Arc;
/// use std::collections::HashMap;
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// # let agent: Arc<dyn Agent> = todo!();
/// let evaluator = Evaluator::new(agent, vec![], None);
///
/// let mut test_case = HashMap::new();
/// test_case.insert("input".to_string(), serde_json::json!("test"));
/// test_case.insert("expected".to_string(), serde_json::json!("result"));
///
/// let result = evaluator.evaluate(vec![test_case], None).await?;
/// # Ok(())
/// # }
/// ```
pub struct Evaluator {
    agent: Arc<dyn Agent>,
    metrics: Vec<Arc<dyn Metric>>,
    session_id: String,
}

impl Evaluator {
    /// Creates a new evaluator.
    ///
    /// # Arguments
    ///
    /// * `agent` - Agent to evaluate
    /// * `metrics` - List of metrics to collect (defaults to empty)
    /// * `session_id` - Optional session ID for context tracking
    ///
    /// # Example
    ///
    /// ```no_run
    /// use agenkit::evaluation::Evaluator;
    /// use agenkit::core::Agent;
    /// use std::sync::Arc;
    ///
    /// # let agent: Arc<dyn Agent> = todo!();
    /// let evaluator = Evaluator::new(agent, vec![], Some("eval-123".to_string()));
    /// ```
    pub fn new(
        agent: Arc<dyn Agent>,
        metrics: Vec<Arc<dyn Metric>>,
        session_id: Option<String>,
    ) -> Self {
        let session_id = session_id.unwrap_or_else(|| format!("eval-{}", Utc::now().timestamp()));

        Self {
            agent,
            metrics,
            session_id,
        }
    }

    /// Evaluates agent on test cases.
    ///
    /// # Arguments
    ///
    /// * `test_cases` - List of test cases, each with 'input' and 'expected' keys
    /// * `evaluation_id` - Optional evaluation ID
    ///
    /// # Returns
    ///
    /// EvaluationResult with metrics and analysis
    ///
    /// # Example
    ///
    /// ```no_run
    /// use agenkit::evaluation::Evaluator;
    /// use std::collections::HashMap;
    ///
    /// # async fn example(evaluator: Evaluator) -> Result<(), Box<dyn std::error::Error>> {
    /// let mut test_case = HashMap::new();
    /// test_case.insert("input".to_string(), serde_json::json!("What is 2+2?"));
    /// test_case.insert("expected".to_string(), serde_json::json!("4"));
    ///
    /// let result = evaluator.evaluate(vec![test_case], None).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn evaluate(
        &self,
        test_cases: Vec<HashMap<String, serde_json::Value>>,
        evaluation_id: Option<String>,
    ) -> Result<EvaluationResult, AgentError> {
        let evaluation_id = evaluation_id.unwrap_or_else(|| Uuid::new_v4().to_string());

        let mut result = EvaluationResult {
            evaluation_id,
            agent_name: self.agent.name().to_string(),
            timestamp: Utc::now(),
            metrics: HashMap::new(),
            aggregated_metrics: HashMap::new(),
            context_length: None,
            compressed_length: None,
            compression_ratio: None,
            accuracy: None,
            quality_score: None,
            avg_latency_ms: None,
            p95_latency_ms: None,
            total_tests: test_cases.len(),
            passed_tests: 0,
            failed_tests: 0,
            unmeasured_tests: 0,
            metadata: HashMap::new(),
        };

        // Every measurement, NaN (unmeasured) included, so each metric's aggregate
        // can count what it excluded. `result.metrics` keeps measured values only, so
        // it stays finite: serde_json writes a NaN as `null` and cannot read it back.
        let mut all_measurements: HashMap<String, Vec<f64>> = HashMap::new();

        let mut latencies = Vec::new();
        let mut errors = Vec::new();

        // Run tests and collect metrics
        for test_case in &test_cases {
            // Extract input
            let input_content = match test_case.get("input") {
                Some(serde_json::Value::String(s)) => s.clone(),
                _ => {
                    result.failed_tests += 1;
                    continue;
                }
            };

            let mut input_msg = Message::with_text("user", &input_content);
            input_msg
                .metadata
                .insert("session_id".to_string(), serde_json::json!(self.session_id));

            // Run agent with timing
            let start = Instant::now();
            let output_msg = self.agent.process(input_msg).await;
            let latency = start.elapsed();

            match output_msg {
                Ok(msg) => {
                    latencies.push(latency.as_millis() as f64);

                    // A test passes when the output satisfies `expected`, not merely
                    // when the agent returned Ok. This used to be an unconditional
                    // `passed_tests += 1` on any successful process(), so a wrong
                    // answer scored success_rate() == 1.0 and the number a user reads
                    // to decide whether their agent works measured only "did not
                    // error" (#823).
                    match check_test(&msg, test_case) {
                        None => result.unmeasured_tests += 1,
                        Some(true) => result.passed_tests += 1,
                        Some(false) => result.failed_tests += 1,
                    }

                    // Collect metrics
                    let ctx = test_case.clone();
                    for metric in &self.metrics {
                        let value = metric
                            .measure(
                                self.agent.clone(),
                                &Message::with_text("user", &input_content),
                                &msg,
                                &ctx,
                            )
                            .await?;

                        all_measurements
                            .entry(metric.name().to_string())
                            .or_default()
                            .push(value);
                        let measured = result.metrics.entry(metric.name().to_string()).or_default();
                        if !value.is_nan() {
                            measured.push(value);
                        }
                    }
                }
                Err(err) => {
                    result.failed_tests += 1;
                    errors.push(err.to_string());
                }
            }
        }

        // Calculate latency statistics
        if !latencies.is_empty() {
            let sum: f64 = latencies.iter().sum();
            result.avg_latency_ms = Some(sum / latencies.len() as f64);

            let mut sorted_latencies = latencies.clone();
            sorted_latencies.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let p95_index = (sorted_latencies.len() as f64 * 0.95) as usize;
            result.p95_latency_ms =
                Some(sorted_latencies[p95_index.min(sorted_latencies.len() - 1)]);
        }

        // Aggregate metrics
        for (metric_name, measurements) in &all_measurements {
            if let Some(metric) = self.metrics.iter().find(|m| m.name() == metric_name) {
                let aggregated = metric.aggregate(measurements);
                result
                    .aggregated_metrics
                    .insert(metric_name.clone(), aggregated);
            }
        }

        // Store errors if any
        if !errors.is_empty() {
            result
                .metadata
                .insert("errors".to_string(), serde_json::json!(errors));
        }

        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Message;

    struct MockAgent;

    #[async_trait]
    impl Agent for MockAgent {
        fn name(&self) -> &str {
            "mock"
        }

        async fn process(&self, _message: Message) -> Result<Message, AgentError> {
            Ok(Message::with_text("assistant", "response"))
        }
    }

    fn case(input: &str, expected: serde_json::Value) -> HashMap<String, serde_json::Value> {
        let mut test_case = HashMap::new();
        test_case.insert("input".to_string(), serde_json::json!(input));
        test_case.insert("expected".to_string(), expected);
        test_case
    }

    #[tokio::test]
    async fn test_evaluator_counts_a_matching_output_as_passed() {
        let evaluator = Evaluator::new(Arc::new(MockAgent), vec![], None);

        // MockAgent answers "response", and `expected` is a substring of it.
        let result = evaluator
            .evaluate(vec![case("test", serde_json::json!("respon"))], None)
            .await
            .unwrap();

        assert_eq!(result.total_tests, 1);
        assert_eq!(result.passed_tests, 1);
        assert_eq!(result.failed_tests, 0);
        assert_eq!(result.success_rate(), 1.0);
    }

    #[tokio::test]
    async fn test_evaluator_counts_a_wrong_output_as_failed() {
        let evaluator = Evaluator::new(Arc::new(MockAgent), vec![], None);

        // MockAgent answers "response"; nothing about that satisfies "result".
        //
        // This case previously asserted passed_tests == 1 and success_rate() == 1.0:
        // the runner incremented passed_tests for any Ok(process()) and never looked
        // at `expected`, so the test ratified a wrong answer as a perfect score
        // (#823). It is the whole reason the bug survived.
        let result = evaluator
            .evaluate(vec![case("test", serde_json::json!("result"))], None)
            .await
            .unwrap();

        assert_eq!(result.total_tests, 1);
        assert_eq!(result.passed_tests, 0);
        assert_eq!(result.failed_tests, 1);
        assert_eq!(result.success_rate(), 0.0);
    }

    #[tokio::test]
    async fn test_evaluator_matches_case_insensitively() {
        let evaluator = Evaluator::new(Arc::new(MockAgent), vec![], None);

        // Per docs/DEFAULTS.md (#820): a string `expected` is a case-insensitive
        // fragment of the output, not the whole output.
        let result = evaluator
            .evaluate(vec![case("test", serde_json::json!("RESPONSE"))], None)
            .await
            .unwrap();

        assert_eq!(result.passed_tests, 1);
        assert_eq!(result.failed_tests, 0);
    }

    #[tokio::test]
    async fn test_evaluator_counts_a_case_with_no_expected_value_as_unmeasured() {
        let evaluator = Evaluator::new(Arc::new(MockAgent), vec![], None);

        // Nothing was asked for, so nothing was measured. This used to pass, matching
        // Go's and TypeScript's checkTest, so a run that never set `expected` scored
        // success_rate() == 1.0 in all three (#827).
        let mut absent = HashMap::new();
        absent.insert("input".to_string(), serde_json::json!("test"));
        let null = case("test", serde_json::Value::Null);

        let result = evaluator.evaluate(vec![absent, null], None).await.unwrap();

        assert_eq!(result.passed_tests, 0);
        assert_eq!(result.failed_tests, 0);
        assert_eq!(result.unmeasured_tests, 2);
        assert_eq!(result.success_rate(), 0.0, "nothing measured is not a pass");
        assert_eq!(
            result.to_dict()["unmeasured_tests"],
            serde_json::json!(2),
            "to_dict must report the count"
        );
    }

    #[tokio::test]
    async fn test_evaluator_excludes_unmeasured_from_success_rate_and_accuracy() {
        let evaluator = Evaluator::new(
            Arc::new(MockAgent),
            vec![Arc::new(
                crate::evaluation::quality_metrics::AccuracyMetric::new(None, false),
            )],
            None,
        );

        // MockAgent answers "response".
        let mut no_expected = HashMap::new();
        no_expected.insert("input".to_string(), serde_json::json!("test"));
        let result = evaluator
            .evaluate(
                vec![
                    case("test", serde_json::json!("respon")),
                    case("test", serde_json::json!("nope")),
                    no_expected,
                ],
                None,
            )
            .await
            .unwrap();

        assert_eq!(result.passed_tests, 1);
        assert_eq!(result.failed_tests, 1);
        assert_eq!(result.unmeasured_tests, 1);
        assert_eq!(result.success_rate(), 0.5);

        let accuracy = &result.aggregated_metrics["accuracy"];
        assert_eq!(accuracy["accuracy"], 0.5);
        assert_eq!(accuracy["total"], 2.0);
        assert_eq!(accuracy["unmeasured"], 1.0);
        // Raw measurements hold measured values only, so they round-trip through JSON.
        assert_eq!(result.metrics["accuracy"], vec![1.0, 0.0]);
        let json = serde_json::to_string(&result).unwrap();
        let back: EvaluationResult = serde_json::from_str(&json).unwrap();
        assert_eq!(back.unmeasured_tests, 1);
    }

    #[tokio::test]
    async fn test_evaluator_accounts_for_every_case_exactly_once() {
        let evaluator = Evaluator::new(Arc::new(MockAgent), vec![], None);

        // A missing `input` fails, a wrong answer fails, a match passes. Asserted
        // together because passed + failed drifting from total_tests is how a
        // miscounted branch hides: success_rate() would still look plausible.
        let result = evaluator
            .evaluate(
                vec![
                    case("test", serde_json::json!("respon")),
                    case("test", serde_json::json!("nope")),
                    HashMap::new(),
                ],
                None,
            )
            .await
            .unwrap();

        assert_eq!(result.total_tests, 3);
        assert_eq!(result.passed_tests, 1);
        assert_eq!(result.failed_tests, 2);
        assert_eq!(
            result.passed_tests + result.failed_tests,
            result.total_tests,
            "every case must be counted exactly once"
        );
    }

    #[tokio::test]
    async fn test_evaluation_result_success_rate() {
        let result = EvaluationResult {
            evaluation_id: "test".to_string(),
            agent_name: "test".to_string(),
            timestamp: Utc::now(),
            metrics: HashMap::new(),
            aggregated_metrics: HashMap::new(),
            context_length: None,
            compressed_length: None,
            compression_ratio: None,
            accuracy: None,
            quality_score: None,
            avg_latency_ms: None,
            p95_latency_ms: None,
            total_tests: 10,
            passed_tests: 8,
            failed_tests: 2,
            unmeasured_tests: 0,
            metadata: HashMap::new(),
        };

        assert_eq!(result.success_rate(), 0.8);
    }

    #[tokio::test]
    async fn test_evaluation_result_to_dict() {
        let result = EvaluationResult {
            evaluation_id: "test-123".to_string(),
            agent_name: "test-agent".to_string(),
            timestamp: Utc::now(),
            metrics: HashMap::new(),
            aggregated_metrics: HashMap::new(),
            context_length: Some(1000),
            compressed_length: None,
            compression_ratio: None,
            accuracy: Some(0.95),
            quality_score: None,
            avg_latency_ms: None,
            p95_latency_ms: None,
            total_tests: 5,
            passed_tests: 5,
            failed_tests: 0,
            unmeasured_tests: 0,
            metadata: HashMap::new(),
        };

        let dict = result.to_dict();

        assert_eq!(
            dict.get("evaluation_id").unwrap(),
            &serde_json::json!("test-123")
        );
        assert_eq!(
            dict.get("agent_name").unwrap(),
            &serde_json::json!("test-agent")
        );
        assert_eq!(dict.get("total_tests").unwrap(), &serde_json::json!(5));
        assert_eq!(dict.get("success_rate").unwrap(), &serde_json::json!(1.0));
        assert_eq!(
            dict.get("context_length").unwrap(),
            &serde_json::json!(1000)
        );
        assert_eq!(dict.get("accuracy").unwrap(), &serde_json::json!(0.95));
    }
}
