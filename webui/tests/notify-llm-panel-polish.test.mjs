// 接话闸门窄屏 chips + 保存群助手设置 dirty enable（owner polish）。
import test from 'node:test';
import assert from 'node:assert/strict';
import { installSharedFixture } from './shared-settings-fixture.mjs';
import { readFile } from 'node:fs/promises';

if (!globalThis.document) globalThis.document = { addEventListener() {} };

const { createLlmPanel } = await import('../src/js/notify-llm-forms.js');
const {
  IDS,
  llmElements,
  groupReasonsByLayer,
  PARTICIPATION_LAYER_ORDER,
} = await import('../src/js/notify-llm-view.js');
const { renderParticipationInto } = await import('../src/js/notify-llm-cards.js');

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
    this.parentNode = null;
    this._text = '';
  }

  set textContent(value) { this._text = String(value ?? ''); this.children = []; }
  get textContent() { return this._text + this.children.map(child => child.textContent).join(''); }
  get firstChild() { return this.children[0] || null; }
  get lastChild() { return this.children[this.children.length - 1] || null; }
  get classList() {
    const self = this;
    return {
      add(...names) {
        const set = new Set(String(self.className || '').split(/\s+/).filter(Boolean));
        for (const n of names) set.add(n);
        self.className = [...set].join(' ');
      },
      remove(...names) {
        const drop = new Set(names);
        self.className = String(self.className || '').split(/\s+/).filter(c => c && !drop.has(c)).join(' ');
      },
      contains(name) {
        return String(self.className || '').split(/\s+/).includes(name);
      },
    };
  }
  append(...nodes) {
    for (const node of nodes) {
      if (typeof node === 'string') { this._text += node; continue; }
      if (node) { node.parentNode = this; this.children.push(node); }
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
  dispatch(type) { return this.listeners.get(type)?.({ target: this, preventDefault() {}, type }); }
  click() { return this.dispatch('click'); }
  focus() {}
  select() {}
  closest(selector) {
    if (selector.startsWith('.') && String(this.className || '').split(/\s+/).includes(selector.slice(1))) return this;
    if (selector.startsWith('#') && this.id === selector.slice(1)) return this;
    return this.parentNode?.closest?.(selector) || null;
  }
  querySelector(selector) {
    const match = (el) => {
      if (selector.startsWith('.') && String(el.className || '').split(/\s+/).includes(selector.slice(1))) return true;
      if (selector.startsWith('#') && el.id === selector.slice(1)) return true;
      return false;
    };
    const walk = (el) => {
      if (match(el)) return el;
      for (const child of el.children || []) {
        const hit = walk(child);
        if (hit) return hit;
      }
      return null;
    };
    for (const child of this.children) {
      const hit = walk(child);
      if (hit) return hit;
    }
    return null;
  }
  querySelectorAll(selector) {
    const out = [];
    const match = (el) => {
      if (selector.startsWith('.') && String(el.className || '').split(/\s+/).includes(selector.slice(1))) return true;
      return false;
    };
    const walk = (el) => {
      if (match(el)) out.push(el);
      for (const child of el.children || []) walk(child);
    };
    for (const child of this.children) walk(child);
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
    querySelectorAll: () => [],
    addEventListener() {},
    removeEventListener() {},
  };
  for (const id of Object.values(IDS)) {
    if (!id) continue;
    const element = new FakeElement(id === IDS.saveConfig ? 'button' : 'div');
    element.id = id;
    element.parentNode = doc.body;
    nodes.set(id, element);
  }
  // Mirror save-dock chrome for 群助手 scope (已保存 / dirty hint).
  const scope = new FakeElement('div');
  scope.className = 'notify-save-scope';
  const head = new FakeElement('div');
  head.className = 'notify-save-scope-head';
  const saveState = new FakeElement('span');
  saveState.className = 'notify-save-state';
  saveState.textContent = '已保存';
  const dirty = nodes.get(IDS.configDirty);
  dirty.className = 'settings-help-text notify-dirty';
  dirty.hidden = true;
  dirty.parentNode = head;
  saveState.parentNode = head;
  head.append(saveState, dirty);
  const actions = new FakeElement('div');
  actions.className = 'notify-save-scope-actions';
  const saveBtn = nodes.get(IDS.saveConfig);
  saveBtn.parentNode = actions;
  actions.append(saveBtn);
  scope.append(head, actions);
  scope.parentNode = doc.body;
  doc.body.append(scope);
  doc.body.closest = () => null;
  return doc;
}

function notifyData(extra = {}) {
  return {
    revision: 11,
    secret_revision: 4,
    config: {
      llm: {
        enabled: true,
        providers: extra.providers || [{
          id: 'p1',
          name: 'Local',
          base_url: 'http://127.0.0.1:1',
          protocol: 'chat_completions',
          auth: 'bearer',
          thinking_format: 'auto',
          models: [{ id: 'm1', label: 'M1' }],
        }],
        ...(extra.llm || {}),
      },
    },
    llm: {
      providers: extra.providers || [{
        id: 'p1',
        name: 'Local',
        base_url: 'http://127.0.0.1:1',
        protocol: 'chat_completions',
        auth: 'bearer',
        thinking_format: 'auto',
        api_key_set: true,
        models: [{ id: 'm1', label: 'M1' }],
      }],
      participation: extra.participation || {
        available: true,
        now: 10,
        groups: [],
        reasons: [
          { reason: 'muted', reason_zh: '静音中', layer: 'hard' },
          { reason: 'wake_miss', reason_zh: '未命中唤醒', layer: 'wake' },
          { reason: 'density', reason_zh: '回复密度已满', layer: 'rate' },
          { reason: 'judge_no', reason_zh: '判定不接', layer: 'jev' },
          { reason: 'sent', reason_zh: '已发送', layer: 'reply' },
        ],
        decisions: [],
      },
    },
    groups: [],
  };
}

async function withPanel(run, options = {}) {
  const doc = makeDocument();
  const previousDocument = globalThis.document;
  const previousFetch = globalThis.fetch;
  const previousWindow = globalThis.window;
  const calls = [];
  globalThis.document = doc;
  globalThis.window = { confirm: () => true };
  globalThis.fetch = async (url, request = {}) => {
    const body = request.body && typeof request.body === 'string' ? JSON.parse(request.body) : {};
    calls.push({ url: String(url), body });
    return {
      status: 200,
      ok: true,
      text: async () => JSON.stringify({
        success: true,
        data: {
          revision: 13,
          secret_revision: 5,
          config: { llm: { ...(options.llmSaved || body.config?.llm || { enabled: true }) } },
          llm: {
            providers: notifyData().llm.providers,
            participation: notifyData().llm.participation,
          },
        },
      }),
    };
  };
  const panel = createLlmPanel({ onReload: async () => {} });
  installSharedFixture(panel);
  panel.wire();
  panel.status({ openid_writer: { node_id: 'local', is_local: true } });
  panel.update(notifyData(options));
  try {
    await run({ doc, panel, els: llmElements(doc), calls });
  } finally {
    globalThis.document = previousDocument;
    globalThis.fetch = previousFetch;
    if (previousWindow === undefined) delete globalThis.window;
    else globalThis.window = previousWindow;
  }
}

test('gate legend CSS wires five desktop, three tablet and two mobile columns with wrapping chips', async () => {
  const css = await readFile(new URL('../src/styles.css', import.meta.url), 'utf8');
  assert.match(css, /\.notify-llm-gate-legend\s*\{[^}]*grid-template-columns:\s*repeat\(5,/s);
  assert.match(css, /@media \(max-width:\s*900px\)\s*\{[^}]*\.notify-llm-gate-legend\s*\{[^}]*repeat\(3,\s*minmax\(0,\s*1fr\)\)/s);
  assert.match(css, /@media \(max-width:\s*640px\)\s*\{[^}]*\.notify-llm-gate-legend\s*\{[^}]*grid-template-columns:\s*repeat\(2,\s*minmax\(0,\s*1fr\)\)/s);
  assert.doesNotMatch(css, /\.notify-llm-gate-legend[^{]*\{[^}]*@media \(max-width:\s*720px\)/s);
  // Old single-column-at-720 rule for gate legend removed.
  assert.equal(/@media \(max-width:\s*720px\)\s*\{[^}]*notify-llm-gate-legend/s.test(css), false);
  assert.match(css, /\.notify-llm-gate-reasons\s*\{[^}]*display:\s*flex[^}]*flex-wrap:\s*wrap/s);
  assert.match(css, /\.notify-llm-gate-reason\s*\{[^}]*padding:\s*2px 6px[^}]*border-radius:\s*999px/s);
  assert.doesNotMatch(css, /notify-llm-gate-legend[^]*<details>/s);
  assert.doesNotMatch(css, /notify-llm-gate[^]*accordion/i);
});

test('N4 legend DOM: five layers + chip class; five-step help + live pipeline in HTML', async () => {
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  assert.match(html, /消息检查 → 接话条件 → 调用检查 → Jev判断 → 回复与发送/);
  assert.match(html, /id="notify-llm-gate-pipeline"/);
  assert.doesNotMatch(html, /notify-llm-gate-legend[\s\S]{0,200}<details/);

  const doc = makeDocument();
  const els = llmElements(doc);
  const reasons = [
    { reason: 'muted', reason_zh: '静音中', layer: 'hard' },
    { reason: 'wake_miss', reason_zh: '未命中唤醒', layer: 'wake' },
    { reason: 'density', reason_zh: '回复密度已满', layer: 'rate' },
    { reason: 'judge_no', reason_zh: '判定不接', layer: 'jev' },
    { reason: 'sent', reason_zh: '已发送', layer: 'reply' },
  ];
  renderParticipationInto(doc, els, {
    available: true,
    now: 1,
    groups: [],
    decisions: [],
    reasons,
    layers: groupReasonsByLayer(reasons),
  });
  const cols = els.participationLegend.children;
  assert.equal(cols.length, 5);
  assert.deepEqual([...cols].map(c => c.dataset.layer), PARTICIPATION_LAYER_ORDER);
  assert.deepEqual([...cols].map(c => c.querySelector('.notify-llm-gate-col-title')?.textContent), [
    '硬过滤', '唤醒', '限流', '快判', '发送',
  ]);
  const chips = els.participationLegend.querySelectorAll('.notify-llm-gate-reason');
  assert.ok(chips.length >= 5);
  assert.equal(chips[0].className, 'notify-llm-gate-reason');
  assert.equal(chips[0].textContent, '静音中');
});

test('S1 clean load: 保存群助手设置 disabled', async () => {
  await withPanel(async ({ els, doc }) => {
    assert.equal(els.saveConfig.disabled, true);
    const dirty = doc.getElementById(IDS.configDirty);
    assert.equal(dirty.hidden, true);
  });
});

test('S2 toggle → dirty → save enabled; save-state 未保存', async () => {
  await withPanel(async ({ els, doc, panel }) => {
    assert.equal(els.saveConfig.disabled, true);
    els.enabled.checked = false;
    await els.enabled.dispatch('change');
    assert.equal(panel.state.dirty, true);
    assert.equal(els.saveConfig.disabled, false);
    assert.equal(doc.getElementById(IDS.configDirty).hidden, false);
    const saveState = doc.body.querySelector('.notify-save-state');
    assert.equal(saveState?.textContent, '未保存');
    assert.ok(String(saveState?.className || '').includes('is-dirty'));
  });
});

test('S3 save success → dirty false → save disabled again', async () => {
  await withPanel(async ({ els, panel }) => {
    els.enabled.checked = false;
    await els.enabled.dispatch('change');
    assert.equal(els.saveConfig.disabled, false);
    await els.saveConfig.click();
    assert.equal(panel.state.dirty, false);
    assert.equal(els.saveConfig.disabled, true);
  });
});

test('S4 open provider editor while dirty keeps save disabled', async () => {
  await withPanel(async ({ els, panel, doc }) => {
    els.enabled.checked = false;
    await els.enabled.dispatch('change');
    assert.equal(els.saveConfig.disabled, false);
    // Open provider editor via list edit button if present; else poke state.
    const editBtn = doc.body.querySelectorAll
      ? null
      : null;
    // Directly begin edit through wired list: render creates edit buttons.
    // Fall back: set editing + refresh via private path by clicking provider-add is heavier;
    // simulate editor lock the same way forms does.
    panel.state.editingProvider = 'p1';
    // Trigger sync via another markDirty path after lock.
    els.commentLive.checked = true;
    await els.commentLive.dispatch('change');
    assert.equal(panel.state.dirty, true);
    assert.equal(els.saveConfig.disabled, true);

    panel.state.editingProvider = null;
    await els.commentGrace.dispatch('input');
    assert.equal(els.saveConfig.disabled, false);
  });
});

test('S5 llmPatchMatches fail path still reloads; busy cleared', async () => {
  const doc = makeDocument();
  const previousDocument = globalThis.document;
  const previousFetch = globalThis.fetch;
  const previousWindow = globalThis.window;
  globalThis.document = doc;
  globalThis.window = { confirm: () => true };
  let reloads = 0;
  globalThis.fetch = async () => ({
    status: 200,
    ok: true,
    text: async () => JSON.stringify({
      success: true,
      // Mismatched llm so llmPatchMatches fails — path unchanged
      data: {
        revision: 99,
        secret_revision: 4,
        config: { llm: { enabled: true } },
        llm: { providers: [] },
      },
    }),
  });
  const panel = createLlmPanel({ onReload: async () => { reloads += 1; } });
  installSharedFixture(panel);
  panel.wire();
  panel.status({ openid_writer: { node_id: 'local', is_local: true } });
  panel.update(notifyData());
  const els = llmElements(doc);
  els.enabled.checked = false;
  await els.enabled.dispatch('change');
  assert.equal(els.saveConfig.disabled, false);
  await els.saveConfig.click();
  assert.ok(reloads >= 1);
  assert.equal(panel.state.busy, false);
  globalThis.document = previousDocument;
  globalThis.fetch = previousFetch;
  if (previousWindow === undefined) delete globalThis.window;
  else globalThis.window = previousWindow;
});
