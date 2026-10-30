// 本地知识包导入 + 记忆 knobs（10-30-llm-pack-memory）。
import test from 'node:test';
import assert from 'node:assert/strict';

if (!globalThis.document) globalThis.document = { addEventListener() {} };

const {
  LLM_MEMORY_DEFAULTS,
  LLM_MEMORY_LAYER_LABELS,
  LLM_MEMORY_LAYER_ORDER,
  LLM_PACKS_IMPORT_PATH,
  defaultPackSelection,
  knowledgeProvenanceLabel,
  llmPatch,
  llmPatchMatches,
  llmView,
  memoryKnobsMatches,
  memoryKnobsPatch,
  memoryLayerLabelsSafe,
  memoryLayersLegend,
  normalizeKnowledgeDoc,
  normalizeMemoryKnobs,
  normalizePack,
  normalizePackFile,
  normalizePacks,
  packFileSelectable,
  packImportPayload,
  packImportSummary,
} = await import('../src/js/notify-llm-view.js');

const SAMPLE_PACK = {
  id: 'vspo-custom-knowledge',
  title: 'VSPO',
  version: '2026-10-30',
  description: 'relations',
  tags: ['vspo'],
  suggested_scope: 'all_assistant_groups',
  attribution: 'wiki',
  file_count: 3,
  uploadable_count: 2,
  files: [
    {
      path: 'vspo-relationships.md',
      title: 'vspo-relationships',
      bytes: 54921,
      uploadable: true,
      priority: 2,
      suggested_scope: 'all_assistant_groups',
      skip_reason: '',
    },
    {
      path: 'big.md',
      title: 'big',
      bytes: 600000,
      uploadable: true,
      priority: 1,
      skip_reason: '超过 512 KiB',
    },
    {
      path: 'sources.jsonl',
      title: 'sources',
      bytes: 10,
      uploadable: false,
      priority: 0,
      skip_reason: '非 uploadable',
    },
  ],
};

test('normalizePacks sorts files by priority and greys skip_reason', () => {
  const { packs, errors } = normalizePacks({ packs: [SAMPLE_PACK], errors: 1 });
  assert.equal(errors, 1);
  assert.equal(packs.length, 1);
  assert.equal(packs[0].files[0].path, 'vspo-relationships.md');
  assert.equal(packs[0].files[0].selectable, true);
  assert.equal(packFileSelectable(packs[0].files[1]), false);
  assert.equal(packs[0].files[1].skip_reason, '超过 512 KiB');
  assert.equal(packs[0].files[2].selectable, false);
  assert.deepEqual(defaultPackSelection(packs[0]), ['vspo-relationships.md']);
});

test('normalizePackFile empty skip_reason + uploadable is selectable', () => {
  assert.equal(normalizePackFile({ path: 'a.md', uploadable: true, skip_reason: '' }).selectable, true);
  assert.equal(normalizePackFile({ path: 'a.md', uploadable: true, skip_reason: '  ' }).selectable, true);
  assert.equal(normalizePackFile({ path: 'a.md', uploadable: false, skip_reason: '' }).selectable, false);
  assert.equal(normalizePackFile({ path: 'a.md', uploadable: true, skip_reason: '坏扩展名' }).selectable, false);
});

test('packImportPayload and summary', () => {
  assert.equal(LLM_PACKS_IMPORT_PATH, '/api/notify/llm/packs/import');
  assert.deepEqual(
    packImportPayload('vspo', ['a.md', ' b.md ', ''], '1,2'),
    { pack_id: 'vspo', paths: ['a.md', 'b.md'], scope: '1,2' },
  );
  assert.equal(
    packImportSummary({ imported: [{ ok: true }, { ok: true }], skipped: [{ ok: false }] }),
    '已导入 2 个，跳过 1 个。',
  );
  assert.equal(packImportSummary({ imported: [], skipped: [] }), '没有可导入的文件。');
});

test('knowledge provenance never title-prefixes; shows 包:id / version', () => {
  const doc = normalizeKnowledgeDoc({
    id: 'd1',
    title: 'vspo-relationships',
    filename: 'vspo-relationships.md',
    source_pack: 'vspo-custom-knowledge',
    source_path: 'vspo-relationships.md',
    pack_version: '2026-10-30',
    scope: { all_assistant_groups: true },
  });
  assert.equal(doc.title, 'vspo-relationships');
  assert.equal(doc.source_pack, 'vspo-custom-knowledge');
  assert.equal(knowledgeProvenanceLabel(doc), '包:vspo-custom-knowledge / 2026-10-30');
  assert.equal(knowledgeProvenanceLabel({ source_pack: 'x' }), '包:x');
  assert.equal(knowledgeProvenanceLabel({}), '');
});

