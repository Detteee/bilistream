// 联网搜索与开播通知：渲染、三态密钥、关闭态置灰、脏标记、409/400 映射与共用保存。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';

// dom.js / dialog.js 在模块加载时就挂 document 监听，所以先给个空壳再动态 import。
if (!globalThis.document) globalThis.document = { addEventListener() {} };

const { createLlmPanel } = await import('../src/js/notify-llm-forms.js');
const {
  IDS,
  LLM_SEARCH_PATH,
  llmElements,
  searchDirty,
  searchErrorMessage,
  searchPatch,
} = await import('../src/js/notify-llm-view.js');

// ---------- 够用的假 DOM（仓库测试的惯例：每个测试文件自带一份） ----------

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
  closest(selector) {
    if (selector.startsWith('.') && this.className.split(/\s+/).includes(selector.slice(1))) return this;
    return this.parentNode?.closest?.(selector) || null;
  }
}

function makeDocument() {
  const nodes = new Map();
  const doc = {
    body: new FakeElement('body'),
    createElement: tag => new FakeElement(tag),
    createTextNode: text => Object.assign(new FakeElement('#text'), { _text: String(text) }),
    getElementById: id => nodes.get(id) || null,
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

// ---------- 数据与面板 ----------

const BING = { enabled: true, backend: 'bing', endpoint: '', max_uses: 2, key_set: true };

function notifyData(search, llm = {}) {
  return {
    revision: 11,
    secret_revision: 4,
    config: { llm: { enabled: true, search, ...llm } },
    llm: { search },
  };
}

// 照后端语义回包：api_key 不出现就保留旧密钥，出现空串就清掉。
function searchResponse(body, previous) {
  const next = {
    ...previous,
    enabled: body.enabled,
    backend: body.backend,
    endpoint: body.endpoint,
    max_uses: body.max_uses,
  };
  if (Object.prototype.hasOwnProperty.call(body, 'api_key')) next.key_set = body.api_key.trim() !== '';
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
    const body = JSON.parse(request.body);
    calls.push({ url: String(url), body });
    if (options.respond) return options.respond(body, state.search);
    if (String(url).endsWith('/api/notify/llm/search')) {
      state.search = searchResponse(body, state.search);
      return jsonResponse(200, {
        success: true,
        data: { revision: 12, secret_revision: 5, search: state.search },
      });
    }
    // PUT /api/notify：把 llm patch 合并进当前配置再回读，与后端一致。
    state.llm = { ...state.llm, ...(body.config?.llm || {}) };
    return jsonResponse(200, {
      success: true,
      data: {
        revision: 13,
        secret_revision: 5,
        config: { llm: state.llm },
        llm: { search: state.search },
      },
    });
  };
  const panel = createLlmPanel({ onReload: async () => { state.reloads += 1; } });
  panel.wire();
  panel.update(notifyData(search, options.llm));
  try {
    await run({ doc, panel, els: llmElements(doc), calls, state });
  } finally {
    globalThis.document = previousDocument;
    globalThis.fetch = previousFetch;
    if (previousWindow === undefined) delete globalThis.window;
    else globalThis.window = previousWindow;
  }
}

// ---------- 渲染 ----------

test('渲染：开关、后端选项、次数、地址与密钥状态都来自 view', async () => {
  await withPanel(BING, async ({ els }) => {
    assert.equal(els.searchEnabled.checked, true, 'view.enabled 应该落到复选框');
    assert.deepEqual(
      els.searchBackend.children.map(option => option.value),
      ['off', 'bing', 'duckduckgo', 'tavily', 'brave', 'bocha'],
      '下拉只有六个后端值',
    );
    assert.equal(els.searchBackend.value, 'bing');
    assert.equal(els.searchUses.value, '2');
    assert.equal(els.searchEndpoint.value, '');
    assert.equal(els.searchKey.value, '', '密钥从不回显');
    assert.equal(els.searchKeyStatus.textContent, '已配置');
    assert.match(els.searchKeyStatus.className, /is-active/);
    assert.equal(els.searchClearWrap.hidden, false);
    assert.equal(els.searchClear.checked, false);
    assert.equal(els.searchResult.textContent, '');
    assert.equal(els.searchError.hidden, true);
  });
});

test('渲染：只有 config 快照时，不能凭它推断密钥已配置', async () => {
  const doc = makeDocument();
  const previous = globalThis.document;
  globalThis.document = doc;
  try {
    const panel = createLlmPanel({ onReload: async () => {} });
    panel.wire();
    // 真实 GET 里 key_set 只在回读视图 llm.search 上；config.llm.search 没有。
    panel.update({
      revision: 3,
      config: { llm: { enabled: true, search: { backend: 'bing', endpoint: '', max_uses: 3 } } },
    });
    const els = llmElements(doc);
    assert.equal(els.searchBackend.value, 'bing');
    assert.equal(els.searchUses.value, '3');
    assert.equal(els.searchKeyStatus.textContent, '未配置');
    assert.equal(els.searchClearWrap.hidden, true);
  } finally {
    globalThis.document = previous;
  }
});

test('关闭后端：密钥与次数置灰，地址与保存按钮仍可用；换后端立即解禁', async () => {
  await withPanel({ ...BING, backend: 'off' }, async ({ els, doc }) => {
    assert.equal(els.searchUses.disabled, true, 'off 时次数不可编辑');
    assert.equal(els.searchKey.disabled, true, 'off 时密钥不可编辑');
    assert.equal(els.searchClear.disabled, false, '清除密钥不随后端关闭而禁用');
    assert.equal(els.searchEndpoint.disabled, false, '地址不随 off 隐藏或置灰');
    assert.equal(els.searchSave.disabled, false, '保存按钮始终可用');

    els.searchBackend.value = 'tavily';
    els.searchBackend.dispatch('change');
    assert.equal(els.searchUses.disabled, false, '选中需 Key 的后端后次数应解禁');
    assert.equal(els.searchKey.disabled, false);
    assert.equal(els.searchResult.textContent, '有未保存的改动');
    assert.ok(doc);
  });
});

// ---------- 脏标记与三态密钥 ----------

test('脏标记：改动提示未保存，保存成功后显示已保存并采纳新 revision', async () => {
  await withPanel(BING, async ({ panel, els, calls }) => {
    els.searchEndpoint.value = 'https://search.example/';
    els.searchEndpoint.dispatch('input');
    assert.equal(els.searchResult.textContent, '有未保存的改动');

    await els.searchSave.click();
    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, LLM_SEARCH_PATH);
    assert.deepEqual(calls[0].body, {
      expected_revision: 11,
      expected_secret_revision: 4,
      enabled: true,
      backend: 'bing',
      endpoint: 'https://search.example/',
      max_uses: 2,
    }, '没输入密钥时请求体里不该出现 api_key');
    assert.equal(els.searchResult.textContent, '已保存');
    assert.equal(panel.state.view.revision, 12);
    assert.equal(panel.state.view.secretRevision, 5);

    // 再保存一次用新 revision，说明回包被采纳了。
    await els.searchSave.click();
    assert.equal(calls[1].body.expected_revision, 12);
    assert.equal(calls[1].body.expected_secret_revision, 5);
  });
});

