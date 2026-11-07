// 资源安装面板：索引健康条、转换报告用语、安装与启用分开。纯函数 + 假 DOM。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';

if (!globalThis.document) globalThis.document = { addEventListener() {} };

const { indexHealthLine, conversionReportLine, presetMatches } = await import('../src/js/notify-llm-resource.js');
const { STICKER_IDS, normalizeStickerRules } = await import('../src/js/notify-llm-sticker-view.js');
const { renderStickerManager } = await import('../src/js/notify-llm-sticker-cards.js');
const { bindPersonaPresets } = await import('../src/js/notify-llm-preset-forms.js');

class FakeElement {
  constructor(tagName) {
    this.tagName = String(tagName).toUpperCase();
    this.id = '';
    this.children = [];
    this.dataset = {};
    this.hidden = false;
    this.disabled = false;
    this.checked = false;
    this.value = '';
    this.type = 'button';
    this.className = '';
    this.classList = { toggle() {}, add() {}, remove() {} };
  }

  append(...nodes) {
    for (const node of nodes) if (node != null) this.children.push(node);
  }

  replaceChildren(...nodes) {
    this.children = [];
    this.append(...nodes);
  }

  addEventListener() {}
  setAttribute() {}
  getAttribute() { return null; }

  get textContent() {
    if (this.children.length === 0) return this._text || '';
    return this.children.map(child => child.textContent ?? '').join('');
  }

  set textContent(value) {
    this._text = String(value);
    this.children = [];
  }
}

function stickerDocument() {
  const nodes = new Map();
  const doc = {
    createElement(tag) { return new FakeElement(tag); },
    getElementById(id) { return nodes.get(id) || null; },
    querySelectorAll() { return []; },
  };
  for (const id of Object.values(STICKER_IDS)) nodes.set(id, new FakeElement('div'));
  return doc;
}

const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');

test('index health names count source and time, and a failure is not an empty success', () => {
  const ok = indexHealthLine({
    sources: [{
      label: 'AstrBot 表情包社区索引',
      ok: true,
      pack_count: 15,
      refreshed_at: '2026-11-03T04:22:43Z',
    }],
    total: 15,
  });
  assert.equal(ok, '已加载 15 个 · 来源 AstrBot 表情包社区索引 · 刷新于 2026-11-03 12:22');

  const fail = indexHealthLine({
    sources: [{ label: 'AstrBot 表情包社区索引', ok: false, error_zh: '无法连接 GitHub，请重试' }],
    total: 0,
  });
  assert.equal(fail, '索引不可用 · 来源 AstrBot 表情包社区索引 · 刷新失败：无法连接 GitHub，请重试');
  assert.equal(fail.includes('已加载'), false);

  const emptyIndex = indexHealthLine({
    sources: [{ label: '暂无公开索引', ok: true, pack_count: 0 }],
    total: 0,
    public_index: null,
    note_zh: '暂无公开索引 · 请用 ZIP 或 HTTPS 网址安装到本机',
  });
  assert.equal(emptyIndex, '暂无公开索引 · 请用 ZIP 或 HTTPS 网址安装到本机');
  assert.equal(emptyIndex.includes('已加载 0'), false);
});

test('conversion report uses the panel words for mapped, folded, and dropped', () => {
  assert.equal(conversionReportLine({ action: 'folded', note_zh: '系统设定 / 人设消息已写入正文' }), '已折入正文 · 系统设定 / 人设消息已写入正文');
  assert.equal(conversionReportLine({ action: 'dropped', note_zh: 'world lore 不进人格卡，也不进知识库' }), '未安装 · world lore 不进人格卡，也不进知识库');
  assert.equal(conversionReportLine({ action: 'mapped', note_zh: '名称 ← 文文' }), '已映射 · 名称 ← 文文');
  assert.equal(presetMatches({ name: '文文', description: '陪伴', keywords: [] }, '文'), true);
  assert.equal(presetMatches({ name: '文文', description: '', keywords: [] }, '别的'), false);
});

