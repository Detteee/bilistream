// analytics.js — the 统计 view (webui-design.md W1–W14). Lazy chunk: main.js
// loads it with import('./analytics.js') when 统计 is opened.
//
// Imports only uPlot and its own pure helpers. App modules that hold state
// (api.js auth, state.js) arrive through `deps`, so esbuild keeps the admin
// page at exactly two files (build.mjs enforces this).
// DOM: createElement/textContent only; dynamic sizes through CSSOM (CSP).

/*! uPlot v1.6.32 (μPlot) | Copyright (c) 2025, Leon Sorokin | MIT License | https://github.com/leeoniya/uPlot */
// uPlot's own header is a plain /** */ comment that esbuild drops, so the
// notice above (a legal comment) keeps the MIT attribution in the bundle.
import uPlot from 'uplot';
import {
  DASH, orDash, formatCount, formatHours, formatPercent, formatAbsolute, formatRelative, formatRange,
  formatDelta, precisionLine, bucketFor, presetRange, retentionTierRows, coverageLine, stripCells, sparkPath,
  ringArcs, biliStateLabel, rangeAudience, watchedSourceLabel, formatSessionDuration,
  customRange, missingNodeText, streamHeat, spectrumColor, broadcastGroups, platformKey, platformName, reasonRows,
  formatMonthDay, formatClockShort, localHourOffset,
  mergeRetention, isolatedPointIndices, cleanNotice, broadcastShape, interruptionMarks,
  channelShareKey, channelRankKey, areaShareKey, rankRows, rankTotal, treemapTiles, ringSlices, areaLabel, areaLabelTip, bandRange, plotX,
  channelAvatar, channelIdIndex, letterMark, photoIndex, youtubeChannelIds,
  stripStateLabel, stripCellName, stripScrollLabel, stripChannelSummary, hoursFigureSummary, calendarFigureSummary, rangeKey,
} from './analytics-format.js';
import { STRIP_CELLS, aggregateCells, stripCellTitle, stripRuns, stripUptime, summaryText, toggleLabel } from './analytics-strip.js';
import { createHistoryClient, historyStateNotice, localHistoryScope, recorderNotes } from './analytics-history.js';
import {
  EVENT_PAGE, EVENTS_ALL_LOADED, EVENTS_WINDOW_EMPTY, eventFilter, eventParams as eventsParams,
  eventWindow, levelOf, mergeFeed, pageState, takeMore, withinWindow,
} from './analytics-events.js';
import { SHARE_MAX, mergeSharesByName, shareBuckets } from './analytics-share.js';
import { createUsagePanel } from './analytics-usage.js';
import { calendarDate, calendarRangeLabel, rangeInputValues, calendarNavigation, bindCalendarKeys } from './analytics-calendar.js';

const SVG_NS = 'http://www.w3.org/2000/svg';
const DAY = 86400;
const PLATFORM_ORDER = ['YT', 'TW', 'NC'];
const platformOrder = code => {
  const at = PLATFORM_ORDER.indexOf(code);
  return at < 0 ? PLATFORM_ORDER.length : at;
};
const AUDIENCE_HINT = '数据来自 B 站非公开接口，可能缺失。在线人数有上限，仅供参考。';
const NOT_SUPPORTED = '当前后端版本不支持统计，请升级 bilistream。';
const CLEAN_CONFIRM = '将清理集群内所有节点的历史（统计、场次和事件），且无法撤销。确定清理吗？';
// A round that finishes faster than this shows no loading line at all (R1).
const PENDING_CUE_MS = 400;

let deps = null;
let root = null;
let mounted = false;
let generation = 0;
let autoTimer = 0;
let liveTimer = 0;
let liveInFlight = false;
let hoverPause = false;
let themeObserver = null;
let historyClient = null;
let refreshController = null;
let detailController = null;
let sessionPageController = null;
let detailState = null;
let eventsController = null;
let usagePanel = null;
let analyticsSection = 'relay';
const charts = new Map();
// The figure element of each chart panel, so a repaint that only changes the
// samples reuses the mounted instance instead of rebuilding the panel (R3).
const figures = new Map();
// Each payload in `view` remembers the range it was fetched for; a paint reads
// it back only when the key still matches (R5, see renderAudience).
const view = { status: null, sessions: [], sessionsKey: null, summary: null, summaryKey: null, stats: null, statsKey: null, range: null, eventFilter: 'all', eventWindow: 'recent', events: null, stripOpen: false };
let calendarSelection = {};
const rangeReturns = [];
// Payload signatures of the last paint, per panel: a revalidation that returns
// exactly what is already on screen repaints nothing (R3), while a new range
// key or a different payload always repaints.
const painted = new Map();
function paintChanged(name, key, payload) {
  const signature = JSON.stringify(payload) ?? 'null';
  const last = painted.get(name);
  if (last && last.key === key && last.signature === signature) return false;
  painted.set(name, { key, signature });
  return true;
}

const prefs = {
  range: readPref('analyticsRange', { preset: '7d' }),
  scope: readPref('analyticsScope', ''),
  quality: readPref('analyticsQuality', 'live'),
};

function readPref(key, fallback) {
  try {
    const raw = localStorage.getItem(key);
    return raw === null ? fallback : JSON.parse(raw);
  } catch { return fallback; }
}
function writePref(key, value) {
  try { localStorage.setItem(key, JSON.stringify(value)); } catch { /* storage unavailable */ }
}

// ---------- DOM helpers ----------
function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined && text !== null) {
    // textContent would stringify a node into "[object HTMLElement]"; compose nodes with .append().
    if (text instanceof Node) throw new TypeError(`el(${tag}) takes text, not nodes — use .append()`);
    node.textContent = text;
  }
  return node;
}
function svg(tag, attrs = {}) {
  const node = document.createElementNS(SVG_NS, tag);
  for (const [key, value] of Object.entries(attrs)) node.setAttribute(key, String(value));
  return node;
}
const $ = id => root.querySelector(`#${id}`);
const moduleEl = key => root.querySelector(`[data-module="${key}"]`);
const bodyOf = key => moduleEl(key)?.querySelector('.panel__body');
const moduleRangeKey = () => JSON.stringify([view.range?.from, view.range?.to, prefs.scope]);

function setBody(key, ...children) {
  const body = bodyOf(key);
  if (!body) return;
  // A chart host the new children re-insert was reused on purpose (see
  // chartFigure's `prior`); only the hosts left detached lose their instance.
  const swapped = [...charts.keys()].filter(host => body.contains(host));
  body.setAttribute('aria-busy', 'false');
  body.replaceChildren(...children);
  for (const host of swapped) if (!host.isConnected) destroyChart(host);
}
function setEmpty(key, text, action) {
  const box = el('div', 'empty-state', text);
  if (action) box.append(action);
  setBody(key, box);
  const body = bodyOf(key);
  if (body) {
    delete body.dataset.loaded;
    delete body.dataset.loadedKey;
    delete body.dataset.failedGeneration;
  }
  // The strip's 显示更多 button lives in the panel head, outside the body, so
  // an empty/error body has to close it explicitly — there is no list to open.
  if (key === 'strip') {
    view.stripOpen = false;
    applyStripToggle();
  }
}
function setLoading(key) {
  const body = bodyOf(key);
  if (!body || body.dataset.loaded) return; // keep loaded data during refresh (R11)
  if (body.dataset.failedGeneration === String(generation)) return;
  painted.delete(key);
  body.setAttribute('aria-busy', 'true');
  body.replaceChildren(el('div', 'empty-state', '正在加载…'));
}
// Silent loading (R1): cached content stays legible while a refresh is in
// flight; the cue is a 2px line drawn by CSS outside the flow, never a badge
// over the data.
function setPending(key, tone = '') {
  const body = bodyOf(key);
  if (!body) return;
  if (!body.dataset.loaded) {
    if (body.dataset.failedGeneration === String(generation)) return;
    painted.delete(key);
    body.setAttribute('aria-busy', 'true');
    body.replaceChildren(el('div', 'empty-state', '正在加载…'));
    return;
  }
  body.classList.add('panel__body--pending');
  body.setAttribute('aria-busy', 'true');
  if (tone) body.dataset.pendingTone = tone;
  else delete body.dataset.pendingTone;
  const note = body.querySelector(':scope > [data-pending-note]');
  if (tone === 'error') {
    if (note) note.textContent = '刷新失败，显示缓存数据';
    else {
      const fresh = el('div', 'analytics-refresh-note', '刷新失败，显示缓存数据');
      fresh.dataset.pendingNote = '';
      body.append(fresh);
    }
  } else if (note) {
    note.remove();
  }
}
function clearPending(key) {
  const body = bodyOf(key);
  if (!body) return;
  body.classList.remove('panel__body--pending');
  delete body.dataset.pendingTone;
  body.setAttribute('aria-busy', 'false');
  const note = body.querySelector(':scope > [data-pending-note]');
  if (note) note.remove();
}
function errorText(error) {
  return (error && error.message) || '未知错误';
}
function errorDetails(error) {
  const details = el('details', 'analytics-error-details disclosure-panel disclosure-panel--detail');
  details.append(el('summary', '', '技术详情'), el('pre', '', errorText(error)));
  return details;
}
function setError(key, error) {
  const retry = el('button', 'btn-secondary compact-btn analytics-module-retry', '重试');
  retry.type = 'button';
  retry.addEventListener('click', () => refresh({ force: true }));
  const body = bodyOf(key);
  if (body) body.dataset.failedGeneration = String(generation);
  painted.delete(key);
  if (body?.dataset.loadedKey === moduleRangeKey()) {
    setPending(key, 'error');
    const note = body.querySelector(':scope > [data-pending-note]');
    note.replaceChildren(el('span', '', '刷新失败，显示缓存数据'), retry, errorDetails(error));
    body.setAttribute('aria-busy', 'false');
    return;
  }
  const box = el('div', 'analytics-error');
  const icon = el('span', 'analytics-error-icon');
  const graphic = svg('svg', { 'aria-hidden': 'true', viewBox: '0 0 24 24' });
  graphic.append(svg('use', { href: '#i-plug' }));
  icon.append(graphic);
  const message = el('div', 'analytics-error-message');
  message.append(el('strong', '', '暂时无法加载'), el('p', '', '未能读取统计数据，请稍后重试。'));
  const actions = el('div', 'analytics-error-actions');
  actions.append(retry);
  box.append(icon, message, actions, errorDetails(error));
  setBody(key, box);
  if (body) {
    delete body.dataset.loaded;
    delete body.dataset.loadedKey;
  }
  if (key === 'strip') {
    view.stripOpen = false;
    applyStripToggle();
  }
}
function markLoaded(key) {
  const body = bodyOf(key);
  if (body) {
    body.dataset.loaded = '1';
    body.dataset.loadedKey = moduleRangeKey();
    delete body.dataset.failedGeneration;
  }
}
function valueWithUnit(className, value, unit) {
  const node = el('span', className, value);
  if (unit && value !== DASH) node.append(el('small', '', unit));
  return node;
}

// ---------- data ----------
function resolvedRange() {
  const r = prefs.range;
  if ((r?.preset === 'custom' || r?.fixed) && Number.isFinite(r.from) && Number.isFinite(r.to)) return { ...r };
  const preset = ['24h', '7d', '30d', '90d', '1y', '2y'].includes(r?.preset) ? r.preset : '7d';
  // Minute alignment keeps rangeKey stable inside a minute, so a refresh that
  // brings the same payload repaints nothing (paintChanged dedupes) and the
  // events feed keeps the rows the reader opened instead of collapsing back to
  // its first page every round.
  return { preset, ...roundedRange(presetRange(preset)) };
}
function scopeParam() {
  return prefs.scope ? { scope: prefs.scope } : {};
}
class NotSupported extends Error {}

async function history(name, params, options) {
  try {
    return await historyClient.request(name, params, options);
  } catch (error) {
    if (error?.status === 404) throw new NotSupported(NOT_SUPPORTED);
    throw error;
  }
}
function roundedRange(r) {
  return { from: Math.floor(r.from / 60) * 60, to: Math.floor(r.to / 60) * 60 };
}

// ---------- head / notice ----------
function showNotice(text, tone = '', nodes = null) {
  const notice = $('analytics-notice');
  notice.hidden = !text;
  notice.dataset.tone = tone;
  notice.setAttribute('role', tone === 'danger' ? 'alert' : 'status');
  if (!nodes) { notice.textContent = text || ''; return; }
  // Partial data: node names carry the server's detail only as a tooltip.
  notice.replaceChildren(document.createTextNode('部分数据缺失：'));
  nodes.forEach((node, index) => {
    if (index) notice.append(document.createTextNode('；'));
    const name = el('span', '', node.node_id);
    if (node.title) name.title = node.title;
    notice.append(name, document.createTextNode(` ${node.reason}`));
  });
  notice.append(document.createTextNode('，以下统计不含这些节点。'));
}
// W15 / W16: neutral retention notices under #analytics-notice, clamp first.
// The range picker keeps the user's choice; only these notices explain it.
let retentionSeen = [];
function resetRetention() {
  retentionSeen = [];
  eventsRetention = null;
  applyRetention(null);
}
function applyRetention(data) {
  if (data) retentionSeen.push(data);
  const { clamped, partial } = mergeRetention(retentionSeen);
  const bucketNotice = retentionSeen.some(response => response?.buckets_truncated === true)
    ? '推流时长图仅展示部分时间桶，范围累计仍按完整所选范围统计；可缩短范围查看。' : '';
  for (const [id, text] of [['analytics-clamp-notice', clamped], ['analytics-partial-notice', [partial, bucketNotice].filter(Boolean).join(' ')]]) {
    const n = $(id);
    if (!n) continue;
    n.textContent = text || '';
    n.hidden = !text;
  }
}
// Events-only reload (filter change): replace the old /events contribution so
// W15/W16 reflect the latest response, keeping the other modules' hints.
let eventsRetention = null;
function reloadEventsRetention(data) {
  if (eventsRetention) retentionSeen = retentionSeen.filter(d => d !== eventsRetention);
  eventsRetention = data || null;
  applyRetention(data);
}
function applyMissing(missing) {
  const info = missingNodeText(missing);
  if (info) showNotice(info.text, 'warn', info.nodes);
}

const KPI_DEFS = [
  { key: 'live_secs', name: '推流时长', unit: '小时', fmt: formatHours, delta: (a, b) => (a - b) / 3600, dUnit: ' 小时' },
  { key: 'availability', name: '推流可用率', unit: '', fmt: formatPercent, delta: (a, b) => (a - b) * 100, dUnit: '%' },
  { key: 'failures', name: '异常重启', unit: '次', fmt: formatCount, delta: (a, b) => a - b, dUnit: '', invert: true, tone: 'warn' },
  { key: 'danmu', name: '弹幕', unit: '条', fmt: formatCount, delta: (a, b) => a - b, dUnit: '' },
  { key: 'add_fans', name: '新增粉丝', unit: '人', fmt: formatCount, delta: (a, b) => a - b, dUnit: '' },
  { key: 'notify_sent', name: 'QQ 通知', unit: '条', fmt: formatCount, delta: null },
];
function deltaPrefix(r) {
  if (r.preset === '7d') return '较上周';
  if (r.preset === '24h') return '较前一天';
  return '较上一时段';
}
function renderKpis(summary, r, empty = false) {
  // Same payload, same range: nothing to replace (R3).
  if (!paintChanged('kpis', rangeKey(r), [summary, empty])) return;
  const grid = $('analytics-kpis');
  grid.setAttribute('aria-busy', 'false');
  const k = summary?.kpis || {};
  const prev = summary?.prev_kpis || {};
  const tiles = KPI_DEFS.map(def => {
    const tile = el('div', 'analytics-kpi discovery-tile--ok');
    const name = el('span', 'discovery-tile-name');
    name.append(el('span', 'discovery-tile-dot'), document.createTextNode(def.name));
    name.firstChild.setAttribute('aria-hidden', 'true');
    const value = empty ? DASH : orDash(k[def.key], def.fmt);
    tile.append(name, valueWithUnit('analytics-kpi-value', value, def.unit));
    let sub;
    if (empty) sub = el('span', 'analytics-kpi-delta', '开始记录后显示');
    else if (!def.delta) sub = el('span', 'analytics-kpi-delta', Number.isFinite(k.notify_failed) && k.notify_failed > 0 ? `${formatCount(k.notify_failed)} 条未送达` : '全部送达');
    else {
      const ok = Number.isFinite(k[def.key]) && Number.isFinite(prev[def.key]);
      const d = formatDelta(ok ? def.delta(k[def.key], prev[def.key]) : null, def.dUnit, def.invert);
      sub = el('span', 'analytics-kpi-delta', `${deltaPrefix(r)} ${d.text}`);
      if (d.tone) sub.dataset.tone = d.tone;
    }
    tile.append(sub);
    const series = (summary?.buckets || []).map(b => kpiBucketValue(def.key, b));
    if (!empty && series.some(Number.isFinite)) {
      const s = svg('svg', { class: 'analytics-spark analytics-kpi-spark', viewBox: '0 0 120 22', preserveAspectRatio: 'none', 'aria-hidden': 'true' });
      s.dataset.tone = 'brand';
      s.append(svg('path', { d: sparkPath(series, null, null, 120, 22) }));
      tile.append(s);
    }
    return tile;
  });
  grid.replaceChildren(...tiles);
}
function kpiBucketValue(key, b) {
  if (key === 'live_secs') return Object.values(b.live_secs || {}).reduce((a, v) => a + (Number(v) || 0), 0);
  return Number.isFinite(b[key]) ? b[key] : null;
}

