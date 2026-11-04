// 接话闸门图例 + 观察条：Reason / layer 文案与 strip 行映射（10-30-llm-reply-gate）。
import test from 'node:test';
import assert from 'node:assert/strict';

if (!globalThis.document) globalThis.document = { addEventListener() {} };

const {
  PARTICIPATION_LAYER_ORDER,
  PARTICIPATION_LAYER_LABELS,
  PARTICIPATION_REASON_ALIASES,
  resolveParticipationReasonId,
  participationLayerLabel,
  groupReasonsByLayer,
  decisionStripRow,
  normalizeParticipation,
  normalizeTalk,
  talkHelpLine,
  validateLlmPatch,
  llmPatch,
  llmPatchMatches,
  llmView,
} = await import('../src/js/notify-llm-view.js');

const CATALOG = [
  { reason: 'muted', reason_zh: '静音中', layer: 'hard' },
  { reason: 'auto_off', reason_zh: '自动接话关闭', layer: 'hard' },
  { reason: 'other_bot', reason_zh: '他机器人消息', layer: 'hard' },
  { reason: 'stop_phrase', reason_zh: '停止词', layer: 'hard' },
  { reason: 'wake_miss', reason_zh: '未命中唤醒', layer: 'wake' },
  { reason: 'sticker_streak', reason_zh: '连续表情跳过', layer: 'wake' },
  { reason: 'sampled_out', reason_zh: '本句未被抽中', layer: 'wake' },
  { reason: 'budget', reason_zh: '话量限制', layer: 'rate' },
  { reason: 'budget_soon', reason_zh: '过于频繁', layer: 'rate' },
  { reason: 'budget_hourly', reason_zh: '额度已用完', layer: 'rate' },
  { reason: 'judge_off', reason_zh: '判定未启用', layer: 'jev' },
  { reason: 'judge_short', reason_zh: '内容过短不判', layer: 'jev' },
  { reason: 'judge_soon', reason_zh: '判定过于频繁', layer: 'jev' },
  { reason: 'judge_hourly', reason_zh: '判定额度已用完', layer: 'jev' },
  { reason: 'judge_no', reason_zh: '判定不接', layer: 'jev' },
  { reason: 'judge_fail', reason_zh: '判定失败(静默)', layer: 'jev' },
  { reason: 'busy', reason_zh: '群内生成中', layer: 'reply' },
  { reason: 'sent', reason_zh: '已发送', layer: 'reply' },
  { reason: 'send_failed', reason_zh: '发送失败', layer: 'reply' },
];

test('layer ladder order is hard→wake→rate→jev→reply', () => {
  assert.deepEqual(PARTICIPATION_LAYER_ORDER, ['hard', 'wake', 'rate', 'jev', 'reply']);
  assert.deepEqual(
    PARTICIPATION_LAYER_ORDER.map(id => PARTICIPATION_LAYER_LABELS[id]),
    ['硬过滤', '唤醒', '限流', '快判', '发送'],
  );
  assert.equal(participationLayerLabel('rate'), '限流');
  assert.equal(participationLayerLabel('jev'), '快判');
});

test('legacy reason aliases resolve to current ids', () => {
  assert.equal(resolveParticipationReasonId('disabled'), 'auto_off');
  assert.equal(resolveParticipationReasonId('already_answered'), 'already_asked');
  assert.equal(resolveParticipationReasonId('judge_error'), 'judge_fail');
  assert.equal(resolveParticipationReasonId('burst'), 'budget');
  assert.equal(resolveParticipationReasonId('density'), 'budget');
  assert.equal(resolveParticipationReasonId('judged_burst'), 'budget');
  assert.equal(resolveParticipationReasonId('sticker'), 'sticker_streak');
  assert.equal(resolveParticipationReasonId('low_attention'), 'sampled_out');
  assert.equal(resolveParticipationReasonId('attention_low'), 'sampled_out');
  assert.equal(resolveParticipationReasonId('budget_hourly'), 'budget_hourly');
  assert.deepEqual(
    Object.keys(PARTICIPATION_REASON_ALIASES).sort(),
    ['already_answered', 'attention_low', 'burst', 'density', 'disabled', 'judge_error', 'judged_burst', 'low_attention', 'sticker'],
  );
});

test('groupReasonsByLayer keeps ladder columns and auto_off in 硬过滤', () => {
  const columns = groupReasonsByLayer(CATALOG);
  assert.deepEqual(columns.map(col => col.layer), PARTICIPATION_LAYER_ORDER);
  assert.deepEqual(columns.map(col => col.label), ['硬过滤', '唤醒', '限流', '快判', '发送']);
  const hard = columns[0].reasons.map(r => r.reason);
  assert.ok(hard.includes('auto_off'));
  assert.ok(hard.includes('muted'));
  assert.equal(columns[3].reasons.find(r => r.reason === 'judge_no')?.reason_zh, '判定不接');
  assert.equal(columns[2].reasons.find(r => r.reason === 'budget_soon')?.reason_zh, '过于频繁');
  assert.equal(columns[2].reasons.find(r => r.reason === 'budget_hourly')?.reason_zh, '额度已用完');
});

