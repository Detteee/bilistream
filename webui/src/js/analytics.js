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
  formatDelta, resolutionLabel, bucketFor, presetRange, retentionLine, coverageLine, stripCells, sparkPath,
  ringArcs, biliStateLabel, rangeAudience, watchedSourceLabel, formatSessionDuration,
  expectedResolution, customRange, missingNodeText, streamHeat, spectrumColor, broadcastGroups, platformKey, platformName, reasonRows,
  formatMonthDay, formatClockShort, localHourOffset,
  mergeRetention, EVENTS_EMPTY, isolatedPointIndices, cleanNotice, broadcastShape, interruptionMarks,
  channelShareKey, channelRankKey, areaShareKey, areaBucketKey, activityRank, durationRank, rankRows, rankTotal, treemapRows, treemapTiles, ringSlices, areaLabel, areaLabelTip, bandRange,
  channelAvatar, channelIdIndex, letterMark, photoIndex, youtubeChannelIds,
  stripStateLabel, stripCellName, stripScrollLabel, stripChannelSummary, hoursFigureSummary, calendarFigureSummary, rangeKey,
} from './analytics-format.js';
import { createHistoryClient, historyStateNotice, localHistoryScope } from './analytics-history.js';

const SVG_NS = 'http://www.w3.org/2000/svg';
const DAY = 86400;
const AUDIENCE_HINT = '数据来自 B 站非公开接口，可能缺失。在线人数有上限，仅供参考。';
const NOT_SUPPORTED = '当前后端版本不支持统计，请升级 bilistream。';
const CLEAN_CONFIRM = '将清理集群内所有节点的历史（统计、场次和事件），且无法撤销。确定清理吗？';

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
let eventsController = null;
const charts = new Map();
// The figure element of each chart panel, so a repaint that only changes the
// samples reuses the mounted instance instead of rebuilding the panel (R3).
const figures = new Map();
// Each payload in `view` remembers the range it was fetched for; a paint reads
// it back only when the key still matches (R5, see renderAudience).
const view = { status: null, sessions: [], sessionsKey: null, summary: null, summaryKey: null, stats: null, statsKey: null, range: null, eventsCursor: null };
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
}
function setLoading(key) {
  const body = bodyOf(key);
  if (!body || body.dataset.loaded) return; // keep loaded data during refresh (R11)
  body.setAttribute('aria-busy', 'true');
  body.replaceChildren(el('div', 'empty-state', '正在加载…'));
}
// The refresh cue is a badge over cached content, or the loading line before
// the first paint (R4): neither grows the panel, and an error tone replaces
// the removed in-flow 刷新失败 paragraph.
function setPending(key, tone = '') {
  const body = bodyOf(key);
  if (!body) return;
  if (!body.dataset.loaded) {
    body.setAttribute('aria-busy', 'true');
    body.replaceChildren(el('div', 'empty-state', '正在加载…'));
    return;
  }
  body.classList.add('panel__body--pending');
  body.setAttribute('aria-busy', 'true');
  if (tone) body.dataset.pendingTone = tone;
  else delete body.dataset.pendingTone;
}
function clearPending(key) {
  const body = bodyOf(key);
  if (!body) return;
  body.classList.remove('panel__body--pending');
  delete body.dataset.pendingTone;
  body.setAttribute('aria-busy', 'false');
}
function errorText(error) {
  return (error && error.message) || '未知错误';
}
function setError(key, error) {
  const retry = el('button', 'btn-secondary compact-btn analytics-module-retry', '重试');
  retry.type = 'button';
  retry.addEventListener('click', () => refresh({ force: true }));
  setEmpty(key, `加载失败：${errorText(error)}`, retry);
}
function markLoaded(key) {
  const body = bodyOf(key);
  if (body) body.dataset.loaded = '1';
}
function valueWithUnit(className, value, unit) {
  const node = el('span', className, value);
  if (unit && value !== DASH) node.append(el('small', '', unit));
  return node;
}

