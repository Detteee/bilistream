// 群助手「表情包」图库：名字分组、缩略图、上传 / 删除接线与错误码。
// 纯函数 + 假 DOM，不连网；上传用真的 File 对象验证 POST 原始字节。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';

// dom.js -> dialog.js 在模块顶层就会登记 document 监听，必须先给一个桩。
if (!globalThis.document) globalThis.document = { addEventListener() {} };

const {
  IDS,
  LLM_SWITCHES,
  initNotifyLlm,
  llmElements,
  llmPatch,
  llmView,
  notifyLlmUpdate,
  notifyLlmStatus,
  renderLlmInto,
  renderStickersInto,
  stickerDeletePath,
  stickerErrorMessage,
  stickerGroups,
  stickerNameFromFile,
  stickerPreviewPath,
  stickerUploadPath,
} = await import('../src/js/notify-llm.js');

class FakeElement {
  constructor(tagName) {
    this.tagName = String(tagName).toUpperCase();
    this.id = '';
    this.children = [];
    this.dataset = {};
    this.attributes = new Map();
    this.listeners = new Map();
    this._text = '';
    this.className = '';
    this.hidden = false;
    this.disabled = false;
    this.checked = false;
    this.value = '';
    this.type = '';
    this.placeholder = '';
    this.title = '';
    this.selected = false;
    this.spellcheck = true;
    this.maxLength = 0;
    this.src = '';
    this.alt = '';
    this.loading = '';
    this.decoding = '';
    this.accept = '';
    this.files = [];
    this.classList = { toggle() {}, add() {}, remove() {}, contains() { return false; } };
  }

  get childElementCount() {
    return this.children.length;
  }

  querySelector(selector) {
    const tag = String(selector || '').toUpperCase();
    const walk = (nodes) => {
      for (const node of nodes || []) {
        if (node?.tagName === tag) return node;
        const hit = walk(node?.children);
        if (hit) return hit;
      }
      return null;
    };
    return walk(this.children);
  }

  append(...nodes) {
    for (const node of nodes) {
      if (node !== null && node !== undefined) this.children.push(node);
    }
  }

  replaceChildren(...nodes) {
    this.children = [];
    this.append(...nodes);
  }

  appendChild(node) {
    this.append(node);
    return node;
  }

  remove() {
    this.removed = true;
  }

  setAttribute(name, value) { this.attributes.set(String(name), String(value)); }
  getAttribute(name) { return this.attributes.has(String(name)) ? this.attributes.get(String(name)) : null; }
  removeAttribute(name) { this.attributes.delete(String(name)); }
  addEventListener(type, listener) { this.listeners.set(String(type), listener); }
  focus() {}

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
    let tag = 'div';
    if (id === IDS.pins) tag = 'textarea';
    else if (id === IDS.model) tag = 'select';
    else if (id === IDS.stickerName) tag = 'input';
    else if (id === IDS.stickerFile) tag = 'input';
    else if (id === IDS.stickerAdd) tag = 'button';
    const node = new FakeElement(tag);
    node.id = id;
    nodes.set(id, node);
  }
  nodes.get(IDS.enabled).type = 'checkbox';
  nodes.get(IDS.stickerName).type = 'text';
  nodes.get(IDS.stickerFile).type = 'file';
  nodes.get(IDS.stickerAdd).type = 'button';
  doc.body = new FakeElement('body');
  return doc;
}

function collect(root, out = []) {
  if (!root || typeof root !== 'object') return out;
  if (root.id) out.push(root);
  if (Array.isArray(root.children)) for (const child of root.children) collect(child, out);
  return out;
}

function findByClass(root, className) {
  const out = [];
  const walk = node => {
    if (!node || typeof node !== 'object') return;
    if (typeof node.className === 'string' && node.className.split(/\s+/).includes(className)) out.push(node);
    if (Array.isArray(node.children)) for (const child of node.children) walk(child);
  };
  walk(root);
  return out;
}

function sticker(name, seed, at = 1) {
  const file = `${String(seed).repeat(32).slice(0, 32)}.png`;
  return { name, file, bytes: 4, at };
}

function notifyData(stickers = []) {
  return {
    revision: 11,
    secret_revision: 4,
    config: {
      llm: {
        enabled: true,
        episodic: true,
        members: true,
        auto: false,
        direct: true,
        knowledge: true,
        stickers: true,
        model: '',
        pins: [],
        providers: [],
      },
    },
    llm: { memory: [], members: [], selection: '', stickers: { items: stickers } },
  };
}

function renderStickers(items) {
  const doc = makeDocument();
  const els = llmElements(doc);
  renderStickersInto(doc, els, items);
  return { doc, els };
}

function jsonResponse(status, payload) {
  return {
    status,
    ok: status >= 200 && status < 300,
    text: async () => JSON.stringify(payload),
  };
}