// ---------- 2 转播状态 ----------
// The default row answers "are the channels on air", not "which one": one
// aggregate strip plus the channel count (R2); the per-channel rows only exist
// behind 显示更多. Both strips are merged into runs — one bar per maximal
// same-state slice instead of 48 separate cells.
//
// A run that overlaps a 场次 is a real button (Enter/Space come for free) and
// opens its earliest session; a run without one stays inert, so nothing fakes
// an affordance (R1).
// A 24 小时 range buckets by hours, longer ranges by day: name a run with the
// precision the range actually has.
function stripClock(r, start) {
  return r.to - r.from <= DAY ? formatClockShort(start) : `${formatMonthDay(start)} ${formatClockShort(start)}`;
}
function stripSegTitle(r, run, note) {
  const range = `${stripClock(r, run.start)} – ${stripClock(r, run.end)}`;
  return note ? `${range} · ${note}` : range;
}
function stripSeg(group, run, r, hit, note) {
  const seg = el(hit ? 'button' : 'span', hit ? 'analytics-strip-seg analytics-strip-seg--hit' : 'analytics-strip-seg');
  seg.dataset.state = run.state;
  // Width is proportional to the run's cell count; CSS owns basis/min-width.
  seg.style.flexGrow = String(run.count);
  seg.title = stripSegTitle(r, run, note);
  if (!hit) return seg;
  seg.type = 'button';
  seg.setAttribute('aria-label', stripCellName(group.name, run.state, stripClock(r, run.start)));
  seg.addEventListener('click', () => openSessionDetail(hit.id));
  return seg;
}
// The earliest 场次 overlapping a run is its click target; a run without one
// stays an inert span (R1).
function runHit(list, run, to) {
  let hit = null;
  for (const s of list) {
    if (!(s.started_at < run.end && (s.ended_at ?? to) > run.start)) continue;
    if (!hit || s.started_at < hit.started_at) hit = s;
  }
  return hit;
}
// The aggregate run opens the channel that explains its colour — one whose own
// state matches the run somewhere in it, else whichever channel had a 场次
// there. Same interaction model as a per-channel run (R2).
function aggregateHit(rows, run, to) {
  let fallback = null;
  for (const row of rows) {
    const hit = runHit(row.list, run, to);
    if (!hit) continue;
    if (row.cells.slice(run.index, run.index + run.count).some(cell => cell?.state === run.state)) return { group: row, session: hit };
    fallback ??= { group: row, session: hit };
  }
  return fallback;
}
// The aggregate run's tooltip names the state and, while the list is short, the
// channels behind it — the same vocabulary the per-cell title used (R2).
function aggregateRunNote(rows, run) {
  const names = [];
  let live = 0;
  let trouble = 0;
  for (const row of rows) {
    let matched = false;
    let liveSeen = false;
    let troubleSeen = false;
    for (let i = run.index; i < run.index + run.count; i++) {
      const state = row.cells[i]?.state;
      if (state === run.state) matched = true;
      if (state === 'live') liveSeen = true;
      else if (state === 'warn' || state === 'fail') troubleSeen = true;
    }
    if (matched) names.push(row.name);
    if (liveSeen) live += 1;
    if (troubleSeen) trouble += 1;
  }
  return stripCellTitle(run.state, live, trouble, names);
}
// A hidden detail keeps no layout box, so the browser may drop its scroll
// offset; remember it and put it back when the list is revealed again.
let stripScrollTop = 0;
// 显示更多 only flips `hidden` and the button's own state: the detail list is
// built once per payload, so a collapse/expand round trip keeps its scroll
// position and never refetches (R2).
function applyStripToggle() {
  const toggle = $('analytics-strip-toggle');
  const detail = $('analytics-strip-detail');
  const scroll = detail?.querySelector('.analytics-strip-scroll');
  const open = Boolean(view.stripOpen) && Boolean(detail);
  if (detail) {
    // Capture only on a real collapse and restore only on a real expand: a
    // repaint of the open list must not clobber the fresh scroll position.
    const wasHidden = detail.hidden;
    if (!open && !wasHidden && scroll) stripScrollTop = scroll.scrollTop;
    detail.hidden = !open;
    if (open && wasHidden && scroll && stripScrollTop) {
      scroll.style.scrollBehavior = 'auto';
      scroll.scrollTop = stripScrollTop;
      scroll.style.scrollBehavior = '';
    }
  }
  if (!toggle) return;
  // No detail means no data behind the button, so it must not be offered.
  toggle.hidden = !detail;
  toggle.setAttribute('aria-expanded', String(open));
  toggle.textContent = toggleLabel(open);
  syncStripGutter();
}
// The detail list scrolls, so its box is narrower than the summary row by the
// scrollbar — read that width back instead of guessing a gutter, or the
// aggregate cells drift from the ones underneath at the right edge (m01724).
// A collapsed detail has no box at all, which correctly reads as zero.
function syncStripGutter() {
  const body = bodyOf('strip');
  const scroll = body?.querySelector('.analytics-strip-scroll');
  const summaryRow = body?.querySelector('.analytics-strip-summary');
  if (!scroll || !summaryRow) return;
  summaryRow.style.paddingInlineEnd = `${Math.max(0, scroll.offsetWidth - scroll.clientWidth)}px`;
}
function renderStrips(sessions, r, coverageFrom) {
  // Same 场次 and same coverage: the strip (and its scroll position) stays (R3).
  if (!paintChanged('strip', rangeKey(r), [sessions, coverageFrom])) return;
  const groups = new Map();
  for (const s of sessions) {
    // One channel is one row even when it streams to two platforms (R8), so the
    // key is the same name-first key the 排行 uses, never `platform:channel_id`.
    const key = channelRankKey(s) || DASH;
    if (!groups.has(key)) groups.set(key, { name: key, platforms: [], list: [] });
    const group = groups.get(key);
    if (!group.platforms.includes(s.platform)) group.platforms.push(s.platform);
    group.list.push(s);
  }
  if (!groups.size) {
    view.stripOpen = false;
    stripScrollTop = 0;
    setEmpty('strip', '此时间范围内没有转播。', thirtyDaysButton());
    applyStripToggle();
    return;
  }
  const hours = (r.to - r.from) / STRIP_CELLS / 3600;
  $('analytics-strip-sub').textContent = `每格 ${hours >= 1 ? formatCount(Math.round(hours * 10) / 10) : formatCount(hours * 60)} ${hours >= 1 ? '小时' : '分钟'}`;
  const list = el('ol', 'analytics-strips');
  const rows = [];
  for (const g of groups.values()) {
    // Stable platform order: the payload may hand the same two platforms back
    // in any order, but the line should not flip between refreshes.
    g.platforms.sort((a, b) => platformOrder(a) - platformOrder(b));
    const cells = stripCells(g.list, r.from, r.to, STRIP_CELLS, coverageFrom);
    const failures = g.list.reduce((n, s) => n + (Number(s.failures) || 0), 0);
    const uptime = stripUptime(g.list, r.from, r.to);
    rows.push({ name: g.name, cells, list: g.list });
    const failText = failures ? `异常 ${formatCount(failures)} 次` : '无异常';
    const row = el('li', 'analytics-strip-row');
    const name = el('span', 'analytics-strip-name', g.name);
    const small = el('small');
    g.platforms.forEach((platform, i) => {
      if (i) small.append(document.createTextNode(' '));
      const dot = el('span', 'analytics-platform-dot');
      dot.dataset.platform = platformKey(platform);
      dot.setAttribute('aria-hidden', 'true');
      small.append(dot, document.createTextNode(platformName(platform)));
    });
    name.append(small);
    const strip = el('span', 'analytics-strip');
    // One text equivalent per channel, on a role="group": a role="img"
    // container may not hold the focusable cell buttons (R1).
    strip.setAttribute('role', 'group');
    strip.setAttribute('aria-label', stripChannelSummary(g.name, g.platforms.map(platformName).join('、'), uptime, failures));
    for (const run of stripRuns(cells)) {
      const hit = runHit(g.list, run, r.to);
      strip.append(stripSeg(g, run, r, hit, stripStateLabel(run.state)));
    }
    const sum = el('span', 'analytics-strip-sum', formatPercent(uptime));
    sum.append(el('small', '', failText));
    row.append(name, strip, sum);
    list.append(row);
  }
  // Fold the per-channel runs into one strip: a live channel makes a run 在播,
  // otherwise the worst state in it wins. The aggregate run names its channels
  // in the tooltip; 无活动 only reaches the accessible label (R2).
  const cells = aggregateCells(rows, STRIP_CELLS);
  const quiet = rows.filter(row => !row.cells.some(cell => cell.state === 'live')).length;
  const summary = summaryText(rows.length, quiet);
  const aggregate = el('span', 'analytics-strip analytics-strip--summary');
  aggregate.setAttribute('role', 'group');
  aggregate.setAttribute('aria-label', summary.label);
  aggregate.title = summary.label;
  for (const run of stripRuns(cells)) {
    const hit = aggregateHit(rows, run, r.to);
    aggregate.append(stripSeg(hit?.group, run, r, hit?.session, aggregateRunNote(rows, run)));
  }
  // The summary row wears the channel row's own grid — count where a channel
  // name goes, the 6.5rem column left empty — so every aggregate cell sits
  // above the same interval in the channel strips below: a shorter strip could
  // not be compared with them (m01724).
  const summaryRow = el('div', 'analytics-strip-summary');
  summaryRow.append(el('span', 'analytics-strip-count', summary.text), aggregate);
  // The bounded scroll box — with its one tab stop and its own name — belongs
  // to the detail list only; the summary row never scrolls (R2).
  const previous = bodyOf('strip')?.querySelector('.analytics-strip-scroll');
  const scrollTop = previous?.scrollTop ?? 0;
  const keepFocus = previous?.contains(document.activeElement) ?? false;
  const scroll = el('div', 'analytics-strip-scroll');
  scroll.tabIndex = 0;
  scroll.setAttribute('role', 'group');
  scroll.setAttribute('aria-label', stripScrollLabel(rows.length));
  scroll.append(list);
  const legend = el('ul', 'analytics-legend');
  // idle has no entry on purpose: the channel may be live without us
  // restreaming it, so there is no word for it and no explanation anywhere.
  for (const state of ['live', 'warn', 'fail', 'gap']) {
    const li = el('li');
    const sw = el('span', 'analytics-strip-seg analytics-swatch');
    sw.dataset.state = state;
    li.append(sw, document.createTextNode(stripStateLabel(state)));
    legend.append(li);
  }
  const detail = el('div', 'analytics-strip-detail');
  detail.id = 'analytics-strip-detail';
  detail.hidden = !view.stripOpen;
  detail.append(scroll, legend);
  const fig = el('figure', 'analytics-chart');
  fig.append(summaryRow, detail);
  setBody('strip', fig);
  syncStripGutter();
  // Every paint recreates the detail: put the reader back where they were
  // (R3). scroll-behavior: smooth would animate the restore, so pin it first.
  if (scrollTop) {
    scroll.style.scrollBehavior = 'auto';
    scroll.scrollTop = scrollTop;
    scroll.style.scrollBehavior = '';
  }
  applyStripToggle();
  if (keepFocus) scroll.focus();
  markLoaded('strip');
}
function thirtyDaysButton() {
  const b = el('button', 'btn-ghost compact-btn analytics-more', '查看 30 天');
  b.type = 'button';
  b.addEventListener('click', () => selectRange({ preset: '30d' }));
  return b;
}

// ---------- 3 推流时长 ----------
function renderHours(summary, r) {
  // Identical payload: the bars, the legend and the sub line stay (R3).
  if (!paintChanged('hours', rangeKey(r), [summary])) return;
  const buckets = summary?.buckets || [];
  const b = bucketFor(r);
  $('analytics-hours-sub').textContent = `${b.label} · 按来源平台`;
  const total = x => ['YT', 'TW', 'NC'].reduce((n, p) => n + (Number(x.live_secs?.[p]) || 0), 0);
  if (!buckets.some(x => total(x) > 0)) return setEmpty('hours', '此时间范围内没有转播。', thirtyDaysButton());
  const max = Math.max(1, ...buckets.map(total));
  const bars = el('div', 'analytics-bars');
  bars.style.setProperty('--n', String(buckets.length));
  for (const bucket of buckets) {
    const col = el('div', 'analytics-bar');
    for (const p of ['YT', 'TW', 'NC']) {
      const secs = Number(bucket.live_secs?.[p]) || 0;
      if (!secs) continue;
      const seg = el('span');
      seg.dataset.platform = platformKey(p);
      seg.style.height = `${(secs / max) * 100}%`;
      col.append(seg);
    }
    bars.append(col);
  }
  const ariaSummary = hoursFigureSummary(buckets);
  const legend = el('ul', 'analytics-legend');
  for (const p of ['YT', 'TW', 'NC']) {
    const li = el('li');
    const sw = el('span', 'analytics-swatch');
    sw.dataset.platform = platformKey(p);
    li.append(sw, document.createTextNode(platformName(p)));
    legend.append(li);
  }
  // One accessible summary per figure: the tab stop carries it, the bars stay
  // decorative so a reader does not hear the same sentence twice (R2).
  const fig = el('figure', 'analytics-chart');
  fig.setAttribute('tabindex', '0');
  fig.setAttribute('role', 'group');
  if (ariaSummary) fig.setAttribute('aria-label', ariaSummary);
  fig.append(bars, legend);
  setBody('hours', fig);
  markLoaded('hours');
}

// ---------- ③ 时长与排行 (R1–R5) ----------

// A full podium needs three entries; below that the column stays a plain list.
// RANK_MAX = podium + two rows (R4: bounded).
const PODIUM_MAX = 3;
const RANK_MAX = 5;
// Channel avatars come from the live multi-platform stream list: the history
// payload carries no photo, so the podium falls back to Holodex's generated
// channel image by id, then to a monogram. The list only covers live/upcoming
// broadcasts, and a 场次 may run under a Twitch/Niconico id, so `channelIds`
// merges the configured YouTube ids (`channelConfigIds`, from `/api/channels`)
// with the history rows. `photoVersion` is part of the panel signature, so
// sources that arrive after the first paint repaint the ranks exactly once.
let channelPhotos = new Map();
let channelConfigIds = new Map();
let channelIds = new Map();
let photoVersion = 0;
let photoController = null;
// Squarified layout box; CSS keeps the map at this 2:1 ratio, so tiles render
// at the shape they were laid out for.
const TILE_BOX = { width: 100, height: 50 };
// The value line only where a second text line fits (box units, 50 tall).
const TILE_VALUE_H = 10;
// One ramp per map, largest tile first: the shading carries the order.
const TILE_MIX = [46, 36, 28, 21, 16, 12, 9, 6, 4];
// The ring is a thinner canvas than a tile, so its ramp starts higher. One step
// per visible row (at most SHARE_MAX); the 其他 row is drawn in the neutral tail
// tone instead, so the ramp never has to cover it.
const RING_MIX = [72, 60, 50, 41, 33, 26, 20, 15];
// r = 15.9155 of a 42 viewBox makes the circumference exactly 100 units, so
// dasharray/dashoffset are plain percentages.
const RING_VIEW = 42;
const RING_R = 15.9155;
// Shares render as a ring by default; the button flips both maps to the map
// view for the calls that read area rather than order better.
let shareView = 'ring';
let lastShareRange = null;

// A 段 groups sessions of one channel; its members carry the session fields.
function segmentFirst(segment) {
  return segment.members?.[0] || null;
}

/** `key → 显示名`: the summary shares win, the loaded sessions fill the rest. */
function shareLabels(summary, broadcasts) {
  const labels = new Map();
  const put = (key, label, platform) => {
    if (key && label && !labels.has(key)) labels.set(key, platform ? `${label} · ${platformName(platform)}` : label);
  };
  for (const row of [...(summary?.channel_shares || []), ...(summary?.area_shares || [])]) {
    put(row.key, row.label, row.platform);
    // 排行 groups by channel, not by platform, so the plain name must resolve too.
    put(row.label, row.label);
  }
  for (const broadcast of broadcasts) {
    for (const segment of broadcast.segments) {
      const s = segmentFirst(segment);
      if (!s) continue;
      put(channelShareKey(s), s.channel_name || s.channel_id, s.platform);
      put(channelRankKey(s), s.channel_name || s.channel_id);
      put(areaShareKey(s), s.area_name);
    }
  }
  return labels;
}

