// 梗词表 / meme_lookup：tools view + toggles + plane help + CRUD helpers (P1-c light).
import test from 'node:test';
import assert from 'node:assert/strict';
import { installSharedFixture } from './shared-settings-fixture.mjs';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

if (!globalThis.document) globalThis.document = { addEventListener() {} };

const {
  IDS,
  LLM_MEME_PATH,
  LLM_MEME_BULK_PATH, memeBulkBody, memeBulkProblem, memeBulkResultText,
  LLM_MEME_GLOSSARY_LABEL,
  LLM_MEME_GLOSSARY_HELP,
  LLM_MEME_LOOKUP_LABEL,
  LLM_MEME_LOOKUP_HELP,
  LLM_MEME_PLANE_HELP,
  LLM_MEME_EMPTY,
  normalizeTools,
  normalizeMemeStats,
  normalizeMeme,
  normalizeMemes,
  memeSaveBody,
  memeClientReject,
  memeDeletePath,
  memeStatsLine,
  toolsPatch,
  toolsMatches,
  llmView,
  llmPatch,
  llmPatchMatches,
} = await import('../src/js/notify-llm-view.js');

const { renderMemeToolsInto, renderMemesInto } = await import('../src/js/notify-llm-cards.js');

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
    this.listeners = new Map();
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
  addEventListener(type, handler) { this.listeners.set(type, handler); }
  getAttribute(name) { return this.attributes[name] ?? null; }
  removeAttribute(name) { delete this.attributes[name]; }
  remove() { this.removed = true; }
}

function makeMemeEls() {
  const mk = (id, tag = 'div') => {
    const el = new FakeElement(tag);
    el.id = id;
    return el;
  };
  return {
    memeGlossaryEnabled: mk(IDS.memeGlossaryEnabled, 'input'),
    memeGlossaryLabel: mk(IDS.memeGlossaryLabel, 'span'),
    memeGlossaryHelp: mk(IDS.memeGlossaryHelp, 'small'),
    memeLookupEnabled: mk(IDS.memeLookupEnabled, 'input'),
    memeLookupLabel: mk(IDS.memeLookupLabel, 'span'),
    memeLookupHelp: mk(IDS.memeLookupHelp, 'small'),
    memePlaneHelp: mk(IDS.memePlaneHelp, 'p'),
    memeStats: mk(IDS.memeStats, 'p'),
    memeStatsOk: mk(IDS.memeStatsOk, 'span'),
    memeStatsEmpty: mk(IDS.memeStatsEmpty, 'span'),
    memeStatsFail: mk(IDS.memeStatsFail, 'span'),
    memeStatsSince: mk(IDS.memeStatsSince, 'small'),
    memeList: mk(IDS.memeList, 'div'),
    memeCount: mk(IDS.memeCount, 'span'),
    memeEmpty: mk(IDS.memeEmpty, 'p'),
    memeTerm: mk(IDS.memeTerm, 'input'),
    memeMeaning: mk(IDS.memeMeaning, 'input'),
    memeHowToReply: mk(IDS.memeHowToReply, 'input'),
    memeEnabled: mk(IDS.memeEnabled, 'input'),
    memeScopeAll: mk(IDS.memeScopeAll, 'input'),
    memeScopeGroups: mk(IDS.memeScopeGroups, 'input'),
    memeScopeList: mk(IDS.memeScopeList, 'div'),
    memeSave: mk(IDS.memeSave, 'button'),
    memeCancel: mk(IDS.memeCancel, 'button'),
    memeEditId: mk(IDS.memeEditId, 'input'),
  };
}

