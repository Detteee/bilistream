// 群助手面板：纯函数 + 假 DOM。不连网、不启动浏览器。
// 重点守三条线：Key 永不回填/回显、provider 三态 payload、记忆按群分组。
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';

// notify-llm.js -> dom.js -> dialog.js 在模块顶层就注册 document 事件；
// 测试进程没有浏览器，先给一个最小 stub 再动态 import。
if (!globalThis.document) globalThis.document = { addEventListener() {} };

const {
  LLM_MAX_PERSONAS,
  LLM_MAX_PINS,
  LLM_PRESETS,
  LLM_SWITCHES,
  assistantUpdate,
  baseUrlProblem,
  catalogPayload,
  llmElements,
  llmPatch,
  llmPatchMatches,
  llmView,
  memoryDeletePath,
  memoryGroups,
  parsePins,
  personaCopyDraft,
  personaErrorMessage,
  personaTableAfterDelete,
  personaViewFromResponse,
  pinStats,
  pinsProblem,
  relayPayload,
  renderLlmInto,
  showPersonaError,
  submitPersonaTable,
  validatePersonaCards,
} = await import('../src/js/notify-llm.js');

class FakeElement {
  constructor(tagName, id = '') {
    this.tagName = String(tagName).toUpperCase();
    this.id = id;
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
  }

  get textContent() {
    return this._text + this.children.map(child => child?.textContent ?? '').join('');
  }

  set textContent(value) {
    this._text = String(value ?? '');
    this.children = [];
  }

  append(...nodes) {
    this.children.push(...nodes);
  }

  replaceChildren(...nodes) {
    this._text = '';
    this.children = [...nodes];
  }

  setAttribute(name, value) {
    this.attributes.set(name, String(value));
  }

  getAttribute(name) {
    return this.attributes.has(name) ? this.attributes.get(name) : null;
  }

  removeAttribute(name) {
    this.attributes.delete(name);
  }

  addEventListener(type, listener) {
    const list = this.listeners.get(type) || [];
    list.push(listener);
    this.listeners.set(type, list);
  }
}

function makeDocument() {
  const nodes = new Map();
  const doc = {
    createElement(tag) {
      return new FakeElement(tag);
    },
    getElementById(id) {
      return nodes.get(id) || null;
    },
    register(id) {
      const node = new FakeElement('div', id);
      nodes.set(id, node);
      return node;
    },
  };
  for (const id of Object.values({
    panel: 'notify-llm',
    badge: 'notify-llm-state-badge',
    summary: 'notify-llm-summary',
    enabled: 'notify-llm-enabled',
    switches: 'notify-llm-switches',
    presets: 'notify-llm-presets',
    relays: 'notify-llm-relays',
    relayCount: 'notify-llm-relay-count',
    addRow: 'notify-llm-add-row',
    saveKeys: 'notify-llm-save-keys',
    keyResult: 'notify-llm-key-result',
    relayError: 'notify-llm-relay-error',
    model: 'notify-llm-model',
    pins: 'notify-llm-pins',
    pinsCount: 'notify-llm-pins-count',
    configDirty: 'notify-llm-config-dirty',
    configResult: 'notify-llm-config-result',
    configError: 'notify-llm-config-error',
    saveConfig: 'notify-llm-save-config',
    memoryGroups: 'notify-llm-memory-groups',
    memoryCount: 'notify-llm-memory-count',
    memoryEmpty: 'notify-llm-memory-empty',
    memoryClear: 'notify-llm-memory-clear',
    memoryError: 'notify-llm-memory-error',
    personaDefault: 'notify-llm-persona-default',
    personaList: 'notify-llm-persona-list',
    personaCount: 'notify-llm-persona-count',
    personaEmpty: 'notify-llm-persona-empty',
    personaEditorTitle: 'notify-llm-persona-editor-title',
    personaName: 'notify-llm-persona-name',
    personaContent: 'notify-llm-persona-content',
    personaSave: 'notify-llm-persona-save',
    personaCancel: 'notify-llm-persona-cancel',
    personaNew: 'notify-llm-persona-new',
    personaCopy: 'notify-llm-persona-copy',
    personaSaveDefault: 'notify-llm-persona-save-default',
    personaReload: 'notify-llm-persona-reload',
    personaDirty: 'notify-llm-persona-dirty',
    personaResult: 'notify-llm-persona-result',
    personaError: 'notify-llm-persona-error',
  })) {
    doc.register(id);
  }
  return doc;
}

