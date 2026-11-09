// 群助手面板：提供商卡片、模型目录、情景记忆、人格卡与名册联动。
// 纯 DOM/纯函数测试，不连网；只验证面板契约，不启动浏览器。
import test from 'node:test';
import assert from 'node:assert/strict';
import { SHARED_METADATA } from './shared-settings-fixture.mjs';
import { readFile } from 'node:fs/promises';

// dom.js -> dialog.js 在模块顶层就会登记 document 监听，必须先给一个桩。
if (!globalThis.document) globalThis.document = { addEventListener() {} };

const {
  LLM_EFFORT_BUDGET,
  LLM_EFFORT_CUSTOM,
  LLM_MAX_EFFORTS,
  LLM_MAX_MODELS,
  LLM_MAX_PIN_BYTES,
  LLM_MAX_PINS,
  LLM_MAX_PROVIDERS,
  LLM_PRESETS,
  NEW_PROVIDER_ID,
  STICKER_MAX_TAG_CHARS,
  STICKER_MAX_TAGS,
  addModelEffort,
  assistantUpdate,
  bindCards,
  createCardsState,
  effortChoices,
  ensureReasoningEffort,
  filterModelCatalog,
  llmPatch,
  llmPatchMatches,
  llmElements,
  llmView,
  initNotifyLlm,
  memberDeletePath,
  memberGroups,
  memoryDeletePath,
  memoryGroups,
  mergeSelectedModels,
  modelCatalogErrorMessage,
  modelPairValue,
  modelsMeta,
  normalizeMemberProfiles,
  normalizeParticipation,
  groupReasonsByLayer,
  decisionStripRow,
  resolveParticipationReasonId,
  participationLayerLabel,
  PARTICIPATION_LAYER_ORDER,
  PARTICIPATION_REASON_ALIASES,
  normalizeStickers,
  notifyLlmUpdate,
  notifyLlmStatus,
  normalizeProvider,
  off,
  parseModelCatalog,
  parsePins,
  parseStickerTags,
  personaCopyDraft,
  personaErrorMessage,
  personaSaveBody,
  personaTableAfterDelete,
  personaViewFromResponse,
  pinStats,
  pinsProblem,
  providerEditor,
  providerErrorMessage,
  providerFromResponse,
  providerKey,
  providerLabel,
  providerPayload,
  providerPreset,
  providerProbeBody,
  providersPayload,
  providerTableAfterDelete,
  reasoningChoices,
  removeModelEffort,
  renderLlmInto,
  renderModelPicker,
  stickerErrorMessage,
  stickerTagsPath,
  stickerTagsProblem,
  stickerUploadPath,
  validateLlmPatch,
  validateProviders,
} = await import('../src/js/notify-llm.js');

const IDS = [
  'notify-llm', 'notify-llm-state-badge', 'notify-llm-summary', 'notify-llm-enabled',
  'notify-llm-switches', 'notify-llm-provider-list', 'notify-llm-provider-count',
  'notify-llm-provider-empty', 'notify-llm-provider-add', 'notify-llm-provider-result',
  'notify-llm-provider-error', 'notify-llm-model', 'notify-llm-pins', 'notify-llm-pins-count',
  'notify-llm-config-dirty', 'notify-llm-config-result', 'notify-llm-config-error',
  'notify-llm-save-config', 'notify-llm-memory-groups', 'notify-llm-memory-count',
  'notify-llm-memory-empty', 'notify-llm-memory-clear', 'notify-llm-memory-error',
  'notify-llm-memory-filter-group', 'notify-llm-memory-filter-kind', 'notify-llm-memory-search', 'notify-llm-memory-status',
  'notify-llm-memory-detail', 'notify-llm-memory-summary', 'notify-llm-memory-page-prev', 'notify-llm-memory-page-next', 'notify-llm-memory-page-label', 'notify-llm-memory-show-all',
  'notify-llm-persona-default', 'notify-llm-persona-list', 'notify-llm-persona-count',
  'notify-llm-persona-empty', 'notify-llm-persona-editor-title', 'notify-llm-persona-name',
  'notify-llm-persona-content', 'notify-llm-persona-save', 'notify-llm-persona-cancel',
  'notify-llm-persona-new', 'notify-llm-persona-copy', 'notify-llm-persona-save-default',
  'notify-llm-persona-reload', 'notify-llm-persona-dirty', 'notify-llm-persona-result',
  'notify-llm-persona-error',
  'notify-llm-picker', 'notify-llm-picker-title', 'notify-llm-picker-summary',
  'notify-llm-picker-search', 'notify-llm-picker-all', 'notify-llm-picker-count',
  'notify-llm-picker-list', 'notify-llm-picker-error', 'notify-llm-picker-cancel',
  'notify-llm-picker-add',
  'notify-llm-sticker-groups', 'notify-llm-sticker-count', 'notify-llm-sticker-empty',
  'notify-llm-sticker-upload', 'notify-llm-sticker-name', 'notify-llm-sticker-tags',
  'notify-llm-sticker-file', 'notify-llm-sticker-add', 'notify-llm-sticker-error',
  'notify-llm-participation-groups', 'notify-llm-participation-count',
  'notify-llm-participation-empty', 'notify-llm-participation-legend',
  'notify-llm-participation-decisions', 'notify-llm-participation-error',
];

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
    this.open = false;
    this.maxLength = 0;
    this.min = '';
    this.max = '';
    this.inputMode = '';
    this.autocomplete = '';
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
  };
  for (const id of IDS) nodes.set(id, new FakeElement(id === 'notify-llm-pins' ? 'textarea' : 'div'));
  nodes.get('notify-llm-enabled').type = 'checkbox';
  nodes.get('notify-llm-model').tagName = 'SELECT';
  return doc;
}

function collect(root, out = []) {
  if (!root || typeof root !== 'object') return out;
  if (root.id) out.push(root);
  if (Array.isArray(root.children)) for (const child of root.children) collect(child, out);
  return out;
}

function byId(doc, id) {
  const found = collect(doc).find(node => node.id === id);
  assert.ok(found, `missing element #${id}`);
  return found;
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

function pageText(root) {
  return root?.textContent ?? '';
}

function provider(overrides = {}) {
  return {
    id: 'p1',
    name: '我的中转',
    base_url: 'https://relay.example/v1',
    protocol: 'chat_completions',
    auth: 'bearer',
    thinking_format: 'auto',
    set: false,
    models: [],
    ...overrides,
  };
}

function model(overrides = {}) {
  return {
    id: 'm-1',
    name: '模型一',
    vision: false,
    context_window: 8192,
    max_tokens: 128,
    reasoning: '',
    efforts: [],
    ...overrides,
  };
}

function member(overrides = {}) {
  return {
    local_id: 1,
    group: '甲群',
    key: '0123456789abcdef',
    label: '阿甲',
    facts: '喜欢猫。',
    at: 100,
    ...overrides,
  };
}

function notifyData({ providers = [], memory = [], profiles = [], selection = '', llm = {} } = {}) {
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
        providers,
        ...llm,
      },
    },
    llm: { memory, members: profiles, selection },
  };
}

function render(data) {
  const doc = makeDocument();
  const els = llmElements(doc);
  renderLlmInto(doc, els, llmView(data), { busy: false });
  return { doc, els };
}

test('提供商空态显示 0 / 8 与添加入口，不渲染卡片', () => {
  const { els } = render(notifyData({ providers: [] }));
  assert.equal(els.providerCount.textContent, `0 / ${LLM_MAX_PROVIDERS}`);
  assert.equal(els.providerEmpty.hidden, false);
  assert.equal(findByClass(els.providerList, 'notify-llm-provider-card').length, 0);
  assert.equal(els.providerAdd.disabled, false);
});

