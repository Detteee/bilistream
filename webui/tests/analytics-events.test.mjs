// Unit tests for the pure helpers behind the 最近事件 panel (R3).
// No DOM: analytics-events.js is bundled into the lazy analytics.js chunk, so
// every window/filter/paging rule is plain data in and plain data out.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

import {
  EVENT_FILTERS, EVENT_FIRST_LIMIT, EVENT_LEVELS, EVENT_PAGE, EVENT_WINDOW_MS, EVENT_WINDOW_SECS,
  EVENTS_ALL_LOADED, EVENTS_WINDOW_EMPTY, FEED_MAX,
  eventFilter, eventParams, eventWindow, levelOf, mergeFeed, pageState, takeMore, withinWindow,
} from '../src/js/analytics-events.js';

const HOUR = 3600;
const DAY = 24 * HOUR;
const TO = 1_700_000_000; // a whole minute, so nothing below depends on rounding luck

test('the window is one day and one page is five rows', () => {
  assert.equal(EVENT_WINDOW_SECS, DAY);
  assert.equal(EVENT_WINDOW_MS, DAY * 1000);
  assert.equal(EVENT_PAGE, 5);
  // The first request fetches a buffer bigger than a page (R3.2).
  assert.ok(EVENT_FIRST_LIMIT > EVENT_PAGE);
});

test('the six groups are the ones index.html offers', () => {
  const html = readFileSync(new URL('../src/index.html', import.meta.url), 'utf8');
  const select = html.slice(html.indexOf('id="analytics-event-filter"'));
  assert.ok(select.length > 0, 'index.html must own a #analytics-event-filter select');
  const body = select.slice(select.indexOf('>') + 1, select.indexOf('</select>'));
  const values = [...body.matchAll(/<option\b[^>]*\bvalue="([^"]+)"/g)].map(match => match[1]);
  assert.deepEqual(values, EVENT_FILTERS.map(filter => filter.id));
  assert.deepEqual(EVENT_FILTERS.map(filter => filter.id), ['all', 'anomaly', 'bili', 'conn', 'infra', 'normal']);
});

test('every non-all group rides the server group parameter, never severity', () => {
  for (const filter of EVENT_FILTERS) {
    assert.ok(filter.label.length > 0, `${filter.id} needs a label`);
    assert.equal(filter.params.severity, undefined);
    if (filter.id === 'all') assert.deepEqual(filter.params, {});
    else assert.deepEqual(filter.params, { group: filter.id });
  }
});

test('eventFilter resolves ids, objects and unknown values', () => {
  assert.equal(eventFilter('anomaly').id, 'anomaly');
  assert.equal(eventFilter('conn').label, '连接中断');
  assert.equal(eventFilter(undefined).id, 'all');
  assert.equal(eventFilter(null).id, 'all');
  assert.equal(eventFilter('').id, 'all');
  assert.equal(eventFilter('nope').id, 'all');
  const filter = eventFilter('normal');
  assert.equal(eventFilter(filter), filter);
  assert.deepEqual(eventFilter(filter).params, { group: 'normal' });
});

test('the request window is the last 24 h of the range', () => {
  assert.deepEqual(eventWindow({ from: TO - DAY, to: TO }), { from: TO - DAY, to: TO });
  // A longer range still pages only inside the 24 h window (R3.1).
  assert.deepEqual(eventWindow({ from: TO - 7 * DAY, to: TO }), { from: TO - DAY, to: TO });
  // A shorter range is not widened.
  assert.deepEqual(eventWindow({ from: TO - HOUR, to: TO }), { from: TO - HOUR, to: TO });
  // Ending off-minute still lands on whole seconds (the API unit).
  assert.deepEqual(eventWindow({ from: TO - DAY + 0.7, to: TO + 0.7 }), { from: TO - DAY, to: TO });
  assert.deepEqual(eventWindow(null), { from: 0, to: 0 });
});

test('eventParams asks for a buffer first, then five rows per cursor page', () => {
  const range = { from: TO - 7 * DAY, to: TO };
  const first = eventParams(range, 'all');
  assert.deepEqual(first, { from: TO - DAY, to: TO, limit: EVENT_FIRST_LIMIT });
  const page = eventParams(range, 'all', 'cursor-1');
  assert.deepEqual(page, { from: TO - DAY, to: TO, limit: EVENT_PAGE, cursor: 'cursor-1' });
  // An empty cursor is the first page, not a page after "".
  assert.equal(eventParams(range, 'all', '').cursor, undefined);
  assert.equal(eventParams(range, 'all', null).limit, EVENT_FIRST_LIMIT);
});

