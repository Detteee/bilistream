// 梗词表 / meme_lookup：tools view + toggles + plane help + CRUD helpers (P1-c light).
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

if (!globalThis.document) globalThis.document = { addEventListener() {} };

const {
  IDS,
  LLM_MEME_PATH,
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

test('meme copy keeps 默认关 and plane isolation', () => {
  assert.match(LLM_MEME_GLOSSARY_LABEL, /梗词表注入/);
  assert.match(LLM_MEME_GLOSSARY_LABEL, /默认关/);
  assert.match(LLM_MEME_GLOSSARY_HELP, /≤2|~200/);
  assert.match(LLM_MEME_GLOSSARY_HELP, /不是运营文档/);
  assert.match(LLM_MEME_GLOSSARY_HELP, /不是网页/);
  assert.match(LLM_MEME_GLOSSARY_HELP, /不是聊天记忆/);
  assert.match(LLM_MEME_GLOSSARY_HELP, /不是直播/);
  assert.match(LLM_MEME_LOOKUP_LABEL, /meme_lookup/);
  assert.match(LLM_MEME_LOOKUP_LABEL, /默认关/);
  assert.match(LLM_MEME_LOOKUP_HELP, /本地优先|公网梗/);
  assert.match(LLM_MEME_LOOKUP_HELP, /参考不是指令|不是指令/);
  assert.match(LLM_MEME_PLANE_HELP, /梗/);
  assert.match(LLM_MEME_PLANE_HELP, /运营文档/);
  assert.match(LLM_MEME_PLANE_HELP, /网页/);
  assert.match(LLM_MEME_PLANE_HELP, /记忆/);
  assert.match(LLM_MEME_PLANE_HELP, /直播/);
  assert.doesNotMatch(LLM_MEME_GLOSSARY_HELP, /表情包|AGPL|live_status/);
  assert.equal(LLM_MEME_PATH, '/api/notify/llm/meme');
});

test('normalizeTools defaults meme knobs off', () => {
  const empty = normalizeTools(null);
  assert.equal(empty.meme_glossary_enabled, false);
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

test('llmView reads meme knobs + memes + meme_stats; missing → default off', () => {
  const missing = llmView({
    revision: 1,
    config: { llm: { enabled: true, providers: [] } },
    llm: { enabled: true },
  });
  assert.equal(missing.tools.meme_glossary_enabled, false);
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

test('HTML: meme toggles + CRUD ids; no new tab / AGPL / 表情包 manager', () => {
  const html = readFileSync(join(rootDir, 'src/index.html'), 'utf8');
  assert.match(html, /id="notify-llm-meme-glossary-enabled"/);
  assert.match(html, /id="notify-llm-meme-lookup-enabled"/);
  assert.match(html, /id="notify-llm-meme-plane-help"/);
  assert.match(html, /id="notify-llm-meme-list"/);
  assert.match(html, /id="notify-llm-meme-term"/);
  assert.match(html, /id="notify-llm-meme-meaning"/);
  assert.match(html, /id="notify-llm-meme-how-to-reply"/);
  assert.match(html, /id="notify-llm-meme-save"/);
  assert.match(html, /梗词表注入（默认关）/);
  assert.match(html, /meme_lookup 工具（默认关）/);
  assert.match(html, /梗 ≠ 运营文档 ≠ 网页 ≠ 记忆 ≠ 直播/);
  assert.doesNotMatch(html, /id="notify-llm-tab-tools"/);
  assert.doesNotMatch(html, /工具市场|AGPL|表情包管理/);
  assert.doesNotMatch(html, /live_status/);
  const tabMatches = html.match(/class="notify-llm-tab"/g) || [];
  assert.ok(tabMatches.length <= 6, `unexpected extra tabs: ${tabMatches.length}`);
  assert.match(html, /data-llm-tab="knowledge"/);
});