test('提供商卡片按 set 显示凭据配置状态，并展示安全主机与模型摘要', () => {
  const preset = LLM_PRESETS.find(item => item.key === 'deepseek');
  const providers = [
    provider({ id: 'p1', name: preset.label, base_url: preset.base_url, set: true, models: [model({ id: 'deepseek-flash' })] }),
    provider({ id: 'p2', name: '我的中转', base_url: 'https://relay.example/v1', set: false }),
  ];
  const { els } = render(notifyData({ providers }));

  assert.equal(els.providerCount.textContent, `2 / ${LLM_MAX_PROVIDERS}`);
  assert.equal(els.providerEmpty.hidden, true);
  const cards = findByClass(els.providerList, 'notify-llm-provider-card');
  assert.equal(cards.length, 2);

  const firstDot = findByClass(cards[0], 'notify-llm-provider-dot')[0];
  const secondDot = findByClass(cards[1], 'notify-llm-provider-dot')[0];
  assert.equal(firstDot.className.includes('is-set'), true);
  assert.equal(firstDot.getAttribute('title'), '已配置密钥');
  assert.equal(secondDot.className.includes('is-set'), false);
  assert.equal(secondDot.getAttribute('title'), '未配置');

  assert.deepEqual(findByClass(els.providerList, 'notify-llm-provider-tag').map(node => node.textContent), ['预设', '自定义']);
  assert.deepEqual(findByClass(els.providerList, 'notify-llm-provider-edit').map(node => node.textContent), ['编辑', '编辑']);
  assert.deepEqual(findByClass(els.providerList, 'notify-llm-provider-delete').map(node => node.textContent), ['删除', '删除']);

  const text = pageText(els.providerList);
  assert.equal(text.includes('relay.example'), true);
  assert.equal(text.includes('api.deepseek.com'), true);
  assert.equal(text.includes('https://'), false);
  assert.equal(text.includes('/v1'), false);
  assert.match(text, /1 个模型/);
  assert.match(text, /密钥已配置/);
  assert.equal(text.includes('sk-'), false);
});

test('预设标签由 name + base_url 命中，preset 字段已废弃', () => {
  const deepseek = LLM_PRESETS.find(item => item.key === 'deepseek');
  assert.equal(providerPreset({ name: deepseek.label, base_url: deepseek.base_url })?.key, 'deepseek');
  assert.equal(providerPreset({ name: deepseek.label, base_url: 'https://api.deepseek.com/v1' }), null);
  assert.equal(providerPreset({ name: '自定义名字', base_url: deepseek.base_url }), null);
  assert.equal(modelsMeta({ name: deepseek.label, base_url: deepseek.base_url, models: deepseek.models }), '预设默认');
  assert.equal(modelsMeta({ name: deepseek.label, base_url: deepseek.base_url, models: [] }), '已自定义');
  assert.equal(modelsMeta({ name: '其他', base_url: 'https://x.example', models: [] }), '已自定义');
});

test('后端扁平的思考档格式在 GET→PUT 之间原样往返', () => {
  const view = llmView({
    config: { llm: { enabled: true, providers: [] } },
    llm: {
      providers: [{
        id: 'p1', name: 'P', base_url: 'https://x.example', api_key_set: false,
        protocol: 'chat_completions', auth: 'auto', thinking_format: 'auto',
        models: [{
          id: 'm-1', name: '', vision: false, context_window: 0, max_tokens: 8192, reasoning: '',
          efforts: [
            { id: 'high', kind: 'level', value: 'high' },
            { id: 'long', kind: 'budget', value: 32000 },
            { id: 'off', kind: 'off', value: null },
          ],
        }],
      }],
    },
  });
  assert.deepEqual(view.providers[0].models[0].efforts.map(item => item.kind), [
    { kind: 'level', value: 'high' },
    { kind: 'budget', value: 32000 },
    { kind: 'off' },
  ]);
  const payload = providerPayload(view.providers[0], '');
  assert.deepEqual(payload.models[0].efforts, [
    { id: 'high', kind: 'level', value: 'high' },
    { id: 'long', kind: 'budget', value: 32000 },
    { id: 'off', kind: 'off', value: null },
  ]);
});

test('优先使用 GET llm.providers 回读视图（含 base_url 与 api_key_set）', () => {
  const view = llmView({
    revision: 1,
    secret_revision: 2,
    config: { llm: { enabled: true, model: 'm-1', providers: [{ id: 'p1', name: '配置快照' }] } },
    llm: {
      providers: [{ id: 'p1', name: '回读名称', base_url: 'https://x.example', api_key_set: true, models: [] }],
      personas: { revision: 3, default_id: '', builtin: { name: '内置卡：大肥鱼', content: '' }, cards: [{ id: 'c1', name: '群友', content: '' }] },
    },
  });
  assert.equal(view.providers[0].name, '回读名称');
  assert.equal(view.providers[0].base_url, 'https://x.example');
  assert.equal(view.providers[0].set, true);
  assert.equal(view.model, 'm-1');
  assert.equal(view.personas.cards[0].id, 'c1');
});

test('保存提供商的 api_key 三态：未填写则省略，填写则替换，null 则清空', () => {
  const existing = provider({ id: 'p1', set: true, name: '已存在', base_url: '' });
  const untouched = providerPayload(existing, '');
  assert.equal(Object.hasOwn(untouched, 'api_key'), false);
  assert.equal(Object.hasOwn(untouched, 'base_url'), false);
  assert.equal(untouched.id, 'p1');

  const replaced = providerPayload(existing, 'sk-new');
  assert.equal(replaced.api_key, 'sk-new');

  const cleared = providerPayload(existing, null);
  assert.equal(cleared.api_key, '');

  const created = providerPayload(provider({ id: '', name: '新提供商', base_url: 'https://new.example' }), '');
  assert.equal(created.id, '');
  assert.equal(created.base_url, 'https://new.example');
  assert.equal(Object.hasOwn(created, 'api_key'), false);
});

test('providersPayload 保持顺序与长度，并按卡片的本地 key 取本次输入', () => {
  const providers = [
    provider({ id: 'p1', name: '甲', base_url: '', set: true }),
    provider({ id: 'p2', name: '乙', base_url: 'https://b.example', set: false }),
    provider({ id: '', name: '新', base_url: 'https://c.example', set: false }),
  ];
  const keys = new Map([['p1', 'sk-one'], ['p2', ''], [NEW_PROVIDER_ID, 'sk-new']]);
  const payload = providersPayload(providers, keys);
  assert.equal(payload.length, 3);
  assert.equal(payload[0].api_key, 'sk-one');
  assert.equal(Object.hasOwn(payload[1], 'api_key'), false);
  assert.equal(payload[2].id, '');
  assert.equal(payload[2].api_key, 'sk-new');
  assert.deepEqual(payload.map(item => item.name), ['甲', '乙', '新']);
});

test('协议、认证、思维链原值写入提供商 payload', () => {
  const payload = providerPayload(provider({
    id: '',
    name: 'Anthropic',
    base_url: 'https://api.anthropic.com',
    protocol: 'anthropic_messages',
    auth: 'x-api-key',
    thinking_format: 'anthropic',
  }), 'sk-key');
  assert.equal(payload.protocol, 'anthropic_messages');
  assert.equal(payload.auth, 'x-api-key');
  assert.equal(payload.thinking_format, 'anthropic');
  assert.equal(payload.api_key, 'sk-key');
});

