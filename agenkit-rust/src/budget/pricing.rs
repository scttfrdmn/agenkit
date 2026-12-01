//! Model pricing database and cost calculation.
//!
//! All prices are per 1 million tokens. Claude prices are Anthropic's first-party
//! list prices as published on 2026-11-30
//! (<https://platform.claude.com/docs/en/about-claude/pricing>), the same table as
//! Go's `budget.NewModelPricing` and Python's `ModelPricing`.
//!
//! Model IDs are matched exactly first, then after [`normalize_model_id`], so
//! Bedrock inference-profile IDs such as `us.anthropic.claude-sonnet-5` and dated
//! IDs such as `claude-sonnet-4-20250514` resolve to their base model. Bedrock and
//! other cloud platforms set their own prices: regional and multi-region Bedrock
//! endpoints for Claude 4.5 and later cost about 10% more than global ones. Call
//! [`ModelPricing::set_rates`] with the exact ID you use when the list price is
//! not what you pay.

use crate::adapters::usage::Usage;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

/// Key that is never a known model: lookups of `"default"` are always unknown.
const DEFAULT_KEY: &str = "default";

/// Bedrock provider prefix; everything up to and including it is stripped.
const ANTHROPIC_PREFIX: &str = "anthropic.";

/// Anthropic list prices: (model, input, output, 5-minute cache write, cache read).
const CLAUDE_RATES: &[(&str, f64, f64, f64, f64)] = &[
    ("claude-fable-5-2", 8.00, 40.00, 10.00, 0.20),
    ("claude-mythos-5-2", 8.00, 40.00, 10.00, 0.20),
    ("claude-fable-5-1", 10.00, 50.00, 12.50, 0.25),
    ("claude-mythos-5-1", 10.00, 50.00, 12.50, 0.25),
    ("claude-fable-5", 10.00, 50.00, 12.50, 1.00),
    ("claude-mythos-5", 10.00, 50.00, 12.50, 1.00),
    ("claude-opus-5-5", 4.00, 20.00, 5.00, 0.20),
    ("claude-opus-5", 5.00, 25.00, 6.25, 0.50),
    ("claude-opus-4-8", 5.00, 25.00, 6.25, 0.50),
    ("claude-opus-4-7", 5.00, 25.00, 6.25, 0.50),
    ("claude-opus-4-6", 5.00, 25.00, 6.25, 0.50),
    ("claude-opus-4-5", 5.00, 25.00, 6.25, 0.50),
    ("claude-opus-4-1", 15.00, 75.00, 18.75, 1.50),
    ("claude-opus-4", 15.00, 75.00, 18.75, 1.50),
    ("claude-opus-4-0", 15.00, 75.00, 18.75, 1.50),
    ("claude-sonnet-5-5", 2.00, 10.00, 2.50, 0.10),
    ("claude-sonnet-5", 2.00, 10.00, 2.50, 0.20),
    ("claude-sonnet-4-6", 3.00, 15.00, 3.75, 0.30),
    ("claude-sonnet-4-5", 3.00, 15.00, 3.75, 0.30),
    ("claude-sonnet-4.5", 3.00, 15.00, 3.75, 0.30),
    ("claude-sonnet-4", 3.00, 15.00, 3.75, 0.30),
    ("claude-sonnet-4-0", 3.00, 15.00, 3.75, 0.30),
    ("claude-haiku-4-5", 1.00, 5.00, 1.25, 0.10),
];

/// Claude models with derived cache rates: (model, input, output).
/// `claude-haiku-3` is in the Go table; the `claude-3-*` rows predate #1131 and
/// are kept because their prices are the published ones.
const CLAUDE_DERIVED_RATES: &[(&str, f64, f64)] = &[
    ("claude-haiku-3", 0.25, 1.25),
    ("claude-3-opus", 15.00, 75.00),
    ("claude-3-sonnet", 3.00, 15.00),
    ("claude-3-haiku", 0.25, 1.25),
];

/// OpenAI rates: (model, input, output). `gpt-4o` is the OpenAI and LiteLLM
/// adapters' default until v0.92.8, when `gpt-6-luna` takes over (#1190).
/// The derived cache read rate, 0.1 x input, is OpenAI's published one for
/// `gpt-6-luna` ($0.01).
const OPENAI_RATES: &[(&str, f64, f64)] = &[
    ("gpt-4", 30.00, 60.00),
    ("gpt-4-turbo", 10.00, 30.00),
    ("gpt-3.5-turbo", 0.50, 1.50),
    ("gpt-4o", 2.50, 10.00),
    ("gpt-6-luna", 0.10, 0.50),
];

/// Google rates: (model, input, output). `gemini-3.6-flash` is the Gemini
/// adapter's default model (#1149); `gemini-2.0-flash-exp` comes from the Go
/// table (free tier). The derived cache read rate, 0.1 x input, is Google's
/// published one for `gemini-3.6-flash` ($0.15).
const GOOGLE_RATES: &[(&str, f64, f64)] = &[
    ("gemini-pro", 0.50, 1.50),
    ("gemini-ultra", 10.00, 30.00),
    ("gemini-2.0-flash-exp", 0.00, 0.00),
    // Google's rate from 2027-01-01 (0.75/3.75 until then): a hard cap must never under-count.
    ("gemini-3.6-flash", 1.50, 7.50),
];

/// Systems whose responses cost nothing (#1148): local inference servers.
/// Compared case-insensitively with a response's
/// [`METADATA_KEY_GEN_AI_SYSTEM`](crate::adapters::METADATA_KEY_GEN_AI_SYSTEM)
/// metadata. The Ollama adapter sets `"ollama"`; the LiteLLM adapter sets its
/// model's route prefix, `"ollama"` or `"ollama_chat"` for an Ollama route.
/// #1152 will generate this list from `specs/pricing.json`.
pub const FREE_SYSTEMS: &[&str] = &["ollama", "ollama_chat"];