function renderDurationRank(r) {
  const panel = moduleEl('duration-rank');
  if (!bodyOf('duration-rank')) return;
  lastShareRange = r;

  // Only payloads fetched for this range may be shown (R5), and the ring/treemap
  // choice is part of the signature, so flipping it always repaints (R3).
  const key = rangeKey(r);
  const summary = view.summaryKey === key ? view.summary : null;
  const sessions = view.sessionsKey === key ? view.sessions || [] : [];
  const broadcasts = broadcastGroups(sessions);
  channelIds = channelIdIndex(sessions, channelConfigIds);
  // 频道时长 merges by name first: the server keys it by platform:channel_id, so
  // one person on YouTube and Twitch would otherwise take two bars, while
  // 转播时长排行 already groups by channel (R8). 分区时长 keeps the server rows.
  const channels = shareBuckets(mergeSharesByName(summary?.channel_shares), SHARE_MAX);
  const areas = shareBuckets(summary?.area_shares, SHARE_MAX);
  if (!paintChanged('duration-rank', key, [summary, broadcasts, shareView, photoVersion])) return;
  if (!channels.length && !areas.length && !broadcasts.length && !summary?.rankings) {
    return setEmpty('duration-rank', (panel && panel.dataset.empty) || '暂无记录。');
  }

  const kpis = summary?.kpis || {};
  const sub = [];
  if (Number.isFinite(kpis.live_secs) && kpis.live_secs > 0) sub.push(`${formatHours(kpis.live_secs)} 小时`);
  if (Number.isFinite(kpis.sessions) && kpis.sessions > 0) sub.push(`${formatCount(kpis.sessions)} 场`);
  $('analytics-duration-rank-sub').textContent = sub.length ? `本范围 ${sub.join(' · ')}` : '暂无时长记录';

  const labels = shareLabels(summary, broadcasts);
  const children = [];
  if (channels.length || areas.length) {
    const shares = el('div', 'analytics-shares');
    shares.append(shareMap('频道时长', channels, 'brand'), shareMap('分区时长', areas, 'teal'));
    children.push(shares);
  }
  if (summary?.rankings) {
    for (const rank of Object.values(summary.rankings)) {
      for (const row of [...(rank.channels || []), ...(rank.areas || [])]) if (row.label) labels.set(row.key, row.label);
    }
    children.push(
      activitySection('转播时长排行', summary.rankings.duration, '小时', labels, 'ok', { fmt: formatHours }),
      activitySection('弹幕排行', summary.rankings.danmu, '条', labels, 'brand'),
      activitySection('新增粉丝排行', summary.rankings.add_fans, '人', labels, 'teal'),
    );
  } else children.push(el('p', 'settings-help-text', '范围排行暂不可用；需要节点返回完整范围汇总。'));
  setBody('duration-rank', ...children);
  markLoaded('duration-rank');
}

// ---- Shares: one ring (default) or one squarified treemap per grouping ----
function shareMap(title, rows, tone) {
  const section = el('section', 'analytics-share');
  section.dataset.tone = tone;
  const head = el('div', 'analytics-share-head');
  head.append(el('h3', 'analytics-share-title', title), shareViewButton());
  section.append(head);
  if (!rows.length) {
    section.append(el('p', 'empty-state', '暂无数据'));
    return section;
  }
  section.append(shareView === 'treemap' ? shareTreemap(rows) : shareRing(rows));
  return section;
}

/** The icon shows the view the click leads to, never the one on screen. */
function shareViewButton() {
  const map = shareView === 'treemap';
  const button = el('button', 'analytics-share-view');
  button.type = 'button';
  button.setAttribute('aria-pressed', String(map));
  button.setAttribute('aria-label', map ? '切换为环形图' : '切换为矩形树图');
  button.title = map ? '环形图：按占比画弧，图例逐项列出时长' : '矩形树图：区块面积按时长占比划分，形状越方越大';
  button.append(shareViewIcon(map ? 'ring' : 'treemap'));
  button.addEventListener('click', () => {
    shareView = map ? 'ring' : 'treemap';
    if (lastShareRange) renderDurationRank(lastShareRange);
  });
  return button;
}

function shareViewIcon(target) {
  const icon = svg('svg', { viewBox: '0 0 16 16', width: 16, height: 16, 'aria-hidden': 'true', focusable: 'false' });
  if (target === 'treemap') {
    for (const [x, y, w, h] of [[1.2, 1.2, 8, 6], [10.6, 1.2, 4.2, 6], [1.2, 8.6, 5, 6.2], [7.6, 8.6, 7.2, 6.2]]) {
      icon.append(svg('rect', { x, y, width: w, height: h, rx: 1 }));
    }
    return icon;
  }
  icon.append(
    svg('circle', { cx: 8, cy: 8, r: 6, 'stroke-width': 2.6, opacity: 0.4 }),
    svg('circle', { cx: 8, cy: 8, r: 6, 'stroke-width': 3.2, pathLength: 100, 'stroke-dasharray': '58 42', transform: 'rotate(-90 8 8)' }),
  );
  return icon;
}

const ringMix = i => `${RING_MIX[i] ?? RING_MIX[RING_MIX.length - 1]}%`;

// Ring: the arcs carry the order, the legend carries the values. Each legend
// row pins its arc. The ring strip has a fixed height and every legend row a
// fixed height (CSS), so 频道时长 and 分区时长 put the pie centre and the rows
// on the same lines even when one list is shorter (R7).
function shareRing(rows) {
  const slices = ringSlices(rows);
  const total = slices.reduce((n, slice) => n + Number(slice.seconds), 0);
  const wrap = el('div', 'analytics-share-ring');

  const chart = el('div', 'analytics-share-chart');
  const plot = svg('svg', { viewBox: `0 0 ${RING_VIEW} ${RING_VIEW}`, 'aria-hidden': 'true', focusable: 'false' });
  plot.append(svg('circle', { class: 'analytics-share-arc-track', cx: RING_VIEW / 2, cy: RING_VIEW / 2, r: RING_R }));
  const arcs = slices.map((slice, i) => {
    const arc = svg('circle', {
      class: slice.tail ? 'analytics-share-arc analytics-share-arc--tail' : 'analytics-share-arc',
      cx: RING_VIEW / 2, cy: RING_VIEW / 2, r: RING_R,
      pathLength: 100,
      'stroke-dasharray': slice.dash,
      'stroke-dashoffset': slice.offset,
      transform: `rotate(-90 ${RING_VIEW / 2} ${RING_VIEW / 2})`,
    });
    if (!slice.tail) arc.style.setProperty('--mix', ringMix(i));
    plot.append(arc);
    return arc;
  });
  const center = el('div', 'analytics-share-center');
  center.append(el('b', '', `${formatHours(total)} 小时`), el('small', '', '本范围转播时长'));
  chart.append(plot, center);
  wrap.append(chart);

  const legend = el('ul', 'analytics-share-legend');
  slices.forEach((slice, i) => legend.append(shareKey(slice, i, arcs[i])));
  // The legend is the ring strip's sibling: it must not stretch the fixed strip.
  const body = document.createDocumentFragment();
  body.append(wrap, legend);
  return body;
}

/** One legend row: dot, name + hours, share track and the share itself. */
function shareKey(slice, i, arc) {
  const item = el('li', slice.tail ? 'analytics-share-key analytics-share-key--tail' : 'analytics-share-key');
  const text = `${slice.label} ${formatHours(slice.seconds)} 小时 · ${formatPercent(slice.share)}`;
  if (!slice.tail) item.style.setProperty('--mix', ringMix(i));

  const button = el('button', 'analytics-share-key-btn');
  button.type = 'button';
  button.title = `${text}（点击固定高亮）`;
  button.setAttribute('aria-label', text);
  button.setAttribute('aria-pressed', 'false');

  const body = el('span', 'analytics-share-keybody');
  // Name and hours share one line, so the row fits the fixed 30px rhythm.
  const line = el('span', 'analytics-share-line');
  const track = el('span', 'analytics-share-track');
  const fill = el('i', 'analytics-share-fill');
  fill.style.setProperty('--w', `${slice.percent.toFixed(2)}%`);
  track.append(fill);
  line.append(el('span', 'analytics-share-name', slice.label), el('small', 'analytics-share-amount', `${formatHours(slice.seconds)} 小时`));
  body.append(line, track);
  button.append(el('i', 'analytics-share-dot'), body, el('span', 'analytics-share-pct', formatPercent(slice.share)));

  const state = { hover: false, focus: false, pinned: false };
  const sync = () => {
    const on = state.hover || state.focus || state.pinned;
    button.setAttribute('aria-pressed', String(state.pinned));
    for (const node of [item, arc]) {
      if (on) node.dataset.active = ''; else delete node.dataset.active;
    }
  };
  button.addEventListener('mouseenter', () => { state.hover = true; sync(); });
  button.addEventListener('mouseleave', () => { state.hover = false; sync(); });
  button.addEventListener('focus', () => { state.focus = true; sync(); });
  button.addEventListener('blur', () => { state.focus = false; sync(); });
  button.addEventListener('click', () => { state.pinned = !state.pinned; sync(); });

  item.append(button);
  return item;
}

function shareTreemap(rows) {
  const map = el('div', 'analytics-treemap');
  map.setAttribute('role', 'list');
  treemapTiles(rows, TILE_BOX.width, TILE_BOX.height).forEach((tile, i) => map.append(shareTile(tile, i)));
  return map;
}

function shareTile(tile, i) {
  const node = el('div', tile.tail ? 'analytics-tile analytics-tile--tail' : 'analytics-tile');
  node.setAttribute('role', 'listitem');
  const text = `${tile.label} ${formatHours(tile.seconds)} 小时 · ${formatPercent(tile.share)}`;
  node.title = text;
  node.setAttribute('aria-label', text);
  node.style.left = `${tile.x}%`;
  node.style.top = `${(tile.y / TILE_BOX.height) * 100}%`;
  node.style.width = `${tile.w}%`;
  node.style.height = `${(tile.h / TILE_BOX.height) * 100}%`;
  if (!tile.tail) node.style.setProperty('--mix', `${TILE_MIX[i] ?? TILE_MIX[TILE_MIX.length - 1]}%`);
  node.append(el('span', 'analytics-tile-name', tile.label));
  if (tile.h >= TILE_VALUE_H) {
    node.append(el('span', 'analytics-tile-value', `${formatHours(tile.seconds)} 小时 · ${formatPercent(tile.share)}`));
  }
  return node;
}

// ---- Ranks: one leaderboard per column — an avatar podium for the top three
// (channel columns only), then gradient heatbars; a hatched bar means the value
// was apportioned. Area columns have no avatar source, so they stay a ranked
// list with the same tier colours on the top badges (R8/R9) ----
function activitySection(title, ranks, unit, labels, tone, { fmt = null } = {}) {
  const section = el('section', 'analytics-activity');
  const head = el('div', 'analytics-activity-head');
  // No key line under the title (R4b): shares are readable from the rows, and
  // the "apportioned by relay time" caveat lives in each row's title / aria.
  head.append(el('h3', 'analytics-share-title', title));
  const grid = el('div', 'analytics-rank-grid');
  if (!ranks) {
    grid.append(el('p', 'settings-help-text', '此项范围排行暂不可用。'));
    section.append(head, grid);
    return section;
  }
  const channelRank = new Map((ranks?.channels || []).map(row => [row.key, { value: row.value, estimated: row.estimated === true }]));
  const areaRank = new Map((ranks?.areas || []).map(row => [row.key, { value: row.value, estimated: row.estimated === true }]));
  const areaLabelOf = key => labels.get(key) || areaLabel(key);
  // Only a fallback label needs explaining: a real 分区 name does not. The
  // summary's own fallback rows (未知分区（N 个）, 未记录分区) qualify too.
  const areaTipOf = key => {
    const label = labels.get(key);
    if (label && !/^未知分区|^未记录分区/.test(label)) return '';
    return areaLabelTip(key);
  };
  // A column that has no rows is not rendered at all: the surviving column takes
  // the full width instead of standing next to an empty half (m03037).
  const channelRows = rankRows(channelRank, RANK_MAX);
  const areaRows = rankRows(areaRank, RANK_MAX);
  if (!channelRows.length && !areaRows.length) {
    const empty = el('div', 'analytics-rank-col');
    empty.append(el('p', 'empty-state', '暂无数据'));
    grid.dataset.single = '';
    grid.append(empty);
  } else if (!areaRows.length) {
    grid.dataset.single = '';
    grid.append(rankBoard('按频道', channelRank, key => labels.get(key) || key, unit, tone, { photos: true, fmt, single: true }));
  } else if (!channelRows.length) {
    grid.dataset.single = '';
    grid.append(rankBoard('按分区', areaRank, areaLabelOf, unit, tone, { photos: false, fmt, single: true, tipOf: areaTipOf }));
  } else {
    grid.append(
      rankBoard('按频道', channelRank, key => labels.get(key) || key, unit, tone, { photos: true, fmt }),
      // The 分区 list is capped by the channel column's own layout so the two
      // columns keep the same height (m03033).
      rankBoard('按分区', areaRank, areaLabelOf, unit, tone, { photos: false, fmt, max: Math.min(RANK_MAX, channelRows.length), tipOf: areaTipOf }),
    );
  }
  section.append(head, grid);
  return section;
}

/** One column: a podium for the top three plus gradient-heatbar rows. The
 *  podium needs both avatar-capable keys (channel columns) and three entries;
 *  otherwise the whole column stays a plain list, so no half-empty podium and
 *  no monogram-only pedestal ever shows. `single` marks the only column of a
 *  section, which centres its podium across the freed width. */
function rankBoard(title, rank, labelOf, unit, tone, { photos = false, fmt = null, max = RANK_MAX, single = false, tipOf = null } = {}) {
  const rows = rankRows(rank, max);
  const column = el('div', 'analytics-rank-col');
  column.dataset.tone = tone;
  if (single) column.dataset.single = '';
  column.append(el('h4', 'analytics-rank-title', title));
  if (!rows.length) {
    column.append(el('p', 'empty-state', '暂无数据'));
    return column;
  }
  // Shares stay true to the whole column even though only RANK_MAX rows render.
  const total = rankTotal(rank);
  const share = row => (total > 0 ? row.value / total : 0);
  // Medals need a real top three: below three entries the column stays a plain
  // list, for 分区 rows as well (m03033).
  const tiered = rows.length >= PODIUM_MAX;
  const podium = photos === true && tiered;
  const ctx = { labelOf, share, unit, total, podium, photos, fmt, tiered, tipOf };
  const listed = podium ? rows.slice(PODIUM_MAX) : rows;
  if (podium) {
    const board = el('ol', 'analytics-podium');
    board.setAttribute('role', 'list');
    rows.slice(0, PODIUM_MAX).forEach((row, i) => board.append(podiumSlot(row, i, ctx)));
    column.append(board);
  }
  if (listed.length) {
    const first = podium ? PODIUM_MAX + 1 : 1;
    const list = el('ol', 'analytics-rank-list');
    list.setAttribute('role', 'list');
    list.setAttribute('start', String(first));
    const ctxList = { ...ctx, max: rows[0].value };
    listed.forEach((row, i) => list.append(rankItem(row, first - 1 + i, ctxList)));
    column.append(list);
  }
  return column;
}

/** Visible value, share and accessible text for one ranked row. */
function rankText(row, i, { labelOf, share, unit, total, fmt, tipOf = null }) {
  const name = labelOf(row.key);
  // 转播时长 reads in hours; 弹幕 / 新增粉丝 read as plain counts.
  const show = fmt || (v => formatCount(Math.round(v)));
  const value = show(row.value);
  const shareText = formatPercent(share(row));
  // 量词 only where it reads: the visible figure is a bare number (m02850), the
  // aria label and the tooltip keep the unit so nothing loses its meaning.
  // An apportioned entry keeps a bare number too (R4b): the ≈ prefix and the
  // hatch are gone from the bar, so the fact lives in title / aria text only.
  const pct = shareText;
  const amount = value;
  const ratio = `${value} / ${show(total)} ${unit}`;
  const apportioned = row.estimated ? '按转播时长分摊' : '';
  const aria = `第 ${i + 1} 名 ${name}，${value} ${unit}，占 ${shareText}${apportioned ? `，${apportioned}` : ''}`;
  const tip = [tipOf ? tipOf(row.key) : '', apportioned].filter(Boolean).join(' · ');
  return { name, amount, pct, ratio, aria, tip };
}

/** Avatar circle for one ranked channel: photo when the stream list knows the
 *  channel, the letter mark otherwise, and never a broken image (a load error
 *  swaps itself for the letter). Decorative: the row carries the label. */
function rankAvatar(name, key) {
  const wrap = el('span', 'analytics-rank-avatar');
  wrap.setAttribute('aria-hidden', 'true');
  const url = channelAvatar(key, channelPhotos, channelIds);
  if (url) {
    const face = el('span', 'analytics-rank-face', letterMark(name));
    const img = el('img', 'analytics-rank-photo');
    img.alt = '';
    img.loading = 'lazy';
    img.decoding = 'async';
    img.src = url;
    img.addEventListener('error', () => { img.replaceWith(face); });
    wrap.dataset.photo = '';
    wrap.append(img);
  } else {
    wrap.append(el('span', 'analytics-rank-face', letterMark(name)));
  }
  return wrap;
}

/** Silver and bronze: the supplied 34×38 medals, ribbon and numeral included.
 *  The gradient id is per instance — three leaderboards share one page, so the
 *  auto id the markup was authored with (`_r_74_`) would collide. */
let medalSeq = 0;
function podiumMedal(tier) {
  const bronze = tier === 3;
  const id = `analytics-medal-${tier}-${++medalSeq}`;
  const ink = bronze ? '#9a5f3c' : '#687e99';
  const mark = svg('svg', {
    class: 'leaderboard-podium-icon',
    width: '34',
    height: '38',
    viewBox: '0 0 40 44',
    role: 'img',
    'aria-label': bronze ? '季军 · 3' : '亚军 · 2',
  });
  const gradient = svg('linearGradient', { id, x1: '8', y1: '9', x2: '32', y2: '35', gradientUnits: 'userSpaceOnUse' });
  gradient.append(
    svg('stop', { 'stop-color': bronze ? '#ffe6d3' : '#f1f5fa' }),
    svg('stop', { offset: '1', 'stop-color': bronze ? '#d99a70' : '#b8c7d9' }),
  );
  mark.append(
    gradient,
    // The ribbon hangs behind the body, so it paints first.
    svg('path', {
      d: 'm11 27-3 14 7-3 4 5 3-14m-1 0 4 14 4-5 7 3-5-14',
      fill: bronze ? '#bb7d55' : '#91a6c1',
      stroke: ink,
      'stroke-width': '.7',
    }),
    bronze
      // Bronze is a shaped alloy rather than the silver coin.
      ? svg('path', { d: 'm20 5 6 3 6 2 2 6 1 6-4 5-4 5-7 2-7-2-4-5-4-5 1-6 2-6 6-2Z', fill: `url(#${id})`, stroke: ink, 'stroke-width': '1' })
      : svg('circle', { cx: '20', cy: '20', r: '14', fill: `url(#${id})`, stroke: ink, 'stroke-width': '1' }),
    svg('circle', { cx: '20', cy: '20', r: '10.5', fill: 'none', stroke: '#fff', 'stroke-opacity': '.6' }),
    svg('path', {
      d: bronze
        ? 'M16 15.5c4-3 8-1 8 2 0 2-2 3-4 3 2 0 4 1 4 3 0 3-4 5-8 2'
        : 'M16 17a4 4 0 0 1 8 0c0 3-8 5-8 9h8',
      fill: 'none',
      stroke: ink,
      'stroke-width': '2',
      'stroke-linecap': 'round',
      'stroke-linejoin': 'round',
    }),
  );
  return mark;
}