test('a failed sticker index does not paint a successful empty plaza', () => {
  const doc = stickerDocument();
  const state = {};
  const gallery = { packs: [], items: [], rules: normalizeStickerRules(), groups: [] };
  renderStickerManager(doc, state, { stickerGallery: gallery }, {}, false);
  state.stickersUI.communityLoaded = true;
  state.stickersUI.community = [];
  state.stickersUI.communityMeta = {
    sources: [{ label: 'AstrBot 表情包社区索引', ok: false, error_zh: '无法连接 GitHub，请重试' }],
    total: 0,
  };
  renderStickerManager(doc, state, { stickerGallery: gallery }, {}, false);
  const health = doc.getElementById(STICKER_IDS['community-health']).textContent;
  const list = doc.getElementById(STICKER_IDS['community-list']).textContent;
  assert.match(health, /索引不可用/);
  assert.equal(list.includes('没有匹配'), false);
  assert.equal(list.includes('已加载 0'), false);
});

test('an installed community pack offers edit separately from install', () => {
  const doc = stickerDocument();
  const state = { stickersUI: {
    tab: 'market', pack: 'demo', category: '*', filter: '', page: 0, selected: new Set(),
    targetPack: '', targetCategory: '', packDraft: null, categoryDraft: null, rulesDraft: null,
    ruleScope: 'default', communityQuery: '', communityLoaded: true,
    community: [{ id: 'demo', name: 'Demo', description: 'd', maintainer: 'a', license: 'MIT' }],
    communityMeta: { sources: [{ label: 'AstrBot 表情包社区索引', ok: true, refreshed_at: '2026-11-03T04:22:43Z' }], total: 1 },
  } };
  renderStickerManager(doc, state, {
    stickerGallery: { packs: [{ id: 'demo', name: 'Demo', enabled: false, categories: {} }], items: [], rules: normalizeStickerRules(), groups: [] },
  }, {}, false);
  const list = doc.getElementById(STICKER_IDS['community-list']).textContent;
  assert.match(list, /编辑/);
  assert.match(list, /已安装/);
});

test('preset preview lists the report and keeps install off the failed index', () => {
  const nodes = new Map();
  const doc = {
    createElement(tag) { return new FakeElement(tag); },
    getElementById(id) { return nodes.get(id) || null; },
  };
  for (const id of [
    'notify-llm-persona-presets',
    'notify-llm-persona-presets-health',
    'notify-llm-persona-presets-list',
    'notify-llm-persona-presets-preview',
    'notify-llm-persona-presets-preview-body',
    'notify-llm-persona-presets-preview-report',
    'notify-llm-persona-presets-install',
    'notify-llm-persona-presets-error',
  ]) nodes.set(id, new FakeElement(id.includes('list') || id.includes('report') ? 'div' : 'p'));
  const binding={writer:'ny',namespace:'a'.repeat(64)};
  const state = { busy: false, view: { ready: true, sharedEdit:{version:1,writable:true,writer:'ny',binding} } };
  const bound = bindPersonaPresets({ doc, state, getView: () => state.view, setBusy() {}, reload() {}, notify() {}, openCard() {} });
  state.personaPresets = {
    loaded: true,
    entries: [{ name: '文文', description: '陪伴猫娘', keywords: ['文文'] }],
    meta: { sources: [{ label: 'ChatLuna 公开预设', ok: true, refreshed_at: '2026-11-03T04:22:43Z' }], total: 1 },
    query: '',
    preview: {
      content: '【系统】\n你是文文',
      conversion_report: [{ action: 'dropped', note_zh: '模板变量仅 ChatLuna 可用，已跳过' }],
    },
    previewName: '文文',
    previewBinding: binding,
  };
  bound.paint();
  assert.match(doc.getElementById('notify-llm-persona-presets-health').textContent, /已加载 1 个 · 来源 ChatLuna 公开预设/);
  assert.match(doc.getElementById('notify-llm-persona-presets-preview-report').textContent, /未安装 · 模板变量仅 ChatLuna 可用，已跳过/);
  assert.equal(doc.getElementById('notify-llm-persona-presets-install').disabled, false);
  assert.match(doc.getElementById('notify-llm-persona-presets-list').textContent, /预览/);
});

test('panel copy keeps install apart from enable', () => {
  assert.match(html, /notify-sticker-community-health/);
  assert.match(html, /安装为新的可编辑卡，当前默认卡保持不变。要改用这张卡，在列表中选用这张人格。/);
  assert.match(html, /写入本机知识包目录，不导入知识库。导入后的文档在列表中编辑；远程索引不覆盖本机内容。/);
  assert.match(html, /将所选文档导入知识库。仅安装到本机的包不会导入。/);
  assert.match(html, /id="notify-llm-packs-install-submit">安装到本机/);
  assert.match(html, /id="notify-llm-knowledge-import-submit">导入到知识库/);
});