test('配置补丁只含开关/开播通知/模型/置顶/名字，不再带 catalogs', () => {
  const patch = llmPatch({
    enabled: true,
    switches: { episodic: true, members: false, auto: true, direct: false, knowledge: true, stickers: true },
    model: 'm-1',
    pins: ['  第一条  ', ''],
    aliases: ['  肥鱼  ', ''],
  });
  assert.deepEqual(patch, {
    enabled: true,
    comment_live: false,
    comment_grace_secs: 30,
    episodic: true,
    members: false,
    auto: true,
    direct: false,
    knowledge: true,
    stickers: true,
    model: 'm-1',
    pins: ['第一条'],
    aliases: ['肥鱼'],
  });
  assert.equal(Object.hasOwn(patch, 'catalogs'), false);
  assert.equal(llmPatchMatches(patch, { ...patch }), true);
  assert.equal(llmPatchMatches(patch, { ...patch, enabled: false }), false);
  assert.deepEqual(validateLlmPatch(patch), []);
});

test('客户端预校验：8 个提供商 / 8 个模型 / 8 个档位与 URL 规则', () => {
  const nineProviders = Array.from({ length: LLM_MAX_PROVIDERS + 1 }, (_, index) => provider({
    id: `p${index}`, name: `P${index}`, base_url: 'https://x.example',
  }));
  assert.match(validateProviders(nineProviders).join('\n'), /最多 8 个提供商/);

  const tooManyModels = provider({
    id: 'p1', name: 'P', base_url: 'https://x.example',
    models: Array.from({ length: LLM_MAX_MODELS + 1 }, (_, index) => model({ id: `m${index}` })),
  });
  assert.match(validateProviders([tooManyModels]).join('\n'), /最多 8 个模型/);

  const tooManyEfforts = provider({
    id: 'p1', name: 'P', base_url: 'https://x.example',
    models: [model({ efforts: Array.from({ length: LLM_MAX_EFFORTS + 1 }, (_, index) => ({ id: `e${index}`, kind: { kind: 'off' } })) })],
  });
  assert.match(validateProviders([tooManyEfforts]).join('\n'), /最多 8 个档位/);

  const emptyLevel = provider({
    id: 'p1', name: 'P', base_url: 'https://x.example',
    models: [model({ efforts: [{ id: '', kind: { kind: 'level', value: 'high' } }] })],
  });
  assert.match(validateProviders([emptyLevel]).join('\n'), /档位名不能为空/);

  const emptyValue = provider({
    id: 'p1', name: 'P', base_url: 'https://x.example',
    models: [model({ efforts: [{ id: 'high', kind: { kind: 'level', value: '' } }] })],
  });
  assert.match(validateProviders([emptyValue]).join('\n'), /请填 API 参数值/);

  assert.match(validateProviders([provider({ id: 'p1', name: 'P', base_url: 'http://example.com' })]).join('\n'), /必须使用 https/);
  assert.deepEqual(validateProviders([provider({ id: 'p1', name: 'P', base_url: 'http://127.0.0.1:8080/v1' })]), []);
  assert.match(validateProviders([provider({ id: 'p1', name: 'P', base_url: 'https://user:pass@example.com' })]).join('\n'), /用户名或密码/);
  assert.match(validateProviders([provider({ id: '', name: '新', base_url: '' })]).join('\n'), /需要 API 地址/);
  assert.match(validateProviders([provider({ id: 'p1', name: '', base_url: 'https://x.example' })]).join('\n'), /名称不能为空/);
});

test('PUT 响应可直接回读，409 提示另一个页签更新', () => {
  const saved = providerFromResponse({
    success: true,
    data: {
      revision: 12,
      secret_revision: 5,
      providers: [provider({ id: 'p1', set: true, api_key_set: true })],
    },
  });
  assert.equal(saved.revision, 12);
  assert.equal(saved.secretRevision, 5);
  assert.equal(saved.providers[0].set, true);

  const raw = providerFromResponse({ providers: [provider({ id: 'p2' })] });
  assert.equal(raw.providers[0].id, 'p2');
  assert.equal(providerFromResponse({ data: {} }), null);

  assert.match(providerErrorMessage({ status: 409, body: { data: { code: 'revision_conflict', current_revision: 9 } } }), /另一个页签.*9/);
  assert.equal(providerErrorMessage({ status: 400, body: { data: { field: 'llm.providers', message: '名称不能为空' } } }), '名称不能为空');
});

test('删除提供商后保持其余卡片顺序', () => {
  const providers = [provider({ id: 'p1' }), provider({ id: 'p2' }), provider({ id: 'p3' })];
  assert.deepEqual(providerTableAfterDelete(providers, 'p2').map(item => item.id), ['p1', 'p3']);
  assert.equal(providerTableAfterDelete(providers, 'nope').length, 3);
});

test('编辑器：密码框恒空、占位符与提示只来自 set，且显示 URL 与模型表', () => {
  const doc = makeDocument();
  const deepseek = LLM_PRESETS.find(item => item.key === 'deepseek');
  const editor = providerEditor(doc, provider({
    id: 'p1', name: deepseek.label, base_url: deepseek.base_url,
    protocol: deepseek.protocol, auth: deepseek.auth, thinking_format: deepseek.thinking_format,
    set: true, models: deepseek.models,
  }));
  const key = byId(editor, 'notify-llm-provider-key-p1');
  assert.equal(key.type, 'password');
  assert.equal(key.value, '');
  assert.equal(key.autocomplete, 'new-password');
  assert.equal(key.placeholder, '留空使用已保存凭据');
  assert.match(editor.textContent, /已配置：服务器只告诉你有没有存/);
  assert.ok(byId(editor, 'notify-llm-provider-clear-key-p1'));
  assert.equal(byId(editor, 'notify-llm-provider-url-p1').value, deepseek.base_url);
  assert.equal(byId(editor, 'notify-llm-provider-protocol-p1').value, 'chat_completions');
  assert.equal(byId(editor, 'notify-llm-provider-auth-p1').value, 'bearer');
  assert.equal(byId(editor, 'notify-llm-provider-thinking-p1').value, 'deepseek');
  assert.equal(byId(editor, 'notify-llm-provider-meta-p1').textContent, '预设默认');
  assert.match(editor.textContent, /自定义设置/);
  assert.match(editor.textContent, /模型目录/);
  assert.ok(byId(editor, 'notify-llm-model-id-p1-0'));

  const fresh = makeDocument();
  const freshEditor = providerEditor(fresh, provider({ id: 'p2', name: '未配置', base_url: 'https://x.example', set: false }));
  assert.match(freshEditor.textContent, /未配置：输入 API Key 后保存/);
  assert.equal(collect(freshEditor).some(node => node.id === 'notify-llm-provider-clear-key-p2'), false);
  assert.match(freshEditor.textContent, /还没有模型；目录外 ID 仍可直接发送/);
});

test('推理下拉只列已声明档位，默认与不发参数含义明确', () => {
  const choices = reasoningChoices(model({
    reasoning: 'minimal',
    efforts: [
      { id: 'minimal', kind: { kind: 'level', value: 'minimal' } },
      { id: 'off', kind: { kind: 'off' } },
    ],
  }));
  assert.deepEqual(choices.map(item => item.value), ['', 'minimal', 'off']);
  assert.equal(choices[0].label, '默认（首个档位）');
  assert.equal(choices[2].label, '不发思考参数');
  assert.deepEqual(reasoningChoices(model()), [{ value: '', label: '默认（不发参数）' }]);
  assert.match(reasoningChoices(model({ reasoning: 'removed' }))[1].label, /已移除，使用默认/);
  assert.equal(reasoningChoices(model({ efforts: [off()] }), 'deepseek')[1].label, '关闭思考');
  assert.equal(reasoningChoices(model({ efforts: [off()] }), 'anthropic')[1].label, '不发思考参数');
});

