// 联网搜索多源、知识库与开播通知：渲染、三态密钥、脏标记、409/400 与客户端校验。
import test from 'node:test';
import assert from 'node:assert/strict';
import { installSharedFixture } from './shared-settings-fixture.mjs';
import { readFile } from 'node:fs/promises';

if (!globalThis.document) globalThis.document = { addEventListener() {} };

const { createLlmPanel } = await import('../src/js/notify-llm-forms.js');
const {
  IDS,
  LLM_KNOWLEDGE_REJECT,
  LLM_SEARCH_KINDS,
  LLM_SEARCH_PATH,
  LLM_SEARCH_TEST_PATH,
  LLM_SEARCH_AGGREGATE_HELP,
  LLM_SEARCH_PRIORITY_HELP,
  LLM_SEARCH_ROLE_PRIOR_TITLE,
  knowledgeClientReject,
  knowledgeScopeQuery,
  llmElements,
  moveSearchProviderInList,
  normalizeAssistantGroups,
  normalizeKnowledgeDocs,
  normalizeSearch,
  searchActiveIndex,
  searchDirty,
  searchErrorMessage,
  searchFromResponse,
  searchPatch,
  searchProviderPayload,
  searchProviderRole,
  searchProviderPlan,
} = await import('../src/js/notify-llm-view.js');

class FakeElement {
  constructor(tagName) {
    this.tagName = String(tagName).toUpperCase();
    this.children = [];
    this.listeners = new Map();
    this.dataset = {};
    this.attributes = {};
    this.className = '';
    this.id = '';
    this.value = '';
    this.hidden = false;
    this.disabled = false;
    this.selected = false;
    this.checked = false;
    this.files = null;
    this.type = '';
    this.title = '';
    this.placeholder = '';
    this.name = '';
    this._text = '';
  }

  set textContent(value) { this._text = String(value ?? ''); this.children = []; }
  get textContent() { return this._text + this.children.map(child => child.textContent).join(''); }
  get firstChild() { return this.children[0] || null; }
  get lastChild() { return this.children[this.children.length - 1] || null; }
  append(...nodes) {
    for (const node of nodes) {
      if (typeof node === 'string') { this._text += node; continue; }
      if (node) this.children.push(node);
    }
  }
  appendChild(node) { this.children.push(node); return node; }
  replaceChildren(...nodes) { this.children = []; this._text = ''; this.append(...nodes); }
  remove() {
    const parent = this.parentNode;
    if (parent) parent.children = parent.children.filter(child => child !== this);
  }
  setAttribute(name, value) { this.attributes[name] = String(value); }
  getAttribute(name) { return this.attributes[name]; }
  removeAttribute(name) { delete this.attributes[name]; }
  addEventListener(type, listener) { this.listeners.set(type, listener); }
  removeEventListener(type) { this.listeners.delete(type); }
  dispatch(type) { return this.listeners.get(type)?.(); }
  click() { return this.dispatch('click'); }
  focus() {}
  select() {}
  querySelector(selector) {
    for (const child of this.children) {
      if (child.tagName.toLowerCase() === selector) return child;
      const found = child.querySelector(selector);
      if (found) return found;
    }
    return null;
  }
  closest(selector) {
    if (selector.startsWith('.') && this.className.split(/\s+/).includes(selector.slice(1))) return this;
    return this.parentNode?.closest?.(selector) || null;
  }
}

function makeDocument() {
  const nodes = new Map();
  const created = [];
  const doc = {
    body: new FakeElement('body'),
    createElement(tag) {
      const element = new FakeElement(tag);
      created.push(element);
      return element;
    },
    createTextNode: text => Object.assign(new FakeElement('#text'), { _text: String(text) }),
    getElementById(id) {
      return created.findLast(element => element.id === id) || nodes.get(id) || null;
    },
    querySelectorAll: () => [],
    addEventListener() {},
    removeEventListener() {},
  };
  for (const id of Object.values(IDS)) {
    if (!id) continue;
    const element = new FakeElement('div');
    element.id = id;
    element.parentNode = doc.body;
    nodes.set(id, element);
  }
  doc.body.closest = () => null;
  return doc;
}

function jsonResponse(status, payload) {
  return { status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(payload) };
}

const EXA = {
  enabled: true,
  active_id: 's1',
  max_uses: 2,
  providers: [{ id: 's1', name: 'Exa', kind: 'exa', base_url: '', enabled: true, key_set: true }],
};

const MULTI = {
  enabled: true,
  active_id: 's2',
  max_uses: 2,
  providers: [
    { id: 's1', name: '示例源 001', kind: 'bing', enabled: true, key_set: false },
    { id: 's2', name: '示例源 002', kind: 'exa', enabled: true, key_set: true },
    { id: 's3', name: '示例源 003', kind: 'duckduckgo', enabled: true, key_set: false },
    { id: 's4', name: '示例源 004', kind: 'tavily', enabled: true, key_set: false },
    { id: 's5', name: '示例源 005', kind: 'brave', enabled: false, key_set: true },
  ],
};

function renderedRoles(doc, ids = MULTI.providers.map(p => p.id)) {
  return ids.map(id => doc.getElementById(`notify-llm-search-provider-card-${id}`)
    .children[0].children[0].children.find(child => child.dataset.role).textContent);
}