/** Rank 1: the given crown above the crest that still names the numeral, so the
 *  winner keeps the shield the page has always drawn. The crest rides the same
 *  ribbon as the #2/#3 medals on one shared 40×44 canvas, so all three marks keep
 *  one silhouette and one 34×38 footprint: the ribbon is drawn first and the
 *  shield covers its top, leaving only the two tails. */
function podiumMark(tier) {
  if (tier !== 1) return podiumMedal(tier);
  const mark = svg('svg', {
    class: 'leaderboard-podium-icon',
    width: '34',
    height: '38',
    viewBox: '0 0 40 44',
    role: 'img',
    'aria-label': '冠军 · 1',
  });
  // The supplied ribbon behind the crest, inked in the crown's own gold so the
  // winner never shares the runner-up's silver (R4a) — same path, own alloy.
  mark.append(
    svg('path', {
      d: 'm11 27-3 14 7-3 4 5 3-14m-1 0 4 14 4-5 7 3-5-14',
      fill: '#e9b648',
      stroke: '#a66b13',
      'stroke-width': '.7',
      'stroke-linejoin': 'round',
    }),
  );
  // The crest takes the coin's slot (scaled 1.4, centred on x=20), so the crown —
  // authored on this same canvas — rides its top edge and the ribbon hangs below.
  const crest = svg('g', { transform: 'translate(3.2 -0.96) scale(1.4)' });
  crest.append(
    svg('path', { d: 'M12 6.4 21.2 9.4v7.6c0 4.5-3.9 7.6-9.2 9-5.3-1.4-9.2-4.5-9.2-9V9.4Z', class: 'analytics-mark-shield' }),
    svg('path', { d: 'M12 9.4 18.4 11.4v5.2c0 3-2.6 5.2-6.4 6.2-3.8-1-6.4-3.2-6.4-6.2v-5.2Z', class: 'analytics-mark-plate' }),
  );
  // The winner's numeral is stroked like the #2/#3 digits — same weight and round
  // joins — but inked in the crest's brown gold, so it reads on the gold shield.
  // It sits on the outer canvas (like those digits), not inside the scaled crest.
  // The digit's ink runs y 14.5→28.5 (12 + the 2-wide round caps), so its centre
  // lands on 21.5 — the plate's own visual centre (12.2→31, area centroid 21.2,
  // box centre 21.6). Authored 2.5 lower it hung below the plate, leaving a gap
  // under the crown; the numeral is centred, not dropped to a baseline.
  const numeral = svg('g', {
    fill: 'none',
    stroke: '#a66b13',
    'stroke-width': '2',
    'stroke-linecap': 'round',
    'stroke-linejoin': 'round',
  });
  numeral.append(svg('path', { d: 'm17 18.5 3-3v12m-3 0h6' }));
  mark.append(
    crest,
    numeral,
    svg('path', {
      d: 'm12 10-2-7 6 3 4-5 4 5 6-3-2 7Z',
      fill: '#e9b648',
      stroke: '#a66b13',
      'stroke-width': '0.8',
      'stroke-linejoin': 'round',
    }),
  );
  return mark;
}

function podiumSlot(row, i, ctx) {
  const text = rankText(row, i, ctx);
  const slot = el('li', 'analytics-podium-slot');
  slot.dataset.tier = String(i + 1);
  if (row.estimated) slot.dataset.estimated = '';
  slot.setAttribute('aria-label', text.aria);
  slot.title = `${text.tip ? `${text.tip} · ` : ''}${text.name} · ${text.ratio} · 占 ${text.pct}`;
  const head = el('span', 'analytics-podium-head');
  head.append(rankAvatar(text.name, row.key));
  const mark = el('span', 'analytics-podium-mark');
  mark.append(podiumMark(i + 1));
  head.append(mark);
  // Compact stack: crown/medal for the rank, number as the headline, share
  // under it — no filled pedestal, so the block only appears in the top three.
  const body = el('span', 'analytics-podium-body');
  body.append(
    el('span', 'analytics-podium-name', text.name),
    el('b', 'analytics-podium-value', text.amount),
    el('small', 'analytics-podium-share', text.pct),
  );
  slot.append(head, body);
  return slot;
}

function rankItem(row, i, ctx) {
  const text = rankText(row, i, ctx);
  const item = el('li', 'analytics-rank-item');
  if (row.estimated) item.dataset.estimated = '';
  // Without a podium the first three rows carry the tier colour instead (R8).
  if (!ctx.podium && ctx.tiered && i < PODIUM_MAX) item.dataset.tier = String(i + 1);
  item.setAttribute('aria-label', text.aria);
  item.title = `${text.tip ? `${text.tip} · ` : ''}${text.name} · ${text.ratio} · 占 ${text.pct}`;
  const bar = el('span', 'analytics-rank-bar');
  bar.setAttribute('aria-hidden', 'true');
  const fill = el('i', 'analytics-rank-fill');
  fill.style.setProperty('--t', String(ctx.max > 0 ? row.value / ctx.max : 0));
  bar.append(fill);
  const parts = [];
  if (ctx.photos) {
    item.dataset.avatar = '';
    parts.push(rankAvatar(text.name, row.key));
  }
  parts.push(
    el('span', 'analytics-rank-idx', `${i + 1}`),
    el('span', 'analytics-rank-name', text.name),
    el('span', 'analytics-rank-value', text.amount),
    bar,
    el('span', 'analytics-rank-share', text.pct),
  );
  item.append(...parts);
  return item;
}

// ---------- ④ 观众 ----------
function audienceTiles(t, { sessions = null, summarizedSub = '' } = {}) {
  const tiles = el('div', 'analytics-stats');
  tiles.setAttribute('aria-label', '观众汇总');
  const pendingSub = biliStateLabel(t.state);
  const add = (name, value, unit, sub) => {
    const tile = el('div', 'analytics-stat');
    tile.append(el('span', 'analytics-stat-name', name), valueWithUnit('analytics-stat-value', value, unit), el('span', 'analytics-stat-sub', sub || ''));
    tiles.append(tile);
  };
  add('在线峰值', orDash(t.online_peak), '人', '');
  const watchedSub = [watchedSourceLabel(t.watched_source), pendingSub].filter(Boolean).join(' · ');
  add('看过人数', orDash(t.watched), '人', watchedSub || summarizedSub);
  add('弹幕', orDash(t.danmu), '条', pendingSub);
  add('新增粉丝', orDash(t.add_fans), '人', pendingSub);
  void sessions;
  return tiles;
}
function selectedBroadcast() {
  const id = $('analytics-aud-session')?.value;
  if (!id) return null;
  return broadcastGroups(view.sessions).find(b => b.id === id) || null;
}
function renderAudience(stats, r) {
  const key = rangeKey(r);
  const select = $('analytics-aud-session');
  // 场次 must belong to this range before the panel claims anything (R5): a
  // stats-before-sessions paint keeps the current contents (or the loading line)
  // instead of blanking the audience panel.
  if (view.sessionsKey !== key) return;
  const keep = select.value;
  // One paint per distinct input set; the chosen 场次 is part of it, so picking
  // another 场次 always repaints (R3).
  if (!paintChanged('audience', key, [stats, view.sessions, view.summaryKey === key ? view.summary : null, keep])) return;
  const broadcasts = broadcastGroups(view.sessions);
  const summary = view.summaryKey === key ? view.summary : null;
  select.replaceChildren(new Option('本范围合计', ''));
  for (const b of broadcasts) {
    // 10-17 20:00 频道甲 频道乙 — every channel this broadcast carried.
    const who = b.channels.join(' ') || DASH;
    select.append(new Option(`${formatAbsolute(b.started_at)} ${who}`, b.id));
  }
  select.value = broadcasts.some(b => b.id === keep) ? keep : '';
  syncDetailButton();
  if (!broadcasts.length && !stats?.ts?.length && !(summary?.kpis?.live_secs > 0)) return setEmpty('audience', '此时间范围内没有转播。', thirtyDaysButton());
  let totals = null;
  let sub = '';
  const chosen = broadcasts.find(b => b.id === select.value);
  if (chosen) totals = chosen.bili;
  else if (summary) {
    totals = rangeAudience(summary.kpis);
    sub = '本范围合计';
  }
  const children = [];
  if (totals) children.push(audienceTiles(totals, { summarizedSub: sub }));
  const online = stats?.series?.online;
  const watched = stats?.series?.watched;
  if (stats?.ts?.length && (online || watched)) {
    const caption = `${calendarRangeLabel(r.from, r.to)} · ${precisionLine(stats)}`;
    const broadcastBand = chosen ? { from: chosen.started_at, to: chosen.ended_at ?? r.to } : null;
    children.push(chartFigure('audience', caption, stats, [
      { key: 'online', label: '在线', tone: '--brand' },
      { key: 'watched', label: '看过（累计）', tone: '--teal' },
    ], r.to - r.from, `在线峰值 ${orDash(totals?.online_peak)}，看过人数 ${orDash(totals?.watched)}。`, [], broadcastBand));
  } else if (totals && (totals.state === 'none' || !Number.isFinite(totals.online_peak))) {
    children.push(el('p', 'empty-state', '此时间范围内没有 B 站观众数据。'));
  }
  // 摘要 not landed and no samples either: nothing truthful to draw yet.
  if (!children.length) return;
  children.push(el('small', 'settings-help-text', AUDIENCE_HINT));
  setBody('audience', ...children);
  markLoaded('audience');
  mountPendingCharts(bodyOf('audience'));
}

function paintSessionPage() {
  const page = view.sessionsPage;
  const busy = !page || page.loading || $('analytics-refresh-btn').disabled;
  $('analytics-session-prev').disabled = busy || !page.previous.length;
  $('analytics-session-next').disabled = busy || !page.next || page.missing;
  const records = $('analytics-detail-records');
  records.disabled = busy || !view.sessions.length;
  $('analytics-detail-pagination').setAttribute('aria-busy', String(busy));
  $('analytics-session-page-note').textContent = !page ? '正在读取场次…'
    : page.loading ? '正在读取记录…'
    : page.error || `第 ${page.previous.length + 1} 页 · ${view.sessions.length} 条记录${page.missing ? ' · 部分节点缺失' : page.next ? ' · 尚有更多' : ' · 已到末页'}`;
}
function failSessionPage() {
  const page = view.sessionsPage;
  view.sessionsPage = {
    cursor: null, next: null, previous: [], missing: false,
    ...page,
    loading: false,
    error: page ? '场次刷新失败，显示缓存记录。' : '场次暂不可用，请重试统计。',
  };
  paintSessionPage();
}
async function loadSessionPage(direction) {
  const page = view.sessionsPage;
  const context = detailState;
  if (!page || page.loading || !context || context.mode !== 'range' || !$('analytics-detail').open || direction === 'next' && page.missing) return;
  const cursor = direction === 'next' ? page.next : page.previous.at(-1);
  if (cursor === undefined || direction === 'next' && !cursor) return;
  const epoch = generation;
  sessionPageController?.abort();
  const controller = sessionPageController = new AbortController();
  page.loading = true;
  page.error = '';
  paintSessionPage();
  try {
    const data = await history('sessions', { from: view.range.from, to: view.range.to, limit: 50, ...(cursor ? { cursor } : {}), ...scopeParam() }, { signal: controller.signal });
    if (!mounted || epoch !== generation || page !== view.sessionsPage || context !== detailState || !$('analytics-detail').open || controller.signal.aborted) return;
    if (direction === 'next') page.previous.push(page.cursor);
    else page.previous.pop();
    page.cursor = cursor;
    page.next = data?.next_cursor || null;
    page.missing = Boolean(data?.missing_nodes?.length);
    view.sessions = data?.items || [];
    view.sessionsKey = rangeKey(view.range);
    renderStrips(view.sessions, view.range, view.summary?.coverage?.from);
    renderDurationRank(view.range);
    renderAudience(view.stats, view.range);
    applyMissing(data?.missing_nodes);
    applyRetention(data);
    renderRangeDetail();
  } catch (error) {
    if (epoch === generation && context === detailState && sessionPageController === controller && !controller.signal.aborted && error?.name !== 'AbortError') page.error = `记录读取失败，可重试。${errorText(error)}`;
  } finally {
    if (sessionPageController === controller) {
      sessionPageController = null;
      if (epoch === generation && page === view.sessionsPage && context === detailState) { page.loading = false; paintSessionPage(); }
    }
  }
}

function syncDetailButton() {
  const button = $('analytics-aud-detail');
  if (button) {
    button.hidden = !view.sessions.length && !view.sessionsPage?.previous?.length && !view.sessionsPage?.next;
    button.textContent = !selectedBroadcast() || view.sessionsPage?.cursor || view.sessionsPage?.next || view.sessionsPage?.missing ? '查看已加载记录' : '查看本场详情';
  }
}

