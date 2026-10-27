// 群助手（QQ 群 LLM）面板。刻意从 notify.js 拆出来：它有三条保存路径
// （配置走 PUT /api/notify，中转 Key 走 PUT /api/notify/llm/providers，
// 人格卡走 PUT /api/notify/llm/personas），而且中转 Key 是 write-only ——
// 前端永不回填、永不显示、永不记录。
import { deleteJson, putJson } from './api.js';
import { showNotification } from './dom.js';
import { formatUtc8 } from './notify-state.js';

export const LLM_MAX_CATALOGS = 3;
export const LLM_MAX_MODELS = 8;
export const LLM_MAX_PINS = 8;
export const LLM_MAX_PIN_BYTES = 2048;
export const LLM_MAX_PERSONAS = 20;
export const LLM_PERSONA_NAME_MAX = 40;
export const LLM_PERSONA_CONTENT_MAX = 4096;
export const PERSONA_BUILTIN_FALLBACK = { name: '内置卡：大肥鱼', content: '' };
const PERSONA_PATH = '/api/notify/llm/personas';

// 值必须和 src/notify/config.rs 的 serde 表示一致，别按界面文案猜。
export const LLM_PROTOCOLS = ['chat_completions', 'responses', 'anthropic_messages'];
export const LLM_AUTHS = ['auto', 'bearer', 'x-api-key'];
export const LLM_THINKING_FORMATS = ['auto', 'openai', 'deepseek', 'anthropic'];

const PROTOCOL_LABELS = {
  chat_completions: 'Chat Completions',
  responses: 'Responses',
  anthropic_messages: 'Anthropic Messages',
};
const AUTH_LABELS = {
  auto: '自动（按协议）',
  bearer: 'Authorization: Bearer',
  'x-api-key': 'x-api-key',
};
const THINKING_LABELS = {
  auto: '自动',
  openai: 'OpenAI（reasoning_effort）',
  deepseek: 'DeepSeek（thinking）',
  anthropic: 'Anthropic（budget_tokens）',
};

// 六个子开关，全部随 PUT /api/notify 的 config.llm 一起提交。
//
// `pending: true` 的开关本任务还没接线（对应 design 的后续步骤），渲染成
// 只读并在说明里讲明，避免操作者以为打开它就有效果。它们仍然带着 GET 读到的
// 原值提交，因为 `config.llm` 是整块 merge-patch 的。
export const LLM_SWITCHES = [
  {
    key: 'episodic',
    label: '情景记忆',
    help: '后台把群聊蒸馏成情景记忆；每个群单独存放，私聊不建。',
  },
  {
    key: 'members',
    label: '成员档案',
    pending: true,
    help: '未实现（后续任务）。计划：记录群成员的称呼与偏好，Key 加盐、不保存 openid。',
  },
  {
    key: 'auto',
    label: '自动接话',
    pending: true,
    help: '未实现（后续任务）。计划：QQ 群管理员在群设置里放开全量消息后，不 @ 也可按确定性规则接话。',
  },
  {
    key: 'direct',
    label: '操作者私聊',
    pending: true,
    help: '未实现（后续任务）。含义是：只有「QQ 通知」里绑定的那个操作者 QQ 号私聊机器人才回；QQ 群里的群主/管理员不算，群内也不受影响。',
  },
  {
    key: 'knowledge',
    label: '频道知识',
    help: '把命中的频道知识注入回复上下文。',
  },
  {
    key: 'stickers',
    label: '表情包',
    pending: true,
    help: '未实现（后续任务）。计划：允许机器人在回复里按名字发表情包。',
  },
];

function effort(id, kind) {
  return { id, kind };
}

function off() {
  return effort('off', { kind: 'off' });
}

// 预设只填表单，不发任何网络请求；保存后生效。
export const LLM_PRESETS = [
  {
    key: 'deepseek',
    label: 'DeepSeek',
    base_url: 'https://api.deepseek.com',
    catalog: {
      display_name: 'DeepSeek',
      protocol: 'chat_completions',
      auth: 'bearer',
      thinking_format: 'deepseek',
      models: [{
        id: 'deepseek-flash',
        name: 'DeepSeek Flash',
        vision: true,
        context_window: 1000000,
        max_tokens: 8192,
        reasoning: '',
        efforts: [off(), effort('low', { kind: 'level', value: 'low' }), effort('high', { kind: 'level', value: 'high' }), effort('max', { kind: 'level', value: 'max' })],
      }],
    },
  },
  {
    key: 'openai',
    label: 'OpenAI',
    base_url: 'https://api.openai.com',
    catalog: {
      display_name: 'OpenAI',
      protocol: 'chat_completions',
      auth: 'bearer',
      thinking_format: 'openai',
      models: [{
        id: 'gpt-4o-mini',
        name: 'GPT-4o mini',
        vision: true,
        context_window: 1000000,
        max_tokens: 8192,
        reasoning: '',
        efforts: [off(), effort('minimal', { kind: 'level', value: 'minimal' }), effort('low', { kind: 'level', value: 'low' }), effort('medium', { kind: 'level', value: 'medium' }), effort('high', { kind: 'level', value: 'high' })],
      }],
    },
  },
  {
    key: 'anthropic',
    label: 'Anthropic',
    base_url: 'https://api.anthropic.com',
    catalog: {
      display_name: 'Anthropic',
      protocol: 'anthropic_messages',
      auth: 'x-api-key',
      thinking_format: 'anthropic',
      models: [{
        id: 'claude-sonnet-4-5',
        name: 'Claude Sonnet 4.5',
        vision: true,
        context_window: 1000000,
        max_tokens: 8192,
        reasoning: '',
        efforts: [off(), effort('low', { kind: 'level', value: 'low' }), effort('medium', { kind: 'level', value: 'medium' }), effort('high', { kind: 'level', value: 'high' })],
      }],
    },
  },
];

const IDS = {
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
};

export function llmElements(doc = document) {
  const out = {};
  for (const [key, id] of Object.entries(IDS)) out[key] = doc.getElementById(id);
  return out;
}

let view = null;
let reload = null;
let busy = false;
let dirty = false;
let initialized = false;
let pendingData = null;
// 编辑器的本地状态：open=false 表示还没动过任何字段；id='' 表示新建。
let personaEditor = { open: false, id: '' };
// 下拉框选了但还没提交的默认卡；null = 跟随服务端。
let personaDraftDefault = null;

// ---------- 纯函数：把 GET 响应变成面板视图 ----------

function intOr(value, fallback) {
  const n = Number(value);
  return Number.isInteger(n) ? n : fallback;
}

function normalizeEffortKind(kind) {
  if (!kind || typeof kind !== 'object') return { kind: 'off' };
  if (kind.kind === 'level') return { kind: 'level', value: String(kind.value ?? '') };
  if (kind.kind === 'budget') return { kind: 'budget', value: intOr(kind.value, 0) };
  return { kind: 'off' };
}

function normalizeEffort(item) {
  const raw = item && typeof item === 'object' ? item : {};
  const kind = normalizeEffortKind(raw.kind);
  const fallback = kind.kind === 'level' ? kind.value : kind.kind;
  return { id: String(raw.id ?? fallback), kind };
}

export function normalizeModel(model = {}) {
  const raw = model && typeof model === 'object' ? model : {};
  return {
    id: String(raw.id ?? ''),
    name: String(raw.name ?? ''),
    vision: raw.vision === true,
    context_window: intOr(raw.context_window, 0),
    max_tokens: intOr(raw.max_tokens, 128),
    reasoning: String(raw.reasoning ?? ''),
    efforts: Array.isArray(raw.efforts) ? raw.efforts.slice(0, 8).map(normalizeEffort) : [],
  };
}

export function normalizeCatalog(catalog = {}) {
  const raw = catalog && typeof catalog === 'object' ? catalog : {};
  return {
    display_name: String(raw.display_name ?? ''),
    protocol: LLM_PROTOCOLS.includes(raw.protocol) ? raw.protocol : 'chat_completions',
    auth: LLM_AUTHS.includes(raw.auth) ? raw.auth : 'auto',
    thinking_format: LLM_THINKING_FORMATS.includes(raw.thinking_format) ? raw.thinking_format : 'auto',
    models: Array.isArray(raw.models) ? raw.models.slice(0, LLM_MAX_MODELS).map(normalizeModel) : [],
  };
}