test('推理菜单拒绝未声明的档位，已有档位不重复写入能力', () => {
  const high = ensureReasoningEffort(model(), 'high');
  assert.equal(high.added, false);
  assert.equal(high.rejected, true);
  assert.equal(high.model.reasoning, '');
  assert.deepEqual(high.model.efforts, []);

  const offEffort = ensureReasoningEffort(model(), 'off');
  assert.equal(offEffort.rejected, true);
  assert.deepEqual(offEffort.model.efforts, []);

  const existing = model({ efforts: [{ id: 'high', kind: { kind: 'level', value: 'high' } }] });
  const again = ensureReasoningEffort(existing, 'high');
  assert.equal(again.added, false);
  assert.equal(again.rejected, false);
  assert.equal(again.model.reasoning, 'high');
  assert.equal(again.model.efforts.length, 1);

  const full = model({ efforts: Array.from({ length: LLM_MAX_EFFORTS }, (_, index) => ({ id: `e${index}`, kind: { kind: 'off' } })) });
  const rejected = ensureReasoningEffort(full, 'max');
  assert.equal(rejected.rejected, true);
  assert.equal(rejected.model.reasoning, '');
  assert.equal(rejected.model.efforts.length, LLM_MAX_EFFORTS);
});

test('档位新增/删除只改副本，索引越界不动', () => {
  const original = model({ efforts: [{ id: 'low', kind: { kind: 'level', value: 'low' } }] });
  const added = addModelEffort(original);
  assert.equal(added.added, true);
  assert.equal(original.efforts.length, 1);
  assert.equal(added.model.efforts.length, 2);
  assert.equal(added.model.efforts[1].id, '');

  const removed = removeModelEffort(added.model, 0);
  assert.equal(removed.removed, true);
  assert.deepEqual(removed.model.efforts.map(item => item.id), ['']);
  assert.equal(removeModelEffort(added.model, 9).removed, false);
  assert.equal(removeModelEffort(added.model, -1).removed, false);

  const chosen = model({ reasoning: 'high', efforts: [{ id: 'low', kind: { kind: 'level', value: 'low' } }, { id: 'high', kind: { kind: 'level', value: 'high' } }] });
  assert.equal(removeModelEffort(chosen, 1).model.reasoning, '');
  assert.equal(removeModelEffort(chosen, 0).model.reasoning, 'high');

  const full = model({ efforts: Array.from({ length: LLM_MAX_EFFORTS }, (_, index) => ({ id: `e${index}`, kind: { kind: 'off' } })) });
  assert.equal(addModelEffort(full).added, false);
});

test('档位名下拉：预设/关闭/预算/自定义各自选中正确项', () => {
  assert.equal(effortChoices({ id: 'high', kind: { kind: 'level', value: 'high' } }).selected, 'high');
  assert.equal(effortChoices({ id: 'off', kind: { kind: 'off' } }).selected, 'off');
  assert.equal(effortChoices({ id: 'long', kind: { kind: 'budget', value: 4096 } }).selected, LLM_EFFORT_BUDGET);
  assert.equal(effortChoices({ id: 'minimal', kind: { kind: 'level', value: 'minimal' } }).selected, LLM_EFFORT_CUSTOM);
  assert.ok(effortChoices({ id: 'x', kind: { kind: 'level', value: 'x' } }).values.includes(LLM_EFFORT_CUSTOM));
});

test('展开模型渲染档位行不再抛错，文案不再暴露内部类型', () => {
  const doc = makeDocument();
  const els = llmElements(doc);
  const draft = [provider({
    id: 'p1',
    models: [model({ id: 'm-1', efforts: [{ id: 'low', kind: { kind: 'level', value: 'low' } }] })],
  })];
  const state = { ...createCardsState(), providerDraft: draft, editingProvider: 'p1' };
  state.expandedModels.add('p1:0');
  const screen = bindCards(state);
  assert.doesNotThrow(() => screen.renderProviders(doc, els, { ready: true, providers: draft }, { editing: true }));
  const list = els.providerList;
  assert.equal(byId(list, 'notify-llm-effort-kind-p1-0-0').value, 'low');
  assert.equal(byId(list, 'notify-llm-effort-value-p1-0-0').value, 'low');
  assert.match(byId(list, 'notify-llm-effort-add-p1-0').textContent, /添加档位/);
  assert.match(byId(list, 'notify-llm-model-efforts-p1-0').textContent, /思考档 1 档/);
  assert.match(byId(list, 'notify-llm-efforts-p1-0').textContent, /API 参数值/);
  assert.equal(byId(list, 'notify-llm-efforts-p1-0').textContent.includes('档位 ID'), false);
});

test('探测请求体：新提供商不带 id，已保存 Key 留空则不带 api_key', () => {
  assert.deepEqual(providerProbeBody(provider({ id: 'p1' }), 'sk-1'), {
    base_url: 'https://relay.example/v1',
    protocol: 'chat_completions',
    auth: 'bearer',
    id: 'p1',
    api_key: 'sk-1',
  });
  const savedOnly = providerProbeBody(provider({ id: 'p1' }), null);
  assert.equal(Object.hasOwn(savedOnly, 'api_key'), false);
  const fresh = providerProbeBody(provider({ id: '', base_url: 'https://new.example/v1' }), 'sk-2');
  assert.equal(Object.hasOwn(fresh, 'id'), false);
  assert.equal(fresh.api_key, 'sk-2');
});

test('模型目录解析：去重、保序、忽略空 id、最多 500 条', () => {
  assert.deepEqual(parseModelCatalog({
    data: { models: [{ id: 'b', name: 'B' }, { id: 'a' }, { id: 'b', name: 'B2' }, null, { id: '  ' }] },
  }), [{ id: 'b', name: 'B' }, { id: 'a', name: 'a' }]);
  assert.deepEqual(parseModelCatalog({}), []);
  assert.equal(parseModelCatalog({ data: { models: Array.from({ length: 501 }, (_, index) => ({ id: `m${index}` })) } }).length, 500);
});

test('模型搜索：ID/名称都匹配，大小写不敏感，空查询返回全部', () => {
  const catalog = [{ id: 'DeepSeek-V4', name: 'DeepSeek V4' }, { id: 'kimi-k2', name: 'Kimi K2' }];
  assert.deepEqual(filterModelCatalog(catalog, 'deep').map(item => item.id), ['DeepSeek-V4']);
  assert.deepEqual(filterModelCatalog(catalog, 'KIMI').map(item => item.id), ['kimi-k2']);
  assert.equal(filterModelCatalog(catalog, '  ').length, 2);
});

test('添加所选：跳过已存在与重复项，超过 8 个停止', () => {
  const result = mergeSelectedModels(
    [model({ id: 'a', name: 'A' })],
    [{ id: 'a' }, { id: 'b', name: 'B' }, { id: 'b', name: 'B2' }, { id: '' }],
    2,
  );
  assert.equal(result.added, 1);
  assert.equal(result.skipped, 3);
  assert.equal(result.limited, 0);
  assert.deepEqual(result.models.map(item => item.id), ['a', 'b']);

  const limited = mergeSelectedModels([model({ id: 'a' }), model({ id: 'b' })], [{ id: 'c' }, { id: 'd' }], 3);
  assert.equal(limited.added, 1);
  assert.equal(limited.limited, 1);
  assert.deepEqual(limited.models.map(item => item.id), ['a', 'b', 'c']);
});

