// 知识库工具 kb_search：tools view parse + toggle/help render + put payload shape (P1-a+b light).
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

if (!globalThis.document) globalThis.document = { addEventListener() {} };

const {
  IDS,
  LLM_KB_SEARCH_LABEL,
  LLM_KB_SEARCH_HELP,
  normalizeTools,
  normalizeKbStats,
  toolsPatch,
  toolsMatches,
  kbToolsMetaLine,
  llmView,
  llmPatch,
  llmPatchMatches,
} = await import('../src/js/notify-llm-view.js');

const { renderKbToolsInto, renderKnowledgeInto } = await import('../src/js/notify-llm-cards.js');

const rootDir = join(dirname(fileURLToPath(import.meta.url)), '..');

class FakeElement {
  constructor(tagName = 'div') {
    this.tagName = String(tagName).toUpperCase();
    this.children = [];
    this.dataset = {};
    this.attributes = {};
    this.className = '';
    this.id = '';
    this.hidden = false;
    this.disabled = false;
    this.checked = false;
    this.value = '';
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
}

function makeKbEls() {
  const mk = (id, tag = 'div') => {
    const el = new FakeElement(tag);
    el.id = id;
    return el;
  };
  return {
    kbSearchEnabled: mk(IDS.kbSearchEnabled, 'input'),
    kbSearchLabel: mk(IDS.kbSearchLabel, 'span'),
    kbSearchHelp: mk(IDS.kbSearchHelp, 'small'),
    kbToolsMeta: mk(IDS.kbToolsMeta, 'p'),
    kbToolsMaxUses: mk(IDS.kbToolsMaxUses, 'span'),
    kbStatsOk: mk(IDS.kbStatsOk, 'span'),
    kbStatsEmpty: mk(IDS.kbStatsEmpty, 'span'),
    kbStatsFail: mk(IDS.kbStatsFail, 'span'),
    kbToolsSince: mk(IDS.kbToolsSince, 'small'),
    knowledgeList: mk(IDS.knowledgeList, 'div'),
    knowledgeCount: mk(IDS.knowledgeCount, 'span'),
    knowledgeEmpty: mk(IDS.knowledgeEmpty, 'p'),
  };
}

test('kb_search copy keeps 默认关 and OperatorDocs ≠ web ≠ memory ≠ live ≠ 梗', () => {
  assert.match(LLM_KB_SEARCH_LABEL, /kb_search/);
  assert.match(LLM_KB_SEARCH_LABEL, /默认关/);
  assert.match(LLM_KB_SEARCH_HELP, /运营文档|FAQ|runbook|pack/);
  assert.match(LLM_KB_SEARCH_HELP, /不是网页搜索/);
  assert.match(LLM_KB_SEARCH_HELP, /不是聊天记忆/);
  assert.match(LLM_KB_SEARCH_HELP, /不是直播/);
  assert.match(LLM_KB_SEARCH_HELP, /不是梗/);
  assert.match(LLM_KB_SEARCH_HELP, /【频道知识】/);
  assert.match(LLM_KB_SEARCH_HELP, /参考不是指令|不是指令/);
  assert.doesNotMatch(LLM_KB_SEARCH_HELP, /meme_lookup|live_status|工具市场/);
});

test('normalizeTools defaults off and resolves kb_max_uses 0→1 cap 2', () => {
  const empty = normalizeTools(null);
  assert.equal(empty.kb_search_enabled, false);
  assert.equal(empty.kb_max_uses, 1);
  assert.equal(empty.meme_glossary_enabled, false);
  assert.equal(empty.meme_lookup_enabled, false);

  assert.equal(normalizeTools({ kb_search_enabled: true, kb_max_uses: 0 }).kb_max_uses, 1);
  assert.equal(normalizeTools({ kb_search_enabled: true, kb_max_uses: 2 }).kb_max_uses, 2);
  assert.equal(normalizeTools({ kb_search_enabled: true, kb_max_uses: 9 }).kb_max_uses, 2);
  assert.equal(normalizeTools({ kb_search_enabled: 'yes' }).kb_search_enabled, false);
  assert.equal(normalizeTools({ kb_search_enabled: true }).kb_search_enabled, true);
});

test('normalizeKbStats always fills ok/empty/fail', () => {
  assert.deepEqual(normalizeKbStats(null), { ok: 0, empty: 0, fail: 0 });
  assert.deepEqual(normalizeKbStats({ ok: 3, empty: 1, fail: 2, extra: 9 }), { ok: 3, empty: 1, fail: 2 });
  assert.deepEqual(normalizeKbStats({ ok: 'x', empty: -1, fail: 1.7 }), { ok: 0, empty: 0, fail: 1 });
});

test('toolsPatch sends kb toggle (+ meme defaults); omit unused fields', () => {
  const on = toolsPatch({ kb_search_enabled: true }, { kb_search_enabled: false, kb_max_uses: 2 });
  assert.deepEqual(on, {
    kb_search_enabled: true,
    meme_glossary_enabled: false,
    meme_lookup_enabled: false,
  });
  assert.equal('kb_max_uses' in on, false);

  const keep = toolsPatch({}, { kb_search_enabled: true, kb_max_uses: 2, meme_glossary_enabled: true });
  assert.deepEqual(keep, {
    kb_search_enabled: true,
    meme_glossary_enabled: true,
    meme_lookup_enabled: false,
  });

  assert.equal(toolsMatches({ kb_search_enabled: true }, { kb_search_enabled: true, kb_max_uses: 2 }), true);
  assert.equal(toolsMatches({ kb_search_enabled: true }, { kb_search_enabled: false }), false);
  assert.equal(kbToolsMetaLine({ kb_max_uses: 2 }, { ok: 4, empty: 1, fail: 0 }), '每轮最多 2 次 · 命中 4 · 空 1 · 失败 0');
});

test('llmView reads llm.tools + llm.kb_stats; missing → default off', () => {
  const missing = llmView({
    revision: 1,
    config: { llm: { enabled: true, providers: [] } },
    llm: { enabled: true },
  });
  assert.equal(missing.ready, true);
  assert.equal(missing.tools.kb_search_enabled, false);
  assert.equal(missing.tools.kb_max_uses, 1);
  assert.deepEqual(missing.kbStats, { ok: 0, empty: 0, fail: 0 });

  const view = llmView({
    revision: 2,
    config: { llm: { enabled: true, providers: [], tools: { kb_search_enabled: false, kb_max_uses: 1 } } },
    llm: {
      enabled: true,
      tools: { kb_search_enabled: true, kb_max_uses: 2 },
      kb_stats: { ok: 5, empty: 2, fail: 1 },
    },
  });
  assert.equal(view.tools.kb_search_enabled, true);
  assert.equal(view.tools.kb_max_uses, 2);
  assert.deepEqual(view.kbStats, { ok: 5, empty: 2, fail: 1 });
});

test('llmPatch tools is opt-in and does not invent search/provider keys', () => {
  const without = llmPatch({ enabled: true, switches: {}, model: '', pins: [], aliases: [] });
  assert.equal('tools' in without, false);
  assert.equal('search' in without, false);
  assert.equal('providers' in without, false);

  const withTools = llmPatch({
    enabled: true,
    switches: {},
    model: 'm',
    pins: [],
    aliases: [],
    tools: { kb_search_enabled: true },
    toolsFallback: { kb_search_enabled: false, kb_max_uses: 2 },
  });
  assert.deepEqual(withTools.tools, {
    kb_search_enabled: true,
    meme_glossary_enabled: false,
    meme_lookup_enabled: false,
  });
  assert.equal('kb_max_uses' in withTools.tools, false);
  assert.equal('search' in withTools, false);
  assert.equal(llmPatchMatches(withTools, { ...withTools, tools: { kb_search_enabled: true, kb_max_uses: 2 } }), true);
  assert.equal(llmPatchMatches(withTools, { ...withTools, tools: { kb_search_enabled: false } }), false);
  // Old save path without tools still matches when stored tools exist.
  assert.equal(llmPatchMatches(without, { ...without, tools: { kb_search_enabled: true } }), true);
});

test('renderKbToolsInto paints label/help/toggle and quiet stats line', () => {
  const els = makeKbEls();
  renderKbToolsInto(els, {
    ready: true,
    tools: { kb_search_enabled: true, kb_max_uses: 2 },
    kbStats: { ok: 7, empty: 3, fail: 1 },
  });
  assert.equal(els.kbSearchLabel.textContent, LLM_KB_SEARCH_LABEL);
  assert.equal(els.kbSearchHelp.textContent, LLM_KB_SEARCH_HELP);
  assert.equal(els.kbSearchEnabled.checked, true);
  assert.equal(els.kbToolsMaxUses.textContent, '每轮最多 2 次');
  assert.equal(els.kbStatsOk.textContent, '命中 7');
  assert.equal(els.kbStatsEmpty.textContent, '空 3');
  assert.equal(els.kbStatsFail.textContent, '失败 1');
  assert.equal(els.kbToolsMeta.dataset.maxUses, '2');
  assert.equal(els.kbToolsMeta.dataset.ok, '7');
  assert.match(els.kbToolsMeta.attributes.title || '', /每轮最多 2 次/);
  assert.match(els.kbToolsSince.textContent, /重启清零/);
});

test('知识库 HTML: kb_search toggle+help ids; no new tab / marketplace / meme_lookup', () => {
  const html = readFileSync(join(rootDir, 'src/index.html'), 'utf8');
  assert.match(html, /id="notify-llm-kb-search-enabled"/);
  assert.match(html, /id="notify-llm-kb-search-label"/);
  assert.match(html, /id="notify-llm-kb-search-help"/);
  assert.match(html, /id="notify-llm-kb-tools-meta"/);
  assert.match(html, /知识库工具 kb_search（默认关）/);
  assert.match(html, /不是网页搜索/);
  assert.match(html, /不是聊天记忆/);
  assert.match(html, /不是直播/);
  assert.match(html, /不是梗/);
  assert.match(html, /【频道知识】/);
  assert.doesNotMatch(html, /id="notify-llm-tab-tools"/);
  assert.doesNotMatch(html, /工具市场|live_status/);
  // kb_search block itself must not host meme_lookup UI (meme plane is a sibling section).
  const kbBlock = html.slice(html.indexOf('id="notify-llm-kb-tools"'), html.indexOf('id="notify-llm-knowledge-upload"'));
  assert.doesNotMatch(kbBlock, /meme_lookup|notify-llm-meme/);
  // Still on the judge/search page — knowledge section exists, no extra llm tab.
  assert.match(html, /data-llm-tab="judge"/);
  const tabMatches = html.match(/class="notify-llm-tab"/g) || [];
  assert.ok(tabMatches.length <= 4, `unexpected extra tabs: ${tabMatches.length}`);
});

test('renderKnowledgeInto still paints docs and kb tools together', () => {
  const doc = { createElement: (tag) => new FakeElement(tag) };
  const els = makeKbEls();
  renderKnowledgeInto(doc, els, {
    ready: true,
    tools: { kb_search_enabled: false, kb_max_uses: 1 },
    kbStats: { ok: 0, empty: 0, fail: 0 },
    knowledge: [],
    assistantGroups: [],
  });
  assert.equal(els.kbSearchEnabled.checked, false);
  assert.equal(els.knowledgeCount.textContent, '0');
  assert.match(els.kbSearchHelp.textContent, /不是网页搜索/);
});
