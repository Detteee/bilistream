// 「获取可用模型」后点「添加所选」必须真正写进提供商草稿。
// 回归：closeModelPicker 会清空 selected，勾选项必须在关窗前钉住。
import test from 'node:test';
import assert from 'node:assert/strict';
import { installSharedFixture } from './shared-settings-fixture.mjs';

if (!globalThis.document) globalThis.document = { addEventListener() {} };

const { createLlmPanel } = await import('../src/js/notify-llm-forms.js');
const {
  IDS,
  LLM_PICKER_PATH,
  llmElements,
  mergeSelectedModels,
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
    this.classList = {
      toggle: (name, force) => {
        const parts = new Set(String(this.className || '').split(/\s+/).filter(Boolean));
        const on = force === undefined ? !parts.has(name) : Boolean(force);
        if (on) parts.add(name);
        else parts.delete(name);
        this.className = [...parts].join(' ');
      },
      contains: name => String(this.className || '').split(/\s+/).includes(name),
      add: (...names) => {
        const parts = new Set(String(this.className || '').split(/\s+/).filter(Boolean));
        for (const name of names) parts.add(name);
        this.className = [...parts].join(' ');
      },
      remove: (...names) => {
        const parts = new Set(String(this.className || '').split(/\s+/).filter(Boolean));
        for (const name of names) parts.delete(name);
        this.className = [...parts].join(' ');
      },
    };
  }

  set textContent(value) { this._text = String(value ?? ''); this.children = []; }
  get textContent() { return this._text + this.children.map(child => child.textContent).join(''); }
  get firstChild() { return this.children[0] || null; }
  get lastChild() { return this.children[this.children.length - 1] || null; }
  append(...nodes) {
    for (const node of nodes) {
      if (typeof node === 'string') { this._text += node; continue; }
      if (node) {
        node.parentNode = this;
        this.children.push(node);
      }
    }
  }
  appendChild(node) { node.parentNode = this; this.children.push(node); return node; }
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
  dispatch(type, event = {}) {
    return this.listeners.get(type)?.({ target: this, preventDefault() {}, ...event });
  }
  click() { return this.dispatch('click'); }
  focus() {}
  select() {}
  closest(selector) {
    if (selector.startsWith('#') && this.id === selector.slice(1)) return this;
    if (selector.startsWith('.') && this.className.split(/\s+/).includes(selector.slice(1))) return this;
    return this.parentNode?.closest?.(selector) || null;
  }
  querySelector(selector) { return this.querySelectorAll(selector)[0] || null; }
  querySelectorAll(selector) {
    const out = [];
    const walk = node => {
      if (!node || !node.children) return;
      for (const child of node.children) {
        if (child.tagName?.toLowerCase() === selector) out.push(child);
        if (selector.startsWith('.') && String(child.className || '').split(/\s+/).includes(selector.slice(1))) {
          out.push(child);
        }
        if (selector.startsWith('#') && child.id === selector.slice(1)) out.push(child);
        walk(child);
      }
    };
    walk(this);
    return out;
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
    querySelectorAll(selector) {
      return doc.body.querySelectorAll(selector);
    },
    addEventListener() {},
    removeEventListener() {},
    visibilityState: 'visible',
  };
  for (const id of Object.values(IDS)) {
    if (!id) continue;
    const element = new FakeElement('div');
    element.id = id;
    element.parentNode = doc.body;
    nodes.set(id, element);
  }
  // 输入类控件需要能写 value / checked。
  for (const id of [
    IDS.pickerSearch, IDS.pickerAdd, IDS.pickerCancel, IDS.pickerAll,
  ]) {
    const el = nodes.get(id);
    if (el) el.tagName = id === IDS.pickerSearch ? 'INPUT' : 'BUTTON';
  }
  doc.body.closest = () => null;
  return doc;
}

function jsonResponse(status, payload) {
  return {
    status,
    ok: status >= 200 && status < 300,
    headers: { get: () => 'application/json' },
    text: async () => JSON.stringify(payload),
  };
}

function providerFixture() {
  return {
    id: 'p1',
    name: '中转',
    base_url: 'https://api.example.com/v1',
    protocol: 'chat_completions',
    auth: 'bearer',
    thinking_format: 'auto',
    api_key_set: true,
    models: [{ id: 'keep-me', name: 'Keep', vision: false, context_window: 0, max_tokens: 128, reasoning: '', efforts: [] }],
  };
}

function notifyData(providers = [providerFixture()]) {
  return {
    revision: 11,
    secret_revision: 4,
    config: { llm: { enabled: true, providers } },
    llm: { providers },
    local_probe: { providers: structuredClone(providers), search: null, decide: null },
  };
}