export function normalizeMemory(memory) {
  if (!Array.isArray(memory)) return [];
  return memory.flatMap(item => {
    const raw = item && typeof item === 'object' ? item : {};
    const localId = intOr(raw.local_id, null);
    if (localId === null) return [];
    return [{
      local_id: localId,
      group: String(raw.group ?? ''),
      text: String(raw.text ?? ''),
      at: intOr(raw.at, 0),
    }];
  });
}

export function llmView(data) {
  const root = data && typeof data === 'object' ? data : null;
  if (!root || !root.config || typeof root.config !== 'object') {
    return {
      ready: false,
      enabled: false,
      switches: { episodic: true, knowledge: true, members: true, auto: false, direct: true, stickers: true },
      catalogs: [],
      providers: [],
      memory: [],
      model: '',
      pins: [],
      personas: normalizePersonas(null),
      revision: 0,
      secretRevision: null,
    };
  }
  const llm = root.config.llm && typeof root.config.llm === 'object' ? root.config.llm : {};
  const catalogs = (Array.isArray(llm.catalogs) ? llm.catalogs : []).slice(0, LLM_MAX_CATALOGS).map(normalizeCatalog);
  const flags = [];
  for (const provider of Array.isArray(root.llm?.providers) ? root.llm.providers : []) {
    if (Number.isInteger(provider?.index) && provider.index >= 0 && provider.index < LLM_MAX_CATALOGS) {
      flags[provider.index] = provider.set === true;
    }
  }
  const rows = Math.max(1, Math.min(LLM_MAX_CATALOGS, Math.max(catalogs.length, flags.length)));
  return {
    ready: true,
    enabled: llm.enabled === true,
    switches: {
      episodic: llm.episodic !== false,
      knowledge: llm.knowledge !== false,
      members: llm.members !== false,
      auto: llm.auto === true,
      direct: llm.direct !== false,
      stickers: llm.stickers !== false,
    },
    catalogs: Array.from({ length: rows }, (_, i) => catalogs[i] || normalizeCatalog({})),
    providers: Array.from({ length: rows }, (_, i) => flags[i] === true),
    memory: normalizeMemory(root.llm?.memory),
    model: String(llm.model ?? ''),
    pins: Array.isArray(llm.pins) ? llm.pins.map(String) : [],
    personas: normalizePersonas(llm.personas),
    revision: intOr(root.revision, 0),
    secretRevision: intOr(root.secret_revision, null),
  };
}

export function catalogPayload(catalog) {
  const c = normalizeCatalog(catalog);
  return {
    display_name: c.display_name.trim(),
    protocol: c.protocol,
    auth: c.auth,
    thinking_format: c.thinking_format,
    models: c.models.map(model => ({
      id: model.id.trim(),
      name: model.name.trim(),
      vision: model.vision,
      context_window: model.context_window,
      max_tokens: model.max_tokens,
      reasoning: model.reasoning,
      efforts: model.efforts.map(item => ({ id: item.id, kind: normalizeEffortKind(item.kind) })),
    })),
  };
}

export function llmPatch(input) {
  const source = input && typeof input === 'object' ? input : {};
  const switches = source.switches && typeof source.switches === 'object' ? source.switches : {};
  return {
    enabled: source.enabled === true,
    episodic: switches.episodic !== false,
    members: switches.members !== false,
    auto: switches.auto === true,
    direct: switches.direct !== false,
    knowledge: switches.knowledge !== false,
    stickers: switches.stickers !== false,
    model: String(source.model ?? ''),
    pins: Array.isArray(source.pins) ? source.pins.map(pin => String(pin).trim()).filter(Boolean) : [],
    catalogs: (Array.isArray(source.catalogs) ? source.catalogs : []).map(catalogPayload),
  };
}

export function llmPatchMatches(patch, savedLlm) {
  if (!savedLlm || typeof savedLlm !== 'object') return false;
  if (Boolean(savedLlm.enabled) !== patch.enabled) return false;
  if ((savedLlm.episodic !== false) !== patch.episodic) return false;
  if ((savedLlm.members !== false) !== patch.members) return false;
  if ((savedLlm.auto === true) !== patch.auto) return false;
  if ((savedLlm.direct !== false) !== patch.direct) return false;
  if ((savedLlm.knowledge !== false) !== patch.knowledge) return false;
  if ((savedLlm.stickers !== false) !== patch.stickers) return false;
  if (String(savedLlm.model ?? '') !== patch.model) return false;
  const pins = Array.isArray(savedLlm.pins) ? savedLlm.pins.map(String) : [];
  if (JSON.stringify(pins) !== JSON.stringify(patch.pins)) return false;
  const catalogs = (Array.isArray(savedLlm.catalogs) ? savedLlm.catalogs : []).map(catalogPayload);
  return JSON.stringify(catalogs) === JSON.stringify(patch.catalogs);
}

export function parsePins(text) {
  return String(text ?? '')
    .split(/\r?\n/)
    .map(line => line.trim())
    .filter(Boolean);
}

export function pinStats(pins) {
  const list = Array.isArray(pins) ? pins : [];
  const join = list.join('');
  const bytes = typeof TextEncoder === 'function'
    ? new TextEncoder().encode(join).length
    : Buffer.byteLength(join, 'utf8');
  return { count: list.length, bytes };
}

export function pinsProblem(pins) {
  const { count, bytes } = pinStats(pins);
  if (count > LLM_MAX_PINS) return `置顶最多 ${LLM_MAX_PINS} 条，当前 ${count} 条。`;
  if (bytes > LLM_MAX_PIN_BYTES) return `置顶合计最多 ${LLM_MAX_PIN_BYTES} 字节，当前 ${bytes} 字节。`;
  return '';
}

function charLength(value) {
  return [...String(value ?? '')].length;
}

export function validateLlmPatch(patch) {
  const problems = [];
  if (!Array.isArray(patch.catalogs)) return ['中转配置不合法。'];
  if (patch.catalogs.length > LLM_MAX_CATALOGS) problems.push(`最多 ${LLM_MAX_CATALOGS} 条中转。`);
  const pinIssue = pinsProblem(patch.pins);
  if (pinIssue) problems.push(pinIssue);
  patch.catalogs.forEach((catalog, index) => {
    const row = index + 1;
    const c = normalizeCatalog(catalog);
    if (charLength(c.display_name) > 120) problems.push(`中转 ${row}：显示名最多 120 个字符。`);
    if (c.models.length > LLM_MAX_MODELS) problems.push(`中转 ${row}：最多 ${LLM_MAX_MODELS} 个模型。`);
    c.models.forEach((model, modelIndex) => {
      const slot = `中转 ${row} 模型 ${modelIndex + 1}`;
      if (!model.id.trim()) problems.push(`${slot}：模型 id 不能为空。`);
      else if (charLength(model.id) > 120) problems.push(`${slot}：模型 id 最多 120 个字符。`);
      if (charLength(model.name) > 120) problems.push(`${slot}：显示名最多 120 个字符。`);
      if (model.max_tokens < 1 || model.max_tokens > 1000000) problems.push(`${slot}：最大输出需在 1–1000000 之间。`);
      if (model.context_window !== 0 && (model.context_window < 1024 || model.context_window > 2000000)) {
        problems.push(`${slot}：上下文窗口需为 0（未知）或 1024–2000000。`);
      }
    });
  });
  return problems;
}

export function baseUrlProblem(value) {
  const raw = String(value ?? '').trim();
  if (!raw) return '';
  let url;
  try {
    url = new URL(raw);
  } catch {
    return '不是合法的 URL。';
  }
  if (url.username || url.password) return '不能包含用户名或密码。';
  if (url.search || url.hash) return '不能带查询参数或片段。';
  if (url.protocol === 'https:') return '';
  const loopback = url.hostname === '127.0.0.1' || url.hostname === 'localhost' || url.hostname === '[::1]' || url.hostname === '::1';
  if (url.protocol === 'http:' && loopback) return '';
  return '必须使用 https://（仅本机可用 http://127.0.0.1 / localhost / [::1]）。';
}

