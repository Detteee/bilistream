// log-view.js — one log table, shared by two panels.
//
// 系统日志 and the QQ log panel below it on 日志 differ only in the scope they
// ask for and the ids they bind to, so parsing, rendering and copy live here
// once, and `createLogView` owns the state instead of module globals: two
// instances must not share a row cache or a filter.

import { isDashboardVisible, reconcileChildren } from './dom.js';
import { isViewActive } from './state.js';
import { getJson } from './api.js';
import { markDone } from './ui-feedback.js';

const LEVELS = /^(ERROR|WARN|INFO|DEBUG|TRACE)\b/;
const TIMESTAMP = /^(\d{4}-\d{2}-\d{2}[ T])?(\d{2}:\d{2}:\d{2})(\.\d+)?(Z|[+-]\d{2}:?\d{2})?\s+/;
const PLATFORM = /^(?:YT|TW|NC)$/;

const DEFAULT_MAX_LINES = 500;
const DEFAULT_INTERVAL_MS = 5000;

/**
 * One table instance. `scope` is the server-side split (`system`, `notify`);
 * `ids` names this table's elements so both panels can use the same markup.
 */
export function createLogView({
  view,
  scope,
  ids,
  maxLines = DEFAULT_MAX_LINES,
  intervalMs = DEFAULT_INTERVAL_MS,
}) {
  const el = id => (id ? document.getElementById(id) : null);
  // Rows keyed by record text survive filtering: a hidden record's row is
  // reused when the filter clears instead of rebuilding the whole table.
  const renderedRows = new Map();
  let lines = [];
  let filter = '';
  let generation = 0;
  let inFlight = false;
  let intervalId = null;
  let loaded = false;
  let readError = '';
  let lastRead = '';
  let pointerActive = false;
  let bound = false;

  function status(message, state) {
    const target = el(ids.status);
    if (!target) return;
    target.textContent = message;
    target.dataset.state = state;
  }

  function followsTail() {
    const scroll = el(ids.scroll);
    return Boolean(el(ids.autoScroll)?.checked && scroll && !pointerActive && !hasSelection()
      && scroll.scrollHeight - scroll.clientHeight - scroll.scrollTop <= 24);
  }

  function visibleLines() {
    if (!filter) return lines;
    const needle = filter.toLowerCase();
    return lines.filter(line => line.toLowerCase().includes(needle));
  }

  function render(cleared = false) {
    const output = el(ids.output);
    if (!output) return;

    // The snapshot markup may leave whitespace text nodes inside the tbody; a
    // table body should hold rows only, and they would join every copied text.
    for (const child of [...output.childNodes]) {
      if (child.nodeType !== Node.ELEMENT_NODE) child.remove();
    }
    const nodes = [];
    for (const line of visibleLines()) {
      let row = renderedRows.get(line);
      if (!row) {
        row = buildLogRow(line);
        renderedRows.set(line, row);
      }
      nodes.push(row);
    }

    if (!nodes.length) {
      const empty = document.createElement('tr');
      empty.className = 'log-row log-row--empty';
      const cell = document.createElement('td');
      cell.colSpan = 5;
      cell.textContent = cleared ? '日志已清空' : readError && !loaded ? '日志读取失败，请重试'
        : filter ? '没有匹配的日志' : loaded ? '暂无日志记录' : '尚未读取日志';
      empty.append(cell);
      nodes.push(empty);
    }
    reconcileChildren(output, nodes);
  }

  function clear() {
    generation += 1;
    lines = [];
    loaded = false;
    readError = '';
    lastRead = '';
    renderedRows.clear();
    render(true);
    status('已清空本页显示；下次读取可恢复服务器记录', 'cleared');
  }

  async function refresh() {
    if (inFlight) return;
    inFlight = true;
    const started = generation;
    status(loaded ? '正在刷新，保留上次读取的记录…' : '正在读取日志…', 'loading');
    try {
      const data = await getJson(`/api/logs?scope=${encodeURIComponent(scope)}`);
      if (started !== generation) return;
      if (data.success && typeof data.logs === 'string') {
        const follow = followsTail();
        // The API returns the complete rolling snapshot, not a delta.
        // Re-appending lines trimmed on the previous refresh would rotate old
        // entries to the end.
        lines = [...new Set(data.logs.split('\n').filter(line => line.trim()))].slice(-maxLines);
        const visible = new Set(lines);
        for (const line of renderedRows.keys()) {
          if (!visible.has(line)) renderedRows.delete(line);
        }

        loaded = true;
        readError = '';
        lastRead = new Date().toLocaleTimeString();
        render();
        status(`已读取 ${lines.length} 条 · ${lastRead}`, 'ready');

        const scroll = el(ids.scroll);
        if (follow && scroll) {
          scroll.scrollTop = scroll.scrollHeight;
        }
      } else throw new Error(data.message || '服务器未返回日志记录');
    } catch (error) {
      if (started !== generation) return;
      readError = error.message || '日志暂不可用';
      status(`读取失败：${readError}${loaded ? `；保留 ${lastRead} 读取的记录` : ''}`, 'error');
      if (!loaded) render();
      console.debug('Failed to fetch logs:', error);
    } finally {
      inFlight = false;
    }
  }

  async function copy() {
    await copyText(visibleLines().join('\n'), el(ids.copy), message => status(message, 'copied'));
  }

  function bind() {
    if (bound) return;
    bound = true;
    el(ids.clear)?.addEventListener('click', clear);
    el(ids.refresh)?.addEventListener('click', refresh);
    el(ids.copy)?.addEventListener('click', copy);
    el(ids.filter)?.addEventListener('input', event => {
      filter = event.target.value.trim();
      render();
    });
    el(ids.scroll)?.addEventListener('pointerdown', () => { pointerActive = true; });
    document.addEventListener('pointerup', () => { pointerActive = false; });
    document.addEventListener('pointercancel', () => { pointerActive = false; });
    el(ids.autoScroll)?.addEventListener('change', () => {
      const scroll = el(ids.scroll);
      if (el(ids.autoScroll)?.checked && scroll && !pointerActive && !hasSelection()) {
        scroll.scrollTop = scroll.scrollHeight;
      }
    });
  }

  function start() {
    if (intervalId) clearInterval(intervalId);
    intervalId = setInterval(() => {
      if (isDashboardVisible() && isViewActive(view)) refresh();
    }, intervalMs);
  }

  return { bind, start, refresh, clear, render, copy, lines: () => lines };
}