function notifyData(search, llm = {}, extra = {}) {
  const data = {
    revision: 11,
    secret_revision: 4,
    config: { llm: { enabled: true, search, ...llm } },
    llm: { search, knowledge: extra.knowledge || [] },
    groups: extra.groups || [],
  };
  if (Object.hasOwn(extra, 'localProbe')) {
    if (extra.localProbe != null) data.local_probe = extra.localProbe;
  } else {
    // 本机测试快照与回读搜索配置一致，避免把「本机可写」当成「本机可测」。
    data.local_probe = { providers: [], search, decide: null };
  }
  return data;
}

function searchResponse(body, previous) {
  const next = {
    enabled: body.enabled,
    mode: body.mode ?? previous.mode ?? 'priority',
    active_id: body.active_id,
    max_uses: body.max_uses,
    providers: (body.providers || []).map((p, index) => ({
      id: p.id || `s${index + 1}`,
      name: p.name,
      kind: p.kind,
      base_url: p.base_url || '',
      enabled: p.enabled !== false,
      key_set: Object.prototype.hasOwnProperty.call(p, 'api_key')
        ? String(p.api_key || '').trim() !== ''
        : (previous.providers.find(row => row.id === p.id)?.key_set === true),
    })),
  };
  return next;
}

async function withPanel(search, run, options = {}) {
  const doc = makeDocument();
  const previousDocument = globalThis.document;
  const previousFetch = globalThis.fetch;
  const previousWindow = globalThis.window;
  const calls = [];
  const state = { reloads: 0, search, llm: { enabled: true, search, ...(options.llm || {}) } };
  globalThis.document = doc;
  globalThis.window = { confirm: () => true };
  globalThis.fetch = async (url, request = {}) => {
    const body = request.body && typeof request.body === 'string' ? JSON.parse(request.body) : {};
    calls.push({ url: String(url), body, raw: request });
    if (options.respond) return options.respond(body, state.search, String(url));
    if (String(url).endsWith('/api/notify/llm/search')) {
      state.search = searchResponse(body, state.search);
      return jsonResponse(200, {
        success: true,
        data: { revision: 12, secret_revision: 5, search: state.search },
      });
    }
    state.llm = { ...state.llm, ...(body.config?.llm || {}) };
    return jsonResponse(200, {
      success: true,
      data: {
        revision: 13,
        secret_revision: 5,
        config: { llm: state.llm },
        llm: { search: state.search, knowledge: [] },
      },
    });
  };
  const panel = createLlmPanel({ onReload: async () => {
    state.reloads += 1;
    await options.onReload?.(panel, state);
  } });
  installSharedFixture(panel);
  panel.wire();
  panel.status({ openid_writer: { node_id: 'local', is_local: true } });
  panel.update(notifyData(search, options.llm, options.extra || {}));
  try {
    await run({ doc, panel, els: llmElements(doc), calls, state });
  } finally {
    globalThis.document = previousDocument;
    globalThis.fetch = previousFetch;
    if (previousWindow === undefined) delete globalThis.window;
    else globalThis.window = previousWindow;
  }
}

test('normalizeSearch：仅使用当前多源格式，旧单后端不恢复为可用源', () => {
  const multi = normalizeSearch(EXA);
  assert.equal(multi.enabled, true);
  assert.equal(multi.mode, 'priority');
  assert.equal(multi.active_id, 's1');
  assert.equal(multi.providers.length, 1);
  assert.equal(multi.providers[0].kind, 'exa');
  assert.equal(multi.providers[0].key_set, true);

  const legacy = normalizeSearch({ enabled: true, backend: 'tavily', endpoint: 'https://x', max_uses: 3, key_set: true });
  assert.deepEqual(legacy.providers, []);
  assert.equal(legacy.active_id, '');
  assert.equal(legacy.max_uses, 3);
  assert.equal(legacy.mode, 'priority');

  const off = normalizeSearch({ enabled: false, backend: 'off' });
  assert.deepEqual(off.providers, []);
  assert.ok(LLM_SEARCH_KINDS.includes('serper'));
  assert.ok(LLM_SEARCH_KINDS.includes('exa'));
});

test('模式归一化与 API 回读：旧响应和未知值用优先级，aggregate 保留', () => {
  for (const mode of [undefined, null, '', 'unknown']) {
    assert.equal(normalizeSearch({ ...EXA, mode }).mode, 'priority');
  }
  const saved = searchFromResponse({ data: { search: { ...EXA, mode: 'aggregate' }, revision: 12, secret_revision: 5 } });
  assert.equal(saved.search.mode, 'aggregate');
  assert.equal(saved.revision, 12);
  assert.equal(searchPatch({ search: saved.search }, { enabled: true }).mode, 'aggregate');
});

test('渲染：开关、次数与搜索源卡片来自 view', async () => {
  await withPanel(EXA, async ({ els, doc }) => {
    assert.equal(els.searchEnabled.checked, true);
    assert.equal(els.searchMode.value, 'priority');
    assert.equal(els.searchModeHelp.textContent, LLM_SEARCH_PRIORITY_HELP);
    assert.equal(els.searchUses.value, '2');
    assert.equal(els.searchProviderCount.textContent, '1 / 8');
    assert.equal(els.searchProviderEmpty.hidden, true);
    const card = doc.getElementById('notify-llm-search-provider-card-s1');
    assert.ok(card, '应渲染 Exa 搜索源卡片');
    assert.match(card.textContent, /Exa/);
  });
});

