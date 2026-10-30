// 接话出站后快判：catalog / decline=judge_no+post_bot_next / legend footnote / armed strip layer.
import test from 'node:test';
import assert from 'node:assert/strict';

if (!globalThis.document) globalThis.document = { addEventListener() {} };

const {
  PARTICIPATION_LAYER_ORDER,
  PARTICIPATION_POST_BOT_CATALOG,
  PARTICIPATION_POST_BOT_FOOTNOTE,
  POST_BOT_JUDGE_SECS_DEFAULT,
  clampPostBotJudgeSecs,
  groupReasonsByLayer,
  decisionStripRow,
  normalizeParticipation,
  llmView,
} = await import('../src/js/notify-llm-view.js');

test('post-bot client catalog: armed/expired wake, jev jev; no post_bot_decline', () => {
  assert.deepEqual(
    PARTICIPATION_POST_BOT_CATALOG.map(r => [r.reason, r.reason_zh, r.layer]),
    [
      ['post_bot_armed', '出站后待判', 'wake'],
      ['post_bot_jev', '出站后快判', 'jev'],
      ['post_bot_expired', '出站待判已过期', 'wake'],
    ],
  );
  assert.equal(
    PARTICIPATION_POST_BOT_CATALOG.some(r => r.reason === 'post_bot_decline'),
    false,
  );
  const columns = groupReasonsByLayer(PARTICIPATION_POST_BOT_CATALOG);
  assert.deepEqual(columns.map(c => c.layer), PARTICIPATION_LAYER_ORDER);
  const wake = columns.find(c => c.layer === 'wake').reasons.map(r => r.reason);
  const jev = columns.find(c => c.layer === 'jev').reasons.map(r => r.reason);
  assert.deepEqual(wake.sort(), ['post_bot_armed', 'post_bot_expired']);
  assert.deepEqual(jev, ['post_bot_jev']);
});

test('post_bot_armed strip layer is wake via client fallback', () => {
  const row = decisionStripRow({
    local_id: 1,
    outcome: 'post_bot_armed',
    reason: 'post_bot_armed',
    trigger: 'chance',
    judged: false,
  }, []);
  assert.equal(row.reason, 'post_bot_armed');
  assert.equal(row.why, '出站后待判');
  assert.equal(row.layer, 'wake');
  assert.equal(row.layer_label, '唤醒');
  assert.equal(row.post_bot_next, false);
});

test('post_bot_jev and post_bot_expired map from catalog', () => {
  const jev = decisionStripRow({
    local_id: 2,
    outcome: 'pending',
    reason: 'post_bot_jev',
    reason_zh: '出站后快判',
    layer: 'jev',
    trigger: 'judged',
    judged: true,
    post_bot_next: true,
  }, PARTICIPATION_POST_BOT_CATALOG);
  assert.equal(jev.reason, 'post_bot_jev');
  assert.equal(jev.layer, 'jev');
  assert.equal(jev.post_bot_next, true);
  assert.equal(jev.why, '出站后快判');

  const expired = decisionStripRow({
    local_id: 2,
    reason: 'post_bot_expired',
    trigger: 'chance',
  }, []);
  assert.equal(expired.why, '出站待判已过期');
  assert.equal(expired.layer, 'wake');
});

test('decline is judge_no + post_bot_next (no new reason id)', () => {
  const decline = decisionStripRow({
    local_id: 3,
    outcome: 'judge_no',
    reason: 'judge_no',
    reason_zh: '判定不接',
    layer: 'jev',
    trigger: 'judged',
    judged: true,
    post_bot_next: true,
  }, [
    { reason: 'judge_no', reason_zh: '判定不接', layer: 'jev' },
  ]);
  assert.equal(decline.reason, 'judge_no');
  assert.notEqual(decline.reason, 'post_bot_decline');
  assert.equal(decline.post_bot_next, true);
  assert.equal(decline.layer, 'jev');
  assert.equal(decline.why, '判定不接');
  assert.equal(decline.send_label, '未发');

  const ordinary = decisionStripRow({
    local_id: 3,
    reason: 'judge_no',
    reason_zh: '判定不接',
    layer: 'jev',
    judged: true,
    post_bot_next: false,
  }, [{ reason: 'judge_no', reason_zh: '判定不接', layer: 'jev' }]);
  assert.equal(ordinary.post_bot_next, false);
  assert.equal(ordinary.reason, 'judge_no');
});

test('pending + post_bot_next without reason fills 出站后快判', () => {
  const row = decisionStripRow({
    local_id: 4,
    outcome: 'pending',
    trigger: 'judged',
    judged: true,
    post_bot_next: true,
  }, []);
  assert.equal(row.pending, true);
  assert.equal(row.post_bot_next, true);
  assert.equal(row.why, '出站后快判');
  assert.equal(row.layer, 'jev');
});

test('API reason_zh/layer preferred over client fallback', () => {
  const row = decisionStripRow({
    local_id: 5,
    reason: 'post_bot_armed',
    reason_zh: 'API出站武装',
    layer: 'wake',
  }, [
    { reason: 'post_bot_armed', reason_zh: 'API出站武装', layer: 'wake' },
  ]);
  assert.equal(row.why, 'API出站武装');
  assert.equal(row.layer, 'wake');
});

test('normalizeParticipation surfaces group arm + decision post_bot_next', () => {
  const view = normalizeParticipation({
    available: true,
    now: 100,
    groups: [{
      local_id: 7,
      label: '丙群',
      muted_until: 0,
      messages: 1,
      replies: 0,
      continues: 0,
      judged: 0,
      judged_passed: 0,
      post_bot_next: true,
      post_bot_armed_at: 90,
    }],
    reasons: PARTICIPATION_POST_BOT_CATALOG,
    decisions: [{
      local_id: 7,
      label: '丙群',
      at: 95,
      trigger: 'judged',
      judged: true,
      outcome: 'judge_no',
      reason: 'judge_no',
      reason_zh: '判定不接',
      layer: 'jev',
      post_bot_next: true,
    }],
  });
  assert.equal(view.groups[0].post_bot_next, true);
  assert.equal(view.groups[0].post_bot_armed_at, 90);
  assert.equal(view.decisions[0].post_bot_next, true);
  assert.equal(view.decisions[0].reason, 'judge_no');
  assert.equal(view.decisions[0].layer, 'jev');
  const wakeIds = view.layers.find(c => c.layer === 'wake').reasons.map(r => r.reason);
  assert.ok(wakeIds.includes('post_bot_armed'));
  assert.ok(wakeIds.includes('post_bot_expired'));
});

test('legend footnote copy is fixed Designer string', () => {
  assert.equal(
    PARTICIPATION_POST_BOT_FOOTNOTE,
    '机器人刚发过消息/通知时，下一句（除 @/引用）必经快判。',
  );
});

test('post_bot_judge_secs parsed/clamped; no invent decline reason', () => {
  assert.equal(clampPostBotJudgeSecs(undefined), POST_BOT_JUDGE_SECS_DEFAULT);
  assert.equal(clampPostBotJudgeSecs(120), 120);
  assert.equal(clampPostBotJudgeSecs(30), 60);
  assert.equal(clampPostBotJudgeSecs(999), 300);
  const view = llmView({
    revision: 1,
    config: { llm: { enabled: true, post_bot_judge_secs: 180 } },
    llm: { post_bot_judge_secs: 180, participation: { available: false } },
  });
  assert.equal(view.postBotJudgeSecs, 180);
});
