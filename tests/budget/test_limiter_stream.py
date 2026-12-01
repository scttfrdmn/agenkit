"""
BudgetLimiter enforces stream() and process_with(), not only process() (#1150).

Before the fix the limiter replaced only ``agent.process``. A streamed call or a
``process_with`` call went straight to the inner agent: no budget check and no
cost recorded, so a hard cap had no effect on a streaming consumer.
"""

from collections.abc import AsyncIterator
from contextlib import aclosing
from typing import Any

import pytest

from agenkit.budget import BudgetExceededError, BudgetLimiter, CostTracker
from agenkit.interfaces import Agent, CallOptions, Message

MODEL = "claude-sonnet-5"  # $2/M input, $10/M output
USAGE = {"input_tokens": 1_000_000, "output_tokens": 1_000_000}  # $12.00


def _msg() -> Message:
    return Message(role="user", content="hi")


def _reply(usage: dict[str, Any] | None = None) -> Message:
    metadata: dict[str, Any] = {"model": MODEL}
    if usage is not None:
        metadata["usage"] = usage
    return Message(role="agent", content="ok", metadata=metadata)


class StreamingAgent(Agent):
    """Streams three chunks, with usage on the last or cumulative usage on every one."""

    def __init__(self, usage_on_every_chunk: bool = False, fail_at: int | None = None):
        self.usage_on_every_chunk = usage_on_every_chunk
        self.fail_at = fail_at
        self.chunks_produced = 0

    @property
    def name(self) -> str:
        return "streaming-agent"

    async def process(self, message: Message) -> Message:
        return _reply(USAGE)

    async def stream(self, message: Message) -> AsyncIterator[Message]:
        for i in range(3):
            if i == self.fail_at:
                raise RuntimeError("stream broke")
            self.chunks_produced += 1
            # Cumulative, as providers report it: the final chunk holds the total.
            usage = {k: v * (i + 1) // 3 for k, v in USAGE.items()}
            yield _reply(usage if i == 2 or self.usage_on_every_chunk else None)


class OptionsAgent(Agent):
    """process() delegates to process_with(), as ConversationalAgent does."""

    def __init__(self) -> None:
        self.calls = 0

    @property
    def name(self) -> str:
        return "options-agent"

    async def process(self, message: Message) -> Message:
        return await self.process_with(message, CallOptions())

    async def process_with(self, message: Message, options: CallOptions) -> Message:
        self.calls += 1
        return _reply(USAGE)


class PlainAgent(Agent):
    """Inherits Agent's default process_with(), which delegates to process()."""

    @property
    def name(self) -> str:
        return "plain-agent"

    async def process(self, message: Message) -> Message:
        return _reply(USAGE)


class ProcessInStreamAgent(Agent):
    """stream() yields the result of its own process(), re-entering the limiter."""

    @property
    def name(self) -> str:
        return "process-in-stream-agent"

    async def process(self, message: Message) -> Message:
        return _reply(USAGE)

    async def stream(self, message: Message) -> AsyncIterator[Message]:
        yield await self.process(message)


@pytest.mark.asyncio
async def test_stream_over_cap_is_rejected_before_any_chunk():
    tracker = CostTracker()
    inner = StreamingAgent()
    agent = BudgetLimiter(tracker, global_budget=1.00, action="error")(inner)
    await agent.process(_msg())  # $12, over the $1 cap

    received = []
    with pytest.raises(BudgetExceededError):
        async for chunk in agent.stream(_msg()):
            received.append(chunk)

    assert received == []
    assert inner.chunks_produced == 0


@pytest.mark.asyncio
@pytest.mark.parametrize("usage_on_every_chunk", [False, True], ids=["final-chunk", "every-chunk"])
async def test_stream_records_usage_once(usage_on_every_chunk):
    tracker = CostTracker()
    agent = BudgetLimiter(tracker, global_budget=100, action="error")(
        StreamingAgent(usage_on_every_chunk=usage_on_every_chunk)
    )

    chunks = [chunk async for chunk in agent.stream(_msg())]

    assert len(chunks) == 3
    [cost] = tracker.storage.costs
    assert cost.input_tokens == 1_000_000
    assert cost.total_cost == pytest.approx(12.00)


@pytest.mark.asyncio
async def test_streamed_cost_counts_toward_the_cap():
    tracker = CostTracker()
    agent = BudgetLimiter(tracker, global_budget=1.00, action="error")(StreamingAgent())

    [_ async for _ in agent.stream(_msg())]

    with pytest.raises(BudgetExceededError):
        [_ async for _ in agent.stream(_msg())]
    with pytest.raises(BudgetExceededError):
        await agent.process(_msg())


@pytest.mark.asyncio
async def test_stream_failing_midway_records_usage_seen():
    tracker = CostTracker()
    agent = BudgetLimiter(tracker, global_budget=100, action="error")(
        StreamingAgent(usage_on_every_chunk=True, fail_at=2)
    )

    with pytest.raises(RuntimeError, match="stream broke"):
        [_ async for _ in agent.stream(_msg())]

    [cost] = tracker.storage.costs
    assert cost.input_tokens == 666_666  # the second chunk's cumulative usage


@pytest.mark.asyncio
async def test_abandoned_stream_records_usage_seen():
    tracker = CostTracker()
    agent = BudgetLimiter(tracker, global_budget=100, action="error")(
        StreamingAgent(usage_on_every_chunk=True)
    )

    async with aclosing(agent.stream(_msg())) as stream:
        async for _ in stream:
            break

    [cost] = tracker.storage.costs
    assert cost.input_tokens == 333_333


@pytest.mark.asyncio
async def test_stream_that_calls_process_records_once():
    tracker = CostTracker()
    agent = BudgetLimiter(tracker, global_budget=100, action="error")(ProcessInStreamAgent())

    [_ async for _ in agent.stream(_msg())]

    assert len(tracker.storage.costs) == 1


@pytest.mark.asyncio
async def test_caller_calls_between_chunks_are_enforced():
    """The re-entry mark is not left set across a yield, where the caller's code runs."""
    tracker = CostTracker()
    agent = BudgetLimiter(tracker, global_budget=100, action="error")(StreamingAgent())

    async for _ in agent.stream(_msg()):
        await agent.process(_msg())

    assert len(tracker.storage.costs) == 4  # three process() calls and one stream


@pytest.mark.asyncio
async def test_process_with_over_cap_is_rejected():
    tracker = CostTracker()
    inner = OptionsAgent()
    agent = BudgetLimiter(tracker, global_budget=1.00, action="error")(inner)

    await agent.process_with(_msg(), CallOptions(temperature=0.5))
    assert await tracker.get_global_cost() == pytest.approx(12.00)

    with pytest.raises(BudgetExceededError):
        await agent.process_with(_msg(), CallOptions(temperature=0.5))
    assert inner.calls == 1


@pytest.mark.asyncio
@pytest.mark.parametrize("agent_cls", [OptionsAgent, PlainAgent])
async def test_process_and_process_with_each_record_once(agent_cls):
    """process() -> process_with(), or the reverse, must not double-count."""
    tracker = CostTracker()
    agent = BudgetLimiter(tracker, global_budget=100, action="error")(agent_cls())

    await agent.process(_msg())
    await agent.process_with(_msg(), CallOptions())

    assert len(tracker.storage.costs) == 2
    assert await tracker.get_global_cost() == pytest.approx(24.00)
