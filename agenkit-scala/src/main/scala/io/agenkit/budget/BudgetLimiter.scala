package io.agenkit.budget

import io.agenkit.adapters.TokenUsage
import io.agenkit.core.*
import org.slf4j.LoggerFactory
import scala.concurrent.{ExecutionContext, Future}
import scala.util.{Failure, Success, Try}

/** How a budget prices a response from a model with no known price. */
enum UnknownModelPolicy(val key: String):
  /** Record the usage at the highest known rates, then fail the call with
    * [[UnknownModelException]]. The default for [[BudgetLimiter]], which is a
    * hard cap: it must not silently price a model at near zero.
    */
  case Error extends UnknownModelPolicy("error")

  /** Record the usage at the `"default"` rates and log a warning. */
  case DefaultPrice extends UnknownModelPolicy("default_price")

  /** Record the usage at the highest known rates and log a warning. */
  case MaxKnownPrice extends UnknownModelPolicy("max_known_price")

object UnknownModelPolicy:
  /** Parses `"error"`, `"default_price"` or `"max_known_price"`.
    *
    * @throws IllegalArgumentException for any other value
    */
  def fromKey(key: String): UnknownModelPolicy =
    values.find(_.key == key).getOrElse(
      throw IllegalArgumentException(
        s"unknown_model_policy must be 'error', 'default_price' or 'max_known_price', got: $key"
      )
    )

/** A call was rejected because the budget is already spent. */
class BudgetExceededException(message: String) extends RuntimeException(message)

/** A response came from a model with no known price under
  * [[UnknownModelPolicy.Error]].
  *
  * The call's usage has already been recorded at the highest known rates
  * ([[PricingTable.maxRates]]), so the budget stays conservative. Price the
  * model with `limiter.pricing.setRates(...)` to clear the error.
  */
class UnknownModelException(val model: String)
    extends RuntimeException(
      s"budget: no price for model '$model'; set one with pricing.setRates or choose another " +
        "UnknownModelPolicy (its usage was recorded at the highest known rates)"
    )

/** Rejects requests once the recorded cost reaches `maxCostUsd`.
  *
  * After each call the cost is recorded from the response's token usage, read
  * with [[io.agenkit.adapters.TokenUsage.fromMessage]] (both the
  * `prompt_tokens`/`completion_tokens` and `input_tokens`/`output_tokens`
  * conventions, plus prompt-cache reads and writes), and priced at the rates of
  * the response's `model` metadata key. When the response carries no usage, the
  * tokens are estimated with `estimateTokens` as before.
  *
  * A free response ([[ModelPricing.isFree]]: its `gen_ai_system` metadata is
  * `ollama` or `ollama_chat`, or its model is a LiteLLM `ollama/` ID) records
  * its tokens at $0 and never fails with [[UnknownModelException]] (#1148), unless `pricing`
  * has explicit rates for its model: explicit rates come first, then the free
  * rule, then the built-in table.
  *
  * @param model              the model to price at when the response has no
  *   `model` key; blank means `"unknown"`
  * @param estimateTokens     token estimate for a request or response, used
  *   only when the response reports no usage
  * @param unknownModelPolicy how to price a model with no known price; see
  *   [[UnknownModelPolicy]]
  * @param pricing            the price table; set rates for models it doesn't
  *   know with `pricing.setRates`
  */
class BudgetLimiter(
  inner: Agent,
  maxCostUsd: Double,
  model: String = "gpt-4o",
  estimateTokens: Message => Int = m => m.contentString.length / 4,
  unknownModelPolicy: UnknownModelPolicy = UnknownModelPolicy.Error,
  val pricing: PricingTable = PricingTable()
) extends Agent:
  private val logger  = LoggerFactory.getLogger(classOf[BudgetLimiter])
  private val tracker = CostTracker(model, pricing)

  def name: String               = s"budget-limiter(${inner.name})"
  def capabilities: List[String] = inner.capabilities :+ "budget-control"
  def costTracker: CostTracker   = tracker
  def currentCost: Double        = tracker.totalCost
  def isOverBudget: Boolean      = tracker.totalCost >= maxCostUsd

  def process(message: Message)(using ExecutionContext): Future[Message] =
    if isOverBudget then
      Future.failed(
        BudgetExceededException(s"Budget exceeded: ${tracker.totalCost} >= $maxCostUsd USD")
      )
    else inner.process(message).flatMap(response => Future.fromTry(recordCost(message, response)))

  /** Records the response's cost. Fails with [[UnknownModelException]], after
    * recording, when the model has no known price under
    * [[UnknownModelPolicy.Error]].
    */
  private def recordCost(request: Message, response: Message): Try[Message] =
    val modelId = response.metadata.get("model") match
      case Some(m: String) if m.trim.nonEmpty => m
      case _                                  => if model.trim.nonEmpty then model else "unknown"

    val usage = TokenUsage.fromMessage(response).getOrElse {
      val in  = estimateTokens(request).toLong
      val out = estimateTokens(response).toLong
      TokenUsage(in, out, in + out, 0L, 0L)
    }

    // Explicit rates, then $0 for a free response (#1148), then the built-in table.
    val system = response.metadata.get(ModelPricing.GenAiSystemMetadataKey).collect { case s: String => s }

    pricing.responseRates(modelId, system) match
      case Some(rates) =>
        tracker.recordAt(modelId, usage, rates)
        Success(response)
      case None =>
        val rates = unknownModelPolicy match
          case UnknownModelPolicy.DefaultPrice                             => pricing.defaultRates
          case UnknownModelPolicy.Error | UnknownModelPolicy.MaxKnownPrice => pricing.maxRates
        tracker.recordAt(modelId, usage, rates)
        if unknownModelPolicy == UnknownModelPolicy.Error then Failure(UnknownModelException(modelId))
        else
          logger.warn(s"Unknown model '$modelId', recorded cost with ${unknownModelPolicy.key} pricing")
          Success(response)

  def introspect(): IntrospectionResult =
    IntrospectionResult(
      name = name,
      metadata = Map(
        "maxCost"            -> maxCostUsd,
        "currentCost"        -> currentCost,
        "overBudget"         -> isOverBudget,
        "unknownModelPolicy" -> unknownModelPolicy.key
      ),
      capabilities = capabilities,
      processedMessages = tracker.requestCount
    )
