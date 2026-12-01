package io.agenkit.budget

import io.agenkit.adapters.TokenUsage
import org.slf4j.LoggerFactory
import java.util.concurrent.atomic.AtomicReference

/** Input and output price of one model, in dollars per 1,000 tokens.
  *
  * The per-1K view of a [[ModelRates]] entry, kept for the original
  * `ModelPricing.get`/`ModelPricing.pricing` API. [[ModelRates]] (per 1M
  * tokens, with cache rates and long-context tiers) is what budgets price with.
  */
case class ModelPricing(
  inputPricePer1k: Double,
  outputPricePer1k: Double
)

/** The price of one model, in dollars per 1 million tokens.
  *
  * `cacheRead` and `cacheWrite` price prompt-cache hits and 5-minute cache
  * writes (Anthropic, including Anthropic models on Bedrock). When `None` they
  * are derived from `input`: 0.1x for reads, 1.25x for writes. One-hour cache
  * writes cost more (2x) and cannot be told apart in reported usage, so they are
  * priced as 5-minute writes.
  *
  * `longContext`, when set, replaces all rates for a request whose prompt
  * (input + cache read + cache write tokens) exceeds `longContextThreshold`.
  * Claude Haiku 5.5 is priced this way above 100,000 prompt tokens.
  */
final case class ModelRates(
  input: Double,
  output: Double,
  cacheRead: Option[Double] = None,
  cacheWrite: Option[Double] = None,
  longContextThreshold: Long = 0L,
  longContext: Option[ModelRates] = None
):
  /** Cache-read rate, derived as 0.1x input when not set. */
  def cacheReadRate: Double = cacheRead.getOrElse(input * 0.1)

  /** 5-minute cache-write rate, derived as 1.25x input when not set. */
  def cacheWriteRate: Double = cacheWrite.getOrElse(input * 1.25)

  /** Prices one request's usage. Prompt tokens are taken to exclude cache
    * tokens, as Anthropic and Bedrock report them.
    */
  def cost(usage: TokenUsage): UsageCost =
    val prompt = usage.promptTokens + usage.cacheReadTokens + usage.cacheCreationTokens
    val r = longContext match
      case Some(tier) if longContextThreshold > 0 && prompt > longContextThreshold => tier
      case _                                                                     => this
    def perToken(tokens: Long, rate: Double): Double = tokens.toDouble / 1_000_000 * rate
    UsageCost(
      input = perToken(usage.promptTokens, r.input),
      output = perToken(usage.completionTokens, r.output),
      cacheRead = perToken(usage.cacheReadTokens, r.cacheReadRate),
      cacheWrite = perToken(usage.cacheCreationTokens, r.cacheWriteRate)
    )

/** The per-category cost of one request, in dollars. */
final case class UsageCost(input: Double, output: Double, cacheRead: Double, cacheWrite: Double):
  def total: Double = input + output + cacheRead + cacheWrite

/** A thread-safe table of [[ModelRates]], keyed by model ID.
  *
  * Model IDs are matched exactly first, then after
  * [[ModelPricing.normalizeModelId]], so Bedrock inference-profile IDs such as
  * `us.anthropic.claude-sonnet-5` and dated IDs such as
  * `claude-sonnet-4-20250514` resolve to their base model. `"default"` holds the
  * fallback rates and is never a known model.
  *
  * Bedrock and other cloud platforms set their own prices: regional and
  * multi-region Bedrock endpoints for Claude 4.5 and later cost about 10% more
  * than global ones. Call [[setRates]] with the exact ID you use when the list
  * price is not what you pay.
  *
  * Local inference is free: a response from one of the
  * [[ModelPricing.FreeSystems]], or with a model ID starting with one of the
  * [[ModelPricing.FreeModelPrefixes]], costs $0 and is never an unknown model
  * (#1148). See [[ModelPricing.isFree]]. Explicit rates (set with [[setRates]],
  * or an `initial` entry that differs from the built-in table) take precedence
  * over this rule, and it takes precedence over the built-in table.
  *
  * {{{
  * val table = PricingTable()
  * table.setRates("us.anthropic.claude-sonnet-5", ModelRates(2.20, 11.00))
  * table.rates("us.anthropic.claude-sonnet-5") // Some(ModelRates(2.2, 11.0, ...))
  * }}}
  */