test('脏标记：改次数提示未保存，保存成功后采纳新 revision', async () => {
  await withPanel(EXA, async ({ panel, els, calls }) => {
    els.searchUses.value = '3';
    els.searchUses.dispatch('input');
    assert.equal(els.searchResult.textContent, '有未保存的改动');

    await els.searchSave.click();
    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, LLM_SEARCH_PATH);
    assert.equal(calls[0].body.enabled, true);
    assert.equal(calls[0].body.mode, 'priority');
    assert.equal(calls[0].body.active_id, 's1');
    assert.equal(calls[0].body.max_uses, 3);
    assert.equal(calls[0].body.providers[0].kind, 'exa');
    assert.equal('api_key' in calls[0].body.providers[0], false, '没输入密钥时不该出现 api_key');
    assert.equal(els.searchResult.textContent, '已保存');
    assert.equal(panel.state.view.revision, 12);
    assert.equal(panel.state.view.secretRevision, 5);
  });
});

test('三态密钥：编辑搜索源输入值后保存替换', async () => {
  const unpaid = {
    ...EXA,
    providers: [{ ...EXA.providers[0], key_set: false }],
  };
  await withPanel(unpaid, async ({ panel, els, calls, doc }) => {
    const edit = doc.getElementById('notify-llm-search-provider-edit-s1');
    assert.ok(edit);
    edit.click();
    const keyInput = doc.getElementById('notify-llm-search-provider-key-s1');
    assert.ok(keyInput);
    keyInput.value = '  sk-new  ';
    const apply = doc.getElementById('notify-llm-search-provider-apply-s1');
    apply.click();
    await els.searchSave.click();
    assert.equal(calls[0].body.providers[0].api_key, 'sk-new');
    assert.equal(panel.state.view.search.providers[0].key_set, true);
  });
});

test('三态密钥：清除已保存密钥提交空串', async () => {
  await withPanel(EXA, async ({ panel, els, calls, doc }) => {
    doc.getElementById('notify-llm-search-provider-edit-s1').click();
    doc.getElementById('notify-llm-search-provider-clear-key-s1').click();
    doc.getElementById('notify-llm-search-provider-apply-s1').click();
    await els.searchSave.click();
    assert.equal(calls[0].body.providers[0].api_key, '');
    assert.equal(panel.state.view.search.providers[0].key_set, false);
  });
});

test('409：提示设置被其他窗口改动，并触发重新读取', async () => {
  await withPanel(EXA, async ({ els, state }) => {
    await els.searchSave.click();
    assert.equal(els.searchError.textContent, '设置已被其他窗口改动，请重试');
    assert.equal(els.searchError.hidden, false);
    assert.equal(state.reloads, 1);
  }, {
    respond: () => jsonResponse(409, {
      success: false,
      data: { code: 'revision_conflict', current_revision: 99 },
    }),
  });
});

test('searchPatch：providers 三态密钥与 revision', () => {
  const view = { revision: 7, secretRevision: 2, search: EXA };
  const keep = searchPatch(view, {
    enabled: true,
    activeId: 's1',
    maxUses: '',
    providers: EXA.providers,
    keys: new Map(),
  });
  assert.deepEqual(keep, {
    expected_revision: 7,
    expected_secret_revision: 2,
    enabled: true,
    mode: 'priority',
    active_id: 's1',
    max_uses: 2,
    providers: [{
      id: 's1', name: 'Exa', kind: 'exa', base_url: '', enabled: true,
    }],
  });
  assert.equal('api_key' in keep.providers[0], false);

  const keys = new Map([['s1', ' sk-1 ']]);
  assert.equal(searchPatch(view, { enabled: true, providers: EXA.providers, keys }).providers[0].api_key, 'sk-1');
  keys.set('s1', null);
  assert.equal(searchPatch(view, { enabled: true, providers: EXA.providers, keys }).providers[0].api_key, '');
  assert.equal(
    'expected_secret_revision' in searchPatch({ revision: 7, secretRevision: null, search: EXA }, { enabled: true, providers: EXA.providers }),
    false,
  );
});

test('searchDirty 与 searchErrorMessage 的边界', () => {
  const form = {
    enabled: true,
    activeId: 's1',
    maxUses: '2',
    providers: EXA.providers,
    keys: new Map(),
  };
  assert.equal(searchDirty(EXA, form), false);
  assert.equal(searchDirty(EXA, { ...form, maxUses: '3' }), true);
  assert.equal(searchDirty(EXA, { ...form, enabled: false }), true);
  assert.equal(searchDirty(EXA, { ...form, mode: 'aggregate' }), true);
  assert.equal(searchDirty(EXA, { ...form, keys: new Map([['s1', 'k']]) }), true);
  assert.equal(searchErrorMessage({ status: 409 }), '设置已被其他窗口改动，请重试');
  assert.equal(searchErrorMessage({}), '保存失败，请稍后重试。');
  assert.equal(searchProviderPayload({ id: 's1', name: 'X', kind: 'bing', enabled: true }, undefined).kind, 'bing');
});


