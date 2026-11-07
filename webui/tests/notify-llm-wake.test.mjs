// 群助手「什么时候能插话」：wake 的默认值、词表解析/校验、脏比对与面板接线。
import test from 'node:test';
import assert from 'node:assert/strict';
import { installSharedFixture } from './shared-settings-fixture.mjs';
import { readFile } from 'node:fs/promises';

// dom.js / dialog.js 在模块加载时就挂 document 监听，所以先给个空壳再动态 import。
if (!globalThis.document) globalThis.document = { addEventListener() {} };

const {
  IDS,
  WAKE_DEFAULT_KEYWORDS,
  WAKE_KEYWORD_MAX_CHARS,
  WAKE_MAX_KEYWORDS,
  llmElements,
  llmPatch,
  llmPatchMatches,
  llmView,
  normalizeWake,
  parseWakeKeywords,
  validateLlmPatch,
  validateWake,
  wakeKeywordsText,
  wakePatch,
} = await import('../src/js/notify-llm-view.js');
const { renderWakeInto, updateWakeKeywordCount } = await import('../src/js/notify-llm-cards.js');
const { createLlmPanel } = await import('../src/js/notify-llm-forms.js');

const DEFAULT_WAKE = {
  name: true,
  topic: false,
  permille: 0,
  keywords: [...WAKE_DEFAULT_KEYWORDS],
};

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

function jsonResponse(status, payload) {
  return { status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(payload) };
}

function notifyData(wake = DEFAULT_WAKE) {
  return {
    revision: 11,
    secret_revision: 4,
    config: { llm: { enabled: true, auto: true, wake } },
    llm: {},
  };
}

function savedData(body) {
  const llm = body.config.llm;
  return {
    revision: 12,
    secret_revision: 4,
    config: { llm: { ...llm, providers: llm.providers || [] } },
    llm: {},
  };
}

async function withPanel(wake, run, respond = savedData) {
  const doc = makeDocument();
  const previousDocument = globalThis.document;
  const previousFetch = globalThis.fetch;
  const calls = [];
  globalThis.document = doc;
  globalThis.fetch = async (url, options = {}) => {
    const body = JSON.parse(options.body || '{}');
    calls.push({ url: String(url), body });
    const result = respond(body);
    return result.status ? result : jsonResponse(200, { success: true, data: result });
  };
  const panel = createLlmPanel({ onReload: async () => {} });
  installSharedFixture(panel);
  panel.wire();
  panel.status({ openid_writer: { node_id: 'local', is_local: true } });
  panel.update(notifyData(wake));
  try {
    await run({ doc, panel, els: llmElements(doc), calls });
  } finally {
    globalThis.document = previousDocument;
    globalThis.fetch = previousFetch;
  }
}

// ---------- 默认值与 patch ----------

test('缺字段时用默认 wake，显式字段按后端语义归一', () => {
  assert.deepEqual(normalizeWake(undefined), DEFAULT_WAKE);
  assert.deepEqual(llmView({}).wake, DEFAULT_WAKE);
  assert.deepEqual(llmView(notifyData()).wake, DEFAULT_WAKE);
  assert.deepEqual(
    llmView({ config: { llm: { wake: { name: false, topic: true, permille: 999, keywords: [' 直播 ', '', ' 开播 '] } } } }).wake,
    { name: false, topic: true, permille: 200, keywords: ['直播', '开播'] },
  );
  // 空数组是「一个词都不看」，不是「缺字段」，不能回落成默认六个词。
  assert.deepEqual(normalizeWake({ keywords: [] }).keywords, []);
});

test('wakePatch 回落已保存值、去掉空行并夹取 permille', () => {
  const saved = { name: false, topic: true, permille: 40, keywords: ['直播', '开播'] };
  assert.deepEqual(wakePatch({}, saved), saved);
  assert.deepEqual(
    wakePatch({ name: true, topic: false, permille: '999', keywords: ' 直播 \n\n 开播 ' }, saved),
    { name: true, topic: false, permille: 200, keywords: ['直播', '开播'] },
  );
  // 数字框清空时不能把已保存的 40 当成 0。
  assert.equal(wakePatch({ permille: '' }, saved).permille, 40);
  assert.equal(wakePatch({ permille: -5 }, saved).permille, 0);
  assert.equal(wakePatch({ permille: 150.6 }, saved).permille, 151);
});

