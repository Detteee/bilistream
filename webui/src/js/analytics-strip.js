// analytics-strip.js — pure helpers for the 转播状态 panel. No DOM, no network:
// aggregateCells folds the per-channel cells into one strip, stripRuns merges
// each strip into maximal same-state runs, and the copy helpers keep the
// visible count and the accessible label from drifting apart. Imported
// statically by analytics.js, so it stays in the lazy chunk.

import { formatCount, stripStateLabel } from './analytics-format.js';

// The panel paints 48 cells per channel; the aggregate strip reuses the same
// grid, so a cell index means the same interval in both strips.
export const STRIP_CELLS = 48;

// Aggregate precedence: like a per-channel cell, the WORST thing that happened
// in the cell is its colour — a reconnect or an interruption must stay visible
// even while other channels are live, or the one-line strip hides exactly the
// blocks the reader is comparing it against (m01724). live only colours a cell
// the traffic otherwise leaves quiet; idle and 未记录 keep their own meanings.
const RANK = Object.freeze({ gap: 1, idle: 2, live: 3, warn: 4, fail: 5 });

// `rows` is [{ name, cells }] with cells from stripCells(). Each aggregate cell
// keeps the per-channel cell's start/end, so a summary run can open the same
// 场次 a per-channel run opens. Unknown states are skipped; a cell no channel
// recorded stays 未记录. The run's tooltip is named from the rows in
// renderStrips (aggregateRunNote), so a cell carries numbers only.
export function aggregateCells(rows, cellCount = STRIP_CELLS) {
  const list = (Array.isArray(rows) ? rows : []).filter(row => Array.isArray(row?.cells));
  const count = Math.max(0, Math.floor(Number(cellCount) || 0));
  return Array.from({ length: count }, (_, index) => {
    let state = 'gap';
    let live = 0;
    let trouble = 0;
    let start = null;
    let end = null;
    for (const row of list) {
      const cell = row.cells[index];
      if (!RANK[cell?.state]) continue;
      if (start === null) { start = cell.start; end = cell.end; }
      if (cell.state === 'live') live++;
      else if (cell.state === 'warn' || cell.state === 'fail') trouble++;
      if (RANK[cell.state] > RANK[state]) state = cell.state;
    }
    return { state, live, trouble, start, end };
  });
}

// Wall-clock seconds covered by a set of [start, end] ranges. Adjacent or
// overlapping ranges count once: a channel streaming to YouTube and Twitch at
// the same time is one channel, not two.
function unionSecs(ranges) {
  const list = ranges.filter(([a, b]) => b > a).sort((x, y) => x[0] - y[0]);
  let total = 0;
  let start = null;
  let end = null;
  for (const [a, b] of list) {
    if (start === null) { start = a; end = b; continue; }
    if (a <= end) { if (b > end) end = b; continue; }
    total += end - start;
    start = a;
    end = b;
  }
  return start === null ? 0 : total + end - start;
}

/**
 * Uptime for one channel row over `[from, to]`. The strip groups a channel by
 * name, so its sessions may come from two platforms; summing their durations
 * would count a simultaneous YouTube + Twitch stream twice and halve the
 * percentage. The denominator is the union of live time; the numerator is the
 * union of healthy time, so a platform's failed gap is subtracted only where no
 * other platform was still live. Returns null when the channel was never live in
 * the range.
 */