test('whole-range events keep the original selected interval and bounded cursor pages', () => {
  const range = { from: TO - 730 * DAY + 17, to: TO - 4 };
  assert.deepEqual(eventWindow(range, 'range'), range);
  assert.deepEqual(eventParams(range, 'anomaly', null, 'range'), { ...range, limit: EVENT_FIRST_LIMIT, group: 'anomaly' });
  assert.deepEqual(eventParams(range, 'anomaly', 'older-page', 'range'), { ...range, limit: EVENT_FIRST_LIMIT, group: 'anomaly', cursor: 'older-page' });
  assert.equal(eventWindow(range).from, range.to - DAY);
});

test('each filter produces exactly the documented request parameters', () => {
  const range = { from: TO - DAY, to: TO };
  const expected = {
    all: { from: TO - DAY, to: TO, limit: EVENT_FIRST_LIMIT },
    anomaly: { from: TO - DAY, to: TO, limit: EVENT_FIRST_LIMIT, group: 'anomaly' },
    bili: { from: TO - DAY, to: TO, limit: EVENT_FIRST_LIMIT, group: 'bili' },
    conn: { from: TO - DAY, to: TO, limit: EVENT_FIRST_LIMIT, group: 'conn' },
    infra: { from: TO - DAY, to: TO, limit: EVENT_FIRST_LIMIT, group: 'infra' },
    normal: { from: TO - DAY, to: TO, limit: EVENT_FIRST_LIMIT, group: 'normal' },
  };
  for (const [id, params] of Object.entries(expected)) {
    assert.deepEqual(eventParams(range, id), params, `${id} request`);
    assert.equal(eventParams(range, id).severity, undefined, `${id} must not send severity`);
    for (const value of Object.values(eventParams(range, id))) assert.notEqual(value, undefined);
  }
  // A cursor page keeps the group so the server can page the same selection.
  assert.deepEqual(eventParams(range, 'bili', 'c1'), { from: TO - DAY, to: TO, limit: EVENT_PAGE, group: 'bili', cursor: 'c1' });
});

test('withinWindow keeps the inclusive last 24 h and drops junk timestamps', () => {
  const events = [
    { id: 'old', at: TO - DAY - 1 },
    { id: 'edge', at: TO - DAY },
    { id: 'middle', at: TO - HOUR },
    { id: 'now', at: TO },
    { id: 'future', at: TO + 1 },
    { id: 'none' },
    { id: 'bad', at: 'soon' },
  ];
  assert.deepEqual(withinWindow(events, TO).map(event => event.id), ['edge', 'middle', 'now']);
  // An explicit start overrides the 24 h default.
  assert.deepEqual(withinWindow(events, TO, TO - HOUR - 1).map(event => event.id), ['middle', 'now']);
  // Not-an-array is an empty page, not a crash.
  assert.deepEqual(withinWindow(undefined, TO), []);
  assert.deepEqual(withinWindow([], TO), []);
  assert.deepEqual(withinWindow([{ at: 0 }], 0).map(event => event.at), [0]);
});

test('takeMore pages the local buffer five at a time and reports exhaustion', () => {
  const buffer = Array.from({ length: 12 }, (unused, index) => ({ id: index }));
  assert.deepEqual(takeMore(buffer, 0).map(event => event.id), [0, 1, 2, 3, 4]);
  assert.deepEqual(takeMore(buffer, 5).map(event => event.id), [5, 6, 7, 8, 9]);
  // The tail is short, which is the signal to fetch the next server page.
  assert.deepEqual(takeMore(buffer, 10).map(event => event.id), [10, 11]);
  assert.deepEqual(takeMore(buffer, 12), []);
  // The remaining need is passed through so a click adds exactly one page.
  assert.deepEqual(takeMore(buffer, 3, 2).map(event => event.id), [3, 4]);
  assert.deepEqual(takeMore(buffer, 0, 0), []);
  assert.deepEqual(takeMore(undefined, 0), []);
});