function collect(node, out = new Map()) {
  if (!node) return out;
  if (node.id) out.set(node.id, node);
  for (const child of node.children || []) collect(child, out);
  return out;
}

function pageText(els) {
  return [
    els.summary,
    els.switches,
    els.presets,
    els.relays,
    els.model,
    els.pins,
    els.memoryGroups,
    els.memoryCount,
  ].map(node => node?.textContent ?? '').join('\n');
}

function notifyData({ llm = {}, providers = [], memory = [] } = {}) {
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
        knowledge: false,
        stickers: true,
        model: '',
        pins: [],
        catalogs: [],
        ...llm,
      },
    },
    llm: { providers, memory },
  };
}

function render(data) {
  const doc = makeDocument();
  const els = llmElements(doc);
  renderLlmInto(doc, els, llmView(data), { busy: false });
  return { doc, els };
}

test('中转行的占位符只看 set，页面不回显 Key / base_url', () => {
  const catalogs = [
    {
      display_name: '中转一',
      protocol: 'chat_completions',
      auth: 'bearer',
      thinking_format: 'auto',
      // 这两个字段是「后端不该给」的诱饵：即使误传也不能渲染出来。
      base_url: 'https://secret.example/v1',
      api_key: 'sk-LEAK-123',
      models: [{ id: 'm-1', name: '模型', vision: false, context_window: 8192, max_tokens: 128, reasoning: '', efforts: [] }],
    },
    { display_name: '', protocol: 'responses', auth: 'x-api-key', thinking_format: 'anthropic', models: [] },
  ];
  const { doc, els } = render(notifyData({
    llm: { catalogs },
    providers: [
      { index: 0, set: true, base_url: 'https://secret.example/v1', api_key: 'sk-LEAK-123' },
      { index: 1, set: false, base_url: 'https://secret.example/v1', api_key: 'sk-LEAK-123' },
    ],
  }));
  const nodes = collect(els.relays);
  const key0 = nodes.get('notify-llm-key-0');
  const key1 = nodes.get('notify-llm-key-1');
  assert.equal(key0.placeholder, '已保存');
  assert.equal(key1.placeholder, '未设置');
  assert.equal(key0.value, '');
  assert.equal(key1.value, '');
  assert.equal(key0.type, 'password');
  assert.equal(nodes.get('notify-llm-base-0').value, '');
  assert.equal(nodes.get('notify-llm-base-1').value, '');

  const text = pageText(els);
  assert.ok(!text.includes('sk-LEAK-123'), '页面文本不得出现 API Key');
  assert.ok(!text.includes('https://secret.example'), '页面文本不得出现 base_url');
  assert.equal(nodes.get('notify-llm-display-0').value, '中转一');
  assert.equal(nodes.get('notify-llm-set-0').textContent, '已保存 Key');
  assert.equal(doc.getElementById('notify-llm-state-badge').textContent, '已启用');
});

test('未改动的已存槽不提交 api_key 字段（缺省 = 保留）', () => {
  const payload = relayPayload(2, [
    { set: true, base_url: '' },
    { set: true, base_url: '', key: '' },
  ]);
  assert.deepEqual(payload, [{ base_url: '' }, { base_url: '' }]);
  assert.equal('api_key' in payload[0], false);
  assert.equal('api_key' in payload[1], false);

  // 只改 URL、Key 留空：同样保留已存 Key。
  assert.deepEqual(relayPayload(1, [{ set: true, base_url: 'https://api.example.com' }]), [
    { base_url: 'https://api.example.com' },
  ]);
  // 输入新 Key：替换。
  assert.deepEqual(relayPayload(1, [{ set: true, key: ' sk-new ' }]), [
    { base_url: '', api_key: 'sk-new' },
  ]);
});

