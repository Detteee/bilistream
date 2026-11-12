// 群助手面板分页（11-01-llm-panel-shell）：六个页签、开关按页落位、
// 概览的就绪清单与「上一条回复带了什么」。纯函数 + 假 DOM，不连网。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';

if (!globalThis.document) globalThis.document = { addEventListener() {} };

const {
  IDS,
  LLM_SWITCHES,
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
    this.style = {};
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
  assert.deepEqual(empty.map(item => [item.key, item.state, item.page]), [
    ['model', 'warn', 'resources/models'],
    ['auto', 'off', 'assistants/qq'],
    ['judge', 'off', 'resources/models'],
    ['search', 'off', 'resources/search'],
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
  assert.ok(chips.every(chip => chip.tagName === 'BUTTON' && chip.dataset.notifyPageLink));
  assert.equal(chips[0].dataset.notifyPageLink, 'resources/models');
  assert.equal(chips[1].dataset.notifyPageLink, 'assistants/qq');
  assert.equal(chips[2].dataset.notifyPageLink, 'resources/models');
  assert.equal(chips[2].dataset.notifyTarget, 'notify-llm-decide-title');
  assert.equal(chips[3].dataset.notifyPageLink, 'resources/search');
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

test('上一条回复带了什么：每群最近一条，构成保留原标签、数量和字数', () => {
  assert.equal(shortChars(999), '999');
  assert.equal(shortChars(1_930), '1.9k');
  const rows = contextRows(CONTEXT);
  assert.deepEqual(rows.map(row => row.localId), [8, 7]);
  assert.deepEqual(rows[1].sections.map(({ key, label, items, chars, count }) => ({ key, label, items, chars, count })), [
    { key: 'transcript', label: '群聊记录', items: 14, chars: 1400, count: '14 行' },
    { key: 'recall', label: '你记得的', items: 2, chars: 120, count: '2 条' },
    { key: 'knowledge', label: '频道知识', items: 1, chars: 410, count: '1 条' },
  ]);
  assert.equal(rows[1].displayedChars, 1930);
  assert.equal(rows[1].sections[0].share, 1400 / 1930);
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
  assert.equal(byClass(newest, 'notify-llm-context-source').length, 0, '乙群没有分节');
  assert.equal(byClass(newest, 'notify-llm-context-bar').length, 0, '缺少分节明细不画构成图');
  assert.match(byClass(newest, 'notify-llm-context-no-sources')[0].textContent, /未记录分节明细/);
  const sources = byClass(older, 'notify-llm-context-source');
  assert.deepEqual(sources.map(source => source.dataset.section), ['transcript', 'recall', 'knowledge']);
  assert.deepEqual(byClass(older, 'notify-llm-context-source-label').map(node => node.textContent), ['群聊记录', '你记得的', '频道知识']);
  assert.deepEqual(byClass(older, 'notify-llm-context-source-count').map(node => node.textContent), ['14 行', '2 条', '1 条']);
  assert.deepEqual(byClass(older, 'notify-llm-context-source-size').map(node => node.textContent), ['1.4k 字', '120 字', '410 字']);
  const bar = byClass(older, 'notify-llm-context-bar')[0];
  assert.equal(bar.getAttribute('role'), 'img');
  assert.match(bar.getAttribute('aria-label'), /群聊记录 1,400 字/);
  assert.deepEqual(bar.children.map(node => node.style.flexGrow), ['1400', '120', '410']);
  assert.deepEqual(byClass(older, 'notify-llm-context-facts')[0].children.map(fact => fact.children[0].textContent), ['回复时间', '触发方式']);
  assert.equal(byClass(older, 'notify-llm-context-total')[0].children[0].textContent, '1,930');
  assert.match(older.textContent, /甲群/);
  assert.match(older.textContent, /判定/);
  renderParticipationInto(doc, els, normalizeParticipation({ available: true }));
  assert.equal(els.contextList.children.length, 0);
  assert.equal(els.contextEmpty.hidden, false);
});

test('分节构成仅使用已列字数，保留零值与总字数差异而不伪造比例', () => {
  const context = [{ local_id: 5, label: '', replies: [{ at: 1200, total: 900, trigger: 'mention', sections: [
    { key: 'new-source', label: '<自定义参考>', chars: 30, items: 1 },
    { key: 'empty', label: '空分节', chars: 0, items: 0 },
    { key: 'recall', label: '记忆', chars: 70, items: 2 },
  ] }] }];
  const row = contextRows(context)[0];
  assert.equal(row.label, '群 5');
  assert.equal(row.total, 900);
  assert.equal(row.displayedChars, 100);
  assert.deepEqual(row.sections.map(section => section.share), [0.3, 0, 0.7]);
  const doc = makeDocument();
  const els = llmElements(doc);
  renderParticipationInto(doc, els, normalizeParticipation({ available: true, context }));
  const item = els.contextList.children[0];
  assert.match(byClass(item, 'notify-llm-context-composition-note')[0].textContent, /已列分节 100 字.*与记录总字数分别展示/);
  assert.deepEqual(byClass(item, 'notify-llm-context-segment').map(node => node.dataset.section), ['new-source', 'recall']);
  assert.equal(byClass(item, 'notify-llm-context-source')[1].textContent, '空分节0 条0 字0.0%');
  assert.equal(byClass(item, 'notify-llm-context-source-label')[0].textContent, '<自定义参考>');
  assert.equal(byClass(item, 'notify-llm-context-source-label')[0].children.length, 0, '来源名称只能作为文字');
  context[0].replies[0].sections.forEach(section => { section.chars = 0; });
  renderParticipationInto(doc, els, normalizeParticipation({ available: true, context }));
  const zero = els.contextList.children[0];
  assert.equal(byClass(zero, 'notify-llm-context-bar').length, 0);
  assert.equal(byClass(zero, 'notify-llm-context-source').length, 3);
  assert.ok(byClass(zero, 'notify-llm-context-source-share').every(node => node.textContent === '占比未计算'));
  assert.match(zero.textContent, /均为 0 字/);
  assert.doesNotMatch(zero.textContent, /Token|NaN|Infinity/);
});

test('上下文颜色随来源身份保持稳定，不随群或展示次序变化', () => {
  const sections = [
    { key: 'transcript', label: '群聊记录', chars: 70, items: 2 },
    { key: 'custom-reference', label: '自定义来源', chars: 30, items: 1 },
    { key: 'knowledge', label: '频道知识', chars: 20, items: 1 },
  ];
  const groups = [
    { local_id: 1, replies: [{ at: 200, total: 120, sections }] },
    { local_id: 2, replies: [{ at: 100, total: 120, sections: [...sections].reverse() }] },
  ];
  const rows = contextRows(groups);
  const colors = row => Object.fromEntries(row.sections.map(section => [section.key, section.color]));
  assert.deepEqual(colors(rows[0]), colors(rows[1]));
  assert.notEqual(colors(rows[0]).transcript, colors(rows[0]).knowledge);
  assert.ok(rows.every(row => row.sections.every(section => Number.isInteger(section.color) && section.color >= 0 && section.color < 7)));
  assert.ok(rows.every(row => row.displayedChars === 120));
  assert.equal(rows[0].sections[0].share, 70 / 120);
  const doc = makeDocument();
  const els = llmElements(doc);
  renderParticipationInto(doc, els, normalizeParticipation({ available: true, context: groups }));
  for (const row of els.contextList.children) {
    const segments = byClass(row, 'notify-llm-context-segment');
    const sources = byClass(row, 'notify-llm-context-source');
    assert.deepEqual(segments.map(segment => [segment.dataset.section, segment.dataset.color]),
      sources.map(source => [source.dataset.section, source.dataset.color]));
  }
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