test('single-entry and bulk buttons send their own JSON bodies to the correct endpoints', async () => {
  const { createLlmPanel } = await import('../src/js/notify-llm-forms.js');
  const els = makeMemeEls();
  for (const key of ['panel', 'memeBulkText', 'memeBulkImport', 'memeBulkResult', 'memeBulkError', 'memeResult', 'memeError']) {
    els[key] = new FakeElement();
    els[key].id = IDS[key];
  }
  const nodes = new Map(Object.values(els).map(el => [el.id, el]));
  const originalDocument = globalThis.document;
  const originalFetch = globalThis.fetch;
  const calls = [];
  globalThis.document = {
    getElementById: id => nodes.get(id) ?? null,
    createElement: tag => new FakeElement(tag),
    body: new FakeElement('body'),
    addEventListener() {},
  };
  globalThis.fetch = async (url, options) => {
    const body = JSON.parse(options.body);
    calls.push({ url, body });
    const data = url === LLM_MEME_PATH
      ? { meme: { ...body, id: 'm-new', scope: { all_assistant_groups: true } } }
      : { created: 1, updated: 0, errors: [] };
    return { ok: true, status: 200, text: async () => JSON.stringify({ success: true, data }) };
  };
  try {
    const panel = createLlmPanel();
    installSharedFixture(panel);
    panel.wire();
    panel.status({ openid_writer: { node_id: 'local', is_local: true } });
    panel.update({ config: { llm: { enabled: true } }, llm: { memes: [] } });
    els.memeTerm.value = 'OTBN';
    els.memeMeaning.value = '群里常用的缩写';
    els.memeHowToReply.value = '顺着话题接一句';
    els.memeScopeAll.checked = true;
    els.memeEnabled.checked = true;
    await els.memeSave.listeners.get('click')();
    assert.deepEqual(calls[0], { url: LLM_MEME_PATH, body: {
      term: 'OTBN', meaning: '群里常用的缩写', how_to_reply: '顺着话题接一句', scope: 'all', enabled: true,
    } });
    assert.equal(els.memeError.hidden, true);
    els.memeBulkText.value = '破防=心态崩了';
    await els.memeBulkImport.listeners.get('click')();
    assert.deepEqual(calls[1], { url: LLM_MEME_BULK_PATH, body: { text: '破防=心态崩了', scope: 'all' } });
    assert.equal(els.memeBulkText.value, '');
  } finally {
    globalThis.document = originalDocument;
    globalThis.fetch = originalFetch;
  }
});

test('meme controls describe window interpretation and optional active lookup', () => {
  assert.equal(LLM_MEME_GLOSSARY_LABEL, '理解群里的梗');
  assert.match(LLM_MEME_GLOSSARY_HELP, /当前消息、引用或最近群聊/);
  assert.match(LLM_MEME_GLOSSARY_HELP, /4 条、320 字/);
  assert.match(LLM_MEME_GLOSSARY_HELP, /可能不准确/);
  assert.equal(LLM_MEME_LOOKUP_LABEL, '允许查公网梗词');
  assert.match(LLM_MEME_LOOKUP_HELP, /本地梗词文档/);
  assert.match(LLM_MEME_PLANE_HELP, /聊天语境/);
});

test('glossary interpretation starts on and explicit false survives', () => {
  const empty = normalizeTools(null);
  assert.equal(empty.meme_glossary_enabled, true);
  assert.equal(normalizeTools({ meme_glossary_enabled: false }).meme_glossary_enabled, false);
  assert.equal(empty.meme_lookup_enabled, false);
  assert.equal(normalizeTools({ meme_glossary_enabled: true }).meme_glossary_enabled, true);
  assert.equal(normalizeTools({ meme_lookup_enabled: 'yes' }).meme_lookup_enabled, false);
  assert.equal(normalizeTools({ meme_lookup_enabled: true }).meme_lookup_enabled, true);
});

test('normalizeMemeStats / normalizeMemes whitelist shape', () => {
  assert.deepEqual(normalizeMemeStats(null), { ok: 0, empty: 0, fail: 0 });
  assert.deepEqual(normalizeMemeStats({ ok: 2, empty: 1, fail: 3, x: 9 }), { ok: 2, empty: 1, fail: 3 });
  assert.equal(memeStatsLine({ ok: 2, empty: 1, fail: 3 }), '命中 2 · 空 1 · 失败 3');

  const entry = normalizeMeme({
    id: 'm1',
    term: '栓Q',
    meaning: 'thank you',
    how_to_reply: '回谢谢',
    scope: { all_assistant_groups: true },
    enabled: true,
    updated_at: 10,
  });
  assert.equal(entry.id, 'm1');
  assert.equal(entry.term, '栓Q');
  assert.equal(entry.scope.all_assistant_groups, true);
  assert.match(entry.scope_summary, /全部助手群/);

  assert.deepEqual(normalizeMemes(null), []);
  assert.equal(normalizeMemes({ memes: [entry, { id: '' }] }).length, 1);
});

