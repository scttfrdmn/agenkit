package io.agenkit.budget

import com.sun.net.httpserver.{HttpExchange, HttpServer}
import io.agenkit.adapters.{AnthropicAdapter, LlmClient, OpenAiAdapter, TokenUsage}
import io.agenkit.core.*
import io.agenkit.patterns.TaskAgent
import org.scalatest.funsuite.AnyFunSuite
import org.scalatest.matchers.should.Matchers
import java.net.InetSocketAddress
import scala.concurrent.{Await, ExecutionContext, Future}
import scala.concurrent.duration.*
import scala.concurrent.ExecutionContext.Implicits.global

/** Returns a response carrying fixed metadata, as an LLM adapter would. */
private class MetadataAgent(metadata: Map[String, Any]) extends Agent:
  def name: String               = "metadata-agent"
  def capabilities: List[String] = Nil
  def process(message: Message)(using ExecutionContext): Future[Message] =
    Future.successful(Message.of("assistant", "ok").copy(metadata = metadata))
  def introspect(): IntrospectionResult =
    IntrospectionResult(name = name, metadata = Map.empty, capabilities = capabilities, processedMessages = 0L)

/** Every adapter's default model is priced (#1149), and local inference is free
  * (#1148). Since #1131 a hard cap fails an unpriced model with
  * [[UnknownModelException]], so an unpriced default, or any Ollama model,
  * failed every call.
  */