test('首次添加：切换搜索类型会即时开/关密钥栏', async () => {
  await withPanel({ enabled: true, active_id: '', max_uses: 2, providers: [] }, async ({ doc, panel, els }) => {
    assert.equal(els.searchProviderAdd.disabled, false);
    els.searchProviderAdd.click();
    assert.equal(panel.state.editingSearchProvider, '__new_search__');
    const kind = doc.getElementById('notify-llm-search-provider-kind-__new_search__');
    const keyInput = doc.getElementById('notify-llm-search-provider-key-__new_search__');
    const keyHint = doc.getElementById('notify-llm-search-provider-key-hint-__new_search__');
    const name = doc.getElementById('notify-llm-search-provider-name-__new_search__');
    assert.ok(kind && keyInput && keyHint && name);
    assert.equal(kind.value, 'bing');
    assert.equal(keyInput.disabled, true, '默认 Bing 免 Key，密钥栏应禁用');
    assert.match(keyHint.textContent, /无需密钥/);

    kind.value = 'tavily';
    kind.dispatch('change');
    assert.equal(keyInput.disabled, false, '切到 Tavily 后应能输入 API Key');
    assert.match(keyHint.textContent, /未配置密钥/);
    assert.equal(name.value, 'Tavily', '名称仍是默认标签时应跟着类型走');

    keyInput.value = 'tvly-test';
    kind.value = 'bing';
    kind.dispatch('change');
    assert.equal(keyInput.disabled, true, '切回免 Key 源应再次禁用');
    assert.match(keyHint.textContent, /无需密钥/);
    assert.equal(name.value, 'Bing');

    kind.value = 'brave';
    kind.dispatch('change');
    assert.equal(keyInput.disabled, false);
    assert.equal(name.value, 'Brave');
  });
});

test('多源启用：两个 enabled 源一并保存，单选只改 active_id', async () => {
  const two = {
    enabled: true,
    active_id: 's1',
    max_uses: 2,
    providers: [
      { id: 's1', name: 'Bing', kind: 'bing', base_url: '', enabled: true, key_set: false },
      { id: 's2', name: 'Exa', kind: 'exa', base_url: '', enabled: false, key_set: true },
    ],
  };
  await withPanel(two, async ({ doc, panel, els, calls }) => {
    const card1 = doc.getElementById('notify-llm-search-provider-card-s1');
    const card2 = doc.getElementById('notify-llm-search-provider-card-s2');
    assert.match(card1.textContent, /当前/);
    assert.match(card2.textContent, /未启用/);

    // Enable s2 via editor → Apply → Save
    doc.getElementById('notify-llm-search-provider-edit-s2').click();
    const enabled = doc.getElementById('notify-llm-search-provider-enabled-s2');
    assert.equal(enabled.checked, false);
    enabled.checked = true;
    doc.getElementById('notify-llm-search-provider-apply-s2').click();
    assert.equal(panel.state.editingSearchProvider, null);
    assert.equal(panel.state.searchProviderDraft.find(p => p.id === 's2').enabled, true);
    assert.match(doc.getElementById('notify-llm-search-provider-card-s2').textContent, /备用/, '就绪且非当前 → 备用');

    // Switch active to s2; s1 should remain enabled
    doc.getElementById('notify-llm-search-active-s2').checked = true;
    doc.getElementById('notify-llm-search-active-s2').dispatch('change');
    await els.searchSave.click();
    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, LLM_SEARCH_PATH);
    assert.equal(calls[0].body.active_id, 's2');
    assert.equal(calls[0].body.providers.length, 2);
    assert.equal(calls[0].body.providers[0].enabled, true, 's1 stays enabled');
    assert.equal(calls[0].body.providers[1].enabled, true, 's2 enabled persists');
    assert.equal(calls[0].body.providers[1].kind, 'exa');
  });
});

test('编辑中不能再点添加；完成后再添加（非 bug，防并发草稿）', async () => {
  await withPanel(EXA, async ({ doc, panel, els }) => {
    els.searchProviderAdd.click();
    assert.equal(panel.state.editingSearchProvider, '__new_search__');
    assert.equal(els.searchProviderAdd.disabled, true, '编辑未完成时 Add 应禁用');
    assert.equal(els.searchSave.disabled, true, '编辑未完成时 Save 应禁用');
    doc.getElementById('notify-llm-search-provider-cancel-__new_search__').click();
    assert.equal(panel.state.editingSearchProvider, null);
    assert.equal(els.searchProviderAdd.disabled, false);
  });
});

test('HTML 搜索控件关联模式与预算帮助，单源测试文案明确', async () => {
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  assert.match(html, /id="notify-llm-search-mode" aria-describedby="notify-llm-search-mode-help"/);
  assert.match(html, /<option value="priority">按优先级<\/option>/);
  assert.match(html, /<option value="aggregate">多源聚合<\/option>/);
  assert.match(html, /id="notify-llm-search-budget-help"/);
  assert.match(html, /测试只查询选中的单个源/);
  assert.match(html, /先点「完成」/);
  assert.match(LLM_SEARCH_PRIORITY_HELP, /列表顺序是优先级/);
});

test('知识库：normalize / reject / scope 查询', () => {
  const docs = normalizeKnowledgeDocs([
    { id: 'd1', title: 'A', filename: 'a.md', bytes: 12, chunk_count: 1, scope: { all_assistant_groups: true }, scope_summary: '全部助手群' },
  ]);
  assert.equal(docs[0].id, 'd1');
  assert.equal(docs[0].scope.all_assistant_groups, true);
  assert.equal(knowledgeClientReject(null), LLM_KNOWLEDGE_REJECT);
  assert.equal(knowledgeClientReject({ name: 'x.pdf', size: 10 }), LLM_KNOWLEDGE_REJECT);
  assert.equal(knowledgeClientReject({ name: 'x.md', size: 513 * 1024 }), LLM_KNOWLEDGE_REJECT);
  assert.equal(knowledgeClientReject({ name: 'x.md', size: 100 }), '');
  assert.equal(knowledgeScopeQuery(true, [1, 2]), 'all');
  assert.equal(knowledgeScopeQuery(false, [1, 2]), '1,2');
  assert.throws(() => knowledgeScopeQuery(false, []), /至少选择/);
  assert.throws(() => knowledgeScopeQuery(false, [0]), /无效/);
  assert.throws(() => knowledgeScopeQuery(false, ['oops', 1]), /无效/);
});

