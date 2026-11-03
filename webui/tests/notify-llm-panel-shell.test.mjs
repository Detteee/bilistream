// 群助手面板分页（11-01-llm-panel-shell）：六个页签、开关按页落位、
// 概览的就绪清单与「上一条回复带了什么」。纯函数 + 假 DOM，不连网。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';

if (!globalThis.document) globalThis.document = { addEventListener() {} };

const {
  IDS,
  LLM_SWITCHES,
  LLM_TABS,
  contextRows,
  llmElements,
  llmReadiness,
  llmView,
  normalizeParticipation,
  renderLlmInto,
  renderParticipationInto,
  shortChars,
} = await import('../src/js/notify-llm.js');

class FakeElement {
  constructor(tagName) {
    this.tagName = String(tagName).toUpperCase();
    this.id = '';
    this.children = [];
    this.dataset = {};
    this.attributes = new Map();
    this._text = '';
    this.className = '';
    this.hidden = false;
    this.disabled = false;
    this.checked = false;
    this.value = '';
    this.type = '';
  }

  append(...nodes) {
    for (const node of nodes) if (node !== null && node !== undefined) this.children.push(node);
  }

  replaceChildren(...nodes) {
    this.children = [];
    this.append(...nodes);
  }

  appendChild(node) {
    this.append(node);
    return node;
  }

  setAttribute(name, value) { this.attributes.set(String(name), String(value)); }
  getAttribute(name) { return this.attributes.has(String(name)) ? this.attributes.get(String(name)) : null; }
  removeAttribute(name) { this.attributes.delete(String(name)); }
  addEventListener() {}
  focus() {}
  querySelector(selector) {
    for (const child of this.children) {
      if (child.tagName?.toLowerCase() === selector) return child;
      const found = child.querySelector?.(selector);
      if (found) return found;
    }
    return null;
  }

  get textContent() {
    if (this.children.length === 0) return this._text;
    return this.children.map(child => child.textContent ?? '').join('');
  }

  set textContent(value) {
    this._text = String(value);
    this.children = [];
  }
}

function makeDocument() {
  const nodes = new Map();
  const doc = {
    createElement(tag) { return new FakeElement(tag); },
    createTextNode(text) { return { textContent: String(text), text: true }; },
    getElementById(id) { return nodes.get(id) || null; },
    addEventListener() {},
  };
  for (const id of Object.values(IDS)) {
    const tag = id === IDS.pins || id === IDS.aliases ? 'textarea' : id === IDS.model ? 'select' : 'div';
    const node = new FakeElement(tag);
    node.id = id;
    nodes.set(id, node);
  }
  return doc;
}

function ids(root, out = []) {
  if (root?.id) out.push(root.id);
  for (const child of root?.children || []) ids(child, out);
  return out;
}

function byClass(root, className, out = []) {
  if (String(root?.className || '').split(/\s+/).includes(className)) out.push(root);
  for (const child of root?.children || []) byClass(child, className, out);
  return out;
}

function notifyData(llm = {}, view = {}) {
  return {
    revision: 3,
    secret_revision: 1,
    config: {
      llm: {
        enabled: true,
        episodic: true,
        members: true,
        auto: true,
        direct: true,
        knowledge: true,
        stickers: true,
        model: '',
        pins: [],
        providers: [],
        ...llm,
      },
    },
    llm: { memory: [], members: [], selection: '', ...view },
  };
}

test('六个页签的顺序与名字', () => {
  assert.deepEqual(LLM_TABS.map(tab => tab.name), ['overview', 'gate', 'persona', 'memory', 'knowledge', 'channels']);
  assert.deepEqual(LLM_TABS.map(tab => tab.label), ['概览', '何时说话', '人格', '记忆', '知识与梗', '模型与通道']);
});

test('每个开关画进它那一页的容器', () => {
  const homes = Object.fromEntries(LLM_SWITCHES.map(item => [item.key, item.home]));
  assert.deepEqual(homes, {
    episodic: 'memory',
    members: 'memory',
    auto: 'gate',
    direct: 'overview',
    knowledge: 'knowledge',
    stickers: 'persona',
  });
  const doc = makeDocument();
  const els = llmElements(doc);
  renderLlmInto(doc, els, llmView(notifyData()), { busy: false });
  assert.deepEqual(ids(els.switches).filter(id => id.startsWith('notify-llm-switch-') && !id.includes('help')), ['notify-llm-switch-direct']);
  assert.ok(ids(els.switchesGate).includes('notify-llm-switch-auto'));
  assert.ok(ids(els.switchesPersona).includes('notify-llm-switch-stickers'));
  assert.ok(ids(els.switchesMemory).includes('notify-llm-switch-episodic'));
  assert.ok(ids(els.switchesMemory).includes('notify-llm-switch-members'));
  assert.ok(ids(els.switchesKnowledge).includes('notify-llm-switch-knowledge'));
});