test('三态密钥：输入值就替换，成功后被清空但状态变为已配置', async () => {
  await withPanel({ ...BING, key_set: false }, async ({ els, calls }) => {
    assert.equal(els.searchKeyStatus.textContent, '未配置');
    assert.equal(els.searchClearWrap.hidden, true, '没存过密钥就不显示清除勾选框');

    els.searchKey.value = '  sk-new  ';
    els.searchKey.dispatch('input');
    await els.searchSave.click();
    assert.equal(calls[0].body.api_key, 'sk-new', '输入值原样提交（两端空白会被去掉）');
    assert.equal(els.searchKey.value, '');
    assert.equal(els.searchKeyStatus.textContent, '已配置');
    assert.equal(els.searchClearWrap.hidden, false);
  });
});

test('三态密钥：勾选清除提交空串，成功后状态变为未配置', async () => {
  await withPanel(BING, async ({ els, calls }) => {
    els.searchClear.checked = true;
    els.searchClear.dispatch('change');
    assert.equal(els.searchResult.textContent, '有未保存的改动');

    await els.searchSave.click();
    assert.equal(calls[0].body.api_key, '', '清除已保存密钥时送空串');
    assert.equal(els.searchKeyStatus.textContent, '未配置');
    assert.equal(els.searchClearWrap.hidden, true);
    assert.equal(els.searchClear.checked, false);
  });
});