test('获取模型错误翻译：Key 被拒/连不上/参数错误', () => {
  assert.equal(modelCatalogErrorMessage({ status: 403, body: {} }), '这个 Key 被提供方拒绝了');
  assert.equal(modelCatalogErrorMessage({ status: 502, body: { data: { code: 'models_unauthorized' } } }), '这个 Key 被提供方拒绝了');
  assert.equal(modelCatalogErrorMessage({ status: 502, body: { data: { code: 'models_unreachable' } } }), '连不上这个地址');
  assert.equal(modelCatalogErrorMessage({ status: 400, body: { data: { code: 'invalid_field', message: '先填地址。' } } }), '先填地址。');
  assert.equal(modelCatalogErrorMessage(new Error('请求超时，请刷新确认操作结果后再重试')), '连不上这个地址');
});

test('获取模型弹窗：已有项禁用、勾选态、搜索过滤、错误与关闭', () => {
  const doc = makeDocument();
  const els = llmElements(doc);
  const selected = new Set(['b']);
  const picker = {
    open: true, loading: false, error: '', query: '', providerLabel: '我的中转',
    catalog: [{ id: 'a', name: 'A' }, { id: 'b', name: 'B' }, { id: 'c', name: 'C' }],
    selected,
    existing: new Set(['a']),
  };
  renderModelPicker(doc, els, picker);
  assert.equal(els.picker.hidden, false);
  assert.match(els.pickerSummary.textContent, /我的中转：3 个可用模型/);
  const items = findByClass(els.pickerList, 'notify-llm-picker-item');
  assert.equal(items.length, 3);
  assert.equal(findByClass(items[0], 'notify-llm-picker-check')[0].disabled, true);
  assert.equal(findByClass(items[1], 'notify-llm-picker-check')[0].checked, true);
  assert.equal(els.pickerAdd.disabled, false);
  assert.match(els.pickerAdd.textContent, /添加所选（1）/);

  renderModelPicker(doc, els, { ...picker, query: 'C' });
  assert.equal(findByClass(els.pickerList, 'notify-llm-picker-item').length, 1);
  assert.equal(els.pickerSearch.value, 'C');

  renderModelPicker(doc, els, { ...picker, open: false });
  assert.equal(els.picker.hidden, true);

  renderModelPicker(doc, els, { ...picker, error: '连不上这个地址', catalog: [], selected: new Set() });
  assert.equal(els.pickerError.textContent, '连不上这个地址');
  assert.equal(els.pickerAdd.disabled, true);
});

test('接话模型下拉按提供商展开，保留目录外的已选值', () => {
  const providers = [
    provider({ id: 'p1', name: '甲', models: [model({ id: 'm-1', name: '模型一' }), model({ id: 'm-2', name: '模型二' })] }),
    provider({ id: 'p2', name: '乙', models: [model({ id: 'm-3', name: '模型三' })] }),
  ];
  const { els } = render(notifyData({ providers, selection: 'gone-model' }));
  const options = els.model.children;
  assert.deepEqual(options.map(option => option.value), ['', modelPairValue('p1', 'm-1'), modelPairValue('p1', 'm-2'), modelPairValue('p2', 'm-3'), modelPairValue('', 'gone-model')]);
  assert.match(options[1].textContent, /甲 · 模型一/);
  assert.match(options[4].textContent, /原型号已失效/);
  assert.equal(els.model.value, modelPairValue('', 'gone-model'));
});

test('接话状态渲染静音、指标与最近的决策', () => {
  const participation = {
    available: true,
    now: 1000,
    groups: [{
      local_id: 1,
      label: '甲群',
      muted_until: 1200,
      messages: 10,
      replies: 2,
      continues: 1,
      judged: 3,
      judged_passed: 2,
      replies_per_100: 20,
      continue_share: 0.5,
      judge_pass_rate: 2 / 3,
    }],
    reasons: [
      { reason: 'auto_off', reason_zh: '自动接话关闭', layer: 'hard' },
      { reason: 'wake_miss', reason_zh: '未命中唤醒', layer: 'wake' },
      { reason: 'budget_soon', reason_zh: '过于频繁', layer: 'rate' },
      { reason: 'judge_no', reason_zh: '判定不接', layer: 'jev' },
      { reason: 'sent', reason_zh: '已发送', layer: 'reply' },
    ],
    decisions: [{
      local_id: 1,
      label: '甲群',
      at: 900,
      trigger: 'judged',
      judged: true,
      probability: 800,
      intent: 'asking_the_bot',
      outcome: 'sent',
      outcome_label: '已发送',
      reason: 'sent',
      reason_zh: '已发送',
      layer: 'reply',
    }],
  };
  const normalized = normalizeParticipation(participation);
  assert.equal(normalized.available, true);
  assert.equal(normalized.groups[0].muted_until, 1200);
  assert.equal(normalized.decisions[0].probability, 800);
  assert.equal(normalized.decisions[0].why, '已发送');
  assert.equal(normalized.decisions[0].send_label, '已发');
  assert.equal(normalized.layers.map(col => col.layer).join(','), 'hard,wake,rate,jev,reply');

  const data = notifyData({});
  data.llm = { participation };
  const { els } = render(data);
  assert.equal(els.participationCount.textContent, '1 个群 · 1 条决策');
  assert.equal(findByClass(els.participationGroups, 'notify-llm-participation-group').length, 1);
  const groups = findByClass(els.participationGroups, 'notify-llm-participation-group');
  assert.match(groups[0].textContent, /甲群/);
  assert.match(groups[0].textContent, /静音到/);
  assert.match(groups[0].textContent, /回复 2（20\.0\/百条）/);
  assert.equal(findByClass(els.participationGroups, 'notify-llm-participation-unmute').length, 1);
  assert.match(els.participationDecisions.textContent, /甲群/);
  assert.match(els.participationDecisions.textContent, /已发/);
  assert.match(els.participationDecisions.textContent, /已发送/);
  assert.match(els.participationDecisions.textContent, /判定 80%/);
  assert.match(els.participationLegend.textContent, /硬过滤/);
  assert.match(els.participationLegend.textContent, /自动接话关闭/);
  assert.match(els.participationLegend.textContent, /快判/);
  const cols = findByClass(els.participationLegend, 'notify-llm-gate-col');
  assert.deepEqual(cols.map(col => col.dataset.layer), ['hard', 'wake', 'rate', 'jev', 'reply']);
});

test('long memories share one chronological list and retain group deletion paths', () => {
  const memory = [
    { id: '1111111111111111', local_id: 2, group: 'B 群', text: '旧', at: 10, importance: 5, expires_at: 900 },
    { id: '2222222222222222', local_id: 2, group: 'B 群', text: '新', at: 30 },
    { id: '3333333333333333', local_id: 1, group: '', text: 'A', at: 20, importance: 1 },
  ];
  assert.equal(memoryGroups(memory)[1].label, '群 1');
  assert.equal(memoryDeletePath(123), '/api/notify/llm/memory?local_id=123');
  const { els } = render(notifyData({ memory }));
  const rows = findByClass(els.memoryGroups, 'notify-llm-memory-list-item');
  assert.equal(rows.length, 3);
  assert.deepEqual(rows.map(row => row.children[2].textContent), ['新', 'A', '旧']);
  assert.match(els.memoryDetail.textContent, /重要度 3\/5/);
  rows[2].listeners.get('click')();
  assert.match(els.memoryDetail.textContent, /到期/);
});

