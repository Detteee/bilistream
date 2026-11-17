import test from 'node:test';
import assert from 'node:assert/strict';

import { LLM_MEMORY_DEFAULTS, normalizeMemoryKnobs, memoryKnobsMatches, memoryKnobsPatch, llmPatch, llmPatchMatches } from '../src/js/notify-llm-view.js';

test('memory knobs defaults and clamp', () => {
  const knobs = normalizeMemoryKnobs(null);
  assert.equal(knobs.short_turns, 6);
  assert.equal(knobs.short_chars, 4096);
  assert.equal(knobs.idle_secs, 1800);
  assert.equal(knobs.room_lines, 16);
  assert.equal(knobs.room_chars, 2400);
  assert.equal(knobs.window_summary, undefined);
  assert.equal(knobs.extract, undefined);
  assert.deepEqual(LLM_MEMORY_DEFAULTS.short_turns, 6);

  const clamped = normalizeMemoryKnobs({
    short_turns: 99,
    short_chars: 10,
    idle_secs: 1,
    importance_default: 9,
    fresh_half_days: 0,
    episodes_per_group: 999,
    episodes_total: 0,
    window_summary: { enabled: true, summary_provider_id: '  provider-too-long-name  ', timeout_secs: 99 },
    extract: { enabled: true, every_k: 1, max_facts: 99 },
  });
  assert.equal(clamped.short_turns, 24);
  assert.equal(clamped.short_chars, 512);
  assert.equal(clamped.idle_secs, 60);
  assert.equal(clamped.window_summary, undefined);
  assert.equal(clamped.extract, undefined);
});

test('llmPatch includes memory only when provided; matches sanitized saved', () => {
  const without = llmPatch({ enabled: true, switches: {}, model: '', pins: [], aliases: [] });
  assert.equal(without.memory, undefined);

  const withMem = llmPatch({
    enabled: true,
    switches: {},
    model: '',
    pins: [],
    aliases: [],
    memory: {
      short_turns: '10',
      short_chars: '1024',
      idle_secs: '600',
      importance_default: '4',
      fresh_half_days: '7',
      episodes_per_group: '25',
      episodes_total: '120',
      window_summary_enabled: true,
      summary_provider_id: 'cheap',
      extract_enabled: false,
    },
  });
  assert.equal(withMem.memory.short_turns, 10);

  assert.equal(
    llmPatchMatches(withMem, {
      enabled: true,
      comment_live: false,
      comment_grace_secs: 30,
      episodic: true,
      members: true,
      auto: false,
      direct: true,
      knowledge: true,
      stickers: true,
      model: '',
      pins: [],
      aliases: [],
      memory: withMem.memory,
    }),
    true,
  );
  assert.equal(memoryKnobsMatches(withMem.memory, { ...withMem.memory, short_turns: 11 }), false);
  assert.deepEqual(
    memoryKnobsPatch({ short_turns: 4 }, { short_chars: 2048 }).short_chars,
    2048,
  );
});

test('automatic episode controls are absent from settings and outgoing context patch', async () => {
  const {readFile}=await import('node:fs/promises');
  const html=await readFile(new URL('../src/index.html',import.meta.url),'utf8');
  assert.doesNotMatch(html,/id="notify-(?:llm-memory-(?:importance|fresh-half-days|episodes-per-group|episodes-total)|bili-episodic)"/);
  const patch=llmPatch({memory:{short_turns:6,episodes_total:200,importance_default:5}});
  assert.equal('episodic' in patch,false);assert.equal('episodes_total' in patch.memory,false);assert.equal('importance_default' in patch.memory,false);
});
