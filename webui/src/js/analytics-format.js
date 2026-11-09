// analytics-format.js — pure helpers for the 统计 view. No DOM, no network,
// no uPlot. History timestamps from /api/history/* are unix seconds; every
// helper here takes seconds unless its name says otherwise.

// Self-contained on purpose: this file is bundled into the lazy analytics.js
// chunk, and importing an app module that main.js also uses would make
// esbuild emit a third shared chunk, which build.mjs rejects.
export function localHourOffset(date = new Date()) {
  return Math.round(-date.getTimezoneOffset() / 60);
}

// Mirrors `MISSING` in format.js: same glyph, kept as a literal because this
// chunk must not import an app module.
export const DASH = '--';

const countFmt = new Intl.NumberFormat('zh-CN', { maximumFractionDigits: 0 });
const oneDecimal = new Intl.NumberFormat('zh-CN', { maximumFractionDigits: 1 });
const pad = n => String(n).padStart(2, '0');
const isNum = value => typeof value === 'number' && Number.isFinite(value);

// `--` for anything the API left empty (null, undefined, NaN, ±Infinity).
export function orDash(value, fmt = formatCount) {
  return isNum(value) ? fmt(value) : DASH;
}

export function formatCount(value) {
  return isNum(value) ? countFmt.format(Math.round(value)) : DASH;
}

export function formatHours(secs) {
  return isNum(secs) ? oneDecimal.format(Math.max(0, secs) / 3600) : DASH;
}

export function formatPercent(ratio) {
  return isNum(ratio) ? `${oneDecimal.format(ratio * 100)}%` : DASH;
}

