import { intOr } from './notify-llm-value.js';
import { botProfileWriteError } from './notify-state.js';
import { sharedEdit } from './notify-shared-binding.js';

export const LLM_SEARCH_PATH = '/api/notify/llm/search';
export const LLM_SEARCH_TEST_PATH = '/api/notify/llm/search/test';
export const LLM_SEARCH_MAX_USES = 3;
export const LLM_SEARCH_MIN_USES = 1;
export const LLM_SEARCH_DEFAULT_USES = 2;

// 值必须和 src/notify/config.rs 的 SearchKind serde 表示一致（无 Off）。
export const LLM_SEARCH_KINDS = ['bing', 'duckduckgo', 'tavily', 'brave', 'bocha', 'exa', 'serper'];
export const LLM_SEARCH_KIND_LABELS = {
  bing: 'Bing',
  duckduckgo: 'DuckDuckGo',
  tavily: 'Tavily',
  brave: 'Brave',
  bocha: '博查',
  exa: 'Exa',
  serper: 'Serper',
};
export const LLM_SEARCH_FREE_KINDS = Object.freeze(['bing', 'duckduckgo']);
export const LLM_SEARCH_PRIORITY_HELP = '列表顺序是优先级。优先使用选中的就绪源；未就绪时从首个就绪源开始。仅当网络失败或服务端 5xx 时向下换源，空结果或 4xx 不切换。不会合并多个源的结果。';
export const LLM_SEARCH_AGGREGATE_HELP = '优先使用选中的就绪源，再按列表顺序选另一家，最多两源并行，共用 8 秒时限。合并去重并保留来源，一家失败仍可用另一家的结果。优先源未就绪时从首个就绪源开始，剩余次数不足时只查优先源。';
export const LLM_SEARCH_ROLE_PRIOR_TITLE = '本次不回绕';
export const LLM_SEARCH_ROLE_STANDBY_TITLE = '当前源不可达时按优先级换到此源';
export const LLM_MAX_SEARCH_PROVIDERS = 8;

export const NEW_SEARCH_PROVIDER_ID = '__new_search__';


export function searchKindNeedsKey(kind) {
  return !LLM_SEARCH_FREE_KINDS.includes(String(kind ?? ''));
}

export function normalizeSearchKind(value) {
  const raw = String(value ?? '').trim().toLowerCase();
  return LLM_SEARCH_KINDS.includes(raw) ? raw : 'bing';
}

export function normalizeSearchProvider(provider = {}) {
  const raw = provider && typeof provider === 'object' ? provider : {};
  return {
    id: String(raw.id ?? ''),
    name: String(raw.name ?? ''),
    kind: normalizeSearchKind(raw.kind),
    base_url: String(raw.base_url ?? ''),
    enabled: raw.enabled !== false,
    key_set: raw.key_set === true,
  };
}

export function searchProviderKey(provider) {
  const raw = provider && typeof provider === 'object' ? provider : {};
  return String(raw.id || NEW_SEARCH_PROVIDER_ID);
}

export function searchProviderLabel(provider) {
  const p = normalizeSearchProvider(provider);
  return p.name.trim() || LLM_SEARCH_KIND_LABELS[p.kind] || p.kind || '未命名搜索源';
}

export function cloneSearchProvider(provider) {
  return { ...normalizeSearchProvider(provider) };
}

export function searchProviderReady(provider) {
  const p = normalizeSearchProvider(provider);
  if (!p.enabled) return false;
  if (searchKindNeedsKey(p.kind) && !p.key_set) return false;
  return true;
}

export function normalizeSearchMode(mode) {
  return mode === 'aggregate' ? 'aggregate' : 'priority';
}

export function searchModeHelp(mode) {
  return normalizeSearchMode(mode) === 'aggregate' ? LLM_SEARCH_AGGREGATE_HELP : LLM_SEARCH_PRIORITY_HELP;
}

/// Runtime primary: selected ready row, else the first ready row.
export function searchActiveIndex(providers, activeId) {
  const list = Array.isArray(providers) ? providers : [];
  const want = String(activeId ?? '');
  if (want) {
    const idx = list.findIndex(p => searchProviderKey(p) === want && searchProviderReady(p));
    if (idx >= 0) return idx;
  }
  return list.findIndex(searchProviderReady);
}