/// Model ID prefixes that route to a free system: LiteLLM's Ollama routes,
/// such as `ollama/llama2` (#1148). Compared case-insensitively.
pub const FREE_MODEL_PREFIXES: &[&str] = &["ollama/", "ollama_chat/"];

/// Whether a response costs nothing (#1148): its `system` (the
/// [`METADATA_KEY_GEN_AI_SYSTEM`](crate::adapters::METADATA_KEY_GEN_AI_SYSTEM)
/// metadata, if any) is one of the [`FREE_SYSTEMS`], or its `model` starts with
/// one of the [`FREE_MODEL_PREFIXES`].
///
/// A free response is recorded at $0 and never fails with
/// [`BudgetError::UnknownModel`](crate::budget::BudgetError::UnknownModel); its
/// tokens are still recorded. Rates you set for the model win over this rule:
/// see [`ModelPricing::rates_for`] for the full order.
///
/// # Example
///
/// ```
/// use agenkit::budget::is_free;
///
/// assert!(is_free(Some("ollama"), "llama2"));
/// assert!(is_free(Some("Ollama"), "llama3.3"));
/// assert!(is_free(Some("ollama_chat"), "llama2"));
/// assert!(is_free(None, "ollama/llama2")); // LiteLLM routing
/// assert!(is_free(None, "ollama_chat/llama3"));
/// assert!(!is_free(None, "llama2")); // a bare local model name is not enough
/// assert!(!is_free(Some("openai"), "gpt-6-luna"));
/// ```
pub fn is_free(system: Option<&str>, model: &str) -> bool {
    let free_system = system.is_some_and(|system| {
        FREE_SYSTEMS
            .iter()
            .any(|free| system.trim().eq_ignore_ascii_case(free))
    });
    free_system || is_free_model(model)
}

/// Whether `model` starts with one of the [`FREE_MODEL_PREFIXES`].
fn is_free_model(model: &str) -> bool {
    let model = model.trim();
    FREE_MODEL_PREFIXES.iter().any(|prefix| {
        model
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    })
}

