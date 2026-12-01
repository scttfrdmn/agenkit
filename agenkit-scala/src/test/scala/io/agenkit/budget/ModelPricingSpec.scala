package io.agenkit.budget

import io.agenkit.adapters.TokenUsage
import org.scalatest.funsuite.AnyFunSuite
import org.scalatest.matchers.should.Matchers

/** Price table, model-ID normalization and cache/long-context pricing (#1131). */
class ModelPricingSpec extends AnyFunSuite with Matchers:

  private def usage(prompt: Long = 0L, completion: Long = 0L, cacheRead: Long = 0L, cacheWrite: Long = 0L) =
    TokenUsage(prompt, completion, prompt + completion, cacheRead, cacheWrite)

  test("normalizeModelId"):
    val cases = Map(
      "claude-sonnet-5"                            -> "claude-sonnet-5",
      "us.anthropic.claude-sonnet-5"               -> "claude-sonnet-5",
      "eu.anthropic.claude-opus-5-5"               -> "claude-opus-5-5",
      "apac.anthropic.claude-haiku-4-5"            -> "claude-haiku-4-5",
      "global.anthropic.claude-sonnet-5-5"         -> "claude-sonnet-5-5",
      "anthropic.claude-sonnet-4-5-20250929-v1:0"  -> "claude-sonnet-4-5",
      "us.anthropic.claude-opus-4-1-20250805-v1:0" -> "claude-opus-4-1",
      "claude-sonnet-4-20250514"                   -> "claude-sonnet-4",
      "claude-opus-4-5@20251101"                   -> "claude-opus-4-5",
      "arn:aws:bedrock:us-east-1:123456789012:inference-profile/global.anthropic.claude-opus-5-5" ->
        "claude-opus-5-5",
      "meta.llama3-1-70b-instruct-v1:0" -> "meta.llama3-1-70b-instruct",
      "gpt-4o"                          -> "gpt-4o",
      "gpt-4o-2024-08-06"               -> "gpt-4o",
      "o3-2025-04-16"                   -> "o3"
    )
    cases.foreach((in, want) => withClue(in)(ModelPricing.normalizeModelId(in) shouldBe want))

  test("rates resolve Bedrock, global and ARN IDs to the base model"):
    val table = PricingTable()
    Seq(
      "claude-sonnet-5",
      "us.anthropic.claude-sonnet-5",
      "global.anthropic.claude-sonnet-5",
      "arn:aws:bedrock:us-west-2:1:inference-profile/us.anthropic.claude-sonnet-5"
    ).foreach { id =>
      val r = table.rates(id)
      withClue(id)(r.map(r => (r.input, r.output)) shouldBe Some((2.00, 10.00)))
    }

  test("'default' and unpriced models are not known"):
    val table = PricingTable()
    table.rates("default") shouldBe None
    table.rates("meta.llama3-1-70b-instruct-v1:0") shouldBe None
    table.models should not contain "default"

  test("setRates for an exact ID beats the normalized match"):
    val table = PricingTable()
    table.setRates("us.anthropic.claude-sonnet-5", ModelRates(2.20, 11.00))
    table.rates("us.anthropic.claude-sonnet-5").map(_.input) shouldBe Some(2.20)
    table.rates("claude-sonnet-5").map(_.input) shouldBe Some(2.00)

  test("setRates on one table does not change another"):
    val a = PricingTable()
    a.setRates("local-model", ModelRates(0.0, 0.0))
    PricingTable().rates("local-model") shouldBe None

  test("cache tokens are priced at the model's cache rates"):
    val c = PricingTable().rates("claude-sonnet-5").get.cost(usage(1_000_000L, 1_000_000L, 1_000_000L, 1_000_000L))
    // Sonnet 5: $2 input, $10 output, $0.20 cache read, $2.50 5m cache write
    c.input shouldBe (2.00 +- 1e-9)
    c.output shouldBe (10.00 +- 1e-9)
    c.cacheRead shouldBe (0.20 +- 1e-9)
    c.cacheWrite shouldBe (2.50 +- 1e-9)

  test("Opus 5.5 via a global Bedrock ID: input + cache read + cache write"):
    val c = PricingTable().cost(
      "global.anthropic.claude-opus-5-5",
      usage(prompt = 1_000_000L, cacheRead = 1_000_000L, cacheWrite = 1_000_000L)
    )
    c.total shouldBe (4.00 + 0.20 + 5.00 +- 1e-9)

  test("unset cache rates are derived from the input rate"):
    val c = ModelRates(10.00, 20.00).cost(usage(cacheRead = 1_000_000L, cacheWrite = 1_000_000L))
    c.cacheRead shouldBe (1.00 +- 1e-9)
    c.cacheWrite shouldBe (12.50 +- 1e-9)

  test("Haiku 5.5 switches to long-context rates above a 100,000-token prompt"):
    val r = PricingTable().rates("claude-haiku-5-5").get

    val short = r.cost(usage(prompt = 100_000L, completion = 1_000_000L))
    short.output shouldBe (0.50 +- 1e-9) // exactly 100,000: standard tier

    // Cache tokens count toward prompt length: 60k input + 50k cache read > 100k
    val long = r.cost(usage(prompt = 60_000L, completion = 1_000_000L, cacheRead = 50_000L))
    long.output shouldBe (2.50 +- 1e-9)
    long.input shouldBe (60_000 * 0.50 / 1e6 +- 1e-12)
    long.cacheRead shouldBe (50_000 * 0.05 / 1e6 +- 1e-12)

  test("maxRates covers cache and long-context rates"):
    val m = PricingTable().maxRates
    // Opus 4/4.1: $15 input, $75 output, $18.75 cache write, $1.50 cache read
    m.input shouldBe 15.00
    m.output shouldBe 75.00
    m.cacheWriteRate shouldBe 18.75
    m.cacheReadRate shouldBe 1.50

  test("current Claude list prices"):
    val table = PricingTable()
    table.rates("claude-opus-4-6").map(r => (r.input, r.output)) shouldBe Some((5.00, 25.00))
    table.rates("claude-haiku-4-5").map(r => (r.input, r.output)) shouldBe Some((1.00, 5.00))
    ModelPricing.get("claude-opus-4-6") shouldBe Some(ModelPricing(0.005, 0.025))
    ModelPricing.get("claude-haiku-4-5") shouldBe Some(ModelPricing(0.001, 0.005))

  test("estimateCost resolves normalized IDs"):
    ModelPricing.estimateCost("us.anthropic.claude-opus-5-5", 0, 1_000_000) shouldBe (20.00 +- 1e-9)