test('memeSaveBody / reject / delete path', () => {
  assert.deepEqual(memeSaveBody({
    term: ' 梗 ',
    meaning: ' 义 ',
    how_to_reply: ' 接 ',
    scope: '1,2',
    enabled: false,
  }), {
    term: '梗',
    meaning: '义',
    how_to_reply: '接',
    scope: '1,2',
    enabled: false,
  });
  assert.match(memeClientReject({ term: '', meaning: 'x' }), /梗词/);
  assert.match(memeClientReject({ term: 'a', meaning: '' }), /短义/);
  assert.equal(memeClientReject({ term: 'a', meaning: 'b' }), '');
  assert.equal(memeDeletePath('a/b'), '/api/notify/llm/meme/a%2Fb');
});

test('toolsPatch includes meme toggles; omit kb_max_uses; keep search out of llmPatch', () => {
  const patch = toolsPatch(
    { meme_glossary_enabled: true, meme_lookup_enabled: true, kb_search_enabled: false },
    { kb_search_enabled: true, kb_max_uses: 2 },
  );
  assert.deepEqual(patch, {
    kb_search_enabled: false,
    meme_glossary_enabled: true,
    meme_lookup_enabled: true,
  });
  assert.equal('kb_max_uses' in patch, false);
  assert.equal(toolsMatches(patch, {
    kb_search_enabled: false,
    meme_glossary_enabled: true,
    meme_lookup_enabled: true,
    kb_max_uses: 2,
  }), true);
  assert.equal(toolsMatches(patch, {
    kb_search_enabled: false,
    meme_glossary_enabled: false,
    meme_lookup_enabled: true,
  }), false);

  const withTools = llmPatch({
    enabled: true,
    switches: {},
    model: 'm',
    pins: [],
    aliases: [],
    tools: { meme_glossary_enabled: true, meme_lookup_enabled: true },
    toolsFallback: { kb_search_enabled: true, kb_max_uses: 2 },
  });
  assert.deepEqual(withTools.tools, {
    kb_search_enabled: true,
    meme_glossary_enabled: true,
    meme_lookup_enabled: true,
  });
  assert.equal('search' in withTools, false);
  assert.equal('providers' in withTools, false);
  assert.equal(llmPatchMatches(withTools, { ...withTools, tools: { ...withTools.tools, kb_max_uses: 2 } }), true);
});

test('llmView reads meme knobs + memes + meme_stats; missing → glossary default on', () => {
  const missing = llmView({
    revision: 1,
    config: { llm: { enabled: true, providers: [] } },
    llm: { enabled: true },
  });
  assert.equal(missing.tools.meme_glossary_enabled, true);
  assert.equal(missing.tools.meme_lookup_enabled, false);
  assert.deepEqual(missing.memeStats, { ok: 0, empty: 0, fail: 0 });
  assert.deepEqual(missing.memes, []);

  const view = llmView({
    revision: 2,
    config: { llm: { enabled: true, providers: [] } },
    llm: {
      enabled: true,
      tools: {
        kb_search_enabled: false,
        kb_max_uses: 1,
        meme_glossary_enabled: true,
        meme_lookup_enabled: true,
      },
      meme_stats: { ok: 4, empty: 1, fail: 0 },
      memes: [{
        id: 'm1',
        term: '栓Q',
        meaning: '谢谢',
        how_to_reply: '',
        scope: { all_assistant_groups: true },
        scope_summary: '全部助手群',
        enabled: true,
        updated_at: 1,
      }],
    },
  });
  assert.equal(view.tools.meme_glossary_enabled, true);
  assert.equal(view.tools.meme_lookup_enabled, true);
  assert.deepEqual(view.memeStats, { ok: 4, empty: 1, fail: 0 });
  assert.equal(view.memes.length, 1);
  assert.equal(view.memes[0].term, '栓Q');
});

test('renderMemeToolsInto paints labels/help/toggles and quiet stats', () => {
  const els = makeMemeEls();
  renderMemeToolsInto(els, {
    ready: true,
    tools: { meme_glossary_enabled: true, meme_lookup_enabled: false, kb_search_enabled: false, kb_max_uses: 1 },
    memeStats: { ok: 5, empty: 2, fail: 1 },
  });
  assert.equal(els.memeGlossaryLabel.textContent, LLM_MEME_GLOSSARY_LABEL);
  assert.equal(els.memeLookupLabel.textContent, LLM_MEME_LOOKUP_LABEL);
  assert.equal(els.memePlaneHelp.textContent, LLM_MEME_PLANE_HELP);
  assert.equal(els.memeGlossaryHelp.textContent, LLM_MEME_GLOSSARY_HELP);
  assert.equal(els.memeLookupHelp.textContent, LLM_MEME_LOOKUP_HELP);
  assert.equal(els.memeGlossaryEnabled.checked, true);
  assert.equal(els.memeLookupEnabled.checked, false);
  assert.equal(els.memeStatsOk.textContent, '命中 5');
  assert.equal(els.memeStatsEmpty.textContent, '空 2');
  assert.equal(els.memeStatsFail.textContent, '失败 1');
  assert.match(els.memeStatsSince.textContent, /重启清零/);
});