test('知识库范围：只列 assistant && enabled && present && active 的群', () => {
  const rows = normalizeAssistantGroups([
    { local_id: 1, name: '全开', assistant: true, enabled: true, present: true, active: true },
    { local_id: 2, name: '未开助手', assistant: false, enabled: true, present: true, active: true },
    { local_id: 3, name: '未开通知', assistant: true, enabled: false, present: true, active: true },
    { local_id: 4, name: '不在群', assistant: true, enabled: true, present: false, active: true },
    { local_id: 5, name: '失活', assistant: true, enabled: true, present: true, active: false },
    { local_id: 6, name: '缺字段', assistant: true },
  ]);
  assert.deepEqual(rows.map(row => row.local_id), [1]);
  assert.equal(rows[0].label, '全开');
});

test('删除搜索源：取消确认不删，确认后从草稿去掉', async () => {
  let confirmed = false;
  await withPanel(EXA, async ({ doc, panel, els }) => {
    globalThis.window.confirm = () => confirmed;
    assert.ok(doc.getElementById('notify-llm-search-provider-delete-s1'));
    doc.getElementById('notify-llm-search-provider-delete-s1').click();
    assert.equal(panel.state.searchProviderDraft?.length ?? 1, 1, '取消确认时草稿行还在');
    assert.equal(els.searchProviderList.children.length, 1, '取消确认时列表仍有一张卡');

    confirmed = true;
    doc.getElementById('notify-llm-search-provider-delete-s1').click();
    assert.equal(panel.state.searchProviderDraft.length, 0, '确认后草稿应清空');
    assert.equal(els.searchProviderList.children.length, 0, '确认后列表应空');
    assert.equal(els.searchProviderEmpty.hidden, false);
    assert.equal(els.searchResult.textContent, '有未保存的改动');
  });
});

test('知识库：空列表文案与 HTML 骨架', async () => {
  await withPanel(EXA, async ({ els }) => {
    assert.equal(els.knowledgeEmpty.hidden, false);
    assert.match(els.knowledgeEmpty.textContent, /还没有(?:上传的)?文档/);
    assert.equal(els.knowledgeCount.textContent, '0 份文档 · 0 个知识包');
  });
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  for (const id of [
    'notify-llm-search-title', 'notify-llm-search-enabled', 'notify-llm-search-mode', 'notify-llm-search-uses',
    'notify-llm-search-provider-list', 'notify-llm-search-provider-add',
    'notify-llm-search-save', 'notify-llm-search-test', 'notify-llm-search-error',
    'notify-llm-knowledge-title', 'notify-llm-knowledge-list', 'notify-llm-knowledge-empty',
    'notify-llm-knowledge-file', 'notify-llm-knowledge-upload', 'notify-llm-knowledge-scope-all',
    'notify-llm-knowledge-editor-body', 'notify-llm-knowledge-section-help',
    'notify-llm-comment-live', 'notify-llm-comment-grace',
  ]) {
    assert.match(html, new RegExp(`id="${id}"`), `页面里必须有 #${id}`);
  }
  assert.match(html, /密钥只写不读，与中转提供商相同/);
  assert.ok(html.includes('上传已有文档'));
  assert.ok(html.includes('回话可按需查找、优先摘录或关闭'));
  assert.match(html, /全部助手群/);
  assert.match(html, /还没有(?:上传的)?文档/);
  const page = html.indexOf('id="notify-llm-panel-knowledge"');
  const search = html.indexOf('id="notify-llm-search-title"');
  const knowledge = html.indexOf('id="notify-llm-knowledge-title"');
  const next = html.indexOf('id="notify-llm-panel-channels"');
  assert.ok(page < knowledge && knowledge < search && search < next, '知识库在前、联网搜索在后、都在「知识与梗」页签内');
});

// ---------- 搜索源优先级 ↑↓ / 备用·前序 ----------

test('searchProviderRole：备用仅 after active；前序 before；不回绕', () => {
  const rows = [
    { id: 's1', name: 'A', kind: 'bing', enabled: true, key_set: false },
    { id: 's2', name: 'B', kind: 'exa', enabled: true, key_set: true },
    { id: 's3', name: 'C', kind: 'brave', enabled: true, key_set: true },
    { id: 's4', name: 'D', kind: 'tavily', enabled: false, key_set: true },
  ];
  const plan = searchProviderPlan(rows, 's2', 'priority', 2);
  assert.equal(searchActiveIndex(rows, 's2'), 1);
  assert.equal(searchProviderRole(rows[0], 0, plan).text, '前序');
  assert.equal(searchProviderRole(rows[0], 0, plan).title, LLM_SEARCH_ROLE_PRIOR_TITLE);
  assert.equal(searchProviderRole(rows[1], 1, plan).text, '当前');
  assert.equal(searchProviderRole(rows[2], 2, plan).text, '备用');
  assert.equal(searchProviderRole(rows[2], 2, plan).role, 'standby');
  assert.equal(searchProviderRole(rows[3], 3, plan).text, '未启用');
  // ready-before must NEVER be labeled 备用
  assert.notEqual(searchProviderRole(rows[0], 0, plan).text, '备用');
});