// ---------- data ----------
function resolvedRange() {
  const r = prefs.range;
  if (r?.preset === 'custom' && Number.isFinite(r.from) && Number.isFinite(r.to)) return { ...r };
  return presetRange(['24h', '7d', '30d'].includes(r?.preset) ? r.preset : '7d');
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
  for (const [id, text] of [['analytics-clamp-notice', clamped], ['analytics-partial-notice', partial]]) {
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
// A hit cell is a real button (Enter/Space come for free); a cell without a
// 场次 stays inert, so no cell fakes an affordance (R1).
function stripCellSpan(cell) {
  const c = el('span', 'analytics-strip-cell');
  c.dataset.state = cell.state;
  return c;
}
function stripCellButton(group, cell, hit, r) {
  const c = el('button', 'analytics-strip-cell analytics-strip-cell--hit');
  c.type = 'button';
  c.dataset.state = cell.state;
  c.setAttribute('aria-label', stripCellName(group.name, cell.state, stripClock(r, cell.start)));
  c.addEventListener('click', () => openSessionDetail(hit.id));
  return c;
}
// A 24 小时 range buckets by hours, longer ranges by day: name the cell with
// the precision the range actually has.
function stripClock(r, start) {
  return r.to - r.from <= DAY ? formatClockShort(start) : `${formatMonthDay(start)} ${formatClockShort(start)}`;
}
function renderStrips(sessions, r, coverageFrom) {
  // Same 场次 and same coverage: the strip (and its scroll position) stays (R3).
  if (!paintChanged('strip', rangeKey(r), [sessions, coverageFrom])) return;
  const groups = new Map();
  for (const s of sessions) {
    const key = `${s.platform}:${s.channel_id}`;
    if (!groups.has(key)) groups.set(key, { platform: s.platform, name: s.channel_name || s.channel_id || DASH, list: [] });
    groups.get(key).list.push(s);
  }
  if (!groups.size) return setEmpty('strip', '此时间范围内没有转播。', thirtyDaysButton());
  const hours = (r.to - r.from) / 48 / 3600;
  $('analytics-strip-sub').textContent = `每格 ${hours >= 1 ? formatCount(Math.round(hours * 10) / 10) : formatCount(hours * 60)} ${hours >= 1 ? '小时' : '分钟'} · 按频道`;
  const list = el('ol', 'analytics-strips');
  let liveCount = 0, downCount = 0, totalChannels = 0;
  for (const g of groups.values()) {
    totalChannels++;
    const cells = stripCells(g.list, r.from, r.to, 48, coverageFrom);
    const failures = g.list.reduce((n, s) => n + (Number(s.failures) || 0), 0);
    let live = 0, down = 0;
    for (const s of g.list) {
      const a = Math.max(r.from, s.started_at), b = Math.min(r.to, s.ended_at ?? r.to);
      if (b > a) live += b - a;
      for (const [ga, gb, kind] of s.gaps || []) if (kind === 'failed') down += Math.max(0, Math.min(b, gb ?? b) - Math.max(a, ga));
    }
    const uptime = live > 0 ? (live - down) / live : null;
    if (live > 0) liveCount++; else downCount++;
    const summaryText = failures ? `异常 ${formatCount(failures)} 次` : '无异常';
    const row = el('li', 'analytics-strip-row');
    const name = el('span', 'analytics-strip-name', g.name);
    const small = el('small');
    const dot = el('span', 'analytics-platform-dot');
    dot.dataset.platform = platformKey(g.platform);
    dot.setAttribute('aria-hidden', 'true');
    small.append(dot, document.createTextNode(platformName(g.platform)));
    name.append(small);
    const strip = el('span', 'analytics-strip');
    // One text equivalent per channel, on a role="group": a role="img"
    // container may not hold the focusable cell buttons (R1).
    strip.setAttribute('role', 'group');
    strip.setAttribute('aria-label', stripChannelSummary(g.name, platformName(g.platform), uptime, failures));
    for (const cell of cells) {
      const hit = g.list.find(s => s.started_at < cell.end && (s.ended_at ?? r.to) > cell.start);
      strip.append(hit ? stripCellButton(g, cell, hit, r) : stripCellSpan(cell));
    }
    const sum = el('span', 'analytics-strip-sum', formatPercent(uptime));
    sum.append(el('small', '', summaryText));
    row.append(name, strip, sum);
    list.append(row);
  }
  // Compact summary row
  const trouble = totalChannels - liveCount;
  const summaryRow = el('div', 'analytics-strip-summary',
    `${formatCount(totalChannels)} 个频道 · ${formatCount(liveCount)} 转播中${trouble > 0 ? ` · ${formatCount(trouble)} 无活动` : ''}`);
  // Bounded scroll wrapper: a named, focusable landmark, so the whole strip is
  // one tab stop and the cells inside follow it (R1).
  const previous = bodyOf('strip')?.querySelector('.analytics-strip-scroll');
  const scrollTop = previous?.scrollTop ?? 0;
  const keepFocus = previous?.contains(document.activeElement) ?? false;
  const scroll = el('div', 'analytics-strip-scroll');
  scroll.tabIndex = 0;
  scroll.setAttribute('role', 'group');
  scroll.setAttribute('aria-label', stripScrollLabel(totalChannels));
  scroll.append(list);
  const legend = el('ul', 'analytics-legend');
  for (const state of ['live', 'warn', 'fail', 'idle', 'gap']) {
    const li = el('li');
    const sw = el('span', 'analytics-strip-cell analytics-swatch');
    sw.dataset.state = state;
    li.append(sw, document.createTextNode(stripStateLabel(state)));
    legend.append(li);
  }
  const fig = el('figure', 'analytics-chart');
  fig.append(summaryRow, scroll, legend);
  setBody('strip', fig);
  // Every paint recreates the scroll box: put the reader back where they were
  // (R3). scroll-behavior: smooth would animate the restore, so pin it first.
  if (scrollTop) {
    scroll.style.scrollBehavior = 'auto';
    scroll.scrollTop = scrollTop;
    scroll.style.scrollBehavior = '';
  }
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

const TREEMAP_MAX = 9;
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
// The ring is a thinner canvas than a tile, so its ramp starts higher.
const RING_MIX = [72, 60, 50, 41, 33, 26, 20, 15, 11];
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
  const channels = treemapRows(summary?.channel_shares, TREEMAP_MAX);
  const areas = treemapRows(summary?.area_shares, TREEMAP_MAX);
  if (!paintChanged('duration-rank', key, [summary, broadcasts, shareView, photoVersion])) return;
  if (!channels.length && !areas.length && !broadcasts.length) {
    return setEmpty('duration-rank', (panel && panel.dataset.empty) || '暂无记录。');
  }

  const kpis = summary?.kpis || {};
  const sub = [];
  if (Number.isFinite(kpis.live_secs) && kpis.live_secs > 0) sub.push(`${formatHours(kpis.live_secs)} 小时`);
  if (Number.isFinite(kpis.sessions) && kpis.sessions > 0) sub.push(`${formatCount(kpis.sessions)} 场`);
  $('analytics-duration-rank-sub').textContent = sub.length ? `本范围 ${sub.join(' · ')}` : '暂无时长记录';

  const labels = shareLabels(summary, broadcasts);
  // The summary lists exactly the 分区 the catalogue resolved, so it decides
  // which ids keep their own row and which share the merged bucket.
  const areaKnown = new Set((summary?.area_shares || []).map(row => String(row.key)));
  const children = [];
  if (channels.length || areas.length) {
    const shares = el('div', 'analytics-shares');
    shares.append(shareMap('频道时长', channels, 'brand'), shareMap('分区时长', areas, 'teal'));
    children.push(shares);
  }
  if (broadcasts.length) {
    children.push(
      // 转播时长 first: it is the headline metric and every value is exact.
      activitySection('转播时长排行', durationRank, '小时', broadcasts, labels, r, 'ok', { fmt: formatHours, areaKnown }),
      activitySection('弹幕排行', 'danmu', '条', broadcasts, labels, r, 'brand', { areaKnown }),
      activitySection('新增粉丝排行', 'add_fans', '人', broadcasts, labels, r, 'teal', { areaKnown }),
    );
  }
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
// row pins its arc, so the two stay readable apart at narrow widths.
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

  const legend = el('ul', 'analytics-share-legend');
  slices.forEach((slice, i) => legend.append(shareKey(slice, i, arcs[i])));
  wrap.append(chart, legend);
  return wrap;
}

/** One legend row: dot, name, hours, share track and the share itself. */
function shareKey(slice, i, arc) {
  const item = el('li', 'analytics-share-key');
  const text = `${slice.label} ${formatHours(slice.seconds)} 小时 · ${formatPercent(slice.share)}`;
  if (!slice.tail) item.style.setProperty('--mix', ringMix(i));

  const button = el('button', 'analytics-share-key-btn');
  button.type = 'button';
  button.title = `${text}（点击固定高亮）`;
  button.setAttribute('aria-label', text);
  button.setAttribute('aria-pressed', 'false');

  const body = el('span', 'analytics-share-keybody');
  const track = el('span', 'analytics-share-track');
  const fill = el('i', 'analytics-share-fill');
  fill.style.setProperty('--w', `${slice.percent.toFixed(2)}%`);
  track.append(fill);
  body.append(el('span', 'analytics-share-name', slice.label), el('small', 'analytics-share-amount', `${formatHours(slice.seconds)} 小时`), track);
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
function activitySection(title, field, unit, broadcasts, labels, r, tone, { fmt = null, areaKnown = null } = {}) {
  const section = el('section', 'analytics-activity');
  const head = el('div', 'analytics-activity-head');
  head.append(el('h3', 'analytics-share-title', title), el('span', 'analytics-note', '占比为该列合计 · ≈ 与斜纹为按转播时长分摊'));
  const channelKeys = segment => channelRankKey(segmentFirst(segment));
  // 分区 ids the catalogue never resolved fold into one bucket, exactly like the
  // backend's `unknown-ids` share row, so the list cannot grow one bar per id.
  const areaKeys = segment => areaBucketKey(areaShareKey(segmentFirst(segment)), areaKnown);
  // `field` is a session metric name for 弹幕/新增粉丝, or a whole rank builder
  // (转播时长 sums each segment's own clip, so nothing is apportioned).
  const rankOf = keyOf => (typeof field === 'function' ? field(broadcasts, keyOf, r) : activityRank(broadcasts, field, keyOf, r));
  const grid = el('div', 'analytics-rank-grid');
  const channelRank = rankOf(channelKeys);
  const areaRank = rankOf(areaKeys);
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
  // An apportioned entry is marked with a leading ≈, never with a hatch on the
  // figure itself (m02932), so the number stays clean.
  const pct = `${row.estimated ? '≈' : ''}${shareText}`;
  const amount = value;
  const ratio = `${value} / ${show(total)} ${unit}`;
  const aria = `第 ${i + 1} 名 ${name}，${value} ${unit}，占 ${shareText}${row.estimated ? '，按转播时长分摊' : ''}`;
  const tip = tipOf ? tipOf(row.key) : '';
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

/** Crown for the winner, a medal for second and third: one ink, no ribbons. */
// Rank medallion: a crest carrying its numeral, crowned for the winner.
function podiumMark(tier) {
  const mark = svg('svg', { viewBox: '0 0 24 26', 'aria-hidden': 'true', focusable: 'false' });
  mark.append(
    svg('path', { d: 'M1.8 12.4 6.4 11v4l-4.6-1.4Z', class: 'analytics-mark-wing' }),
    svg('path', { d: 'M22.2 12.4 17.6 11v4l4.6-1.4Z', class: 'analytics-mark-wing' }),
  );
  if (tier === 1) {
    mark.append(svg('path', { d: 'M6.4 6.8 9.2 2.4l2.8 2.2 2.8-2.2 2.8 4.4-1.1 1.4H7.5Z', class: 'analytics-mark-crown' }));
  }
  mark.append(
    svg('path', { d: 'M12 6.4 21.2 9.4v7.6c0 4.5-3.9 7.6-9.2 9-5.3-1.4-9.2-4.5-9.2-9V9.4Z', class: 'analytics-mark-shield' }),
    svg('path', { d: 'M12 9.4 18.4 11.4v5.2c0 3-2.6 5.2-6.4 6.2-3.8-1-6.4-3.2-6.4-6.2v-5.2Z', class: 'analytics-mark-plate' }),
  );
  const rank = svg('text', { x: '12', y: '17.6', 'text-anchor': 'middle', class: 'analytics-mark-number' });
  rank.textContent = String(tier);
  mark.append(rank);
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
  select.replaceChildren(new Option('全部场次（本范围）', ''));
  for (const b of broadcasts) {
    // 10-17 20:00 频道甲 频道乙 — every channel this broadcast carried.
    const who = b.channels.join(' ') || DASH;
    select.append(new Option(`${formatAbsolute(b.started_at)} ${who}`, b.id));
  }
  select.value = broadcasts.some(b => b.id === keep) ? keep : '';
  syncDetailButton();
  if (!broadcasts.length) return setEmpty('audience', '此时间范围内没有转播。', thirtyDaysButton());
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
    const caption = `${formatRange(r.from, r.to)} · ${resolutionLabel(stats.resolution || expectedResolution(r.from, r.to, view.status?.retention))}`;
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

function syncDetailButton() {
  const button = $('analytics-aud-detail');
  if (button) button.hidden = !selectedBroadcast();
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
function sameChartShape(old, next) {
  return old.id === next.id
    && old.span === next.span
    && old.series.length === next.series.length
    && JSON.stringify(old.marks) === JSON.stringify(next.marks)
    && JSON.stringify(old.broadcastBand ?? null) === JSON.stringify(next.broadcastBand ?? null);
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
  const live = el('p', 'sr-only');
  live.setAttribute('aria-live', 'polite');
  fresh._pending = { ...spec, live };
  fig.append(cap, fresh, sr, live);
  figures.set(id, fig);
  return fig;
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
    const x = Math.round(u.valToPos(t, 'x')) + 0.5;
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
  const span = bandRange(band.from, band.to, u.bbox, t => u.valToPos(t, 'x'));
  if (!span) return;
  const { ctx, bbox } = u;
  ctx.save();
  ctx.fillStyle = mix(cssVar('--brand') || '#00a1d6', 0.08);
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
function uplotOptions(series, span, width, marks, broadcastBand = null) {
  const font = `11px ${cssVar('--font-sans') || 'sans-serif'}`;
  const axis = { stroke: cssVar('--text-mute'), grid: { stroke: cssVar('--line'), width: 1 }, ticks: { stroke: cssVar('--line') }, font };
  const timeFmt = (u, splits) => splits.map(s => (span <= DAY ? formatClockShort(s) : formatMonthDay(s)));
  const scales = { x: { time: true } };
  const uSeries = [{}];
  const bands = [];
  const axes = [{ ...axis, values: timeFmt }];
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
    // drawClear runs before the grid and the series, so the 场次 band can only
    // sit under the data lines; the 中断 marks belong on top of them.
    hooks: { drawClear: [u => drawBroadcastBand(u, broadcastBand)], draw: [u => drawInterrupts(u, marks)] },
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
      if (spec.live) spec.live.textContent = `${formatAbsolute(spec.stats.ts[idx])}：${spec.series.map(s => `${s.label} ${orDash(spec.stats.series?.[s.key]?.mean?.[idx])}`).join('，')}`;
    }, 250);
  };
}
// In-place repaint: the mounted instance keeps its options, its ResizeObserver
// and its keyboard handler; only the data and the spec move (R3).
function setChartData(host, spec) {
  const entry = charts.get(host);
  const next = { ...spec, live: host._spec?.live || null };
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
  const { series, span, marks, broadcastBand } = spec;
  const chart = new uPlot(uplotOptions(series, span, Math.max(240, host.clientWidth || 480), marks, broadcastBand), chartData(spec), host);
  for (const canvas of host.querySelectorAll('canvas')) canvas.setAttribute('aria-hidden', 'true');
  let frame = 0;
  const resize = new ResizeObserver(() => {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(() => { if (host.clientWidth) chart.setSize({ width: host.clientWidth, height: 180 }); });
  });
  resize.observe(host);
  host._spec = spec;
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
  $('analytics-quality-sub').textContent = resolutionLabel(stats?.resolution || expectedResolution(r.from, r.to, view.status?.retention));
  if (!stats?.ts?.length || !stats.series?.bitrate) return setEmpty('quality', '此时间范围内没有推流采样。');
  const fig = chartFigure('quality', `${formatRange(r.from, r.to)} · ${resolutionLabel(stats.resolution)}`, stats, [
    { key: 'bitrate', label: '码率 (kbps)', tone: '--brand', band: true },
    { key: 'fps', label: '帧率', tone: '--teal' },
  ], r.to - r.from, '本范围推流码率与帧率，最小–最大值以浅色带显示。');
  setBody('quality', fig, el('small', 'settings-help-text', '丢帧（ffmpeg drop=）尚未采集。'));
  markLoaded('quality');
  mountPendingCharts(bodyOf('quality'));
}
async function refreshLive() {
  if (!mounted || prefs.quality !== 'live' || hoverPause || liveInFlight || !deps.isDashboardVisible()) return;
  liveInFlight = true;
  try {
    const result = await deps.getJson('/api/network-status');
    if (!mounted || prefs.quality !== 'live') return;
    renderLive(result?.data || {});
  } catch (error) {
    setError('quality', error);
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
  if (prefs.quality === 'live') {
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
  // Keyed by the range the summary was fetched for (R3/R5).
  if (!paintChanged('calendar', view.summaryKey, [summary])) return;
  const days = Array.isArray(summary?.calendar) ? summary.calendar : [];
  if (!days.length) return setEmpty('calendar', '记录满一天后显示开播日历。');
  const coverage = summary?.coverage?.from;
  const pad = (new Date(days[0].day * 1000).getDay() + 6) % 7; // rows Monday..Sunday
  const grid = el('div', 'analytics-heatmap');
  grid.style.setProperty('--weeks', String(Math.ceil((days.length + pad) / 7)));
  for (const label of ['一', '', '三', '', '五', '', '日']) grid.append(el('span', 'analytics-heat-day', label));
  for (let i = 0; i < pad; i++) grid.append(el('span'));
  for (const d of days) {
    const cell = el('span', 'analytics-heat');
    const gap = Number.isFinite(coverage) && d.day + DAY <= coverage;
    const heat = streamHeat(d.live_secs);
    if (gap) cell.dataset.gap = '';
    else if (heat > 0) {
      cell.dataset.on = '';
      cell.style.backgroundColor = spectrumColor(heat);
    }
    if (d.failures > 0) cell.dataset.fail = '';
    cell.title = `${formatMonthDay(d.day)} · ${formatHours(d.live_secs)} 小时${d.failures > 0 ? ` · 异常 ${d.failures} 次` : ''}`;
    grid.append(cell);
  }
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
  setBody('calendar', fig);
  markLoaded('calendar');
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
function eventParams(r, cursor) {
  const anomalies = $('analytics-event-filter').value !== 'all';
  return { ...roundedRange(r), limit: 20, cursor, severity: anomalies ? 'warn,error' : undefined, ...scopeParam() };
}
function eventRow(ev) {
  const li = el('li', 'analytics-event');
  const time = el('time', '', formatRelative(ev.at));
  if (Number.isFinite(ev.at)) {
    time.dateTime = new Date(ev.at * 1000).toISOString();
    time.title = formatAbsolute(ev.at);
  }
  const tone = ev.severity === 'error' ? 'analytics-dot-danger' : ev.severity === 'warn' ? 'status-scheduled' : 'status-live';
  const dot = el('span', `status-indicator ${tone}`);
  dot.setAttribute('aria-hidden', 'true');
  const title = el('span', 'analytics-event-title');
  title.append(el('span', 'sr-only', ev.severity === 'error' ? '异常：' : ev.severity === 'warn' ? '警告：' : '正常：'), document.createTextNode(ev.title || ev.kind || DASH));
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
function renderEvents(data, append = false) {
  // A non-append repaint of the same page of events changes nothing (R3).
  if (!append && !paintChanged('events', rangeKey(view.range), [data])) return;
  const items = Array.isArray(data?.items) ? data.items : [];
  let list = bodyOf('events')?.querySelector('.analytics-events');
  if (!append || !list) {
    if (!items.length) return setEmpty('events', EVENTS_EMPTY);
    list = el('ol', 'analytics-events');
    setBody('events', list);
  }
  list.append(...items.map(eventRow));
  view.eventsCursor = data?.next_cursor ?? null;
  bodyOf('events').querySelector('.analytics-more')?.remove();
  if (view.eventsCursor) {
    const more = el('button', 'btn-ghost compact-btn analytics-more', '加载更多');
    more.type = 'button';
    more.addEventListener('click', async () => {
      more.disabled = true;
      const controller = eventsController;
      try {
        const data = await history('events', eventParams(view.range, view.eventsCursor), { signal: controller?.signal });
        if (mounted && controller === eventsController) { applyRetention(data); renderEvents(data, true); }
      } catch (error) {
        if (!mounted || controller !== eventsController || error?.name === 'AbortError') return;
        more.disabled = false;
        more.textContent = `加载失败：${errorText(error)}`;
      }
    });
    bodyOf('events').append(more);
  }
  markLoaded('events');
}

// ---------- 本场详情 ----------
// A 场 is one Bilibili live and a 段 is one channel stretch inside it. The
// dialog shows the whole 场: audience totals belong to the live, and the
// per-channel samples are concatenated into one chart with a yellow 中断 mark
// at each switch, so A→B→A reads as one 场 with two breaks instead of three
// pages that hide the shape of the night.
function openBroadcast(group) {
  if (!group?.segments?.length) return;
  const dialog = $('analytics-detail');
  if (!dialog.open) dialog.showModal?.();
  $('analytics-detail-title').focus();
  showBroadcast(group);
}

function openSessionDetail(id) {
  const group = broadcastOfSession(id);
  if (group) return openBroadcast(group);
  // Older than the loaded range: read that one session and show it alone.
  detailController?.abort();
  const controller = detailController = new AbortController();
  const dialog = $('analytics-detail');
  if (!dialog.open) dialog.showModal?.();
  const body = $('analytics-detail-body');
  destroyChartsIn(body);
  body.replaceChildren(el('div', 'empty-state', '正在加载…'));
  history('sessions', { id, ...scopeParam() }, { signal: controller.signal })
    .then(res => {
      if (!mounted || controller !== detailController) return;
      const [group] = broadcastGroups(res?.items || []);
      if (group) showBroadcast(group);
      else body.replaceChildren(el('div', 'empty-state', '未找到该场转播。'));
    })
    .catch(error => {
      if (!mounted || controller !== detailController || error?.name === 'AbortError') return;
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
  $('analytics-detail-title').textContent = '本场详情';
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
  try {
    // One query for every 段: the route resolves the member sessions itself
    // and takes the span from them, so the series arrive already stitched.
    const stats = await history('stats', {
      session: segments.flatMap(seg => seg.eids.split(',')).join(','),
      metrics: 'bitrate,fps,speed,online,watched',
      max_points: Math.min(2000, Math.max(240, body.clientWidth || 600)), ...scopeParam(),
    }, { signal: controller.signal });
    if (!mounted || controller !== detailController) return;
    if (stats?.ts?.length) {
      const span = groupSpan(group) || DAY;
      charts.append(chartFigure('detail-aud', resolutionLabel(stats.resolution), stats, [
        { key: 'online', label: '在线', tone: '--brand' }, { key: 'watched', label: '看过（累计）', tone: '--teal' },
      ], span, '本场在线人数与看过人数；黄色虚线是频道中断。', marks));
      charts.append(chartFigure('detail-q', resolutionLabel(stats.resolution), stats, [
        { key: 'bitrate', label: '码率 (kbps)', tone: '--brand', band: true }, { key: 'fps', label: '帧率', tone: '--teal' },
      ], span, '本场推流码率与帧率；黄色虚线是频道中断。', marks));
      mountPendingCharts(charts);
    } else {
      charts.append(el('small', 'settings-help-text', '本场没有推流采样。'));
    }
    charts.append(el('small', 'settings-help-text', AUDIENCE_HINT));
  } catch (error) {
    if (!mounted || controller !== detailController || error?.name === 'AbortError') return;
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

async function refresh({ force = false } = {}) {
  if (!mounted) return;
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
  view.range = r;
  view.sessions = [];
  view.sessionsKey = null;
  view.summary = null;
  view.summaryKey = null;
  view.stats = null;
  view.statsKey = null;
  const live = () => mounted && gen === generation;
  const button = $('analytics-refresh-btn');
  button.disabled = true;
  const done = () => { if (gen === generation) button.disabled = false; };
  // Panels already on screen keep their content and only get the out-of-flow
  // refresh badge (R4); the empty ones get the loading line.
  const roundKeys = ['strip', 'hours', 'duration-rank', 'audience', 'reliability', 'calendar', 'nodes', 'events'];
  if (prefs.quality === 'range') roundKeys.push('quality');
  for (const key of roundKeys) setPending(key);
  showNotice('');
  resetRetention();

  let status;
  try {
    status = await history('status', {}, { signal: controller.signal });
  } catch (error) {
    if (!live()) return;
    done();
    if (error instanceof NotSupported) { emptyAll(NOT_SUPPORTED); return; }
    showNotice(`无法读取统计数据：${errorText(error)}。实时数据不受影响。`, 'danger');
    const logs = el('button', 'btn-secondary compact-btn analytics-logs-btn', '查看日志');
    logs.type = 'button';
    logs.addEventListener('click', () => document.getElementById('tab-logs')?.click());
    $('analytics-notice').append(document.createTextNode(' '), logs);
    for (const key of ['strip', 'hours', 'audience', 'reliability', 'calendar', 'events']) setError(key, error);
    return;
  }
  if (!live()) return;
  view.status = status;
  $('analytics-retention').textContent = retentionLine(status?.retention);
  const scopeLabel = prefs.scope || '全部节点';
  // /status describes only this node. Always request the selected scope,
  // including on a new standby or a node whose local recording is disabled.
  restoreOrder();
  let oldest = localHistoryScope(status, prefs.scope) ? status?.oldest_at : null;
  const paintCoverage = () => {
    $('analytics-coverage').textContent = Number.isFinite(oldest)
      ? coverageLine(Math.max(r.from, oldest), r.to, scopeLabel, localHourOffset())
      : '此范围暂无记录';
  };
  paintCoverage();
  const span = roundedRange(r);
  const bucket = bucketFor(r).bucket;
  const width = Math.min(2000, Math.max(240, Math.round(bodyOf('audience')?.clientWidth || 800)));
  const tz = -new Date().getTimezoneOffset();
  let failures = 0;
  let hasData = false;
  let hasMissing = false;
  let scopedStats = null;
  let scopedSessions = null;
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
      renderDurationRank(r);
    }
    if (scopedStats) renderAudience(scopedStats, r);
  };
  const paintSessions = data => {
    if (!live()) return;
    view.sessions = Array.isArray(data?.items) ? data.items : [];
    scopedSessions = view.sessions;
    view.sessionsKey = currentKey;
    renderStrips(view.sessions, r, oldest);
    renderDurationRank(r);
    meta('sessions', data);
    if (scopedStats) renderAudience(scopedStats, r);
  };
  const load = (name, params, keys, paint, signal = controller.signal) => {
    const current = () => live() && !signal.aborted;
    const pending = tone => { for (const key of keys) setPending(key, tone); };
    return history(name, params, {
      signal,
      // Cached data is on screen while the fresh copy is in flight (R4).
      onCached: data => { if (current()) { stale.add(name); paint(data); pending(''); } },
    }).then(data => {
      if (!current()) return;
      stale.delete(name);
      for (const key of keys) clearPending(key);
      paint(data);
    }, error => {
      if (!current() || error?.name === 'AbortError') return;
      failures++;
      if (stale.has(name)) pending('error');
      else keys.forEach(key => setError(key, error));
      if (name === 'summary' && !stale.has(name)) renderKpis(null, r, true);
    });
  };
  await Promise.allSettled([
    load('summary', { ...span, bucket, tz_offset_min: tz, calendar: 1, ...scopeParam() }, ['hours', 'reliability', 'calendar', 'nodes'], paintSummary),
    load('sessions', { ...span, limit: 500, ...scopeParam() }, ['strip', 'duration-rank'], paintSessions),
    load('stats', { ...span, metrics: 'bitrate,fps,speed,online,watched', max_points: width, ...scopeParam() }, ['audience', ...(prefs.quality === 'range' ? ['quality'] : [])], paintStats),
    load('events', eventParams(r), ['events'], data => {
      eventsRetention = data;
      meta('events', data);
      renderEvents(data);
    }, eventController.signal),
  ]);
  if (live()) {
    done();
    if (failures >= 3) showNotice('无法读取统计数据：多个模块加载失败。实时数据不受影响。', 'danger');
    else if (!failures && !hasMissing) {
      const notice = historyStateNotice(status, prefs.scope, hasData);
      if (notice) showNotice(notice.text, notice.tone);
    }
  }
}

function selectRange(range) {
  prefs.range = range;
  writePref('analyticsRange', range);
  for (const input of root.querySelectorAll('input[name="analytics-range"]')) input.checked = input.value === range.preset;
  $('analytics-custom').hidden = range.preset !== 'custom';
  refresh();
}

function startAutoRefresh() {
  clearInterval(autoTimer);
  autoTimer = 0;
  const secs = Number($('analytics-autorefresh').value);
  if (secs > 0) {
    autoTimer = setInterval(() => {
      if (!hoverPause && deps.isDashboardVisible() && !$('analytics-detail').open) refresh({ force: true });
    }, secs * 1000);
  }
}

function toDateInput(sec) {
  const d = new Date(sec * 1000);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;
}

function bindControls() {
  for (const input of root.querySelectorAll('input[name="analytics-range"]')) {
    input.checked = input.value === (prefs.range?.preset || '7d');
    input.addEventListener('change', () => {
      if (input.value === 'custom') {
        $('analytics-custom').hidden = false;
        const r = resolvedRange();
        $('analytics-from').value ||= toDateInput(r.from);
        $('analytics-to').value ||= toDateInput(r.to);
        return;
      }
      selectRange({ preset: input.value });
    });
  }
  $('analytics-custom').hidden = prefs.range?.preset !== 'custom';
  $('analytics-apply').addEventListener('click', () => {
    const result = customRange($('analytics-from').value, $('analytics-to').value, view.status?.retention?.rollup_days);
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
  $('analytics-aud-session').addEventListener('change', () => { renderAudience(view.stats, view.range); syncDetailButton(); });
  // Keyboard path to 单场详情 (W2, W10): a real button next to the select.
  $('analytics-aud-detail').addEventListener('click', () => {
    const broadcast = selectedBroadcast();
    if (broadcast) openBroadcast(broadcast, 0);
  });
  $('analytics-event-filter').addEventListener('change', async () => {
    eventsController?.abort();
    const controller = eventsController = new AbortController();
    try {
      const d = await history('events', eventParams(view.range), { signal: controller.signal });
      if (mounted && controller === eventsController) { reloadEventsRetention(d); renderEvents(d); }
    } catch (error) {
      if (mounted && controller === eventsController && error?.name !== 'AbortError') setError('events', error);
    }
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
    detailController?.abort();
    detailController = null;
    destroyChartsIn($('analytics-detail-body'));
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
    if (!mounted) return;
    channelPhotos = photoIndex(reply?.data);
    repaintChannelRanks();
  }, () => {});
  deps.getJson('/api/channels', { signal }).then(reply => {
    if (!mounted) return;
    channelConfigIds = youtubeChannelIds(reply?.channels);
    repaintChannelRanks();
  }, () => {});
}

export function mountAnalytics(container, injected) {
  if (!root) {
    deps = injected;
    historyClient = createHistoryClient((path, options) => deps.getJson(path, options));
    root = container;
    bindControls();
  }
  mounted = true;
  themeObserver?.disconnect();
  themeObserver = new MutationObserver(rebuildCharts);
  themeObserver.observe(document.documentElement, { attributes: true, attributeFilter: ['class'] });
  startLive();
  startAutoRefresh();
  loadChannelPhotos();
  refresh();
}

export function unmountAnalytics() {
  if (!mounted) return;
  mounted = false;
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
  if (mounted && deps.isDashboardVisible()) refresh();
}
