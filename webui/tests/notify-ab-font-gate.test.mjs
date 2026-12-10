import test from 'node:test';
import assert from 'node:assert/strict';

if (!globalThis.document) globalThis.document = { addEventListener() {} };

import {
  installStateLabel,
  libraryFromCard,
  mergeLibraryIntoCard,
} from '../src/js/notify-font-model.js';
import {
  GATE_PROCESS_STAGES,
  gateNodeState,
  gateNodeDetail,
  gateLiveCopy,
  gateElapsedSeconds,
  formatGateElapsed,
  pickGateDecision,
} from '../src/js/notify-llm-gate-process.js';

const { decisionStripRow, normalizeParticipation } = await import('../src/js/notify-llm-view.js');

test('U-A install_state Owner copy', () => {
  assert.equal(installStateLabel('installed'), '已安装');
  assert.equal(installStateLabel('missing'), '文件缺失 · 可按原链接重装');
  assert.equal(installStateLabel('installing'), '安装中…');
  assert.equal(installStateLabel('failed'), '安装失败');
  assert.equal(installStateLabel('not_installed'), '未安装');
});

test('libraryFromCard requires the current format and reads its entries', () => {
  assert.equal(libraryFromCard({fonts:[]}),null);
  const lib = libraryFromCard({
    version: 2,
    revision: 3,
    available: true,
    active: ['a'],
    entries: [{
      id: 'a',
      label: '圆体（直播）',
      install_state: 'installed',
      active: true,
      source_hint: 'example.com',
      source: { kind: 'download', urls: ['https://example.com/a.ttf'] },
    }],
    templates: [{ id: 'wenkai', label: 'LXGW', size: 1, urls: [], expected_sha256: '' }],
    installing: [],
    emoji: { id: 'openmoji', label: 'OpenMoji', active: false, installed: true },
  });
  assert.equal(lib.entries.length, 1);
  assert.equal(lib.entries[0].label, '圆体（直播）');
  assert.equal(lib.templates[0].id, 'wenkai');
  assert.equal(lib.revision, 3);
});

test('mergeLibraryIntoCard keeps fullwidth labels without a second font list', () => {
  const next = mergeLibraryIntoCard({}, {
    version: 2,
    revision: 1,
    available: true,
    emoji_available: true,
    managed: true,
    active: [],
    installed_bytes: 0,
    entries: [{ id: 'x', label: '名（括）', install_state: 'not_installed', active: false, source_hint: 'host' }],
    templates: [],
    installing: [],
    emoji: { id: 'openmoji', label: 'OpenMoji', active: false, installed: false },
  });
  assert.equal(Object.hasOwn(next,'fonts'), false);
  assert.equal(next.entries[0].label, '名（括）');
});

test('U-B1 five stage titles locked', () => {
  assert.deepEqual(GATE_PROCESS_STAGES.map(s => s.title), [
    '消息检查', '接话条件', '调用检查', 'Jev判断', '回复与发送',
  ]);
});

test('U-B7 missing stage → 处理中; no fabricated path', () => {
  const copy = gateLiveCopy({ outcome: 'pending' });
  assert.equal(copy.title, '处理中');
  assert.equal(gateElapsedSeconds({}), null);
  assert.equal(formatGateElapsed(null), '');
});

test('elapsed only after real stage_started_at', () => {
  assert.equal(gateElapsedSeconds({ stage_started_at: 100 }, 130), 30);
  assert.equal(formatGateElapsed(65), '1 分 5 秒');
  assert.equal(gateElapsedSeconds({ stage: 'jev' }, 10), null);
});

test('node states: bypass / active / stop / done', () => {
  assert.equal(gateNodeState({ status: 'skipped' }, 'judging', 'pending'), 'bypass');
  assert.equal(gateNodeState({ status: 'active' }, 'judging', 'pending'), 'active');
  assert.equal(gateNodeState({ status: 'passed' }, 'terminal', 'sent'), 'done');
  assert.equal(gateNodeState({ status: 'failed' }, 'terminal', 'quiet'), 'stop');
  assert.equal(gateNodeDetail('jev', 'active', 'judging'), '正在读空气…');
  assert.equal(gateNodeDetail('wake', 'bypass', 'generating'), '免判');
});

test('pickGateDecision prefers pending for group', () => {
  const rows = [
    { local_id: 1, at: 10, outcome: 'sent', pending: false },
    { local_id: 1, at: 11, outcome: 'pending', pending: true },
    { local_id: 2, at: 12, outcome: 'pending', pending: true },
  ];
  assert.equal(pickGateDecision(rows, 1).at, 11);
  assert.equal(pickGateDecision(rows, 2).local_id, 2);
});

test('normalizeParticipation preserves process fields', () => {
  const view = normalizeParticipation({
    available: true,
    now: 100,
    groups: [{ local_id: 7, label: '测' }],
    decisions: [{
      local_id: 7,
      label: '测',
      at: 90,
      outcome: 'pending',
      trigger: 'judged',
      judged: true,
      trace_id: 't01',
      revision: 4,
      stage: 'jev',
      activity: 'judging',
      path: [
        { stage: 'hard', status: 'passed' },
        { stage: 'wake', status: 'passed' },
        { stage: 'rate', status: 'passed' },
        { stage: 'jev', status: 'active' },
        { stage: 'reply', status: 'pending' },
      ],
      stage_started_at: 88,
      updated_at: 90,
    }],
    reasons: [],
  });
  const row = view.decisions[0];
  assert.equal(row.trace_id, 't01');
  assert.equal(row.revision, 4);
  assert.equal(row.stage, 'jev');
  assert.equal(row.activity, 'judging');
  assert.equal(row.path.length, 5);
  assert.equal(row.stage_started_at, 88);
});

test('decisionStripRow keeps process fields through strip mapping', () => {
  const strip = decisionStripRow({
    local_id: 1,
    outcome: 'pending',
    stage: 'reply',
    activity: 'generating',
    trace_id: 't9',
    revision: 2,
    path: [{ stage: 'reply', status: 'active' }],
    stage_started_at: 1,
  });
  assert.equal(strip.stage, 'reply');
  assert.equal(strip.activity, 'generating');
  assert.equal(strip.trace_id, 't9');
});

test('live copy distinguishes judging / generating / sending', () => {
  assert.equal(gateLiveCopy({ stage: 'jev', activity: 'judging' }).title, '正在判断要不要接话');
  assert.equal(gateLiveCopy({ stage: 'reply', activity: 'generating' }).title, '正在生成回复');
  assert.equal(gateLiveCopy({ stage: 'reply', activity: 'sending' }).title, '正在发送回复');
  assert.equal(gateLiveCopy({ stage: 'reply', activity: 'terminal', outcome: 'sent', sent: true }).title, '这一句已经发出');
});