test('聚合计划：选中的主源在中间，第二家可在前方；次数 1 只选主源', () => {
  const { providers } = MULTI;
  assert.deepEqual(searchProviderPlan(providers, 's2', 'aggregate', 2).selected, [1, 0]);
  assert.deepEqual(searchProviderPlan(providers, 's2', 'aggregate', 3).selected, [1, 0]);
  assert.deepEqual(searchProviderPlan(providers, 's2', 'aggregate', 1).selected, [1]);
  for (const activeId of ['s4', 's5', 'missing', '']) {
    assert.equal(searchActiveIndex(providers, activeId), 0, '未就绪或不存在的主源回退首个就绪源');
    assert.deepEqual(searchProviderPlan(providers, activeId, 'aggregate', 2).selected, [0, 1]);
  }
  const notReady = providers.slice(3);
  assert.equal(searchActiveIndex(notReady, 's4'), -1);
  assert.deepEqual(searchProviderPlan(notReady, 's4', 'aggregate', 2).selected, []);
  assert.deepEqual(searchProviderPlan([providers[0]], 's1', 'aggregate', 2).selected, [0]);
});

test('模式切换、次数、主源和重排即时刷新参与标签；保存并回读模式', async () => {
  await withPanel(MULTI, async ({ doc, els, panel, calls }) => {
    assert.deepEqual(renderedRoles(doc), ['前序', '当前', '备用', '缺密钥', '未启用']);
    els.searchMode.value = 'aggregate';
    els.searchMode.dispatch('change');
    assert.equal(els.searchModeHelp.textContent, LLM_SEARCH_AGGREGATE_HELP);
    assert.deepEqual(renderedRoles(doc), ['参与聚合', '聚合主源', '候选', '缺密钥', '未启用']);
    assert.equal(els.searchResult.textContent, '有未保存的改动');

    els.searchUses.value = '1';
    els.searchUses.dispatch('input');
    assert.deepEqual(renderedRoles(doc), ['候选', '聚合主源', '候选', '缺密钥', '未启用']);
    els.searchUses.value = '3';
    els.searchUses.dispatch('input');
    doc.getElementById('notify-llm-search-active-s3').dispatch('change');
    assert.deepEqual(renderedRoles(doc), ['参与聚合', '候选', '聚合主源', '缺密钥', '未启用']);
    doc.getElementById('notify-llm-search-provider-down-s1').click();
    assert.deepEqual(renderedRoles(doc), ['候选', '参与聚合', '聚合主源', '缺密钥', '未启用']);

    await els.searchSave.click();
    assert.equal(calls.length, 1);
    assert.equal(calls[0].body.mode, 'aggregate');
    assert.equal(calls[0].body.active_id, 's3');
    assert.equal(calls[0].body.max_uses, 3);
    assert.deepEqual(calls[0].body.providers.map(p => p.id), ['s2', 's1', 's3', 's4', 's5']);
    assert.equal(panel.state.view.search.mode, 'aggregate');
    assert.equal(els.searchMode.value, 'aggregate');
    assert.equal(els.searchResult.textContent, '已保存');
    assert.deepEqual(renderedRoles(doc), ['候选', '参与聚合', '聚合主源', '缺密钥', '未启用']);

    els.searchMode.value = 'priority';
    els.searchMode.dispatch('change');
    assert.deepEqual(renderedRoles(doc), ['前序', '前序', '当前', '缺密钥', '未启用']);
  });
});

test('未就绪主源回退标签正确，密钥草稿改变就绪状态，编辑期间锁定模式与次数', async () => {
  await withPanel({ ...MULTI, mode: 'aggregate', active_id: 's4' }, async ({ doc, els }) => {
    assert.deepEqual(renderedRoles(doc), ['聚合主源', '参与聚合', '候选', '缺密钥', '未启用']);
    doc.getElementById('notify-llm-search-provider-edit-s4').click();
    assert.equal(els.searchMode.disabled, true);
    assert.equal(els.searchUses.disabled, true);
    assert.match(doc.getElementById('notify-llm-search-provider-card-s4').textContent, /最多两源并行/);
    doc.getElementById('notify-llm-search-provider-key-s4').value = 'fixture-key';
    doc.getElementById('notify-llm-search-provider-apply-s4').click();
    assert.equal(els.searchMode.disabled, false);
    assert.deepEqual(renderedRoles(doc), ['参与聚合', '候选', '候选', '聚合主源', '未启用']);
  });
  await withPanel({ ...MULTI, mode: 'aggregate' }, async ({ doc }) => {
    doc.getElementById('notify-llm-search-provider-edit-s2').click();
    doc.getElementById('notify-llm-search-provider-clear-key-s2').click();
    doc.getElementById('notify-llm-search-provider-apply-s2').click();
    assert.deepEqual(renderedRoles(doc), ['聚合主源', '缺密钥', '参与聚合', '缺密钥', '未启用']);
  });
});