// ---------- uPlot ----------
function cssVar(name) {
  return getComputedStyle(root || document.documentElement).getPropertyValue(name).trim();
}
function mix(color, alpha) {
  return `color-mix(in srgb, ${color} ${Math.round(alpha * 100)}%, transparent)`;
}
// Same panel, same span, same series, same marks: only the samples differ, so
// the figure can be repainted in place (R3).
// Only what the uPlot options bake in has to match; the band, the marks, the
// caption and the data are all repainted in place (R3, R6).
function sameChartShape(old, next) {
  return old.id === next.id
    && old.span === next.span
    && old.series.length === next.series.length;
}
function chartFigure(id, caption, stats, series, span, summary, marks = [], broadcastBand = null) {
  const spec = { id, stats, series, span, marks, broadcastBand };
  const prior = figures.get(id);
  const host = prior?.querySelector('.analytics-uplot');
  if (host?._spec && sameChartShape(host._spec, spec)) {
    const cap = prior.querySelector('.analytics-caption');
    if (cap) cap.replaceChildren(document.createTextNode(caption), chartLegend(series, marks, broadcastBand));
    const sr = prior.querySelector('.sr-only');
    if (sr) sr.textContent = summary;
    paintChartCoverage(prior, stats);
    setChartData(host, spec);
    return prior;
  }
  const fig = el('figure', 'analytics-chart analytics-section');
  const cap = el('figcaption', 'analytics-caption', caption);
  cap.id = `analytics-${id}-cap`;
  cap.append(chartLegend(series, marks, broadcastBand));
  const fresh = el('div', 'analytics-uplot');
  fresh.id = `analytics-${id}-chart`;
  fresh.tabIndex = 0;
  fresh.setAttribute('role', 'img');
  fresh.setAttribute('aria-labelledby', cap.id);
  const sr = el('p', 'sr-only', summary);
  sr.id = `analytics-${id}-sum`;
  fresh.setAttribute('aria-describedby', sr.id);
  const live = el('p', 'analytics-caption analytics-chart-readout');
  live.setAttribute('aria-live', 'polite');
  fresh._pending = { ...spec, live };
  fig.append(cap, fresh, sr, live);
  if (id === 'audience' || id === 'quality') {
    const interval = el('button', 'btn-secondary compact-btn analytics-interval-open', '查看所选时间段');
    interval.type = 'button';
    interval.hidden = true;
    interval.addEventListener('click', () => {
      if (fresh._interval) drillRange(fresh._interval, interval.id);
    });
    interval.id = `analytics-${id}-interval`;
    fig.append(interval);
    fresh._intervalButton = interval;
  }
  paintChartCoverage(fig, stats);
  figures.set(id, fig);
  return fig;
}
function paintChartCoverage(figure, stats) {
  const effective = stats?.effective_range;
  const requested = stats?.requested_range;
  let note = figure.querySelector('.analytics-effective-range');
  const differs = [effective?.from, effective?.to, requested?.from, requested?.to].every(Number.isFinite)
    && (effective.from !== requested.from || effective.to !== requested.to);
  if (!differs) { note?.remove(); return; }
  if (!note) {
    note = el('p', 'settings-help-text analytics-effective-range');
    figure.append(note);
  }
  note.textContent = `图表汇总覆盖：${calendarRangeLabel(effective.from, effective.to)}。所选范围保持 ${calendarRangeLabel(requested.from, requested.to)}，事件与请求按所选范围查询。`;
}
function chartReadout(spec, index) {
  const timestamp = spec?.stats?.ts?.[index];
  if (!Number.isFinite(timestamp) || !spec.live) return;
  const start = Math.max(timestamp, spec.stats.effective_range?.from ?? timestamp);
  const step = spec.stats.step;
  const end = Number.isSafeInteger(step) && step > 0 ? Math.min(timestamp + step, spec.stats.effective_range?.to ?? timestamp + step) : null;
  const time = end > start ? calendarRangeLabel(start, end) : `${calendarDate(start)} ${formatClockShort(start)}`;
  spec.live.textContent = `${time}：${spec.series.map(series => {
    const values = spec.stats.series?.[series.key];
    const bounds = Number.isFinite(values?.min?.[index]) && Number.isFinite(values?.max?.[index]) ? `（最小 ${orDash(values.min[index])}，最大 ${orDash(values.max[index])}）` : '';
    return `${series.label} 均值 ${orDash(values?.mean?.[index])}${bounds}`;
  }).join('；')}`;
}
function selectChartInterval(host, chart) {
  if (!host._intervalButton || !view.range) return;
  const from = Math.max(view.range.from, Math.ceil(chart.scales.x.min));
  const to = Math.min(view.range.to, Math.floor(chart.scales.x.max));
  const selected = to > from && (from > view.range.from || to < view.range.to);
  host._interval = selected ? { from, to } : null;
  host._intervalButton.hidden = !selected;
  host._intervalButton.title = selected ? calendarRangeLabel(from, to) : '';
}
// A 段 switch is a gap in the samples, so mark it with one dashed warn line.
// The word lives in the figure legend, not on every line: a label per mark
// collides with the series as soon as the night had more than one switch.
function drawInterrupts(u, marks) {
  if (!marks?.length) return;
  const { ctx, bbox } = u;
  const top = bbox.top;
  const bottom = bbox.top + bbox.height;
  const left = bbox.left;
  const right = bbox.left + bbox.width;
  const color = cssVar('--warn') || '#d69a00';
  ctx.save();
  ctx.strokeStyle = color;
  ctx.fillStyle = color;
  ctx.lineWidth = 1.5;
  ctx.setLineDash([4, 3]);
  for (const t of marks) {
    const x = Math.round(plotX(u, t)) + 0.5;
    if (!Number.isFinite(x) || x < left || x > right) continue;
    ctx.beginPath();
    ctx.moveTo(x, top);
    ctx.lineTo(x, bottom);
    ctx.stroke();
  }
  ctx.restore();
}
// When a specific broadcast is selected, fill a subtle theme-token background
// band covering the broadcast's time range (and all its segments).
function drawBroadcastBand(u, band) {
  if (!band) return;
  const span = bandRange(band.from, band.to, u.bbox, t => plotX(u, t));
  if (!span) return;
  const { ctx, bbox } = u;
  ctx.save();
  ctx.fillStyle = mix(cssVar('--brand') || '#00a1d6', 0.1);
  ctx.fillRect(span.left, bbox.top, span.right - span.left, bbox.height);
  ctx.restore();
}
// Every figure names its series once, in the caption row: the line colour is
// the only cue inside the plot, and a 场 switch adds one dashed 中断 entry.
function chartLegend(series, marks, broadcastBand = null) {
  const legend = el('span', 'analytics-chart-legend');
  for (const s of series) {
    const item = el('span', 'analytics-legend-item');
    const swatch = el('span', s.band ? 'analytics-legend-line analytics-legend-band' : 'analytics-legend-line');
    swatch.style.background = cssVar(s.tone) || cssVar('--brand');
    item.append(swatch, el('span', '', s.label));
    legend.append(item);
  }
  if (broadcastBand) {
    const item = el('span', 'analytics-legend-item');
    item.append(el('span', 'analytics-legend-band-fill'), el('span', '', '本场'));
    legend.append(item);
  }
  if (marks?.length) {
    const item = el('span', 'analytics-legend-item');
    item.append(el('span', 'analytics-legend-mark'), el('span', '', '中断'));
    legend.append(item);
  }
  return legend;
}
function mountPendingCharts(container) {
  if (!container) return;
  for (const host of container.querySelectorAll('.analytics-uplot')) {
    if (host._pending) mountChart(host, host._pending);
  }
}
function uplotOptions(series, span, width, host) {
  const font = `11px ${cssVar('--font-sans') || 'sans-serif'}`;
  const axis = { stroke: cssVar('--text-mute'), grid: { stroke: cssVar('--line'), width: 1 }, ticks: { stroke: cssVar('--line') }, font };
  const timeFmt = (plot, splits) => {
    const visibleSpan = plot.scales?.x?.max - plot.scales?.x?.min || span;
    let previous = '';
    return splits.map(timestamp => {
      const label = visibleSpan <= DAY ? formatClockShort(timestamp) : visibleSpan > 90 * DAY ? calendarDate(timestamp).slice(0, 7) : formatMonthDay(timestamp);
      const repeated = label === previous;
      previous = label;
      return repeated ? '' : label;
    });
  };
  const scales = { x: { time: true } };
  const uSeries = [{}];
  const bands = [];
  const axes = [{ ...axis, values: timeFmt, space: 80 }];
  series.forEach((s, index) => {
    const color = cssVar(s.tone) || cssVar('--brand');
    const scale = index === 0 ? 'y' : `y${index}`;
    scales[scale] = {};
    axes.push({ ...axis, scale, side: index === 0 ? 3 : 1, size: 56, grid: index === 0 ? axis.grid : { show: false },
      values: (u, splits) => splits.map(v => formatCount(v)) });
    uSeries.push({ label: s.label, scale, stroke: color, width: 1.5,
      points: { show: false, size: 4, fill: color, filter: (u, i) => isolatedPointIndices(u.data[i]) },
      spanGaps: false });
    if (s.band) {
      uSeries.push({ label: `${s.label} 最小`, scale, stroke: 'transparent', points: { show: false } });
      uSeries.push({ label: `${s.label} 最大`, scale, stroke: 'transparent', points: { show: false } });
      bands.push({ series: [uSeries.length - 1, uSeries.length - 2], fill: mix(color, 0.18) });
    }
  });
  return {
    width, height: 180, legend: { show: false }, cursor: { drag: { x: true, y: false } },
    scales, axes, series: uSeries, bands,
    // Both hooks read the host's current spec, so a repaint can retarget the
    // 场次 band without rebuilding the chart (and flashing the panel).
    // drawClear runs before the grid and the series, so the band can only sit
    // under the data lines; the 中断 marks belong on top of them.
    hooks: {
      drawClear: [u => drawBroadcastBand(u, host._spec?.broadcastBand ?? null)],
      draw: [u => drawInterrupts(u, host._spec?.marks)],
      setCursor: [plot => chartReadout(host._spec, plot.cursor.idx)],
      setSelect: [plot => { if (plot.select.width > 0) host._selectedInterval = true; }],
      setScale: [(plot, scale) => { if (scale === 'x' && host._selectedInterval) selectChartInterval(host, plot); }],
    },
  };
}
function chartData({ stats, series }) {
  const data = [stats.ts];
  for (const s of series) {
    const col = stats.series?.[s.key] || {};
    data.push(col.mean || stats.ts.map(() => null));
    if (s.band) data.push(col.min || stats.ts.map(() => null), col.max || stats.ts.map(() => null));
  }
  return data;
}
// Arrow keys walk the samples. The handler reads the host's current spec, so an
// in-place repaint needs no rebind and no second closure over the old payload.
function bindChartKeys(host) {
  let announce = 0;
  host.onkeydown = event => {
    const spec = host._spec;
    const chart = charts.get(host)?.chart;
    const step = event.key === 'ArrowRight' ? 1 : event.key === 'ArrowLeft' ? -1 : 0;
    if (!step || !chart || !spec?.stats?.ts?.length) return;
    event.preventDefault();
    const idx = Math.max(0, Math.min(spec.stats.ts.length - 1, (chart.cursor.idx ?? -1) + step));
    chart.setCursor({ left: chart.valToPos(spec.stats.ts[idx], 'x'), top: 10 });
    clearTimeout(announce);
    announce = setTimeout(() => {
      chartReadout(spec, idx);
    }, 250);
  };
}
// In-place repaint: the mounted instance keeps its options, its ResizeObserver
// and its keyboard handler; only the data and the spec move (R3).
function setChartData(host, spec) {
  const entry = charts.get(host);
  const next = { ...spec, live: host._spec?.live || null };
  host._selectedInterval = false;
  if (host._intervalButton) host._intervalButton.hidden = true;
  host._spec = next;
  if (!entry) {
    host._pending = next;
    return;
  }
  entry.spec = next;
  entry.chart.setData(chartData(next));
  if (next.live) next.live.textContent = '';
}
function mountChart(host, spec) {
  destroyChart(host);
  const { series, span } = spec;
  // The draw hooks read host._spec, and uPlot draws inside its constructor.
  host._spec = spec;
  const chart = new uPlot(uplotOptions(series, span, Math.max(240, host.clientWidth || 480), host), chartData(spec), host);
  for (const canvas of host.querySelectorAll('canvas')) canvas.setAttribute('aria-hidden', 'true');
  let frame = 0;
  const resize = new ResizeObserver(() => {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(() => { if (host.clientWidth) chart.setSize({ width: host.clientWidth, height: 180 }); });
  });
  resize.observe(host);
  charts.set(host, { chart, resize, spec });
  bindChartKeys(host);
  host._pending = null;
}
function destroyChart(host) {
  const entry = charts.get(host);
  if (entry) {
    entry.chart.destroy();
    entry.resize.disconnect();
    charts.delete(host);
  }
  // A destroyed host must not be reused by chartFigure.
  for (const [id, fig] of figures) if (fig.contains(host)) figures.delete(id);
}
function destroyChartsIn(container) {
  for (const host of [...charts.keys()]) if (container.contains(host)) destroyChart(host);
}
function destroyAllCharts() {
  for (const host of [...charts.keys()]) destroyChart(host);
  // The signature map and the figure cache hold whole payloads: drop them so a
  // closed view does not keep them reachable.
  figures.clear();
  painted.clear();
}
function rebuildCharts() {
  const specs = [...charts].map(([host, entry]) => [host, entry.spec]);
  destroyAllCharts();
  for (const [host, spec] of specs) {
    if (host.isConnected) mountChart(host, spec);
  }
}

// ---------- 5 推流质量 ----------
function renderQualityRange(stats, r) {
  // Same samples for the same range: keep the plot as it is (R3).
  if (!paintChanged('quality', rangeKey(r), [stats])) return;
  $('analytics-quality-sub').textContent = precisionLine(stats);
  if (!stats?.ts?.length || !stats.series?.bitrate) return setEmpty('quality', '此时间范围内没有推流采样。');
  const fig = chartFigure('quality', `${calendarRangeLabel(r.from, r.to)} · ${precisionLine(stats)}`, stats, [
    { key: 'bitrate', label: '码率 (kbps)', tone: '--brand', band: true },
    { key: 'fps', label: '帧率', tone: '--teal' },
  ], r.to - r.from, '本范围推流码率与帧率，最小–最大值以浅色带显示。');
  setBody('quality', fig, el('small', 'settings-help-text', '丢帧（ffmpeg drop=）尚未采集。'));
  markLoaded('quality');
  mountPendingCharts(bodyOf('quality'));
}
async function refreshLive() {
  if (!mounted || analyticsSection !== 'relay' || prefs.quality !== 'live' || hoverPause || liveInFlight || !deps.isDashboardVisible()) return;
  liveInFlight = true;
  try {
    const result = await deps.getJson('/api/network-status');
    if (!mounted || analyticsSection !== 'relay' || prefs.quality !== 'live') return;
    renderLive(result?.data || {});
  } catch (error) {
    if (mounted && analyticsSection === 'relay') setError('quality', error);
  } finally { liveInFlight = false; }
}
function renderLive(n) {
  $('analytics-quality-sub').textContent = hoverPause ? '已暂停（移开鼠标后继续）' : '最近 60 秒 · 悬停时暂停';
  if (!n.ffmpeg_running) return setEmpty('quality', '当前没有转播。开始转播后显示实时码率、帧率和速度。');
  const rows = el('div', 'analytics-sparks');
  const hist = Array.isArray(n.stream_bitrate_history) ? n.stream_bitrate_history.slice(-60) : [];
  const row = (label, values, tone, value) => {
    const line = el('div', 'analytics-spark-row');
    const s = svg('svg', { class: 'analytics-spark', viewBox: '0 0 300 36', preserveAspectRatio: 'none', 'aria-hidden': 'true' });
    s.dataset.tone = tone;
    const d = sparkPath(values, 0, null, 300, 36);
    if (d) s.append(svg('path', { d }));
    line.append(el('span', '', label), s, el('span', 'analytics-spark-value', value));
    rows.append(line);
  };
  row('码率', hist, 'brand', deps.formatNetworkRate(n.stream_bitrate_kbps));
  row('帧率', [], 'teal', deps.formatFps(n.stream_fps));
  row('速度', [], 'ok', deps.formatSpeedRatio(n.stream_speed));
  setBody('quality', rows, el('small', 'settings-help-text', '来自 ffmpeg 实时统计，停止推流后清空。'));
}
function startLive() {
  clearInterval(liveTimer);
  liveTimer = 0;
  if (mounted && analyticsSection === 'relay' && prefs.quality === 'live') {
    refreshLive();
    liveTimer = setInterval(refreshLive, 1000);
  }
}

// ---------- 6 推流可靠性 ----------
function renderReliability(summary) {
  // Keyed by the range the summary was fetched for (R3/R5).
  if (!paintChanged('reliability', view.summaryKey, [summary])) return;
  const rel = summary?.reliability;
  const k = summary?.kpis || {};
  if (!rel || !(rel.clean + rel.counted_failures + rel.planned > 0)) return setEmpty('reliability', '暂无推流会话。转播结束后显示成功率和故障原因。');
  const arcs = ringArcs(rel.clean, rel.counted_failures, 2 * Math.PI * 52);
  const ring = svg('svg', { class: 'analytics-ring', viewBox: '0 0 128 128', role: 'img', 'aria-label': `成功率 ${formatPercent(arcs.rate)}` });
  ring.append(
    svg('circle', { class: 'ring-track', cx: 64, cy: 64, r: 52 }),
    svg('circle', { class: 'ring-ok', cx: 64, cy: 64, r: 52, 'stroke-dasharray': arcs.ok, transform: 'rotate(-90 64 64)' }),
    svg('circle', { class: 'ring-fail', cx: 64, cy: 64, r: 52, 'stroke-dasharray': arcs.fail, 'stroke-dashoffset': arcs.failOffset, transform: 'rotate(-90 64 64)' }),
  );
  const t = svg('text', { x: 64, y: 66 });
  t.textContent = formatPercent(arcs.rate);
  const sub = svg('text', { x: 64, y: 84, class: 'ring-sub' });
  sub.textContent = `${formatCount(rel.clean + rel.counted_failures)} 个会话`;
  ring.append(t, sub);
  const meta = el('dl', 'cluster-node-meta');
  for (const [label, value] of [['正常结束', formatCount(rel.clean)], ['异常退出', formatCount(rel.counted_failures)], ['计划内重启', formatCount(rel.planned)], ['平均恢复', k.recover_secs_avg == null ? DASH : `${formatCount(k.recover_secs_avg)} 秒`]]) {
    const row = el('div', 'cluster-node-meta-row');
    row.append(el('dt', '', label), el('dd', '', value));
    meta.append(row);
  }
  const rate = el('div', 'analytics-rate');
  rate.append(ring, meta);
  const children = [rate];
  const reasons = Array.isArray(rel.reasons) ? rel.reasons : [];
  const folded = reasonRows(reasons);
  if (!folded.items.length) children.push(el('p', 'analytics-caption analytics-section', '故障原因'), el('p', 'empty-state', '此时间范围内没有故障。'));
  else {
    const list = el('ol', 'analytics-hbars');
    for (const reason of folded.items) {
      const li = el('li', 'analytics-hbar');
      li.setAttribute('aria-label', `${reason.label} ${formatCount(reason.count)} 次，占异常退出的 ${formatPercent(reason.share)}`);
      const track = el('span', 'analytics-hbar-track');
      track.setAttribute('aria-hidden', 'true');
      const fill = el('span', 'analytics-hbar-fill');
      // The bar is the share of 异常退出, so it reads on the same scale as the
      // printed percentage instead of being normalised to the top reason.
      fill.style.width = `${reason.share * 100}%`;
      if (reason.tail) {
        li.dataset.tail = '';
        fill.style.setProperty('--swatch', 'var(--text-mute)');
      }
      track.append(fill);
      li.append(el('span', 'analytics-hbar-label', reason.label), track, el('span', 'analytics-hbar-count', `${formatCount(reason.count)} 次 · ${formatPercent(reason.share)}`));
      list.append(li);
    }
    children.push(el('p', 'analytics-caption analytics-section', `故障原因 · 共 ${formatCount(folded.total)} 次异常退出`), list);
  }
  setBody('reliability', ...children);
  markLoaded('reliability');
}

