// analytics-events.js — pure helpers for the 最近事件 panel (R3).
// No DOM, no network, no imports: this file is bundled into the lazy
// analytics.js chunk, and importing an app module would make esbuild emit a
// third shared chunk, which build.mjs rejects.
//
// Everything that decides *what* the panel shows lives here — the 24 h window,
// the request a filter produces, how a server page is read back and how the
// local buffer is paged — so analytics.js only orchestrates and the rules can
// be pinned by node:test without a DOM.
//
// Time units: the history API speaks unix SECONDS (`at`, `from`, `to`), so the
// arithmetic below uses EVENT_WINDOW_SECS; EVENT_WINDOW_MS is the documented
// millisecond form of the same window.

/**
 * The panel never shows events older than this (R3.1). The window is anchored
 * at the END of the selected range — for the default 24 小时 preset that is
 * exactly "now − 24 h", and a historical range shows its own last 24 h.
 */
export const EVENT_WINDOW_MS = 24 * 3600 * 1000;
export const EVENT_WINDOW_SECS = EVENT_WINDOW_MS / 1000; // 86400 s

/** Rows appended per 加载更多 click (R3.2). */
export const EVENT_PAGE = 5;

/**
 * The first request is a buffer, not a page: the service worker and the local
 * history make one round trip cheap, and 20 rows usually cover several
 * 加载更多 clicks before the panel has to ask the server again (R3.2).
 */
export const EVENT_FIRST_LIMIT = 20;

/**
 * The six groups of `#analytics-event-filter` (index.html owns the <option>s,
 * their value is `id`). `params` goes straight onto the history request.
 *
 * Every non-`all` filter rides the server's `group` query parameter — one code
 * path on both ends, and `anomaly` is the server's warn|error group — so no
 * request ever sends `severity` (R3.3).
 */
export const EVENT_FILTERS = [
  { id: 'all', label: '全部', params: {} },
  { id: 'anomaly', label: '转播异常', params: { group: 'anomaly' } },
  { id: 'bili', label: 'B站 停播', params: { group: 'bili' } },
  { id: 'conn', label: '连接中断', params: { group: 'conn' } },
  { id: 'infra', label: '集群与服务', params: { group: 'infra' } },
  { id: 'normal', label: '正常', params: { group: 'normal' } },
];

/** Empty state of the panel: specific about *why* it is empty (R3.5). */
export const EVENTS_WINDOW_EMPTY = '最近 24 小时没有事件';
/** Shown instead of the button once the 24 h window is fully read (R3.2). */
export const EVENTS_ALL_LOADED = '已加载全部';

/**
 * Presentation of one severity level (R3.4). `tone` names the CSS variable
 * family (`--danger` / `--warn` / `--ok`), `prefix` is the screen-reader word
 * in front of the title, `dot` the existing status-indicator class. The server
 * corrects the levels; the panel only maps them to a tone.
 */
export const EVENT_LEVELS = {
  error: { level: 'error', tone: 'danger', prefix: '异常：', dot: 'analytics-dot-danger' },
  warn: { level: 'warn', tone: 'warning', prefix: '警告：', dot: 'status-scheduled' },
  info: { level: 'info', tone: 'ok', prefix: '正常：', dot: 'status-live' },
};

/**
 * The filter for an id, an already-resolved filter object, or nothing. An
 * unknown id falls back to `all`, so a stale persisted value can never produce
 * a request that filters everything away.
 */
export function eventFilter(id) {
  const wanted = typeof id === 'string' ? id : (id?.id ?? 'all');
  return EVENT_FILTERS.find(filter => filter.id === wanted) || EVENT_FILTERS[0];
}

/**
 * The 24 h window of a range, in whole seconds: `to` is the range end and
 * `from` never reaches further back than EVENT_WINDOW_SECS before it. Both
 * ends are inclusive.
 */
export function eventWindow(range, mode = 'recent') {
  const to = Math.floor(Number(range?.to) || 0);
  const start = Math.floor(Number(range?.from) || 0);
  const from = mode === 'range' ? start : Math.max(start, to - EVENT_WINDOW_SECS);
  return { from, to };
}