function hasSelection() {
  const selection = document.getSelection?.();
  return Boolean(selection && !selection.isCollapsed && String(selection));
}

function buildLogRow(line) {
  const parsed = parseLogLine(line);
  const row = document.createElement('tr');
  row.className = `log-row ${parsed.level}`.trim();
  row.title = `${parsed.fullTime || '未标注时间'} · 点击复制整行`;
  let pointerStart = null;
  row.addEventListener('pointerdown', event => {
    pointerStart = { x: event.clientX, y: event.clientY };
  });
  row.addEventListener('pointercancel', () => { pointerStart = null; });
  row.addEventListener('click', event => {
    const dragged = pointerStart && Math.hypot(event.clientX - pointerStart.x, event.clientY - pointerStart.y) > 4;
    pointerStart = null;
    if (!dragged && !hasSelection()) copyText(line, row);
  });

  const cells = [
    ['log-cell log-cell--time', parsed.time, parsed.fullTime],
    ['log-cell log-cell--level', parsed.level ? parsed.level.toUpperCase() : '', ''],
    ['log-cell log-cell--component', parsed.component, ''],
    ['log-cell log-cell--platform', parsed.platform, ''],
  ];
  for (const [className, text, title] of cells) {
    const cell = document.createElement('td');
    cell.className = className;
    cell.textContent = text;
    if (title) cell.title = title;
    row.append(cell);
  }
  // Brackets are column separators on the wire; in a table they only add noise,
  // so the tag becomes a styled chip and the message keeps its own text.
  const message = document.createElement('td');
  message.className = 'log-cell log-cell--message';
  if (parsed.label) message.append(tagChip(parsed.label), ' ');
  // The formatter also prints platform codes mid-message (`切台请求 [YT] …`); in
  // the table those read as the same chip the 平台 column uses instead of raw
  // brackets. messageMarkup escapes the text first, so the wrapped spans inside
  // this cell stay XML-safe in desktop rows and stacked mobile cards alike.
  message.insertAdjacentHTML('beforeend', parsed.messageHtml);
  row.append(message);
  return row;
}

function tagChip(text) {
  const tag = document.createElement('span');
  tag.className = 'log-tag';
  tag.textContent = text;
  return tag;
}

/** XML-safe text: escape a record's message before any span markup is wrapped. */
function escapeMessage(text) {
  return text.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;');
}

/**
 * Session numbering is fused into the channel copy (`示例频道001_2`): the digits
 * drop to a muted subscript so the text keeps `_N` while the eye reads the name.
 * Only the FIRST whitespace token fuses, and only when it ends in `_digits`
 * (decision m03068); interior underscores and later tokens stay verbatim.
 */
function fuseSessionId(html) {
  const token = html.match(/^([^\s]*?)_(\d+)(?=\s|$)/);
  if (!token) return html;
  return `${token[1]}<span class="log-sub">${token[2]}</span>${html.slice(token[0].length)}`;
}