test('member notes join the same memory list without exposing row keys', () => {
  const profiles = [
    member({ local_id: 1, group: '甲群', label: '老甲', facts: '旧备注', at: 30 }),
    member({ local_id: 2, group: '乙群', label: '小乙', facts: '乙的备注', at: 40 }),
    member({ local_id: 1, group: '甲群', label: '新甲', facts: '第一行\n第二行', at: 50 }),
  ];
  const { els } = render(notifyData({ profiles, memory: [{ local_id: 1, text: '一起看联动', at: 45 }] }));
  const rows = findByClass(els.memoryGroups, 'notify-llm-memory-list-item');
  assert.equal(rows.length, 4);
  assert.match(rows[0].textContent, /新甲/);
  assert.match(rows[1].textContent, /一起看联动/);
  assert.equal(findByClass(els.memoryDetail, 'notify-llm-memory-text')[0].textContent, '第一行\n第二行');
  assert.equal(els.memoryCount.textContent, '4 条内容');
  assert.equal(els.memoryEmpty.hidden, true);
  assert.ok(!els.memoryGroups.textContent.includes(profiles[0].key));
});

test('empty group and member labels have readable fallbacks', () => {
  const profiles = [member({ local_id: 7, group: '', label: '', facts: '记得他怕冷。', at: 5 })];
  assert.deepEqual(normalizeMemberProfiles([{ local_id: 1 }, { local_id: 2, key: 'a' }]).map(item => item.local_id), [2]);
  const { els } = render(notifyData({ profiles }));
  assert.match(els.memoryDetail.textContent, /群 7 · 成员 012345/);
  const empty = render(notifyData()).els;
  assert.equal(empty.memoryEmpty.hidden, false);
  assert.equal(empty.memoryCount.textContent, '0 条内容');
});

test('初始化前的 writer 状态会限制写入；切回本机后成员档案开关按原 revision 提交', async () => {
  const doc = makeDocument();
  doc.body = new FakeElement('body');
  const created = [];
  const createElement = doc.createElement.bind(doc);
  doc.createElement = tag => {
    const element = createElement(tag);
    created.push(element);
    return element;
  };
  const getById = doc.getElementById.bind(doc);
  doc.getElementById = id => created.findLast(element => element.id === id) || getById(id);
  const previousDocument = globalThis.document;
  const previousFetch = globalThis.fetch;
  const calls = [];
  globalThis.document = doc;
  globalThis.fetch = async (url, options = {}) => {
    calls.push({ url: String(url), options });
    if (String(url) === '/api/notify/shared/write' && options.method === 'POST') {
      const body = JSON.parse(options.body).payload;
      return {
        status: 200,
        ok: true,
        text: async () => JSON.stringify({ success: true, data: { revision: 12, config: { llm: body.config.llm } }, shared_edit:SHARED_METADATA }),
      };
    }
    return { status: 200, ok: true, text: async () => JSON.stringify({ success: true, data: {} }) };
  };
  try {
    notifyLlmStatus({ openid_writer: { node_id: 'remote', is_local: false } });
    notifyLlmUpdate(notifyData({ profiles: [] }),{response:{data:notifyData({profiles:[]}),shared_edit:SHARED_METADATA}});
    initNotifyLlm(async () => {});
    const membersSwitch = doc.getElementById('notify-llm-switch-members');
    assert.ok(membersSwitch, '缺少 members 开关');
    assert.equal(membersSwitch.disabled, true);
    await doc.getElementById('notify-llm-save-config').listeners.get('click')();
    assert.equal(calls.length, 0);
    notifyLlmStatus({ openid_writer: { node_id: 'local', is_local: true } });
    assert.equal(membersSwitch.disabled, false, 'members 已接线，不该置灰');
    membersSwitch.checked = false;
    await doc.getElementById('notify-llm-save-config').listeners.get('click')();
    const put = calls.find(call => call.options.method === 'POST' && call.url === '/api/notify/shared/write');
    assert.ok(put, '没有走有绑定的共用设置命令');
    const envelope = JSON.parse(put.options.body);
    assert.equal(envelope.operation,'config');assert.deepEqual(envelope.binding,SHARED_METADATA.binding);
    const body = envelope.payload;
    assert.equal(body.expected_revision, 11);
    assert.equal(body.config.llm.members, false);
  } finally {
    globalThis.document = previousDocument;
    globalThis.fetch = previousFetch;
  }
});

test('删除成员档案使用有绑定的命令，保留 local_id 与 key', async () => {
  const doc = makeDocument();
  doc.body = new FakeElement('body');
  const previousDocument = globalThis.document;
  const previousFetch = globalThis.fetch;
  const calls = [];
  globalThis.document = doc;
  globalThis.fetch = async (url, options = {}) => {
    calls.push({ url: String(url), options });
    return { status: 200, ok: true, text: async () => JSON.stringify({ success: true, data: { revision: 12 }, shared_edit:SHARED_METADATA }) };
  };
  try {
    initNotifyLlm(async () => {});
    notifyLlmStatus({ openid_writer: { node_id: 'local', is_local: true } });
    const current={...notifyData({profiles:[member({local_id:3,key:'fedcba9876543210'})]}),revision:13};
    notifyLlmUpdate(current,{response:{data:current,shared_edit:SHARED_METADATA}});
    const rows = findByClass(llmElements(doc).memoryDetail, 'notify-llm-memory-row');
    assert.equal(rows.length, 1);
    const button = findByClass(rows[0], 'notify-llm-memory-delete')[0];
    assert.ok(button, '缺少单条删除按钮');
    await button.listeners.get('click')();
    assert.equal(calls.length, 1);
    assert.equal(calls[0].options.method, 'POST');
    assert.equal(calls[0].url, '/api/notify/shared/write');
    assert.deepEqual(JSON.parse(calls[0].options.body),{operation:'member_delete',payload:{local_id:3,key:'fedcba9876543210'},binding:SHARED_METADATA.binding});
    assert.equal(memberDeletePath(3, 'fedcba9876543210'), '/api/notify/llm/members?local_id=3&key=fedcba9876543210');
  } finally {
    globalThis.document = previousDocument;
    globalThis.fetch = previousFetch;
  }
});

test('成员档案是已接线的开关，说明写清只注入本人', async () => {
  const { LLM_SWITCHES } = await import('../src/js/notify-llm.js');
  const members = LLM_SWITCHES.find(item => item.key === 'members');
  assert.equal(members.pending, undefined, '后端接线完成后不该再置灰');
  assert.equal(members.label, '群友备注');
  assert.match(members.help, /当前群、当前发言人/);
  assert.match(members.help, /找过机器人/);
});

test('置顶行数与字节上限在客户端就能提示', () => {
  assert.equal(pinsProblem(Array.from({ length: LLM_MAX_PINS }, (_, index) => `第 ${index} 条`)), '');
  assert.match(pinsProblem(Array.from({ length: LLM_MAX_PINS + 1 }, () => 'x')), new RegExp(`最多 ${LLM_MAX_PINS} 条`));
  assert.match(pinsProblem(['中'.repeat(LLM_MAX_PIN_BYTES)]), new RegExp(`最多 ${LLM_MAX_PIN_BYTES} 字节`));
  assert.deepEqual(parsePins(' a \n\n b '), ['a', 'b']);
  assert.deepEqual(pinStats(['ab']), { count: 1, bytes: 2 });
});

test('名册「助手」列与清空记忆的请求体形状', () => {
  assert.deepEqual(assistantUpdate(12, true), [{ local_id: 12, assistant: true }]);
  assert.deepEqual(assistantUpdate(12, false), [{ local_id: 12, assistant: false }]);
});