test('清除某个槽提交空串，并保持数组长度与下标占位', () => {
  const payload = relayPayload(3, [
    { set: true, base_url: 'https://keep.example' },
    { set: true, clear: true },
    { set: false },
  ]);
  assert.equal(payload.length, 3);
  assert.deepEqual(payload[0], { base_url: 'https://keep.example' });
  assert.deepEqual(payload[1], { base_url: '', api_key: '' });
  // 从未配置、也没输入的空槽：显式清空，避免「保留服务器旧值」的歧义。
  assert.deepEqual(payload[2], { base_url: '', api_key: '' });
});

test('协议 / 鉴权 / 思考档与六个子开关都写进 config.llm patch', () => {
  const patch = llmPatch({
    enabled: true,
    switches: { episodic: false, knowledge: true, members: true, auto: true, direct: false, stickers: true },
    model: 'm-1',
    pins: [' 置顶一 ', '', '置顶二'],
    catalogs: [{
      display_name: ' 中转 ',
      protocol: 'responses',
      auth: 'x-api-key',
      thinking_format: 'deepseek',
      models: [{ id: 'm-1', name: '模型', vision: true, context_window: 8192, max_tokens: 256, reasoning: 'r', efforts: [] }],
    }],
  });
  assert.equal(patch.enabled, true);
  assert.equal(patch.episodic, false);
  assert.equal(patch.knowledge, true);
  assert.equal(patch.model, 'm-1');
  assert.deepEqual(patch.pins, ['置顶一', '置顶二']);
  assert.equal(patch.catalogs[0].protocol, 'responses');
  assert.equal(patch.catalogs[0].auth, 'x-api-key');
  assert.equal(patch.catalogs[0].thinking_format, 'deepseek');
  assert.equal(patch.catalogs[0].display_name, '中转');
  assert.equal(patch.catalogs[0].models[0].max_tokens, 256);
  assert.equal(patch.catalogs[0].models[0].vision, true);

  assert.equal(patch.members, true);
  assert.equal(patch.auto, true);
  assert.equal(patch.direct, false);
  assert.equal(patch.stickers, true);
});

test('保存后回读校验：字段被改写或没生效时拒绝报「已保存」', () => {
  const patch = llmPatch({
    enabled: true,
    switches: { episodic: true, knowledge: true },
    model: 'm-1',
    pins: ['a'],
    catalogs: [{
      display_name: '中转',
      protocol: 'chat_completions',
      auth: 'bearer',
      thinking_format: 'auto',
      models: [{ id: 'm-1', name: '模型', vision: false, context_window: 0, max_tokens: 128 }],
    }],
  });
  const saved = {
    enabled: true,
    episodic: true,
    knowledge: true,
    model: 'm-1',
    pins: ['a'],
    catalogs: patch.catalogs,
  };
  assert.equal(llmPatchMatches(patch, saved), true);
  assert.equal(llmPatchMatches(patch, { ...saved, enabled: false }), false);
  assert.equal(llmPatchMatches(patch, { ...saved, pins: ['b'] }), false);
  assert.equal(llmPatchMatches(patch, { ...saved, catalogs: [] }), false);
  assert.equal(llmPatchMatches(patch, null), false);
});

test('置顶与 base_url 的客户端校验', () => {
  assert.deepEqual(parsePins(' a \r\n\r\n b\n'), ['a', 'b']);
  assert.equal(pinStats(['ab', '中文']).count, 2);
  assert.equal(pinStats(['ab', '中文']).bytes, 8);
  assert.equal(pinsProblem(['x']), '');
  assert.match(pinsProblem(Array.from({ length: LLM_MAX_PINS + 1 }, (_, i) => `p${i}`)), /最多 8 条/);
  assert.match(pinsProblem(['x'.repeat(2049)]), /2048 字节/);

  assert.equal(baseUrlProblem(''), '');
  assert.equal(baseUrlProblem('https://api.deepseek.com'), '');
  assert.equal(baseUrlProblem('http://127.0.0.1:8080/v1'), '');
  assert.equal(baseUrlProblem('http://localhost:3000'), '');
  assert.match(baseUrlProblem('http://api.example.com'), /https/);
  assert.match(baseUrlProblem('https://user:pass@api.example.com'), /用户名或密码/);
  assert.match(baseUrlProblem('https://api.example.com/?x=1'), /查询参数/);
  assert.match(baseUrlProblem('not a url'), /合法的 URL/);
});