test('llmPatch 带 wake 才发 wake，回读比对包括四项', () => {
  assert.equal('wake' in llmPatch({}), false);
  const input = {
    enabled: true,
    switches: { auto: true },
    wake: { name: false, topic: true, permille: 30, keywords: [' 直播 ', '', '开播'] },
  };
  const patch = llmPatch(input);
  assert.deepEqual(patch.wake, { name: false, topic: true, permille: 30, keywords: ['直播', '开播'] });
  const saved = { ...patch };
  assert.equal(llmPatchMatches(patch, saved), true);
  assert.equal(llmPatchMatches(patch, { ...saved, wake: { ...saved.wake, name: true } }), false);
  assert.equal(llmPatchMatches(patch, { ...saved, wake: { ...saved.wake, topic: false } }), false);
  assert.equal(llmPatchMatches(patch, { ...saved, wake: { ...saved.wake, permille: 40 } }), false);
  assert.equal(llmPatchMatches(patch, { ...saved, wake: { ...saved.wake, keywords: ['开播', '直播'] } }), false);
  // patch 里没 wake 的老调用方不参与 wake 比对。
  const oldPatch = llmPatch({});
  assert.equal(llmPatchMatches(oldPatch, { ...oldPatch, wake: DEFAULT_WAKE }), true);
});

// ---------- 词表解析与校验 ----------

test('词表按行解析、去空白，文本与数组互转', () => {
  assert.deepEqual(parseWakeKeywords('直播\r\n\r\n 开播 \n'), ['直播', '开播']);
  assert.deepEqual(parseWakeKeywords(''), []);
  assert.equal(wakeKeywordsText(['直播', '开播']), '直播\n开播');
  assert.equal(wakeKeywordsText(undefined), '');
  assert.deepEqual(parseWakeKeywords('a\nb\n  '), ['a', 'b']);
});

test('词表最多 12 个、每个按码点最多 16 字，空行报错', () => {
  assert.equal(validateWake({ keywords: [] }), '');
  assert.equal(validateWake({ keywords: ['鱼'.repeat(WAKE_KEYWORD_MAX_CHARS)] }), '');
  assert.equal(validateWake({ keywords: ['🐟'.repeat(WAKE_KEYWORD_MAX_CHARS)] }), '');
  assert.equal(
    validateWake({ keywords: ['鱼'.repeat(WAKE_KEYWORD_MAX_CHARS + 1)] }),
    `「${'鱼'.repeat(WAKE_KEYWORD_MAX_CHARS + 1)}」太长了，话题词最多 ${WAKE_KEYWORD_MAX_CHARS} 个字。`,
  );
  assert.equal(
    validateWake({ keywords: ['🐟'.repeat(WAKE_KEYWORD_MAX_CHARS + 1)] }),
    `「${'🐟'.repeat(WAKE_KEYWORD_MAX_CHARS + 1)}」太长了，话题词最多 ${WAKE_KEYWORD_MAX_CHARS} 个字。`,
  );
  assert.equal(
    validateWake({ keywords: Array.from({ length: WAKE_MAX_KEYWORDS + 1 }, (_, i) => `w${i}`) }),
    `话题词最多 ${WAKE_MAX_KEYWORDS} 个，当前 ${WAKE_MAX_KEYWORDS + 1} 个。`,
  );
  assert.equal(validateWake({ keywords: ['直播', '  '] }), '话题词不能是空行。');
  // textarea 里手打的空白行在 parseWakeKeywords / wakePatch 阶段就丢了，不会阻塞保存。
  assert.deepEqual(parseWakeKeywords('直播\n\n  \n开播'), ['直播', '开播']);
  const problem = validateLlmPatch({ pins: [], aliases: [], wake: { keywords: ['鱼'.repeat(17)] } });
  assert.match(problem[0], /最多 16 个字/);
});

// ---------- 渲染 ----------

test('renderWakeInto 按 id 填充勾选、词表、计数与禁用态', () => {
  const doc = makeDocument();
  const els = llmElements(doc);
  for (const key of ['wakeName', 'wakeTopic', 'wakeKeywords', 'wakeChance', 'wakeKeywordCount', 'wakeError']) {
    assert.ok(els[key], `假 DOM 里必须有 ${key}`);
  }

  renderWakeInto(doc, els, { name: false, topic: true, permille: 30, keywords: ['直播', '开播'] }, false);
  assert.equal(els.wakeName.checked, false);
  assert.equal(els.wakeTopic.checked, true);
  assert.equal(els.wakeKeywords.value, '直播\n开播');
  assert.equal(els.wakeChance.checked, true);
  assert.equal(els.wakeKeywordCount.textContent, '2/12');
  assert.equal(els.wakeKeywordCount.dataset.tone, '');
  assert.equal(els.wakeError.hidden, true);

  renderWakeInto(doc, els, normalizeWake({ permille: 500, keywords: Array.from({ length: 13 }, (_, i) => `w${i}`) }), true);
  assert.equal(els.wakeChance.checked, true);
  assert.equal(els.wakeKeywordCount.textContent, '13/12');
  assert.equal(els.wakeKeywordCount.dataset.tone, 'warn');
  assert.equal(els.wakeName.disabled, true);
  assert.equal(els.wakeTopic.disabled, true);
  assert.equal(els.wakeKeywords.disabled, true);
  assert.equal(els.wakeChance.disabled, true);

  // 单行超长也要把计数标黄。
  els.wakeKeywords.value = '鱼'.repeat(WAKE_KEYWORD_MAX_CHARS + 1);
  updateWakeKeywordCount(els);
  assert.equal(els.wakeKeywordCount.textContent, '1/12');
  assert.equal(els.wakeKeywordCount.dataset.tone, 'warn');

  // 元素不全的旧页面/旧假 DOM 直接跳过，不能炸。
  assert.doesNotThrow(() => renderWakeInto(doc, {}, undefined, false));
});