/// Reduce a provider-specific model ID to the base model name used as a pricing key.
///
/// Strips, in order: an ARN prefix (keeping the part after the last `/`), a
/// Vertex `@version` suffix, anything up to and including a Bedrock `anthropic.`
/// provider prefix (which also removes geo prefixes such as `us.`, `eu.`, `apac.`
/// and `global.`), a Bedrock version suffix such as `-v1:0`, a trailing
/// 8-digit snapshot date, and a trailing OpenAI-style `-YYYY-MM-DD` snapshot
/// date (OpenAI and OpenAI-compatible servers report the dated ID they served).
/// Mirrors Go's `budget.NormalizeModelID`.
///
/// # Example
///
/// ```
/// use agenkit::budget::normalize_model_id;
///
/// assert_eq!(normalize_model_id("us.anthropic.claude-sonnet-5"), "claude-sonnet-5");
/// assert_eq!(
///     normalize_model_id("anthropic.claude-sonnet-4-5-20250929-v1:0"),
///     "claude-sonnet-4-5"
/// );
/// assert_eq!(normalize_model_id("claude-opus-4-5@20251101"), "claude-opus-4-5");
/// assert_eq!(normalize_model_id("gpt-4o-2024-08-06"), "gpt-4o");
/// ```
pub fn normalize_model_id(id: &str) -> String {
    let mut id = id.trim();
    if id.starts_with("arn:") {
        if let Some(i) = id.rfind('/') {
            id = &id[i + 1..];
        }
    }
    if let Some(i) = id.find('@') {
        id = &id[..i];
    }
    if let Some(i) = id.find(ANTHROPIC_PREFIX) {
        id = &id[i + ANTHROPIC_PREFIX.len()..];
    }
    strip_iso_date_suffix(strip_date_suffix(strip_version_suffix(id))).to_string()
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// Strip a trailing Bedrock model version, `-v\d+(:\d+)?`.
fn strip_version_suffix(id: &str) -> &str {
    let Some(i) = id.rfind("-v") else {
        return id;
    };
    let version = &id[i + 2..];
    let valid = match version.split_once(':') {
        Some((major, minor)) => is_digits(major) && is_digits(minor),
        None => is_digits(version),
    };
    if valid {
        &id[..i]
    } else {
        id
    }
}

/// Strip a trailing snapshot date, `-\d{8}`.
fn strip_date_suffix(id: &str) -> &str {
    match id.len().checked_sub(9) {
        Some(i) if id.as_bytes()[i] == b'-' && is_digits(&id[i + 1..]) => &id[..i],
        _ => id,
    }
}

/// Strip a trailing OpenAI snapshot date, `-\d{4}-\d{2}-\d{2}` (`gpt-4o-2024-08-06`).
fn strip_iso_date_suffix(id: &str) -> &str {
    // `d` stands for any ASCII digit.
    const SHAPE: &[u8] = b"-dddd-dd-dd";
    let Some(i) = id.len().checked_sub(SHAPE.len()) else {
        return id;
    };
    let matches = id.as_bytes()[i..]
        .iter()
        .zip(SHAPE)
        .all(|(&b, &want)| match want {
            b'd' => b.is_ascii_digit(),
            _ => b == want,
        });
    if matches {
        &id[..i]
    } else {
        id
    }
}

/// Clamp a token count from [`Usage`] to a non-negative integer.
fn count(tokens: i64) -> u64 {
    u64::try_from(tokens).unwrap_or(0)
}

/// Dollar cost of `tokens` at `rate` dollars per 1M tokens.
fn per_million(tokens: u64, rate: f64) -> f64 {
    tokens as f64 / 1_000_000.0 * rate
}

/// The price of one model, in dollars per 1 million tokens.
///
/// `cache_read` and `cache_write` price prompt-cache hits and 5-minute cache
/// writes (Anthropic, including Anthropic models on Bedrock). `None` means
/// "derive from `input`" with the standard multipliers: 0.1x for reads, 1.25x
/// for writes. One-hour cache writes cost more (2x) and cannot be told apart in
/// reported usage, so they are priced as 5-minute writes.
///
/// `long_context`, when set, replaces all rates for a request whose prompt
/// (input + cache read + cache write tokens) exceeds its threshold. Claude
/// Haiku 5.5 is priced this way above 100,000 prompt tokens.
///
/// # Example
///
/// ```
/// use agenkit::budget::ModelRates;
///
/// // A Bedrock regional endpoint priced 10% above list.
/// let rates = ModelRates::new(2.20, 11.00)
///     .with_cache_write(2.75)
///     .with_cache_read(0.22);
/// assert_eq!(rates.cache_read_rate(), 0.22);
/// ```
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelRates {
    /// Input (uncached prompt) tokens.
    pub input: f64,
    /// Output tokens.
    pub output: f64,
    /// Prompt-cache reads; `None` derives 0.1 x `input`.
    pub cache_read: Option<f64>,
    /// 5-minute prompt-cache writes; `None` derives 1.25 x `input`.
    pub cache_write: Option<f64>,
    /// Rates for prompts above a length threshold, if the model has such a tier.
    pub long_context: Option<Box<LongContextRates>>,
}

/// A prompt-length pricing tier: [`ModelRates::long_context`].
#[derive(Debug, Clone, PartialEq)]
pub struct LongContextRates {
    /// The tier applies when input + cache read + cache write tokens exceed this.
    pub threshold: u64,
    /// Rates for every category above the threshold. Their own `long_context`
    /// is ignored.
    pub rates: ModelRates,
}

/// The per-category dollar cost of one request; see [`ModelRates::cost`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct UsageCost {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

impl UsageCost {
    /// Sum of all categories.
    pub fn total(&self) -> f64 {
        self.input + self.output + self.cache_read + self.cache_write
    }
}

impl ModelRates {
    /// Input and output rates, with cache rates derived from `input`.
    pub const fn new(input: f64, output: f64) -> Self {
        Self {
            input,
            output,
            cache_read: None,
            cache_write: None,
            long_context: None,
        }
    }

    /// Set an explicit cache read rate.
    pub fn with_cache_read(mut self, rate: f64) -> Self {
        self.cache_read = Some(rate);
        self
    }

    /// Set an explicit 5-minute cache write rate.
    pub fn with_cache_write(mut self, rate: f64) -> Self {
        self.cache_write = Some(rate);
        self
    }

    /// Price prompts longer than `threshold` tokens at `rates`.
    pub fn with_long_context(mut self, threshold: u64, rates: ModelRates) -> Self {
        self.long_context = Some(Box::new(LongContextRates { threshold, rates }));
        self
    }

    /// The cache read rate, derived from `input` when not set.
    pub fn cache_read_rate(&self) -> f64 {
        self.cache_read.unwrap_or(self.input * 0.1)
    }

    /// The cache write rate, derived from `input` when not set.
    pub fn cache_write_rate(&self) -> f64 {
        self.cache_write.unwrap_or(self.input * 1.25)
    }

    /// The rates that apply to a prompt of `prompt_tokens`.
    fn tier(&self, prompt_tokens: u64) -> &ModelRates {
        match &self.long_context {
            Some(lc) if prompt_tokens > lc.threshold => &lc.rates,
            _ => self,
        }
    }

    /// The rates that apply to `usage`, after any long-context tier.
    pub(crate) fn tier_for(&self, usage: &Usage) -> &ModelRates {
        self.tier(
            count(usage.prompt_tokens)
                + count(usage.cache_read_tokens)
                + count(usage.cache_creation_tokens),
        )
    }

    /// Price one request's usage, including prompt-cache reads and writes.
    ///
    /// Prompt tokens are taken to exclude cache tokens, as Anthropic and Bedrock
    /// report them. Negative token counts are treated as zero.
    pub fn cost(&self, usage: &Usage) -> UsageCost {
        let rates = self.tier_for(usage);
        UsageCost {
            input: per_million(count(usage.prompt_tokens), rates.input),
            output: per_million(count(usage.completion_tokens), rates.output),
            cache_read: per_million(count(usage.cache_read_tokens), rates.cache_read_rate()),
            cache_write: per_million(count(usage.cache_creation_tokens), rates.cache_write_rate()),
        }
    }
}

/// Rates for a Claude model with an explicit cache price list.
fn claude(input: f64, output: f64, cache_write: f64, cache_read: f64) -> ModelRates {
    ModelRates::new(input, output)
        .with_cache_write(cache_write)
        .with_cache_read(cache_read)
}

/// Pricing information for a model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelPricingInfo {
    /// Model identifier
    pub model: String,

    /// Provider (e.g., "openai", "anthropic", "google")
    pub provider: String,

    /// Input cost per 1M tokens (USD)
    pub input_cost_per_million: f64,

    /// Output cost per 1M tokens (USD)
    pub output_cost_per_million: f64,

    /// Optional metadata
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}

impl ModelPricingInfo {
    /// Calculate cost for given token counts.
    pub fn calculate_cost(&self, input_tokens: usize, output_tokens: usize) -> f64 {
        let input_cost = (input_tokens as f64 / 1_000_000.0) * self.input_cost_per_million;
        let output_cost = (output_tokens as f64 / 1_000_000.0) * self.output_cost_per_million;
        input_cost + output_cost
    }
}