test('名册「助手」列提交 assistant 数组，且不影响 enabled 数组', async () => {
  assert.deepEqual(assistantUpdate(42, true), [{ local_id: 42, assistant: true }]);
  assert.deepEqual(assistantUpdate(42, false), [{ local_id: 42, assistant: false }]);

  const source = await readFile(new URL('../src/js/notify.js', import.meta.url), 'utf8');
  assert.match(source, /notify-assistant-option/);
  assert.match(source, /body\.assistant = \[\{ local_id: localId, assistant: options\.assistant \}\]/);
  assert.match(source, /saveGroups\(group\.local_id, undefined, \{ assistant: assistantInput\.checked \}\)/);
  // 两列独立：assistant 提交仍带完整 enabled 数组（后端要求整表）。
  assert.match(source, /const enabled = \(settings\.groups \|\| \[\]\)\.map/);
});

test('情景记忆按 local_id 分组，组内按 at 倒序，绝不串台', () => {
  const memory = [
    { local_id: 1, group: 'A 群', text: 'a-old', at: 100 },
    { local_id: 2, group: '', text: 'b-only', at: 200 },
    { local_id: 1, group: 'A 群', text: 'a-new', at: 300 },
  ];
  const groups = memoryGroups(memory);
  assert.equal(groups.length, 2);
  assert.equal(groups[0].local_id, 1);
  assert.equal(groups[0].label, 'A 群');
  assert.deepEqual(groups[0].items.map(item => item.text), ['a-new', 'a-old']);
  assert.equal(groups[1].local_id, 2);
  assert.equal(groups[1].label, '群 2');
  assert.equal(memoryDeletePath(123), '/api/notify/llm/memory?local_id=123');
  assert.equal(memoryDeletePath(null), '/api/notify/llm/memory');
});

test('情景记忆渲染成可视分组，每组一个删除本群按钮', async () => {
  const { els } = render(notifyData({
    memory: [
      { local_id: 1, group: 'A 群', text: 'a-old', at: 100 },
      { local_id: 2, group: '', text: 'b-only', at: 200 },
      { local_id: 1, group: 'A 群', text: 'a-new', at: 300 },
    ],
  }));
  const cards = els.memoryGroups.children;
  assert.equal(cards.length, 2);
  assert.equal(cards[0].dataset.localId, '1');
  assert.equal(cards[1].dataset.localId, '2');
  assert.equal(cards[0].children[0].children[0].textContent, 'A 群');
  assert.equal(cards[1].children[0].children[0].textContent, '群 2');
  assert.equal(cards[0].children[1].children.length, 2);
  const clear = cards[0].children[0].children[2];
  assert.equal(clear.textContent, '删除本群');
  assert.equal(clear.getAttribute('data-local-id'), '1');
  assert.equal(els.memoryCount.textContent, '2 个群 · 3 条');
  assert.equal(els.memoryEmpty.hidden, true);

  // 隔离说明是静态骨架里的可见文案，不在 render 的文本节点里。
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  assert.match(html, /记忆按群隔离/);
  assert.match(html, /私聊不建情景记忆/);
  assert.equal(html.includes('共享记忆'), false);
});

test('六个子开关都有可见说明；已接线的可用，未接线的只读并讲明', () => {
  const { els } = render(notifyData({ llm: { catalogs: [] } }));
  const nodes = collect(els.switches);
  // 本任务接线的只有情景记忆与频道知识；其余四个等后续步骤。
  const wired = ['episodic', 'knowledge'];
  const pending = ['members', 'auto', 'direct', 'stickers'];
  for (const key of [...wired, ...pending]) {
    const input = nodes.get(`notify-llm-switch-${key}`);
    assert.ok(input, `${key} 必须渲染`);
    const help = nodes.get(`notify-llm-switch-help-${key}`);
    assert.ok(help.textContent.trim().length > 0, `${key} 必须有可见说明`);
    if (pending.includes(key)) {
      assert.equal(input.disabled, true, `${key} 还没接线，不能让人以为它有效`);
      assert.match(help.textContent, /未实现/);
    } else {
      assert.equal(input.disabled, false, `${key} 已接线，不能禁用`);
      assert.doesNotMatch(help.textContent, /未实现/);
    }
  }
});