/**
 * Two-tone message: the part before the first `：` or `；` carries the outcome;
 * the separator and the reason/diagnostics tail after it read muted. Without a
 * separator the whole message keeps its single tone.
 */
function splitMessageBody(html) {
  const detail = html.search(/：|；/);
  if (detail < 0) return html;
  return `${html.slice(0, detail)}<span class="log-detail">${html.slice(detail)}</span>`;
}

/**
 * Table markup for one parsed message. Order is load-bearing: escape first so
 * the wrapped spans stay XML-safe, then fuse `_N`, then two-tone, and only then
 * replace platform codes — the chip pass matches raw-bracket tokens of the
 * escaped text, never its own span tags.
 */
function messageMarkup(message) {
  return splitMessageBody(fuseSessionId(escapeMessage(message))).replace(
    /\[(YT|TW|NC)\]/g,
    (unused, platform) => `<span class="log-tag">${platform}</span>`,
  );
}

/**
 * Split one record into the columns the table shows. Bracket tags carry the
 * record's identity: `[node]`, `[platform]`, then an optional `[标签]` such as
 * `[弹幕 转播]`. The node tag is consumed but not shown: `/api/logs` only ever
 * returns this process's records, so its value is constant and the column would
 * repeat one id on every row. Anything unrecognised stays in `message` verbatim,
 * so a UI-only or future-format line still renders as its full text.
 */
export function parseLogLine(line) {
  const raw = String(line ?? '');
  let rest = raw.trimStart();
  let time = '';
  let fullTime = '';
  let level = '';
  let component = '';
  const stamp = rest.match(TIMESTAMP);
  if (stamp) {
    // The column shows the clock only; the untouched stamp stays in the tooltip.
    fullTime = stamp[0].trim();
    time = stamp[2];
    rest = rest.slice(stamp[0].length);
  }
  const severity = rest.match(LEVELS);
  if (severity) {
    level = severity[1].toLowerCase();
    rest = rest.slice(severity[0].length).trimStart();
  }
  const head = rest.match(/^\[([^\]]{1,64})\]\s?/);
  if (head) {
    component = head[1];
    rest = rest.slice(head[0].length);
  }
  let node = '';
  let platform = '';
  let label = '';
  for (let i = 0; i < 3; i += 1) {
    const tag = rest.match(/^\[([^\]]{1,64})\]\s*/);
    if (!tag) break;
    const value = tag[1];
    const isPlatform = PLATFORM.test(value);
    if (!node && isPlatform) {
      platform = value;
    } else if (!node) {
      node = value;
    } else if (!platform && isPlatform) {
      platform = value;
    } else if (!label) {
      label = value;
    } else {
      break;
    }
    rest = rest.slice(tag[0].length);
  }
  // A record that parsed nothing (a UI-only line) keeps its whole text.
  const parsedSomething = time || level || component || node || platform || label;
  const message = rest.trim() || (parsedSomething ? '' : raw.trim());
  return {
    time,
    fullTime,
    level,
    component,
    node,
    platform,
    label,
    message,
    // Table markup for the message (two-tone, fused `_N`, platform chips);
    // `message` stays the verbatim text the row click copies.
    messageHtml: messageMarkup(message),
  };
}

export function logLineLevel(line) {
  // Tracing's level is authoritative; titles may contain ERROR or warning emoji.
  // Accept date+offset, older time-only records and explicit bare-level UI lines.
  const parsed = parseLogLine(line);
  if (parsed.level) return parsed.level;

  // Older explicit UI-only messages sometimes begin with an emoji instead.
  const text = parsed.message.trimStart();
  if (text.startsWith('❌')) {
    return 'error';
  }
  if (text.startsWith('⚠')) {
    return 'warn';
  }
  if (text.startsWith('✅') || text.startsWith('🚀')) {
    return 'info';
  }
  if (text.startsWith('🔄')) {
    return 'debug';
  }
  return '';
}

/** Copies the untouched record, never the shortened table cells. */
async function copyText(text, feedback, announce = null) {
  if (!text) return;
  try {
    await navigator.clipboard.writeText(text);
    flash(feedback, '已复制');
    announce?.('日志已复制到剪贴板');
  } catch (error) {
    console.debug('Clipboard unavailable:', error);
  }
}

function flash(element, label) {
  if (!element) return;
  if (element.classList?.contains('log-row')) {
    element.classList.add('log-row--copied');
    setTimeout(() => element.classList.remove('log-row--copied'), 600);
    return;
  }
  if (element.tagName === 'BUTTON') {
    markDone(element);
    return;
  }
  const previous = element.textContent;
  element.textContent = label;
  element.disabled = true;
  setTimeout(() => {
    element.textContent = previous;
    element.disabled = false;
  }, 900);
}

export { DEFAULT_MAX_LINES, DEFAULT_INTERVAL_MS };
