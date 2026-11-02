import test from 'node:test';
import assert from 'node:assert/strict';

if (!globalThis.document) globalThis.document = { addEventListener() {} };

const {
  IDS, LLM_MEMORY_DEFAULTS, llmView, memoryRows, memoryDeletePath, memoryClearPath,
  memoryKnobsPatch, memoryStatusLine, normalizeMemoryKnobs,
} = await import('../src/js/notify-llm-view.js');
const { bindCards, createCardsState, renderMemoryKnobsInto } = await import('../src/js/notify-llm-cards.js');

class Element {
  constructor() { this.children = []; this.dataset = {}; this.listeners = new Map(); this.value = ''; this.disabled = false; this._text = ''; }
  set textContent(value) { this._text = String(value); this.children = []; }
  get textContent() { return this._text + this.children.map(child => child.textContent).join(''); }
  append(...children) { this.children.push(...children); }
  replaceChildren(...children) { this.children = children; this._text = ''; }
  setAttribute() {}
  addEventListener(event, callback) { this.listeners.set(event, callback); }
}
const doc = { createElement: () => new Element() };
const elements = () => Object.fromEntries(Object.keys(IDS).filter(key => key.startsWith('memory')).map(key => [key, new Element()]));
const facts = [
  { id: '1111111111111111', local_id: 1, group: '茶馆', text: '周五看联动', at: 30 },
  { id: '2222222222222222', local_id: 2, group: '夜聊', text: '下周见', at: 10 },
];
const members = [{ key: 'opaque-key', local_id: 1, group: '茶馆', label: '阿茶', facts: '喜欢喝茶', at: 20 }];

test('old writer keys are ignored and real context values survive a partial patch', () => {
  const raw = { room_lines: 22, room_chars: 3000, short_turns: 8, window_summary: { enabled: true }, extract: { enabled: true } };
  const normalized = normalizeMemoryKnobs(raw);
  assert.deepEqual(Object.keys(normalized), Object.keys(LLM_MEMORY_DEFAULTS));
  assert.equal(normalized.room_lines, 22);
  assert.equal(normalized.window_summary, undefined);
  assert.equal(normalized.extract, undefined);
  const patch = memoryKnobsPatch({ importance_default: 4 }, raw);
  assert.equal(patch.room_chars, 3000);
  assert.equal(patch.short_turns, 8);
  assert.equal(patch.importance_default, 4);
  const view = llmView({ config: { llm: { memory: raw } }, llm: { memory_summary_stats: { ok: 99 } } });
  assert.equal(view.memoryKnobs.room_lines, 22);
  assert.equal(view.memorySummaryStats, undefined);
});

test('one list filters both kinds by group, type, text and member nickname', () => {
  assert.deepEqual(memoryRows(facts, members).map(row => row.kind), ['episode', 'member', 'episode']);
  assert.equal(memoryRows(facts, members, { group: '1' }).length, 2);
  assert.equal(memoryRows(facts, members, { kind: 'member' })[0].text, '喜欢喝茶');
  assert.equal(memoryRows(facts, members, { query: '阿茶' })[0].kind, 'member');
  assert.equal(memoryRows(facts, members, { query: ' 夜聊 ' })[0].local_id, 2);
  assert.equal(memoryRows(facts, members, { group: '2', query: '茶' }).length, 0);
  assert.equal(memoryRows(facts, members, { kind: 'episode', query: '联动' })[0].id, facts[0].id);
});

test('row deletion and explicit full-memory clearing use distinct typed URLs', () => {
  assert.equal(memoryDeletePath(1, facts[0].id), '/api/notify/llm/memory?local_id=1&id=1111111111111111');
  assert.equal(memoryClearPath(1), '/api/notify/llm/memory?local_id=1&all=true');
  assert.equal(memoryClearPath(null), '/api/notify/llm/memory?all=true');
  assert.equal(memoryDeletePath(1), '/api/notify/llm/memory?local_id=1');
});

test('filtered rendering keeps the shared list and delegates the correct row kind', () => {
  const state = createCardsState();
  const deleted = [];
  state.memoryFilters = { group: '1', kind: 'member', query: '茶' };
  const cards = bindCards(state, { deleteMember: (...args) => deleted.push(args) });
  const els = elements();
  cards.renderMemoryInto(doc, els, { memory: facts, memberProfiles: members, participation: { groups: [{ local_id: 1, label: '茶馆', memory: { outcome: 'ok', episodes: 1, members: 1 } }] } });
  assert.equal(els.memoryGroups.children.length, 1);
  assert.match(els.memoryGroups.textContent, /群友备注茶馆 · 阿茶删除喜欢喝茶/);
  assert.ok(!els.memoryGroups.textContent.includes('opaque-key'));
  assert.equal(els.memoryClear.textContent, '清空这个群');
  assert.equal(els.memoryCount.textContent, '1 / 3 条');
  assert.match(els.memoryStatus.textContent, /已整理 1 条群里的事 · 1 份群友备注/);
  els.memoryGroups.children[0].children[0].children[2].listeners.get('click')();
  assert.deepEqual(deleted, [[1, 'opaque-key', '阿茶']]);
  state.memoryFilters.query = '不存在';
  cards.renderMemoryInto(doc, els, { memory: facts, memberProfiles: members });
  assert.equal(els.memoryEmpty.hidden, false);
  assert.match(els.memoryEmpty.textContent, /没有匹配/);
  assert.equal(els.memoryClear.disabled, false, 'group clear covers the whole group regardless of the text filter');
});

test('short context controls render saved budgets and background status uses plain copy', () => {
  const els = elements();
  renderMemoryKnobsInto(doc, els, { ready: true, memoryKnobs: { room_lines: 20, room_chars: 2800, short_turns: 4 } });
  assert.equal(els.memoryRoomLines.value, '20');
  assert.equal(els.memoryRoomChars.value, '2800');
  assert.equal(els.memoryShortTurns.value, '4');
  assert.equal(els.memoryRoomLines.disabled, false);
  assert.equal(memoryStatusLine({ outcome: 'running' }), '正在整理群聊');
  assert.match(memoryStatusLine({ outcome: 'failed' }), /自动重试/);
  assert.equal(memoryStatusLine({ pending: 6 }), '已积累 6 条新消息');
});