test('操作者私聊的文案不把 QQ 群管理员混进来', () => {
  const { els } = render(notifyData({ llm: { catalogs: [] } }));
  const nodes = collect(els.switches);
  const help = nodes.get('notify-llm-switch-help-direct').textContent;
  const label = LLM_SWITCHES.find(item => item.key === 'direct').label;
  assert.match(label, /操作者私聊/);
  assert.doesNotMatch(label, /管理员私聊/);
  // 这段文案的唯一职责就是分清两个「管理员」：绑定在面板上的操作者 openid
  // 会被回复，群里的群主/管理员不会。
  assert.match(help, /QQ \u901a\u77e5| QQ 通知|绑定的那个操作者/);
  assert.match(help, /群主/);
});

test('三条预设分别覆盖 DeepSeek / OpenAI / Anthropic 的地址、协议、鉴权与模型 id', () => {
  assert.equal(LLM_PRESETS.length, 3);
  const by = Object.fromEntries(LLM_PRESETS.map(preset => [preset.key, preset]));
  assert.equal(by.deepseek.base_url, 'https://api.deepseek.com');
  assert.equal(by.deepseek.catalog.protocol, 'chat_completions');
  assert.equal(by.deepseek.catalog.auth, 'bearer');
  assert.equal(by.deepseek.catalog.models[0].id, 'deepseek-flash');
  assert.equal(by.openai.base_url, 'https://api.openai.com');
  assert.equal(by.openai.catalog.protocol, 'chat_completions');
  assert.equal(by.openai.catalog.auth, 'bearer');
  assert.ok(by.openai.catalog.models[0].id);
  assert.equal(by.anthropic.base_url, 'https://api.anthropic.com');
  assert.equal(by.anthropic.catalog.protocol, 'anthropic_messages');
  assert.equal(by.anthropic.catalog.auth, 'x-api-key');
  assert.ok(by.anthropic.catalog.models[0].id);
});