export function formatMonthDay(sec) {
  const d = new Date(sec * 1000);
  return `${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
}

export function formatClockShort(sec) {
  const d = new Date(sec * 1000);
  return `${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

// `MM-DD HH:mm`, with the year in front once it is more than a year old.
export function formatAbsolute(sec, nowSec = Date.now() / 1000, withYear = nowSec - sec > 365 * 86400) {
  if (!isNum(sec)) return DASH;
  const base = `${formatMonthDay(sec)} ${formatClockShort(sec)}`;
  return withYear ? `${new Date(sec * 1000).getFullYear()}-${base}` : base;
}

export function formatRelative(sec, nowSec = Date.now() / 1000) {
  if (!isNum(sec)) return DASH;
  const diff = Math.max(0, nowSec - sec);
  if (diff < 60) return '刚刚';
  if (diff < 3600) return `${Math.floor(diff / 60)} 分钟前`;
  if (diff < 86400) return `${Math.floor(diff / 3600)} 小时前`;
  return formatAbsolute(sec, nowSec);
}

export function formatRange(from, to, nowSec = Date.now() / 1000) {
  return `${formatAbsolute(from, nowSec)} ～ ${formatAbsolute(to, nowSec)}`;
}

export function formatOffset(offset = localHourOffset()) {
  return `(UTC${offset >= 0 ? '+' : '−'}${Math.abs(offset)})`;
}

// KPI change against prev_kpis. `invert` for metrics where lower is better
// (failures, recovery time).
export function formatDelta(value, unit = '', invert = false) {
  if (!isNum(value)) return { text: DASH, tone: '' };
  // Sign and tone follow the value as printed (one decimal), so 0.04 is ±0.
  const shown = Math.round(value * 10) / 10;
  const sign = shown > 0 ? '+' : shown < 0 ? '−' : '±';
  const good = invert ? shown < 0 : shown > 0;
  return { text: `${sign}${oneDecimal.format(Math.abs(shown))}${unit}`, tone: shown === 0 ? '' : good ? 'good' : 'bad' };
}

export function resolutionLabel(resolution) {
  switch (resolution) {
    case 'raw': return '原始采样';
    case '1m': return '每分钟汇总';
    case '5m': return '每 5 分钟汇总';
    case '15m': return '每 15 分钟汇总';
    case '1h': return '每小时汇总';
    default: return '未知';
  }
}

const DAY = 86400;
export const HISTORY_MAX_DAYS = 730;
const PRESET_DAYS = Object.freeze({ '24h': 1, '7d': 7, '30d': 30, '90d': 90, '1y': 365, '2y': HISTORY_MAX_DAYS });

export function displayStepLabel(step) {
  if (!Number.isSafeInteger(step) || step <= 0) return '未知';
  for (const [seconds, unit] of [[DAY, '天'], [3600, '小时'], [60, '分钟'], [1, '秒']]) {
    if (step % seconds === 0) return `每 ${formatCount(step / seconds)} ${unit}`;
  }
}

export function precisionLine(stats) {
  return `显示步长：${displayStepLabel(stats?.step)} · 数据精度：${resolutionLabel(stats?.resolution)}`;
}

export function bucketFor(range) {
  if (range?.preset === '24h') return { bucket: 'hour', label: '每小时' };
  if (range?.preset === '7d') return { bucket: '6h', label: '每 6 小时' };
  if (['30d', '90d', '1y', '2y'].includes(range?.preset)) return { bucket: 'day', label: '每天' };
  return isNum(range?.to) && isNum(range?.from) && range.to - range.from > 3 * DAY ? { bucket: 'day', label: '每天' } : { bucket: 'hour', label: '每小时' };
}

export function presetRange(preset, nowSec = Math.floor(Date.now() / 1000)) {
  if (!Object.hasOwn(PRESET_DAYS, preset)) throw new Error(`unknown range preset: ${preset}`);
  const span = PRESET_DAYS[preset] * DAY;
  return { preset, from: nowSec - span, to: nowSec };
}

// Retention copy from /api/history/status `retention`.
export function retentionLine(retention) {
  const r = retention || {};
  return `本节点生效保留：原始采样 ${orDash(r.raw_days)} 天 · 指标 ${orDash(r.rollup_days)} 天 · 逐条明细 ${orDash(r.event_days)} 天。`;
}

export function retentionTierRows(retention) {
  return (Array.isArray(retention?.tiers) ? retention.tiers : [])
    .filter(tier => isNum(tier?.from_days) && isNum(tier.to_days) && tier.from_days >= 0 && tier.to_days > tier.from_days)
    .map(tier => ({ age: `${formatCount(tier.from_days)}–${formatCount(tier.to_days)} 天`, precision: displayStepLabel(tier.step_seconds) }));
}

export function coverageLine(from, to, scopeLabel = '全部节点', offset = localHourOffset(), nowSec = to) {
  if (!isNum(from)) return '尚未开始记录';
  return `现存覆盖：${formatAbsolute(from, nowSec, true)} ～ ${formatAbsolute(to, nowSec, true)} ${formatOffset(offset)} · ${scopeLabel}`;
}

// Relay health strip (W8/W9). Worst state per cell wins:
// fail > warn > live > idle > gap. Cells entirely before `coverageFrom`
// are 'gap' (未记录). An open session (ended_at null) runs to `to`.
const RANK = { gap: 0, idle: 1, live: 2, warn: 3, fail: 4 };
export function stripCells(sessions, from, to, count = 48, coverageFrom = from) {
  const width = (to - from) / count;
  const cells = Array.from({ length: count }, (_, i) => {
    const start = from + i * width;
    return { start, end: start + width, state: isNum(coverageFrom) && start + width <= coverageFrom ? 'gap' : 'idle' };
  });
  const paint = (a, b, state) => {
    if (!(b > a)) return;
    const first = Math.max(0, Math.floor((a - from) / width));
    const last = Math.min(count - 1, Math.ceil((b - from) / width) - 1);
    for (let i = first; i <= last; i++) {
      const cell = cells[i];
      if (cell.end > a && cell.start < b && RANK[state] > RANK[cell.state]) cell.state = state;
    }
  };
  for (const session of Array.isArray(sessions) ? sessions : []) {
    const start = session.started_at;
    if (!isNum(start)) continue;
    const end = isNum(session.ended_at) ? session.ended_at : to;
    paint(Math.max(from, start), Math.min(to, end), 'live');
    for (const gap of Array.isArray(session.gaps) ? session.gaps : []) {
      if (!Array.isArray(gap) || !isNum(gap[0])) continue;
      const [a, b, kind] = gap;
      paint(Math.max(from, a), Math.min(to, isNum(b) ? b : end), kind === 'failed' ? 'fail' : 'warn');
    }
  }
  return cells;
}

// SVG path for a sparkline. Keeps the min and max of each pixel column so
// spikes survive downsampling, never emits more than `maxPoints` points, and
// breaks the line at null samples.
export function sparkPath(values, min, max, w, h, maxPoints = 240) {
  const list = Array.isArray(values) ? values : [];
  if (!list.length || !(w > 0) || !(h > 0)) return '';
  let lo = isNum(min) ? min : Infinity;
  let hi = isNum(max) ? max : -Infinity;
  if (!isNum(min) || !isNum(max)) {
    for (const v of list) {
      if (!isNum(v)) continue;
      if (!isNum(min) && v < lo) lo = v;
      if (!isNum(max) && v > hi) hi = v;
    }
  }
  if (!isNum(lo) || !isNum(hi)) return '';
  const span = hi - lo || 1;
  const columns = Math.max(1, Math.min(maxPoints >> 1, Math.floor(w)));
  const step = list.length > 1 ? w / (list.length - 1) : 0;
  const y = v => +(h - ((Math.min(hi, Math.max(lo, v)) - lo) / span) * h).toFixed(2);
  const points = [];
  if (list.length <= maxPoints) {
    list.forEach((v, i) => points.push(isNum(v) ? [+(i * step).toFixed(2), y(v)] : null));
  } else {
    const per = list.length / columns;
    for (let c = 0; c < columns; c++) {
      const slice = list.slice(Math.floor(c * per), Math.floor((c + 1) * per)).filter(isNum);
      if (!slice.length) { points.push(null); continue; }
      const x = +((c / (columns - 1 || 1)) * w).toFixed(2);
      const a = Math.min(...slice), b = Math.max(...slice);
      points.push([x, y(a)]);
      if (b !== a) points.push([x, y(b)]);
    }
  }
  let d = '', pen = false;
  for (const p of points) {
    if (!p) { pen = false; continue; }
    d += `${pen ? 'L' : 'M'}${p[0]} ${p[1]}`;
    pen = true;
  }
  return d;
}

// Success ring: stroke-dasharray pairs for an SVG circle of the given
// circumference. `rate` is null when nothing happened in the range.
export function ringArcs(ok, fail, circumference = 100) {
  const good = isNum(ok) && ok > 0 ? ok : 0;
  const bad = isNum(fail) && fail > 0 ? fail : 0;
  const total = good + bad;
  if (!total) return { rate: null, ok: `0 ${circumference}`, fail: `0 ${circumference}`, failOffset: 0 };
  const okLen = +((good / total) * circumference).toFixed(3);
  const failLen = +(circumference - okLen).toFixed(3);
  return { rate: good / total, ok: `${okLen} ${+(circumference - okLen).toFixed(3)}`, fail: `${failLen} ${okLen}`, failOffset: -okLen };
}

// ---------------------------------------------------------------------------
// Bilibili audience (W3 "Audience caveats", implement.md Phase 1 step 5).

// StopLiveData fields kept by the backend. Everything else in the reply
// (HamsterRmb and any future field) is dropped. LiveTime is kept raw only and
// never used for duration.
export const STOP_LIVE_DATA_FIELDS = Object.freeze({
  LiveTime: 'live_time', AddFans: 'add_fans', NewFansClub: 'new_fans_club',
  DanmuNum: 'danmu', MaxOnline: 'max_online', WatchedCount: 'watched',
});
// Count fields kept from a valid summary. 新增粉丝团 and 最大在线 stay in the
// payload so a negative sentinel still rejects the whole reply; the 观众 tiles
// do not show them.
export const BILI_TOTAL_KEYS = Object.freeze(['watched', 'danmu', 'add_fans', 'new_fans_club']);
const EMPTY_TOTALS = Object.freeze({ watched: null, danmu: null, add_fans: null, new_fans_club: null, max_online: null });

// Mirrors the backend rule for a raw StopLiveData reply: valid only when
// code == 0 and no kept field is negative (an unknown live_key answers code 0
// with -999999 sentinels); -101 = not logged in. A failed reply yields NULL
// totals. Used by the mock and as the reference for Scout's parser tests.
export function stopLiveDataToBili(reply) {
  const data = reply && typeof reply.data === 'object' && reply.data ? reply.data : {};
  const kept = {};
  for (const [field, key] of Object.entries(STOP_LIVE_DATA_FIELDS)) {
    if (field in data) kept[key] = data[field];
  }
  const values = Object.values(kept);
  const valid = reply?.code === 0 && values.every(v => isNum(v) && v >= 0);
  if (!valid) return { state: 'failed', ...EMPTY_TOTALS };
  const out = { state: 'ok' };
  for (const key of [...BILI_TOTAL_KEYS, 'max_online']) out[key] = isNum(kept[key]) ? kept[key] : null;
  return out;
}

// Defensive reading of `sessions[].bili` from /api/history/sessions. Totals
// are trusted only for state 'ok' with no negative or non-numeric count; any
// sentinel (-999999) or other negative turns the whole summary into a failed
// one, so the UI never prints a raw sentinel. online_peak comes from our own
// danmaku samples, so it survives a failed or pending summary.
export function biliTotals(bili) {
  if (!bili || typeof bili !== 'object') return { state: 'none', online_peak: null, watched_source: null, ...EMPTY_TOTALS };
  const peak = isNum(bili.online_peak) && bili.online_peak >= 0 ? bili.online_peak : null;
  const fields = [...BILI_TOTAL_KEYS, 'max_online'];
  const bad = fields.some(key => bili[key] != null && !(isNum(bili[key]) && bili[key] >= 0));
  const state = ['pending', 'ok', 'failed', 'skipped'].includes(bili.state) ? bili.state : 'failed';
  const out = { state: state === 'ok' && bad ? 'failed' : state, online_peak: peak, watched_source: null, ...EMPTY_TOTALS };
  if (state === 'ok' && !bad) {
    for (const key of fields) out[key] = isNum(bili[key]) ? bili[key] : null;
    if (out.watched !== null) out.watched_source = 'summary';
  }
  // This provenance is supplied by the history query from room samples.
  // It never turns a positive field in a rejected provider reply into a total.
  if (!bad && bili.watched_source === 'sample' && isNum(bili.watched) && bili.watched >= 0) {
    out.watched = bili.watched;
    out.watched_source = 'sample';
  }
  return out;
}

// Range totals must come from the server, which deduplicates a Bilibili live
// broadcast relayed by several nodes and includes sessions beyond list limits.
export function rangeAudience(kpis) {
  const out = { state: 'range', online_peak: null, watched_source: null, ...EMPTY_TOTALS };
  for (const key of ['online_peak', ...BILI_TOTAL_KEYS, 'max_online']) {
    if (isNum(kpis?.[key]) && kpis[key] >= 0) out[key] = kpis[key];
  }
  if (out.watched !== null) {
    out.watched_source = ['sample', 'mixed'].includes(kpis?.watched_source) ? kpis.watched_source : 'summary';
  }
  return out;
}

export function watchedSourceLabel(source) {
  if (source === 'sample') return '最后采样';
  if (source === 'mixed') return '汇总与采样合计';
  return '';
}

// Sub-label for a totals tile: pending → 结束后汇总; no key → 无 B 站汇总.
export function biliStateLabel(state) {
  if (state === 'pending') return '结束后汇总';
  if (state === 'skipped') return '无 B 站汇总';
  if (state === 'failed') return '汇总获取失败';
  return '';
}

// Range totals over sessions. A field is summed only over sessions whose
// summary is valid; with none it stays null (`--`). max_online stays in the
// aggregate for callers that still read the payload; the 观众 tiles omit it.
export function aggregateAudience(sessions) {
  const list = (Array.isArray(sessions) ? sessions : []).map(s => biliTotals(s?.bili));
  const ok = list.filter(t => t.state === 'ok');
  const sum = key => {
    const vals = ok.map(t => t[key]).filter(isNum);
    return vals.length ? vals.reduce((a, b) => a + b, 0) : null;
  };
  const peaks = list.map(t => t.online_peak).filter(isNum);
  const maxes = ok.map(t => t.max_online).filter(isNum);
  return {
    sessions: list.length, summarized: ok.length, pending: list.filter(t => t.state === 'pending').length,
    online_peak: peaks.length ? Math.max(...peaks) : null,
    watched: sum('watched'), danmu: sum('danmu'), add_fans: sum('add_fans'), new_fans_club: sum('new_fans_club'),
    max_online: maxes.length ? Math.max(...maxes) : null,
  };
}

// Session duration from bilistream's own start/end times (never LiveTime).
// An open session runs to `nowSec`.
export function sessionDuration(session, nowSec = Date.now() / 1000) {
  const start = session?.started_at;
  if (!isNum(start)) return null;
  const end = isNum(session.ended_at) ? session.ended_at : nowSec;
  return Math.max(0, end - start);
}

export function formatSessionDuration(secs) {
  if (!isNum(secs)) return DASH;
  const total = Math.max(0, Math.round(secs));
  const h = Math.floor(total / 3600), m = Math.floor((total % 3600) / 60);
  if (h) return `${h} 小时 ${m} 分`;
  if (m) return `${m} 分钟`;
  return `${total} 秒`;
}

// Legacy raw-versus-minute rule retained for the synthetic baseline tests.
// Display captions use only the returned stats.resolution and stats.step.
export function expectedResolution(from, to, retention, nowSec = Date.now() / 1000) {
  const rawDays = retention?.raw_days;
  if (!isNum(from) || !isNum(to) || !isNum(rawDays) || !(to > from)) return '1m';
  return to - from <= 3 * DAY && from >= nowSec - rawDays * DAY ? 'raw' : '1m';
}

// Custom range from two <input type="date"> values (local days, end day
// inclusive). Errors use the W5 copy.
export function customRange(fromDate, toDate, _localRetentionDays, nowSec = Math.floor(Date.now() / 1000)) {
  const parse = text => {
    const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(text || '');
    if (!match) return NaN;
    const year = Number(match[1]);
    const month = Number(match[2]) - 1;
    const day = Number(match[3]);
    const date = new Date(year, month, day);
    return date.getFullYear() === year && date.getMonth() === month && date.getDate() === day ? date.getTime() / 1000 : NaN;
  };
  const from = parse(fromDate);
  const endDay = parse(toDate);
  if (!isNum(from) || !isNum(endDay)) return { error: '请选择开始日期和结束日期' };
  const end = new Date(endDay * 1000);
  end.setDate(end.getDate() + 1);
  const to = Math.min(nowSec, end.getTime() / 1000);
  if (!(to > from)) return { error: '开始日期须早于结束日期' };
  if (to - from > HISTORY_MAX_DAYS * DAY || from < nowSec - HISTORY_MAX_DAYS * DAY) return { error: `仅可查询最近 ${HISTORY_MAX_DAYS} 天` };
  return { preset: 'custom', from, to };
}

// Partial-data line (W4/W9). `detail` is server text and goes only into title.
const MISSING_REASON = { timeout: '未响应', unreachable: '无法连接', auth_failed: '节点认证失败', unsupported: '版本过旧，不支持统计', error: '读取失败' };
export function missingNodeText(missing) {
  const list = Array.isArray(missing) ? missing.filter(m => m && m.node_id) : [];
  if (!list.length) return null;
  const groups = new Map();
  for (const m of list) {
    const copy = MISSING_REASON[m.reason] || '读取失败';
    if (!groups.has(copy)) groups.set(copy, []);
    groups.get(copy).push(m);
  }
  const parts = [...groups].map(([copy, nodes]) => `${nodes.map(n => n.node_id).join('、')} ${copy}`);
  return {
    text: `部分数据缺失：${parts.join('；')}，以下统计不含这些节点。`,
    nodes: list.map(m => ({ node_id: String(m.node_id), reason: MISSING_REASON[m.reason] || '读取失败', title: typeof m.detail === 'string' ? m.detail : '' })),
  };
}

// Cluster-wide 清理历史 (W19): one report covering every node that answered.
// A node that is relaying, unreachable or too old still holds rows, so its
// reason is a danger line naming it rather than a silently shorter total.
export function cleanNotice(data) {
  const rows = isNum(data?.rows) ? data.rows : 0;
  const nodes = Array.isArray(data?.nodes) ? data.nodes.filter(n => n && n.node_id) : [];
  const failed = Array.isArray(data?.failed) ? data.failed.filter(f => f && f.node_id) : [];
  const count = nodes.length || 1;
  if (!failed.length) return { text: `已清理 ${rows} 行历史（${count} 台节点），从此刻起一起重新记录。`, tone: '' };
  const names = failed.map(f => `${f.node_id} ${typeof f.reason === 'string' && f.reason ? f.reason : '未清理'}`).join('、');
  return { text: `已清理 ${rows} 行（${count} 台节点）；${names} 仍保留旧记录，请停止转播或恢复节点后再试。`, tone: 'danger' };
}

// Share of a day, capped at 24 hours. 0 means no stream time.
export function streamHeat(secs) {
  if (!isNum(secs) || secs <= 0) return 0;
  return Math.min(1, secs / 86400);
}

export function spectrumColor(value) {
  if (!isNum(value) || value <= 0) return 'var(--heat-0)';
  const position = Math.min(1, value) * 3;
  const lower = Math.min(2, Math.floor(position));
  const weight = Math.round((position - lower) * 10000) / 100;
  return `color-mix(in srgb, var(--heat-${lower + 1}) ${100 - weight}%, var(--heat-${lower + 2}) ${weight}%)`;
}

// One 场 per Bilibili live (`live:…`) or, when that id was never stored, per
// YouTube/Twitch/Niconico broadcast (`src:…`). A 场 can switch source channel
// mid-live, so it splits into 段: contiguous stretches of one channel in relay
// order. A channel that comes back later starts a new 段 — that is the unit an
// operator sees in the strip and pages through in 本场详情.
export function broadcastGroups(sessions) {
  const groups = new Map();
  for (const session of Array.isArray(sessions) ? sessions : []) {
    if (!session || typeof session !== 'object') continue;
    const key = session.broadcast_id || `session:${session.id}`;
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key).push(session);
  }
  const out = [];
  for (const [id, members] of groups) {
    members.sort((a, b) => (a.started_at || 0) - (b.started_at || 0));
    // A broadcast keeps its B站 live id while the relay switches source
    // channel (priority switch), so name every channel it carried, once, in
    // relay order. The video ids would then read as if one channel played them.
    const channels = [...new Set(members.map(s => s.channel_name || s.channel_id).filter(Boolean))];
    const spans = [];
    for (const member of members) {
      const last = spans[spans.length - 1];
      if (last && last.platform === member.platform && last.channel_id === member.channel_id) {
        last.members.push(member);
      } else {
        spans.push({ platform: member.platform, channel_id: member.channel_id, members: [member] });
      }
    }
    out.push({
      id,
      started_at: members[0].started_at,
      ended_at: spanEnd(members),
      channels,
      segments: spans.map(segmentView),
      bili: broadcastAudience(members),
    });
  }
  out.sort((a, b) => (b.started_at || 0) - (a.started_at || 0));
  return out;
}

// A 场次 stays open until every member has a numeric ended_at. Filling a
// missing end with 0 and taking max closed the group at the first finished
// 段, so the 本场 band covered minutes of a hours-long live.
function spanEnd(members) {
  const ended = members.map(s => s.ended_at).filter(isNum);
  return ended.length === members.length && ended.length ? Math.max(...ended) : null;
}

// One 段: the sessions that relayed this channel back to back. Durations and
// runs add up, because an interruption restarts ffmpeg inside the same 段.
function segmentView(span, index) {
  const { members } = span;
  const named = members.find(s => s.channel_name) || members[0];
  const last = members[members.length - 1];
  const total = key => members.reduce((n, s) => n + (Number(s[key]) || 0), 0);
  return {
    index,
    platform: span.platform,
    channelId: span.channel_id,
    channelName: named?.channel_name || named?.channel_id || '',
    members,
    eids: members.map(s => String(s.id)).join(','),
    started_at: members[0].started_at,
    ended_at: spanEnd(members),
    nodes: [...new Set(members.map(s => s.node).filter(Boolean))],
    runs: total('runs'),
    restarts: total('restarts'),
    failures: total('failures'),
    stuck: total('stuck'),
    interruptions: members.length - 1,
    end: sessionEnd(last),
  };
}

function broadcastAudience(members) {
  const totals = members.map(s => biliTotals(s?.bili));
  const ok = totals.filter(t => t.state === 'ok');
  const pick = key => {
    const vals = ok.map(t => t[key]).filter(isNum);
    return vals.length ? Math.max(...vals) : null;
  };
  const peaks = totals.map(t => t.online_peak).filter(isNum);
  const state = ok.length ? 'ok'
    : totals.some(t => t.state === 'pending') ? 'pending'
    : totals.some(t => t.state === 'failed') ? 'failed'
    : totals.some(t => t.state === 'skipped') ? 'skipped'
    : 'none';
  let watched = pick('watched');
  let watched_source = watched != null ? 'summary' : null;
  if (watched == null) {
    const samples = totals.filter(t => t.watched_source === 'sample' && isNum(t.watched));
    if (samples.length) {
      watched = Math.max(...samples.map(t => t.watched));
      watched_source = 'sample';
    }
  }
  return {
    state, online_peak: peaks.length ? Math.max(...peaks) : null, watched_source,
    watched, danmu: pick('danmu'), add_fans: pick('add_fans'),
  };
}

const PLATFORM_KEY = { YT: 'youtube', TW: 'twitch', NC: 'niconico' };
const PLATFORM_NAME = { YT: 'YouTube', TW: 'Twitch', NC: 'Niconico' };
export function platformKey(code) { return PLATFORM_KEY[code] || 'niconico'; }
export function platformName(code) { return PLATFORM_NAME[code] || String(code || DASH); }

// Failure-reason labels (W5 推流可靠性). The keys are the classes the backend
// actually stores: `native_diagnostic_class` (src/plugins/ffmpeg.rs) writes
// ffmpeg's native class words plus `HTTP {code}`, and a run without a recorded
// diagnostic stores `unknown`. The older spec-style codes stay as aliases so a
// class and its alias always resolve to the *same* copy — `reasonRows` merges
// by label, and two different strings must never produce two identical rows.
const REASON_LABEL = {
  'broken pipe': '推流管道中断', 'conversion failed': '转码失败', 'connection reset': '连接被重置',
  'connection refused': '连接被拒绝', timeout: '连接超时', 'invalid data': '数据无效',
  'end of file': '数据流提前结束', 'permission denied': '权限不足', 'invalid argument': '参数无效',
  'input/output error': '输入/输出错误', 'no route to host': '主机不可达', 'no space left on device': '磁盘空间不足',
  'protocol not found': '协议不支持', unknown: '未记录原因',
  // Aliases (older spec codes and stuck reasons) with identical copy.
  connection_reset: '连接被重置', low_speed: '推流速度过低', stats_stalled: '统计停止更新',
  timestamp_frozen: '时间戳冻结', http_403: 'B站 返回 HTTP 403', bili_warning: 'B站 房间警告',
  bili_cut_off: 'B站 切断直播', start_failed: '开播失败', failover: '节点故障转移',
  api_unavailable: '外部 API 不可用',
};
/** Longest reason list before the rest folds into one `其他 N 类` row. */
export const REASON_MAX = 5;
export function reasonLabel(cls) {
  if (typeof cls !== 'string' || !cls.trim()) return '其他原因';
  const key = cls.trim();
  if (REASON_LABEL[key]) return REASON_LABEL[key];
  const http = /^HTTP (\d{3})$/.exec(key);
  if (http) return `B站 返回 HTTP ${http[1]}`;
  return REASON_LABEL[key.toLowerCase()] || '其他原因';
}
/**
 * Fold the backend's failure reasons into display rows: map each class to its
 * copy, merge rows that share a label (the duplicate-其他 defect), sort by
 * count and bound the list with an `其他 N 类` tail. `share` is the fraction of
 * the range's counted failures, so the row copy, the bar width and the caption
 * total all read the same scale.
 */
export function reasonRows(reasons, max = REASON_MAX) {
  const merged = new Map();
  for (const reason of Array.isArray(reasons) ? reasons : []) {
    const count = Number(reason?.count);
    if (!Number.isFinite(count) || count <= 0) continue;
    const label = reasonLabel(reason?.class);
    merged.set(label, (merged.get(label) || 0) + count);
  }
  const sorted = [...merged].map(([label, count]) => ({ label, count }))
    .sort((a, b) => b.count - a.count || a.label.localeCompare(b.label, 'zh-Hans-CN'));
  const total = sorted.reduce((sum, row) => sum + row.count, 0);
  const share = count => (total > 0 ? count / total : 0);
  const limit = Number.isFinite(max) && max > 0 ? Math.floor(max) : REASON_MAX;
  if (sorted.length <= limit) return { total, items: sorted.map(row => ({ ...row, share: share(row.count) })) };
  const items = sorted.slice(0, limit).map(row => ({ ...row, share: share(row.count) }));
  const rest = sorted.slice(limit);
  const restCount = rest.reduce((sum, row) => sum + row.count, 0);
  items.push({ label: `其他 ${rest.length} 类`, count: restCount, share: share(restCount), tail: true });
  return { total, items };
}

// 结束原因 (单场详情). Codes from design.md §5.4 (SessionGuard mapping) and
// §5.5 (crash close); wording from webui-design.md W5 推流可靠性 terms
// (正常结束 / 异常退出 / 计划内重启 / 交接（不计入）). Unknown → 其他, never raw.
const END_REASON_LABEL = Object.freeze({
  source_ended: '正常结束（源已下播）',
  bili_stopped: '正常结束（B站 已下播）',
  user_stop: '正常结束（手动停止）',
  intentional_restart: '计划内重启',
  cluster_handoff: '节点交接（不计入）',
  process_restart: '异常退出（进程重启）',
  aborted: '异常退出（中断）',
});
export function endReasonLabel(code) {
  if (code === null || code === undefined || code === '') return DASH;
  return Object.hasOwn(END_REASON_LABEL, code) ? END_REASON_LABEL[code] : '其他';
}

// 单场详情 结束原因 (R5/warning-stop): a cut wins, then a warning stop, then
// the stored code. One pure place decides label, tone and muted reason line,
// so the panel never re-derives the precedence.
const CUT_OFF_END_LABEL = 'B站 切断直播';
const WARNING_STOP_END_LABEL = 'B站 违规警示 · 已自动停播';
export function sessionEnd(session) {
  const detail = typeof session?.end_detail === 'string' ? session.end_detail.trim() : '';
  if (session?.end_cut_off === true) return { label: CUT_OFF_END_LABEL, tone: 'danger', detail };
  if (session?.end_warning_stop === true) return { label: WARNING_STOP_END_LABEL, tone: 'warn', detail };
  return { label: endReasonLabel(session?.end_reason), tone: '', detail: '' };
}

// ---------- 统计 follow-up (W15 / W16, string ids) ----------
// Every key and value goes through encodeURIComponent so string ids such as
// `jp:3f9a1c2b:12` survive the path/query round-trip. Empty values are skipped.
export function historyQuery(params) {
  const parts = [];
  for (const [key, value] of Object.entries(params || {})) {
    if (value === undefined || value === null || value === '') continue;
    parts.push(`${encodeURIComponent(key)}=${encodeURIComponent(String(value))}`);
  }
  return parts.join('&');
}
const posInt = n => Number.isInteger(n) && n > 0;
// W15: the server clamped the requested range to its retention.
export function clampNoticeText(days, scope = null) {
  if (!posInt(days)) return null;
  return scope === 'local'
    ? `本节点仅含最近 ${days} 天，其他节点按各自保留期显示。`
    : `所选范围超出保留期，仅显示最近 ${days} 天`;
}
// W16: some nodes keep less history than the range covers.
export function partialNodesText(list) {
  if (!Array.isArray(list)) return null;
  const segs = list.filter(p => p && typeof p.node === 'string' && p.node && posInt(p.clamped_to_days))
    .map(p => `${p.node} 仅含最近 ${p.clamped_to_days} 天`);
  return segs.length ? `部分节点保留期较短：${segs.join('、')}` : null;
}
// Merge retention hints from several /history responses: the tightest clamp
// wins, and per node the smallest day count wins (first-seen node order).
export function mergeRetention(datas) {
  let clamp = null;
  let scope = null;
  const nodes = new Map();
  for (const d of datas || []) {
    if (!d || typeof d !== 'object') continue;
    if (posInt(d.clamped_to_days)) {
      clamp = clamp == null ? d.clamped_to_days : Math.min(clamp, d.clamped_to_days);
      if (d.clamp_scope === 'local') scope = 'local';
    }
    for (const p of Array.isArray(d.partial_nodes) ? d.partial_nodes : []) {
      if (!p || typeof p.node !== 'string' || !p.node || !posInt(p.clamped_to_days)) continue;
      nodes.set(p.node, nodes.has(p.node) ? Math.min(nodes.get(p.node), p.clamped_to_days) : p.clamped_to_days);
    }
  }
  return { clamped: clampNoticeText(clamp, scope), partial: partialNodesText([...nodes].map(([node, clamped_to_days]) => ({ node, clamped_to_days }))) };
}
// The 中断 timestamps. Two things break a relay: the boundary between two
// relay rows (a channel switch, a node handover ca → jp, or an ffmpeg restart
// that opened a new row) and a gap inside a row (`gaps` = a run that ended and
// its reconnect window). Marks closer than a minute collapse, so a failed run's
// tail gap does not double-count the row boundary that follows it.
export function interruptionMarks(group) {
  const rows = group.segments
    .flatMap(seg => seg.members)
    .sort((a, b) => (a.started_at || 0) - (b.started_at || 0));
  const times = rows.slice(1).map(row => row.started_at);
  for (const row of rows) {
    for (const gap of Array.isArray(row.gaps) ? row.gaps : []) {
      if (Array.isArray(gap) && Number.isFinite(gap[0])) times.push(gap[0]);
    }
  }
  const marks = [];
  for (const at of times.filter(Number.isFinite).sort((a, b) => a - b)) {
    if (!marks.length || at - marks[marks.length - 1] > 60) marks.push(at);
  }
  return marks;
}

// The 频道 row sub-line of 本场详情: 段 only when the channel switched, 中断
// whenever the relay broke (row boundary or in-row gap).
export function broadcastShape(segments, interruptions) {
  const parts = [];
  if (segments > 1) parts.push(`${segments} 段`);
  if (interruptions > 0) parts.push(`${interruptions} 次中断`);
  return parts.join(' · ');
}

export const EVENTS_EMPTY = '暂无事件记录';
// Keep isolated observations visible without drawing across unrecorded
// intervals. uPlot's point filter takes source-column indices.
export function isolatedPointIndices(values = []) {
  const indices = [];
  for (let i = 0; i < values.length; i++) {
    if (Number.isFinite(values[i]) && !Number.isFinite(values[i - 1]) && !Number.isFinite(values[i + 1])) indices.push(i);
  }
  return indices.length ? indices : null;
}

/**
 * Clipped relay seconds: the one duration definition shared by the headline
 * KPI and the 时长与排行 panel. An unknown end counts as `range.to`.
 */
export function relaySecs(session, range) {
  const started = Number(session?.started_at);
  if (!Number.isFinite(started)) return 0;
  const ended = Number.isFinite(session?.ended_at) ? session.ended_at : range.to;
  return Math.max(0, Math.min(range.to, ended) - Math.max(range.from, started));
}

/** Channel share key, mirrored by `channel_share_key` in `history/query.rs`. */
export function channelShareKey(session) {
  return `${session?.platform || ''}:${session?.channel_id || session?.channel_name || ''}`;
}

/**
 * Rank key: a channel is one competitor even when it streams to two platforms,
 * so 排行 ignores the platform and groups by the channel name (id as fallback).
 */
export function channelRankKey(session) {
  return String(session?.channel_name || session?.channel_id || '').trim();
}

/** Area share key: the recorded area id, or `unknown` when it has none. */
export function areaShareKey(session) {
  return session?.area_v2 != null ? String(session.area_v2) : 'unknown';
}

/**
 * Per-broadcast audience totals split across the groups a 场 carried. A
 * single-segment 场 is exact; a multi-segment 场 is apportioned by its in-range
 * relay seconds and flagged `estimated`. Keys come from `keyOf(segment)`.
 */
export function activityRank(broadcasts, field, keyOf, range) {
  const rows = new Map();
  const add = (key, value, estimated) => {
    const row = rows.get(key) || { value: 0, estimated: false };
    row.value += value;
    row.estimated = row.estimated || estimated;
    rows.set(key, row);
  };
  for (const broadcast of broadcasts || []) {
    const total = Number(broadcast?.bili?.[field]);
    if (!Number.isFinite(total) || total <= 0) continue;
    const segments = broadcast.segments || [];
    if (!segments.length) continue;
    if (segments.length === 1) {
      if (relaySecs(segments[0], range) > 0) add(keyOf(segments[0]), total, false);
      continue;
    }
    const secs = segments.map(segment => relaySecs(segment, range));
    const sum = secs.reduce((n, seconds) => n + seconds, 0);
    if (sum <= 0) continue;
    segments.forEach((segment, i) => add(keyOf(segment), (total * secs[i]) / sum, true));
  }
  return rows;
}

/**
 * Rank of pure relay time: every segment's own clip is already deduplicated by
 * the broadcast grouping, so nothing is apportioned and no value is an estimate
 * — the column mirrors the KPI's relay duration exactly.
 */
export function durationRank(broadcasts, keyOf, range) {
  const rows = new Map();
  for (const broadcast of broadcasts || []) {
    for (const segment of broadcast?.segments || []) {
      const secs = relaySecs(segment, range);
      if (!(secs > 0)) continue;
      const key = keyOf(segment);
      const row = rows.get(key) || { value: 0, estimated: false };
      row.value += secs;
      rows.set(key, row);
    }
  }
  return rows;
}

/** Sorted, capped rows over an [`activityRank`] Map. */
export function rankRows(rank, max = 6) {
  return [...rank.entries()]
    .map(([key, row]) => ({ key, value: row.value, estimated: row.estimated }))
    .filter(row => row.value > 0)
    .sort((a, b) => b.value - a.value)
    .slice(0, max);
}

/**
 * Denominator of a rank share: the sum of every positive value in an
 * [`activityRank`] Map, so a row's percentage stays true to the whole column
 * even when only the top rows are rendered.
 */
export function rankTotal(rank) {
  let total = 0;
  for (const row of rank instanceof Map ? rank.values() : []) {
    const value = Number(row?.value);
    if (Number.isFinite(value) && value > 0) total += value;
  }
  return total;
}

/**
 * Every image Holodex generates lives under this prefix; a stored value that
 * starts here is a fallback and may be replaced by a real `channel_photo`.
 */
const HOLODEX_IMAGE_PREFIX = 'https://holodex.net/statics/channelImg/';

/**
 * One-letter stand-in for a channel photo, matching the account badge: the
 * first non-blank character, uppercased, `?` when there is nothing to show.
 */
export function letterMark(name) {
  return (String(name ?? '').trim()[0] || '?').toUpperCase();
}

/**
 * Holodex's generated channel image. Same fallback 直播与预告 uses
 * (`getHolodexChannelPhotoUrl` in `stream-list.js`); the backend builds the
 * same URL from a YouTube channel id (`public/streams/images.rs`).
 */
export function holodexChannelPhoto(channelId) {
  const id = String(channelId ?? '').trim();
  return id ? `${HOLODEX_IMAGE_PREFIX}${encodeURIComponent(id)}/100.png` : '';
}

/**
 * Holodex only keeps channel images for YouTube channel ids (`UC` + 22 chars),
 * so Twitch logins and niconico ids skip the fallback instead of 404ing.
 */
export function isHolodexChannelId(channelId) {
  return /^UC[\w-]{20,}$/.test(String(channelId ?? '').trim());
}

/**
 * `channel → photo` index over the multi-platform stream rows. The history
 * payload has no avatar, so the podium reads the live stream list; `channel_id`
 * is the exact key and the name is a fallback, so a renamed channel still
 * matches when the platform id is missing from the history row.
 *
 * The list only carries live/upcoming broadcasts, and a row may have no
 * `channel_photo` at all, so a row with a YouTube id still contributes
 * Holodex's generated image — otherwise a channel that happens to be offline
 * would lose its avatar.
 */
export function photoIndex(rows) {
  const index = new Map();
  for (const row of Array.isArray(rows) ? rows : []) {
    const photo = typeof row?.channel_photo === 'string' ? row.channel_photo.trim() : '';
    const id = String(row?.channel_id ?? '').trim();
    const url = photo || (isHolodexChannelId(id) ? holodexChannelPhoto(id) : '');
    if (!url) continue;
    // A real photo beats a generated image (in any row order), otherwise the
    // first row that covers a key wins — the list order is not meaningful.
    const store = key => {
      if (!key) return;
      const current = index.get(key);
      if (current === undefined || (photo && current.startsWith(HOLODEX_IMAGE_PREFIX))) index.set(key, url);
    };
    store(id);
    store(String(row?.channel_name ?? '').trim());
  }
  return index;
}

/**
 * `rank key → channel_id` for the channel ranking (keyed by channel name, since
 * the ranking merges platforms). Two sources feed it: the configured channel
 * list knows every channel's YouTube id even when it broadcasts on Twitch or
 * Niconico, and the history rows carry whatever id that 场次 ran under. A
 * YouTube id always wins, because only it can be rendered by Holodex.
 */
export function channelIdIndex(sessions, configIds = null) {
  const index = new Map();
  if (configIds instanceof Map) {
    for (const [key, id] of configIds) {
      if (key && isHolodexChannelId(id)) index.set(String(key), String(id).trim());
    }
  }
  for (const session of Array.isArray(sessions) ? sessions : []) {
    const key = channelRankKey(session);
    const id = String(session?.channel_id ?? '').trim();
    if (!key || !id) continue;
    if (!index.has(key) || isHolodexChannelId(id)) index.set(key, id);
  }
  return index;
}

/** Alternate names a configured channel may be ranked under. */
function channelNames(channel) {
  const names = [channel?.name, channel?.niconico_name, ...(Array.isArray(channel?.aliases) ? channel.aliases : [])];
  return names.map(name => String(name ?? '').trim()).filter(Boolean);
}

/**
 * `channel name → YouTube id` from the configured channel list (`/api/channels`).
 * Every configured channel keeps a `platforms.youtube` id, even when it streams
 * on Twitch or Niconico, so this is what lets an offline or foreign-platform
 * channel still show the Holodex-rendered avatar.
 */
export function youtubeChannelIds(channels) {
  const index = new Map();
  for (const channel of Array.isArray(channels) ? channels : []) {
    const id = String(channel?.platforms?.youtube ?? channel?.platforms?.yt ?? '').trim();
    if (!isHolodexChannelId(id)) continue;
    for (const name of channelNames(channel)) if (!index.has(name)) index.set(name, id);
  }
  return index;
}

/**
 * Lookup for a rank key (`platform:channel`, or the merged channel name): the
 * index is keyed by the channel part alone. Falls back to the Holodex image for
 * a YouTube id the live list did not cover, and returns `''` — rendered as a
 * monogram — when neither knows the channel.
 */
export function channelAvatar(key, photos, ids) {
  const direct = photoFor(photos, key);
  if (direct) return direct;
  if (!(ids instanceof Map)) return '';
  const raw = String(key ?? '');
  const bare = raw.replace(/^[^:]*:/, '');
  const id = String(ids.get(bare) ?? ids.get(raw) ?? '').trim();
  return isHolodexChannelId(id) ? holodexChannelPhoto(id) : '';
}

/**
 * Lookup for a rank key (`platform:channel`): the index is keyed by the channel
 * part alone. Missing photos return `''`, which callers render as a monogram.
 */
export function photoFor(index, key) {
  if (!(index instanceof Map)) return '';
  return index.get(String(key ?? '').replace(/^[^:]*:/, '')) || '';
}

/**
 * Squarified treemap. `rows` carry `share` fractions (largest first); returns
 * `{ ...row, x, y, w, h }` tiles covering the `width × height` box.
 */
export function treemapTiles(rows, width = 100, height = 100) {
  const items = (rows || []).filter(row => row.share > 0);
  const tiles = [];
  if (!items.length || !(width > 0) || !(height > 0)) return tiles;
  const total = items.reduce((n, row) => n + row.share, 0);
  if (!(total > 0)) return tiles;
  // Layout areas, not shares: the aspect-ratio test compares areas against a
  // side length, so both must use the same unit.
  const areas = items.map(row => (row.share / total) * width * height);
  const worst = (strip, side) => {
    const sum = strip.reduce((n, a) => n + a, 0);
    return Math.max(
      (side * side * Math.max(...strip)) / (sum * sum),
      (sum * sum) / (side * side * Math.min(...strip)),
    );
  };
  let x = 0, y = 0, w = width, h = height, i = 0;
  while (i < items.length && w > 0 && h > 0) {
    const strip = [areas[i]];
    let j = i + 1;
    while (j < items.length && worst([...strip, areas[j]], Math.min(w, h)) <= worst(strip, Math.min(w, h))) {
      strip.push(areas[j]);
      j++;
    }
    const area = strip.reduce((n, a) => n + a, 0);
    if (w >= h) {
      const tw = area / h;
      let ty = y;
      for (let k = i; k < j; k++) {
        const th = areas[k] / tw;
        tiles.push({ ...items[k], x, y: ty, w: tw, h: th });
        ty += th;
      }
      x += tw;
      w -= tw;
    } else {
      const th = area / w;
      let tx = x;
      for (let k = i; k < j; k++) {
        const tw = areas[k] / th;
        tiles.push({ ...items[k], x: tx, y, w: tw, h: th });
        tx += tw;
      }
      y += th;
      h -= th;
    }
    i = j;
  }
  return tiles;
}

/**
 * Ring slice geometry for share rows (largest first). Each slice carries a
 * `stroke-dasharray` pair and a negative `stroke-dashoffset` in the 0–100
 * `pathLength` units of the ring, so the arcs chain end to end without any
 * circumference maths at the call site.
 */
export function ringSlices(rows) {
  const items = (rows || []).filter(row => Number(row?.share) > 0);
  const total = items.reduce((n, row) => n + Number(row.share), 0);
  if (!(total > 0)) return [];
  let offset = 0;
  return items.map(row => {
    const percent = (Number(row.share) / total) * 100;
    const slice = {
      ...row,
      percent,
      dash: `${percent.toFixed(4)} ${(100 - percent).toFixed(4)}`,
      offset: offset ? `-${offset.toFixed(4)}` : '0',
    };
    offset += percent;
    return slice;
  });
}

/**
 * Pixel span of a broadcast band inside a uPlot bounding box, clamped to the
 * plot area and null when the range is invisible. `toPos` and `bbox` must share
 * a space — canvas pixels via `plotX`, never CSS valToPos mixed with canvas
 * bbox. The analytics x scale counts Unix seconds, never milliseconds.
 */
export function bandRange(from, to, bbox, toPos) {
  const left = Math.max(bbox.left, toPos(from));
  const right = Math.min(bbox.left + bbox.width, toPos(to));
  return Number.isFinite(left) && Number.isFinite(right) && left < right ? { left, right } : null;
}

/**
 * Canvas X for a unix-second timestamp. Default `valToPos` is CSS pixels from
 * the plot origin; `u.bbox` is device pixels. Adding them is only correct at
 * dpr=1 — on HiDPI the 本场 band (and 中断 marks) slide left by cssX*(dpr-1).
 * `valToPos(t, 'x', true)` already includes bbox.left in canvas space.
 */
export function plotX(u, t) {
  return u.valToPos(t, 'x', true);
}

/** Share key of the merged bucket for 分区 ids the catalogue never resolved,
 *  mirrored by the backend's `unknown-ids` area row. */
export const UNKNOWN_AREA_BUCKET = 'unknown-ids';

/** Area label: the backend name wins, otherwise the canonical fallback.
 *  A session with no recorded 分区 reads `未记录分区`, never `未知分区`: the two
 *  mean different things (nothing recorded vs. an id the catalogue misses). */
export function areaLabel(areaV2, resolved) {
  if (resolved) return resolved;
  if (areaV2 === UNKNOWN_AREA_BUCKET) return '未知分区';
  if (areaV2 != null && areaV2 !== '' && Number.isFinite(Number(areaV2))) return `未知分区 (${areaV2})`;
  return '未记录分区';
}

/** Why an area key would not resolve. Call it only for keys the summary has no
 *  label for: a resolved id needs no explanation, so the caller gates on that. */
export function areaLabelTip(key) {
  if (key === UNKNOWN_AREA_BUCKET) return '多个分区不在分区目录中，已合并为一行';
  if (key === 'unknown' || key == null || key === '') return '这次转播没有记录分区';
  return Number.isFinite(Number(key)) ? '该分区不在分区目录中，可在设置里补充' : '';
}

/** Fold one session's 分区 key into its column bucket.
 *
 *  The range summary is the authority on which ids resolved, so an id it does
 *  not list shares the single `未知分区（N 个）` row instead of printing one bar
 *  per unresolvable id. Without a summary every id keeps its own row. */
export function areaBucketKey(key, known) {
  const raw = key == null ? '' : String(key);
  if (!raw || raw === 'unknown') return 'unknown';
  if (raw === UNKNOWN_AREA_BUCKET) return UNKNOWN_AREA_BUCKET;
  if (!(known instanceof Set) || !known.size) return raw;
  return known.has(raw) ? raw : UNKNOWN_AREA_BUCKET;
}

// ---------------------------------------------------------------------------
// Keyboard text equivalents for the compact panels and the cached-refresh
// guard (10-23-analytics-compact-stable). Pure: the DOM module only formats.
// ---------------------------------------------------------------------------

/**
 * The one vocabulary for a strip run state: the legend, every segment name and
 * every tooltip. `idle` has no word on purpose: the channel may be live without
 * us restreaming it, so no label would be true — the state stays unnamed (and
 * out of the legend) everywhere.
 */
const STRIP_STATE_LABEL = Object.freeze({ live: '转播中', warn: '重连', fail: '异常中断', idle: '', gap: '未记录' });
export function stripStateLabel(state) {
  // A known state keeps its label even when that label is empty; an unknown
  // state still names itself, so a new backend value is never silent.
  return Object.hasOwn(STRIP_STATE_LABEL, state) ? STRIP_STATE_LABEL[state] : String(state || DASH);
}

/** Accessible name of one hit run: which channel, which state, when. */
export function stripCellName(channel, state, clock) {
  // An unnamed state (idle) drops its separator instead of leaving a dangling ·.
  return [channel || DASH, stripStateLabel(state), clock].filter(Boolean).join(' · ');
}

/** The scroll region's own name: the channel count is the only number it needs. */
export function stripScrollLabel(channels) {
  return `转播状态列表，共 ${formatCount(channels)} 个频道，可用方向键滚动`;
}

/** Per-channel text equivalent of the strip: the role="group" container's name. */
export function stripChannelSummary(name, platform, uptime, failures) {
  const trouble = Number(failures) > 0 ? `异常 ${formatCount(failures)} 次` : '无异常';
  return `${name || DASH}，${platform}：可用率 ${formatPercent(uptime)}，${trouble}`;
}

/** 推流时长 figure: the range total and the peak bucket with its date. */
export function hoursFigureSummary(buckets) {
  const list = Array.isArray(buckets) ? buckets : [];
  const totalOf = bucket => ['YT', 'TW', 'NC']
    .reduce((n, code) => n + (Number(bucket?.live_secs?.[code]) || 0), 0);
  const total = list.reduce((n, bucket) => n + totalOf(bucket), 0);
  // No data is no figure: an empty chart keeps its empty state and no name.
  if (!(total > 0)) return '';
  const peak = list.reduce((best, bucket) => (totalOf(bucket) > totalOf(best) ? bucket : best), list[0]);
  const at = isNum(peak?.start) ? `（${formatMonthDay(peak.start)}）` : '';
  return `本范围共 ${formatHours(total)} 小时，峰值 ${formatHours(totalOf(peak))} 小时${at}`;
}

/** 开播日历 figure: the weeks shown, the days with records and with failures. */
export function calendarFigureSummary(days, pad = 0) {
  const list = Array.isArray(days) ? days : [];
  if (!list.length) return '';
  const recorded = list.filter(day => (Number(day?.live_secs) || 0) > 0).length;
  const failed = list.filter(day => (Number(day?.failures) || 0) > 0).length;
  return `近 ${formatCount(Math.ceil((list.length + pad) / 7))} 周 ${formatCount(recorded)} 天有记录，${formatCount(failed)} 天异常`;
}

/**
 * Key that ties a payload to the range it was fetched for. Panels compare it
 * before they read a payload back out of `view`, so a stats paint that lands
 * before the sessions paint cannot repaint a panel from another range.
 */
export function rangeKey(range) {
  return isNum(range?.from) && isNum(range?.to) ? `${range.from}:${range.to}` : '';
}