test('人格卡纯函数：默认卡删除、复制内置卡、409 文案', () => {
  const personas = {
    revision: 3,
    default_id: 'c1',
    builtin: { name: '内置卡：大肥鱼', content: '正文' },
    cards: [
      { id: 'c1', name: '群友', content: '像群友', updated_at: 1 },
      { id: 'c2', name: '客服', content: '简短', updated_at: 2 },
    ],
  };
  const next = personaTableAfterDelete(personas, 'c1');
  assert.equal(next.default_id, '');
  assert.deepEqual(next.cards.map(card => card.id), ['c2']);
  assert.equal(personaTableAfterDelete({ ...personas, default_id: 'c2' }, 'c1').default_id, 'c2');
  assert.deepEqual(personaCopyDraft(personas), { id: '', name: '内置卡：大肥鱼（副本）', content: '正文' });
  assert.match(personaErrorMessage({ status: 409, body: { data: { code: 'revision_conflict', current_revision: 7 } } }), /另一个页签.*7/);
  const body = personaSaveBody(personas, [{ id: '', name: '新', content: '正文' }], '');
  assert.equal(body.expected_revision, 3);
  assert.deepEqual(body.cards, [{ id: '', name: '新', content: '正文' }]);
  const fromResponse = personaViewFromResponse({ revision: 4, default_id: '', cards: [{ id: 'c9', name: 'x', content: '' }] });
  assert.equal(fromResponse.cards[0].id, 'c9');
});

test('页面骨架与接线：提供商区块、保存入口、名册助手列', async () => {
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  for (const id of [
    'notify-llm', 'notify-llm-provider-list', 'notify-llm-provider-add', 'notify-llm-save-config',
    'notify-llm-memory-status', 'notify-llm-memory-filter-group', 'notify-llm-memory-filter-kind',
    'notify-llm-memory-search', 'notify-llm-memory-error',
  ]) {
    assert.match(html, new RegExp(`id="${id}"`));
  }
  assert.match(html, /提供商/);
  assert.match(html, /还没有长期记忆/);
  assert.equal(html.includes('id="notify-llm-relays"'), false);

  const panel = await readFile(new URL('../src/js/notify-panel.js', import.meta.url), 'utf8');
  assert.match(panel, /initNotifyLlm\(loadNotifySettings\)/, 'the lazy panel wires the LLM reload callback');

  const notify = await readFile(new URL('../src/js/notify.js', import.meta.url), 'utf8');
  assert.match(notify, /notify-assistant-option/);
  assert.match(notify, /notifyLlmUpdate/);
});

test('admin 私聊是已接线的开关，不再假装待实现', async () => {
  const { LLM_SWITCHES } = await import('../src/js/notify-llm.js');
  const direct = LLM_SWITCHES.find(item => item.key === 'direct');
  assert.ok(direct, '必须有 admin 私聊这一项');
  assert.equal(direct.pending, undefined, '后端接线完成后不该再置灰');
  assert.equal(direct.label, 'admin 私聊');
  assert.match(direct.help, /admin/, '文案要说清是哪个 admin');
  assert.match(direct.help, /群主\/管理员不算/, '不能把 QQ 群管理员混进来');
});

test('自动接话是已接线的开关，文案讲清触发与节奏', async () => {
  const { LLM_SWITCHES } = await import('../src/js/notify-llm.js');
  const auto = LLM_SWITCHES.find(item => item.key === 'auto');
  assert.ok(auto, '必须有自动接话这一项');
  assert.equal(auto.pending, undefined, '后端接线完成后不该再置灰');
  // NameHit 需 auto；@ / 引用仍可直接答。名字不能写死「大肥鱼」。
  assert.match(auto.help, /点名/, '要提到点名识别');
  assert.doesNotMatch(auto.help, /大肥鱼/, '名字跟人格卡走，不能写死');
  assert.match(auto.help, /@/, '@ 豁免自动接话');
  assert.match(auto.help, /引用/, '引用也豁免');
  assert.match(auto.help, /插话意愿/, '主动参与使用连续意愿');
  assert.match(auto.help, /关闭后仅回应/, '关闭总开关只保留显式呼叫');
  assert.match(auto.help, /消息范围/, '要提醒群里得先放开消息范围');
});

test('名字列表的上下限在客户端就能提示', async () => {
  const { aliasesProblem, parseAliases, LLM_MAX_ALIASES, LLM_ALIAS_MAX_CHARS } = await import(
    '../src/js/notify-llm.js'
  );

  assert.deepEqual(parseAliases(' 大肥鱼 \n\n 肥鱼 '), ['大肥鱼', '肥鱼']);
  assert.equal(aliasesProblem(parseAliases('大肥鱼\n肥鱼')), '');
  assert.match(
    aliasesProblem(Array.from({ length: LLM_MAX_ALIASES + 1 }, (_, i) => `名${i}`)),
    /最多/,
  );
  assert.match(aliasesProblem(['字'.repeat(LLM_ALIAS_MAX_CHARS + 1)]), /太长/);
  // 空列表是合法的：面板清空 = 不按名字接话。
  assert.equal(aliasesProblem([]), '');
});

test('面板有配名字的输入框，说明指向人格卡', async () => {
  const { readFile } = await import('node:fs/promises');
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  assert.match(html, /id="notify-llm-aliases"/);
  assert.match(html, /id="notify-llm-aliases-count"/);
  assert.match(html, /换卡记得改这里|人格卡换了记得改这里/);
  assert.match(html, /关闭后只回应 @ 和引用/);
});