test('main.js 真的初始化了群助手面板，index.html 有骨架', async () => {
  const main = await readFile(new URL('../src/js/main.js', import.meta.url), 'utf8');
  assert.match(main, /initNotifyLlm\s*\(/);
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  assert.match(html, /id="notify-llm"/);
  assert.match(html, /id="notify-llm-save-config"/);
  assert.match(html, /id="notify-llm-save-keys"/);
});

test('目录 payload 只保留后端认识的字段（不透传 base_url）', () => {
  const payload = catalogPayload({
    display_name: 'x',
    protocol: 'anthropic_messages',
    auth: 'auto',
    thinking_format: 'anthropic',
    base_url: 'https://secret.example',
    api_key: 'sk-nope',
    models: [{ id: 'm', name: '', vision: false, context_window: 0, max_tokens: 128, base_url: 'https://secret.example' }],
  });
  assert.deepEqual(Object.keys(payload).sort(), ['auth', 'display_name', 'models', 'protocol', 'thinking_format']);
  assert.equal(JSON.stringify(payload).includes('secret.example'), false);
});

// ---------- 人格卡 ----------

const PERSONAS = {
  revision: 4,
  default_id: '',
  builtin: { name: '内置卡：大肥鱼', content: '内置人格正文' },
  cards: [
    { id: 'c1', name: '群友', content: '像群友一样说话', updated_at: 1700000000 },
    { id: 'c2', name: '客服', content: '简短、准确', updated_at: 0 },
  ],
};

function personaData(personas = PERSONAS) {
  return notifyData({ llm: { personas } });
}

test('内置卡恒为下拉首项；default_id 为空时选中它，命中时显示「默认」徽标', () => {
  const empty = render(personaData({ ...PERSONAS, default_id: '' })).els;
  const options = empty.personaDefault.children;
  assert.equal(options.length, 3);
  assert.equal(options[0].value, '');
  assert.equal(options[0].textContent, '内置卡：大肥鱼');
  assert.equal(options[0].selected, true);
  assert.equal(empty.personaDefault.value, '');
  assert.equal(empty.personaCount.textContent, '共 2 张');
  assert.equal(empty.personaList.children.length, 2);

  const picked = render(personaData({ ...PERSONAS, default_id: 'c1' })).els;
  assert.equal(picked.personaDefault.value, 'c1');
  assert.equal(picked.personaDefault.children[1].selected, true);
  const first = picked.personaList.children[0];
  const second = picked.personaList.children[1];
  assert.equal(first.getAttribute('data-persona-id'), 'c1');
  assert.ok(first.children.some(child => child.className.includes('notify-llm-persona-default-badge')));
  assert.equal(second.children.some(child => child.className.includes('notify-llm-persona-default-badge')), false);
  const actions = first.children[first.children.length - 1];
  assert.deepEqual(actions.children.map(button => button.textContent), ['编辑', '设为默认', '删除']);
});

test('GET 还没有 personas 时回退内置卡，不崩也不显示空白下拉', () => {
  const { els } = render(notifyData({ llm: {} }));
  assert.equal(els.personaDefault.children.length, 1);
  assert.equal(els.personaDefault.children[0].value, '');
  assert.equal(els.personaDefault.children[0].textContent, '内置卡：大肥鱼');
  assert.equal(els.personaCount.textContent, '共 0 张');
  assert.equal(els.personaEmpty.hidden, false);
});

test('新建卡提交 id 为空串，已有卡 id 原样回传', async () => {
  const calls = [];
  const send = async (path, body) => {
    calls.push({ path, body });
    return {
      success: true,
      data: {
        revision: 5,
        default_id: '',
        builtin: PERSONAS.builtin,
        cards: [
          { id: 'c1', name: '群友', content: '像群友一样说话', updated_at: 1700000000 },
          { id: 'c3', name: '新卡', content: '新正文', updated_at: 1700000001 },
        ],
      },
    };
  };
  const saved = await submitPersonaTable(
    { revision: 4, default_id: '', cards: PERSONAS.cards },
    [
      { id: 'c1', name: '群友', content: '像群友一样说话', updated_at: 1700000000 },
      { id: '', name: ' 新卡 ', content: '新正文' },
    ],
    '',
    send,
  );
  assert.equal(calls[0].path, '/api/notify/llm/personas');
  assert.deepEqual(calls[0].body, {
    expected_revision: 4,
    default_id: '',
    cards: [
      { id: 'c1', name: '群友', content: '像群友一样说话' },
      { id: '', name: '新卡', content: '新正文' },
    ],
  });
  // 新卡 id 采用服务端回读值，而不是本地补一个。
  assert.equal(saved.cards[1].id, 'c3');
});

test('删除默认卡时 body.default_id 变空，其余卡保持原顺序', async () => {
  const personas = { revision: 2, default_id: 'c1', cards: PERSONAS.cards };
  const next = personaTableAfterDelete(personas, 'c1');
  assert.equal(next.default_id, '');
  assert.deepEqual(next.cards.map(card => card.id), ['c2']);
  // 删非默认卡时保留当前默认。
  assert.equal(personaTableAfterDelete({ ...personas, default_id: 'c2' }, 'c1').default_id, 'c2');

  const calls = [];
  const send = async (path, body) => {
    calls.push({ path, body });
    return {
      data: {
        revision: 3,
        default_id: '',
        builtin: PERSONAS.builtin,
        cards: [{ id: 'c2', name: '客服', content: '简短、准确' }],
      },
    };
  };
  await submitPersonaTable(personas, next.cards, next.default_id, send);
  assert.equal(calls[0].body.default_id, '');
  assert.equal(calls[0].body.cards.length, 1);
  assert.equal(calls[0].body.cards[0].id, 'c2');
});

test('409 提示「另一个页签」，且不改本地 revision', async () => {
  const personas = { revision: 7, default_id: '', cards: [] };
  const conflict = { status: 409, body: { data: { code: 'revision_conflict', current_revision: 9 } } };
  let caught;
  try {
    await submitPersonaTable(personas, [{ id: '', name: 'x', content: '' }], '', async () => { throw conflict; });
  } catch (error) {
    caught = error;
  }
  assert.equal(caught, conflict);
  assert.equal(personas.revision, 7);
  assert.match(personaErrorMessage(conflict), /另一个页签/);
  assert.match(personaErrorMessage(conflict), /服务器版本 9/);

  const { els } = render(personaData(personas));
  showPersonaError(els, conflict);
  assert.equal(els.personaError.hidden, false);
  assert.match(els.personaError.textContent, /另一个页签/);
});

test('400 的 data.message 原样显示，不追加 data.field', () => {
  const { els } = render(personaData());
  const bad = {
    status: 400,
    body: {
      success: false,
      data: { code: 'invalid_field', field: 'llm.personas.cards' },
      message: '人格卡最多 20 张',
    },
  };
  showPersonaError(els, bad);
  assert.equal(els.personaError.textContent, '人格卡最多 20 张');
  assert.equal(els.personaError.hidden, false);
  assert.equal(els.personaResult.textContent, '');
  // 需求写的是 data.message；后端 reply() 把文案放在顶层 message，两条都兼容。
  showPersonaError(els, {
    status: 400,
    body: { data: { field: 'llm.personas.default_id', message: '默认卡不在列表里' } },
  });
  assert.equal(els.personaError.textContent, '默认卡不在列表里');
});

test('复制内置卡只生成新卡草稿，不发起保存', () => {
  assert.deepEqual(personaCopyDraft(PERSONAS), {
    id: '',
    name: '大肥鱼（副本）',
    content: '内置人格正文',
  });
});

test('人格卡客户端校验：张数、卡名、内容长度与默认卡归属', () => {
  assert.deepEqual(validatePersonaCards([{ id: 'c1', name: '群友', content: '' }], 'c1'), []);
  assert.match(validatePersonaCards([{ id: '', name: '  ', content: '' }], '')[0], /卡名不能为空/);
  assert.match(validatePersonaCards([{ id: '', name: 'x'.repeat(41), content: '' }], '')[0], /40/);
  assert.match(validatePersonaCards([{ id: '', name: 'x', content: 'y'.repeat(4097) }], '')[0], /4096/);
  assert.match(validatePersonaCards([], 'c1').join(''), /默认卡不在列表里/);
  const many = Array.from({ length: LLM_MAX_PERSONAS + 1 }, (_, i) => ({ id: `c${i}`, name: 'x', content: '' }));
  assert.match(validatePersonaCards(many, '').join(''), /最多 20 张/);
});

test('人格卡响应兼容裸视图与 { data } 两种包法', () => {
  const view = { revision: 1, default_id: 'c1', builtin: PERSONAS.builtin, cards: [PERSONAS.cards[0]] };
  assert.equal(personaViewFromResponse(view).cards[0].id, 'c1');
  assert.equal(personaViewFromResponse({ success: true, data: view }).cards[0].id, 'c1');
  assert.equal(personaViewFromResponse({ success: true }), null);
});

test('index.html 有人格卡骨架与文案；删除/设为默认前会检查未保存改动', async () => {
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  for (const id of [
    'notify-llm-persona-default',
    'notify-llm-persona-list',
    'notify-llm-persona-count',
    'notify-llm-persona-name',
    'notify-llm-persona-content',
    'notify-llm-persona-save',
    'notify-llm-persona-cancel',
    'notify-llm-persona-new',
    'notify-llm-persona-copy',
    'notify-llm-persona-error',
  ]) {
    assert.match(html, new RegExp(`id="${id}"`), `${id} 必须存在`);
  }
  assert.match(html, /人格卡决定 TA 怎么说话/);
  assert.match(html, /官方硬规则|平台硬规则/);
  assert.match(html, /覆盖层/);

  const source = await readFile(new URL('../src/js/notify-llm.js', import.meta.url), 'utf8');
  assert.match(source, /async function deletePersona[\s\S]{0,300}confirmPersonaDiscard\(\)/);
  assert.match(source, /async function setDefaultPersona[\s\S]{0,300}confirmPersonaDiscard\(\)/);
  assert.match(source, /submitPersonaTable\(view\.personas, cards, defaultId\)/);
});