// 三态语义：api_key 缺失 = 保留；api_key: "" = 清除；有值 = 替换。
// 下标即身份，数组长度必须与右栏行数一致，清空的槽也要占位。
export function relayEntry(input = {}) {
  const row = input && typeof input === 'object' ? input : {};
  if (row.clear === true) return { base_url: '', api_key: '' };
  const baseUrl = String(row.base_url ?? '').trim();
  const key = String(row.key ?? '').trim();
  const entry = { base_url: baseUrl };
  if (key) entry.api_key = key;
  else if (row.set !== true) entry.api_key = '';
  return entry;
}

export function relayPayload(count, rows = []) {
  return Array.from({ length: count }, (_, i) => relayEntry(rows[i]));
}

export function assistantUpdate(localId, assistant) {
  return [{ local_id: localId, assistant: assistant === true }];
}

// 情景记忆按群隔离：先按 local_id 分组，组内 at 倒序；组间按最近一条倒序。
export function memoryGroups(memory) {
  const groups = new Map();
  for (const item of normalizeMemory(memory)) {
    if (!groups.has(item.local_id)) groups.set(item.local_id, []);
    groups.get(item.local_id).push(item);
  }
  return [...groups.entries()]
    .map(([localId, items]) => {
      items.sort((a, b) => b.at - a.at);
      return {
        local_id: localId,
        label: items[0].group || `群 ${localId}`,
        items,
      };
    })
    .sort((a, b) => (b.items[0]?.at ?? 0) - (a.items[0]?.at ?? 0) || a.local_id - b.local_id);
}

export function memoryDeletePath(localId) {
  if (localId === null || localId === undefined) return '/api/notify/llm/memory';
  return `/api/notify/llm/memory?local_id=${encodeURIComponent(localId)}`;
}

// ---------- 人格卡：纯函数 ----------

export function normalizePersonaCard(card = {}) {
  const raw = card && typeof card === 'object' ? card : {};
  return {
    id: String(raw.id ?? ''),
    name: String(raw.name ?? ''),
    content: String(raw.content ?? ''),
    updated_at: intOr(raw.updated_at, 0),
  };
}

export function normalizePersonas(personas) {
  const raw = personas && typeof personas === 'object' ? personas : {};
  const cards = Array.isArray(raw.cards) ? raw.cards.slice(0, LLM_MAX_PERSONAS).map(normalizePersonaCard) : [];
  const ids = new Set(cards.map(card => card.id).filter(Boolean));
  const defaultId = typeof raw.default_id === 'string' ? raw.default_id : '';
  const builtin = raw.builtin && typeof raw.builtin === 'object' ? raw.builtin : {};
  return {
    revision: intOr(raw.revision, 0),
    default_id: defaultId && ids.has(defaultId) ? defaultId : '',
    cards,
    builtin: {
      name: String(builtin.name ?? '').trim() || PERSONA_BUILTIN_FALLBACK.name,
      content: String(builtin.content ?? ''),
    },
  };
}

// 整表替换：已有卡必须原样回传 id，新卡的 id 传空串，让服务端分配。
export function personaSaveBody(personas, cards, defaultId) {
  return {
    expected_revision: intOr(personas?.revision, 0),
    default_id: String(defaultId ?? ''),
    cards: (Array.isArray(cards) ? cards : []).map(card => ({
      id: String(card?.id ?? ''),
      name: String(card?.name ?? '').trim(),
      content: String(card?.content ?? ''),
    })),
  };
}

export function validatePersonaCards(cards, defaultId = '') {
  const list = Array.isArray(cards) ? cards : [];
  const problems = [];
  if (list.length > LLM_MAX_PERSONAS) problems.push(`人格卡最多 ${LLM_MAX_PERSONAS} 张。`);
  list.forEach((card, index) => {
    const slot = `第 ${index + 1} 张`;
    const name = String(card?.name ?? '').trim();
    if (!name) problems.push(`${slot}：卡名不能为空。`);
    else if (charLength(name) > LLM_PERSONA_NAME_MAX) problems.push(`${slot}：卡名最多 ${LLM_PERSONA_NAME_MAX} 个字符。`);
    if (charLength(card?.content ?? '') > LLM_PERSONA_CONTENT_MAX) {
      problems.push(`${slot}：人格说明最多 ${LLM_PERSONA_CONTENT_MAX} 个字符。`);
    }
  });
  if (defaultId && !list.some(card => card.id === defaultId)) problems.push('默认卡不在列表里。');
  return problems;
}

// 删除没有单独路由：从整表里去掉这张；删掉默认卡时把 default_id 交给服务端清空。
export function personaTableAfterDelete(personas, id, selectedDefault) {
  const cards = Array.isArray(personas?.cards) ? personas.cards : [];
  const defaultId = selectedDefault === undefined
    ? String(personas?.default_id ?? '')
    : String(selectedDefault ?? '');
  return {
    default_id: defaultId === id ? '' : defaultId,
    cards: cards.filter(card => card.id !== id).map(card => ({ ...card })),
  };
}

export function personaCopyDraft(personas) {
  const builtin = personas?.builtin || PERSONA_BUILTIN_FALLBACK;
  return { id: '', name: '大肥鱼（副本）', content: String(builtin.content ?? '') };
}

// 400 的 data.message 是可直接显示的中文整句，原样展示，不追加 field；
// 409 单独翻译成「另一个页签」，提醒用户重新读取而不是覆盖。
export function personaErrorMessage(error) {
  if (isConflict(error)) {
    const current = error?.body?.data?.current_revision;
    const suffix = Number.isInteger(current) ? `（服务器版本 ${current}）` : '';
    return `另一个页签先改过人格卡${suffix}，请点「重新读取」后再改。`;
  }
  const data = error?.body?.data;
  if (data && typeof data.message === 'string' && data.message.trim()) return data.message;
  return error?.body?.message || error?.message || '保存失败，请稍后重试。';
}

export function personaViewFromResponse(result) {
  const raw = result && typeof result === 'object' ? result : {};
  const view = raw.data && Array.isArray(raw.data.cards) ? raw.data : (Array.isArray(raw.cards) ? raw : null);
  return view ? normalizePersonas(view) : null;
}

export async function submitPersonaTable(personas, cards, defaultId, send = putJson) {
  const body = personaSaveBody(personas, cards, defaultId);
  const result = await send(PERSONA_PATH, body);
  const saved = personaViewFromResponse(result);
  if (!saved) throw new Error('服务器没有返回人格卡数据。');
  return saved;
}

export function showPersonaError(els, error) {
  if (!els?.personaError) return;
  els.personaError.textContent = personaErrorMessage(error);
  els.personaError.hidden = false;
  if (els.personaResult) setText(els.personaResult, '');
}

// ---------- 渲染（纯 DOM，测试用假 document 调 renderLlmInto） ----------

function setText(el, text) {
  if (el) el.textContent = text;
}

function setHidden(el, hidden) {
  if (el) el.hidden = hidden;
}

function selectOptions(doc, values, labels, current) {
  return values.map(value => {
    const option = doc.createElement('option');
    option.value = value;
    option.textContent = labels[value] || value;
    option.selected = value === current;
    return option;
  });
}

function field(doc, labelFor, labelText, control, help, helpId) {
  const group = doc.createElement('div');
  group.className = 'control-group';
  const label = doc.createElement('label');
  label.setAttribute('for', labelFor);
  label.textContent = labelText;
  group.append(label, control);
  if (help) {
    const small = doc.createElement('small');
    small.className = 'settings-help-text';
    small.id = helpId;
    small.textContent = help;
    group.append(small);
  }
  return group;
}

function textInput(doc, id, className, value, placeholder) {
  const input = doc.createElement('input');
  input.type = 'text';
  input.id = id;
  input.className = className;
  input.value = value;
  if (placeholder) input.placeholder = placeholder;
  input.spellcheck = false;
  return input;
}

function numberInput(doc, id, className, value, min, max) {
  const input = doc.createElement('input');
  input.type = 'number';
  input.id = id;
  input.className = className;
  input.value = String(value);
  input.min = String(min);
  input.max = String(max);
  return input;
}

function selectInput(doc, id, className, values, labels, current) {
  const select = doc.createElement('select');
  select.id = id;
  select.className = className;
  select.append(...selectOptions(doc, values, labels, current));
  select.value = values.includes(current) ? current : values[0];
  return select;
}