test('聚合模式仍只测试选中源，测试期间禁用模式控件', async () => {
  let finish;
  await withPanel({ ...MULTI, mode: 'aggregate' }, async ({ els, calls }) => {
    const pending = els.searchTest.click();
    assert.equal(els.searchMode.disabled, true);
    assert.equal(els.searchUses.disabled, true);
    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, LLM_SEARCH_TEST_PATH);
    assert.deepEqual(calls[0].body, { id: 's2', kind: 'exa' });
    finish(jsonResponse(200, { success: true, data: { backend: 'Exa', hits: 1, titles: ['示例结果'], query: '示例查询', elapsed_ms: 2 } }));
    await pending;
    assert.equal(els.searchMode.disabled, false);
    assert.match(els.searchTestResult.textContent, /单源测试/);
    assert.equal(els.searchMode.value, 'aggregate');
  }, { respond: () => new Promise(resolve => { finish = resolve; }) });
});

test('409 重新加载后保留模式、次数、顺序和密钥草稿，显式重试用新 revision', async () => {
  let attempts = 0;
  await withPanel(MULTI, async ({ doc, els, calls, panel, state }) => {
    els.searchMode.value = 'aggregate';
    els.searchMode.dispatch('change');
    els.searchUses.value = '1';
    els.searchUses.dispatch('input');
    doc.getElementById('notify-llm-search-provider-down-s1').click();
    doc.getElementById('notify-llm-search-provider-edit-s4').click();
    doc.getElementById('notify-llm-search-provider-key-s4').value = 'fixture-retry-key';
    doc.getElementById('notify-llm-search-provider-apply-s4').click();
    doc.getElementById('notify-llm-search-active-s4').dispatch('change');

    await els.searchSave.click();
    assert.equal(state.reloads, 1);
    assert.equal(els.searchMode.value, 'aggregate');
    assert.equal(els.searchUses.value, '1');
    assert.equal(els.searchResult.textContent, '有未保存的改动');
    assert.equal(els.searchError.hidden, false);
    assert.equal(panel.state.view.revision, 99);
    assert.deepEqual(renderedRoles(doc), ['候选', '候选', '候选', '聚合主源', '未启用']);
    await els.searchSave.click();
    assert.equal(calls[1].body.expected_revision, 99);
    assert.equal(calls[1].body.expected_secret_revision, 8);
    assert.equal(calls[1].body.mode, 'aggregate');
    assert.equal(calls[1].body.max_uses, 1);
    assert.equal(calls[1].body.active_id, 's4');
    assert.deepEqual(calls[1].body.providers.map(p => p.id), ['s2', 's1', 's3', 's4', 's5']);
    assert.equal(calls[1].body.providers.find(p => p.id === 's4').api_key, 'fixture-retry-key');
    assert.equal(els.searchResult.textContent, '已保存');
  }, {
    onReload: panel => panel.update({ ...notifyData(MULTI), revision: 99, secret_revision: 8 }),
    respond: (body, previous) => ++attempts === 1
      ? jsonResponse(409, { success: false, data: { code: 'revision_conflict', current_revision: 99 } })
      : jsonResponse(200, { success: true, data: { revision: 100, secret_revision: 9, search: searchResponse(body, previous) } }),
  });
});

test('moveSearchProviderInList：id 稳定换位；越界 null', () => {
  const rows = [
    { id: 's1', name: 'A', kind: 'bing', enabled: true, key_set: false },
    { id: 's2', name: 'B', kind: 'exa', enabled: true, key_set: true },
    { id: 's3', name: 'C', kind: 'brave', enabled: true, key_set: true },
  ];
  const down = moveSearchProviderInList(rows, 's1', 1);
  assert.deepEqual(down.map(r => r.id), ['s2', 's1', 's3']);
  assert.equal(down[1].name, 'A');
  assert.equal(down[1].kind, 'bing');
  assert.equal(moveSearchProviderInList(rows, 's1', -1), null);
  assert.equal(moveSearchProviderInList(rows, 's3', 1), null);
  assert.equal(moveSearchProviderInList(rows, 'missing', 1), null);
  // original untouched
  assert.deepEqual(rows.map(r => r.id), ['s1', 's2', 's3']);
});

test('↑↓ 重排：改 providers 序 + dirty；保存 payload 保留 id/key_set', async () => {
  const three = {
    enabled: true,
    active_id: 's1',
    max_uses: 2,
    providers: [
      { id: 's1', name: 'Bing', kind: 'bing', base_url: '', enabled: true, key_set: false },
      { id: 's2', name: 'Exa', kind: 'exa', base_url: '', enabled: true, key_set: true },
      { id: 's3', name: 'Brave', kind: 'brave', base_url: '', enabled: true, key_set: true },
    ],
  };
  await withPanel(three, async ({ doc, panel, els, calls }) => {
    assert.equal(doc.getElementById('notify-llm-search-provider-up-s1').disabled, true);
    assert.equal(doc.getElementById('notify-llm-search-provider-down-s3').disabled, true);
    assert.equal(doc.getElementById('notify-llm-search-provider-down-s1').disabled, false);

    doc.getElementById('notify-llm-search-provider-down-s1').click();
    assert.deepEqual(panel.state.searchProviderDraft.map(p => p.id), ['s2', 's1', 's3']);
    assert.equal(els.searchResult.textContent, '有未保存的改动');
    // After move: active still s1 → now index 1; s2 is 前序; s3 备用
    assert.match(doc.getElementById('notify-llm-search-provider-card-s1').textContent, /当前/);
    assert.match(doc.getElementById('notify-llm-search-provider-card-s2').textContent, /前序/);
    assert.match(doc.getElementById('notify-llm-search-provider-card-s3').textContent, /备用/);
    assert.equal(doc.getElementById('notify-llm-search-provider-card-s2').textContent.includes('备用'), false);

    await els.searchSave.click();
    assert.equal(calls.length, 1);
    assert.deepEqual(calls[0].body.providers.map(p => p.id), ['s2', 's1', 's3']);
    assert.equal(calls[0].body.active_id, 's1');
    assert.equal('api_key' in calls[0].body.providers[0], false, '未改 Key 不移植');
    assert.equal(calls[0].body.providers[0].kind, 'exa');
    assert.equal(calls[0].body.providers[1].kind, 'bing');
  });
});