test('三态密钥：只在输入框里改了又清空，不会误发 api_key', async () => {
  await withPanel(BING, async ({ els, calls }) => {
    els.searchKey.value = 'sk-typed';
    els.searchKey.dispatch('input');
    assert.equal(els.searchResult.textContent, '有未保存的改动');
    els.searchKey.value = '';
    els.searchKey.dispatch('input');
    assert.equal(els.searchResult.textContent, '', '回到初始值就不再算脏');

    await els.searchSave.click();
    assert.equal('api_key' in calls[0].body, false);
  });
});

// ---------- 错误映射 ----------

test('409：提示设置被其他窗口改动，并触发重新读取', async () => {
  await withPanel(BING, async ({ els, state }) => {
    await els.searchSave.click();
    assert.equal(els.searchError.textContent, '设置已被其他窗口改动，请重试');
    assert.equal(els.searchError.hidden, false);
    assert.equal(state.reloads, 1, '409 后应重新读取设置，让「重试」基于新 revision');
  }, {
    respond: () => jsonResponse(409, {
      success: false,
      data: { code: 'revision_conflict', current_revision: 99 },
    }),
  });
});

test('400：错误消息带上 data.field', async () => {
  await withPanel(BING, async ({ els }) => {
    await els.searchSave.click();
    assert.equal(els.searchError.textContent, '搜索地址必须是 https（本机可用 http）（llm.search）');
    assert.equal(els.searchError.hidden, false);
  }, {
    respond: () => jsonResponse(400, {
      success: false,
      message: '搜索地址必须是 https（本机可用 http）',
      data: { code: 'invalid_field', field: 'llm.search' },
    }),
  });
});

// ---------- 纯函数 ----------

test('searchPatch：三态密钥、revision 与默认次数', () => {
  const view = { revision: 7, secretRevision: 2, search: BING };
  const keep = searchPatch(view, {
    enabled: true, backend: 'bing', endpoint: '  ', maxUses: '', apiKey: '   ',
  });
  assert.deepEqual(keep, {
    expected_revision: 7,
    expected_secret_revision: 2,
    enabled: true,
    backend: 'bing',
    endpoint: '',
    max_uses: 2,
  }, '空白密钥不该出现在请求体里');
  assert.equal('api_key' in keep, false);

  assert.equal(searchPatch(view, { apiKey: ' sk-1 ' }).api_key, 'sk-1');
  assert.equal(searchPatch(view, { clearKey: true }).api_key, '');
  assert.equal(
    'expected_secret_revision' in searchPatch({ revision: 7, secretRevision: null, search: BING }, {}),
    false,
    '视图没有 secret_revision 时不发这个字段',
  );

  const off = searchPatch(view, { enabled: false, backend: 'off', endpoint: '', maxUses: '1' });
  assert.equal(off.backend, 'off');
  assert.equal(off.enabled, false);
  assert.equal(off.max_uses, 1);
});

