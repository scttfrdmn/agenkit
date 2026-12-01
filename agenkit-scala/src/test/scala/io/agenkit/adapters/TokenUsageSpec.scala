package io.agenkit.adapters

import io.agenkit.core.Message
import org.scalatest.funsuite.AnyFunSuite
import org.scalatest.matchers.should.Matchers

class TokenUsageSpec extends AnyFunSuite with Matchers:

  private def msgWith(usage: Map[String, Any]): Message =
    Message.of("assistant", "hi").copy(metadata = Map("usage" -> usage))

  test("None when no usage metadata"):
    TokenUsage.fromMessage(Message.of("assistant", "hi")) shouldBe None

  test("prompt/completion convention"):
    val u = TokenUsage.fromMessage(
      msgWith(Map("prompt_tokens" -> 10, "completion_tokens" -> 5, "total_tokens" -> 15))
    )
    u shouldBe defined
    u.get.promptTokens shouldBe 10
    u.get.completionTokens shouldBe 5
    u.get.totalTokens shouldBe 15

  test("anthropic input/output convention derives total"):
    val u = TokenUsage.fromMessage(msgWith(Map("input_tokens" -> 30, "output_tokens" -> 7)))
    u shouldBe defined
    u.get.promptTokens shouldBe 30
    u.get.completionTokens shouldBe 7
    u.get.totalTokens shouldBe 37

  test("normalized cache keys"):
    val u = TokenUsage.fromMessage(msgWith(Map(
      "prompt_tokens" -> 1000, "completion_tokens" -> 50, "total_tokens" -> 1050,
      "cache_read_tokens" -> 900, "cache_creation_tokens" -> 100
    )))
    u shouldBe defined
    u.get.cacheReadTokens shouldBe 900
    u.get.cacheCreationTokens shouldBe 100

  test("raw provider cache aliases"):
    val u = TokenUsage.fromMessage(msgWith(Map(
      "input_tokens" -> 20, "output_tokens" -> 4,
      "cache_read_input_tokens" -> 15, "cache_creation_input_tokens" -> 5
    )))
    u shouldBe Some(TokenUsage(20, 4, 24, 15, 5))

  test("ignores non-numeric values"):
    val u = TokenUsage.fromMessage(msgWith(Map("prompt_tokens" -> "x", "completion_tokens" -> 5)))
    u shouldBe defined
    u.get.promptTokens shouldBe 0
    u.get.completionTokens shouldBe 5

  test("any numeric value type: Long, Double, BigInt, BigDecimal, boxed Java, ujson.Num"):
    val u = TokenUsage.fromMessage(msgWith(Map(
      "prompt_tokens" -> 10L, "completion_tokens" -> 5.0,
      "cache_read_tokens" -> BigInt(3), "cache_creation_tokens" -> BigDecimal(2),
      "total_tokens" -> java.lang.Integer.valueOf(15)
    )))
    u shouldBe Some(TokenUsage(10, 5, 15, 3, 2))
    TokenUsage.fromMessage(msgWith(Map("input_tokens" -> ujson.Num(7)))).map(_.promptTokens) shouldBe Some(7)

  test("cache_write_tokens alias"):
    TokenUsage.fromMessage(msgWith(Map("cache_write_tokens" -> 4))).map(_.cacheCreationTokens) shouldBe Some(4)

  test("usage as a mutable map, a java.util.Map or a raw ujson object"):
    val mutable = collection.mutable.Map[String, Any]("input_tokens" -> 3, "output_tokens" -> 1)
    val javaMap = java.util.HashMap[String, Any]()
    javaMap.put("prompt_tokens", 3)
    javaMap.put("completion_tokens", 1)
    val json = ujson.read("""{"input_tokens":3,"output_tokens":1}""")
    Seq[Any](mutable, javaMap, json).foreach { usage =>
      val m = Message.of("assistant", "hi").copy(metadata = Map("usage" -> usage))
      withClue(usage.getClass.getName)(TokenUsage.fromMessage(m) shouldBe Some(TokenUsage(3, 1, 4, 0, 0)))
    }

  test("None when usage is not a map"):
    val m = Message.of("assistant", "hi").copy(metadata = Map("usage" -> 42))
    TokenUsage.fromMessage(m) shouldBe None