function badge(doc, id, text, className = 'cluster-badge') {
  const span = doc.createElement('span');
  span.id = id;
  span.className = className;
  span.textContent = text;
  return span;
}

function renderSwitches(doc, container, current, disabled) {
  if (!container) return;
  const switches = current?.switches || {};
  container.replaceChildren(...LLM_SWITCHES.map(item => {
    const row = doc.createElement('label');
    row.className = 'notify-llm-switch-row';
    const control = doc.createElement('span');
    control.className = 'notify-llm-switch-control';
    const input = doc.createElement('input');
    input.type = 'checkbox';
    input.id = `notify-llm-switch-${item.key}`;
    input.checked = switches[item.key] === true;
    input.disabled = disabled || item.pending === true;
    const label = doc.createElement('span');
    label.className = 'notify-llm-switch-label';
    label.textContent = item.label;
    control.append(input, label);
    const help = doc.createElement('small');
    help.className = 'settings-help-text notify-llm-switch-help';
    help.id = `notify-llm-switch-help-${item.key}`;
    help.textContent = item.help;
    row.append(control, help);
    return row;
  }));
}

function renderPresets(doc, container, disabled) {
  if (!container) return;
  container.replaceChildren(...LLM_PRESETS.map(preset => {
    const button = doc.createElement('button');
    button.type = 'button';
    button.id = `notify-llm-preset-${preset.key}`;
    button.className = 'btn-ghost compact-btn notify-llm-preset';
    button.textContent = preset.label;
    button.title = `填入「${preset.label}」的地址、协议、鉴权与默认模型；不发请求，保存后生效。`;
    button.disabled = disabled;
    button.addEventListener('click', () => applyPreset(preset.key));
    return button;
  }));
}

function modelRow(doc, model, rowIndex, modelIndex, disabled) {
  const row = doc.createElement('div');
  row.className = 'notify-llm-model-row';
  row.dataset.modelIndex = String(modelIndex);

  const id = textInput(doc, `notify-llm-model-id-${rowIndex}-${modelIndex}`, 'notify-llm-model-id notify-mono', model.id, 'deepseek-flash');
  id.maxLength = 120;
  const name = textInput(doc, `notify-llm-model-name-${rowIndex}-${modelIndex}`, 'notify-llm-model-name', model.name, '留空用 id');
  name.maxLength = 120;
  const maxTokens = numberInput(doc, `notify-llm-model-max-${rowIndex}-${modelIndex}`, 'notify-llm-model-max', model.max_tokens, 1, 1000000);
  const context = numberInput(doc, `notify-llm-model-ctx-${rowIndex}-${modelIndex}`, 'notify-llm-model-ctx', model.context_window, 0, 2000000);

  const vision = doc.createElement('label');
  vision.className = 'notify-llm-model-vision';
  const visionInput = doc.createElement('input');
  visionInput.type = 'checkbox';
  visionInput.className = 'notify-llm-model-vision-input';
  visionInput.id = `notify-llm-model-vision-${rowIndex}-${modelIndex}`;
  visionInput.checked = model.vision === true;
  visionInput.disabled = disabled;
  const visionText = doc.createElement('span');
  visionText.textContent = '支持图片';
  vision.append(visionInput, visionText);

  const remove = doc.createElement('button');
  remove.type = 'button';
  remove.className = 'btn-ghost compact-btn notify-llm-model-remove';
  remove.textContent = '删除';
  remove.disabled = disabled;
  remove.addEventListener('click', () => {
    row.remove();
    refreshModelSelect();
    markDirty();
  });

  const actions = doc.createElement('div');
  actions.className = 'notify-llm-model-actions';
  actions.append(vision, remove);

  row.append(
    field(doc, id.id, '模型 id', id),
    field(doc, name.id, '显示名', name),
    field(doc, maxTokens.id, '最大输出', maxTokens),
    field(doc, context.id, '上下文', context),
    actions,
  );

  if (disabled) {
    id.disabled = true;
    name.disabled = true;
    maxTokens.disabled = true;
    context.disabled = true;
  }
  id.addEventListener('change', refreshModelSelect);
  return row;
}

function relayRow(doc, catalog, set, index, disabled) {
  const row = doc.createElement('div');
  row.className = 'notify-llm-relay';
  row.id = `notify-llm-relay-${index}`;
  row.dataset.index = String(index);
  row.dataset.clear = 'false';

  const head = doc.createElement('div');
  head.className = 'notify-llm-relay-head';
  const title = doc.createElement('h4');
  title.className = 'notify-llm-relay-title';
  title.textContent = `中转 ${index + 1}`;
  const state = badge(doc, `notify-llm-set-${index}`, set ? '已保存 Key' : '未设置 Key');
  const clear = doc.createElement('button');
  clear.type = 'button';
  clear.id = `notify-llm-clear-${index}`;
  clear.className = 'btn-ghost compact-btn notify-llm-clear';
  clear.textContent = '清除 Key';
  clear.disabled = disabled || !set;
  clear.addEventListener('click', () => markRelayClear(index));
  head.append(title, state, clear);

  const fields = doc.createElement('div');
  fields.className = 'cluster-settings-fields';

  // base_url：同样永不回填服务端值（后端在 llm.providers 里只回 set）。
  const base = textInput(doc, `notify-llm-base-${index}`, 'notify-mono', '', 'https://api.example.com（留空 = 未设置）');
  base.inputMode = 'url';
  base.setAttribute('aria-describedby', `notify-llm-base-help-${index}`);
  const key = doc.createElement('input');
  key.type = 'password';
  key.id = `notify-llm-key-${index}`;
  key.className = 'notify-llm-key';
  key.value = '';
  key.placeholder = set ? '已保存' : '未设置';
  key.autocomplete = 'new-password';
  key.spellcheck = false;
  key.setAttribute('aria-describedby', `notify-llm-key-help-${index}`);

  const protocol = selectInput(doc, `notify-llm-protocol-${index}`, 'notify-llm-protocol', LLM_PROTOCOLS, PROTOCOL_LABELS, catalog.protocol);
  const auth = selectInput(doc, `notify-llm-auth-${index}`, 'notify-llm-auth', LLM_AUTHS, AUTH_LABELS, catalog.auth);
  const thinking = selectInput(doc, `notify-llm-thinking-${index}`, 'notify-llm-thinking', LLM_THINKING_FORMATS, THINKING_LABELS, catalog.thinking_format);
  const display = textInput(doc, `notify-llm-display-${index}`, '', catalog.display_name, '例如：中转 / DeepSeek');
  display.maxLength = 120;

  fields.append(
    field(doc, base.id, '中转地址', base, '只接受 https://；本机可用 http://127.0.0.1 / localhost / [::1]。', `notify-llm-base-help-${index}`),
    field(doc, key.id, 'API Key', key, '永不回填。留空 = 保留已保存的 Key；点「清除 Key」并保存才会删除。', `notify-llm-key-help-${index}`),
    field(doc, protocol.id, '协议', protocol),
    field(doc, auth.id, '鉴权', auth),
    field(doc, thinking.id, '思考档', thinking),
    field(doc, display.id, '显示名', display),
  );

  const modelsHead = doc.createElement('div');
  modelsHead.className = 'notify-llm-models-head';
  const modelsTitle = doc.createElement('span');
  modelsTitle.className = 'notify-llm-models-title';
  modelsTitle.textContent = '模型目录';
  const addModel = doc.createElement('button');
  addModel.type = 'button';
  addModel.id = `notify-llm-add-model-${index}`;
  addModel.className = 'btn-ghost compact-btn notify-llm-add-model';
  addModel.textContent = '添加模型';
  addModel.disabled = disabled || catalog.models.length >= LLM_MAX_MODELS;
  addModel.addEventListener('click', () => addModelRow(index));
  modelsHead.append(modelsTitle, addModel);

  const models = doc.createElement('div');
  models.className = 'notify-llm-model-list';
  models.id = `notify-llm-models-${index}`;
  models.replaceChildren(...catalog.models.map((model, modelIndex) => modelRow(doc, model, index, modelIndex, disabled)));

  row.append(
    head,
    fields,
    modelsHead,
    models,
    (() => {
      const help = doc.createElement('small');
      help.className = 'settings-help-text';
      help.textContent = `每个中转最多 ${LLM_MAX_MODELS} 个模型；id 必填，未知上下文窗口填 0。`;
      return help;
    })(),
  );

  const unmarkClear = () => {
    if (row.dataset.clear !== 'true') return;
    row.dataset.clear = 'false';
    state.textContent = set ? '已保存 Key' : '未设置 Key';
    clear.textContent = '清除 Key';
    clear.disabled = disabled || !set;
  };
  base.addEventListener('input', unmarkClear);
  key.addEventListener('input', unmarkClear);
  if (disabled) {
    base.disabled = true;
    key.disabled = true;
    protocol.disabled = true;
    auth.disabled = true;
    thinking.disabled = true;
    display.disabled = true;
  }
  return row;
}