// ---------- 7 开播日历 ----------
function renderCalendar(summary) {
  if (!paintChanged('calendar', view.summaryKey, [summary, calendarSelection])) return;
  const allDays = (Array.isArray(summary?.calendar) ? summary.calendar : []).map(day => ({ ...day, date: calendarDate(day.day, view.tzOffsetMin) }));
  if (!allDays.length) return setEmpty('calendar', '此时间范围内没有日历记录。');
  const navigation = calendarNavigation(allDays, calendarSelection, (selection, focusId) => {
    calendarSelection = selection;
    renderCalendar(summary);
    $(focusId)?.focus({ preventScroll: true });
  }, { prefix: 'analytics-calendar' });
  const days = navigation.window.days;
  calendarSelection = { year: navigation.window.year, month: navigation.window.month };
  $('analytics-calendar-sub').textContent = `${days[0].date} ～ ${days.at(-1).date} · 每日推流时长`;
  const coverage = summary?.coverage?.from;
  const pad = (new Date(`${days[0].date}T00:00:00Z`).getUTCDay() + 6) % 7;
  const grid = el('div', 'analytics-heatmap');
  grid.style.setProperty('--weeks', String(Math.ceil((days.length + pad) / 7)));
  for (const label of ['一', '', '三', '', '五', '', '日']) grid.append(el('span', 'analytics-heat-day', label));
  for (let i = 0; i < pad; i++) grid.append(el('span'));
  for (const d of days) {
    const cell = el('button', 'analytics-heat');
    cell.type = 'button';
    cell.id = `analytics-calendar-day-${d.date}`;
    cell.dataset.day = d.date;
    const gap = Number.isFinite(coverage) && d.day + DAY <= coverage;
    const heat = streamHeat(d.live_secs);
    if (gap) cell.dataset.gap = '';
    else if (heat > 0) {
      cell.dataset.on = '';
      cell.style.backgroundColor = spectrumColor(heat);
    }
    if (d.failures > 0) cell.dataset.fail = '';
    const partial = d.day < view.range.from || d.day + DAY > view.range.to;
    cell.title = `${d.date} · ${gap ? '未记录' : `${formatHours(d.live_secs)} 小时`}${d.failures > 0 ? ` · 异常 ${d.failures} 次` : ''}${partial ? ' · 部分日' : ''}`;
    cell.setAttribute('aria-label', `${cell.title} · 查看当日场次`);
    cell.addEventListener('click', () => drillCalendarDay(d, cell.id));
    grid.append(cell);
  }
  bindCalendarKeys(grid);
  const wrap = el('div', 'analytics-heatmap-wrap');
  wrap.append(grid);
  const legend = el('ul', 'analytics-legend');
  const scaleItem = el('li');
  const scale = el('span', 'analytics-heat-scale');
  scale.title = '当天推流时长，从 0 小时到 24 小时';
  scaleItem.append(document.createTextNode('0 小时'), scale, document.createTextNode('24 小时'));
  legend.append(scaleItem);
  for (const [label, attrs] of [['有异常', { fail: '' }], ['未记录', { gap: '' }]]) {
    const li = el('li');
    const sw = el('span', 'analytics-heat');
    Object.assign(sw.dataset, attrs);
    li.append(sw, document.createTextNode(label));
    legend.append(li);
  }
  const fig = el('figure', 'analytics-chart');
  // One accessible summary for the whole figure, on the tab stop (R2).
  fig.setAttribute('tabindex', '0');
  fig.setAttribute('role', 'group');
  fig.setAttribute('aria-label', calendarFigureSummary(days, pad));
  fig.append(wrap, legend);
  const details = el('details', 'usage-data disclosure-panel disclosure-panel--detail');
  details.append(el('summary', '', '查看每日数据表'));
  const table = el('table', 'analytics-table');
  const head = el('tr');
  for (const title of ['日期', '推流时长', '异常']) head.append(el('th', '', title));
  const thead = el('thead');
  thead.append(head);
  const tbody = el('tbody');
  for (const day of days) {
    const row = el('tr');
    const date = el('td');
    const choice = el('button', 'btn-ghost compact-btn', day.date);
    choice.type = 'button';
    choice.id = `analytics-calendar-table-${day.date}`;
    choice.addEventListener('click', () => drillCalendarDay(day, choice.id));
    date.append(choice);
    const gap = Number.isFinite(coverage) && day.day + DAY <= coverage;
    row.append(date, el('td', '', gap ? '未记录' : `${formatHours(day.live_secs)} 小时`), el('td', '', gap ? DASH : orDash(day.failures)));
    tbody.append(row);
  }
  table.append(thead, tbody);
  const tableScroll = el('div', 'analytics-calendar-table-scroll');
  tableScroll.tabIndex = 0;
  tableScroll.setAttribute('role', 'region');
  tableScroll.setAttribute('aria-label', '每日推流数据');
  tableScroll.append(table);
  details.append(tableScroll);
  setBody('calendar', navigation.node, fig, details);
  markLoaded('calendar');
}
async function drillRange(interval, focusId) {
  const from = Math.max(view.range.from, interval.from);
  const to = Math.min(view.range.to, interval.to);
  if (!(to > from)) return;
  rangeReturns.push({ range: { ...view.range, fixed: true }, scope: prefs.scope, eventFilter: view.eventFilter, eventWindow: view.eventWindow,
    calendar: { ...calendarSelection }, scroll: window.scrollY, focusId,
    tableOpen: Boolean(bodyOf('calendar')?.querySelector(':scope > details')?.open),
    tableScroll: bodyOf('calendar')?.querySelector('.analytics-calendar-table-scroll')?.scrollTop || 0 });
  if (rangeReturns.length > 8) rangeReturns.shift();
  const pending = selectRange({ preset: 'custom', from, to }, true);
  const epoch = generation;
  await pending;
  if (!mounted || epoch !== generation) return;
  $('analytics-aud-session')?.focus({ preventScroll: true });
  moduleEl('audience')?.scrollIntoView({ block: 'start' });
}
function drillCalendarDay(day, focusId) {
  return drillRange({ from: day.day, to: day.day + DAY }, focusId);
}
async function restoreRange() {
  const snapshot = rangeReturns.pop();
  if (!snapshot) return;
  prefs.range = snapshot.range;
  prefs.scope = snapshot.scope;
  view.eventFilter = snapshot.eventFilter;
  view.eventWindow = snapshot.eventWindow || 'recent';
  calendarSelection = snapshot.calendar;
  $('analytics-event-filter').value = snapshot.eventFilter;
  $('analytics-event-window').value = view.eventWindow;
  $('analytics-scope').value = snapshot.scope;
  writePref('analyticsRange', prefs.range);
  writePref('analyticsScope', prefs.scope);
  syncRangeControls();
  const pending = refresh();
  const epoch = generation;
  await pending;
  if (!mounted || epoch !== generation) return;
  const table = bodyOf('calendar')?.querySelector(':scope > details');
  if (table) table.open = snapshot.tableOpen;
  const tableScroll = bodyOf('calendar')?.querySelector('.analytics-calendar-table-scroll');
  if (tableScroll) tableScroll.scrollTop = snapshot.tableScroll;
  $(snapshot.focusId)?.focus({ preventScroll: true });
  window.scrollTo({ top: snapshot.scroll, behavior: 'instant' });
}

// ---------- 8 节点对比 ----------
function renderNodes(summary) {
  const nodes = Array.isArray(summary?.per_node) ? summary.per_node : [];
  const nodeIds = view.status?.cluster_nodes || nodes.map(n => n.node_id);
  const cluster = nodeIds.length > 1;
  // A persisted scope naming a node the current status does not list would keep
  // filtering every request down to nothing while the picker reads 全部节点;
  // drop it as soon as we have a definitive node list.
  if (nodeIds.length && prefs.scope && !nodeIds.includes(prefs.scope)) {
    prefs.scope = '';
    writePref('analyticsScope', '');
  }
  moduleEl('nodes').hidden = !cluster || !nodes.length;
  const scope = $('analytics-scope');
  scope.hidden = !cluster;
  if (cluster) {
    const keep = prefs.scope;
    scope.replaceChildren(new Option('全部节点', ''), ...nodeIds.map(id => new Option(id, id)));
    scope.value = nodeIds.includes(keep) ? keep : '';
  }
  if (!cluster) return;
  // Keyed by the range the summary was fetched for; the visibility and the node
  // picker above are cheap and idempotent, the table is not (R3).
  if (!paintChanged('nodes', view.summaryKey, [summary])) return;
  const missing = new Map((summary.missing_nodes || []).map(m => [m.node_id, missingNodeText([m]).nodes[0]]));
  const total = nodes.reduce((n, x) => n + (Number(x.live_secs) || 0), 0);
  const table = el('table', 'analytics-table');
  const head = ['节点', '状态', '在线率', '推流时长', '推流占比', '异常重启', '最近心跳'];
  const thead = el('thead');
  const hr = el('tr');
  for (const h of head) hr.append(el('th', '', h));
  thead.append(hr);
  const tbody = el('tbody');
  for (const n of nodes) {
    const tr = el('tr');
    const miss = missing.get(n.node_id);
    const status = el('span', `cluster-badge${miss ? ' sync-warning' : ''}`, miss ? miss.reason : '正常');
    if (miss?.title) status.title = miss.title;
    const observed = n.node_observed_secs;
    const availability = Number.isFinite(observed) && observed > 0
      && Number.isFinite(n.down_secs) && n.down_secs >= 0 && n.down_secs <= observed
      ? 1 - n.down_secs / observed : null;
    const cells = [
      el('td', '', n.node_id), el('td'),
      el('td', '', miss ? DASH : formatPercent(availability)),
      el('td', '', miss ? DASH : `${formatHours(n.live_secs)} 小时`),
      el('td', '', miss ? DASH : formatPercent(total > 0 ? n.live_secs / total : null)),
      el('td', '', miss ? DASH : orDash(n.failures)),
      el('td', '', formatRelative(n.last_seen_at)),
    ];
    cells[1].append(status);
    cells.forEach((cell, i) => { if (i) cell.dataset.label = head[i]; });
    tr.append(...cells);
    tbody.append(tr);
  }
  table.append(thead, tbody);
  const scroll = el('div', 'analytics-data-scroll');
  scroll.append(table);
  setBody('nodes', scroll, el('small', 'settings-help-text', '「--」表示未知而非 0。'));
  markLoaded('nodes');
}

// ---------- 9 最近事件 ----------
// The panel reads the last 24 h of the range only (R3). `view.events` is the
// whole feed state: `items` the local buffer (already trimmed to the window),
// `shown` how many rows are on screen, `cursor`/`done` how paging stands and
// `key` which view (range identity + filter) the buffer belongs to — a new key
// replaces the buffer instead of appending to the previous feed (R3.3).
function eventParams(r, cursor) {
  return { ...eventsParams(r, view.eventFilter, cursor, view.eventWindow), ...scopeParam() };
}
function eventFeed() {
  if (!view.events) view.events = { key: null, items: [], cursor: null, done: false, shown: 0, error: '' };
  return view.events;
}
// The feed belongs to a view identity, not to the exact minute: a preset range
// that slides to the next minute keeps the same key, so the next round merges
// into the buffer instead of collapsing it. A custom range has no identity
// beyond its bounds, so it keeps them.
function eventKey() {
  const head = `${eventFilter(view.eventFilter).id}:${scopeParam().scope || 'all'}`;
  if (view.eventWindow === 'range') return `${head}:range:${view.range?.from}:${view.range?.to}`;
  const preset = view.range?.preset;
  return preset && preset !== 'custom'
    ? `${head}:${preset}`
    : `${head}:custom:${view.range?.from}:${view.range?.to}`;
}
function eventList() {
  return bodyOf('events')?.querySelector('.analytics-events');
}
// The server already pages inside the window; trimming again keeps a cached
// or mocked response honest about "last 24 h" (R3.1).
function eventWindowRows(items) {
  const { from, to } = eventWindow(view.range, view.eventWindow);
  return withinWindow(items, to, from);
}
function eventRow(ev) {
  const level = levelOf(ev.severity);
  const li = el('li', 'analytics-event');
  li.dataset.level = level.level;
  const time = el('time', '', formatRelative(ev.at));
  if (Number.isFinite(ev.at)) {
    time.dateTime = new Date(ev.at * 1000).toISOString();
    time.title = formatAbsolute(ev.at);
  }
  const dot = el('span', `status-indicator ${level.dot}`);
  dot.setAttribute('aria-hidden', 'true');
  const title = el('span', 'analytics-event-title');
  title.append(el('span', 'sr-only', level.prefix), document.createTextNode(ev.title || ev.kind || DASH));
  if (ev.detail) title.append(el('small', '', ev.detail));
  li.append(time, dot, title);
  if (ev.node && moduleEl('nodes') && !moduleEl('nodes').hidden) li.append(el('span', 'cluster-badge', ev.node));
  if (ev.session_id != null) {
    li.tabIndex = 0;
    li.addEventListener('click', () => openSessionDetail(ev.session_id));
    li.addEventListener('keydown', e => { if (e.key === 'Enter') openSessionDetail(ev.session_id); });
  }
  return li;
}
// List + footer. A load more appends below the rows on screen instead of
// rebuilding them; the footer carries the inline error, the button (disabled +
// aria-busy while its page is in flight) or the end-of-window line, so the
// panel never looks truncated without saying why (R3.2).
function eventFooter() {
  const body = bodyOf('events');
  if (!body) return;
  const feed = eventFeed();
  if (view.eventWindow === 'range') return rangeEventFooter();
  body.querySelector('.analytics-more')?.remove();
  body.querySelector('.analytics-events-error')?.remove();
  body.querySelector('.analytics-events-done')?.remove();
  const list = eventList();
  const paged = feed.shown < feed.items.length || (!feed.done && feed.cursor);
  // No rows and nothing left to page: the empty text already says everything.
  if (!list && !paged) return;
  if (feed.error) {
    const failed = el('p', 'analytics-events-error', `加载失败：${feed.error}`);
    failed.setAttribute('role', 'status');
    body.append(failed);
  }
  if (paged) {
    const more = el('button', 'btn-ghost compact-btn analytics-more', '加载更多');
    more.type = 'button';
    more.setAttribute('aria-controls', 'analytics-event-list');
    more.addEventListener('click', loadMoreEvents);
    body.append(more);
    return;
  }
  body.append(el('p', 'analytics-events-done', EVENTS_ALL_LOADED));
}
// 加载更多: append from the local buffer first; only when it cannot fill a page
// does the panel fetch the next cursor page, until the 24 h window is read
// (R3.2). A failure keeps the rows already on screen and only re-enables the
// button next to an inline note.
async function loadMoreEvents() {
  const feed = eventFeed();
  const list = eventList();
  const more = bodyOf('events')?.querySelector('.analytics-more');
  if (!more || more.disabled) return;
  const controller = eventsController;
  const hadFocus = document.activeElement === more;
  more.disabled = true;
  more.setAttribute('aria-busy', 'true');
  bodyOf('events').querySelector('.analytics-events-error')?.remove();
  feed.error = '';
  try {
    let added = 0;
    let fetches = 0;
    // The local buffer is drained before any fetch, and `done` on the first
    // page (a short 24 h window) must not hide the rows still buffered. 4
    // fetches per click is the ceiling: a window that trims almost every row
    // must not turn one click into an unbounded cursor walk.
    const canGive = () => feed.shown < feed.items.length || (!feed.done && Boolean(feed.cursor));
    while (added < EVENT_PAGE && canGive() && fetches < 4) {
      const slice = takeMore(feed.items, feed.shown, EVENT_PAGE - added);
      if (slice.length) {
        if (list) list.append(...slice.map(eventRow));
        feed.shown += slice.length;
        added += slice.length;
        continue;
      }
      // A missing cursor means "no further page", never "read page one again".
      if (!feed.cursor) { feed.done = true; break; }
      const page = pageState(await history('events', eventParams(view.range, feed.cursor), { signal: controller?.signal }));
      if (!mounted || controller !== eventsController) return;
      const rows = eventWindowRows(page.items);
      // A cursor that did not move would append the same page forever.
      const stuck = page.cursor !== null && page.cursor === feed.cursor;
      // A cursor can hand back a page the buffer already holds; the union keeps
      // the newest copy of each row instead of appending duplicates (R3.2).
      feed.items = mergeFeed(feed.items, rows);
      feed.cursor = page.cursor;
      feed.done = page.done || stuck;
      fetches += 1;
    }
    // The first page can be empty while a later one lands inside the window.
    if (!list && added) paintEvents();
    markLoaded('events');
    eventFooter();
    if (hadFocus) bodyOf('events')?.querySelector('.analytics-more')?.focus();
  } catch (error) {
    if (!mounted || controller !== eventsController || error?.name === 'AbortError') return;
    // Keep the rows on screen; only the button and the note change.
    feed.error = errorText(error);
    more.disabled = false;
    more.removeAttribute('aria-busy');
    const failed = el('p', 'analytics-events-error', `加载失败：${feed.error}`);
    failed.setAttribute('role', 'status');
    // Right below the rows it kept, above the button it re-enabled (R3.2).
    const body = bodyOf('events');
    if (body) body.insertBefore(failed, more.isConnected ? more : null);
  }
}
// Paint the rows the buffer says are shown, or the window's own empty text.
// 加载更多 reuses this when its first page was empty (R3.2).
function paintEvents() {
  const feed = eventFeed();
  if (!feed.items.length) return setEmpty('events', view.eventWindow === 'range' ? '此时间范围内没有事件' : EVENTS_WINDOW_EMPTY);
  const ol = el('ol', 'analytics-events');
  ol.id = 'analytics-event-list';
  ol.append(...feed.items.slice(0, feed.shown).map(eventRow));
  setBody('events', ol);
}
function renderEvents(data) {
  const page = pageState(data);
  const key = eventKey();
  const feed = eventFeed();
  const window = eventWindow(view.range, view.eventWindow);
  $('analytics-events-title').textContent = view.eventWindow === 'range' ? '所选范围事件' : '最近事件';
  $('analytics-events-sub').textContent = calendarRangeLabel(window.from, window.to);
  if (view.eventWindow === 'range') {
    feed.key = key;
    feed.items = eventWindowRows(page.items);
    feed.shown = feed.items.length;
    feed.cursor = page.cursor;
    feed.done = page.done;
    feed.missing = Boolean(data?.missing_nodes?.length);
    feed.previous ||= [];
    feed.currentCursor ||= null;
    feed.error = '';
    paintEvents();
    markLoaded('events');
    rangeEventFooter();
    return;
  }
  const fresh = feed.key !== key;
  // A non-append repaint of the same page of events changes nothing (R3).
  if (!fresh && !paintChanged('events', rangeKey(view.range), [data])) return;
  feed.key = key;
  feed.error = '';
  feed.cursor = page.cursor;
  feed.done = page.done;
  const rows = eventWindowRows(page.items);
  // A repaint of the same view folds the fresh page into what the reader has
  // already opened — rows that aged out of the 24 h window drop here — so
  // 加载更多 never collapses back to the first page (R3).
  feed.items = fresh ? rows : mergeFeed(eventWindowRows(feed.items), rows);
  // A refresh of the same feed keeps how many rows the reader already opened;
  // a new range or group (fresh) starts back at one page (R3.1/R3.3).
  feed.shown = Math.min(fresh ? EVENT_PAGE : Math.max(EVENT_PAGE, feed.shown), feed.items.length);
  paintEvents();
  markLoaded('events');
  eventFooter();
}