test('pageState reads a server page defensively', () => {
  assert.deepEqual(pageState(undefined), { items: [], cursor: null, done: true });
  assert.deepEqual(pageState({ items: [{ at: TO }], next_cursor: 'c1', more: true }), { items: [{ at: TO }], cursor: 'c1', done: false });
  assert.deepEqual(pageState({ items: [], next_cursor: 'c2', more: false }), { items: [], cursor: 'c2', done: true });
  // No cursor means no further page even if `more` is missing (mock fixtures).
  assert.deepEqual(pageState({ items: [] }), { items: [], cursor: null, done: true });
  // The last page of a cursor walk ends the panel without a button (R3.2).
  assert.deepEqual(pageState({ items: [], next_cursor: null }), { items: [], cursor: null, done: true });
});

test('a load-more walk appends rows and stops on more:false', () => {
  const buffer = Array.from({ length: 20 }, (unused, index) => ({ id: index }));
  const shown = [];
  let at = 0;
  while (true) {
    const slice = takeMore(buffer, at);
    if (!slice.length) break;
    shown.push(...slice.map(event => event.id));
    at += slice.length;
  }
  assert.deepEqual(shown, buffer.map(event => event.id));
  const page = pageState({ items: [{ id: 20 }], next_cursor: 'c3', more: false });
  assert.equal(page.done, true);
});

test('levelOf maps the server severity to the panel wording (R3.4)', () => {
  assert.deepEqual(levelOf('error'), EVENT_LEVELS.error);
  assert.deepEqual(levelOf('warn'), EVENT_LEVELS.warn);
  assert.deepEqual(levelOf('info'), EVENT_LEVELS.info);
  // Unknown or missing severities are normal, not silent errors.
  assert.equal(levelOf(undefined).prefix, '正常：');
  assert.equal(levelOf('debug').level, 'info');
  assert.equal(levelOf('error').prefix, '异常：');
  assert.equal(levelOf('warn').prefix, '警告：');
  assert.equal(levelOf('info').prefix, '正常：');
  assert.equal(levelOf('error').tone, 'danger');
  assert.equal(levelOf('warn').tone, 'warning');
  assert.equal(levelOf('info').tone, 'ok');
});

test('the empty and exhausted texts are the documented ones', () => {
  assert.equal(EVENTS_WINDOW_EMPTY, '最近 24 小时没有事件');
  assert.equal(EVENTS_ALL_LOADED, '已加载全部');
});

// The orchestration below lives in analytics.js, which has no DOM harness of
// its own; these slices pin the R3 contract the helpers above are wired into.
const analyticsSource = () => readFileSync(new URL('../src/js/analytics.js', import.meta.url), 'utf8');