async function withPanel(run) {
  const doc = makeDocument();
  const previousDocument = globalThis.document;
  const previousFetch = globalThis.fetch;
  const previousWindow = globalThis.window;
  const previousNotification = globalThis.Notification;
  const calls = [];
  globalThis.document = doc;
  globalThis.window = { confirm: () => true };
  globalThis.fetch = async (url, request = {}) => {
    const body = request.body && typeof request.body === 'string' ? JSON.parse(request.body) : {};
    calls.push({ url: String(url), body, method: request.method || 'GET' });
    if (String(url).endsWith(LLM_PICKER_PATH) || String(url) === LLM_PICKER_PATH) {
      return jsonResponse(200, {
        success: true,
        data: {
          models: [
            { id: 'keep-me', name: 'Keep' },
            { id: 'new-a', name: 'New A' },
            { id: 'new-b', name: 'New B' },
          ],
        },
      });
    }
    return jsonResponse(200, { success: true, data: notifyData() });
  };
  const panel = createLlmPanel({ onReload: async () => {} });
  installSharedFixture(panel);
  panel.wire();
  panel.status({ openid_writer: { node_id: 'local', is_local: true } });
  panel.update(notifyData());
  try {
    await run({ doc, panel, els: llmElements(doc), calls });
  } finally {
    globalThis.document = previousDocument;
    globalThis.fetch = previousFetch;
    if (previousWindow === undefined) delete globalThis.window;
    else globalThis.window = previousWindow;
  }
}

function tick() {
  return new Promise(resolve => setImmediate(resolve));
}

test('mergeSelectedModels 仍按 id 追加（纯函数基线）', () => {
  const result = mergeSelectedModels(
    [{ id: 'keep-me', name: 'Keep' }],
    [{ id: 'new-a', name: 'New A' }, { id: 'keep-me' }],
  );
  assert.equal(result.added, 1);
  assert.equal(result.skipped, 1);
  assert.deepEqual(result.models.map(item => item.id), ['keep-me', 'new-a']);
});

test('添加所选：关窗清空 selected 之前必须先钉住勾选项', async () => {
  await withPanel(async ({ doc, panel, els }) => {
    const edit = doc.getElementById('notify-llm-provider-edit-p1');
    assert.ok(edit, '应渲染提供商编辑按钮');
    edit.click();
    assert.equal(panel.state.editingProvider, 'p1');

    const fetchBtn = doc.getElementById('notify-llm-provider-fetch-models-p1');
    assert.ok(fetchBtn, '编辑态应有「获取可用模型」');
    fetchBtn.click();
    assert.equal(panel.state.picker.open, true);
    assert.equal(panel.state.picker.loading, true);

    await tick();
    await tick();
    assert.equal(panel.state.picker.loading, false);
    assert.equal(panel.state.picker.catalog.length, 3);

    // 勾选一个未在目录里的模型（模拟 checkbox change）。
    const checks = els.pickerList.querySelectorAll('.notify-llm-picker-check')
      .filter(box => !box.disabled);
    assert.ok(checks.length >= 2, '应有可勾选的新模型');
    const target = checks.find(box => box.value === 'new-a') || checks[0];
    target.checked = true;
    target.dispatch('change');
    assert.equal(panel.state.picker.selected.has(target.value), true);
    assert.equal(els.pickerAdd.disabled, false);

    els.pickerAdd.click();

    assert.equal(panel.state.picker.open, false, '添加后弹窗应关闭');
    const draft = panel.state.providerDraft.find(item => item.id === 'p1');
    assert.ok(draft, '编辑草稿应仍在');
    assert.ok(
      draft.models.some(model => model.id === target.value),
      `草稿应包含新加的 ${target.value}，实际=${draft.models.map(m => m.id).join(',')}`,
    );
    assert.ok(draft.models.some(model => model.id === 'keep-me'), '原有模型应保留');
    assert.match(els.providerResult.textContent, /已添加 1 个模型/);
  });
});

test('获取模型需要本机快照，不能用共用配置的密钥状态代替', async () => {
  await withPanel(async ({ doc, panel, els, calls }) => {
    const data = notifyData();
    delete data.local_probe;
    panel.update(data);
    doc.getElementById('notify-llm-provider-edit-p1').click();
    doc.getElementById('notify-llm-provider-fetch-models-p1').click();
    assert.equal(panel.state.picker.open, false);
    assert.match(els.providerError.textContent, /尚未读取本机测试快照/);
    assert.equal(calls.some(call => call.url === LLM_PICKER_PATH), false);
  });
});

test('添加所选：关窗后 selected 为空时不得静默吞掉勾选（源码顺序钉死）', async () => {
  // 源码契约：picked 赋值必须出现在 closeModelPicker() 调用之前。
  const { readFileSync } = await import('node:fs');
  const source = readFileSync(new URL('../src/js/notify-llm-forms.js', import.meta.url), 'utf8');
  const fn = source.slice(source.indexOf('function addPickedModels'), source.indexOf('function setBusy'));
  const pickedAt = fn.indexOf('const picked =');
  const closeAt = fn.indexOf('closeModelPicker()');
  assert.ok(pickedAt >= 0, 'addPickedModels 应钉住 picked');
  assert.ok(closeAt >= 0, 'addPickedModels 应调用 closeModelPicker');
  assert.ok(pickedAt < closeAt, 'picked 必须在 closeModelPicker 之前，否则 selected 已被清空');
});
