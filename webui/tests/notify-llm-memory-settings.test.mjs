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
  assert.equal(knobs.importance_default, 3);
  assert.equal(knobs.fresh_half_days, 14);
  assert.equal(knobs.episodes_per_group, 40);
  assert.equal(knobs.episodes_total, 200);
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
  assert.equal(clamped.importance_default, 5);
  assert.equal(clamped.fresh_half_days, 1);
  assert.equal(clamped.episodes_per_group, 200);
  assert.equal(clamped.episodes_total, 1);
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
  assert.equal(withMem.memory.importance_default, 4);
  assert.equal(withMem.memory.fresh_half_days, 7);
  assert.equal(withMem.memory.episodes_per_group, 25);
  assert.equal(withMem.memory.episodes_total, 120);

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

test('episode importance/decay fields are sent in memory patch (not fallback-only)', () => {
  // Simulates readMemoryKnobsForm() output: every episode field present from DOM.
  const form = {
    short_turns: '6',
    short_chars: '4096',
    idle_secs: '1800',
    importance_default: '2',
    fresh_half_days: '21',
    episodes_per_group: '30',
    episodes_total: '150',
    window_summary: { enabled: false, summary_provider_id: '' },
    extract: { enabled: false, every_k: '10', max_facts: '3' },
  };
  // Fallback has different episode values — patch must prefer form.
  const fallback = normalizeMemoryKnobs({
    importance_default: 5,
    fresh_half_days: 3,
    episodes_per_group: 40,
    episodes_total: 200,
  });
  const patch = llmPatch({
    enabled: true,
    switches: {},
    model: '',
    pins: [],
    aliases: [],
    memory: form,
    memoryFallback: fallback,
  });
  assert.equal(patch.memory.importance_default, 2);
  assert.equal(patch.memory.fresh_half_days, 21);
  assert.equal(patch.memory.episodes_per_group, 30);
  assert.equal(patch.memory.episodes_total, 150);
  assert.notEqual(patch.memory.importance_default, fallback.importance_default);
});

test('memory HTML exposes importance/decay and episode caps', async () => {
  const { readFile } = await import('node:fs/promises');
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  for (const id of [
    'notify-llm-memory-importance',
    'notify-llm-memory-fresh-half-days',
    'notify-llm-memory-episodes-per-group',
    'notify-llm-memory-episodes-total',
  ]) {
    assert.match(html, new RegExp(`id="${id}"`));
  }
  assert.match(html, /默认重要度/);
  assert.match(html, /新鲜度减半/);
});