test('名字分组与小计：同名归一组，组间按首次出现顺序', () => {
  const items = [
    sticker('开心', 'a', 1),
    sticker('疑惑', 'b', 2),
    sticker('开心', 'c', 3),
  ];
  const groups = stickerGroups(items);
  assert.deepEqual(groups.map(group => group.name), ['开心', '疑惑']);
  assert.deepEqual(groups.map(group => group.items.length), [2, 1]);
  assert.deepEqual(stickerGroups([{ name: '', file: 'a'.repeat(32) }, { name: '空句柄', file: '' }]), []);

  const { els } = renderStickers(items);
  assert.equal(els.stickerCount.textContent, '2 个名字 · 3 张');
  assert.deepEqual(
    findByClass(els.stickerGroups, 'notify-llm-sticker-group-title').map(node => node.textContent),
    ['开心', '疑惑'],
  );
  assert.deepEqual(
    findByClass(els.stickerGroups, 'cluster-badge').map(node => node.textContent),
    ['2 张', '1 张'],
  );
});

test('空态：没有名字时显示提示与 0 / 0，有内容时收起', () => {
  const empty = renderStickers([]).els;
  assert.equal(empty.stickerEmpty.hidden, false);
  assert.equal(empty.stickerCount.textContent, '0 个名字 · 0 张');
  assert.equal(findByClass(empty.stickerGroups, 'notify-llm-sticker-group').length, 0);

  const filled = renderStickers([sticker('开心', 'a')]).els;
  assert.equal(filled.stickerEmpty.hidden, true);
});

test('缩略图走同源 GET，alt / lazy / cover 都在', async () => {
  const item = sticker('开心', 'a');
  const { els } = renderStickers([item]);
  const images = findByClass(els.stickerGroups, 'notify-llm-sticker-thumb');
  assert.equal(images.length, 1);
  assert.equal(images[0].src, `/api/notify/llm/stickers/${item.file}`);
  assert.equal(images[0].alt, '开心');
  assert.equal(images[0].loading, 'lazy');
  assert.equal(stickerPreviewPath(item.file), `/api/notify/llm/stickers/${item.file}`);
  assert.equal(stickerPreviewPath('a b.png'), '/api/notify/llm/stickers/a%20b.png');
  assert.equal(stickerDeletePath('a b.png'), '/api/notify/llm/stickers/a%20b.png');

  const css = await readFile(new URL('../src/styles.css', import.meta.url), 'utf8');
  assert.match(css, /\.notify-llm-sticker-thumb\s*\{[^}]*width: 72px;[^}]*height: 72px;[^}]*object-fit: cover;/);
});

test('远程共用设置 writer 不限制本地图库上传与删除；POST 原始字节且 DELETE 带 file', async () => {
  const doc = makeDocument();
  const previousDocument = globalThis.document;
  const previousFetch = globalThis.fetch;
  const previousWindow = globalThis.window;
  const calls = [];
  let reloads = 0;
  let confirms = 0;
  globalThis.document = doc;
  globalThis.window = { confirm: () => { confirms += 1; return true; } };
  const file = new File([new Uint8Array([0x89, 0x50, 0x4e, 0x47])], '开心 & 猫.png', { type: 'image/png' });
  const uploaded = { name: '开心 & 猫', file: `${'f'.repeat(32)}.png`, bytes: 4, at: 1 };
  globalThis.fetch = async (url, options = {}) => {
    calls.push({ url: String(url), options });
    if (options.method === 'POST') return jsonResponse(200, { success: true, data: { sticker: uploaded } });
    if (options.method === 'DELETE') return jsonResponse(200, { success: true, data: { deleted: uploaded.file } });
    return jsonResponse(200, { success: true, data: {} });
  };
  try {
    initNotifyLlm(async () => { reloads += 1; });
    notifyLlmStatus({ openid_writer: { node_id: 'remote', is_local: false } });
    notifyLlmUpdate(notifyData([]));
    const els = llmElements(doc);
    els.stickerFile.files = [file];
    els.stickerFile.listeners.get('change')();
    assert.equal(els.stickerName.value, '开心 & 猫', '名字为空时用文件名兜底');

    els.stickerName.value = '开心 & 猫';
    await els.stickerAdd.listeners.get('click')();
    const post = calls.find(call => call.options.method === 'POST');
    assert.ok(post, '没有发出 POST');
    assert.equal(post.url, `/api/notify/llm/stickers?name=${encodeURIComponent('开心 & 猫')}`);
    assert.equal(post.url, stickerUploadPath('开心 & 猫'));
    assert.equal(post.options.body, file, 'body 必须是文件本身，不是 multipart');
    assert.equal(post.options.headers['Content-Type'], 'image/png');
    assert.equal(els.stickerName.value, '', '成功后清空名字');
    assert.equal(els.stickerFile.value, '', '成功后清空文件选择');
    assert.equal(reloads, 1, '成功后重拉面板');
    assert.ok(doc.body.children.some(node => node.textContent === '表情包已上传'));

    notifyLlmUpdate(notifyData([{ ...uploaded, name: '开心' }]));
    const buttons = findByClass(els.stickerGroups, 'notify-llm-sticker-delete');
    assert.equal(buttons.length, 1);
    assert.equal(buttons[0].getAttribute('data-file'), uploaded.file, '删除按钮要带对句柄');
    await buttons[0].listeners.get('click')();
    const remove = calls.find(call => call.options.method === 'DELETE');
    assert.ok(remove, '没有发出 DELETE');
    assert.equal(remove.url, stickerDeletePath(uploaded.file));
    assert.equal(remove.url, `/api/notify/llm/stickers/${uploaded.file}`);
    assert.equal(confirms, 1, '删除前要弹确认');
    assert.equal(reloads, 2, '删除后重拉面板');
    assert.ok(doc.body.children.some(node => node.textContent === '表情包已删除'));
  } finally {
    globalThis.document = previousDocument;
    globalThis.fetch = previousFetch;
    if (previousWindow === undefined) delete globalThis.window;
    else globalThis.window = previousWindow;
  }
});