/// One row of the pricing table.
#[derive(Debug, Clone)]
struct PricingEntry {
    provider: String,
    rates: ModelRates,
    metadata: Option<serde_json::Value>,
    /// Set by the user ([`ModelPricing::set_rates`],
    /// [`ModelPricing::update_pricing`]) rather than the built-in table. User
    /// rates win over the free-systems rule (#1148).
    user: bool,
}

impl PricingEntry {
    fn info(&self, model: &str) -> ModelPricingInfo {
        ModelPricingInfo {
            model: model.to_string(),
            provider: self.provider.clone(),
            input_cost_per_million: self.rates.input,
            output_cost_per_million: self.rates.output,
            metadata: self.metadata.clone(),
        }
    }
}

/// Look `model` up exactly, then after [`normalize_model_id`]. `"default"` is
/// never a known model.
fn lookup<'a>(
    table: &'a HashMap<String, PricingEntry>,
    model: &str,
) -> Option<(&'a String, &'a PricingEntry)> {
    if model != DEFAULT_KEY {
        if let Some(found) = table.get_key_value(model) {
            return Some(found);
        }
    }
    let normalized = normalize_model_id(model);
    if normalized == DEFAULT_KEY {
        return None;
    }
    table.get_key_value(normalized.as_str())
}

/// Centralized model pricing database.
///
/// Clones share one table, so rates set through [`CostTracker::pricing`]
/// apply to that tracker.
///
/// [`CostTracker::pricing`]: crate::budget::CostTracker::pricing
#[derive(Clone)]
pub struct ModelPricing {
    pricing: Arc<RwLock<HashMap<String, PricingEntry>>>,
    default_rates: ModelRates,
}

impl ModelPricing {
    /// Create a new pricing database with default models.
    pub fn new() -> Self {
        let mut table = HashMap::new();
        let mut add = |model: &str, provider: &str, rates: ModelRates| {
            table.insert(
                model.to_string(),
                PricingEntry {
                    provider: provider.to_string(),
                    rates,
                    metadata: None,
                    user: false,
                },
            );
        };

        for &(model, input, output, cache_write, cache_read) in CLAUDE_RATES {
            add(
                model,
                "anthropic",
                claude(input, output, cache_write, cache_read),
            );
        }
        add(
            "claude-haiku-5-5",
            "anthropic",
            claude(0.10, 0.50, 0.125, 0.01)
                .with_long_context(100_000, claude(0.50, 2.50, 0.625, 0.05)),
        );
        for &(model, input, output) in CLAUDE_DERIVED_RATES {
            add(model, "anthropic", ModelRates::new(input, output));
        }
        for &(model, input, output) in OPENAI_RATES {
            add(model, "openai", ModelRates::new(input, output));
        }
        for &(model, input, output) in GOOGLE_RATES {
            add(model, "google", ModelRates::new(input, output));
        }

        Self {
            pricing: Arc::new(RwLock::new(table)),
            default_rates: Self::fallback_rates(),
        }
    }

    /// Create an empty pricing database.
    pub fn empty() -> Self {
        Self {
            pricing: Arc::new(RwLock::new(HashMap::new())),
            default_rates: Self::fallback_rates(),
        }
    }

    /// Generic fallback for unknown models under
    /// [`UnknownModelPolicy::DefaultPrice`](crate::budget::UnknownModelPolicy::DefaultPrice).
    const fn fallback_rates() -> ModelRates {
        ModelRates::new(0.01, 0.01)
    }

    /// Calculate cost for a model.
    ///
    /// The model is matched exactly, then after [`normalize_model_id`]; a
    /// long-context tier applies when `input_tokens` exceeds its threshold.
    /// Unknown models are still an error, as before #1131: an estimate for a
    /// model with no price would be meaningless. What changed in #1131 is that
    /// Bedrock, ARN, Vertex and dated IDs of priced models now resolve instead
    /// of erroring.
    pub async fn calculate(
        &self,
        model: &str,
        input_tokens: usize,
        output_tokens: usize,
    ) -> Result<f64, String> {
        let rates = self
            .rates(model)
            .await
            .ok_or_else(|| format!("Unknown model: {}", model))?;
        let usage = Usage {
            prompt_tokens: i64::try_from(input_tokens).unwrap_or(i64::MAX),
            completion_tokens: i64::try_from(output_tokens).unwrap_or(i64::MAX),
            ..Usage::default()
        };
        Ok(rates.cost(&usage).total())
    }

    /// Full rates for a model, or `None` if it is unknown: [`rates_for`]
    /// with no system, so a LiteLLM Ollama route (`ollama/llama2`) is free
    /// unless you priced it.
    ///
    /// [`rates_for`]: Self::rates_for
    pub async fn rates(&self, model: &str) -> Option<ModelRates> {
        self.rates_for(None, model).await
    }

    /// Full rates for a response from `system` (its
    /// [`METADATA_KEY_GEN_AI_SYSTEM`](crate::adapters::METADATA_KEY_GEN_AI_SYSTEM)
    /// metadata, if any) and `model`, or `None` if the model is unknown.
    ///
    /// The first of these applies (#1148):
    ///
    /// 1. rates you set for the model with [`set_rates`](Self::set_rates) or
    ///    [`update_pricing`](Self::update_pricing);
    /// 2. all-zero rates for a free response ([`is_free`]: an Ollama system or
    ///    a LiteLLM `ollama/` route);
    /// 3. the built-in table;
    /// 4. `None`: an unknown model, which the caller's
    ///    [`UnknownModelPolicy`](crate::budget::UnknownModelPolicy) handles.
    ///
    /// Model IDs are matched exactly first, then by [`normalize_model_id`].
    ///
    /// # Example
    ///
    /// ```
    /// use agenkit::budget::{ModelPricing, ModelRates};
    ///
    /// # #[tokio::main] async fn main() {
    /// let pricing = ModelPricing::new();
    /// assert_eq!(pricing.rates_for(Some("ollama"), "llama2").await, Some(ModelRates::default()));
    /// assert_eq!(pricing.rates_for(None, "llama2").await, None);
    ///
    /// // Your own rates win: here, the electricity a local model burns.
    /// pricing.set_rates("llama2", ModelRates::new(0.02, 0.02)).await;
    /// let rates = pricing.rates_for(Some("ollama"), "llama2").await.unwrap();
    /// assert_eq!((rates.input, rates.output), (0.02, 0.02));
    /// # }
    /// ```
    pub async fn rates_for(&self, system: Option<&str>, model: &str) -> Option<ModelRates> {
        let pricing = self.pricing.read().await;
        match lookup(&pricing, model) {
            Some((_, entry)) if entry.user => Some(entry.rates.clone()),
            _ if is_free(system, model) => Some(ModelRates::default()),
            found => found.map(|(_, entry)| entry.rates.clone()),
        }
    }

