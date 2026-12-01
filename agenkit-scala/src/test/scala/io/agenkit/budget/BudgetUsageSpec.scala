package io.agenkit.budget

import com.sun.net.httpserver.{HttpExchange, HttpServer}
import io.agenkit.adapters.{AnthropicAdapter, OpenAiAdapter}
import io.agenkit.core.*
import io.agenkit.patterns.TaskAgent
import org.scalatest.funsuite.AnyFunSuite
import org.scalatest.matchers.should.Matchers
import java.net.InetSocketAddress
import scala.concurrent.{Await, ExecutionContext, Future}
import scala.concurrent.duration.*
import scala.concurrent.ExecutionContext.Implicits.global

/** Returns a fixed `model` and `usage`, the metadata an LLM adapter puts on its response. */
class UsageAgent(model: Option[String], usage: Any) extends Agent:
  def name: String               = "usage-agent"
  def capabilities: List[String] = Nil
  def process(message: Message)(using ExecutionContext): Future[Message] =
    Future.successful(
      Message.of("assistant", "ok").copy(metadata = model.map("model" -> _).toMap + ("usage" -> usage))
    )
  def introspect(): IntrospectionResult =
    IntrospectionResult(name = name, metadata = Map.empty, capabilities = capabilities, processedMessages = 0L)

/** Records real adapter usage through BudgetLimiter (#1131). Before the fix the
  * limiter ignored usage and estimated characters / 4 at its configured model,
  * so every case below recorded a fraction of a cent and the $0.50 cap never
  * fired.
  */
class BudgetUsageSpec extends AnyFunSuite with Matchers:

  private val M = 1_000_000L

  private def await[T](f: Future[T]): T = Await.result(f, 10.seconds)

  /** Serves `responseJson` at `path` on an ephemeral local port. */
  private def withStub(path: String, responseJson: String)(body: String => Unit): Unit =
    val server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0)
    server.createContext(
      path,
      (ex: HttpExchange) =>
        ex.getRequestBody.readAllBytes()
        val bytes = responseJson.getBytes("UTF-8")
        ex.sendResponseHeaders(200, bytes.length.toLong)
        ex.getResponseBody.write(bytes)
        ex.getResponseBody.close()
    )
    server.start()
    try body(s"http://127.0.0.1:${server.getAddress.getPort}")
    finally server.stop(0)

  private def recordedBy(agent: Agent): Double =
    val limiter = BudgetLimiter(agent, maxCostUsd = 1000.0)
    await(limiter.process(Message.user("hi")))
    limiter.currentCost

  test("AnthropicAdapter response (input/output_tokens + cache, Long) records its real cost"):
    val resp =
      s"""{"content":[{"type":"text","text":"ok"}],
         |"usage":{"input_tokens":$M,"output_tokens":$M,
         |"cache_read_input_tokens":$M,"cache_creation_input_tokens":$M}}""".stripMargin
    withStub("/v1/messages", resp): baseUrl =>
      val llm = AnthropicAdapter(apiKey = "k", model = "claude-sonnet-5", baseUrl = baseUrl)
      // Sonnet 5: $2 input, $10 output, $0.20 cache read, $2.50 5m cache write
      recordedBy(TaskAgent("t", llm)) shouldBe (2.00 + 10.00 + 0.20 + 2.50 +- 1e-9)

  test("OpenAiAdapter response (prompt/completion_tokens, Long) records its real cost"):
    val resp =
      s"""{"choices":[{"message":{"role":"assistant","content":"ok"}}],
         |"usage":{"prompt_tokens":$M,"completion_tokens":$M,"total_tokens":${2 * M}}}""".stripMargin
    withStub("/chat/completions", resp): baseUrl =>
      val llm = OpenAiAdapter(apiKey = "k", model = "gpt-4o", baseUrl = baseUrl)
      recordedBy(TaskAgent("t", llm)) shouldBe (5.00 + 15.00 +- 1e-9)

  test("Anthropic metadata shape with a Bedrock inference-profile ID"):
    val usage = Map[String, Any]("input_tokens" -> M, "output_tokens" -> M, "total_tokens" -> 2 * M)
    recordedBy(UsageAgent(Some("us.anthropic.claude-sonnet-5"), usage)) shouldBe (12.00 +- 1e-9)

  test("prompt/completion_tokens as Int with cache counts"):
    val usage = Map[String, Any](
      "prompt_tokens" -> 1_000_000, "completion_tokens" -> 1_000_000,
      "cache_read_tokens" -> 1_000_000, "cache_creation_tokens" -> 1_000_000
    )
    val recorded = recordedBy(UsageAgent(Some("us.anthropic.claude-sonnet-5"), usage))
    recorded shouldBe (2.00 + 10.00 + 0.20 + 2.50 +- 1e-9)

  test("remote agent metadata after a JSON round-trip (Double values)"):
    val usage = Map[String, Any]("prompt_tokens" -> 1e6, "completion_tokens" -> 1e6)
    recordedBy(UsageAgent(Some("global.anthropic.claude-sonnet-5"), usage)) shouldBe (12.00 +- 1e-9)

  test("raw ujson usage object"):
    val usage = ujson.read(s"""{"input_tokens":$M,"output_tokens":$M}""")
    recordedBy(UsageAgent(Some("claude-sonnet-5"), usage)) shouldBe (12.00 +- 1e-9)

  test("OpenAI usage under a dated served ID is priced as the base model, no UnknownModelException"):
    val usage = Map[String, Any]("prompt_tokens" -> M, "completion_tokens" -> M, "total_tokens" -> 2 * M)
    // recordedBy uses the default hard-cap policy (Error), so an unknown model would fail the call
    recordedBy(UsageAgent(Some("gpt-4o-2024-08-06"), usage)) shouldBe (5.00 + 15.00 +- 1e-9)

  test("#1131 reproduction: a $0.50 hard cap fails the call after $12.00 is spent"):
    val usage   = Map[String, Any]("input_tokens" -> M, "output_tokens" -> M)
    val limiter = BudgetLimiter(UsageAgent(Some("claude-sonnet-5"), usage), maxCostUsd = 0.50)

    await(limiter.process(Message.user("1")))
    limiter.currentCost shouldBe (12.00 +- 1e-9)

    val ex = await(limiter.process(Message.user("2")).failed)
    ex shouldBe a[BudgetExceededException]
    ex.getMessage should include("Budget exceeded")