/**
 * Parameters of one /api/history/events request.
 *
 * - `limit`: EVENT_FIRST_LIMIT on the first call, EVENT_PAGE for a cursor
 *   page, so 加载更多 cannot over-fetch.
 * - `cursor` is only present when paging; `from`/`to` are the clamped 24 h
 *   window, so the server pages *inside* the window instead of the whole range.
 * - `group` comes from EVENT_FILTERS; `all` adds nothing.
 */
export function eventParams(range, filterId, cursor, mode = 'recent') {
  const filter = eventFilter(filterId);
  const { from, to } = eventWindow(range, mode);
  const hasCursor = typeof cursor === 'string' && cursor.length > 0;
  const params = { from, to, limit: mode === 'range' || !hasCursor ? EVENT_FIRST_LIMIT : EVENT_PAGE, ...filter.params };
  if (hasCursor) params.cursor = cursor;
  return params;
}

/**
 * Keep only the events whose `at` falls inside [from, to] (inclusive). `to` is
 * the range end; `from` defaults to `to - EVENT_WINDOW_SECS`, i.e. the last
 * 24 h of that range. Rows without a usable timestamp are dropped, and an
 * event stamped in the future (clock skew, a stale cache) is not shown.
 */
export function withinWindow(items, to, from) {
  const end = Math.floor(Number(to) || 0);
  const explicit = from !== undefined && from !== null && Number.isFinite(Number(from));
  const start = explicit ? Math.floor(Number(from)) : end - EVENT_WINDOW_SECS;
  const kept = [];
  for (const event of Array.isArray(items) ? items : []) {
    const at = Number(event?.at);
    if (!Number.isFinite(at) || at < start || at > end) continue;
    kept.push(event);
  }
  return kept;
}

/**
 * The next slice of the local buffer: rows [shown, shown + count). The caller
 * appends it and advances `shown` by its length. An empty result means the
 * buffer is exhausted, which is the signal to fetch the next server page.
 */
export function takeMore(buffer, shown, count = EVENT_PAGE) {
  const list = Array.isArray(buffer) ? buffer : [];
  const start = Math.max(0, Math.floor(Number(shown) || 0));
  const size = Math.max(0, Math.floor(Number(count) || 0));
  return list.slice(start, start + size);
}

/**
 * Read one /events page defensively: `items` is always an array, `cursor` is a
 * non-empty string or null, and `done` says whether another page can exist.
 * `more: false` is authoritative; a missing `more` (older server, mock
 * fixtures) leaves paging alive only while a cursor came back.
 */
export function pageState(data) {
  const items = Array.isArray(data?.items) ? data.items : [];
  const cursor = typeof data?.next_cursor === 'string' && data.next_cursor ? data.next_cursor : null;
  return { items, cursor, done: data?.more === false || cursor === null };
}

/** Severity → level record from EVENT_LEVELS; anything unknown is 正常. */
export function levelOf(severity) {
  return EVENT_LEVELS[severity] || EVENT_LEVELS.info;
}

/**
 * The local feed never grows past this: a 24 h window is capped here so a
 * refresh loop or a long 加载更多 walk cannot grow one array without bound.
 */
export const FEED_MAX = 120;

/**
 * Union of the buffered rows and a freshly read page, newest first. Rows are
 * keyed by `id`, or by `${at}:${kind}:${title}` when the server omits one; a
 * repeated key keeps the fresh copy. Neither input is mutated and the result is
 * capped at `max`, so a repaint can fold a page back in without duplicating or
 * truncating the rows the reader already opened (R3).
 */
export function mergeFeed(buffer, rows, max = FEED_MAX) {
  const byKey = new Map();
  for (const event of [...(Array.isArray(rows) ? rows : []), ...(Array.isArray(buffer) ? buffer : [])]) {
    if (!event) continue;
    const id = event.id ?? '';
    const key = id === '' ? `${event.at}:${event.kind}:${event.title}` : `id:${id}`;
    if (!byKey.has(key)) byKey.set(key, event);
  }
  const merged = [...byKey.values()].sort((a, b) => (Number(b?.at) || 0) - (Number(a?.at) || 0));
  const limit = Number.isFinite(Number(max)) ? Math.max(0, Math.floor(Number(max))) : FEED_MAX;
  return merged.slice(0, limit);
}