/// Configured slots only; the runtime further limits these by the turn's remaining allowance.
export function searchProviderPlan(providers, activeId, mode, maxUses) {
  const list = Array.isArray(providers) ? providers : [];
  const activeIndex = searchActiveIndex(list, activeId);
  const selected = activeIndex < 0 ? [] : [activeIndex];
  if (normalizeSearchMode(mode) === 'aggregate' && selected.length && searchUses(maxUses, LLM_SEARCH_DEFAULT_USES) > 1) {
    const other = list.findIndex((p, index) => index !== activeIndex && searchProviderReady(p));
    if (other >= 0) selected.push(other);
  }
  return { mode: normalizeSearchMode(mode), activeIndex, selected };
}

export function searchProviderRole(provider, index, plan) {
  const p = normalizeSearchProvider(provider);
  const ready = searchProviderReady(p);
  const { activeIndex } = plan;
  if (p.enabled === false) {
    return { text: '未启用', role: 'off', title: '' };
  }
  if (ready && plan.mode === 'aggregate') {
    if (plan.selected.includes(index)) {
      return { text: index === activeIndex ? '聚合主源' : '参与聚合', role: 'aggregate', title: '按当前次数设置参与查询，实际还受本轮剩余次数限制' };
    }
    return { text: '候选', role: 'candidate', title: '当前设置最多选择两个就绪源，不追加第三家' };
  }
  if (ready && index === activeIndex) {
    return { text: '当前', role: 'active', title: '' };
  }
  if (ready && activeIndex >= 0 && index > activeIndex) {
    return { text: '备用', role: 'standby', title: LLM_SEARCH_ROLE_STANDBY_TITLE };
  }
  if (ready && activeIndex >= 0 && index < activeIndex) {
    return { text: '前序', role: 'prior', title: LLM_SEARCH_ROLE_PRIOR_TITLE };
  }
  if (searchKindNeedsKey(p.kind) && !p.key_set) {
    return { text: '缺密钥', role: 'no-key', title: '' };
  }
  return { text: '未就绪', role: 'not-ready', title: '' };
}

/// Id-stable reorder of draft providers[] (swap with neighbour). Returns new array or null if no-op.
export function moveSearchProviderInList(providers, key, delta) {
  const list = Array.isArray(providers) ? providers.map(cloneSearchProvider) : [];
  const idx = list.findIndex(p => searchProviderKey(p) === key);
  if (idx < 0) return null;
  const next = idx + Number(delta || 0);
  if (!Number.isInteger(next) || next < 0 || next >= list.length || next === idx) return null;
  const row = list[idx];
  list[idx] = list[next];
  list[next] = row;
  return list;
}

export function normalizeSearch(raw) {
  const source = raw && typeof raw === 'object' ? raw : {};
  const uses = intOr(source.max_uses, LLM_SEARCH_DEFAULT_USES);
  const providers = Array.isArray(source.providers) ? source.providers.slice(0, LLM_MAX_SEARCH_PROVIDERS).map(normalizeSearchProvider) : [];
  let activeId = String(source.active_id ?? '');
  if (activeId && !providers.some(p => p.id === activeId)) activeId = '';
  if (!activeId && providers.length) activeId = providers[0].id || '';
  return {
    enabled: source.enabled === true,
    mode: normalizeSearchMode(source.mode),
    active_id: activeId,
    max_uses: clampSearchUses(uses),
    providers,
  };
}

function clampSearchUses(uses) {
  return Math.min(LLM_SEARCH_MAX_USES, Math.max(LLM_SEARCH_MIN_USES, uses));
}

// 数字输入框清空时 Number('') 是 0，不能当成用户想填 1。
function searchUses(value, fallback) {
  const raw = typeof value === 'string' && value.trim() === '' ? NaN : Number(value);
  return clampSearchUses(Number.isInteger(raw) ? raw : fallback);
}


// ---------- 纯函数：联网搜索（多源） ----------