function renderRelays(doc, els, current, disabled) {
  if (!els.relays) return;
  const catalogs = current?.ready ? current.catalogs : [normalizeCatalog({})];
  const providers = current?.ready ? current.providers : [];
  els.relays.replaceChildren(...catalogs.map((catalog, index) => relayRow(doc, catalog, providers[index] === true, index, disabled)));
  setText(els.relayCount, `${catalogs.length} / ${LLM_MAX_CATALOGS}`);
  if (els.addRow) els.addRow.disabled = disabled || catalogs.length >= LLM_MAX_CATALOGS;
}

function modelOptions(catalogs) {
  const options = [{ value: '', label: '（第一条中转的第一个模型）' }];
  catalogs.forEach((catalog, index) => {
    catalog.models.forEach(model => {
      if (model.id) options.push({ value: model.id, label: `${index + 1} · ${model.name || model.id}` });
    });
  });
  return options;
}

function renderModelSelect(doc, select, catalogs, selected, disabled) {
  if (!select) return;
  const options = modelOptions(catalogs);
  if (selected && !options.some(option => option.value === selected)) {
    options.push({ value: selected, label: `${selected}（已不在目录中）` });
  }
  select.replaceChildren(...options.map(item => {
    const option = doc.createElement('option');
    option.value = item.value;
    option.textContent = item.label;
    option.selected = item.value === selected;
    return option;
  }));
  select.value = selected || '';
  select.disabled = disabled;
}

function updatePinsCount(els) {
  if (!els.pinsCount) return;
  const stats = pinStats(parsePins(els.pins?.value));
  const over = stats.count > LLM_MAX_PINS || stats.bytes > LLM_MAX_PIN_BYTES;
  els.pinsCount.textContent = over
    ? `超出上限：${stats.count} / ${LLM_MAX_PINS} 行 · ${stats.bytes} / ${LLM_MAX_PIN_BYTES} 字节`
    : `${stats.count} / ${LLM_MAX_PINS} 行 · ${stats.bytes} / ${LLM_MAX_PIN_BYTES} 字节`;
  els.pinsCount.dataset.tone = over ? 'warn' : '';
}

export function renderMemoryInto(doc, els, memory, disabled = false) {
  if (!els?.memoryGroups) return;
  const groups = memoryGroups(memory);
  els.memoryGroups.replaceChildren(...groups.map(group => {
    const card = doc.createElement('div');
    card.className = 'notify-llm-memory-group';
    card.dataset.localId = String(group.local_id);
    card.setAttribute('data-local-id', String(group.local_id));

    const head = doc.createElement('div');
    head.className = 'notify-llm-memory-head';
    const title = doc.createElement('span');
    title.className = 'notify-llm-memory-title';
    title.textContent = group.label;
    const count = doc.createElement('span');
    count.className = 'cluster-badge';
    count.textContent = `${group.items.length} 条`;
    const clear = doc.createElement('button');
    clear.type = 'button';
    clear.className = 'btn-ghost compact-btn notify-llm-memory-clear-group';
    clear.textContent = '删除本群';
    clear.disabled = disabled;
    clear.setAttribute('data-local-id', String(group.local_id));
    clear.setAttribute('aria-label', `删除 ${group.label} 的情景记忆`);
    clear.addEventListener('click', () => deleteMemory(group.local_id));
    head.append(title, count, clear);

    const list = doc.createElement('ul');
    list.className = 'notify-llm-memory-list';
    list.replaceChildren(...group.items.map(item => {
      const row = doc.createElement('li');
      row.className = 'notify-llm-memory-item';
      const text = doc.createElement('span');
      text.className = 'notify-llm-memory-text';
      text.textContent = item.text;
      const at = doc.createElement('time');
      at.className = 'notify-llm-memory-time';
      at.textContent = formatUtc8(item.at);
      row.append(text, at);
      return row;
    }));

    card.append(head, list);
    return card;
  }));
  setHidden(els.memoryEmpty, groups.length > 0);
  setText(els.memoryCount, `${groups.length} 个群 · ${Array.isArray(memory) ? memory.length : 0} 条`);
  if (els.memoryClear) els.memoryClear.disabled = disabled || !Array.isArray(memory) || memory.length === 0;
}

function personaEditorTitle(personas) {
  if (!personaEditor.open || !personaEditor.id) return '新建人格卡';
  const card = (personas?.cards || []).find(item => item.id === personaEditor.id);
  return card ? `正在编辑：${card.name || '未命名'}` : '新建人格卡';
}

function personaDirtyFrom(els, personas) {
  if (!els) return false;
  const defaultId = personas?.default_id || '';
  if ((els.personaDefault?.value || '') !== defaultId) return true;
  if (!personaEditor.open) return false;
  const name = els.personaName?.value ?? '';
  const content = els.personaContent?.value ?? '';
  if (personaEditor.id) {
    const card = (personas?.cards || []).find(item => item.id === personaEditor.id);
    if (!card) return true;
    return name !== card.name || content !== card.content;
  }
  return name.trim() !== '' || content !== '';
}

function personaRow(doc, card, isDefault, disabled) {
  const row = doc.createElement('div');
  row.className = 'notify-llm-persona-row';
  row.dataset.personaId = card.id;
  row.setAttribute('data-persona-id', card.id);

  const name = doc.createElement('strong');
  name.className = 'notify-llm-persona-name';
  name.textContent = card.name || '未命名';
  row.append(name);

  if (isDefault) {
    const mark = doc.createElement('span');
    mark.className = 'cluster-badge is-active notify-llm-persona-default-badge';
    mark.textContent = '默认';
    row.append(mark);
  }
  if (card.updated_at) {
    const meta = doc.createElement('span');
    meta.className = 'notify-llm-persona-meta';
    meta.textContent = `更新于 ${formatUtc8(card.updated_at)}`;
    row.append(meta);
  }

  const actions = doc.createElement('div');
  actions.className = 'notify-llm-persona-actions';
  const edit = doc.createElement('button');
  edit.type = 'button';
  edit.className = 'btn-ghost compact-btn notify-llm-persona-edit';
  edit.textContent = '编辑';
  edit.disabled = disabled;
  edit.addEventListener('click', () => editPersona(card.id));
  const setDefault = doc.createElement('button');
  setDefault.type = 'button';
  setDefault.className = 'btn-ghost compact-btn notify-llm-persona-default-action';
  setDefault.textContent = '设为默认';
  setDefault.disabled = disabled || isDefault;
  setDefault.addEventListener('click', () => setDefaultPersona(card.id));
  const remove = doc.createElement('button');
  remove.type = 'button';
  remove.className = 'btn-ghost compact-btn notify-llm-persona-delete';
  remove.textContent = '删除';
  remove.disabled = disabled;
  remove.addEventListener('click', () => deletePersona(card.id));
  actions.append(edit, setDefault, remove);
  row.append(actions);
  return row;
}