final class PricingTable(initial: Map[String, ModelRates] = ModelPricing.defaultRates):
  private val logger = LoggerFactory.getLogger(classOf[PricingTable])
  private val table  = AtomicReference(initial)

  /** The rates the user configured, which win over the free rule: every
    * [[setRates]] call, and each `initial` entry that is not a built-in row.
    */
  private val explicit = AtomicReference(
    initial.filter { case (id, r) => !ModelPricing.defaultRates.get(id).contains(r) }
  )

  /** The rates for `model`, or `None` when it has no known price. Matching is
    * exact first, then by [[ModelPricing.normalizeModelId]].
    */
  def rates(model: String): Option[ModelRates] = PricingTable.lookup(table.get(), model)

  /** The rates a response from `model`, served by `system`, is charged at. In
    * order of precedence: explicit rates; $0 for a free response
    * ([[ModelPricing.isFree]]); the built-in table. `None` for an unknown model.
    */
  private[budget] def responseRates(model: String, system: Option[String] = None): Option[ModelRates] =
    PricingTable.lookup(explicit.get(), model)
      .orElse(Option.when(ModelPricing.isFree(model, system))(ModelPricing.FreeRates))
      .orElse(rates(model))

  /** The fallback rates used for unknown models under
    * [[UnknownModelPolicy.DefaultPrice]].
    */
  def defaultRates: ModelRates =
    table.get().getOrElse(ModelPricing.DefaultKey, ModelPricing.FallbackRates)

  /** For each category, the highest effective rate of any known model,
    * long-context tiers included. Used to price unknown models conservatively.
    */
  def maxRates: ModelRates =
    val all = table.get().iterator
      .collect { case (id, r) if id != ModelPricing.DefaultKey => r :: r.longContext.toList }
      .flatten
      .toList
    def max(f: ModelRates => Double): Double = all.map(f).maxOption.getOrElse(0.0)
    ModelRates(
      input = max(_.input),
      output = max(_.output),
      cacheRead = Some(max(_.cacheReadRate)),
      cacheWrite = Some(max(_.cacheWriteRate))
    )

  /** Sets the full rates for a model ID, including cache prices. An exact ID
    * takes precedence over normalized matching, so this is how to price a
    * Bedrock inference profile, an application inference profile ARN, or any
    * model not in the default table.
    */
  def setRates(model: String, rates: ModelRates): Unit =
    table.updateAndGet(_.updated(model, rates))
    explicit.updateAndGet(_.updated(model, rates))
    ()

  /** Cost of `usage` for `model`. A free model ID ([[ModelPricing.isFree]])
    * costs $0 unless it has explicit rates; unknown models use
    * [[defaultRates]] and log a warning. `BudgetLimiter` applies its
    * [[UnknownModelPolicy]] instead.
    */
  def cost(model: String, usage: TokenUsage): UsageCost = ratesOrDefault(model).cost(usage)

  /** Input-plus-output cost in dollars. A free model ID costs $0; unknown
    * models use [[defaultRates]] and log a warning.
    */
  def estimateCost(model: String, inputTokens: Long, outputTokens: Long): Double =
    cost(model, TokenUsage(inputTokens, outputTokens, inputTokens + outputTokens, 0L, 0L)).total

  /** All priced model IDs, excluding `"default"`. */
  def models: List[String] =
    table.get().keys.filterNot(_ == ModelPricing.DefaultKey).toList.sorted

  /** [[responseRates]] for `model` with no system, else [[defaultRates]] with a
    * logged warning.
    */
  private[budget] def ratesOrDefault(model: String): ModelRates =
    responseRates(model).getOrElse {
      logger.warn(s"Unknown model '$model', using default pricing")
      defaultRates
    }

object PricingTable:
  /** Matches `model` exactly, then by [[ModelPricing.normalizeModelId]];
    * `"default"` is never a model.
    */
  private[budget] def lookup(t: Map[String, ModelRates], model: String): Option[ModelRates] =
    def known(id: String): Option[ModelRates] =
      if id == ModelPricing.DefaultKey then None else t.get(id)
    known(model).orElse(known(ModelPricing.normalizeModelId(model)))