export function stripUptime(sessions, from, to) {
  const lo = Number(from);
  const hi = Number(to);
  if (!Number.isFinite(lo) || !Number.isFinite(hi) || !(hi > lo)) return null;
  const live = [];
  const healthy = [];
  for (const session of Array.isArray(sessions) ? sessions : []) {
    if (session?.started_at == null) continue;
    const started = Number(session.started_at);
    if (!Number.isFinite(started)) continue;
    const rawEnd = session?.ended_at == null ? hi : Number(session.ended_at);
    if (!Number.isFinite(rawEnd)) continue;
    const a = Math.max(lo, started);
    const b = Math.min(hi, rawEnd);
    if (!(b > a)) continue;
    live.push([a, b]);
    // Only this session's own gaps cut its healthy time: another platform's
    // failure must not punch a hole in a feed that kept running.
    let pieces = [[a, b]];
    for (const gap of Array.isArray(session.gaps) ? session.gaps : []) {
      if (!Array.isArray(gap) || gap[2] !== 'failed' || gap[0] == null) continue;
      const gapStart = Number(gap[0]);
      const gapEnd = gap[1] == null ? b : Number(gap[1]);
      if (!Number.isFinite(gapStart) || !Number.isFinite(gapEnd)) continue;
      const ga = Math.max(a, gapStart);
      const gb = Math.min(b, gapEnd);
      if (!(gb > ga)) continue;
      const next = [];
      for (const [x, y] of pieces) {
        if (gb <= x || ga >= y) { next.push([x, y]); continue; }
        if (ga > x) next.push([x, ga]);
        if (gb < y) next.push([gb, y]);
      }
      pieces = next;
    }
    healthy.push(...pieces);
  }
  const total = unionSecs(live);
  if (!(total > 0)) return null;
  return Math.min(1, unionSecs(healthy) / total);
}

// Merge a strip into maximal runs of one state: one bar per contiguous slice
// instead of 48 separate cells (R2). A cell whose state is missing or unknown
// counts as `gap`; the slice keeps the original cells so a caller can still
// reach the 场次 that owns a run. Pure: no labels, no DOM.
export function stripRuns(cells) {
  if (!Array.isArray(cells)) return [];
  const runs = [];
  for (let index = 0; index < cells.length; index++) {
    const raw = cells[index] && typeof cells[index] === 'object' ? cells[index] : {};
    const state = typeof raw.state === 'string' && Object.hasOwn(RANK, raw.state) ? raw.state : 'gap';
    const last = runs[runs.length - 1];
    if (!last || last.state !== state) {
      runs.push({ state, start: raw.start, end: raw.end, count: 1, index, cells: [cells[index]] });
      continue;
    }
    last.count += 1;
    last.cells.push(cells[index]);
    // A malformed trailing cell must not erase the last range we know.
    if (Number.isFinite(raw.end)) last.end = raw.end;
  }
  return runs;
}

// One run's title. idle is deliberately unnamed: the channel may be live
// without us restreaming it, so nothing we could say is true (R2). A live run
// names the channels it covers — the reader asked for names, not for a count —
// and only falls back to counting when the caller kept them or the run spans
// too many to list. The run's colour already says the state.
const RUN_NAME_LIMIT = 6;
export function stripCellTitle(state, live, trouble, names = []) {
  const label = stripStateLabel(state);
  if (!label) return '';
  if (state === 'gap') return label;
  const named = [...new Set((Array.isArray(names) ? names : []).filter(Boolean))];
  if (state === 'live') {
    if (!named.length) return `${formatCount(Number(live) || 0)} 个频道`;
    if (named.length <= RUN_NAME_LIMIT) return named.join('、');
    return `${named.slice(0, RUN_NAME_LIMIT).join('、')} 等 ${formatCount(named.length)} 个频道`;
  }
  const count = Number(trouble) || 0;
  if (named.length && named.length === count && named.length <= 3) return `${named.join('、')} ${label}`;
  return `${formatCount(count)} 个频道${label}`;
}

// R2: the only visible text is `${total} 个频道`. The trouble count may not be
// rendered, but the accessible label still has to say it — so the pair comes
// back together and callers cannot accidentally append it to `text`.
export function summaryText(total, trouble = 0) {
  const text = `${formatCount(total)} 个频道`;
  const quiet = Number.isFinite(trouble) && trouble > 0 ? `，${formatCount(trouble)} 个无活动` : '';
  return { text, label: `转播状态汇总：${text}${quiet}` };
}

// The 显示更多 / 收起 button: the label is the only thing that changes besides
// `aria-expanded`; the detail list itself is built once and only toggled (R2).
export function toggleLabel(open) {
  return open ? '收起' : '显示更多';
}