test('缺少某页容器时开关落回总表，一个都不丢', () => {
  const doc = makeDocument();
  const els = llmElements(doc);
  els.switchesGate = null;
  els.switchesMemory = null;
  renderLlmInto(doc, els, llmView(notifyData()), { busy: false });
  const inMain = ids(els.switches);
  for (const key of ['direct', 'auto', 'episodic', 'members']) assert.ok(inMain.includes(`notify-llm-switch-${key}`), key);
});

test('就绪清单：缺密钥是警告，关着是灰的，配好是对勾', () => {
  const empty = llmReadiness(llmView(notifyData({ auto: false })));
  assert.deepEqual(empty.map(item => [item.key, item.state, item.tab]), [
    ['model', 'warn', 'channels'],
    ['auto', 'off', 'gate'],
    ['judge', 'off', 'gate'],
    ['search', 'off', 'knowledge'],
  ]);
  const ready = llmReadiness({
    ready: true,
    switches: { auto: true },
    providers: [{ id: 'p1', set: true, base_url: 'https://example.com/v1', models: [{ id: 'm' }] }],
    decide: { enabled: true, key_set: true },
    search: { enabled: true, providers: [{ enabled: true, kind: 'bing', key_set: false }] },
  });
  assert.ok(ready.every(item => item.state === 'ok'), JSON.stringify(ready));
  const missing = llmReadiness({ decide: { enabled: true, key_set: false }, search: { enabled: true, providers: [] } });
  assert.equal(missing.find(item => item.key === 'judge').state, 'warn');
  assert.equal(missing.find(item => item.key === 'search').state, 'warn');
});

test('就绪清单渲染成可跳页的按钮', () => {
  const doc = makeDocument();
  const els = llmElements(doc);
  renderLlmInto(doc, els, llmView(notifyData()), { busy: false });
  const chips = els.ready.children;
  assert.equal(chips.length, 4);
  assert.ok(chips.every(chip => chip.tagName === 'BUTTON' && chip.dataset.llmGoto));
  assert.equal(chips[0].dataset.llmGoto, 'channels');
});

const CONTEXT = [
  {
    local_id: 7,
    label: '甲群',
    replies: [
      { at: 1_000, trigger: 'judged', total: 1_930, sections: [
        { key: 'transcript', label: '群聊记录', chars: 1_400, items: 14 },
        { key: 'recall', label: '你记得的', chars: 120, items: 2 },
        { key: 'knowledge', label: '频道知识', chars: 410, items: 1 },
      ] },
      { at: 900, trigger: 'mention', total: 300, sections: [] },
    ],
  },
  { local_id: 8, label: '乙群', replies: [{ at: 1_200, trigger: 'mention', total: 90, sections: [] }] },
  { local_id: 9, label: '', replies: [] },
];

test('上一条回复带了什么：每群最近一条，新的在前，标签带行数与大小', () => {
  assert.equal(shortChars(999), '999');
  assert.equal(shortChars(1_930), '1.9k');
  const rows = contextRows(CONTEXT);
  assert.deepEqual(rows.map(row => row.localId), [8, 7]);
  assert.deepEqual(rows[1].chips.map(chip => chip.text), ['群聊记录 · 14 行 · 1.4k', '你记得的 · 2 条 · 120', '频道知识 · 410']);
  assert.equal(normalizeParticipation({ context: CONTEXT }).context.length, 3);
});

test('上一条回复带了什么：渲染列表与空态', () => {
  const doc = makeDocument();
  const els = llmElements(doc);
  renderParticipationInto(doc, els, normalizeParticipation({ available: true, context: CONTEXT }));
  assert.equal(els.contextList.children.length, 2);
  assert.equal(els.contextEmpty.hidden, true);
  const [newest, older] = els.contextList.children;
  assert.equal(newest.dataset.localId, '8');
  assert.equal(byClass(newest, 'notify-llm-context-chip').length, 0, '乙群没有分节');
  const chips = byClass(older, 'notify-llm-context-chip');
  assert.deepEqual(chips.map(chip => chip.dataset.section), ['transcript', 'recall', 'knowledge']);
  assert.match(older.textContent, /甲群/);
  assert.match(older.textContent, /判定/);
  renderParticipationInto(doc, els, normalizeParticipation({ available: true }));
  assert.equal(els.contextList.children.length, 0);
  assert.equal(els.contextEmpty.hidden, false);
});

test('页面：概览的就绪清单、上下文区与「何时说话」的流程条', async () => {
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  assert.match(html, /id="notify-llm-ready"/);
  assert.match(html, /id="notify-llm-context-list"/);
  assert.match(html, /上一条回复带了什么/);
  assert.match(html, /class="notify-llm-pipeline"/);
  assert.equal((html.match(/class="notify-llm-pipeline-step/g) || []).length, 4);
  const gate = html.indexOf('id="notify-llm-panel-gate"');
  assert.ok(html.indexOf('class="notify-llm-pipeline"') > gate);
});
