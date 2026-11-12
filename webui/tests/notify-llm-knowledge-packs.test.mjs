import test from 'node:test';
import assert from 'node:assert/strict';

import { normalizePack, normalizePackFile, normalizePacks, packImportSummary, llmView } from '../src/js/notify-llm-view.js';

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
  assert.equal(packs[0].files[1].selectable, false);
  assert.equal(packs[0].files[1].skip_reason, '超过 512 KiB');
  assert.equal(packs[0].files[2].selectable, false);
});

test('normalizePackFile empty skip_reason + uploadable is selectable', () => {
  assert.equal(normalizePackFile({ path: 'a.md', uploadable: true, skip_reason: '' }).selectable, true);
  assert.equal(normalizePackFile({ path: 'a.md', uploadable: true, skip_reason: '  ' }).selectable, true);
  assert.equal(normalizePackFile({ path: 'a.md', uploadable: false, skip_reason: '' }).selectable, false);
  assert.equal(normalizePackFile({ path: 'a.md', uploadable: true, skip_reason: '坏扩展名' }).selectable, false);
});

test('llmView reads packs and real memory knobs while ignoring old writer metadata', () => {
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
  assert.equal(view.knowledge[0].source_pack, 'vspo');
  assert.equal(view.knowledge[0].pack_version, '1');
  assert.equal(view.knowledge[0].title, 'rel');
});

test('normalizePack accepts list_view shape from GET packs', () => {
  const pack = normalizePack(SAMPLE_PACK);
  assert.equal(pack.id, 'vspo-custom-knowledge');
  assert.equal(pack.uploadable_count, 2);
  assert.equal(pack.files.filter(f => f.selectable).length, 1);
});

test('knowledge import reports successful and skipped files', () => {
  assert.equal(packImportSummary({ imported: [{ ok: true }, { ok: true }, { ok: false }], skipped: [{}] }), '已导入 2 个，跳过 2 个。');
  assert.equal(packImportSummary({ imported: [], skipped: [] }), '没有可导入的文件。');
});