    /// Set the full rates for a model ID, including cache prices.
    ///
    /// An exact ID takes precedence over normalized matching, so this is how to
    /// price a Bedrock inference profile, an application inference profile ARN,
    /// a local model, or any model not in the default table. A new ID gets the
    /// provider `"custom"`. Rates set here win over the free-systems rule
    /// ([`rates_for`](Self::rates_for), #1148).
    ///
    /// # Example
    ///
    /// ```
    /// use agenkit::budget::{CostTracker, ModelRates};
    ///
    /// # #[tokio::main] async fn main() {
    /// let tracker = CostTracker::new();
    /// tracker
    ///     .pricing()
    ///     .set_rates(
    ///         "us.anthropic.claude-sonnet-5",
    ///         ModelRates::new(2.20, 11.00).with_cache_write(2.75).with_cache_read(0.22),
    ///     )
    ///     .await;
    /// # }
    /// ```
    pub async fn set_rates(&self, model: &str, rates: ModelRates) {
        let mut pricing = self.pricing.write().await;
        match pricing.get_mut(model) {
            Some(entry) => {
                entry.rates = rates;
                entry.user = true;
            }
            None => {
                pricing.insert(
                    model.to_string(),
                    PricingEntry {
                        provider: "custom".to_string(),
                        rates,
                        metadata: None,
                        user: true,
                    },
                );
            }
        }
    }

    /// Rates used for unknown models under
    /// [`UnknownModelPolicy::DefaultPrice`](crate::budget::UnknownModelPolicy::DefaultPrice):
    /// $0.01 per 1M input and output tokens.
    pub fn default_rates(&self) -> ModelRates {
        self.default_rates.clone()
    }

    /// For each category, the highest rate of any known model, long-context
    /// tiers included. Used to price unknown models conservatively.
    pub async fn max_rates(&self) -> ModelRates {
        let pricing = self.pricing.read().await;
        let mut max = UsageCost::default();
        let mut consider = |r: &ModelRates| {
            max.input = max.input.max(r.input);
            max.output = max.output.max(r.output);
            max.cache_read = max.cache_read.max(r.cache_read_rate());
            max.cache_write = max.cache_write.max(r.cache_write_rate());
        };
        for (model, entry) in pricing.iter() {
            if model == DEFAULT_KEY {
                continue;
            }
            consider(&entry.rates);
            if let Some(lc) = &entry.rates.long_context {
                consider(&lc.rates);
            }
        }
        ModelRates::new(max.input, max.output)
            .with_cache_read(max.cache_read)
            .with_cache_write(max.cache_write)
    }

    /// Get pricing info for a model, matched exactly, then after
    /// [`normalize_model_id`]. The returned `model` is the matched table key.
    pub async fn get_model_pricing(&self, model: &str) -> Option<ModelPricingInfo> {
        let pricing = self.pricing.read().await;
        lookup(&pricing, model).map(|(key, entry)| entry.info(key))
    }

    /// List all models.
    pub async fn list_models(&self) -> Vec<String> {
        let pricing = self.pricing.read().await;
        pricing
            .keys()
            .filter(|model| model.as_str() != DEFAULT_KEY)
            .cloned()
            .collect()
    }

    /// List models by provider.
    pub async fn list_models_by_provider(&self, provider: &str) -> Vec<String> {
        let pricing = self.pricing.read().await;
        pricing
            .iter()
            .filter(|(model, entry)| model.as_str() != DEFAULT_KEY && entry.provider == provider)
            .map(|(model, _)| model.clone())
            .collect()
    }

    /// Update input and output pricing for a model. Cache prices are derived
    /// from the input price and any long-context tier is dropped; use
    /// [`set_rates`](Self::set_rates) to set them explicitly. Like
    /// `set_rates`, these rates win over the free-systems rule (#1148).
    pub async fn update_pricing(&self, info: ModelPricingInfo) {
        let mut pricing = self.pricing.write().await;
        pricing.insert(
            info.model,
            PricingEntry {
                provider: info.provider,
                rates: ModelRates::new(info.input_cost_per_million, info.output_cost_per_million),
                metadata: info.metadata,
                user: true,
            },
        );
    }

    /// Remove a model from pricing.
    pub async fn remove_model(&self, model: &str) -> bool {
        let mut pricing = self.pricing.write().await;
        pricing.remove(model).is_some()
    }

    /// Get all pricing information.
    pub async fn get_all_pricing(&self) -> HashMap<String, ModelPricingInfo> {
        let pricing = self.pricing.read().await;
        pricing
            .iter()
            .map(|(model, entry)| (model.clone(), entry.info(model)))
            .collect()
    }
}

impl Default for ModelPricing {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    fn usage(prompt: i64, completion: i64, cache_read: i64, cache_write: i64) -> Usage {
        Usage {
            prompt_tokens: prompt,
            completion_tokens: completion,
            total_tokens: prompt + completion,
            cache_read_tokens: cache_read,
            cache_creation_tokens: cache_write,
        }
    }

