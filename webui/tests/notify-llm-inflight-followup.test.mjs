// 接话生成中续话：catalog / inflight_followup+post_bot_jev / strip badge / legend footnote / group marker.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

if (!globalThis.document) globalThis.document = { addEventListener() {} };

const {
  PARTICIPATION_LAYER_ORDER,
  PARTICIPATION_INFLIGHT_CATALOG,
  PARTICIPATION_INFLIGHT_FOOTNOTE,
  PARTICIPATION_POST_BOT_CATALOG,
  PARTICIPATION_POST_BOT_FOOTNOTE,
  groupReasonsByLayer,
  decisionStripRow,
  normalizeParticipation,
  llmView,
  POST_BOT_JUDGE_SECS_DEFAULT,
  clampPostBotJudgeSecs,
  IDS,
} = await import('../src/js/notify-llm-view.js');

const { renderParticipationInto } = await import('../src/js/notify-llm-cards.js');

const rootDir = join(dirname(fileURLToPath(import.meta.url)), '..');

class FakeElement {
  constructor(tagName) {
    this.tagName = String(tagName).toUpperCase();
    this.children = [];
    this.dataset = {};
    this.attributes = {};
    this.className = '';
    this.id = '';
    this.hidden = false;
    this.disabled = false;
    this._text = '';
  }
  set textContent(value) { this._text = String(value ?? ''); this.children = []; }
  get textContent() { return this._text + this.children.map(child => child.textContent).join(''); }
  append(...nodes) {
    for (const node of nodes) {
      if (!node || typeof node === 'string') continue;
      node.parentNode = this;
      this.children.push(node);
    }
  }
  appendChild(node) { node.parentNode = this; this.children.push(node); return node; }
  replaceChildren(...nodes) { this.children = []; this._text = ''; this.append(...nodes); }
  setAttribute(name, value) { this.attributes[name] = String(value); }
  addEventListener() {}
  querySelectorAll(selector) {
    const out = [];
    const walk = node => {
      for (const child of node.children || []) {
        if (selector.startsWith('.') && String(child.className || '').split(/\s+/).includes(selector.slice(1))) {
          out.push(child);
        }
        walk(child);
      }
    };
    walk(this);
    return out;
  }
}

function makeEls() {
  const mk = id => {
    const el = new FakeElement('div');
    el.id = id;
    return el;
  };
  return {
    participationCount: mk(IDS.participationCount),
    participationLegend: mk(IDS.participationLegend),
    participationFootnote: mk(IDS.participationFootnote),
    participationInflightFootnote: mk(IDS.participationInflightFootnote),
    participationGroups: mk(IDS.participationGroups),
    participationEmpty: mk(IDS.participationEmpty),
    participationDecisions: mk(IDS.participationDecisions),
  };
}

test('inflight client catalog: coalesce/supersede/expired wake; no inflight_force_jev', () => {
  assert.deepEqual(
    PARTICIPATION_INFLIGHT_CATALOG.map(r => [r.reason, r.reason_zh, r.layer]),
    [
      ['inflight_coalesce', '生成中已记下句', 'wake'],
      ['inflight_supersede', '更新飞行中续话', 'wake'],
      ['inflight_expired', '续话已过期', 'wake'],
    ],
  );
  assert.equal(
    PARTICIPATION_INFLIGHT_CATALOG.some(r => r.reason === 'inflight_force_jev'),
    false,
  );
  const columns = groupReasonsByLayer(PARTICIPATION_INFLIGHT_CATALOG);
  assert.deepEqual(columns.map(c => c.layer), PARTICIPATION_LAYER_ORDER);
  const wake = columns.find(c => c.layer === 'wake').reasons.map(r => r.reason);
  assert.deepEqual(wake.sort(), [
    'inflight_coalesce',
    'inflight_expired',
    'inflight_supersede',
  ]);
});

test('inflight_coalesce/supersede/expired map from client catalog', () => {
  const coalesce = decisionStripRow({
    local_id: 1,
    reason: 'inflight_coalesce',
    trigger: 'chance',
  }, []);
  assert.equal(coalesce.why, '生成中已记下句');
  assert.equal(coalesce.layer, 'wake');
  assert.equal(coalesce.inflight_followup, false);

  const supersede = decisionStripRow({
    local_id: 1,
    reason: 'inflight_supersede',
    inflight_followup: true,
  }, []);
  assert.equal(supersede.why, '更新飞行中续话');
  assert.equal(supersede.layer, 'wake');
  assert.equal(supersede.inflight_followup, true);

  const expired = decisionStripRow({
    local_id: 1,
    reason: 'inflight_expired',
  }, []);
  assert.equal(expired.why, '续话已过期');
  assert.equal(expired.layer, 'wake');
});

test('drain Force-Jev is post_bot_jev + inflight_followup (no new jev id)', () => {
  const drain = decisionStripRow({
    local_id: 2,
    outcome: 'pending',
    reason: 'post_bot_jev',
    reason_zh: '出站后快判',
    layer: 'jev',
    trigger: 'judged',
    judged: true,
    post_bot_next: false,
    inflight_followup: true,
  }, PARTICIPATION_POST_BOT_CATALOG);
  assert.equal(drain.reason, 'post_bot_jev');
  assert.notEqual(drain.reason, 'inflight_force_jev');
  assert.equal(drain.inflight_followup, true);
  assert.equal(drain.post_bot_next, false);
  assert.equal(drain.layer, 'jev');
  assert.equal(drain.why, '出站后快判');
});

