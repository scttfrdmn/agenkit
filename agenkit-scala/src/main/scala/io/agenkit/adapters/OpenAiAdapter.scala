package io.agenkit.adapters

import io.agenkit.core.Message
import scala.concurrent.{ExecutionContext, Future}

/** OpenAI Chat Completions adapter.
  *
  * Calls `POST {baseUrl}/chat/completions` with bearer auth and maps the first
  * choice's message back into an agenkit [[Message]]. Works against OpenAI and
  * any OpenAI-compatible endpoint (vLLM, llama.cpp, SGLang, …) via `baseUrl`.
  *
  * The response's metadata carries `model` (the configured model ID) and, when
  * the API reports it, `usage` (read it with [[TokenUsage.fromMessage]]).
  */
class OpenAiAdapter(
  apiKey: String,
  model: String = "gpt-6-luna",
  baseUrl: String = "https://api.openai.com/v1"
) extends LlmClient:

  def complete(messages: List[Message])(using ExecutionContext): Future[Message] =
    val payload = ujson.Obj(
      "model" -> model,
      "messages" -> ujson.Arr.from(
        messages.map(m => ujson.Obj("role" -> m.role, "content" -> m.contentString))
      )
    )

    HttpLlm
      .postJson(
        s"$baseUrl/chat/completions",
        ujson.write(payload),
        Map("authorization" -> s"Bearer $apiKey")
      )
      .map { body =>
        val json = ujson.read(body)
        val choices = json("choices").arr
        if choices.isEmpty then throw new RuntimeException("OpenAI response contained no choices")
        val content = choices(0)("message")("content").str

        // Surface token usage so metering layers can read it via
        // TokenUsage.fromMessage; `model` is the configured ID, which budget
        // layers price by. OpenAI's prompt_tokens include cached tokens, so no
        // separate cache count is reported: they are priced at the input rate,
        // which can overstate but never understate the cost.
        val usageMeta = json.obj.get("usage").collect { case u: ujson.Obj =>
          def count(key: String): Option[Long] = u.value.get(key).map(_.num.toLong)
          val prompt     = count("prompt_tokens").getOrElse(0L)
          val completion = count("completion_tokens").getOrElse(0L)
          Map[String, Any](
            "prompt_tokens"     -> prompt,
            "completion_tokens" -> completion,
            "total_tokens"      -> count("total_tokens").getOrElse(prompt + completion)
          )
        }
        val metadata = Map[String, Any]("model" -> model) ++ usageMeta.map("usage" -> _)
        Message.of("assistant", content).copy(metadata = metadata)
      }
