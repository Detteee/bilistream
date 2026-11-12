import { sharedRead, sharedWrite, sharedBinding, sameSharedBinding, sharedOutcomeUnknown } from './notify-shared.js';
import { formatUtc8 } from './notify-state.js';

const AVAILABILITY = {
  not_recorded: '当前保存节点没有保留这次输入副本，可能由其他节点执行，或当时未记录。',
  expired: '临时输入副本已超过 24 小时保留期限。',
  discarded: '已丢弃临时输入副本，正式学习内容与来源证据保留。',
  source_revoked: '来源或授权已变化，临时输入副本不可读取。',
  wrong_execution_node: '临时输入副本属于其他执行节点，当前节点无法读取。',
};
const STAGES = {
  suffix_omitted: '整理窗口预算省略', ineligible: '不参与提取', generation_revoked: '来源代次无效',
  preparation_limited: '初选数量或字符预算省略', fit_omitted: '最终请求字符预算省略', selected: '已进入提取请求',
};
const OUTCOMES = { extracting: '提取中', succeeded: '提取完成', zero: '本次无新增提案', error: '提取未完成' };
const COUNTS = [
  ['received', '收到'], ['retained', '保留'], ['suffix', '整理窗口'], ['eligible', '合格'],
  ['prepared', '初选'], ['selected', '最终选中'], ['request_chars', '请求字符'],
  ['raw_proposals', '原提案'], ['accepted_proposals', '通过校验提案'], ['filtered_proposals', '过滤提案'],
];
const USAGE_KEYS = ['received', 'retained', 'processed', 'lost', 'model_attempts', 'search_requests', 'page_requests', 'cache_hits'];
const RESULT_KEYS = ['total', 'applied', 'unchanged', 'conflict', 'rejected'];
const validId = value => typeof value === 'string' && /^[A-Za-z0-9_-]{1,128}$/.test(value);
const count = value => Number.isSafeInteger(value) && value >= 0 ? value : null;
const nodeName = value => typeof value === 'string' && value.length <= 128 && !/[\u0000-\u0020\u007f]/.test(value) ? value : '';

function snapshotContext(id, context) {
  if (!context || context.usage_batch_id !== id || !validId(id)) return null;
  const usage = {};
  if (context.usage && typeof context.usage === 'object') {
    for (const key of USAGE_KEYS) {
      const value = count(context.usage[key]);
      if (value !== null) usage[key] = value;
    }
  }
  let results = null;
  if (context.results && typeof context.results === 'object') {
    results = {};
    for (const key of RESULT_KEYS) {
      const value = count(context.results[key]);
      if (value !== null) results[key] = value;
    }
    if (!Object.keys(results).length) results = null;
  }
  return {
    usage_batch_id: id,
    finished_at: count(context.finished_at),
    usage_complete: context.usage_complete === true ? true : context.usage_complete === false ? false : null,
    usage,
    results,
  };
}

function outcomeText(data, context) {
  if (data.outcome === 'extracting' && context && context.finished_at !== null && context.usage_complete === true) {
    return '批次已完成，但诊断记录不完整';
  }
  return OUTCOMES[data.outcome] || '结果待核对';
}