export function renderPersonaInto(doc, els, personas, options = {}) {
  if (!els?.personaDefault || !els?.personaList) return;
  const current = normalizePersonas(personas);
  const cards = current.cards;
  const disabled = options.busy === true || options.ready === false;

  let chosen = personaDraftDefault ?? current.default_id;
  if (chosen && !cards.some(card => card.id === chosen)) {
    personaDraftDefault = null;
    chosen = current.default_id;
  }
  const values = ['', ...cards.map(card => card.id)];
  const labels = { '': current.builtin.name };
  for (const card of cards) labels[card.id] = card.name || '未命名';
  els.personaDefault.replaceChildren(...selectOptions(doc, values, labels, chosen));
  els.personaDefault.value = values.includes(chosen) ? chosen : '';
  els.personaDefault.disabled = disabled;

  setText(els.personaCount, `共 ${cards.length} 张`);
  els.personaList.replaceChildren(...cards.map(card => personaRow(doc, card, card.id === current.default_id, disabled)));
  setHidden(els.personaEmpty, cards.length > 0);
  setText(els.personaEditorTitle, personaEditorTitle(current));
  if (personaEditor.id && !cards.some(card => card.id === personaEditor.id)) {
    personaEditor = { open: false, id: '' };
    if (els.personaName) els.personaName.value = '';
    if (els.personaContent) els.personaContent.value = '';
    setText(els.personaEditorTitle, '新建人格卡');
  }
  setHidden(els.personaDirty, !personaDirtyFrom(els, current));

  for (const el of [els.personaName, els.personaContent, els.personaSave, els.personaCancel,
    els.personaNew, els.personaCopy, els.personaSaveDefault, els.personaReload]) {
    if (el) el.disabled = disabled;
  }
}

export function renderLlmInto(doc, els, current, options = {}) {
  if (!els?.panel) return;
  const ready = current?.ready === true;
  const disabled = options.busy === true || !ready;
  if (els.panel?.dataset) els.panel.dataset.state = ready ? (current.enabled ? 'on' : 'off') : 'loading';
  setText(els.badge, ready ? (current.enabled ? '已启用' : '已关闭') : '读取中');
  if (els.badge) els.badge.className = current?.enabled ? 'cluster-badge is-active' : 'cluster-badge';
  setText(els.summary, !ready
    ? '正在读取群助手设置…'
    : current.enabled
      ? `群助手已启用：${current.catalogs.length} 条中转 · ${current.catalogs.reduce((n, c) => n + c.models.length, 0)} 个模型 · ${memoryGroups(current.memory).length} 个群有情景记忆。`
      : '群助手未启用。配好中转与模型后打开总开关。');
  if (els.enabled) {
    els.enabled.checked = current?.enabled === true;
    els.enabled.disabled = disabled;
  }
  renderSwitches(doc, els.switches, current, disabled);
  renderPresets(doc, els.presets, disabled);
  renderRelays(doc, els, current, disabled);
  renderModelSelect(doc, els.model, ready ? current.catalogs : [], ready ? current.model : '', disabled);
  if (els.pins) {
    els.pins.value = (current?.pins || []).join('\n');
    els.pins.disabled = disabled;
  }
  updatePinsCount(els);
  renderMemoryInto(doc, els, current?.memory || [], disabled);
  renderPersonaInto(doc, els, current?.personas, { busy: options.busy, ready });
  if (els.saveConfig) els.saveConfig.disabled = disabled;
  if (els.saveKeys) els.saveKeys.disabled = disabled;
  if (els.configDirty) els.configDirty.hidden = options.dirty !== true;
}

// ---------- DOM 读取 ----------

function readCatalogsFromDom() {
  const els = elements();
  const rows = els.relays ? Array.from(els.relays.children) : [];
  return rows.map((_, index) => {
    const previous = view?.catalogs?.[index] || normalizeCatalog({});
    const list = document.getElementById(`notify-llm-models-${index}`);
    const models = list
      ? Array.from(list.children).map(row => {
        const pick = selector => row.querySelector(selector);
        const id = pick('.notify-llm-model-id')?.value.trim() || '';
        // 只按 id 继承 reasoning / efforts；预设替换目录时不能把上一模型的
        // 思考档错配给新模型（同下标的旧模型可能完全无关）。
        const prior = previous.models.find(model => model.id === id);
        const maxRaw = Number.parseInt(pick('.notify-llm-model-max')?.value ?? '', 10);
        const contextRaw = Number.parseInt(pick('.notify-llm-model-ctx')?.value ?? '', 10);
        return {
          id,
          name: pick('.notify-llm-model-name')?.value.trim() || '',
          vision: pick('.notify-llm-model-vision-input')?.checked === true,
          context_window: Number.isInteger(contextRaw) ? contextRaw : 0,
          max_tokens: Number.isInteger(maxRaw) ? maxRaw : 128,
          reasoning: prior?.reasoning || '',
          efforts: prior?.efforts || [],
        };
      })
      : previous.models;
    return normalizeCatalog({
      display_name: document.getElementById(`notify-llm-display-${index}`)?.value.trim() || '',
      protocol: document.getElementById(`notify-llm-protocol-${index}`)?.value,
      auth: document.getElementById(`notify-llm-auth-${index}`)?.value,
      thinking_format: document.getElementById(`notify-llm-thinking-${index}`)?.value,
      models,
    });
  });
}

function readRelayInputs() {
  const els = elements();
  const count = els.relays ? els.relays.children.length : 0;
  return Array.from({ length: count }, (_, index) => {
    const row = document.getElementById(`notify-llm-relay-${index}`);
    return {
      set: view?.providers?.[index] === true,
      clear: row?.dataset?.clear === 'true',
      base_url: document.getElementById(`notify-llm-base-${index}`)?.value.trim() || '',
      key: document.getElementById(`notify-llm-key-${index}`)?.value.trim() || '',
    };
  });
}

function checkedSwitch(key) {
  return document.getElementById(`notify-llm-switch-${key}`)?.checked === true;
}

function markDirty() {
  dirty = true;
  const marker = document.getElementById(IDS.configDirty);
  if (marker) marker.hidden = false;
}

function hideError(el) {
  if (!el) return;
  el.hidden = true;
  el.textContent = '';
}

function showError(el, message) {
  if (!el) return;
  el.textContent = message;
  el.hidden = false;
}

function errorMessage(error) {
  const data = error?.body?.data || {};
  const message = error?.body?.message || error?.message || '保存失败，请稍后重试。';
  return data.field ? `${message}（${data.field}）` : message;
}

function isConflict(error) {
  const code = error?.body?.data?.code;
  return error?.status === 409 || code === 'revision_conflict' || code === 'group_roster_conflict';
}

function elements() {
  return llmElements(document);
}

// ---------- 交互 ----------

function applyPreset(key) {
  const preset = LLM_PRESETS.find(item => item.key === key);
  const els = elements();
  if (!preset || busy || !view?.ready || !els.relays) return;
  const base = document.getElementById('notify-llm-base-0');
  if (!base) return;
  base.value = preset.base_url;
  const display = document.getElementById('notify-llm-display-0');
  if (display) display.value = preset.catalog.display_name;
  setSelectValue('notify-llm-protocol-0', preset.catalog.protocol);
  setSelectValue('notify-llm-auth-0', preset.catalog.auth);
  setSelectValue('notify-llm-thinking-0', preset.catalog.thinking_format);
  const list = document.getElementById('notify-llm-models-0');
  if (list) {
    list.replaceChildren(...preset.catalog.models.map((model, index) => modelRow(document, normalizeModel(model), 0, index, false)));
  }
  const row = document.getElementById('notify-llm-relay-0');
  if (row && row.dataset.clear === 'true') row.dataset.clear = 'false';
  // 思考档（efforts / reasoning）不在 DOM 里，保存时从 view 的模型目录继承；
  // 预设必须先写回 view.catalogs[0]，否则 effort 会丢。
  view.catalogs[0] = normalizeCatalog(preset.catalog);
  const chosen = preset.catalog.models[0]?.id || '';
  renderModelSelect(document, els.model, readCatalogsFromDom(), chosen, false);
  markDirty();
}

function setSelectValue(id, value) {
  const select = document.getElementById(id);
  if (select) select.value = value;
}

function addModelRow(index) {
  if (busy || !view?.ready) return;
  const list = document.getElementById(`notify-llm-models-${index}`);
  if (!list || list.children.length >= LLM_MAX_MODELS) return;
  list.append(modelRow(document, normalizeModel({}), index, list.children.length, false));
  const add = document.getElementById(`notify-llm-add-model-${index}`);
  if (add) add.disabled = list.children.length >= LLM_MAX_MODELS;
  refreshModelSelect();
  markDirty();
}

