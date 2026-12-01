package io.agenkit.budget

import io.agenkit.adapters.TokenUsage
import java.time.Instant
import java.util.concurrent.atomic.AtomicReference

/** The cost of one request.
  *
  * `inputTokens` exclude cache tokens, as Anthropic and Bedrock report them.
  * `totalCost` includes the cache read and cache creation (write) costs.
  */
final case class CostRecord(
  model: String,
  inputTokens: Long,
  outputTokens: Long,
  cacheReadTokens: Long,
  cacheCreationTokens: Long,
  inputCost: Double,
  outputCost: Double,
  cacheReadCost: Double,
  cacheCreationCost: Double,
  totalCost: Double,
  timestamp: Instant = Instant.now(),
  metadata: Map[String, Any] = Map.empty
)

/** Accumulates token usage and USD cost.
  *
  * Each request is priced when it is recorded, at the rates of the model that
  * served it, so one tracker can meter several models and prompt-cache tokens.
  *
  * @param model   the model that [[recordUsage]] prices its token counts at
  * @param pricing the price table; set rates for models it doesn't know with
  *   `pricing.setRates`
  */
class CostTracker(
  model: String = "gpt-4o",
  val pricing: PricingTable = PricingTable()
):
  private val totals = AtomicReference(CostTracker.Totals.Zero)

  /** Records a request of `inputTokens` + `outputTokens` priced at this
    * tracker's model. An unknown model is priced at the default rates.
    */
  def recordUsage(inputTokens: Int, outputTokens: Int): Unit =
    record(model, TokenUsage(inputTokens.toLong, outputTokens.toLong, inputTokens.toLong + outputTokens, 0L, 0L))
    ()

  /** Records one response's usage, cache reads and writes included, priced at
    * `model`'s rates. An unknown model is priced at the default rates with a
    * logged warning; `BudgetLimiter` applies its [[UnknownModelPolicy]] instead.
    */
  def record(model: String, usage: TokenUsage, metadata: Map[String, Any] = Map.empty): CostRecord =
    recordAt(model, usage, pricing.ratesOrDefault(model), metadata)

  /** Records `usage` priced at `rates`. */
  private[budget] def recordAt(
    model: String,
    usage: TokenUsage,
    rates: ModelRates,
    metadata: Map[String, Any] = Map.empty
  ): CostRecord =
    val c = rates.cost(usage)
    val cost = CostRecord(
      model = model,
      inputTokens = usage.promptTokens,
      outputTokens = usage.completionTokens,
      cacheReadTokens = usage.cacheReadTokens,
      cacheCreationTokens = usage.cacheCreationTokens,
      inputCost = c.input,
      outputCost = c.output,
      cacheReadCost = c.cacheRead,
      cacheCreationCost = c.cacheWrite,
      totalCost = c.total,
      metadata = metadata
    )
    totals.updateAndGet(_ + cost)
    cost

  def totalInputTokens: Long         = totals.get().inputTokens
  def totalOutputTokens: Long        = totals.get().outputTokens
  def totalCacheReadTokens: Long     = totals.get().cacheReadTokens
  def totalCacheCreationTokens: Long = totals.get().cacheCreationTokens
  def requestCount: Long             = totals.get().requests

  /** Total recorded cost in dollars, cache reads and writes included. */
  def totalCost: Double = totals.get().cost

  def reset(): Unit = totals.set(CostTracker.Totals.Zero)

  def summary(): Map[String, Any] =
    val t = totals.get()
    Map(
      "model"               -> model,
      "requests"            -> t.requests,
      "inputTokens"         -> t.inputTokens,
      "outputTokens"        -> t.outputTokens,
      "cacheReadTokens"     -> t.cacheReadTokens,
      "cacheCreationTokens" -> t.cacheCreationTokens,
      "estimatedCost"       -> t.cost
    )

object CostTracker:
  private final case class Totals(
    requests: Long,
    inputTokens: Long,
    outputTokens: Long,
    cacheReadTokens: Long,
    cacheCreationTokens: Long,
    cost: Double
  ):
    def +(r: CostRecord): Totals = Totals(
      requests + 1,
      inputTokens + r.inputTokens,
      outputTokens + r.outputTokens,
      cacheReadTokens + r.cacheReadTokens,
      cacheCreationTokens + r.cacheCreationTokens,
      cost + r.totalCost
    )

  private object Totals:
    val Zero: Totals = Totals(0L, 0L, 0L, 0L, 0L, 0.0)