    #[tokio::test]
    async fn test_pricing_calculation() {
        let pricing = ModelPricing::new();

        // Test GPT-4: $30/1M input, $60/1M output
        let cost = pricing
            .calculate("gpt-4", 1_000_000, 500_000)
            .await
            .unwrap();
        assert!((cost - 60.0).abs() < 0.01); // $30 + $30 = $60

        // Test GPT-3.5: $0.5/1M input, $1.5/1M output
        let cost = pricing
            .calculate("gpt-3.5-turbo", 1_000_000, 1_000_000)
            .await
            .unwrap();
        assert!((cost - 2.0).abs() < 0.01); // $0.5 + $1.5 = $2
    }

    #[tokio::test]
    async fn test_list_models() {
        let pricing = ModelPricing::new();
        let models = pricing.list_models().await;
        assert!(models.len() >= 8); // At least 8 default models
        assert!(models.contains(&"gpt-4".to_string()));
        assert!(models.contains(&"claude-3-opus".to_string()));
        assert!(models.contains(&"claude-sonnet-5".to_string()));
        assert!(!models.contains(&"default".to_string()));
    }

    #[tokio::test]
    async fn test_list_models_by_provider() {
        let pricing = ModelPricing::new();
        let openai_models = pricing.list_models_by_provider("openai").await;
        assert!(openai_models.contains(&"gpt-4".to_string()));
        assert!(openai_models.contains(&"gpt-3.5-turbo".to_string()));

        let anthropic_models = pricing.list_models_by_provider("anthropic").await;
        assert!(anthropic_models.contains(&"claude-3-opus".to_string()));
        assert!(anthropic_models.contains(&"claude-3-haiku".to_string()));
        assert!(anthropic_models.contains(&"claude-opus-5-5".to_string()));
    }

    #[tokio::test]
    async fn test_update_pricing() {
        let pricing = ModelPricing::new();

        let custom_info = ModelPricingInfo {
            model: "custom-model".to_string(),
            provider: "custom".to_string(),
            input_cost_per_million: 5.0,
            output_cost_per_million: 10.0,
            metadata: None,
        };

        pricing.update_pricing(custom_info).await;

        let cost = pricing
            .calculate("custom-model", 1_000_000, 1_000_000)
            .await
            .unwrap();
        assert!((cost - 15.0).abs() < 0.01);
    }