test('↑↓ 编辑中禁用；切 active 刷新 备用/前序', async () => {
  const three = {
    enabled: true,
    active_id: 's2',
    max_uses: 2,
    providers: [
      { id: 's1', name: 'Bing', kind: 'bing', base_url: '', enabled: true, key_set: false },
      { id: 's2', name: 'Exa', kind: 'exa', base_url: '', enabled: true, key_set: true },
      { id: 's3', name: 'Brave', kind: 'brave', base_url: '', enabled: true, key_set: true },
    ],
  };
  await withPanel(three, async ({ doc, panel }) => {
    assert.match(doc.getElementById('notify-llm-search-provider-card-s1').textContent, /前序/);
    assert.match(doc.getElementById('notify-llm-search-provider-card-s2').textContent, /当前/);
    assert.match(doc.getElementById('notify-llm-search-provider-card-s3').textContent, /备用/);

    doc.getElementById('notify-llm-search-provider-edit-s2').click();
    assert.equal(panel.state.editingSearchProvider, 's2');
    assert.equal(doc.getElementById('notify-llm-search-provider-up-s1').disabled, true);
    assert.equal(doc.getElementById('notify-llm-search-provider-down-s1').disabled, true);
    assert.equal(doc.getElementById('notify-llm-search-provider-up-s3').disabled, true);
    // editor help uses priority copy
    const editor = doc.getElementById('notify-llm-search-provider-card-s2');
    assert.match(editor.textContent, /列表顺序是优先级/);
    assert.match(editor.textContent, /不会合并多个源的结果/);
    doc.getElementById('notify-llm-search-provider-cancel-s2').click();

    // Switch active to s1 → s2 and s3 become 备用; no 前序
    doc.getElementById('notify-llm-search-active-s1').checked = true;
    doc.getElementById('notify-llm-search-active-s1').dispatch('change');
    assert.match(doc.getElementById('notify-llm-search-provider-card-s1').textContent, /当前/);
    assert.match(doc.getElementById('notify-llm-search-provider-card-s2').textContent, /备用/);
    assert.match(doc.getElementById('notify-llm-search-provider-card-s3').textContent, /备用/);
    assert.equal(doc.getElementById('notify-llm-search-provider-card-s2').textContent.includes('前序'), false);
  });
});

// ---------- 开播通知（沿用共用保存路径） ----------

test('开播通知：从 config.llm.comment_live 渲染开关', async () => {
  await withPanel(EXA, async ({ els }) => {
    assert.equal(els.commentLive.checked, true);
  }, { llm: { comment_live: true } });
});

test('开播通知：改动与其它 llm 开关共用 patch 保存路径和 dirty 标记', async () => {
  await withPanel(EXA, async ({ doc, els, calls }) => {
    const marker = doc.getElementById(IDS.configDirty);
    assert.equal(marker.hidden, true);
    els.commentLive.checked = true;
    els.commentLive.dispatch('change');
    assert.equal(marker.hidden, false);
    await els.saveConfig.click();
    assert.equal(calls[0].url, '/api/notify');
    assert.equal(calls[0].body.config.llm.comment_live, true);
  });
});

test('开播通知：等评论的秒数缺省 30，越界夹回 0–120', async () => {
  const { llmView, llmPatch, llmPatchMatches, clampCommentGrace } = await import('../src/js/notify-llm-view.js');
  assert.equal(llmView({ config: { llm: {} }, llm: {} }).commentGrace, 30);
  assert.equal(clampCommentGrace(999), 120);
  assert.equal(clampCommentGrace(-5), 0);
  assert.equal(llmPatch({ commentGrace: '15' }).comment_grace_secs, 15);
  const patch = llmPatch({ commentGrace: 20 });
  assert.equal(llmPatchMatches(patch, { ...patch }), true);
});

test('late search probe cannot label changed credentials, selection or writer snapshot as tested',async()=>{
  for(const change of ['credentials','selection','writer']){
    let release;
    await withPanel(MULTI,async({panel,els,calls})=>{
      const pending=els.searchTest.click();await new Promise(resolve=>setImmediate(resolve));assert.equal(calls.length,1);
      if(change==='credentials')panel.state.searchProviderKeys.set('s2','replacement-fixture-key');
      if(change==='selection')panel.state._searchActiveId='s1';
      if(change==='writer')panel.state.view.sharedEdit={...panel.state.view.sharedEdit,binding:{writer:'other',namespace:'b'.repeat(64)},writer:'other'};
      release(jsonResponse(200,{success:true,data:{backend:'stale-result',query:'fixture',hits:1,titles:['stale title']}}));await pending;
      assert.equal(els.searchTestResult.hidden,true);assert.doesNotMatch(els.searchTestResult.textContent,/stale/);
    },{respond:()=>new Promise(resolve=>{release=resolve;})});
  }
});