test('notification workspaces retain original fields and separate save scopes', async () => {
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  assert.match(html, /id="notify-llm-tabs"[^>]*role="tablist"/);

  const names = ['overview', 'gate', 'persona', 'memory', 'knowledge', 'channels'];
  const tabs = names.map(name => html.indexOf(`id="notify-llm-tab-${name}"`));
  const panels = names.map(name => html.indexOf(`id="notify-llm-panel-${name}"`));
  assert.ok(tabs.every((at, i) => at > 0 && (i === 0 || at > tabs[i - 1])), '页签按顺序排列');
  assert.ok(panels.every((at, i) => at > 0 && (i === 0 || at > panels[i - 1])), '页签内容按顺序排列');
  assert.doesNotMatch(html.slice(panels[0] - 200, panels[0] + 200), /\bhidden\b/);
  for (const at of panels.slice(1)) assert.match(html.slice(at - 10, at + 220), /\bhidden\b/);
  assert.doesNotMatch(html, /id="notify-llm-tab-(?:chat|judge)"/);

  // 每页放它管的东西。
  const inPanel = (name, id) => {
    const from = panels[names.indexOf(name)];
    const next = panels[names.indexOf(name) + 1] ?? html.indexOf('id="notify-save-dock"');
    const at = html.indexOf(`id="${id}"`);
    return at > from && at < next;
  };
  assert.ok(inPanel('overview', 'notify-llm-enabled'));
  assert.ok(inPanel('overview', 'notify-llm-ready'));
  assert.ok(inPanel('overview', 'notify-llm-participation-decisions'));
  assert.ok(inPanel('overview', 'notify-llm-context-list'));
  assert.ok(inPanel('gate', 'notify-llm-switches-gate'));
  assert.ok(inPanel('gate', 'notify-llm-wake-keywords'));
  assert.ok(inPanel('gate', 'notify-llm-aliases'));
  assert.ok(inPanel('gate', 'notify-llm-decide-title'));
  assert.ok(inPanel('persona', 'notify-llm-persona-title'));
  assert.ok(inPanel('persona', 'notify-llm-pins'));
  assert.ok(inPanel('persona', 'notify-llm-switches-persona'));
  assert.ok(inPanel('memory', 'notify-llm-switches-memory'));
  assert.ok(inPanel('memory', 'notify-llm-memory-title'));
  assert.ok(inPanel('memory', 'notify-llm-memory-filter-kind'));
  assert.ok(inPanel('knowledge', 'notify-llm-switches-knowledge'));
  assert.ok(inPanel('knowledge', 'notify-llm-knowledge-editor-heading'));
  assert.equal(inPanel('knowledge', 'notify-llm-meme-title'), false);
  assert.ok(inPanel('knowledge', 'notify-llm-search-title'));
  assert.ok(inPanel('channels', 'notify-llm-provider-title'));
  assert.ok(inPanel('channels', 'notify-llm-comment-live-title'));

  const dock = html.indexOf('id="notify-save-dock"');
  assert.ok(dock > panels.at(-1), '保存条应在页签内容之后');
  assert.ok(html.indexOf('id="notify-save-btn"') > dock);
  assert.ok(html.indexOf('id="notify-test-btn"') > html.indexOf('id="notify-channel"'));
  assert.ok(html.indexOf('id="notify-test-btn"') < html.indexOf('id="notify-rules"'), 'actual send test stays with QQ account');
  assert.ok(html.indexOf('id="notify-llm-save-config"') > dock);
  for (const workspace of ['overview', 'notifications', 'assistants', 'resources']) assert.equal(html.split(`data-notify-workspace="${workspace}"`).length - 1, 1);
  assert.match(html, /id="notify-learning-panel"[^>]*data-notify-pages="assistants\/learning"/);
  assert.match(html, /id="notify-llm-save-config">保存共用AI设置/);
  const saveGuidance = html.match(/<details\b[^>]*class="[^"]*\bnotify-save-legend\b[^"]*"[^>]*>([\s\S]*?)<\/details>/)?.[1];
  assert.ok(saveGuidance, '保存条保留独立的保存范围说明');
  const scopes = [...saveGuidance.matchAll(/<section\b[^>]*>([\s\S]*?)<\/section>/g)].map(match => match[1]);
  assert.deepEqual(scopes.map(scope => scope.match(/<h4>([^<]+)<\/h4>/)?.[1]), ['共用 AI', '通知设置', '即时操作', '各卡片独立保存']);
  assert.ok(scopes[2].includes('直接提交') && scopes[2].includes('无需再保存整页'), '即时操作说明自身提交，不要求再保存整页');
  assert.ok(scopes[3].includes('在该卡片保存'), '独立卡片说明保留自己的保存入口');
});

test('表情包标签纯函数：分隔、去重、上限与上传 query', async () => {
  const { stickerDeletePath, stickerPreviewPath } = await import('../src/js/notify-llm.js');

  assert.deepEqual(parseStickerTags(' 开心、猫猫, 无语，鼓励 '), ['开心', '猫猫', '无语', '鼓励']);
  assert.deepEqual(parseStickerTags(['开心', ' 开心 ', '', '猫猫']), ['开心', '猫猫']);
  assert.deepEqual(parseStickerTags(''), []);
  assert.deepEqual(parseStickerTags(undefined), []);

  assert.equal(stickerTagsProblem([]), '');
  assert.equal(stickerTagsProblem(['开心', '猫猫']), '');
  assert.match(
    stickerTagsProblem(Array.from({ length: STICKER_MAX_TAGS + 1 }, (_, i) => `标签${i}`)),
    /最多/,
  );
  assert.match(stickerTagsProblem(['字'.repeat(STICKER_MAX_TAG_CHARS + 1)]), /最多/);
  assert.match(stickerTagsProblem(['开心\u0007']), /控制字符/);

  const items = normalizeStickers({
    items: [
      { name: ' 开心 ', file: ' a.png ', bytes: 10, at: 2, tags: [' 猫猫 ', '猫猫', '', '鼓励'] },
      { name: '无语', file: 'b.png', tags: Array.from({ length: STICKER_MAX_TAGS + 2 }, (_, i) => `t${i}`) },
      { name: '', file: 'c.png' },
    ],
  });
  assert.equal(items.length, 2);
  assert.equal(items[0].name, '开心');
  assert.equal(items[0].file, 'a.png');
  assert.deepEqual(items[0].tags, ['猫猫', '鼓励']);
  assert.deepEqual(items[1].tags, ['t0', 't1', 't2', 't3'], '多余标签在客户端截断');

  assert.equal(
    stickerUploadPath(' 开心 ', ['猫猫', '无语']),
    '/api/notify/llm/stickers?name=%E5%BC%80%E5%BF%83&tags=%E7%8C%AB%E7%8C%AB%2C%E6%97%A0%E8%AF%AD',
  );
  assert.equal(stickerUploadPath('开心'), '/api/notify/llm/stickers?name=%E5%BC%80%E5%BF%83');
  assert.equal(stickerTagsPath(), '/api/notify/llm/stickers/tags');
  assert.equal(stickerPreviewPath('a b.png'), '/api/notify/llm/stickers/a%20b.png');
  assert.equal(stickerDeletePath('a b.png'), '/api/notify/llm/stickers/a%20b.png');
  assert.match(
    stickerErrorMessage({ body: { data: { code: 'invalid_tag' } } }),
    /标签/,
  );
});

test('表情包卡片：tile 显示标签，改标签按钮把当前值交给回调', async () => {
  const doc = makeDocument();
  const els = llmElements(doc);
  const calls = [];
  const screen = bindCards(createCardsState(), {
    editStickerTags: (file, name, tags) => calls.push([file, name, tags]),
  });
  screen.renderStickersInto(
    doc,
    els,
    [
      { name: '开心', file: 'a.png', bytes: 10, at: 1, tags: ['猫猫', '鼓励'] },
      { name: '无语', file: 'b.png', bytes: 10, at: 2, tags: [] },
    ],
    false,
  );

  const groups = findByClass(els.stickerGroups, 'notify-llm-sticker-group');
  assert.equal(groups.length, 2);
  assert.equal(els.stickerCount.textContent, '2 个名字 · 2 张');
  assert.equal(els.stickerEmpty.hidden, true);

  const badges = findByClass(els.stickerGroups, 'notify-llm-sticker-tag');
  assert.deepEqual(badges.map(badge => badge.textContent), ['猫猫', '鼓励']);
  assert.equal(badges[0].getAttribute('data-tag'), '猫猫');

  const edits = findByClass(els.stickerGroups, 'notify-llm-sticker-edit-tags');
  assert.equal(edits.length, 2);
  assert.equal(edits[0].getAttribute('data-file'), 'a.png');
  edits[0].listeners.get('click')();
  assert.deepEqual(calls, [['a.png', '开心', ['猫猫', '鼓励']]]);

  // 第二张没有标签：徽标区隐藏，但改标签按钮仍在，回调拿到空表。
  const tiles = findByClass(els.stickerGroups, 'notify-llm-sticker-tile');
  const emptyTags = findByClass(tiles[1], 'notify-llm-sticker-tags')[0];
  assert.equal(emptyTags.hidden, true);
  edits[1].listeners.get('click')();
  assert.deepEqual(calls[1], ['b.png', '无语', []]);
});

test('表情图库：分类、标签和单独保存使用规则的控件已接入', async () => {
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  assert.match(html, /id="notify-sticker-upload-tags"/);
  assert.match(html, /id="notify-sticker-browse-category"/);
  assert.match(html, /id="notify-sticker-rule-save"/);
  assert.match(html, /每张最多 4 个标签/);
});