    #[tokio::test]
    async fn test_unknown_model() {
        let pricing = ModelPricing::new();
        let result = pricing.calculate("unknown-model", 1000, 500).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_small_token_counts() {
        let pricing = ModelPricing::new();

        // Test with small token counts (typical API call)
        let cost = pricing.calculate("gpt-4", 1000, 500).await.unwrap();
        // (1000/1M * $30) + (500/1M * $60) = $0.03 + $0.03 = $0.06
        assert!((cost - 0.06).abs() < 0.001);
    }

    // --- #1131: current Claude and Bedrock IDs, cache and long-context pricing ---

    #[test]
    fn test_normalize_model_id() {
        let cases = [
            ("claude-sonnet-5", "claude-sonnet-5"),
            ("us.anthropic.claude-sonnet-5", "claude-sonnet-5"),
            ("eu.anthropic.claude-opus-5-5", "claude-opus-5-5"),
            ("apac.anthropic.claude-haiku-4-5", "claude-haiku-4-5"),
            ("global.anthropic.claude-sonnet-5-5", "claude-sonnet-5-5"),
            ("anthropic.claude-sonnet-4-5-20250929-v1:0", "claude-sonnet-4-5"),
            ("us.anthropic.claude-opus-4-1-20250805-v1:0", "claude-opus-4-1"),
            ("claude-sonnet-4-20250514", "claude-sonnet-4"),
            ("claude-opus-4-5@20251101", "claude-opus-4-5"),
            (
                "arn:aws:bedrock:us-east-1:123456789012:inference-profile/global.anthropic.claude-opus-5-5",
                "claude-opus-5-5",
            ),
            ("meta.llama3-1-70b-instruct-v1:0", "meta.llama3-1-70b-instruct"),
            ("gpt-4o", "gpt-4o"),
            // OpenAI-style snapshot dates, as OpenAI-compatible servers report them.
            ("gpt-4o-2024-08-06", "gpt-4o"),
            ("o3-2025-04-16", "o3"),
        ];
        for (input, want) in cases {
            assert_eq!(
                normalize_model_id(input),
                want,
                "normalize_model_id({input:?})"
            );
        }
    }

    #[test]
    fn test_normalize_model_id_leaves_non_suffixes() {
        // Not a version (-v without digits), not an 8-digit date and not a
        // -YYYY-MM-DD date.
        assert_eq!(normalize_model_id("model-vx"), "model-vx");
        assert_eq!(normalize_model_id("model-v1:"), "model-v1:");
        assert_eq!(normalize_model_id("model-2025010"), "model-2025010");
        assert_eq!(normalize_model_id("gpt-4o-2024-0806"), "gpt-4o-2024-0806");
        assert_eq!(normalize_model_id("gpt-4o-2024-08-6"), "gpt-4o-2024-08-6");
        assert_eq!(normalize_model_id("é-2024-08-06"), "é");
        assert_eq!(normalize_model_id("  claude-sonnet-5 "), "claude-sonnet-5");
    }

    #[tokio::test]
    async fn test_rates_resolve_openai_snapshot_ids() {
        let r = ModelPricing::new()
            .rates("gpt-4o-2024-08-06")
            .await
            .expect("gpt-4o-2024-08-06 resolves to gpt-4o");
        assert_eq!((r.input, r.output), (2.50, 10.00));
    }

    #[tokio::test]
    async fn test_rates_resolve_bedrock_and_dated_ids() {
        let pricing = ModelPricing::new();
        for id in [
            "claude-sonnet-5",
            "us.anthropic.claude-sonnet-5",
            "global.anthropic.claude-sonnet-5",
            "arn:aws:bedrock:us-west-2:1:inference-profile/us.anthropic.claude-sonnet-5",
        ] {
            let r = pricing
                .rates(id)
                .await
                .unwrap_or_else(|| panic!("rates({id:?}) unknown"));
            assert_eq!((r.input, r.output), (2.00, 10.00), "rates({id:?})");
        }
        assert!(
            pricing.rates("default").await.is_none(),
            "\"default\" is the fallback, not a model"
        );
        assert!(pricing
            .rates("meta.llama3-1-70b-instruct-v1:0")
            .await
            .is_none());
    }

    #[tokio::test]
    async fn test_set_rates_exact_id_beats_normalized_match() {
        let pricing = ModelPricing::new();
        pricing
            .set_rates("us.anthropic.claude-sonnet-5", ModelRates::new(2.20, 11.00))
            .await;

        let exact = pricing.rates("us.anthropic.claude-sonnet-5").await.unwrap();
        let base = pricing.rates("claude-sonnet-5").await.unwrap();
        assert_eq!(exact.input, 2.20);
        assert_eq!(base.input, 2.00);
    }

    #[tokio::test]
    async fn test_calculate_uses_normalized_rates() {
        let pricing = ModelPricing::new();
        let cost = pricing
            .calculate("us.anthropic.claude-opus-5-5", 0, 1_000_000)
            .await
            .unwrap();
        assert!(approx(cost, 20.00), "Opus 5.5 output: {cost}");
    }

    #[tokio::test]
    async fn test_cost_prices_cache_tokens() {
        let rates = ModelPricing::new().rates("claude-sonnet-5").await.unwrap();
        let c = rates.cost(&usage(1_000_000, 1_000_000, 1_000_000, 1_000_000));
        // Sonnet 5: $2 input, $10 output, $0.20 cache read, $2.50 5m cache write.
        assert!(approx(c.input, 2.00), "{c:?}");
        assert!(approx(c.output, 10.00), "{c:?}");
        assert!(approx(c.cache_read, 0.20), "{c:?}");
        assert!(approx(c.cache_write, 2.50), "{c:?}");
        assert!(approx(c.total(), 14.70), "{c:?}");
    }

    #[tokio::test]
    async fn test_opus_5_5_cache_pricing() {
        let rates = ModelPricing::new()
            .rates("global.anthropic.claude-opus-5-5")
            .await
            .unwrap();
        let c = rates.cost(&usage(1_000_000, 0, 1_000_000, 1_000_000));
        assert!(approx(c.input, 4.00), "{c:?}");
        assert!(approx(c.cache_read, 0.20), "{c:?}");
        assert!(approx(c.cache_write, 5.00), "{c:?}");
    }

    #[test]
    fn test_cost_derives_cache_rates_when_unset() {
        let c = ModelRates::new(10.00, 20.00).cost(&usage(0, 0, 1_000_000, 1_000_000));
        assert!(approx(c.cache_read, 1.00), "{c:?}");
        assert!(approx(c.cache_write, 12.50), "{c:?}");
    }

    #[tokio::test]
    async fn test_haiku_5_5_long_context_tier() {
        let rates = ModelPricing::new().rates("claude-haiku-5-5").await.unwrap();

        let short = rates.cost(&usage(100_000, 1_000_000, 0, 0));
        assert!(
            approx(short.output, 0.50),
            "prompt of exactly 100,000 uses the standard tier: {short:?}"
        );

        // Cache tokens count toward prompt length: 60k input + 50k cache read > 100k.
        let long = rates.cost(&usage(60_000, 1_000_000, 50_000, 0));
        assert!(approx(long.output, 2.50), "{long:?}");
        assert!(
            approx(long.input, 60_000.0 / 1_000_000.0 * 0.50),
            "{long:?}"
        );
        assert!(
            approx(long.cache_read, 50_000.0 / 1_000_000.0 * 0.05),
            "{long:?}"
        );
    }

    #[tokio::test]
    async fn test_max_rates_covers_long_context_and_cache() {
        let pricing = ModelPricing::new();
        // The Rust table keeps gpt-4 at its $30/$60 list price, so it sets the
        // input and derived cache maxima: $30 input, 1.25 x 30 = $37.50 cache
        // write, 0.1 x 30 = $3.00 cache read. Opus 4/4.1 sets the $75 output.
        let m = pricing.max_rates().await;
        assert_eq!(
            (m.input, m.output, m.cache_write_rate(), m.cache_read_rate()),
            (30.00, 75.00, 37.50, 3.00)
        );

        // Without gpt-4 the maxima are Go's: Opus 4/4.1 at $15 input, $75
        // output, $18.75 cache write and $1.50 cache read.
        assert!(pricing.remove_model("gpt-4").await);
        let m = pricing.max_rates().await;
        assert_eq!(
            (m.input, m.output, m.cache_write_rate(), m.cache_read_rate()),
            (15.00, 75.00, 18.75, 1.50)
        );
    }

    #[tokio::test]
    async fn test_max_rates_includes_long_context_tier() {
        let pricing = ModelPricing::empty();
        pricing
            .set_rates(
                "tiered",
                ModelRates::new(1.0, 2.0).with_long_context(10, ModelRates::new(3.0, 4.0)),
            )
            .await;
        let m = pricing.max_rates().await;
        assert_eq!((m.input, m.output), (3.0, 4.0));
    }

    #[tokio::test]
    async fn test_get_model_pricing_resolves_normalized_ids() {
        let pricing = ModelPricing::new();
        let info = pricing
            .get_model_pricing("us.anthropic.claude-opus-5-5")
            .await
            .unwrap();
        assert_eq!(info.model, "claude-opus-5-5");
        assert_eq!(info.provider, "anthropic");
        assert_eq!(
            (info.input_cost_per_million, info.output_cost_per_million),
            (4.00, 20.00)
        );
        assert!(pricing.get_model_pricing("no-such-model").await.is_none());
    }

    #[test]
    fn test_default_rates() {
        let d = ModelPricing::new().default_rates();
        assert_eq!((d.input, d.output), (0.01, 0.01));
    }

    // --- #1149: the new OpenAI and Gemini defaults; #1148: free systems ---

    #[tokio::test]
    async fn test_new_default_model_rates() {
        let pricing = ModelPricing::new();

        let luna = pricing
            .rates("gpt-6-luna")
            .await
            .expect("gpt-6-luna priced");
        assert_eq!((luna.input, luna.output), (0.10, 0.50));
        assert!(approx(luna.cache_read_rate(), 0.01), "{luna:?}");

        // Google's 2027 rate, not the 0.75/3.75 it charges through 2026-12-31.
        let flash = pricing
            .rates("gemini-3.6-flash")
            .await
            .expect("gemini-3.6-flash priced");
        assert_eq!((flash.input, flash.output), (1.50, 7.50));
        assert!(approx(flash.cache_read_rate(), 0.15), "{flash:?}");

        let providers = [("gpt-6-luna", "openai"), ("gemini-3.6-flash", "google")];
        for (model, provider) in providers {
            let info = pricing.get_model_pricing(model).await.unwrap();
            assert_eq!(info.provider, provider, "{model}");
        }
    }

    #[test]
    fn test_is_free() {
        let free = [
            (Some("ollama"), "llama2"),
            (Some("Ollama"), "llama3.3"),
            (Some(" OLLAMA "), "mistral"),
            // The system decides, whatever the model is called.
            (Some("ollama"), "gpt-6-luna"),
            // LiteLLM's `ollama_chat/` route prefix, stamped as the system,
            // with the bare model ID a proxy may report.
            (Some("ollama_chat"), "llama2"),
            (Some("OLLAMA_CHAT"), "llama3"),
            // LiteLLM's Ollama routes are free with no system key.
            (None, "ollama/llama2"),
            (None, "ollama_chat/llama3"),
            (Some("openai"), "ollama/llama2"),
            (None, "OLLAMA/llama2"),
        ];
        for (system, model) in free {
            assert!(is_free(system, model), "is_free({system:?}, {model:?})");
        }

        let not_free = [
            (None, "llama2"),
            (Some("openai"), "gpt-6-luna"),
            (Some("anthropic"), "claude-sonnet-5-5"),
            (Some("ollama-cloud"), "llama2"),
            (Some(""), "llama2"),
            (None, "myollama/llama2"),
            (None, "ollama"),
            (None, ""),
        ];
        for (system, model) in not_free {
            assert!(!is_free(system, model), "is_free({system:?}, {model:?})");
        }
    }

    #[tokio::test]
    async fn test_free_model_prefixes_price_at_zero() {
        let pricing = ModelPricing::new();
        for id in ["ollama/llama2", "ollama_chat/llama3.3", "OLLAMA/mistral"] {
            assert_eq!(
                pricing.rates(id).await,
                Some(ModelRates::default()),
                "rates({id:?})"
            );
        }
        let cost = pricing
            .calculate("ollama/llama2", 1_000_000, 1_000_000)
            .await
            .unwrap();
        assert_eq!(cost, 0.0);

        // A bare local model name is still unknown: only the system key makes it free.
        assert!(pricing.rates("llama2").await.is_none());
        // Free routes are not table rows, so they cannot raise the maxima.
        assert!(!pricing
            .list_models()
            .await
            .contains(&"ollama/llama2".to_string()));

        // Rates you set win over the free rule (#1148).
        pricing
            .set_rates("ollama/llama2", ModelRates::new(1.0, 2.0))
            .await;
        assert_eq!(pricing.rates("ollama/llama2").await.unwrap().input, 1.0);
    }

    /// #1148 precedence: user rates, then free, then the built-in table, then unknown.
    #[tokio::test]
    async fn test_rates_for_precedence() {
        let pricing = ModelPricing::new();
        let free = Some(ModelRates::default());

        // A free system is free, even for a model the built-in table prices.
        assert_eq!(pricing.rates_for(Some("ollama"), "llama2").await, free);
        assert_eq!(pricing.rates_for(Some("ollama"), "gpt-6-luna").await, free);
        // Without a free system or route, the table, then unknown.
        let luna = pricing.rates_for(None, "gpt-6-luna").await.unwrap();
        assert_eq!(luna.input, 0.10);
        assert_eq!(pricing.rates_for(Some("openai"), "llama2").await, None);

        // Rates the user set win over the free rule, by either setter, and
        // through normalized matching.
        pricing.set_rates("llama2", ModelRates::new(1.0, 2.0)).await;
        let set = pricing.rates_for(Some("ollama"), "llama2").await.unwrap();
        assert_eq!((set.input, set.output), (1.0, 2.0));

        pricing
            .update_pricing(ModelPricingInfo {
                model: "llama3.3".to_string(),
                provider: "custom".to_string(),
                input_cost_per_million: 3.0,
                output_cost_per_million: 4.0,
                metadata: None,
            })
            .await;
        let updated = pricing.rates_for(Some("Ollama"), "llama3.3").await.unwrap();
        assert_eq!((updated.input, updated.output), (3.0, 4.0));

        // Overriding a built-in row makes it the user's.
        pricing
            .set_rates("gpt-6-luna", ModelRates::new(5.0, 6.0))
            .await;
        let overridden = pricing
            .rates_for(Some("ollama"), "gpt-6-luna-2026-11-01")
            .await
            .unwrap();
        assert_eq!(overridden.input, 5.0);
    }
}