function rangeEventFooter() {
  const feed = eventFeed();
  const body = bodyOf('events');
  body.querySelector('.analytics-event-pages')?.remove();
  const footer = el('div', 'usage-footer analytics-event-pages');
  const previous = el('button', 'btn-secondary compact-btn', '上一页事件');
  previous.type = 'button';
  previous.id = 'analytics-event-prev';
  previous.disabled = feed.loading || !feed.previous?.length;
  previous.addEventListener('click', () => loadEventPage('previous'));
  const next = el('button', 'btn-secondary compact-btn', '下一页事件');
  next.type = 'button';
  next.id = 'analytics-event-next';
  next.disabled = feed.loading || feed.done || feed.missing;
  next.addEventListener('click', () => loadEventPage('next'));
  footer.append(previous, el('span', 'settings-help-text', feed.error || `第 ${(feed.previous?.length || 0) + 1} 页 · ${feed.items.length} 条${feed.missing ? ' · 部分节点缺失，暂不能继续翻页' : feed.done ? ' · 已到末页' : ''}`), next);
  body.append(footer);
}
async function loadEventPage(direction) {
  const feed = eventFeed();
  if (feed.loading || direction === 'next' && feed.missing) return;
  const cursor = direction === 'next' ? feed.cursor : feed.previous?.at(-1);
  if (cursor === undefined || direction === 'next' && !cursor) return;
  const controller = eventsController;
  feed.loading = true;
  rangeEventFooter();
  try {
    const data = await history('events', eventParams(view.range, cursor), { signal: controller?.signal });
    if (!mounted || controller !== eventsController || feed !== view.events) return;
    if (direction === 'next') feed.previous.push(feed.currentCursor);
    else feed.previous.pop();
    feed.currentCursor = cursor;
    reloadEventsRetention(data);
    renderEvents(data);
  } catch (error) {
    if (controller === eventsController && error?.name !== 'AbortError') feed.error = `事件读取失败：${errorText(error)}。`;
  } finally {
    if (controller === eventsController && feed === view.events) {
      feed.loading = false;
      rangeEventFooter();
    }
  }
}

// ---------- 本场详情 ----------
// A 场 is one Bilibili live and a 段 is one channel stretch inside it. The
// dialog shows the whole 场: audience totals belong to the live, and the
// per-channel samples are concatenated into one chart with a yellow 中断 mark
// at each switch, so A→B→A reads as one 场 with two breaks instead of three
// pages that hide the shape of the night.
function clearDetailState() {
  detailController?.abort();
  detailController = null;
  sessionPageController?.abort();
  sessionPageController = null;
  if (view.sessionsPage) view.sessionsPage.loading = false;
  detailState = null;
  destroyChartsIn($('analytics-detail-body'));
}

function renderRangeDetail() {
  const context = detailState;
  if (!context || context.mode !== 'range' || !$('analytics-detail').open || view.sessionsKey !== context.key) return;
  const groups = broadcastGroups(view.sessions);
  const group = groups.find(row => row.id === context.id) || groups[0];
  const select = $('analytics-detail-records');
  select.replaceChildren(...groups.map(row => new Option(`${formatAbsolute(row.started_at)} ${row.channels.join(' ') || DASH}`, row.id)));
  context.id = group?.id || null;
  select.value = context.id || '';
  $('analytics-detail-navigation').hidden = false;
  $('analytics-detail-pagination').hidden = false;
  paintSessionPage();
  if (!group) {
    detailController?.abort();
    context.signature = '';
    const body = $('analytics-detail-body');
    destroyChartsIn(body);
    $('analytics-detail-title').textContent = '已加载转播记录';
    body.replaceChildren(el('div', 'empty-state', '本页没有转播记录。'));
    return;
  }
  const selected = { ...group, partialMembers: Boolean(view.sessionsPage?.cursor || view.sessionsPage?.next || view.sessionsPage?.missing) };
  const signature = JSON.stringify(selected);
  if (context.signature === signature) return;
  context.signature = signature;
  showBroadcast(selected);
}

function openBroadcast(group) {
  if (!view.sessionsPage) return;
  clearDetailState();
  detailState = { mode: 'range', id: group?.id || null, key: rangeKey(view.range), scope: prefs.scope, signature: '' };
  const dialog = $('analytics-detail');
  if (!dialog.open) dialog.showModal?.();
  renderRangeDetail();
  $('analytics-detail-title').focus();
}

function openSessionDetail(id) {
  const group = broadcastOfSession(id);
  if (group) return openBroadcast(group);
  // Older than the loaded range: read that one session and show it alone.
  clearDetailState();
  detailState = { mode: 'detached', id };
  const controller = detailController = new AbortController();
  const dialog = $('analytics-detail');
  $('analytics-detail-navigation').hidden = true;
  $('analytics-detail-pagination').hidden = true;
  $('analytics-detail-title').textContent = '本场详情';
  if (!dialog.open) dialog.showModal?.();
  $('analytics-detail-title').focus();
  const body = $('analytics-detail-body');
  destroyChartsIn(body);
  body.replaceChildren(el('div', 'empty-state', '正在加载…'));
  history('sessions', { id, ...scopeParam() }, { signal: controller.signal })
    .then(res => {
      if (!mounted || controller !== detailController || !dialog.open) return;
      const [group] = broadcastGroups(res?.items || []);
      if (group) showBroadcast({ ...group, partialMembers: true });
      else body.replaceChildren(el('div', 'empty-state', '未找到该场转播。'));
    })
    .catch(error => {
      if (!mounted || controller !== detailController || !dialog.open || error?.name === 'AbortError') return;
      body.replaceChildren(el('div', 'empty-state', `加载失败：${errorText(error)}`));
    });
}

// The 场 that carries this session id, if the range is loaded.
function broadcastOfSession(id) {
  for (const group of broadcastGroups(view.sessions)) {
    if (group.segments.some(seg => seg.members.some(m => String(m.id) === String(id)))) return group;
  }
  return null;
}

function groupSpan(group) {
  const end = group.ended_at == null ? Date.now() / 1000 : group.ended_at;
  return Math.max(0, end - group.started_at);
}

// The 中断 timestamps: every switch starts a new 段, so each later 段 is one mark.
async function showBroadcast(group) {
  detailController?.abort();
  const controller = detailController = new AbortController();
  const body = $('analytics-detail-body');
  destroyChartsIn(body);
  $('analytics-detail-title').textContent = group.partialMembers ? '已加载转播记录' : '本场详情';
  const segments = group.segments;
  const last = segments[segments.length - 1];
  const end = last.end;
  const nodes = [...new Set(segments.flatMap(seg => seg.nodes))];
  const restarts = segments.reduce((n, seg) => n + (Number(seg.restarts) || 0), 0);
  const chain = segments.map(seg => seg.channelName || DASH).join(' → ');
  const marks = interruptionMarks(group);
  const meta = el('dl', 'cluster-node-meta');
  for (const [label, value, detail = '', tone = ''] of [
    ['频道', chain, broadcastShape(segments.length, marks.length)],
    ['节点', nodes.join(' → ') || DASH],
    ['时间', `${formatAbsolute(group.started_at)} ～ ${group.ended_at != null ? formatAbsolute(group.ended_at) : '进行中'}`],
    ['时长', formatSessionDuration(groupSpan(group))],
    ['重启', orDash(restarts)],
    ['结束原因', end.label, end.detail, end.tone],
  ]) {
    const row = el('div', 'cluster-node-meta-row');
    const dd = el('dd', 'cluster-node-meta-value', value);
    if (tone) dd.dataset.tone = tone;
    if (detail) dd.append(el('small', '', detail));
    row.append(el('dt', 'cluster-node-meta-label', label), dd);
    meta.append(row);
  }
  const charts = el('div', 'analytics-detail-charts');
  body.replaceChildren(
    meta,
    el('h3', 'analytics-caption analytics-section', '观众 · 本场累计'),
    audienceTiles(group.bili),
    el('h3', 'analytics-caption analytics-section', '在线与推流'),
    charts,
  );
  if (group.partialMembers) body.prepend(el('p', 'settings-help-text', detailState?.mode === 'detached'
    ? '仅展示已加载记录，可能未包含本场全部分段。'
    : '仅展示已加载记录；本场其他分段可能在相邻页，范围合计保持完整。'));
  try {
    // One query for every 段: the route resolves the member sessions itself
    // and takes the span from them, so the series arrive already stitched.
    const stats = await history('stats', {
      session: segments.flatMap(seg => seg.eids.split(',')).join(','),
      metrics: 'bitrate,fps,speed,online,watched',
      max_points: Math.min(2000, Math.max(240, body.clientWidth || 600)), ...scopeParam(),
    }, { signal: controller.signal });
    if (!mounted || controller !== detailController || !$('analytics-detail').open) return;
    if (stats?.ts?.length) {
      const span = groupSpan(group) || DAY;
      charts.append(chartFigure('detail-aud', precisionLine(stats), stats, [
        { key: 'online', label: '在线', tone: '--brand' }, { key: 'watched', label: '看过（累计）', tone: '--teal' },
      ], span, '本场在线人数与看过人数；黄色虚线是频道中断。', marks));
      charts.append(chartFigure('detail-q', precisionLine(stats), stats, [
        { key: 'bitrate', label: '码率 (kbps)', tone: '--brand', band: true }, { key: 'fps', label: '帧率', tone: '--teal' },
      ], span, '本场推流码率与帧率；黄色虚线是频道中断。', marks));
      mountPendingCharts(charts);
    } else {
      charts.append(el('small', 'settings-help-text', '本场没有推流采样。'));
    }
    charts.append(el('small', 'settings-help-text', AUDIENCE_HINT));
  } catch (error) {
    if (!mounted || controller !== detailController || !$('analytics-detail').open || error?.name === 'AbortError') return;
    charts.append(el('div', 'empty-state', `采样加载失败：${errorText(error)}`));
  }
}

// ---------- orchestration ----------
function emptyAll(text, tone = '') {
  showNotice(text, tone);
  renderKpis(null, view.range, true);
  for (const key of ['strip', 'hours', 'duration-rank', 'audience', 'reliability', 'calendar']) {
    setEmpty(key, moduleEl(key).dataset.empty);
  }
  moduleEl('nodes').hidden = true;
  if (prefs.quality === 'range') setEmpty('quality', moduleEl('quality').dataset.empty || '暂无推流采样。');
  // 实时 and 最近事件 work without history: move them up (W2).
  for (const key of ['quality', 'events']) moduleEl(key).classList.add('analytics-first');
  const head = moduleEl('overview');
  head.after(moduleEl('quality'), moduleEl('events'));
}
function restoreOrder() {
  const events = moduleEl('events');
  if (!events.classList.contains('analytics-first')) return;
  for (const key of ['quality', 'events']) moduleEl(key).classList.remove('analytics-first');
  moduleEl('audience').after(moduleEl('quality'));
  moduleEl('nodes').after(events);
}

// ---------- 刷新节奏 ----------
// A history push only marks the view stale; #analytics-autorefresh owns the
// cadence, so a busy writer feed cannot force a round every few seconds (R3).
let historyStale = false;
const STALE_HINT = '有新数据，点此刷新';
// Captured before the hint rewrites them, so the resting label stays the
// markup's own string instead of a second copy of it.
let refreshLabel = null;

function autoSeconds() {
  return Number($('analytics-autorefresh')?.value) || 0;
}

function paintStale() {
  const button = $('analytics-refresh-btn');
  if (!button) return;
  if (!refreshLabel) refreshLabel = { title: button.title || '', label: button.getAttribute('aria-label') || '' };
  if (historyStale && !autoSeconds()) {
    button.dataset.stale = '';
    button.title = STALE_HINT;
    button.setAttribute('aria-label', STALE_HINT);
    return;
  }
  delete button.dataset.stale;
  if (refreshLabel.title) button.title = refreshLabel.title;
  else button.removeAttribute('title');
  if (refreshLabel.label) button.setAttribute('aria-label', refreshLabel.label);
}

function renderRetention(status) {
  $('analytics-retention-facts').replaceChildren(...[
    ['原始采样', 'raw_days'], ['指标', 'rollup_days'], ['逐条明细', 'event_days'],
  ].map(([label, key]) => {
    const fact = el('div');
    const value = el('dd', '', orDash(status?.retention?.[key]));
    value.append(el('small', '', '天'));
    fact.append(el('dt', '', label), value);
    return fact;
  }));
  const tiers = retentionTierRows(status?.retention);
  const head = el('thead');
  const labels = el('tr');
  for (const title of ['保留区间', '采样精度']) {
    const label = el('th', '', title);
    label.setAttribute('scope', 'col');
    labels.append(label);
  }
  head.append(labels);
  const rows = el('tbody');
  for (const tier of tiers) {
    const row = el('tr');
    row.append(el('td', '', tier.age), el('td', '', tier.precision));
    rows.append(row);
  }
  if (!tiers.length) {
    const row = el('tr');
    const empty = el('td', '', '暂未提供精度分层');
    empty.colSpan = 2;
    row.append(empty);
    rows.append(row);
  }
  $('analytics-retention-tiers').replaceChildren(head, rows);
  const recorder = $('analytics-recorder-status');
  const notes = recorderNotes(status);
  recorder.replaceChildren(...notes.map(note => el('span', '', note)));
  recorder.hidden = !notes.length;
  recorder.dataset.tone = status?.space_pressure || status?.writer?.state && status.writer.state !== 'running' ? 'warn' : '';
}