test('memory knobs defaults and clamp', () => {
  const knobs = normalizeMemoryKnobs(null);
  assert.equal(knobs.short_turns, 6);
  assert.equal(knobs.short_chars, 4096);
  assert.equal(knobs.idle_secs, 1800);
  assert.equal(knobs.importance_default, 3);
  assert.equal(knobs.fresh_half_days, 14);
  assert.equal(knobs.episodes_per_group, 40);
  assert.equal(knobs.episodes_total, 200);
  assert.equal(knobs.window_summary.enabled, false);
  assert.equal(knobs.window_summary.summary_provider_id, '');
  assert.equal(knobs.extract.enabled, false);
  assert.equal(knobs.extract.every_k, 10);
  assert.equal(knobs.extract.max_facts, 3);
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
  assert.equal(clamped.window_summary.enabled, true);
  assert.equal(clamped.window_summary.summary_provider_id.length, 16);
  assert.equal(clamped.window_summary.timeout_secs, 30);
  assert.equal(clamped.extract.every_k, 3);
  assert.equal(clamped.extract.max_facts, 8);
});

test('memory layer labels never call RoomLog the short ring', () => {
  assert.deepEqual(LLM_MEMORY_LAYER_ORDER, ['short_ring', 'episode', 'profile']);
  assert.match(LLM_MEMORY_LAYER_LABELS.short_ring, /Memory ring/);
  assert.doesNotMatch(LLM_MEMORY_LAYER_LABELS.short_ring, /RoomLog/);
  const safe = memoryLayerLabelsSafe({
    short_ring: '短轮次（RoomLog）',
    episode: 'Episode',
    profile: 'Profile',
    note: 'bad',
  });
  assert.match(safe.short_ring, /Memory ring|短对话环/);
  assert.doesNotMatch(safe.short_ring, /RoomLog/);
  const ok = memoryLayersLegend({
    short_ring: '短轮 Memory ring',
    episode: 'Episode',
    profile: 'Profile',
    note: '社交 RoomLog 不是短轮次',
  });
  assert.equal(ok.short_ring, '短轮 Memory ring');
  assert.match(ok.note, /RoomLog 不是短轮次/);
});

test('llmView reads packs + memory_knobs + memory_layers', () => {
  const view = llmView({
    revision: 3,
    config: { llm: { enabled: true, memory: { short_turns: 8 } } },
    llm: {
      packs: { packs: [SAMPLE_PACK], errors: 0 },
      memory_knobs: { short_turns: 8, short_chars: 2048, idle_secs: 900, window_summary: { enabled: false }, extract: { enabled: false } },
      memory_layers: {
        short_ring: '短轮 Memory ring',
        episode: 'Episode',
        profile: 'Profile',
        note: '社交 RoomLog 不是短轮次，窗口摘要只接线 Memory ring',
      },
      knowledge: [{
        id: 'd1',
        title: 'rel',
        filename: 'rel.md',
        source_pack: 'vspo',
        pack_version: '1',
        scope: { all_assistant_groups: true },
      }],
      memory: [],
    },
    groups: [],
  });
  assert.equal(view.packs.length, 1);
  assert.equal(view.packsErrors, 0);
  assert.equal(view.memoryKnobs.short_turns, 8);
  assert.equal(view.memoryKnobs.short_chars, 2048);
  assert.match(view.memoryLayers.short_ring, /Memory ring/);
  assert.doesNotMatch(view.memoryLayers.short_ring, /^RoomLog$/i);
  assert.equal(view.knowledge[0].source_pack, 'vspo');
  assert.equal(knowledgeProvenanceLabel(view.knowledge[0]), '包:vspo / 1');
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
  assert.equal(withMem.memory.window_summary.enabled, true);
  assert.equal(withMem.memory.window_summary.summary_provider_id, 'cheap');
  assert.equal(withMem.memory.extract.enabled, false);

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

test('normalizePack accepts list_view shape from GET packs', () => {
  const pack = normalizePack(SAMPLE_PACK);
  assert.equal(pack.id, 'vspo-custom-knowledge');
  assert.equal(pack.uploadable_count, 2);
  assert.equal(pack.files.filter(f => f.selectable).length, 1);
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

test('记忆层 HTML exposes importance/decay and episode caps', async () => {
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
  assert.match(html, /半衰期/);
});