object ModelPricing:
  /** The table key of the fallback rates for unknown models. */
  val DefaultKey = "default"

  private[budget] val FallbackRates = ModelRates(0.01, 0.01)

  /** The response metadata key naming the provider that served it
    * (OpenTelemetry `gen_ai.system`), spelled as Python's
    * `METADATA_KEY_GEN_AI_SYSTEM` and Go's `agenkit.MetadataKeyGenAISystem`.
    */
  val GenAiSystemMetadataKey = "gen_ai_system"

  /** Providers whose responses cost nothing (local inference), in lower case.
    * Matched ignoring case against a response's [[GenAiSystemMetadataKey]]
    * metadata.
    */
  val FreeSystems: Set[String] = Set("ollama", "ollama_chat")

  /** Model ID prefixes that LiteLLM routes to a free provider (`ollama/llama2`),
    * in lower case. Matched ignoring case.
    */
  val FreeModelPrefixes: List[String] = List("ollama/", "ollama_chat/")

  /** The all-zero rates of a free response. */
  private[budget] val FreeRates = ModelRates(0.0, 0.0, cacheRead = Some(0.0), cacheWrite = Some(0.0))

  /** True when a response costs nothing: its `system` (the
    * [[GenAiSystemMetadataKey]] metadata) is one of the [[FreeSystems]], or
    * `model` starts with one of the [[FreeModelPrefixes]], both ignoring case.
    * Explicit rates for the model (`PricingTable.setRates`) still take precedence.
    */
  def isFree(model: String, system: Option[String] = None): Boolean =
    system.exists(s => FreeSystems.contains(s.trim.toLowerCase(java.util.Locale.ROOT))) ||
      Option(model).exists { m =>
        val id = m.trim.toLowerCase(java.util.Locale.ROOT)
        FreeModelPrefixes.exists(id.startsWith)
      }

  /** Rates for a Claude model with an explicit cache price list, in the column
    * order of Anthropic's price page: input, output, 5m cache write, cache read.
    */
  private def claude(input: Double, output: Double, cacheWrite: Double, cacheRead: Double): ModelRates =
    ModelRates(input, output, cacheRead = Some(cacheRead), cacheWrite = Some(cacheWrite))

  private val haiku55 = claude(0.10, 0.50, 0.125, 0.01).copy(
    longContextThreshold = 100_000L,
    longContext = Some(claude(0.50, 2.50, 0.625, 0.05))
  )

  /** Default rates per 1M tokens. Claude prices are Anthropic's first-party
    * list prices as published on 2026-11-30
    * (https://platform.claude.com/docs/en/about-claude/pricing).
    */
  val defaultRates: Map[String, ModelRates] = Map(
    // OpenAI
    "gpt-6-luna"    -> ModelRates(0.10, 0.50, cacheRead = Some(0.01)),
    "gpt-4o"        -> ModelRates(5.00, 15.00),
    "gpt-4o-mini"   -> ModelRates(0.15, 0.60),
    "gpt-3.5-turbo" -> ModelRates(0.50, 1.50),

    // Anthropic: input, output, 5m cache write, cache read
    "claude-fable-5-2"  -> claude(8.00, 40.00, 10.00, 0.20),
    "claude-mythos-5-2" -> claude(8.00, 40.00, 10.00, 0.20),
    "claude-fable-5-1"  -> claude(10.00, 50.00, 12.50, 0.25),
    "claude-mythos-5-1" -> claude(10.00, 50.00, 12.50, 0.25),
    "claude-fable-5"    -> claude(10.00, 50.00, 12.50, 1.00),
    "claude-mythos-5"   -> claude(10.00, 50.00, 12.50, 1.00),
    "claude-opus-5-5"   -> claude(4.00, 20.00, 5.00, 0.20),
    "claude-opus-5"     -> claude(5.00, 25.00, 6.25, 0.50),
    "claude-opus-4-8"   -> claude(5.00, 25.00, 6.25, 0.50),
    "claude-opus-4-7"   -> claude(5.00, 25.00, 6.25, 0.50),
    "claude-opus-4-6"   -> claude(5.00, 25.00, 6.25, 0.50),
    "claude-opus-4-5"   -> claude(5.00, 25.00, 6.25, 0.50),
    "claude-opus-4-1"   -> claude(15.00, 75.00, 18.75, 1.50),
    "claude-opus-4"     -> claude(15.00, 75.00, 18.75, 1.50),
    "claude-opus-4-0"   -> claude(15.00, 75.00, 18.75, 1.50),
    "claude-sonnet-5-5" -> claude(2.00, 10.00, 2.50, 0.10),
    "claude-sonnet-5"   -> claude(2.00, 10.00, 2.50, 0.20),
    "claude-sonnet-4-6" -> claude(3.00, 15.00, 3.75, 0.30),
    "claude-sonnet-4-5" -> claude(3.00, 15.00, 3.75, 0.30),
    "claude-sonnet-4.5" -> claude(3.00, 15.00, 3.75, 0.30),
    "claude-sonnet-4"   -> claude(3.00, 15.00, 3.75, 0.30),
    "claude-sonnet-4-0" -> claude(3.00, 15.00, 3.75, 0.30),
    "claude-haiku-5-5"  -> haiku55,
    "claude-haiku-4-5"  -> claude(1.00, 5.00, 1.25, 0.10),
    "claude-haiku-3"    -> ModelRates(0.25, 1.25),

    // Google: the rates from 2027-01-01 (0.75/3.75 until then), so a hard cap never under-counts.
    "gemini-3.6-flash" -> ModelRates(1.50, 7.50, cacheRead = Some(0.15)),

    // Generic fallback, used only for unknown models (see UnknownModelPolicy)
    DefaultKey -> FallbackRates
  )

  /** A trailing Bedrock model version: `-v1:0`, `-v2`. */
  private val VersionSuffix = """-v\d+(:\d+)?$""".r

  /** A trailing snapshot date: `claude-sonnet-4-20250514`. */
  private val DateSuffix = """-\d{8}$""".r

  /** A trailing OpenAI-style snapshot date: `gpt-4o-2024-08-06`. */
  private val DashedDateSuffix = """-\d{4}-\d{2}-\d{2}$""".r

  private val AnthropicProvider = "anthropic."

  /** Reduces a provider-specific model ID to the base model name used as a
    * pricing key. Strips, in order: an ARN prefix (keeping the part after the
    * last `/`), a Vertex `@version` suffix, anything up to and including a
    * Bedrock `anthropic.` provider prefix (which also removes geo prefixes such
    * as `us.`, `eu.`, `apac.` and `global.`), a Bedrock version suffix such as
    * `-v1:0`, a trailing 8-digit snapshot date, and a trailing OpenAI-style
    * `-YYYY-MM-DD` snapshot date (OpenAI-compatible APIs report the dated
    * served ID).
    *
    * {{{
    * normalizeModelId("us.anthropic.claude-sonnet-5")              // claude-sonnet-5
    * normalizeModelId("anthropic.claude-sonnet-4-5-20250929-v1:0") // claude-sonnet-4-5
    * normalizeModelId("claude-opus-4-5@20251101")                  // claude-opus-4-5
    * normalizeModelId("gpt-4o-2024-08-06")                         // gpt-4o
    * }}}
    */
  def normalizeModelId(id: String): String =
    val trimmed = id.trim
    val noArn =
      if trimmed.startsWith("arn:") then trimmed.substring(trimmed.lastIndexOf('/') + 1) else trimmed
    val noVertex = noArn.indexOf('@') match
      case -1 => noArn
      case i  => noArn.substring(0, i)
    val noProvider = noVertex.indexOf(AnthropicProvider) match
      case -1 => noVertex
      case i  => noVertex.substring(i + AnthropicProvider.length)
    val noDate = DateSuffix.replaceFirstIn(VersionSuffix.replaceFirstIn(noProvider, ""), "")
    DashedDateSuffix.replaceFirstIn(noDate, "")

  /** Read-only table behind the static API below. */
  private val shared = PricingTable()

  private def per1k(r: ModelRates): ModelPricing = ModelPricing(r.input / 1000, r.output / 1000)

  /** Default input/output prices per 1K tokens, excluding `"default"`. */
  val pricing: Map[String, ModelPricing] =
    defaultRates.collect { case (id, r) if id != DefaultKey => id -> per1k(r) }

  /** Per-1K input/output prices for `model`, matched exactly and then by
    * [[normalizeModelId]]; `None` for an unknown model.
    */
  def get(model: String): Option[ModelPricing] = shared.rates(model).map(per1k)

  /** Input-plus-output cost in dollars at the default rates. An unknown model
    * is priced at the `"default"` rates ($0.01 per 1M tokens) with a logged
    * warning; it was a silent $0 before #1131.
    */
  def estimateCost(model: String, inputTokens: Int, outputTokens: Int): Double =
    shared.estimateCost(model, inputTokens.toLong, outputTokens.toLong)