async function refresh({ force = false } = {}) {
  if (!mounted || analyticsSection !== 'relay') return;
  // A round is the freshest data there is: whatever push marked the view stale
  // is spent the moment it starts.
  historyStale = false;
  paintStale();
  refreshController?.abort();
  eventsController?.abort();
  const controller = refreshController = new AbortController();
  const eventController = eventsController = new AbortController();
  const gen = ++generation;
  if (force) historyClient.clear();
  const r = resolvedRange();
  // Every payload remembers the range it was fetched for (R5): a paint may only
  // read it back while the key still matches.
  const currentKey = rangeKey(r);
  const retainedPage = detailState?.mode === 'range' && detailState.key === currentKey && detailState.scope === prefs.scope
    ? view.sessionsPage : null;
  sessionPageController?.abort();
  sessionPageController = null;
  if (detailState && (detailState.mode !== 'range' || detailState.key !== currentKey || detailState.scope !== prefs.scope)) {
    clearDetailState();
    if ($('analytics-detail').open) $('analytics-detail').close();
  }
  view.range = r;
  $('analytics-range-label').textContent = `所选范围：${calendarRangeLabel(r.from, r.to)}`;
  if (retainedPage) {
    retainedPage.loading = true;
    retainedPage.error = '';
  } else {
    view.sessions = [];
    view.sessionsPage = null;
    view.sessionsKey = null;
  }
  paintSessionPage();
  if (view.eventWindow === 'range') view.events = null;
  view.summary = null;
  view.summaryKey = null;
  view.stats = null;
  view.statsKey = null;
  const live = () => mounted && gen === generation;
  const button = $('analytics-refresh-btn');
  button.disabled = true;
  const done = () => {
    if (gen !== generation) return;
    button.disabled = false;
    paintSessionPage();
    clearTimeout(cue);
    // Whatever the timer raised is finished as well: an ended round leaves no
    // loading line behind, painted or failed.
    for (const key of roundKeys) {
      const body = bodyOf(key);
      if (body?.dataset.pendingTone === 'error') body.setAttribute('aria-busy', 'false');
      else clearPending(key);
    }
  };
  // Panels already on screen keep their content and only get the out-of-flow
  // refresh badge (R4); the empty ones get the loading line.
  const roundKeys = ['strip', 'hours', 'duration-rank', 'audience', 'reliability', 'calendar', 'nodes', 'events'];
  if (prefs.quality === 'range') roundKeys.push('quality');
  // The line waits PENDING_CUE_MS and then covers only panels with nothing
  // painted yet, so a fast round (or a repaint of an already-painted panel)
  // leaves no trace at all (R1).
  const cue = setTimeout(() => {
    if (!live()) return;
    for (const key of roundKeys) if (!bodyOf(key)?.dataset.loaded) setPending(key);
  }, PENDING_CUE_MS);
  controller.signal.addEventListener('abort', () => clearTimeout(cue), { once: true });
  showNotice('');
  resetRetention();

  let status;
  try {
    status = await history('status', {}, { signal: controller.signal });
  } catch (error) {
    if (!live()) return;
    failSessionPage();
    done();
    if (error instanceof NotSupported) { emptyAll(NOT_SUPPORTED); return; }
    showNotice('暂时无法读取统计数据，请稍后重试。实时数据不受影响。', 'danger');
    const logs = el('button', 'btn-secondary compact-btn analytics-logs-btn', '查看日志');
    logs.type = 'button';
    logs.addEventListener('click', () => document.getElementById('tab-logs')?.click());
    $('analytics-notice').append(document.createTextNode(' '), logs);
    for (const key of roundKeys) setError(key, error);
    return;
  }
  if (!live()) return;
  view.status = status;
  renderRetention(status);
  const scopeLabel = prefs.scope || '全部节点';
  // /status describes only this node. Always request the selected scope,
  // including on a new standby or a node whose local recording is disabled.
  restoreOrder();
  let oldest = localHistoryScope(status, prefs.scope) ? status?.oldest_at : null;
  const paintCoverage = () => {
    $('analytics-coverage').textContent = Number.isFinite(oldest) && oldest < r.to
      ? coverageLine(Math.max(r.from, oldest), r.to, scopeLabel, localHourOffset())
      : `此范围暂无记录${Number.isFinite(oldest) ? ` · 最早记录 ${calendarDate(oldest)}` : ''} · ${scopeLabel}`;
  };
  paintCoverage();
  const span = { from: r.from, to: r.to };
  const bucket = bucketFor(r).bucket;
  const width = Math.min(2000, Math.max(240, Math.round(bodyOf('audience')?.clientWidth || 800)));
  const tz = -new Date().getTimezoneOffset();
  view.tzOffsetMin = tz;
  let hasData = false;
  let hasMissing = false;
  let scopedStats = null;
  let scopedSessions = null;
  const failedModules = new Map();
  const responses = new Map();
  const stale = new Set();
  const meta = (name, data) => {
    responses.set(name, data);
    const missing = [...new Map([...responses.values()].flatMap(d => d?.missing_nodes || []).map(n => [n.node_id, n])).values()];
    hasMissing = missing.length > 0;
    if (hasMissing) applyMissing(missing);
    else showNotice('');
    retentionSeen = [...responses.values()];
    applyRetention(null);
    hasData = [...responses.values()].some(d => (d?.items?.length || 0) > 0
      || (d?.kpis?.live_secs || 0) > 0 || (d?.kpis?.notify_sent || 0) > 0
      || Object.values(d?.series || {}).some(s => s.mean?.some(Number.isFinite)));
  };
  const paintStats = stats => {
    if (!live()) return;
    scopedStats = stats;
    meta('stats', stats);
    view.stats = stats;
    view.statsKey = currentKey;
    renderAudience(stats, r);
    if (prefs.quality === 'range') renderQualityRange(stats, r);
  };
  const paintSummary = summary => {
    if (!live()) return;
    view.summary = summary;
    view.summaryKey = currentKey;
    oldest = summary?.coverage?.from;
    paintCoverage();
    renderKpis(summary, r);
    renderHours(summary, r);
    renderReliability(summary);
    renderCalendar(summary);
    renderNodes(summary);
    meta('summary', summary);
    if (scopedSessions) {
      renderStrips(scopedSessions, r, oldest);
    }
    renderDurationRank(r);
    if (scopedStats) renderAudience(scopedStats, r);
  };
  const paintSessions = data => {
    if (!live()) return;
    view.sessions = Array.isArray(data?.items) ? data.items : [];
    view.sessionsPage = { cursor: retainedPage?.cursor || null, next: data?.next_cursor || null, previous: retainedPage?.previous.slice() || [], loading: false, missing: Boolean(data?.missing_nodes?.length), error: '' };
    paintSessionPage();
    scopedSessions = view.sessions;
    view.sessionsKey = currentKey;
    renderStrips(view.sessions, r, oldest);
    renderDurationRank(r);
    meta('sessions', data);
    if (scopedStats) renderAudience(scopedStats, r);
    syncDetailButton();
    renderRangeDetail();
  };
  const load = (name, params, keys, paint, signal = controller.signal) => {
    const current = () => live() && !signal.aborted;
    const pending = tone => { for (const key of keys) setPending(key, tone); };
    const fail = error => {
      const failedKeys = name === 'sessions' ? [...keys, 'audience'] : keys;
      failedModules.set(name, { keys: failedKeys, error });
      for (const key of failedKeys) setError(key, error);
      if (name === 'sessions') failSessionPage();
    };
    // A renderer that throws must not leave its panel on 正在加载… forever: the
    // round's allSettled would swallow the rejection, paintChanged has already
    // stored the payload signature, so no later round would retry the paint.
    // Surface it on the panel and count it as a failed module instead.
    const render = data => {
      try {
        paint(data);
        failedModules.delete(name);
      } catch (error) {
        fail(error);
        console.error(`统计渲染失败：${name}`, error);
      }
    };
    return history(name, params, {
      signal,
      // Cached data is on screen while the fresh copy is in flight (R4).
      onCached: data => { if (current()) { stale.add(name); render(data); pending(''); } },
    }).then(data => {
      if (!current()) return;
      stale.delete(name);
      for (const key of keys) clearPending(key);
      render(data);
    }, error => {
      if (!current() || error?.name === 'AbortError') return;
      fail(error);
      if (name === 'summary' && !stale.has(name)) renderKpis(null, r, true);
    });
  };
  await Promise.allSettled([
    load('summary', { ...span, bucket, tz_offset_min: tz, calendar: 1, ...scopeParam() }, ['hours', 'reliability', 'calendar', 'nodes'], paintSummary),
    load('sessions', { ...span, limit: 50, ...(retainedPage?.cursor ? { cursor: retainedPage.cursor } : {}), ...scopeParam() }, ['strip'], paintSessions),
    load('stats', { ...span, metrics: 'bitrate,fps,speed,online,watched', max_points: width, ...scopeParam() }, ['audience', ...(prefs.quality === 'range' ? ['quality'] : [])], paintStats),
    load('events', eventParams(r), ['events'], data => {
      eventsRetention = data;
      meta('events', data);
      renderEvents(data);
    }, eventController.signal),
  ]);
  if (live()) {
    for (const { keys, error } of failedModules.values()) {
      for (const key of keys) setError(key, error);
    }
    done();
    const failures = failedModules.size;
    if (failures >= 3) showNotice('无法读取统计数据：多个模块加载失败。实时数据不受影响。', 'danger');
    else if (!failures && !hasMissing) {
      const notice = historyStateNotice(status, prefs.scope, hasData);
      if (notice) showNotice(notice.text, notice.tone);
    }
  }
}

function syncRangeControls() {
  const range = prefs.range || { preset: '7d' };
  for (const input of root.querySelectorAll('input[name="analytics-range"]')) input.checked = input.value === range.preset;
  $('analytics-long-range').value = ['90d', '1y', '2y'].includes(range.preset) ? range.preset : '';
  $('analytics-custom').hidden = range.preset !== 'custom';
  const inputs = rangeInputValues(resolvedRange());
  $('analytics-from').value = inputs.from;
  $('analytics-to').value = inputs.to;
  $('analytics-range-back').hidden = !rangeReturns.length;
}
function selectRange(range, keepReturn = false) {
  if (!keepReturn) rangeReturns.length = 0;
  calendarSelection = {};
  prefs.range = range;
  writePref('analyticsRange', range);
  syncRangeControls();
  return refresh();
}

function startAutoRefresh() {
  clearInterval(autoTimer);
  autoTimer = 0;
  const secs = autoSeconds();
  if (secs > 0 && analyticsSection === 'relay') {
    autoTimer = setInterval(() => {
      // A push only marks the view stale (noteHistory); this timer is the one
      // thing that turns it into a round, and only while 自动刷新 is on (R3).
      if (!historyStale) return;
      if (!hoverPause && deps.isDashboardVisible() && !$('analytics-detail').open) refresh({ force: true });
    }, secs * 1000);
  }
  paintStale();
}

function bindControls() {
  for (const input of root.querySelectorAll('input[name="analytics-range"]')) {
    input.checked = input.value === (prefs.range?.preset || '7d');
    input.addEventListener('change', () => {
      if (input.value === 'custom') {
        $('analytics-custom').hidden = false;
        const inputs = rangeInputValues(resolvedRange());
        $('analytics-from').value = inputs.from;
        $('analytics-to').value = inputs.to;
        return;
      }
      selectRange({ preset: input.value });
    });
  }
  syncRangeControls();
  $('analytics-long-range').addEventListener('change', event => {
    if (event.target.value) selectRange({ preset: event.target.value });
  });
  $('analytics-range-back').addEventListener('click', restoreRange);
  $('analytics-session-prev').addEventListener('click', () => loadSessionPage('previous'));
  $('analytics-session-next').addEventListener('click', () => loadSessionPage('next'));
  $('analytics-apply').addEventListener('click', () => {
    const result = customRange($('analytics-from').value, $('analytics-to').value);
    $('analytics-custom-error').textContent = result.error || '';
    if (!result.error) selectRange(result);
  });
  $('analytics-refresh-btn').addEventListener('click', () => refresh({ force: true }));
  // Destructive and one-shot: the confirm dialog is the only copy, so the
  // toolbar keeps a bare trash glyph. The coordinator clears every node; one
  // that is relaying, offline or older answers in `failed` and is named in the
  // notice. Disabled while the request is in flight, so one click is one clear.
  const cleanBtn = $('analytics-clean-btn');
  cleanBtn.addEventListener('click', async () => {
    if (cleanBtn.disabled || !confirm(CLEAN_CONFIRM)) return;
    cleanBtn.disabled = true;
    cleanBtn.setAttribute('aria-busy', 'true');
    try {
      const reply = await deps.postJson('/api/history/clean', {});
      const report = cleanNotice(reply?.data);
      showNotice(report.text, report.tone);
      await refresh({ force: true });
    } catch (error) {
      showNotice(`清理失败：${error?.message || error}`, 'danger');
    } finally {
      cleanBtn.removeAttribute('aria-busy');
      cleanBtn.disabled = false;
    }
  });
  $('analytics-autorefresh').addEventListener('change', startAutoRefresh);
  $('analytics-scope').addEventListener('change', event => {
    prefs.scope = event.target.value;
    writePref('analyticsScope', prefs.scope);
    refresh();
  });
  // R2: 显示更多 reveals a list that is already built; nothing is refetched.
  $('analytics-strip-toggle').addEventListener('click', () => {
    if (!$('analytics-strip-detail')) return;
    view.stripOpen = !view.stripOpen;
    applyStripToggle();
  });
  applyStripToggle();
  $('analytics-aud-session').addEventListener('change', () => { renderAudience(view.stats, view.range); syncDetailButton(); });
  // Keyboard path to 单场详情 (W2, W10): a real button next to the select.
  $('analytics-aud-detail').addEventListener('click', () => {
    const broadcast = selectedBroadcast();
    openBroadcast(broadcast);
  });
  $('analytics-detail-records').addEventListener('change', event => {
    if (detailState?.mode !== 'range' || view.sessionsPage?.loading) return;
    detailState.id = event.target.value;
    renderRangeDetail();
  });
  $('analytics-event-filter').addEventListener('change', async () => {
    // R3.3: the group is a server-side filter, so the local buffer, the cursor
    // and the shown count are dropped before the refetch — never filtered here.
    view.eventFilter = $('analytics-event-filter').value || 'all';
    if (view.events) view.events = null;
    eventsController?.abort();
    const controller = eventsController = new AbortController();
    try {
      const d = await history('events', eventParams(view.range), { signal: controller.signal });
      if (mounted && controller === eventsController) { reloadEventsRetention(d); renderEvents(d); }
    } catch (error) {
      if (mounted && controller === eventsController && error?.name !== 'AbortError') setError('events', error);
    }
  });
  $('analytics-event-window').addEventListener('change', () => {
    view.eventWindow = $('analytics-event-window').value;
    $('analytics-event-filter').dispatchEvent(new Event('change'));
  });
  for (const input of root.querySelectorAll('input[name="analytics-quality"]')) {
    input.checked = input.value === prefs.quality;
    input.addEventListener('change', () => {
      prefs.quality = input.value;
      writePref('analyticsQuality', prefs.quality);
      // The scope switch changes what the panel draws even for an identical
      // payload (R3), and a stale range must not back an in-place repaint (R5).
      painted.delete('quality');
      bodyOf('quality').dataset.loaded = '';
      const stats = view.statsKey === rangeKey(view.range) ? view.stats : null;
      if (prefs.quality === 'range') {
        if (stats) renderQualityRange(stats, view.range);
        else setLoading('quality');
      }
      startLive();
    });
  }
  // Pause live updates and auto refresh while pointer or focus is on a chart.
  const chartTarget = target => target?.closest?.('.analytics-uplot, .analytics-sparks');
  root.addEventListener('pointerover', e => { if (chartTarget(e.target)) hoverPause = true; });
  root.addEventListener('pointerout', e => { if (chartTarget(e.target) && !chartTarget(e.relatedTarget)) hoverPause = false; });
  root.addEventListener('focusin', e => { if (chartTarget(e.target)) hoverPause = true; });
  root.addEventListener('focusout', e => { if (chartTarget(e.target)) hoverPause = false; });
  const dialog = $('analytics-detail');
  $('analytics-detail-close').addEventListener('click', () => dialog.close());
  dialog.addEventListener('close', () => {
    // `close()` queues this event, so a reopen in the same task (programmatic
    // close → open) would otherwise tear down the 场 that just started.
    if (dialog.open) return;
    clearDetailState();
  });
  dialog.addEventListener('keydown', event => {
    if (event.target.closest?.('.analytics-uplot')) return;
  });
}

/**
 * 排行头像: two sources, one request per mount each (the server caches both).
 * `/api/holodex/streams` carries the real photos, and `/api/channels` carries
 * every configured channel's YouTube id — so a channel that is offline today
 * (or broadcasting on Twitch/Niconico) still resolves through the id. A late
 * reply repaints the ranks only when a panel of that range is already painted
 * (R11).
 */
function repaintChannelRanks() {
  photoVersion++;
  const range = lastShareRange;
  if (range && (view.summaryKey === rangeKey(range) || view.sessionsKey === rangeKey(range))) renderDurationRank(range);
}

function loadChannelPhotos() {
  photoController?.abort();
  photoController = new AbortController();
  const { signal } = photoController;
  deps.getJson('/api/holodex/streams', { signal }).then(reply => {
    if (!mounted || analyticsSection !== 'relay') return;
    channelPhotos = photoIndex(reply?.data);
    repaintChannelRanks();
  }, () => {});
  deps.getJson('/api/channels', { signal }).then(reply => {
    if (!mounted || analyticsSection !== 'relay') return;
    channelConfigIds = youtubeChannelIds(reply?.channels);
    repaintChannelRanks();
  }, () => {});
}

function selectAnalyticsSection(section, usageTarget = null) {
  analyticsSection = section;
  const usage = section === 'usage';
  root.classList.toggle('analytics--usage', usage);
  $('analytics-tab-relay').setAttribute('aria-pressed', String(!usage));
  $('analytics-tab-usage').setAttribute('aria-pressed', String(usage));
  $('analytics-usage').hidden = !usage;
  if (usage) {
    clearDetailState();
    generation++;
    refreshController?.abort();
    eventsController?.abort();
    detailController?.abort();
    photoController?.abort();
    clearInterval(liveTimer);
    clearInterval(autoTimer);
    liveTimer = autoTimer = 0;
    destroyAllCharts();
    if ($('analytics-detail').open) $('analytics-detail').close();
    usagePanel.mount(usageTarget);
  } else {
    usagePanel.unmount();
    startLive();
    startAutoRefresh();
    loadChannelPhotos();
    refresh();
  }
}

export function mountAnalytics(container, injected, usageTarget = null, workspace = null) {
  if (!root) {
    deps = injected;
    historyClient = createHistoryClient((path, options) => deps.getJson(path, options));
    root = container;
    bindControls();
    usagePanel = createUsagePanel($('analytics-usage'), { historyClient, isVisible: () => mounted && analyticsSection === 'usage' && deps.isDashboardVisible() });
    $('analytics-tab-relay').addEventListener('click', () => selectAnalyticsSection('relay'));
    $('analytics-tab-usage').addEventListener('click', () => selectAnalyticsSection('usage'));
  }
  mounted = true;
  themeObserver?.disconnect();
  themeObserver = new MutationObserver(rebuildCharts);
  themeObserver.observe(document.documentElement, { attributes: true, attributeFilter: ['class'] });
  selectAnalyticsSection(usageTarget || workspace === 'usage' ? 'usage' : analyticsSection, usageTarget);
}

export function unmountAnalytics() {
  if (!mounted) return;
  mounted = false;
  clearDetailState();
  usagePanel?.unmount();
  generation++;
  refreshController?.abort();
  eventsController?.abort();
  detailController?.abort();
  photoController?.abort();
  photoController = null;
  clearInterval(liveTimer);
  clearInterval(autoTimer);
  liveTimer = autoTimer = 0;
  themeObserver?.disconnect();
  themeObserver = null;
  // uPlot instances, their ResizeObservers and the specs they hold (which
  // include the whole stats payload) must not stay reachable after the view is
  // gone; a paused live module must not stay paused for the next mount.
  destroyAllCharts();
  hoverPause = false;
  if ($('analytics-detail').open) $('analytics-detail').close();
}

export function refreshIfVisible() {
  if (mounted && deps.isDashboardVisible()) {
    if (analyticsSection === 'usage') usagePanel.refresh();
    else refresh();
  }
}

/**
 * A history push only marks the view stale: the 自动刷新 setting owns the
 * cadence, so a busy writer feed cannot force a round every few seconds (R3).
 * Never fetches anything itself; a manual 刷新, a range/scope/filter change or
 * the stale-gated auto-refresh tick is what turns it into a round.
 */
export function noteHistory() {
  historyStale = true;
  paintStale();
  usagePanel?.noteHistory();
}
