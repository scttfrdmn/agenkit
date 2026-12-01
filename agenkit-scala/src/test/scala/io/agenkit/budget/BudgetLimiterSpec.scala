package io.agenkit.budget

import io.agenkit.adapters.TokenUsage
import io.agenkit.core.*
import io.agenkit.helpers.MockAgent
import org.scalatest.funsuite.AnyFunSuite
import org.scalatest.matchers.should.Matchers
import scala.concurrent.{Await, Future}
import scala.concurrent.duration.*
import scala.concurrent.ExecutionContext.Implicits.global

/** Unknown-model policy and model resolution in BudgetLimiter (#1131). */
class BudgetLimiterSpec extends AnyFunSuite with Matchers:

  private def await[T](f: Future[T]): T = Await.result(f, 10.seconds)

  private val llama = "meta.llama3-1-70b-instruct-v1:0"

  test("unknown model under the hard cap fails the call and records at the max known rates"):
    val agent   = UsageAgent(Some(llama), Map("prompt_tokens" -> 1_000_000, "completion_tokens" -> 0))
    val limiter = BudgetLimiter(agent, maxCostUsd = 100.0)

    val ex = await(limiter.process(Message.user("hi")).failed)
    ex shouldBe a[UnknownModelException]
    ex.asInstanceOf[UnknownModelException].model shouldBe llama
    // The highest known input rate ($15/M), not the $0.01/M default.
    limiter.currentCost shouldBe (15.00 +- 1e-9)

  private def recordedUnder(policy: UnknownModelPolicy): Double =
    val agent   = UsageAgent(Some("local-model"), Map("prompt_tokens" -> 1_000_000))
    val limiter = BudgetLimiter(agent, maxCostUsd = 100.0, unknownModelPolicy = policy)
    await(limiter.process(Message.user("hi")))
    limiter.currentCost

  test("default_price policy records at the default rates"):
    recordedUnder(UnknownModelPolicy.DefaultPrice) shouldBe (0.01 +- 1e-9)

  test("max_known_price policy records at the max known rates without failing"):
    recordedUnder(UnknownModelPolicy.MaxKnownPrice) shouldBe (15.00 +- 1e-9)

  test("pricing a model clears the unknown-model error"):
    val agent   = UsageAgent(Some("local-model"), Map("prompt_tokens" -> 1_000_000))
    val limiter = BudgetLimiter(agent, maxCostUsd = 100.0)
    limiter.pricing.setRates("local-model", ModelRates(0.0, 0.0)) // a free local model
    await(limiter.process(Message.user("hi"))).contentString shouldBe "ok"
    limiter.currentCost shouldBe 0.0

  test("UnknownModelPolicy.fromKey parses the three policies and rejects others"):
    UnknownModelPolicy.values.foreach(p => UnknownModelPolicy.fromKey(p.key) shouldBe p)
    an[IllegalArgumentException] should be thrownBy UnknownModelPolicy.fromKey("free")

  test("a response's model key overrides the configured model"):
    val agent   = UsageAgent(Some("claude-opus-4-6"), Map("input_tokens" -> 1_000_000))
    val limiter = BudgetLimiter(agent, maxCostUsd = 100.0, model = "gpt-4o-mini")
    await(limiter.process(Message.user("hi")))
    limiter.currentCost shouldBe (5.00 +- 1e-9)

  test("usage without a model key is priced at the configured model"):
    val agent   = UsageAgent(None, Map("input_tokens" -> 1_000_000))
    val limiter = BudgetLimiter(agent, maxCostUsd = 100.0, model = "claude-haiku-4-5")
    await(limiter.process(Message.user("hi")))
    limiter.currentCost shouldBe (1.00 +- 1e-9)

  test("a blank configured model with no model key is 'unknown'"):
    val agent   = UsageAgent(None, Map("input_tokens" -> 1_000_000))
    val limiter = BudgetLimiter(agent, maxCostUsd = 100.0, model = "")
    val ex      = await(limiter.process(Message.user("hi")).failed)
    ex.asInstanceOf[UnknownModelException].model shouldBe "unknown"

  test("a response with no usage falls back to the character estimate"):
    val limiter = BudgetLimiter(MockAgent(response = "x" * 400), maxCostUsd = 100.0, model = "claude-sonnet-5")
    await(limiter.process(Message.user("y" * 4000)))
    // 1000 estimated input tokens + 100 output at Sonnet 5's $2/$10 per M
    limiter.currentCost shouldBe (1000 * 2.00 / 1e6 + 100 * 10.00 / 1e6 +- 1e-12)
    limiter.costTracker.totalInputTokens shouldBe 1000L

  test("introspect reports the unknown-model policy"):
    val limiter = BudgetLimiter(MockAgent(), maxCostUsd = 1.0, unknownModelPolicy = UnknownModelPolicy.DefaultPrice)
    limiter.introspect().metadata("unknownModelPolicy") shouldBe "default_price"

  test("the cost record carries the cache breakdown"):
    val tracker = CostTracker()
    val cost = tracker.record(
      "global.anthropic.claude-opus-5-5",
      TokenUsage(1_000_000L, 0L, 1_000_000L, cacheReadTokens = 1_000_000L, cacheCreationTokens = 1_000_000L)
    )
    // Opus 5.5: $4 input, $0.20 cache read, $5 5m cache write
    cost.inputCost shouldBe (4.00 +- 1e-9)
    cost.cacheReadCost shouldBe (0.20 +- 1e-9)
    cost.cacheCreationCost shouldBe (5.00 +- 1e-9)
    cost.totalCost shouldBe (9.20 +- 1e-9)
    cost.cacheReadTokens shouldBe 1_000_000L
    cost.cacheCreationTokens shouldBe 1_000_000L
    tracker.totalCost shouldBe (9.20 +- 1e-9)
    tracker.totalCacheReadTokens shouldBe 1_000_000L