export function searchProviderPayload(provider, key = undefined) {
  const p = normalizeSearchProvider(provider);
  const payload = {
    id: p.id,
    name: p.name.trim() || LLM_SEARCH_KIND_LABELS[p.kind] || p.kind,
    kind: p.kind,
    base_url: p.base_url.trim(),
    enabled: p.enabled === true,
  };
  if (key === null) payload.api_key = '';
  else if (key !== undefined) {
    const apiKey = String(key ?? '').trim();
    if (apiKey) payload.api_key = apiKey;
  }
  return payload;
}

export function searchProvidersPayload(providers, keys = {}) {
  const list = Array.isArray(providers) ? providers : [];
  const lookup = keys instanceof Map ? null : (keys && typeof keys === 'object' ? keys : {});
  return list.map(provider => {
    const keyName = searchProviderKey(provider);
    let key;
    if (keys instanceof Map) key = keys.has(keyName) ? keys.get(keyName) : undefined;
    else if (lookup && Object.prototype.hasOwnProperty.call(lookup, keyName)) key = lookup[keyName];
    else key = undefined;
    return searchProviderPayload(provider, key);
  });
}

// 表单 → PUT /api/notify/llm/search。providers[].api_key 三态：缺省保留 / "" 清空 / 有值替换。
export function searchPatch(view, form = {}) {
  const saved = normalizeSearch(view?.search);
  const providers = Array.isArray(form.providers) ? form.providers : saved.providers;
  const keys = form.keys instanceof Map || (form.keys && typeof form.keys === 'object')
    ? form.keys
    : {};
  const patch = {
    expected_revision: intOr(view?.revision, 0),
    enabled: form.enabled === true,
    mode: normalizeSearchMode(form.mode ?? saved.mode),
    active_id: String(form.activeId ?? form.active_id ?? saved.active_id ?? ''),
    max_uses: searchUses(form.maxUses ?? form.max_uses, saved.max_uses),
    providers: searchProvidersPayload(providers, keys),
  };
  if (Number.isSafeInteger(view?.secretRevision)) patch.expected_secret_revision = view.secretRevision;
  return patch;
}

function searchProvidersEqual(a, b) {
  const shape = list => JSON.stringify((list || []).map(p => {
    const n = normalizeSearchProvider(p);
    return { id: n.id, name: n.name, kind: n.kind, base_url: n.base_url, enabled: n.enabled };
  }));
  return shape(a) === shape(b);
}

function searchKeysDirty(keys) {
  if (keys instanceof Map) return keys.size > 0;
  if (keys && typeof keys === 'object') return Object.keys(keys).length > 0;
  return false;
}

export function searchDirty(saved, form = {}) {
  const base = normalizeSearch(saved);
  const providers = Array.isArray(form.providers) ? form.providers.map(normalizeSearchProvider) : base.providers;
  const activeId = String(form.activeId ?? form.active_id ?? base.active_id ?? '');
  return (form.enabled === true) !== base.enabled
    || normalizeSearchMode(form.mode ?? base.mode) !== base.mode
    || activeId !== base.active_id
    || searchUses(form.maxUses ?? form.max_uses, base.max_uses) !== base.max_uses
    || !searchProvidersEqual(providers, base.providers)
    || searchKeysDirty(form.keys);
}

export function searchFromResponse(result) {
  const root = result && typeof result === 'object' ? result : null;
  const payload = root && root.data && typeof root.data === 'object' && !Array.isArray(root.data)
    ? root.data
    : root;
  if (!payload || !payload.search || typeof payload.search !== 'object') return null;
  return {
    search: normalizeSearch(payload.search),
    ...((sharedEdit(root) ?? sharedEdit(payload)) ? { sharedEdit: sharedEdit(root) ?? sharedEdit(payload) } : {}),
    revision: intOr(payload.revision, null),
    secretRevision: intOr(payload.secret_revision, null),
  };
}

export function searchErrorMessage(error) {
  const profile = botProfileWriteError(error);
  if (profile) return profile;
  const data = error?.body?.data || {};
  if (error?.status === 409 || data.code === 'revision_conflict') {
    return '设置已被其他窗口改动，请重试';
  }
  const message = error?.body?.message || data.message || error?.message || '保存失败，请稍后重试。';
  if (data.code === 'invalid_field' && data.field) return `${message}（${data.field}）`;
  return message;
}