test('searchDirty 与 searchErrorMessage 的边界', () => {
  const form = { enabled: true, backend: 'bing', endpoint: '', maxUses: '2', apiKey: '', clearKey: false };
  assert.equal(searchDirty(BING, form), false, '原样表单独处不算脏');
  assert.equal(searchDirty(BING, { ...form, endpoint: ' https://x ' }), true);
  assert.equal(searchDirty(BING, { ...form, backend: 'off' }), true);
  assert.equal(searchDirty(BING, { ...form, enabled: false }), true);
  assert.equal(searchDirty(BING, { ...form, maxUses: '3' }), true);
  assert.equal(searchDirty(BING, { ...form, apiKey: ' ' }), false, '只敲空白不算脏');
  assert.equal(searchDirty(BING, { ...form, apiKey: 'k' }), true);
  assert.equal(searchDirty(BING, { ...form, clearKey: true }), true);

  assert.equal(searchErrorMessage({ status: 409 }), '设置已被其他窗口改动，请重试');
  assert.equal(
    searchErrorMessage({ body: { data: { code: 'revision_conflict' } } }),
    '设置已被其他窗口改动，请重试',
  );
  assert.equal(
    searchErrorMessage({ status: 400, body: { message: '地址不合法', data: { code: 'invalid_field', field: 'llm.search' } } }),
    '地址不合法（llm.search）',
  );
  assert.equal(searchErrorMessage({ body: { message: '服务器说不行' } }), '服务器说不行');
  assert.equal(searchErrorMessage({ message: '网络断了' }), '网络断了');
  assert.equal(searchErrorMessage({}), '保存失败，请稍后重试。');
});

// ---------- 开播通知 ----------

test('开播通知：从 config.llm.comment_live 渲染开关', async () => {
  await withPanel(BING, async ({ els }) => {
    assert.equal(els.commentLive.checked, true, 'comment_live=true 应该点亮复选框');
  }, { llm: { comment_live: true } });
});

test('开播通知：缺省是关闭，不跟着总开关走', async () => {
  await withPanel(BING, async ({ els }) => {
    assert.equal(els.commentLive.checked, false, '默认只发通知本身');
    assert.equal(els.commentLive.disabled, false);
  });
});

test('开播通知：改动与其它 llm 开关共用 patch 保存路径和 dirty 标记', async () => {
  await withPanel(BING, async ({ doc, els, calls }) => {
    const marker = doc.getElementById(IDS.configDirty);
    assert.equal(marker.hidden, true);

    els.commentLive.checked = true;
    els.commentLive.dispatch('change');
    assert.equal(marker.hidden, false, '改 comment_live 应点亮「有未保存的更改」');

    await els.saveConfig.click();
    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, '/api/notify');
    assert.equal(calls[0].body.config.llm.comment_live, true);
    assert.equal(calls[0].body.expected_revision, 11);
    assert.equal(els.commentLive.checked, true, '保存后回读仍是开启');
    assert.equal(marker.hidden, true);
    assert.equal(els.configResult.textContent, '群助手设置已保存');
  });
});

test('开播通知：回读视图优先，缺省回落到 config 快照', async () => {
  const { llmView } = await import('../src/js/notify-llm-view.js');
  assert.equal(llmView({ config: { llm: {} }, llm: { comment_live: true } }).commentLive, true);
  assert.equal(llmView({ config: { llm: { comment_live: true } }, llm: {} }).commentLive, true);
  assert.equal(
    llmView({ config: { llm: { comment_live: true } }, llm: { comment_live: false } }).commentLive,
    false,
    '回读视图里的值优先于 config 快照',
  );
  assert.equal(llmView({ config: { llm: {} } }).commentLive, false);
});

test('开播通知：等评论的秒数从 config.llm.comment_grace_secs 渲染', async () => {
  await withPanel(BING, async ({ els }) => {
    assert.equal(els.commentGrace.value, '45', '面板显示配置里的秒数');
    assert.equal(els.commentGrace.disabled, false);
  }, { llm: { comment_live: true, comment_grace_secs: 45 } });
});