class FreeSystemsSpec extends AnyFunSuite with Matchers:

  private val M = 1_000_000L

  private def await[T](f: Future[T]): T = Await.result(f, 10.seconds)

  private val usage = Map[String, Any]("prompt_tokens" -> M, "completion_tokens" -> M)

  /** Serves `bodyFor(requested model)` at `path` on an ephemeral local port and
    * passes the base URL and a thunk for the requested model to `body`.
    */
  private def withModelEcho(path: String, bodyFor: String => String)(body: (String, () => String) => Unit): Unit =
    val server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0)
    @volatile var requested = ""
    server.createContext(
      path,
      (ex: HttpExchange) =>
        requested = ujson.read(new String(ex.getRequestBody.readAllBytes(), "UTF-8"))("model").str
        val bytes = bodyFor(requested).getBytes("UTF-8")
        ex.sendResponseHeaders(200, bytes.length.toLong)
        ex.getResponseBody.write(bytes)
        ex.getResponseBody.close()
    )
    server.start()
    try body(s"http://127.0.0.1:${server.getAddress.getPort}", () => requested)
    finally server.stop(0)

  private def anthropicBody(model: String): String =
    s"""{"model":"$model","content":[{"type":"text","text":"ok"}],
       |"usage":{"input_tokens":$M,"output_tokens":$M}}""".stripMargin

  private def openAiBody(model: String): String =
    s"""{"model":"$model","choices":[{"message":{"role":"assistant","content":"ok"}}],
       |"usage":{"prompt_tokens":$M,"completion_tokens":$M,"total_tokens":${2 * M}}}""".stripMargin

  /** Every Scala LLM adapter, built with its default model. */
  private val defaultAdapters: List[(String, String, String => String, String => LlmClient, String)] = List(
    ("AnthropicAdapter", "/v1/messages", anthropicBody, url => AnthropicAdapter(apiKey = "k", baseUrl = url), "claude-sonnet-5-5"),
    ("OpenAiAdapter", "/chat/completions", openAiBody, url => OpenAiAdapter(apiKey = "k", baseUrl = url), "gpt-6-luna")
  )

  for (adapter, path, bodyFor, create, expected) <- defaultAdapters do
    test(s"$adapter's default model is priced under a hard cap"):
      withModelEcho(path, bodyFor): (baseUrl, requested) =>
        val limiter = BudgetLimiter(
          TaskAgent("t", create(baseUrl)),
          maxCostUsd = 1000.0,
          model = "",
          unknownModelPolicy = UnknownModelPolicy.Error
        )
        await(limiter.process(Message.user("hi"))).contentString shouldBe "ok"
        requested() shouldBe expected
        PricingTable().rates(requested()) shouldBe defined
        limiter.currentCost should be > 0.0

  test("the new price rows: gpt-6-luna and gemini-3.6-flash"):
    val table = PricingTable()
    table.rates("gpt-6-luna").map(r => (r.input, r.output, r.cacheReadRate)) shouldBe Some((0.10, 0.50, 0.01))
    // Google's rates from 2027-01-01, the higher of its two published prices.
    table.rates("gemini-3.6-flash").map(r => (r.input, r.output, r.cacheReadRate)) shouldBe Some((1.50, 7.50, 0.15))

  private val freeResponses: List[(String, Map[String, Any])] = List(
    "Ollama default model with gen_ai_system=ollama" ->
      Map("model" -> "llama2", "gen_ai_system" -> "ollama", "usage" -> usage),
    "system matched ignoring case" ->
      Map("model" -> "llama3.3", "gen_ai_system" -> "Ollama", "usage" -> usage),
    "gen_ai_system=ollama_chat with a bare model ID" ->
      Map("model" -> "llama2", "gen_ai_system" -> "ollama_chat", "usage" -> usage),
    "LiteLLM ollama/ model ID, no system" -> Map("model" -> "ollama/llama2", "usage" -> usage),
    "LiteLLM ollama_chat/ model ID, no system" -> Map("model" -> "ollama_chat/llama2", "usage" -> usage)
  )

  for (shape, metadata) <- freeResponses do
    test(s"free under a hard cap: $shape records $$0 and does not fail"):
      val limiter = BudgetLimiter(MetadataAgent(metadata), maxCostUsd = 0.01, unknownModelPolicy = UnknownModelPolicy.Error)

      // Twice: any charge on the first call would exhaust the $0.01 budget before the second.
      await(limiter.process(Message.user("1")))
      await(limiter.process(Message.user("2")))

      limiter.currentCost shouldBe 0.0
      limiter.costTracker.totalInputTokens shouldBe 2 * M
      limiter.costTracker.totalOutputTokens shouldBe 2 * M

  test("a free model ID costs $0 outside the limiter too"):
    ModelPricing.estimateCost("ollama/llama2", 1_000_000, 1_000_000) shouldBe 0.0
    CostTracker("ollama_chat/llama2").record("ollama_chat/llama2", TokenUsage(M, M, 2 * M, 0L, 0L)).totalCost shouldBe 0.0

  // Precedence: explicit rates, then the free rule, then the built-in table.
  private val metered = ModelRates(1.00, 2.00) // e.g. a metered GPU host

  test("a free system priced with setRates is charged those rates"):
    val agent   = MetadataAgent(Map("model" -> "llama2", "gen_ai_system" -> "ollama", "usage" -> usage))
    val limiter = BudgetLimiter(agent, maxCostUsd = 1000.0, unknownModelPolicy = UnknownModelPolicy.Error)
    limiter.pricing.setRates("llama2", metered)

    await(limiter.process(Message.user("hi")))

    limiter.currentCost shouldBe (3.00 +- 1e-9)

  test("an ollama/ model in a custom pricing table is charged those rates"):
    val pricing = PricingTable(ModelPricing.defaultRates + ("ollama/llama2" -> metered))
    val agent   = MetadataAgent(Map("model" -> "ollama/llama2", "usage" -> usage))
    val limiter = BudgetLimiter(agent, maxCostUsd = 1000.0, unknownModelPolicy = UnknownModelPolicy.Error, pricing = pricing)

    await(limiter.process(Message.user("hi")))

    limiter.currentCost shouldBe (3.00 +- 1e-9)
    pricing.estimateCost("ollama/llama2", M, M) shouldBe (3.00 +- 1e-9)

  test("isFree matches the system or a LiteLLM prefix, ignoring case"):
    ModelPricing.isFree("llama2", Some("ollama")) shouldBe true
    ModelPricing.isFree("llama2", Some(" OLLAMA ")) shouldBe true
    ModelPricing.isFree("llama2", Some("ollama_chat")) shouldBe true
    ModelPricing.isFree("ollama/llama2") shouldBe true
    ModelPricing.isFree("OLLAMA_CHAT/llama2") shouldBe true
    ModelPricing.isFree("llama2", Some("openai")) shouldBe false
    ModelPricing.isFree("llama2") shouldBe false
    ModelPricing.isFree("my-ollama/llama2") shouldBe false
    ModelPricing.isFree(null) shouldBe false

  private val cloudResponses: List[(String, Map[String, Any])] = List(
    // gemini-2.0-flash shut down 2026-06-01 and is not in the table.
    "unknown cloud model" -> Map("model" -> "gemini-2.0-flash", "usage" -> usage),
    "local model ID served by a cloud system" ->
      Map("model" -> "llama2", "gen_ai_system" -> "openai", "usage" -> usage),
    "local model ID with no system" -> Map("model" -> "llama2", "usage" -> usage)
  )

  for (shape, metadata) <- cloudResponses do
    test(s"negative control under a hard cap: $shape still fails"):
      val limiter = BudgetLimiter(MetadataAgent(metadata), maxCostUsd = 1000.0, unknownModelPolicy = UnknownModelPolicy.Error)
      await(limiter.process(Message.user("hi")).failed) shouldBe a[UnknownModelException]
      limiter.currentCost should be > 0.0
