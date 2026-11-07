// 内置人格卡：可编辑、覆盖、另存、恢复出厂，以及默认下拉的「空串 = 内置卡」语义。
import test from 'node:test';
import assert from 'node:assert/strict';
import { installSharedFixture } from './shared-settings-fixture.mjs';

// dom.js / dialog.js 在模块加载时就挂 document 监听，所以先给个空壳再动态 import。
if (!globalThis.document) globalThis.document = { addEventListener() {} };

const { createLlmPanel } = await import('../src/js/notify-llm-forms.js');
const {
  IDS,
  llmElements,
  normalizePersonas,
  personaDefaultSubmit,
  personaDraftDirty,
  personaEditorHeading,
  personaRows,
  personaSaveBody,
} = await import('../src/js/notify-llm-view.js');
const { renderPersonaInto } = await import('../src/js/notify-llm-cards.js');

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
  querySelector(selector) {
    for (const child of this.children) {
      if (child.tagName?.toLowerCase() === selector) return child;
      const found = child.querySelector?.(selector);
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

function findByClass(root, className) {
  const hits = [];
  const walk = node => {
    if (node.className?.split(/\s+/).includes(className)) hits.push(node);
    for (const child of node.children || []) walk(child);
  };
  walk(root);
  return hits;
}

function jsonResponse(status, payload) {
  return { status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(payload) };
}

// ---------- 数据 ----------

function personas({ overridden = false, defaultId = '', extraCard = true } = {}) {
  return {
    revision: 3,
    default_id: defaultId,
    cards: extraCard ? [{ id: 'c1', name: '群友', content: '像群友一样说话', updated_at: 1 }] : [],
    builtin: {
      id: 'builtin',
      name: '大肥鱼',
      content: overridden ? '改过的正文' : '出厂正文',
      overridden,
      updated_at: overridden ? 5 : 0,
    },
  };
}

function notifyData(view) {
  return { config: { llm: { enabled: true, personas: view } } };
}

// 照后端语义回包：cards 里的空 id 由服务端发号；builtin 与 clear_builtin 二选一。
function serverView(body, previous) {
  let issued = 0;
  const cards = body.cards.map((card, index) => ({
    id: card.id || `c-new-${++issued}`,
    name: card.name,
    content: card.content,
    updated_at: index + 1,
  }));
  let builtin = { ...previous.builtin };
  if (body.builtin) {
    builtin = { id: 'builtin', name: body.builtin.name, content: body.builtin.content, overridden: true, updated_at: 9 };
  } else if (body.clear_builtin) {
    builtin = { id: 'builtin', name: '大肥鱼', content: '出厂正文', overridden: false, updated_at: 0 };
  }
  return { revision: previous.revision + 1, default_id: body.default_id, cards, builtin };
}

async function withPanel(view, run) {
  const doc = makeDocument();
  const previousDocument = globalThis.document;
  const previousFetch = globalThis.fetch;
  const previousWindow = globalThis.window;
  const calls = [];
  const confirmCalls = [];
  let current = view;
  globalThis.document = doc;
  globalThis.window = {
    confirm(message) {
      confirmCalls.push(message);
      return true;
    },
  };
  globalThis.fetch = async (url, options = {}) => {
    const body = JSON.parse(options.body);
    calls.push({ url: String(url), body });
    current = serverView(body, current);
    return jsonResponse(200, { success: true, data: current });
  };
  const panel = createLlmPanel({ onReload: async () => {} });
  installSharedFixture(panel);
  panel.wire();
  panel.status({ openid_writer: { node_id: 'local', is_local: true } });
  panel.update(notifyData(view));
  try {
    await run({ doc, panel, els: llmElements(doc), calls, confirmCalls });
  } finally {
    globalThis.document = previousDocument;
    globalThis.fetch = previousFetch;
    if (previousWindow === undefined) delete globalThis.window;
    else globalThis.window = previousWindow;
  }
}

const PERSONA_PATH = '/api/notify/llm/personas';

// ---------- 渲染 ----------

test('内置卡渲染：第一张、内置标签、出厂/已覆盖与三个动作', () => {
  const doc = makeDocument();
  const els = llmElements(doc);

  renderPersonaInto(doc, els, normalizePersonas(personas({ defaultId: '' })), { ready: true });
  const [builtinRow] = els.personaList.children;
  assert.equal(builtinRow.dataset.personaKind, 'builtin');
  assert.equal(builtinRow.dataset.personaId, 'builtin');
  assert.match(builtinRow.textContent, /大肥鱼/);
  assert.equal(findByClass(builtinRow, 'notify-llm-persona-builtin-badge')[0].textContent, '内置');
  assert.equal(findByClass(builtinRow, 'notify-llm-persona-subtitle')[0].textContent, '出厂');
  assert.equal(findByClass(builtinRow, 'notify-llm-persona-restore').length, 0);
  assert.deepEqual(
    findByClass(builtinRow, 'notify-llm-persona-actions')[0].children.map(button => button.textContent),
    ['编辑', '另存为'],
  );
  assert.ok(
    findByClass(builtinRow, 'notify-llm-persona-edit')[0].className.includes('btn-secondary'),
    '人格卡 actions use secondary chrome, not ghost text',
  );

  // 默认下拉：空 default_id 与 "builtin" 在界面上是一件事。
  assert.equal(els.personaDefault.value, 'builtin');
  assert.equal(els.personaDefault.children[0].value, 'builtin');
  assert.equal(els.personaDefault.children[0].textContent, '内置卡：大肥鱼');
  assert.equal(els.personaDefault.children[0].selected, true);
  assert.deepEqual(els.personaDefault.children.map(option => option.value), ['builtin', 'c1']);
  assert.equal(els.personaCount.textContent, '共 2 张');

  renderPersonaInto(doc, els, normalizePersonas(personas({ overridden: true, defaultId: 'builtin' })), { ready: true });
  const [overriddenRow] = els.personaList.children;
  assert.equal(findByClass(overriddenRow, 'notify-llm-persona-subtitle')[0].textContent, '已覆盖');
  assert.deepEqual(
    findByClass(overriddenRow, 'notify-llm-persona-actions')[0].children.map(button => button.textContent),
    ['编辑', '另存为', '恢复默认'],
  );
});

// ---------- 交互 ----------

test('编辑内置卡并保存覆盖：提交 builtin，不带 clear_builtin', async () => {
  await withPanel(personas(), async ({ doc, els, calls }) => {
    const [builtinRow] = els.personaList.children;
    await findByClass(builtinRow, 'notify-llm-persona-edit')[0].click();

    assert.equal(els.personaEditorTitle.textContent, '编辑内置卡');
    assert.equal(els.personaSave.textContent, '保存覆盖');
    assert.equal(els.personaName.value, '大肥鱼');
    assert.equal(els.personaContent.value, '出厂正文');

    els.personaContent.value = '更像大肥鱼了';
    await els.personaSave.click();

    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, PERSONA_PATH);
    assert.deepEqual(calls[0].body, {
      expected_revision: 3,
      default_id: '',
      cards: [{ id: 'c1', name: '群友', content: '像群友一样说话' }],
      builtin: { name: '大肥鱼', content: '更像大肥鱼了' },
    });
    assert.equal('clear_builtin' in calls[0].body, false);
    assert.ok(doc.body.children.some(node => node.textContent === '内置卡已保存'));
    assert.equal(findByClass(els.personaList.children[0], 'notify-llm-persona-subtitle')[0].textContent, '已覆盖');
  });
});

test('另存为：只追加一张空 id 的卡，不碰 builtin', async () => {
  await withPanel(personas(), async ({ doc, els, calls }) => {
    const [builtinRow] = els.personaList.children;
    await findByClass(builtinRow, 'notify-llm-persona-save-as')[0].click();

    assert.equal(els.personaEditorTitle.textContent, '另存为：大肥鱼');
    assert.equal(els.personaSave.textContent, '另存为');
    assert.equal(els.personaContent.value, '出厂正文');

    els.personaName.value = '大肥鱼（我的）';
    await els.personaSave.click();

    assert.equal(calls.length, 1);
    assert.equal('builtin' in calls[0].body, false);
    assert.equal('clear_builtin' in calls[0].body, false);
    assert.deepEqual(calls[0].body.cards, [
      { id: 'c1', name: '群友', content: '像群友一样说话' },
      { id: '', name: '大肥鱼（我的）', content: '出厂正文' },
    ]);
    assert.ok(doc.body.children.some(node => node.textContent === '已另存为「大肥鱼（我的）」'));
    assert.equal(els.personaList.children.length, 3);
  });
});

test('恢复默认：确认后只提交 clear_builtin', async () => {
  await withPanel(personas({ overridden: true, defaultId: 'builtin' }), async ({ doc, els, calls }) => {
    const [builtinRow] = els.personaList.children;
    await findByClass(builtinRow, 'notify-llm-persona-restore')[0].click();

    assert.equal(calls.length, 1);
    assert.deepEqual(calls[0].body, {
      expected_revision: 3,
      default_id: 'builtin',
      cards: [{ id: 'c1', name: '群友', content: '像群友一样说话' }],
      clear_builtin: true,
    });
    assert.equal('builtin' in calls[0].body, false);
    assert.ok(doc.body.children.some(node => node.textContent === '已恢复出厂'));
    assert.equal(findByClass(els.personaList.children[0], 'notify-llm-persona-restore').length, 0);
    assert.equal(findByClass(els.personaList.children[0], 'notify-llm-persona-subtitle')[0].textContent, '出厂');
  });
});

test('默认下拉：空 default_id 选中内置卡，没动过就回传空串', async () => {
  await withPanel(personas({ defaultId: '' }), async ({ els, calls, confirmCalls }) => {
    assert.equal(els.personaDefault.value, 'builtin');

    // 没动下拉就保存：原样回传空串，也不该弹「未保存会丢失」。
    await els.personaSaveDefault.click();
    assert.equal(calls[0].body.default_id, '');
    assert.equal(calls[0].body.cards.length, 1);
    assert.equal(confirmCalls.length, 0);

    // 选了别的卡再保存默认卡，是正常操作，同样不拦。
    els.personaDefault.value = 'c1';
    els.personaDefault.dispatch('change');
    await els.personaSaveDefault.click();
    assert.equal(calls[1].body.default_id, 'c1');
    assert.equal(confirmCalls.length, 0);

    // 主动选过内置卡那一项，才发 "builtin"。
    els.personaDefault.value = 'builtin';
    els.personaDefault.dispatch('change');
    await els.personaSaveDefault.click();
    assert.equal(calls[2].body.default_id, 'builtin');
    assert.equal(confirmCalls.length, 0);
  });
});

test('编辑器里的未保存输入仍会拦一下', async () => {
  await withPanel(personas(), async ({ els, confirmCalls }) => {
    await findByClass(els.personaList.children[0], 'notify-llm-persona-edit')[0].click();
    els.personaContent.value = '改到一半还没保存';
    els.personaContent.dispatch('input');
    els.personaCancel.click();
    assert.equal(confirmCalls.length, 1);
    assert.match(confirmCalls[0], /未保存/);
  });
});

// ---------- 纯函数 ----------

test('人格卡纯函数：行描述、提交体与草稿判断', () => {
  const overridden = personas({ overridden: true, defaultId: 'builtin' });
  const rows = personaRows(overridden);
  assert.equal(rows[0].kind, 'builtin');
  assert.equal(rows[0].subtitle, '已覆盖');
  assert.equal(rows[0].isDefault, true);
  assert.deepEqual(rows[0].actions, ['edit', 'saveAs', 'restore']);
  assert.deepEqual(personaRows(personas())[0].actions, ['edit', 'saveAs']);

  const overrideBody = personaSaveBody(overridden, [], 'builtin', {
    builtin: { name: ' 新名字 ', content: '正文' },
    clearBuiltin: true,
  });
  assert.deepEqual(overrideBody.builtin, { name: '新名字', content: '正文' });
  assert.equal('clear_builtin' in overrideBody, false);

  const clearBody = personaSaveBody(overridden, [], 'builtin', { clearBuiltin: true });
  assert.equal(clearBody.clear_builtin, true);
  assert.equal('builtin' in clearBody, false);

  const keepBody = personaSaveBody(overridden, [], '');
  assert.equal('builtin' in keepBody, false);
  assert.equal('clear_builtin' in keepBody, false);

  assert.equal(personaDefaultSubmit(overridden, null), 'builtin');
  assert.equal(personaDefaultSubmit({ ...overridden, default_id: '' }, null), '');
  assert.equal(personaDefaultSubmit({ ...overridden, default_id: '' }, 'builtin'), 'builtin');

  const blank = { ...overridden, default_id: '' };
  assert.equal(personaDraftDirty(blank, { open: false, mode: 'card', id: '' }, null, '', ''), false);
  assert.equal(personaDraftDirty(blank, { open: false, mode: 'card', id: '' }, 'builtin', '', ''), false);
  assert.equal(personaDraftDirty(blank, { open: false, mode: 'card', id: '' }, 'c1', '', ''), true);
  assert.equal(personaEditorHeading({ open: true, mode: 'builtin', id: '' }, overridden), '编辑内置卡');
});