test('renderMemesInto paints list rows and empty state', () => {
  const doc = { createElement: (tag) => new FakeElement(tag) };
  const els = makeMemeEls();
  renderMemesInto(doc, els, {
    ready: true,
    tools: normalizeTools(null),
    memeStats: normalizeMemeStats(null),
    memes: [],
    assistantGroups: [],
  });
  assert.equal(els.memeCount.textContent, '0');
  assert.equal(els.memeEmpty.textContent, LLM_MEME_EMPTY);
  assert.equal(els.memeEmpty.hidden, false);
  assert.equal(els.memeSave.textContent, '添加梗词');

  renderMemesInto(doc, els, {
    ready: true,
    tools: { meme_glossary_enabled: true, meme_lookup_enabled: true, kb_search_enabled: false, kb_max_uses: 1 },
    memeStats: { ok: 0, empty: 0, fail: 0 },
    memes: [{
      id: 'm1',
      term: '栓Q',
      meaning: '谢谢',
      how_to_reply: '回谢',
      scope: { all_assistant_groups: true },
      scope_summary: '全部助手群',
      enabled: true,
      updated_at: 1,
    }],
    assistantGroups: [{ local_id: 7, label: '测试群' }],
  }, { editingId: 'm1' });
  assert.equal(els.memeCount.textContent, '1');
  assert.equal(els.memeEmpty.hidden, true);
  assert.equal(els.memeSave.textContent, '保存修改');
  assert.equal(els.memeCancel.hidden, false);
  assert.equal(els.memeList.children.length, 1);
  assert.match(els.memeList.children[0].textContent, /栓Q/);
  assert.match(els.memeList.children[0].textContent, /怎么接：回谢/);
});

test('glossary editing is wired through the knowledge file editor', () => {
  const html = readFileSync(join(rootDir, 'src/index.html'), 'utf8');
  for (const id of [IDS.knowledgeNewGlossary, IDS.knowledgeEditor, IDS.knowledgeEditorBody, IDS.knowledgeEditorSave]) {
    assert.ok(html.includes(`id="${id}"`), `missing knowledge-file control ${id}`);
  }
  assert.equal(html.includes('id="notify-llm-meme-term"'), false);
  assert.equal(html.includes('id="notify-llm-meme-list"'), false);
  assert.ok(html.includes('value="glossary"'));
  assert.ok(html.includes('data-notify-page-link="resources/knowledge"'));
});

test('bulk paste preserves original line numbers and reports partial import results', () => {
  assert.equal(LLM_MEME_BULK_PATH, '/api/notify/llm/meme/bulk');
  const text = '\nOTBN=短释义|怎么接\n缺等号';
  assert.deepEqual(memeBulkBody({ text, scope: '1,2' }), { text, scope: '1,2' });
  assert.equal(memeBulkProblem({ text, scope: '1' }), '');
  assert.match(memeBulkProblem({ text, scope: '' }), /选择一个助手群/);
  assert.match(memeBulkProblem({ text: 'x=y\n'.repeat(101) }), /100 行/);
  assert.match(memeBulkResultText({ created: 2, updated: 1, errors: [{ line: 3, message: '缺等号' }] }), /新增 2 条 · 更新 1 条 · 1 行未导入\n第 3 行：缺等号/);
});

test('glossary rows show content, scope and enabled state without inventing usage counts', () => {
  const doc = { createElement: tag => new FakeElement(tag) };
  const els = makeMemeEls();
  const entry = normalizeMeme({ id: 'm1', term: 'OTBN', meaning: '短释义', how_to_reply:'依据当前语境', scope:{local_ids:[2]}, enabled:false });
  renderMemesInto(doc, els, { ready: true, memes: [entry] });
  assert.match(els.memeList.textContent, /OTBN.*短释义.*1 个群.*依据当前语境.*停用/);
  assert.doesNotMatch(els.memeList.textContent, /命中|使用次数|尚未命中/);
});