test('开播通知：等评论的秒数缺省 30，越界夹回 0–120', async () => {
  const { llmView, llmPatch, llmPatchMatches, clampCommentGrace } = await import('../src/js/notify-llm-view.js');
  assert.equal(llmView({ config: { llm: {} }, llm: {} }).commentGrace, 30, '缺省等 30 秒');
  assert.equal(llmView({ config: { llm: {} }, llm: { comment_grace_secs: 12 } }).commentGrace, 12);
  assert.equal(clampCommentGrace(999), 120, '上限两分钟');
  assert.equal(clampCommentGrace(-5), 0, '0 表示从不等待');
  assert.equal(clampCommentGrace(''), 30, '清空输入框不当成 0');
  assert.equal(clampCommentGrace('abc'), 30);
  assert.equal(llmPatch({ commentGrace: '15' }).comment_grace_secs, 15);
  assert.equal(llmPatch({}).comment_grace_secs, 30, '老调用方不带这个字段时用缺省值');
  const patch = llmPatch({ commentGrace: 20 });
  assert.equal(llmPatchMatches(patch, { ...patch }), true);
  assert.equal(llmPatchMatches(patch, { ...patch, comment_grace_secs: 0 }), false);
});

test('开播通知：改秒数走同一条 patch 保存路径', async () => {
  await withPanel(BING, async ({ doc, els, calls }) => {
    const marker = doc.getElementById(IDS.configDirty);
    assert.equal(marker.hidden, true);
    els.commentGrace.value = '7';
    els.commentGrace.dispatch('input');
    assert.equal(marker.hidden, false, '改秒数应点亮「有未保存的更改」');
    await els.saveConfig.click();
    assert.equal(calls.length, 1);
    assert.equal(calls[0].body.config.llm.comment_grace_secs, 7);
  });
});

test('开播通知：llmPatch 与回读校验都带上 comment_live', async () => {
  const { llmPatch, llmPatchMatches } = await import('../src/js/notify-llm-view.js');
  const patch = llmPatch({ commentLive: true });
  assert.equal(patch.comment_live, true);
  assert.equal(llmPatch({}).comment_live, false);
  assert.equal(llmPatchMatches(patch, { ...patch }), true);
  assert.equal(llmPatchMatches(patch, { ...patch, comment_live: false }), false);
});

// ---------- 页面骨架 ----------

test('联网搜索在判定页签内，控件 id 与关键文案齐全', async () => {
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  for (const id of [
    'notify-llm-search-title', 'notify-llm-search-enabled', 'notify-llm-search-backend',
    'notify-llm-search-endpoint', 'notify-llm-search-key', 'notify-llm-search-key-status',
    'notify-llm-search-clear', 'notify-llm-search-clear-wrap', 'notify-llm-search-uses',
    'notify-llm-search-save', 'notify-llm-search-result', 'notify-llm-search-error',
    'notify-llm-comment-live', 'notify-llm-comment-live-title', 'notify-llm-comment-grace',
  ]) {
    assert.match(html, new RegExp(`id="${id}"`), `页面里必须有 #${id}`);
  }
  assert.match(html, /<span>联网搜索<\/span>/, '区块标题是「联网搜索」');
  assert.match(html, /允许助手在拿不准时查一次/);
  assert.match(html, /留空用默认地址/);
  assert.match(html, /代理或自建镜像填这里，必须是 https/, '地址说明必须提醒 https');
  assert.match(html, /留空使用已保存凭据/);
  assert.match(html, /清除已保存的密钥/);
  assert.match(html, /每次回答最多查几次/);
  assert.match(html, /问题本身/);
  assert.match(html, /开播通知后面加一句助手写的话/);
  assert.match(html, /同一个群里、私聊里看到的是同一句/, '开播通知要说明同一句话只生成一次');

  // 群助手按页签分组：开播通知在接话页签，联网搜索在判定页签。
  const chat = html.indexOf('id="notify-llm-panel-chat"');
  const persona = html.indexOf('id="notify-llm-panel-persona"');
  const judge = html.indexOf('id="notify-llm-panel-judge"');
  const comment = html.indexOf('id="notify-llm-comment-live-title"');
  const search = html.indexOf('id="notify-llm-search-title"');
  const dock = html.indexOf('class="notify-save-dock"');
  assert.ok(chat < comment && comment < persona,
    '开播通知在接话页签内');
  assert.ok(judge < search && search < dock,
    '联网搜索在判定页签内，且在保存条之前');
});