test('API reason_zh/layer preferred over inflight client fallback', () => {
  const row = decisionStripRow({
    local_id: 3,
    reason: 'inflight_coalesce',
    reason_zh: 'API已记下',
    layer: 'wake',
    inflight_followup: true,
  }, [
    { reason: 'inflight_coalesce', reason_zh: 'API已记下', layer: 'wake' },
  ]);
  assert.equal(row.why, 'API已记下');
  assert.equal(row.inflight_followup, true);
});

test('normalizeParticipation surfaces group slot + decision inflight_followup', () => {
  const view = normalizeParticipation({
    available: true,
    now: 200,
    groups: [{
      local_id: 9,
      label: '丁群',
      muted_until: 0,
      messages: 2,
      replies: 0,
      continues: 0,
      judged: 0,
      judged_passed: 0,
      post_bot_next: false,
      inflight_followup: true,
      inflight_captured_at: 180,
    }],
    reasons: [
      ...PARTICIPATION_POST_BOT_CATALOG,
      ...PARTICIPATION_INFLIGHT_CATALOG,
    ],
    decisions: [{
      local_id: 9,
      label: '丁群',
      at: 185,
      trigger: 'judged',
      judged: true,
      outcome: 'pending',
      reason: 'post_bot_jev',
      reason_zh: '出站后快判',
      layer: 'jev',
      inflight_followup: true,
    }],
  });
  assert.equal(view.groups[0].inflight_followup, true);
  assert.equal(view.groups[0].inflight_captured_at, 180);
  assert.equal(view.decisions[0].inflight_followup, true);
  assert.equal(view.decisions[0].reason, 'post_bot_jev');
  const wakeIds = view.layers.find(c => c.layer === 'wake').reasons.map(r => r.reason);
  assert.ok(wakeIds.includes('inflight_coalesce'));
  assert.ok(wakeIds.includes('inflight_supersede'));
  assert.ok(wakeIds.includes('inflight_expired'));
});

test('legend footnotes: post-bot + inflight fixed Designer strings', () => {
  assert.equal(
    PARTICIPATION_POST_BOT_FOOTNOTE,
    '机器人刚发过消息/通知时，下一句（除 @/引用）必经快判。',
  );
  assert.equal(PARTICIPATION_INFLIGHT_FOOTNOTE, '生成中续话，落地后再判');
  assert.equal(IDS.participationInflightFootnote, 'notify-llm-participation-footnote-inflight');
  const html = readFileSync(join(rootDir, 'src/index.html'), 'utf8');
  assert.match(html, /id="notify-llm-participation-footnote-inflight">生成中续话，落地后再判</);
});

test('TTL reuses post_bot_judge_secs; no new inflight knob', () => {
  assert.equal(clampPostBotJudgeSecs(undefined), POST_BOT_JUDGE_SECS_DEFAULT);
  assert.equal(clampPostBotJudgeSecs(150), 150);
  const view = llmView({
    revision: 1,
    config: { llm: { enabled: true, post_bot_judge_secs: 150 } },
    llm: { post_bot_judge_secs: 150, participation: { available: false } },
  });
  assert.equal(view.postBotJudgeSecs, 150);
  assert.equal(Object.hasOwn(view, 'inflightFollowupSecs'), false);
});

test('strip badge + group marker render 生成中续话', () => {
  const doc = {
    createElement: tag => new FakeElement(tag),
    createTextNode: text => Object.assign(new FakeElement('#text'), { _text: String(text) }),
  };
  const els = makeEls();
  const participation = normalizeParticipation({
    available: true,
    now: 300,
    groups: [{
      local_id: 4,
      label: '戊群',
      muted_until: 0,
      messages: 1,
      replies: 0,
      continues: 0,
      judged: 0,
      judged_passed: 0,
      inflight_followup: true,
      inflight_captured_at: 290,
    }],
    reasons: PARTICIPATION_INFLIGHT_CATALOG,
    decisions: [{
      local_id: 4,
      label: '戊群',
      at: 295,
      trigger: 'judged',
      judged: true,
      outcome: 'pending',
      reason: 'post_bot_jev',
      reason_zh: '出站后快判',
      layer: 'jev',
      inflight_followup: true,
    }],
  });

  renderParticipationInto(doc, els, participation);

  assert.equal(els.participationInflightFootnote.textContent, PARTICIPATION_INFLIGHT_FOOTNOTE);
  assert.equal(els.participationFootnote.textContent, PARTICIPATION_POST_BOT_FOOTNOTE);

  const groupMarks = els.participationGroups.querySelectorAll('.notify-llm-participation-inflight');
  assert.equal(groupMarks.length, 1);
  assert.equal(groupMarks[0].textContent, '生成中续话');

  const decisions = els.participationDecisions.children;
  assert.equal(decisions.length, 1);
  assert.equal(decisions[0].dataset.inflightFollowup, '1');
  const stripMarks = decisions[0].querySelectorAll('.notify-llm-decision-inflight');
  assert.equal(stripMarks.length, 1);
  assert.equal(stripMarks[0].textContent, '生成中续话');
  assert.equal(
    decisions[0].querySelectorAll('.notify-llm-decision-post-bot').length,
    0,
  );
});

test('five-layer legend order unchanged with inflight catalog', () => {
  const merged = [...PARTICIPATION_POST_BOT_CATALOG, ...PARTICIPATION_INFLIGHT_CATALOG];
  const columns = groupReasonsByLayer(merged);
  assert.deepEqual(columns.map(c => c.layer), PARTICIPATION_LAYER_ORDER);
});