test('加载更多 folds the next page instead of re-rendering the panel', () => {
  const js = analyticsSource();
  const loadMore = js.slice(js.indexOf('async function loadMoreEvents('), js.indexOf('function paintEvents('));
  assert.match(loadMore, /takeMore\(feed\.items, feed\.shown, EVENT_PAGE - added\)/);
  assert.match(loadMore, /list\.append\(\.\.\.slice\.map\(eventRow\)\)/);
  // Rows already on screen survive a failed page; nothing calls setError here.
  assert.match(loadMore, /feed\.error = errorText\(error\)/);
  assert.match(loadMore, /more\.disabled = false/);
  assert.doesNotMatch(loadMore, /setError\('events'/);
  // The button is busy, still labelled 加载更多 and gives up its label last.
  assert.match(loadMore, /more\.disabled = true/);
  assert.match(loadMore, /more\.setAttribute\('aria-busy', 'true'\)/);
  assert.ok(loadMore.indexOf("more.disabled = true") < loadMore.indexOf("await history('events'"));
  assert.ok(!/more\.textContent/.test(loadMore), 'the label stays 加载更多 during a fetch');
  // A page the window cannot use must not loop on the same cursor forever.
  assert.match(loadMore, /page\.cursor === feed\.cursor/);
});

test('the footer explains the list: inline error, busy button or 已加载全部', () => {
  const js = analyticsSource();
  const footer = js.slice(js.indexOf('function eventFooter('), js.indexOf('async function loadMoreEvents('));
  assert.match(footer, /el\('p', 'analytics-events-error', `加载失败：\$\{feed\.error\}`\)/);
  assert.match(footer, /failed\.setAttribute\('role', 'status'\)/);
  assert.match(footer, /aria-controls', 'analytics-event-list'/);
  assert.match(footer, /el\('p', 'analytics-events-done', EVENTS_ALL_LOADED\)/);
});

test('renderEvents paints five rows of the last 24 h and resets on a new key', () => {
  const js = analyticsSource();
  const render = js.slice(js.indexOf('function renderEvents('), js.indexOf('// ---------- 本场详情'));
  assert.match(render, /pageState\(data\)/);
  assert.match(render, /eventWindowRows\(page\.items\)/);
  assert.match(render, /feed\.shown = Math\.min\(fresh \? EVENT_PAGE/);
  assert.match(render, /paintEvents\(\)/);
  assert.match(render, /eventFooter\(\)/);
  const paint = js.slice(js.indexOf('function paintEvents('), js.indexOf('function renderEvents('));
  assert.match(paint, /EVENTS_WINDOW_EMPTY/, 'recent mode retains the 24-hour empty label');
  assert.match(paint, /feed\.items\.slice\(0, feed\.shown\)/);
  assert.match(paint, /ol\.append\(\.\.\.feed\.items/);
});

test('switching the group drops the buffer and asks the server', () => {
  const js = analyticsSource();
  const handler = js.slice(js.indexOf("  $('analytics-event-filter').addEventListener"), js.indexOf("  for (const input of root.querySelectorAll('input[name=\"analytics-quality\"]'))"));
  assert.match(handler, /view\.eventFilter = \$\('analytics-event-filter'\)\.value \|\| 'all'/);
  assert.match(handler, /view\.events = null/);
  assert.match(handler, /history\('events', eventParams\(view\.range\)/);
  // The filter never runs over a single page on the client (R3.3).
  assert.doesNotMatch(handler, /\.items?\.filter\(|severity ===/);
});

const row = (id, at, extra = {}) => ({ id, at, kind: 'stream.ended', title: id, ...extra });

test('mergeFeed folds a fresh page back in, newest first', () => {
  const buffered = [row('c', 300), row('a', 100)];
  const fresh = [row('b', 200), row('a', 100)];
  const merged = mergeFeed(buffered, fresh);
  assert.deepEqual(merged.map(event => event.id), ['c', 'b', 'a'], 'ordered by at, newest first');
  assert.equal(merged[2], fresh[1], 'the fresh copy of a duplicate wins');
  assert.equal(FEED_MAX, 120);
});

test('mergeFeed collapses duplicates by id and never mutates its inputs', () => {
  const buffered = [row('a', 300), row('b', 200)];
  const fresh = [row('a', 300), row('b', 200), row('c', 100)];
  const beforeBuffered = structuredClone(buffered);
  const beforeFresh = structuredClone(fresh);
  const merged = mergeFeed(buffered, fresh);
  assert.deepEqual(merged.map(event => event.id), ['a', 'b', 'c']);
  assert.deepEqual(buffered, beforeBuffered);
  assert.deepEqual(fresh, beforeFresh);
});

test('mergeFeed keys rows without an id by time, kind and title', () => {
  const same = { at: 500, kind: 'cluster', title: '节点离线' };
  const merged = mergeFeed([same], [{ ...same, severity: 'error' }]);
  assert.equal(merged.length, 1, 'same at/kind/title is one row');
  assert.equal(merged[0].severity, 'error', 'and the fresh copy wins');
  const distinct = mergeFeed([same], [{ at: 500, kind: 'cluster', title: '节点恢复' }]);
  assert.equal(distinct.length, 2, 'a different title is a different row');
});

test('mergeFeed caps the buffer so a long window cannot grow without bound', () => {
  const many = Array.from({ length: 200 }, (_, index) => row(`e${index}`, 1000 - index));
  const merged = mergeFeed([], many);
  assert.equal(merged.length, FEED_MAX);
  assert.equal(merged[0].id, 'e0');
  assert.equal(merged.at(-1).id, `e${FEED_MAX - 1}`, 'the oldest rows are the ones dropped');
  assert.equal(mergeFeed(many, many, 3).length, 3, 'the cap is a parameter');
  assert.equal(mergeFeed(null, undefined).length, 0, 'missing buffers are empty, not a throw');
});