function addRelayRow() {
  const els = elements();
  if (busy || !view?.ready || !els.relays) return;
  const count = els.relays.children.length;
  if (count >= LLM_MAX_CATALOGS) return;
  const catalog = normalizeCatalog({});
  els.relays.append(relayRow(document, catalog, false, count, false));
  view.catalogs.push(catalog);
  view.providers.push(false);
  setText(els.relayCount, `${count + 1} / ${LLM_MAX_CATALOGS}`);
  if (els.addRow) els.addRow.disabled = count + 1 >= LLM_MAX_CATALOGS;
  markDirty();
}

function refreshModelSelect() {
  if (!view?.ready) return;
  const els = elements();
  if (!els.model) return;
  const chosen = els.model.value || view.model;
  renderModelSelect(document, els.model, readCatalogsFromDom(), chosen, busy);
}

function markRelayClear(index) {
  const row = document.getElementById(`notify-llm-relay-${index}`);
  if (!row) return;
  row.dataset.clear = 'true';
  const base = document.getElementById(`notify-llm-base-${index}`);
  const key = document.getElementById(`notify-llm-key-${index}`);
  if (base) base.value = '';
  if (key) key.value = '';
  const state = document.getElementById(`notify-llm-set-${index}`);
  setText(state, '待清除');
  const button = document.getElementById(`notify-llm-clear-${index}`);
  if (button) {
    button.textContent = '保存后清除';
    button.disabled = true;
  }
  markDirty();
}

function setBusy(next) {
  busy = next;
  const els = elements();
  if (els.saveConfig) els.saveConfig.disabled = next || !view?.ready;
  if (els.saveKeys) els.saveKeys.disabled = next || !view?.ready;
  setPersonaControls(next || !view?.ready);
}

function setPersonaControls(disabled) {
  const els = elements();
  for (const key of ['personaDefault', 'personaName', 'personaContent', 'personaSave',
    'personaCancel', 'personaNew', 'personaCopy', 'personaSaveDefault', 'personaReload']) {
    if (els[key]) els[key].disabled = disabled;
  }
  if (typeof document !== 'undefined' && typeof document.querySelectorAll === 'function') {
    for (const button of document.querySelectorAll('.notify-llm-persona-edit, .notify-llm-persona-default-action, .notify-llm-persona-delete')) {
      button.disabled = disabled;
    }
  }
}

async function reloadPanel() {
  if (typeof reload === 'function') await reload();
}

async function saveConfig() {
  if (busy || !view?.ready) return;
  const els = elements();
  hideError(els.configError);
  const patch = llmPatch({
    enabled: document.getElementById(IDS.enabled)?.checked === true,
    switches: {
      episodic: checkedSwitch('episodic'),
      members: checkedSwitch('members'),
      auto: checkedSwitch('auto'),
      direct: checkedSwitch('direct'),
      knowledge: checkedSwitch('knowledge'),
      stickers: checkedSwitch('stickers'),
    },
    model: els.model?.value || '',
    pins: parsePins(els.pins?.value),
    catalogs: readCatalogsFromDom(),
  });
  const problems = validateLlmPatch(patch);
  if (problems.length) {
    showError(els.configError, problems[0]);
    return;
  }
  busy = true;
  setBusy(true);
  setText(els.configResult, '正在保存群助手设置…');
  try {
    const result = await putJson('/api/notify', { config: { llm: patch }, expected_revision: view.revision });
    const saved = result?.data;
    if (!saved || !llmPatchMatches(patch, saved.config?.llm)) {
      setBusy(false);
      setText(els.configResult, '保存未确认生效（可能已被其他节点更新），正在重新读取…');
      showNotification('群助手设置未确认生效，已重新读取', 'warning');
      await reloadPanel();
      return;
    }
    view = llmView(saved);
    dirty = false;
    renderLlmInto(document, elements(), view, { busy: false, dirty: false });
    setText(els.configResult, '群助手设置已保存');
    showNotification('群助手设置已保存', 'success');
    setBusy(false);
    await reloadPanel();
  } catch (error) {
    setBusy(false);
    if (isConflict(error)) {
      setText(els.configResult, '设置已在其他节点更新，正在重新读取…');
      showNotification('群助手设置冲突，已重新读取', 'warning');
      await reloadPanel();
    } else {
      showError(els.configError, errorMessage(error));
    }
  }
}

async function saveRelays() {
  if (busy || !view?.ready) return;
  const els = elements();
  hideError(els.relayError);
  const inputs = readRelayInputs();
  const problems = [];
  inputs.forEach((row, index) => {
    const problem = baseUrlProblem(row.base_url);
    if (problem) problems.push(`中转 ${index + 1}：${problem}`);
    if (!row.clear && !row.set && row.base_url && !row.key) problems.push(`中转 ${index + 1}：新地址需要同时填写 API Key。`);
    if (!row.clear && !row.set && !row.base_url && row.key) problems.push(`中转 ${index + 1}：填写 API Key 前请先填写中转地址。`);
  });
  if (problems.length) {
    showError(els.relayError, problems[0]);
    return;
  }
  const expected = inputs.map(row => {
    if (row.clear) return false;
    if (row.set) return true;
    return Boolean(row.key && row.base_url);
  });
  const body = { providers: relayPayload(inputs.length, inputs) };
  if (Number.isSafeInteger(view.secretRevision)) body.expected_secret_revision = view.secretRevision;
  busy = true;
  setBusy(true);
  setText(els.keyResult, '正在保存中转 Key…');
  try {
    const result = await putJson('/api/notify/llm/providers', body);
    const data = result?.data;
    if (!data || !Array.isArray(data.providers)) throw new Error('服务器未返回中转状态。');
    const actual = [];
    for (const provider of data.providers) {
      if (Number.isInteger(provider?.index)) actual[provider.index] = provider.set === true;
    }
    const confirmed = inputs.every((_, index) => (actual[index] === true) === expected[index]);
    view.providers = Array.from({ length: inputs.length }, (_, index) => actual[index] === true);
    if (Number.isSafeInteger(data.secret_revision)) view.secretRevision = data.secret_revision;
    dirty = false;
    if (!confirmed) {
      setBusy(false);
      setText(els.keyResult, '中转 Key 未确认生效，正在重新读取…');
      showNotification('中转 Key 未确认生效，已重新读取', 'warning');
      await reloadPanel();
      return;
    }
    renderLlmInto(document, elements(), view, { busy: false, dirty: false });
    setText(els.keyResult, '中转 Key 已保存');
    showNotification('中转 Key 已保存', 'success');
    setBusy(false);
    await reloadPanel();
  } catch (error) {
    setBusy(false);
    if (isConflict(error)) {
      setText(els.keyResult, '中转 Key 已在其他节点更新，正在重新读取…');
      showNotification('中转 Key 冲突，已重新读取', 'warning');
      await reloadPanel();
    } else {
      showError(els.relayError, errorMessage(error));
    }
  }
}

async function deleteMemory(localId) {
  if (busy || !view?.ready) return;
  const els = elements();
  hideError(els.memoryError);
  if (localId === null || localId === undefined) {
    if (typeof window !== 'undefined' && typeof window.confirm === 'function'
      && !window.confirm('清空所有群的情景记忆？此操作不可撤销。')) return;
  }
  busy = true;
  setBusy(true);
  try {
    await deleteJson(memoryDeletePath(localId));
    showNotification(localId === null || localId === undefined ? '已清空情景记忆' : '已删除本群的情景记忆', 'success');
    setBusy(false);
    await reloadPanel();
  } catch (error) {
    setBusy(false);
    showError(els.memoryError, errorMessage(error));
  }
}

// ---------- 人格卡：交互 ----------

function personaDirtyNow() {
  return personaDirtyFrom(elements(), view?.personas);
}

function refreshPersonaDirty() {
  const els = elements();
  if (!els) return;
  setHidden(els.personaDirty, !personaDirtyNow());
  if (personaEditor.open) {
    setText(els.personaEditorTitle, personaEditor.id
      ? `正在编辑：${els.personaName?.value.trim() || '未命名'}`
      : '新建人格卡');
  }
}

function personaLocalError(message) {
  return { body: { data: { message } } };
}