test('错误码映射成可读中文，未知错误回落服务端文案', () => {
  assert.equal(stickerErrorMessage({ body: { data: { code: 'too_large', field: 'sticker' } } }), '单张不能超过 8 MiB。');
  assert.equal(stickerErrorMessage({ body: { data: { code: 'unsupported_type' } } }), '只收 jpeg/png/gif/webp 图片。');
  assert.equal(stickerErrorMessage({ body: { data: { code: 'invalid_name' } } }), '名字要 1–12 个字，且不能带控制字符。');
  assert.equal(stickerErrorMessage({ code: 'too_large' }), '单张不能超过 8 MiB。');
  assert.match(stickerErrorMessage({ body: { data: { code: 'gallery_full' } } }), /2000 张/);
  assert.match(stickerErrorMessage({ body: { data: { code: 'gallery_total' } } }), /512 MiB/);
  assert.equal(stickerErrorMessage({ body: { data: {}, message: '没有这张表情包' } }), '没有这张表情包');
  assert.equal(stickerErrorMessage({}), '上传失败，请稍后重试。');
});

test('文件名兜底：去扩展名、去控制字符、按字符截 12 个', () => {
  assert.equal(stickerNameFromFile('开心大笑.png'), '开心大笑');
  assert.equal(stickerNameFromFile('a.b.c.webp'), 'a.b.c');
  assert.equal(stickerNameFromFile('没有扩展名'), '没有扩展名');
  assert.equal(stickerNameFromFile(' 开心.png '), '开心');
  assert.equal(stickerNameFromFile('开\u0000心.png'), '开心');
  assert.equal(Array.from(stickerNameFromFile('一二三四五六七八九十甲乙丙丁.png')).length, 12);
  assert.equal(stickerNameFromFile('一二三四五六七八九十甲乙丙丁.png'), '一二三四五六七八九十甲乙');
  assert.equal(stickerNameFromFile(''), '');
});

test('stickers 开关不再是 pending，关闭会进 PUT patch', () => {
  const stickers = LLM_SWITCHES.find(item => item.key === 'stickers');
  assert.ok(stickers, '必须有表情包开关');
  assert.equal(stickers.pending, undefined, '后端接线完成后不该再置灰');
  assert.equal(stickers.label, '表情包');
  assert.match(stickers.help, /图库为空时等于关/);
  assert.match(stickers.help, /不会发图/);
  assert.match(stickers.help, /分类/);
  assert.equal(llmPatch({ switches: { stickers: false } }).stickers, false);
  assert.equal(llmPatch({ switches: {} }).stickers, true);

  const doc = makeDocument();
  const els = llmElements(doc);
  renderLlmInto(doc, els, llmView(notifyData([])), { busy: false });
  // 表情包开关画在「人格」页的开关容器里（没有那个容器时落回总表）。
  const input = collect(els.switchesPersona || els.switches).find(node => node.id === 'notify-llm-switch-stickers');
  assert.ok(input, '缺少 stickers 开关');
  assert.equal(input.disabled, false);
  assert.equal(input.checked, true);
});

test('页面骨架：区块在「人格」页签内、保存按钮之前，属性与空态齐全', async () => {
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  const persona = html.indexOf('id="notify-llm-panel-persona"');
  const memory = html.indexOf('id="notify-llm-panel-memory"');
  const stickers = html.indexOf('id="notify-llm-stickers"');
  const save = html.indexOf('id="notify-llm-save-config"');
  assert.ok(persona > 0 && stickers > persona && stickers < memory, '表情包区块在「人格」页签内');
  assert.ok(save > stickers, '表情包区块要在保存按钮之前');

  for (const id of ['notify-llm-sticker-count', 'notify-sticker-library', 'notify-sticker-market',
    'notify-sticker-rules', 'notify-sticker-browse-pack', 'notify-sticker-browse-category',
    'notify-sticker-grid', 'notify-sticker-upload-file', 'notify-sticker-import-file',
    'notify-sticker-rule-save', 'notify-sticker-error']) {
    assert.match(html, new RegExp(`id="${id}"`), `sticker manager wiring includes ${id}`);
  }
  assert.match(html, /id="notify-sticker-upload-file"[^>]*accept="image\/png,image\/jpeg,image\/gif,image\/webp"/);
  assert.match(html, /id="notify-sticker-error"[^>]*role="alert"/);
  assert.match(html, /使用规则/);
  assert.match(html, /每个包最多 128 个分类/);
});
