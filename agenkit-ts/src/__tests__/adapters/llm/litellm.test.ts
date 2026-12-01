/**
 * Tests for LiteLLM adapter, focused on CallOptions.seed/stop wiring (#818).
 *
 * Full LiteLLM adapter coverage lives in integration/manual tests; this file
 * targets the specific defect #818 was filed about: seed and stop being
 * accepted by CallOptions and never reaching the provider request.
 */

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { METADATA_KEY_GEN_AI_SYSTEM } from '../../../core/interfaces';
import { LiteLLMAdapter } from '../../../adapters/litellm';
import { getSimpleTestMessage } from './fixtures';

describe('LiteLLM Adapter: CallOptions wiring (#818)', () => {
  let adapter: LiteLLMAdapter;
  let fetchSpy: ReturnType<typeof vi.spyOn>;

  beforeEach(() => {
    adapter = new LiteLLMAdapter({ model: 'gpt-4' });

    fetchSpy = vi.spyOn(globalThis, 'fetch').mockResolvedValue({
      ok: true,
      json: async () => ({
        id: 'test-id',
        object: 'chat.completion',
        created: Date.now(),
        model: 'gpt-4',
        choices: [{ index: 0, message: { role: 'assistant', content: 'hi' }, finish_reason: 'stop' }],
        usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 },
      }),
    } as any);
  });

  afterEach(() => {
    fetchSpy.mockRestore();
  });

  it('forwards seed and stop via processWith', async () => {
    const message = getSimpleTestMessage();

    await adapter.processWith(message, { seed: 918273645, stop: ['END', 'STOP'] });

    const body = JSON.parse(fetchSpy.mock.calls[0][1]!.body as string);
    expect(body.seed).toBe(918273645);
    expect(body.stop).toEqual(['END', 'STOP']);
  });
});

describe('LiteLLM Adapter: gen_ai_system route prefix (#1148)', () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  // Same rule as Python and Go: the "<provider>/" prefix, else "litellm".
  // The proxy may report a bare response.model, so the prefix comes from the
  // configured model.
  it.each([
    ['ollama/llama2', 'ollama'],
    ['ollama_chat/llama3.3', 'ollama_chat'],
    ['bedrock/us.anthropic.claude-sonnet-5-5', 'bedrock'],
    ['gpt-6-luna', 'litellm'],
  ])('%s is reported as gen_ai_system %s', async (model, system) => {
    const body = {
      id: 'test-id',
      model: 'served-model',
      choices: [{ index: 0, message: { role: 'assistant', content: 'hi' }, finish_reason: 'stop' }],
      usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 },
    };
    vi.spyOn(globalThis, 'fetch').mockImplementation(
      async () => ({ ok: true, json: async () => body }) as Response,
    );
    const adapter = new LiteLLMAdapter({ model });

    const processed = await adapter.process(getSimpleTestMessage());
    const completed = await adapter.complete([getSimpleTestMessage()]);

    expect(processed.metadata?.[METADATA_KEY_GEN_AI_SYSTEM]).toBe(system);
    expect(completed.metadata?.[METADATA_KEY_GEN_AI_SYSTEM]).toBe(system);
  });
});