export function createLearningDebug({ doc = document, read = sharedRead, write = sharedWrite,
  getView = () => null, canWrite = () => false, confirm = text => window.confirm(text),
  now = () => Math.floor(Date.now() / 1000), schedule = (work, delay) => setTimeout(work, delay),
  cancel = timer => clearTimeout(timer) } = {}) {
  const entries = new Map();
  const mounts = new Map();
  let expiryTimer = null;
  let wasWritable = canWrite();
  const make = (tag, text, className) => {
    const node = doc.createElement(tag);
    if (text != null) node.textContent = text;
    if (className) node.className = className;
    return node;
  };
  const bound = entry => sameSharedBinding(entry.binding, getView());
  const available = entry => entry.data?.availability === 'available' && entry.data.expires_at > now();
  const opened = entry => [...entry.surfaces].some(surface => surface.details.open);
  const dataOf = response => {
    if (response?.success !== true || !response.data || typeof response.data !== 'object') throw new Error('临时输入响应不完整，请重新读取。');
    return response.data;
  };

  function expire(entry) {
    if (entry.data?.availability === 'available' && entry.data.expires_at <= now()) {
      entry.version++;
      entry.loading = false;
      entry.data = { id: entry.id, availability: 'expired' };
      entry.pending = null;
      entry.message = '';
    }
  }

  function armExpiry() {
    if (expiryTimer !== null) cancel(expiryTimer);
    expiryTimer = null;
    const expiry = Math.min(...[...entries.values()].filter(entry => available(entry)).map(entry => entry.data.expires_at));
    if (!Number.isFinite(expiry)) return;
    expiryTimer = schedule(() => { expiryTimer = null; availabilityChanged(); }, Math.max(1, (expiry - now()) * 1000));
    expiryTimer?.unref?.();
  }

  function paint(entry) {
    expire(entry);
    const current = bound(entry);
    const show = current && available(entry);
    const data = show ? entry.data : null;
    for (const surface of entry.surfaces) {
      surface.status.textContent = !current ? '保存节点已变化，请重新读取学习记录后查看当前节点的临时副本。'
        : entry.loading ? '正在读取临时输入…'
          : entry.message || (entry.data ? AVAILABILITY[entry.data.availability] || (show ? '' : '临时输入状态未知，请重新读取。') : '展开后按需读取；最多保留 24 小时。');
      if (current && !show && entry.data?.server_node) surface.status.textContent += ` 当前节点：${entry.data.server_node}。`;
      surface.details.setAttribute('aria-busy', String(entry.loading || entry.saving));
      surface.reread.disabled = !current || entry.loading || entry.saving;
      surface.reread.hidden = !surface.details.open;
      surface.reread.textContent = entry.pending ? '核对丢弃结果' : '重新读取';
      surface.discard.hidden = !show;
      surface.discard.disabled = !show || entry.loading || entry.saving || Boolean(entry.pending) || !canWrite()
        || data.execution_node !== entry.binding.writer || data.server_node && data.execution_node !== data.server_node;
      const signature = JSON.stringify([data, surface.context]);
      if (surface.signature === signature) continue;
      surface.signature = signature;
      surface.content.replaceChildren();
      if (!data) continue;
      const metadata = make('p', `执行节点 ${data.execution_node} · ${outcomeText(data, surface.context)} · ${formatUtc8(data.expires_at)} 到期`, 'settings-help-text');
      const facts = make('dl', null, 'notify-content-facts');
      for (const [key, label] of COUNTS) facts.append(make('dt', label), make('dd', count(data.counts?.[key]) ?? '未知'));
      if (surface.context) facts.append(make('dt', '处理'), make('dd', count(surface.context.usage.processed) ?? '未知'));
      const rows = make('ol', null, 'disclosure-timeline');
      for (const row of data.rows.slice(0, 40)) {
        const item = make('li', null, 'disclosure-source-card');
        item.append(make('strong', [row.label, row.speaker].filter(Boolean).join(' · ')),
          make('p', `${formatUtc8(row.at)} · ${row.selected ? '已进入提取请求' : STAGES[row.stage] || '未记录省略原因'}`, 'settings-help-text'),
          make('blockquote', row.text));
        if (row.selected && typeof row.model_text === 'string' && row.model_text !== row.text) {
          item.append(make('strong', '实际入模原文'), make('blockquote', row.model_text));
        }
        rows.append(item);
      }
      surface.content.append(metadata, make('p', '只包含本轮保留的弹幕窗口，更早的弹幕未保留。字数不等于 Token；查看或标为已看不会丢弃副本。', 'settings-help-text'), facts);
      if (data.capture_limited || data.rows.length > 40) surface.content.append(make('p', `调试副本不完整：至少省略 ${count(data.omitted_rows) ?? '未知数量的'} 行，未保留的原话无法在此恢复。`, 'settings-help-text'));
      surface.content.append(rows.children.length ? rows : make('p', '这份副本没有可展示的弹幕行。', 'settings-help-text'));
    }
  }

  function availabilityChanged() {
    const writable = canWrite();
    const permissionChanged = wasWritable && !writable;
    wasWritable = writable;
    for (const entry of entries.values()) {
      if (!bound(entry) || permissionChanged) {
        entry.version++;
        entry.loading = false;
        entry.data = null;
        if (permissionChanged) entry.message = '保存权限已变化，请重新读取临时输入。';
      }
      paint(entry);
    }
    armExpiry();
  }

  function receive(entry, value) {
    if (value.id !== entry.id || typeof value.availability !== 'string') throw new Error('临时输入标识不一致，请重新读取。');
    if (value.availability === 'available' && (value.execution_node !== entry.binding.writer
      || nodeName(value.server_node) && value.execution_node !== value.server_node)) {
      entry.data = { id: entry.id, availability: 'wrong_execution_node' };
      return;
    }
    if (value.availability === 'available') {
      if (!nodeName(value.execution_node) || !Number.isSafeInteger(value.revision) || value.revision < 1
        || count(value.expires_at) === null || !Array.isArray(value.rows)
        || value.rows.some(row => !row || typeof row.text !== 'string')) throw new Error('临时输入响应不完整，请重新读取。');
      entry.data = { id: entry.id, availability: 'available', execution_node: value.execution_node,
        server_node: nodeName(value.server_node), revision: value.revision, expires_at: value.expires_at,
        outcome: value.outcome, counts: value.counts, capture_limited: value.capture_limited === true || value.rows.length > 40,
        omitted_rows: value.omitted_rows, rows: value.rows.slice(0, 40).map(row => ({ label: String(row.label || ''),
          speaker: String(row.speaker || ''), at: count(row.at), text: row.text,
          model_text: typeof row.model_text === 'string' ? row.model_text : null,
          stage: row.stage, selected: row.selected === true })) };
      if (entry.pending) entry.message = '副本目前仍可读取，原丢弃结果尚待核对；不会再次提交。';
    } else {
      entry.data = { id: entry.id, availability: Object.hasOwn(AVAILABILITY, value.availability) ? value.availability : 'unknown', server_node: nodeName(value.server_node) };
      entry.pending = null;
    }
    expire(entry);
  }

  async function load(entry) {
    if (!bound(entry) || entry.loading || entry.saving) return;
    const version = ++entry.version;
    entry.loading = true;
    entry.data = null;
    entry.message = '';
    paint(entry);
    try {
      const data = dataOf(await read('learning_debug', { id: entry.id }, entry.binding));
      if (version !== entry.version || !bound(entry) || !opened(entry)) return;
      if (!sameSharedBinding(entry.binding, data)) throw new Error('保存节点回读不一致，请重新读取学习记录。');
      receive(entry, data);
    } catch (error) {
      if (version === entry.version && bound(entry)) { entry.data = null; entry.message = error.message || '临时输入读取失败，请重试。'; }
    } finally {
      if (version === entry.version) { entry.loading = false; paint(entry); armExpiry(); }
    }
  }

  async function discard(entry) {
    expire(entry);
    const data = entry.data;
    if (!bound(entry) || !available(entry) || entry.loading || entry.saving || entry.pending || !canWrite()
      || data.execution_node !== entry.binding.writer || data.server_node && data.execution_node !== data.server_node) return;
    if (!confirm('排查完成并丢弃这份临时弹幕输入？只删除调试副本，学习内容、正式来源和待核条目保留。')) return;
    const version = ++entry.version;
    entry.pending = { id: entry.id, execution_node: data.execution_node, revision: data.revision };
    entry.saving = true;
    entry.data = null;
    entry.message = '正在丢弃临时输入…';
    paint(entry);
    try {
      const result = dataOf(await write('learning_debug_discard', entry.pending, entry.binding));
      if (version !== entry.version || !bound(entry)) return;
      if (!sameSharedBinding(entry.binding, result) || result.id !== entry.id || result.availability !== 'discarded') throw new Error('丢弃回读未确认，请核对原副本状态。');
      entry.pending = null;
      entry.data = { id: entry.id, availability: 'discarded' };
      entry.message = '';
    } catch (error) {
      if (version !== entry.version) return;
      if (!sharedOutcomeUnknown(error)) entry.pending = null;
      entry.message = entry.pending ? '丢弃结果待核对。请读取原节点的副本状态，不会自动重试。' : error.message || '丢弃未完成，请重新读取。';
    } finally {
      entry.saving = false;
      if (version === entry.version) { paint(entry); armExpiry(); }
    }
  }

  function detach(slot) {
    const surface = mounts.get(slot);
    if (!surface) return;
    mounts.delete(slot);
    surface.entry.surfaces.delete(surface);
    if (!opened(surface.entry)) {
      surface.entry.version++;
      surface.entry.loading = false;
      surface.entry.data = null;
    }
    surface.content.replaceChildren();
    if (!surface.entry.surfaces.size && !surface.entry.pending && !surface.entry.saving) entries.delete(surface.entry.key);
  }

  function disclosure(id, expected, slot, context) {
    const binding = sharedBinding(expected);
    if (!validId(id) || !binding) { detach(slot); return null; }
    const key = `${binding.writer}:${binding.namespace}:${id}`;
    const snapshot = snapshotContext(id, context);
    const existing = mounts.get(slot);
    if (existing?.entry.key === key) {
      existing.context = snapshot;
      paint(existing.entry);
      return existing.details;
    }
    detach(slot);
    let entry = entries.get(key);
    if (!entry) {
      if (entries.size >= 64) {
        const oldest = [...entries].find(([, item]) => !item.pending && !item.saving && !item.surfaces.size);
        if (!oldest) return null;
        entries.delete(oldest[0]);
      }
      entry = { key, id, binding, data: null, pending: null, loading: false, saving: false, message: '', version: 0, surfaces: new Set() };
      entries.set(key, entry);
    }
    const details = make('details', null, 'disclosure-panel disclosure-panel--detail');
    details.dataset.learningDebug = id;
    details.dataset.learningSection = 'debug';
    const summary = make('summary', '本次弹幕输入 · 临时调试');
    const status = make('p', null, 'settings-help-text');
    status.setAttribute('role', 'status');
    const content = make('div');
    const reread = make('button', '重新读取', 'btn-ghost compact-btn');
    reread.type = 'button'; reread.id = `learning-debug-read-${encodeURIComponent(slot)}`;
    const remove = make('button', '排查完成并丢弃', 'btn-ghost compact-btn');
    remove.type = 'button'; remove.id = `learning-debug-discard-${encodeURIComponent(slot)}`;
    const surface = { entry, details, status, content, reread, discard: remove, signature: null, context: snapshot };
    details.append(summary, status, content, reread, remove);
    details.addEventListener('toggle', () => {
      if (details.open) return load(entry);
      if (!opened(entry)) { entry.version++; entry.loading = false; entry.data = null; }
      paint(entry); armExpiry();
    });
    reread.addEventListener('click', () => load(entry));
    remove.addEventListener('click', () => discard(entry));
    entry.surfaces.add(surface);
    mounts.set(slot, surface);
    paint(entry);
    return details;
  }

  function invalidate() {
    for (const entry of entries.values()) { entry.version++; entry.loading = false; entry.data = null; entry.message = ''; paint(entry); }
    armExpiry();
  }

  async function refreshOpened() {
    for (const entry of entries.values()) if (opened(entry)) await load(entry);
  }

  function retainSlots(slots) {
    for (const slot of mounts.keys()) if (!slots.has(slot)) detach(slot);
    armExpiry();
  }

  doc.addEventListener?.('visibilitychange', availabilityChanged);
  return { mount: (id, binding, slot = 'detail', context) => disclosure(id, binding, slot, context),
    disclosure, availabilityChanged, invalidate, refreshOpened, detach, retainSlots };
}