function confirmPersonaDiscard() {
  if (!personaDirtyNow()) return true;
  if (typeof window !== 'undefined' && typeof window.confirm === 'function') {
    return window.confirm('人格卡还有未保存的改动，继续会丢失它们。');
  }
  return true;
}

function confirmPersona(message) {
  if (typeof window !== 'undefined' && typeof window.confirm === 'function') return window.confirm(message);
  return true;
}

function clearPersonaEditor() {
  personaEditor = { open: false, id: '' };
  const els = elements();
  if (els.personaName) els.personaName.value = '';
  if (els.personaContent) els.personaContent.value = '';
  setText(els.personaEditorTitle, '新建人格卡');
  setHidden(els.personaDirty, true);
}

function beginPersonaEdit(id, name, content) {
  personaEditor = { open: true, id };
  const els = elements();
  if (els.personaName) els.personaName.value = name;
  if (els.personaContent) els.personaContent.value = content;
  hideError(els.personaError);
  setText(els.personaResult, '');
  refreshPersonaDirty();
  els.personaName?.focus?.();
}

function editPersona(id) {
  if (busy || !view?.ready) return;
  const card = (view.personas?.cards || []).find(item => item.id === id);
  if (!card) return;
  if (!confirmPersonaDiscard()) return;
  beginPersonaEdit(card.id, card.name, card.content);
}

function openNewPersona() {
  if (busy || !view?.ready) return;
  if (!confirmPersonaDiscard()) return;
  beginPersonaEdit('', '', '');
}

function openCopyPersona() {
  if (busy || !view?.ready) return;
  if (!confirmPersonaDiscard()) return;
  const draft = personaCopyDraft(view.personas);
  beginPersonaEdit('', draft.name, draft.content);
}

function cancelPersonaEdit() {
  if (busy) return;
  if (!confirmPersonaDiscard()) return;
  clearPersonaEditor();
  const els = elements();
  hideError(els.personaError);
  setText(els.personaResult, '已取消编辑。');
}

async function runPersonaSave(cards, defaultId, successText) {
  if (busy || !view?.ready) return false;
  const els = elements();
  hideError(els.personaError);
  const problems = validatePersonaCards(cards, defaultId);
  if (problems.length) {
    showPersonaError(els, personaLocalError(problems[0]));
    return false;
  }
  busy = true;
  setBusy(true);
  setText(els.personaResult, '正在保存人格卡…');
  try {
    const saved = await submitPersonaTable(view.personas, cards, defaultId);
    // 直接采用服务端回读的真值：新卡的 id 由这里变成 c2 之类。
    view.personas = saved;
    personaDraftDefault = null;
    clearPersonaEditor();
    busy = false;
    setBusy(false);
    // 只重画人格卡，别顺手把旁边未保存的中转 / 置顶输入框冲掉。
    renderPersonaInto(document, elements(), view.personas, { busy: false, ready: true });
    setText(els.personaResult, successText);
    showNotification(successText, 'success');
    return true;
  } catch (error) {
    busy = false;
    setBusy(false);
    // 失败路径不改 view / revision：409 时 submitPersonaTable 原样抛出。
    showPersonaError(els, error);
    if (isConflict(error)) {
      // 服务端已有更新版本，按约定重新读取；编辑器里的草稿留在输入框里，不回填。
      await reloadPanel();
      setText(els.personaResult, '已重新读取人格卡，请确认后重试。');
      showPersonaError(els, error);
    }
    return false;
  }
}

async function savePersonaEditor() {
  if (busy || !view?.ready) return;
  const els = elements();
  const name = els.personaName?.value.trim() || '';
  const content = els.personaContent?.value ?? '';
  const cards = (view.personas?.cards || []).map(card => ({ ...card }));
  let successText = '人格卡已新建';
  if (personaEditor.id) {
    const index = cards.findIndex(card => card.id === personaEditor.id);
    if (index === -1) {
      showPersonaError(els, personaLocalError('这张人格卡已被删除，请重新读取。'));
      return;
    }
    cards[index] = { ...cards[index], name, content };
    successText = '人格卡已保存';
  } else {
    if (cards.length >= LLM_MAX_PERSONAS) {
      showPersonaError(els, personaLocalError(`人格卡最多 ${LLM_MAX_PERSONAS} 张。`));
      return;
    }
    cards.push({ id: '', name, content, updated_at: 0 });
  }
  await runPersonaSave(cards, els.personaDefault?.value || '', successText);
}

async function saveDefaultPersona() {
  if (busy || !view?.ready) return;
  if (!confirmPersonaDiscard()) return;
  const els = elements();
  const cards = (view.personas?.cards || []).map(card => ({ ...card }));
  await runPersonaSave(cards, els.personaDefault?.value || '', '默认人格卡已保存');
}

async function setDefaultPersona(id) {
  if (busy || !view?.ready) return;
  if (!confirmPersonaDiscard()) return;
  const cards = (view.personas?.cards || []).map(card => ({ ...card }));
  await runPersonaSave(cards, id, '默认人格卡已切换');
}

async function deletePersona(id) {
  if (busy || !view?.ready) return;
  const card = (view.personas?.cards || []).find(item => item.id === id);
  if (!card) return;
  if (!confirmPersonaDiscard()) return;
  if (!confirmPersona(`删除人格卡「${card.name || '未命名'}」？`)) return;
  const els = elements();
  const selected = els.personaDefault?.value || '';
  const next = personaTableAfterDelete(view.personas, id, selected);
  await runPersonaSave(next.cards, next.default_id, '人格卡已删除');
}

async function reloadPersonas() {
  if (busy) return;
  if (!confirmPersonaDiscard()) return;
  clearPersonaEditor();
  personaDraftDefault = null;
  const els = elements();
  setText(els.personaResult, '正在重新读取人格卡…');
  await reloadPanel();
  setText(els.personaResult, '已重新读取人格卡。');
}

function wire() {
  const els = elements();
  if (!els.panel) return;
  els.enabled?.addEventListener('change', markDirty);
  els.panel.addEventListener('input', event => {
    if (event.target?.closest?.('.notify-llm-relay')) markDirty();
  });
  els.panel.addEventListener('change', event => {
    if (event.target?.closest?.('.notify-llm-relay')) markDirty();
  });
  els.pins?.addEventListener('input', () => {
    updatePinsCount(elements());
    markDirty();
  });
  els.model?.addEventListener('change', markDirty);
  els.saveConfig?.addEventListener('click', saveConfig);
  els.saveKeys?.addEventListener('click', saveRelays);
  els.addRow?.addEventListener('click', addRelayRow);
  els.memoryClear?.addEventListener('click', () => deleteMemory(null));
  els.personaDefault?.addEventListener('change', () => {
    personaDraftDefault = els.personaDefault.value || '';
    refreshPersonaDirty();
  });
  els.personaName?.addEventListener('input', () => {
    personaEditor.open = true;
    refreshPersonaDirty();
  });
  els.personaContent?.addEventListener('input', () => {
    personaEditor.open = true;
    refreshPersonaDirty();
  });
  els.personaSave?.addEventListener('click', savePersonaEditor);
  els.personaCancel?.addEventListener('click', cancelPersonaEdit);
  els.personaNew?.addEventListener('click', openNewPersona);
  els.personaCopy?.addEventListener('click', openCopyPersona);
  els.personaSaveDefault?.addEventListener('click', saveDefaultPersona);
  els.personaReload?.addEventListener('click', reloadPersonas);
}

export function initNotifyLlm(onReload) {
  if (initialized) return;
  const panel = document.getElementById(IDS.panel);
  if (!panel) return;
  initialized = true;
  reload = typeof onReload === 'function' ? onReload : null;
  wire();
  if (pendingData) {
    const data = pendingData;
    pendingData = null;
    notifyLlmUpdate(data);
  } else {
    renderLlmInto(document, elements(), view, { busy: false, dirty });
  }
}

// 由 notify.js 在每次 GET /api/notify 成功后调用（它已经拿到整份 view）。
export function notifyLlmUpdate(data) {
  if (!document.getElementById(IDS.panel)) return;
  if (!initialized) {
    pendingData = data;
    return;
  }
  view = llmView(data);
  dirty = false;
  renderLlmInto(document, elements(), view, { busy, dirty: false });
  const marker = document.getElementById(IDS.configDirty);
  if (marker) marker.hidden = true;
}