test('decisionStripRow maps pending / sent / dropped with reason_zh why', () => {
  const pending = decisionStripRow({
    local_id: 1,
    label: '甲',
    at: 1,
    trigger: 'judged',
    judged: true,
    outcome: 'pending',
    reason: null,
    reason_zh: null,
    layer: null,
  }, CATALOG);
  assert.equal(pending.pending, true);
  assert.equal(pending.sent, false);
  assert.equal(pending.send_label, '等待中');
  assert.equal(pending.why, '…');
  assert.equal(pending.judge_label, '判');

  const sent = decisionStripRow({
    local_id: 1,
    outcome: 'sent',
    reason: 'sent',
    reason_zh: '已发送',
    layer: 'reply',
    trigger: 'mention',
    judged: false,
  }, CATALOG);
  assert.equal(sent.sent, true);
  assert.equal(sent.send_label, '已发');
  assert.equal(sent.why, '已发送');
  assert.equal(sent.layer_label, '发送');

  const dropped = decisionStripRow({
    local_id: 2,
    outcome: 'density',
    reason: 'density',
    reason_zh: '回复密度已满',
    layer: 'rate',
    trigger: 'chance',
    judged: false,
  }, CATALOG);
  assert.equal(dropped.sent, false);
  assert.equal(dropped.send_label, '未发');
  assert.equal(dropped.why, '回复密度已满');
  assert.equal(dropped.layer, 'rate');
});

test('legacy drop id in decision normalizes via catalog', () => {
  const row = decisionStripRow({
    local_id: 3,
    outcome: 'disabled',
    reason: 'disabled',
    trigger: 'name',
  }, CATALOG);
  assert.equal(row.reason, 'auto_off');
  assert.equal(row.why, '自动接话关闭');
  assert.equal(row.layer, 'hard');
  assert.equal(row.send_label, '未发');
});

test('normalizeParticipation folds catalog + strip fields', () => {
  const view = normalizeParticipation({
    available: true,
    now: 10,
    groups: [],
    reasons: CATALOG,
    decisions: [
      {
        local_id: 9,
        label: '乙群',
        at: 5,
        trigger: 'name',
        judged: false,
        outcome: 'auto_off',
        outcome_label: '自动接话关闭',
        reason: 'auto_off',
        reason_zh: '自动接话关闭',
        layer: 'hard',
      },
      {
        local_id: 9,
        label: '乙群',
        at: 6,
        trigger: 'judged',
        judged: true,
        outcome: 'pending',
      },
    ],
  });
  assert.equal(view.reasons.length, CATALOG.length);
  assert.deepEqual(view.layers.map(c => c.layer), PARTICIPATION_LAYER_ORDER);
  assert.equal(view.decisions[0].why, '自动接话关闭');
  assert.equal(view.decisions[0].layer_label, '硬过滤');
  assert.equal(view.decisions[1].pending, true);
  assert.equal(view.decisions[1].why, '…');
});


test('continuous talk values and legacy preferences round-trip as numbers', () => {
  for (const [legacy, value] of [['quiet', 25], ['normal', 50], ['chatty', 100]]) {
    const view = llmView({ config: { llm: { talk: legacy } } });
    assert.equal(view.talk, value);
    const patch = llmPatch({ talk: view.talk });
    assert.equal(patch.talk, value);
    assert.equal(llmPatchMatches(patch, { ...patch, talk: value }), true);
  }
  for (let value = 0; value <= 100; value += 1) {
    assert.equal(normalizeTalk(value), value);
    assert.equal(llmPatch({ talk: value }).talk, value);
  }
  for (const value of [null, undefined, 'loud', {}]) assert.equal(normalizeTalk(value), 50);
  assert.equal(llmView({ config: { llm: {} } }).talk, 50);
  const patch = llmPatch({ talk: 25 });
  assert.equal(llmPatchMatches(patch, { ...patch, talk: 26 }), false);
  assert.match(talkHelpLine(0, true, true), /不主动插话.*仍由 Jev/);
  assert.match(talkHelpLine(0, true, false), /启用接话判定/);
  assert.match(talkHelpLine(50, false, true), /只回应 @ 和引用.*会保留/);
  for (const value of ['', -1, 101, 50.5]) assert.match(validateLlmPatch(llmPatch({ talk: value }))[0], /0–100/);
});

test('sampled-out decisions retain p separately from the judge probability', () => {
  const view = normalizeParticipation({ decisions: [{ local_id: 1, sampled_permille: 80, outcome: 'sampled_out' }] });
  assert.equal(view.decisions[0].sampled_permille, 80);
  assert.equal(view.decisions[0].probability, null);
  const approved = decisionStripRow({ sampled_permille: 600, probability: 850, judged: true, outcome: 'sent' });
  assert.equal(approved.sampled_permille, 600);
  assert.equal(approved.probability, 850);
  assert.equal(decisionStripRow({}).sampled_permille, null);
});