test('页面骨架有 wake 控件、默认占位与关键文案', async () => {
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  for (const id of [
    'notify-llm-wake-name',
    'notify-llm-wake-topic',
    'notify-llm-wake-keyword-count',
    'notify-llm-wake-keywords',
    'notify-llm-wake-chance',
    'notify-llm-wake-error',
    'notify-llm-wake-note',
  ]) {
    assert.match(html, new RegExp(`id="${id}"`), `页面里必须有 #${id}`);
  }
  assert.match(html, /没有 Jev 时/);
  assert.match(html, /名字命中/);
  assert.match(html, /名字出现时可作为插话线索/);
  assert.match(html, /话题命中/);
  assert.match(html, /关闭时勾选后才按词接话/);
  assert.match(html, /考虑其他群消息/);
  assert.match(html, /所有候选都按上方插话意愿和近期回复密度抽样/);
  assert.match(html, /Jev 关闭时按这些规则插话/);
  assert.match(html, /type="checkbox" id="notify-llm-wake-chance"/);
  assert.doesNotMatch(html, /class="notify-llm-wake-unit"/);
  for (const word of WAKE_DEFAULT_KEYWORDS) assert.match(html, new RegExp(word));
});

// ---------- 面板接线 ----------

test('面板加载填 wake；改动标脏并随保存发出，回读后重渲染', async () => {
  await withPanel(undefined, async ({ els, calls }) => {
    assert.equal(els.wakeName.checked, true);
    assert.equal(els.wakeTopic.checked, false);
    assert.equal(els.wakeChance.checked, false);
    assert.equal(els.wakeKeywords.value, WAKE_DEFAULT_KEYWORDS.join('\n'));
    assert.equal(els.wakeKeywordCount.textContent, '6/12');

    els.wakeName.checked = false;
    els.wakeName.dispatch('change');
    els.wakeTopic.checked = true;
    els.wakeTopic.dispatch('change');
    els.wakeChance.checked = true;
    els.wakeChance.dispatch('change');
    els.wakeKeywords.value = ' 直播 \n\n开播\n';
    els.wakeKeywords.dispatch('input');

    assert.equal(els.wakeKeywordCount.textContent, '2/12');
    assert.equal(els.configDirty.hidden, false);

    await els.saveConfig.click();

    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, '/api/notify');
    assert.deepEqual(calls[0].body.config.llm.wake, {
      name: false,
      topic: true,
      permille: 1,
      keywords: ['直播', '开播'],
    });
    assert.equal(calls[0].body.expected_revision, 11);
    // 回读后的视图重新画进表单。
    assert.equal(els.wakeName.checked, false);
    assert.equal(els.wakeTopic.checked, true);
    assert.equal(els.wakeChance.checked, true);
    assert.equal(els.wakeKeywordCount.textContent, '2/12');
    assert.equal(els.wakeError.hidden, true);
  });
});

test('面板预校验失败只亮 wake 错误，不发请求', async () => {
  await withPanel(undefined, async ({ els, calls }) => {
    els.wakeKeywords.value = Array.from({ length: 13 }, (_, i) => `话题${i + 1}`).join('\n');
    els.wakeKeywords.dispatch('input');
    await els.saveConfig.click();

    assert.equal(calls.length, 0);
    assert.equal(els.wakeError.hidden, false);
    assert.equal(els.wakeError.textContent, '话题词最多 12 个，当前 13 个。');
  });
});

test('后端 400 的 llm.wake 校验错误写进 wake 错误位', async () => {
  const failed = () => jsonResponse(400, {
    success: false,
    message: '话题词不能是空行',
    data: { code: 'invalid_field', field: 'llm.wake' },
  });
  await withPanel(DEFAULT_WAKE, async ({ els, calls }) => {
    await els.saveConfig.click();
    assert.equal(calls.length, 1);
    assert.equal(els.wakeError.hidden, false);
    assert.match(els.wakeError.textContent, /话题词不能是空行（llm\.wake）/);
  }, failed);
});
