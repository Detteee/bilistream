import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import vm from 'node:vm';
import {
  DASH, stopLiveDataToBili, biliTotals, aggregateAudience, sessionDuration, expectedResolution, customRange,
  missingNodeText, streamHeat, spectrumColor, broadcastGroups, biliStateLabel, rangeAudience, watchedSourceLabel, orDash, STOP_LIVE_DATA_FIELDS,
  cleanNotice, broadcastShape, interruptionMarks, presetRange,
} from '../src/js/analytics-format.js';
import {
  EVENT_PAGE, eventFilter, eventWindow, mergeFeed, pageState, withinWindow,
} from '../src/js/analytics-events.js';
import {
  createAnalyticsLoader, renderChunkError, CHUNK_ERROR_TITLE, CHUNK_ERROR_BODY, CHUNK_ERROR_BUTTON,
} from '../src/js/analytics-loader.js';
import { historyRoute } from '../mock/history-fixtures.mjs';
import { calendarRangeLabel } from '../src/js/analytics-calendar.js';

const fixture = async name => JSON.parse(await readFile(new URL(`./fixtures/${name}`, import.meta.url), 'utf8'));
const DAY = 86400;
const NOW = 1_790_000_000;

test('StopLiveData allowlist is code + six fields, with no revenue', () => {
  assert.deepEqual(Object.keys(STOP_LIVE_DATA_FIELDS).sort(), ['AddFans', 'DanmuNum', 'LiveTime', 'MaxOnline', 'NewFansClub', 'WatchedCount']);
  const bili = stopLiveDataToBili({ code: 0, data: { WatchedCount: 1, DanmuNum: 2, AddFans: 3, NewFansClub: 4, MaxOnline: 5, LiveTime: 9, HamsterRmb: 12345 } });
  assert.deepEqual(bili, { state: 'ok', watched: 1, danmu: 2, add_fans: 3, new_fans_club: 4, max_online: 5 });
  assert.doesNotMatch(JSON.stringify(bili), /hamster|rmb|live_time|LiveTime/i, 'no revenue and LiveTime never surfaces');
});

test('the valid live-session fixture maps to totals; duration never comes from LiveTime', async () => {
  const reply = await fixture('stoplivedata_live_session.json');
  const bili = stopLiveDataToBili(reply);
  assert.deepEqual(bili, { state: 'ok', watched: 469, danmu: 457, add_fans: 0, new_fans_club: 0, max_online: 2765 });
  const session = { started_at: NOW - 3600, ended_at: NOW, bili };
  assert.equal(sessionDuration(session), 3600, 'our own start/end, not LiveTime 17434');
  assert.equal(sessionDuration({ started_at: NOW - 60, ended_at: null }, NOW), 60, 'open session runs to now');
  const t = biliTotals(bili);
  assert.equal(t.max_online, 2765, 'MaxOnline stays in the payload so a bad reply can still be rejected');
});

test('the whole unknown-key fixture (WatchedCount positive, others -999999) is a failed summary: every total is --', async () => {
  const reply = await fixture('stoplivedata_unknown_key.json');
  assert.ok(reply.data.WatchedCount > 0 && reply.data.AddFans === -999999, 'fixture loaded whole');
  const bili = stopLiveDataToBili(reply);
  assert.equal(bili.state, 'failed');
  const t = biliTotals(bili);
  for (const key of ['watched', 'danmu', 'add_fans', 'new_fans_club', 'max_online']) {
    assert.equal(t[key], null, key);
    assert.equal(orDash(t[key]), DASH, `${key} renders --`);
  }
  // Same if a backend ever passed the sentinels through as an "ok" row.
  const raw = { state: 'ok', online_peak: 120, watched: 1167856, danmu: 0, add_fans: -999999, new_fans_club: 0, max_online: 0 };
  const guarded = biliTotals(raw);
  assert.equal(guarded.state, 'failed');
  assert.equal(guarded.watched, null, 'the positive WatchedCount is not shown either');
  assert.equal(guarded.online_peak, 120, '在线峰值 comes from our samples and stays');
  const agg = aggregateAudience([{ bili: raw }]);
  assert.equal(agg.watched, null);
  assert.equal(agg.max_online, null);
  assert.doesNotMatch(JSON.stringify([t, guarded, agg]), /999999|1167856|1,167,856/);
});

test('-101 (not logged in), pending and missing summaries all show --', () => {
  assert.equal(stopLiveDataToBili({ code: -101, message: '账号未登录' }).state, 'failed');
  const pending = biliTotals({ state: 'pending', online_peak: 50, watched: null });
  assert.equal(pending.state, 'pending');
  assert.equal(biliStateLabel(pending.state), '结束后汇总');
  assert.equal(orDash(pending.watched), DASH);
  assert.equal(biliStateLabel(biliTotals({ state: 'skipped' }).state), '无 B 站汇总');
  assert.equal(biliTotals(null).state, 'none');
  const valid = biliTotals({ state: 'ok', watched: 10, danmu: 1, add_fans: 0, new_fans_club: 0 });
  assert.equal(valid.max_online, null, 'MaxOnline missing → tile omitted');
  assert.equal(valid.add_fans, 0, 'a real 0 is not --');
});

test('range totals sum only valid summaries; 最大在线 only when present', () => {
  const agg = aggregateAudience([
    { bili: { state: 'ok', online_peak: 30, watched: 100, danmu: 5, add_fans: 1, new_fans_club: 0, max_online: null } },
    { bili: { state: 'ok', online_peak: 90, watched: 50, danmu: 5, add_fans: 2, new_fans_club: 1, max_online: 120 } },
    { bili: { state: 'failed', online_peak: 200 } },
    { bili: { state: 'pending', online_peak: 10 } },
  ]);
  assert.deepEqual(agg, { sessions: 4, summarized: 2, pending: 1, online_peak: 200, watched: 150, danmu: 10, add_fans: 3, new_fans_club: 1, max_online: 120 });
  assert.equal(aggregateAudience([{ bili: { state: 'failed' } }]).watched, null);
});

test('watched fallback has explicit sample provenance while summary status and other missing totals remain', () => {
  for (const state of ['pending', 'failed', 'skipped']) {
    const sample = biliTotals({ state, watched: 0, watched_source: 'sample', online_peak: 12 });
    assert.equal(sample.state, state);
    assert.equal(sample.watched, 0);
    assert.equal(watchedSourceLabel(sample.watched_source), '最后采样');
    for (const field of ['danmu', 'add_fans', 'new_fans_club', 'max_online']) assert.equal(sample[field], null);
    assert.equal(biliTotals({ state, watched: 777 }).watched, null, 'no inferred sample provenance');
  }
  assert.equal(biliStateLabel('failed'), '汇总获取失败');
  const sentinel = biliTotals({ state: 'ok', watched: 1167856, watched_source: 'summary', add_fans: -999999 });
  assert.equal(sentinel.watched, null);
  assert.equal(sentinel.state, 'failed');
  assert.equal(biliTotals({ state: 'failed', watched: -1, watched_source: 'sample' }).watched, null);
});

test('range audience consumes already deduplicated server totals and labels mixed sample coverage', () => {
  const result = rangeAudience({ watched: 607, watched_source: 'mixed', danmu: 9, online_peak: 45 });
  assert.equal(result.watched, 607);
  assert.equal(watchedSourceLabel(result.watched_source), '汇总与采样合计');
  assert.equal(result.danmu, 9);
  assert.equal(result.add_fans, null);
  assert.equal(rangeAudience({ watched: -999999 }).watched, null);
  assert.equal(rangeAudience(null).watched, null);
});

test('custom range: raw samples only when ≤ 3 days and inside retention.raw_days', () => {
  const retention = { raw_days: 7 };
  assert.equal(expectedResolution(NOW - 3 * DAY, NOW, retention, NOW), 'raw');
  assert.equal(expectedResolution(NOW - 3 * DAY - 1, NOW, retention, NOW), '1m', 'longer than 3 days');
  assert.equal(expectedResolution(NOW - 9 * DAY, NOW - 7 * DAY, retention, NOW), '1m', 'short but outside the raw window');
  assert.equal(expectedResolution(NOW - 2 * DAY, NOW, { raw_days: 1 }, NOW), '1m', 'follows the configured raw_days');
  assert.equal(expectedResolution(NOW - DAY, NOW, null, NOW), '1m', 'no retention known → rollups');
  // The mock answers with the same rule.
  const ok = data => ({ success: true, data });
  const tier = (from, to) => historyRoute('/api/history/stats', new URLSearchParams({ from, to, max_points: 100 }), 'populated', ok, NOW)[1].data.resolution;
  assert.equal(tier(NOW - 3 * DAY, NOW), 'raw');
  assert.equal(tier(NOW - 9 * DAY, NOW - 7.5 * DAY), '1m');
});

test('custom range validation permits retained peer history beyond the local rollup window', () => {
  const now = Math.floor(new Date(2026, 9, 14, 12).getTime() / 1000);
  const r = customRange('2026-10-12', '2026-10-13', 90, now);
  assert.equal(r.preset, 'custom');
  assert.equal(r.to - r.from, 2 * DAY);
  assert.equal(customRange('2026-10-14', '2026-10-14', 90, now).to, now, 'clamped to now');
  assert.equal(customRange('2026-01-01', '2026-10-13', 90, now).preset, 'custom');
  assert.ok(customRange('2023-01-01', '2023-01-02', 90, now).error);
  assert.ok(customRange('2026-10-13', '2026-10-12', 90, now).error);
  assert.ok(customRange('', '2026-10-12', 90, now).error);
});

test('missing nodes: grouped copy, unknown reason falls back, detail only as title', () => {
  const info = missingNodeText([
    { node_id: 'sg-3', reason: 'timeout', detail: 'peer request timed out after 3000 ms' },
    { node_id: 'sg-4', reason: 'timeout' },
    { node_id: 'osaka-2', reason: 'unsupported' },
    { node_id: 'x', reason: 'weird' },
  ]);
  assert.equal(info.text, '部分数据缺失：sg-3、sg-4 未响应；osaka-2 版本过旧，不支持统计；x 读取失败，以下统计不含这些节点。');
  assert.doesNotMatch(info.text, /3000 ms/);
  assert.equal(info.nodes[0].title, 'peer request timed out after 3000 ms');
  assert.equal(missingNodeText([]), null);
});

test('calendar heat is a 0–24 hour spectrum, not a relative more/less step', () => {
  assert.equal(streamHeat(0), 0);
  assert.equal(streamHeat(null), 0);
  assert.equal(streamHeat(12 * 3600), 0.5);
  assert.equal(streamHeat(24 * 3600), 1);
  assert.equal(streamHeat(30 * 3600), 1);
  assert.equal(spectrumColor(0), 'var(--heat-0)');
  assert.equal(spectrumColor(0.5), 'color-mix(in srgb, var(--heat-2) 50%, var(--heat-3) 50%)');
  assert.equal(spectrumColor(1), 'color-mix(in srgb, var(--heat-3) 0%, var(--heat-4) 100%)');
  assert.notEqual(spectrumColor(0.25), spectrumColor(0.75));
});

test('calendar failure cell and legend share the theme danger frame (R5)', async () => {
  const css = await readFile(new URL('../src/styles.css', import.meta.url), 'utf8');
  const view = await readFile(new URL('../src/js/analytics.js', import.meta.url), 'utf8');
  // The old outer box-shadow spread began outside the rounded border box, so its
  // corners left dark notches against the 14px heat square. The frame now sits
  // inside the cell and inherits its radius; the 3px grid gap is untouched.
  assert.match(css, /\.analytics \.analytics-heat\[data-fail\] \{ position: relative; \}/);
  assert.match(css, /\.analytics \.analytics-heat\[data-fail\]::after \{\n  content: '';\n  position: absolute;\n  inset: 0;\n  box-sizing: border-box;\n  border: 2px solid var\(--danger\);\n  border-radius: inherit;\n  pointer-events: none;\n\}/);
  assert.doesNotMatch(css, /analytics-heat\[data-fail\][^\n]*\{[^}]*box-shadow/, 'no outward shadow in the grid gap');
  // The legend swatch is the same element + attribute, so key and map cannot drift.
  assert.match(view, /const sw = el\('span', 'analytics-heat'\);\n    Object\.assign\(sw\.dataset, attrs\);/, 'the 有异常 key reuses the cell marker');
  assert.match(view, /\['有异常', \{ fail: '' \}\]/);
});

test('audience sessions group ffmpeg pushes by Bilibili live or source id', () => {
  const broadcasts = broadcastGroups([
    { id: 'a', broadcast_id: 'live:aa', started_at: 10, channel_name: '频道', platform: 'YT', source_id: 'vid1', bili: { state: 'ok', watched: 100, danmu: 4, add_fans: 1, online_peak: 20 } },
    { id: 'b', broadcast_id: 'live:aa', started_at: 50, channel_name: '频道', platform: 'YT', source_id: 'vid1', bili: { state: 'ok', watched: 100, danmu: 4, add_fans: 1, online_peak: 40 } },
    { id: 'c', broadcast_id: 'src:TW:99', started_at: 80, channel_name: '其他', platform: 'TW', source_id: '99', bili: { state: 'pending', online_peak: 5, watched: 3, watched_source: 'sample' } },
    { id: 'd', broadcast_id: 'src:TW:99', started_at: 90, channel_name: '其他', platform: 'TW', source_id: '99', bili: { state: 'pending', online_peak: 8, watched: 7, watched_source: 'sample' } },
  ]);
  assert.equal(broadcasts.length, 2);
  assert.equal(broadcasts[0].id, 'src:TW:99');
  assert.equal(broadcasts[0].bili.online_peak, 8);
  assert.equal(broadcasts[0].bili.watched, 7);
  assert.equal(broadcasts[0].bili.danmu, null);
  assert.equal(broadcasts[1].id, 'live:aa');
  assert.equal(broadcasts[1].segments.length, 1, 'one channel, one 段');
  assert.equal(broadcasts[1].segments[0].eids, 'a,b', 'both sessions chart together');
  assert.equal(broadcasts[1].bili.watched, 100);
  assert.equal(broadcasts[1].bili.online_peak, 40);
  assert.deepEqual(broadcasts[1].channels, ['频道']);
});

test('a broadcast that switched channel names every channel it carried', () => {
  // Priority switch mid-live: the B站 live id stays, the source channel and
  // video change. The option label must name both channels, not one channel
  // with both video ids.
  const [b] = broadcastGroups([
    { id: 'a', broadcast_id: 'live:aa', started_at: 10, channel_name: '频道甲', channel_id: 'UC1', source_id: 'vid1', bili: { state: 'ok', watched: 5 } },
    { id: 'b', broadcast_id: 'live:aa', started_at: 60, channel_name: '频道乙', channel_id: 'UC2', source_id: 'vid2', bili: { state: 'ok', watched: 9 } },
    { id: 'c', broadcast_id: 'live:aa', started_at: 90, channel_name: '频道甲', channel_id: 'UC1', source_id: 'vid3', bili: { state: 'ok', watched: 9 } },
  ]);
  assert.deepEqual(b.channels, ['频道甲', '频道乙'], 'each channel once, in relay order');
  assert.equal(b.id, 'live:aa');
  assert.deepEqual(b.segments.map(s => s.channelName), ['频道甲', '频道乙', '频道甲'],
    'A→B→A is three 段, so 场 and 段 never mean the same thing');
  assert.deepEqual(b.segments.map(s => s.eids), ['a', 'b', 'c']);
  const [nameless] = broadcastGroups([
    { id: 'x', broadcast_id: 'live:bb', started_at: 5, channel_name: '', channel_id: 'UC9', bili: { state: 'none' } },
  ]);
  assert.deepEqual(nameless.channels, ['UC9'], 'a nameless session falls back to its channel id');
});

test('a 场次 stays open until every member has ended_at', () => {
  const open = broadcastGroups([
    { id: 'a', broadcast_id: 'live:x', started_at: 10, ended_at: 20, channel_name: '甲', channel_id: 'UC1' },
    { id: 'b', broadcast_id: 'live:x', started_at: 20, ended_at: null, channel_name: '甲', channel_id: 'UC1' },
  ])[0];
  assert.equal(open.started_at, 10);
  assert.equal(open.ended_at, null, 'an open member keeps the 场次 open; max(20, 0) must not close it');
  assert.equal(open.segments[0].ended_at, null);

  const closed = broadcastGroups([
    { id: 'a', broadcast_id: 'live:y', started_at: 10, ended_at: 20, channel_name: '甲', channel_id: 'UC1' },
    { id: 'b', broadcast_id: 'live:y', started_at: 20, ended_at: 50, channel_name: '甲', channel_id: 'UC1' },
  ])[0];
  assert.equal(closed.ended_at, 50);
  assert.equal(closed.segments[0].ended_at, 50);
});

test('mock sessions carry no revenue and never leak sentinels', () => {
  const ok = data => ({ success: true, data });
  const [, body] = historyRoute('/api/history/sessions', new URLSearchParams({ from: NOW - 30 * DAY, to: NOW, limit: 500 }), 'populated', ok, NOW);
  const text = JSON.stringify(body);
  assert.doesNotMatch(text, /HamsterRmb|revenue|收益|-999999/);
  const states = new Set(body.data.items.map(s => s.bili.state));
  assert.ok(states.has('ok') && states.has('pending'));
  for (const s of body.data.items) {
    assert.ok(Number.isFinite(s.bili.online_peak), 'online_peak from samples even when pending/failed');
    if (s.bili.state !== 'ok') assert.equal(s.bili.watched, null);
  }
});

// ---------- chunk loader + error state (tiny fake DOM) ----------
class FakeNode {
  constructor(tag, doc) { this.tagName = tag.toUpperCase(); this.ownerDocument = doc; this.children = []; this.attributes = {}; this.dataset = {}; this.listeners = {}; this.textContent = ''; this.hidden = false; this.className = ''; this.id = ''; this.type = ''; }
  append(...nodes) { for (const n of nodes) { n.parentNode = this; this.children.push(n); } }
  setAttribute(k, v) { this.attributes[k] = String(v); }
  getAttribute(k) { return this.attributes[k] ?? null; }
  addEventListener(type, fn) { (this.listeners[type] ||= []).push(fn); }
  click() { for (const fn of this.listeners.click || []) fn({ type: 'click' }); }
  focus() { this.ownerDocument.activeElement = this; }
  find(pred) { for (const c of this.children) { if (pred(c)) return c; const hit = c.find(pred); if (hit) return hit; } return null; }
}
function fakeView() {
  const doc = { activeElement: null, createElement: tag => new FakeNode(tag, doc) };
  const view = new FakeNode('section', doc);
  const shell = new FakeNode('section', doc);
  view.append(shell);
  return { doc, view, shell };
}

test('chunk-load failure shows the agreed error state with one focused reload button', async () => {
  const { doc, view, shell } = fakeView();
  let reloads = 0;
  const loader = createAnalyticsLoader({
    importer: () => Promise.reject(new TypeError('Failed to fetch dynamically imported module')),
    getView: () => view, deps: {}, reload: () => { reloads++; },
  });
  assert.equal(await loader.mount(), null);
  assert.equal(loader.failed, true);
  assert.equal(shell.hidden, true, 'module shells are hidden');
  const panel = view.children.at(-1);
  assert.equal(panel.getAttribute('role'), 'alert');
  assert.equal(panel.find(n => n.tagName === 'H2').textContent, '统计模块加载失败');
  assert.equal(panel.find(n => n.tagName === 'P').textContent, '页面可能已更新，请重新加载后再试。');
  const buttons = [];
  panel.find(n => { if (n.tagName === 'BUTTON') buttons.push(n); return false; });
  assert.equal(buttons.length, 1, 'single button, no 重试');
  assert.equal(buttons[0].textContent, '重新加载页面');
  assert.match(buttons[0].className, /analytics-reload-btn/, 'class carries the ≥44px min-height rule');
  assert.equal(doc.activeElement, buttons[0], 'focus moves to 重新加载页面');
  buttons[0].click();
  assert.equal(reloads, 1, 'the button reloads the page');
  assert.equal(await loader.mount(), null, 'a second activation does not stack another panel');
  assert.equal(view.children.length, 2);
  assert.deepEqual([CHUNK_ERROR_TITLE, CHUNK_ERROR_BODY, CHUNK_ERROR_BUTTON], ['统计模块加载失败', '页面可能已更新，请重新加载后再试。', '重新加载页面']);
});

test('the reload button is at least 44px tall in the stylesheet', async () => {
  const css = await readFile(new URL('../src/styles.css', import.meta.url), 'utf8');
  assert.match(css, /\.analytics \.analytics-reload-btn\s*\{[^}]*min-height:\s*44px/);
  const js = await readFile(new URL('../src/js/analytics-loader.js', import.meta.url), 'utf8');
  assert.doesNotMatch(js, /重试/);
  assert.doesNotMatch(js, /innerHTML|insertAdjacentHTML/);
});

test('loader imports once (prefetch is memoised), injects deps, and skips mount if the user left', async () => {
  const { view } = fakeView();
  let imports = 0;
  const calls = [];
  const module = { mountAnalytics: (v, d) => calls.push(['mount', v, d]), unmountAnalytics: () => calls.push(['unmount']), refreshIfVisible: () => calls.push(['refresh']) };
  let active = true;
  const deps = { getJson: () => {} };
  const loader = createAnalyticsLoader({ importer: async () => { imports++; return module; }, getView: () => view, deps, reload: () => {}, isActive: () => active });
  loader.prefetch();
  loader.prefetch();
  await loader.mount();
  assert.equal(imports, 1);
  assert.deepEqual(calls[0], ['mount', view, deps]);
  loader.refreshIfVisible();
  loader.unmount();
  assert.deepEqual(calls.slice(1).map(c => c[0]), ['refresh', 'unmount']);
  active = false;
  await loader.mount();
  assert.equal(calls.filter(c => c[0] === 'mount').length, 1, 'no mount after leaving 统计');
});

test('a prefetch failure is silent and surfaces only on mount', async () => {
  const { view } = fakeView();
  const loader = createAnalyticsLoader({ importer: () => Promise.reject(new Error('offline')), getView: () => view, deps: {}, reload: () => {} });
  loader.prefetch();
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.equal(view.children.length, 1, 'nothing rendered by a prefetch');
  await loader.mount();
  assert.equal(view.children.length, 2);
});

test('renderChunkError works on its own', () => {
  const { view, doc } = fakeView();
  renderChunkError(view, { doc, reload: () => {} });
  assert.equal(view.getAttribute('aria-busy'), 'false');
});

test('admin markup: 录像投稿 is gated, 统计 and 通知 have their views and no revenue copy', async () => {
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  const tabs = [...html.matchAll(/class="tab[^"]*" id="tab-([a-z]+)"/g)].map(m => m[1]);
  assert.deepEqual(tabs, ['overview', 'uploads', 'manage', 'settings', 'logs', 'analytics', 'notify']);
  assert.match(html, /id="tab-uploads"[^>]*hidden>/);
  assert.match(html, /id="view-notify"/);
  assert.match(html, /id="tab-notify" data-view="notify"/);
  assert.match(html, /<symbol id="i-chart"/);
  assert.match(html, /id="view-analytics"/);
  const main = await readFile(new URL('../src/js/main.js', import.meta.url), 'utf8');
  assert.match(main, /const VIEW_IDS = \['overview', 'uploads', 'manage', 'settings', 'logs', 'analytics', 'notify'\]/);
  assert.match(main, /import\('\.\/analytics\.js'\)/);
  const view = await readFile(new URL('../src/js/analytics.js', import.meta.url), 'utf8');
  for (const text of [html, view]) assert.doesNotMatch(text, /HamsterRmb|收益|revenue/i);
  assert.doesNotMatch(view, /innerHTML|insertAdjacentHTML|outerHTML/);
  assert.doesNotMatch(view, /from '\.\/(api|state|dom|format|overview)\.js'/, 'the chunk imports no app module');
  assert.doesNotMatch(view, /LiveTime|live_time|duration_secs/, 'duration is computed from started_at/ended_at only');
  assert.doesNotMatch(view, /openid/i, 'no admin openid in 统计');
});

// ---------- design review rev 2 ----------
import { endReasonLabel } from '../src/js/analytics-format.js';

test('B4: 结束原因 maps codes to zh-CN; unknown → 其他, never the raw code', async () => {
  assert.equal(endReasonLabel('source_ended'), '正常结束（源已下播）');
  assert.equal(endReasonLabel('bili_stopped'), '正常结束（B站 已下播）');
  assert.equal(endReasonLabel('user_stop'), '正常结束（手动停止）');
  assert.equal(endReasonLabel('intentional_restart'), '计划内重启');
  assert.equal(endReasonLabel('cluster_handoff'), '节点交接（不计入）');
  assert.equal(endReasonLabel('process_restart'), '异常退出（进程重启）');
  assert.equal(endReasonLabel('aborted'), '异常退出（中断）');
  for (const raw of ['failed', 'weird_code', 'toString', '__proto__', 'SOURCE_ENDED']) assert.equal(endReasonLabel(raw), '其他');
  assert.equal(endReasonLabel(null), DASH, 'still open');
  const view = await readFile(new URL('../src/js/analytics.js', import.meta.url), 'utf8');
  assert.match(view, /const last = segments\[segments\.length - 1\];/);
  assert.match(view, /const end = last\.end;/);
  assert.match(view, /\['结束原因', end\.label, end\.detail, end\.tone\]/);
  assert.match(view, /el\('dt', 'cluster-node-meta-label', label\)/);
  assert.match(view, /el\('dd', 'cluster-node-meta-value', value\)/);
  const css = await readFile(new URL('../src/styles.css', import.meta.url), 'utf8');
  assert.match(css, /\.analytics-detail-dialog \.cluster-node-meta-label \{ flex: 0 0 48px; \}/);
  assert.match(css, /\.analytics-detail-dialog \.cluster-node-meta-value\[data-tone="warn"\] \{ color: var\(--warn\); \}/);
  assert.match(css, /\.analytics-detail-dialog \.cluster-node-meta-value\[data-tone="danger"\] \{ color: var\(--danger\); \}/);
  assert.match(css, /\.analytics-detail-dialog \.cluster-node-meta-value small \{[^}]*color: var\(--text-mute\);/);
});

test('B2: 中断 marks come from row boundaries and in-row gaps', () => {
  const row = (started_at, gaps = []) => ({ started_at, gaps });
  const group = rows => ({ segments: [{ members: rows }] });
  assert.deepEqual(interruptionMarks(group([row(100)])), []);
  assert.deepEqual(interruptionMarks(group([row(100, [[200, 230, 'reconnecting']])])), [200]);
  assert.deepEqual(interruptionMarks(group([row(100), row(200)])), [200]);
  assert.deepEqual(interruptionMarks(group([row(100, [[200, 260, 'failed']]), row(250)])), [200]);
  const production = group([row(0, [[3600, 3660, 'reconnecting']]), row(7200), row(14400), row(14820)]);
  assert.deepEqual(interruptionMarks(production), [3600, 7200, 14400, 14820]);
  assert.equal(broadcastShape(1, 4), '4 次中断');
});

test('B2b: the 频道 sub-line counts 段 only when the channel switched', () => {
  assert.equal(broadcastShape(1, 0), '');
  assert.equal(broadcastShape(1, 1), '1 次中断');
  assert.equal(broadcastShape(2, 1), '2 段 · 1 次中断');
  assert.equal(broadcastShape(3, 4), '3 段 · 4 次中断');
});

test('B3: 段 switches are 中断 marks in one 场 chart, not paging', async () => {
  const view = (await Promise.all(['analytics.js', 'analytics-charts.js'].map(name => readFile(new URL(`../src/js/${name}`, import.meta.url), 'utf8')))).join('\n');
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  const format = await readFile(new URL('../src/js/analytics-format.js', import.meta.url), 'utf8');
  // One 场, one page: the switch shows as a dashed warn line inside the plot.
  assert.match(format, /export function interruptionMarks\(group\) \{/);
  assert.match(view, /const marks = interruptionMarks\(group\);/);
  // §3.4: assert the hooks are wired, not one exact statement. The 场次 band
  // paints in drawClear — under the grid and series, so it can never tint the
  // data lines — while the 中断 marks stay in the top draw pass.
  const hooks = view.match(/hooks:\s*\{([^}]*)\}/);
  assert.ok(hooks, 'uplotOptions wires a hooks object');
  const drawHooks = hooks[1].match(/draw:\s*\[([^\]]*)\]/);
  const clearHooks = hooks[1].match(/drawClear:\s*\[([^\]]*)\]/);
  assert.ok(drawHooks, 'uplotOptions wires a draw hook');
  assert.ok(clearHooks, 'uplotOptions wires a drawClear hook');
  // Both hooks read the live spec off the host, so a 场次 switch repaints in
  // place instead of remounting the chart (that remount was the jitter).
  assert.match(drawHooks[1], /drawInterrupts\(u,\s*host\._spec\?\.marks\)/, 'the 中断 marks draw hook is wired');
  assert.match(clearHooks[1], /drawBroadcastBand\(u,\s*host\._spec\?\.broadcastBand \?\? null\)/, 'the 场次 band draw hook is wired');
  assert.doesNotMatch(drawHooks[1], /drawBroadcastBand/, 'the band never shares the draw pass with the marks');
  assert.match(view, /import \{[^}]*\bbandRange\b[^}]*\bplotX\b[^}]*\} from '\.\/analytics-format\.js'/, 'the chart imports the shared canvas mapper');
  assert.doesNotMatch(view, /function plotX\(/, 'analytics.js must not reimplement plotX');
  assert.match(view, /ctx\.setLineDash\(\[4, 3\]\)/);
  assert.match(view, /cssVar\('--warn'\)/);
  // The word 中断 is a legend entry, never painted per line.
  assert.doesNotMatch(view, /fillText\('中断'/);
  assert.match(view, /el\('span', 'analytics-legend-mark'\), el\('span', '', '中断'\)/);
  // Paging and the tab strip are gone for good.
  assert.doesNotMatch(view, /analytics-detail-prev|analytics-detail-next|analytics-segment|renderSegmentTabs/);
  assert.doesNotMatch(html, /analytics-detail-prev|analytics-detail-next|analytics-detail-segments/);
  assert.doesNotMatch(format, /neighbourLabel/);
});

test('B1: audience detail entry and record paging are wired into the detail dialog', async () => {
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  assert.match(html, /id="analytics-aud-session"[^]*?<button class="[^"]*analytics-detail-open[^"]*" type="button" id="analytics-aud-detail" hidden>查看本场详情<\/button>/);
  const css = await readFile(new URL('../src/styles.css', import.meta.url), 'utf8');
  assert.match(css, /\.analytics \.analytics-detail-open \{ min-height: 44px; \}/);
  const audience = html.slice(html.indexOf('data-module="audience"'), html.indexOf('data-module="calendar"'));
  assert.doesNotMatch(audience, /analytics-session-(prev|next|page-note)/, 'record paging is no longer mounted in the audience card');
  const dialog = html.slice(html.indexOf('<dialog class="analytics-detail-dialog"'), html.indexOf('</dialog>', html.indexOf('<dialog class="analytics-detail-dialog"')));
  for (const id of ['analytics-detail-records', 'analytics-session-prev', 'analytics-session-next', 'analytics-session-page-note']) assert.ok(dialog.includes(`id="${id}"`), `${id} is mounted in the record dialog`);
});

test('B2: 查看日志 and dialog 关闭 get 44px targets at ≤560px', async () => {
  const css = await readFile(new URL('../src/responsive.css', import.meta.url), 'utf8');
  const block = css.slice(css.indexOf('@media (max-width: 560px)', css.indexOf('12b. Analytics')));
  assert.match(block.slice(0, block.indexOf('\n}')), /\.analytics-logs-btn,\s*\.analytics \.analytics-detail-close \{ min-height: 44px; min-width: 44px; \}/);
  const view = await readFile(new URL('../src/js/analytics.js', import.meta.url), 'utf8');
  assert.match(view, /'btn-secondary compact-btn analytics-logs-btn', '查看日志'/);
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  assert.match(html, /class="[^"]*analytics-detail-close[^"]*" type="button" id="analytics-detail-close"/);
});

import { END_REASONS } from '../mock/history-fixtures.mjs';
test('mock end_reason uses only the seven backend codes, each mapped (open → --)', () => {
  assert.deepEqual([...END_REASONS].sort(), ['aborted', 'bili_stopped', 'cluster_handoff', 'intentional_restart', 'process_restart', 'source_ended', 'user_stop']);
  const ok = data => ({ success: true, data });
  const [, body] = historyRoute('/api/history/sessions', new URLSearchParams({ from: NOW - 30 * DAY, to: NOW, limit: 500 }), 'populated', ok, NOW);
  const seen = new Set();
  for (const s of body.data.items) {
    if (s.ended_at === null) { assert.equal(s.end_reason, null); assert.equal(endReasonLabel(s.end_reason), DASH); continue; }
    assert.ok(END_REASONS.includes(s.end_reason), `unexpected mock end_reason ${s.end_reason}`);
    assert.notEqual(endReasonLabel(s.end_reason), '其他');
    seen.add(s.end_reason);
  }
  assert.ok(seen.size >= 5, 'mock exercises most codes');
  assert.ok(body.data.items.some(s => s.failures > 0 && ['aborted', 'process_restart'].includes(s.end_reason)));
});

// ---------- clear history (W18/W19) ----------

test('W18: 清理历史 is a bare toolbar trash icon confirmed by its dialog', async () => {
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  // It sits in the panel toolbar with the range and refresh controls as an
  // icon-only action: no extra row and no standing explainer copy.
  assert.doesNotMatch(html, /analytics-maintenance/, 'the separate maintenance row is gone');
  assert.doesNotMatch(html, /历史只保存在本节点/, 'no inline scope line');
  assert.match(html, /<div class="panel__actions">[\s\S]*id="analytics-clean-btn"[\s\S]*?<\/div>\s*<\/div>\s*<div class="panel__body">/);
  // The same trash glyph as the 裁剪 clear buttons in the status card.
  assert.match(html, /id="analytics-clean-btn" class="[^"]*btn-ghost[^"]*icon-btn[^"]*"[^>]*>[\s\S]{0,120}<use href="#i-trash" \/>\s*<\/svg>\s*<\/button>/, 'quiet ghost icon like the 裁剪 clear');
  assert.match(html, /id="analytics-clean-btn"[^>]*title="清理集群历史"[^>]*aria-label="清理集群历史"/);
  assert.match(html, /id="yt-crop-clear-btn"[\s\S]{0,200}<use href="#i-trash" \/>/, 'the crop clear keeps the shared symbol');
  const css = await readFile(new URL('../src/styles.css', import.meta.url), 'utf8');
  assert.match(css, /\.analytics \.panel__actions \.analytics-clean \{ margin-left: var\(--sp-2\); \}/);
  assert.match(css, /\.analytics \.panel__actions \.analytics-clean:hover:not\(:disabled\),[\s\S]{0,90}color: var\(--danger\)/, 'it turns red only on hover');
  assert.doesNotMatch(css, /\.analytics-maintenance/, 'the removed row left no dead style');
  const shared = await readFile(new URL('../src/shared.css', import.meta.url), 'utf8');
  assert.match(shared, /\.btn-ghost\s*\{/, 'the button reuses the shared ghost style');
  assert.match(shared, /\.icon-btn\.compact-btn \{[^}]*width: 30px/, 'the icon-only size comes from the shared rule');
  assert.match(shared, /\.btn-icon \{[^}]*width: 17px/, 'the glyph is sized by the shared button icon');
  const view = await readFile(new URL('../src/js/analytics.js', import.meta.url), 'utf8');
  assert.match(view, /const CLEAN_CONFIRM = '[^']*集群内所有节点[^']*无法撤销[^']*';/);
  assert.match(view, /if \(cleanBtn\.disabled \|\| !confirm\(CLEAN_CONFIRM\)\) return;/, 'the dialog is the only confirmation');
  assert.match(view, /await deps\.postJson\('\/api\/history\/clean', \{\}\)/);
  assert.match(view, /await refresh\(\{ force: true \}\)/);
  assert.match(view, /cleanBtn\.disabled = true;/);
  assert.match(view, /cleanBtn\.setAttribute\('aria-busy', 'true'\)/, 'the busy state is announced');
  assert.match(view, /cleanBtn\.removeAttribute\('aria-busy'\)/);
  assert.match(view, /cleanBtn\.disabled = false;/, 'the button is usable again after a failure too');
  assert.doesNotMatch(view, /cleanBtn\.textContent/, 'rewriting the button would drop the trash icon');
  assert.doesNotMatch(view, /analytics-clean-label/, 'there is no label span left to update');
  assert.match(view, /const report = cleanNotice\(reply\?\.data\);/);
  assert.match(view, /showNotice\(report\.text, report\.tone\)/);
  assert.match(view, /showNotice\(`清理失败：\$\{error\?\.message \|\| error\}`, 'danger'\)/);
  // The chunk gets its own modules through deps, so main.js must hand postJson over.
  const main = await readFile(new URL('../src/js/main.js', import.meta.url), 'utf8');
  assert.match(main, /import \{[^}]*postJson[^}]*\} from '\.\/api\.js';/);
  assert.match(main, /deps: \{[^}]*postJson[^}]*\}/, 'postJson reaches the chunk deps');
});

test('W18 mock: POST /api/history/clean reports every node that cleared', () => {
  const ok = data => ({ success: true, data });
  const [status, body] = historyRoute('/api/history/clean', new URLSearchParams(), 'populated', ok, NOW);
  assert.equal(status, 200);
  assert.ok(body.data.rows > 0, 'a populated archive reports rows');
  assert.deepEqual(body.data.nodes.map(n => n.node_id), ['local', 'tokyo-1'], 'each cleared node is named');
  assert.equal(body.data.failed.length, 0);
  assert.equal(body.data.clamped_to_days, undefined, 'maintenance is not range-decorated');
  const [, partial] = historyRoute('/api/history/clean', new URLSearchParams(), 'partial', ok, NOW);
  assert.equal(partial.data.failed[0].node_id, 'sg-3', 'a node that kept its rows is named');
  const [, empty] = historyRoute('/api/history/clean', new URLSearchParams(), 'empty', ok, NOW);
  assert.equal(empty.data.rows, 0, 'clearing an empty archive is a no-op, not an error');
});

test('W19: cleanNotice names the nodes that kept their rows', () => {
  const all = cleanNotice({ rows: 1280, nodes: [{ node_id: 'local', rows: 1000 }, { node_id: 'tokyo-1', rows: 280 }], failed: [] });
  assert.equal(all.tone, '');
  assert.match(all.text, /已清理 1280 行历史（2 台节点）/);
  assert.match(all.text, /从此刻起一起重新记录/);
  const partial = cleanNotice({ rows: 1000, nodes: [{ node_id: 'local', rows: 1000 }], failed: [{ node_id: 'sg-3', reason: '未响应' }] });
  assert.equal(partial.tone, 'danger');
  assert.match(partial.text, /sg-3 未响应/);
  assert.match(partial.text, /仍保留旧记录/);
  // A node that never answered has no reason of its own: still named, never hidden.
  assert.match(cleanNotice({ rows: 0, nodes: [], failed: [{ node_id: 'sg-3' }] }).text, /sg-3 未清理/);
  // An older backend answers only `rows`: the report still reads correctly.
  const legacy = cleanNotice({ rows: 12 });
  assert.equal(legacy.tone, '');
  assert.match(legacy.text, /1 台节点/);
  assert.equal(cleanNotice(null).tone, '');
});

test('the 时长与排行 fixture summary reconciles 频道/分区 shares with live_secs', () => {
  const q = new URLSearchParams({ from: String(NOW - 7 * DAY), to: String(NOW), bucket: '6h' });
  const [status, reply] = historyRoute('/api/history/summary', q, 'populated', data => ({ success: true, data }), NOW);
  assert.equal(status, 200);
  const { kpis, channel_shares: channels, area_shares: areas } = reply.data;
  assert.ok(channels.length > 0 && areas.length > 0, 'a populated week ranks both 频道 and 分区');
  const seconds = rows => rows.reduce((n, r) => n + r.seconds, 0);
  assert.equal(seconds(channels), kpis.live_secs, 'Σ 频道 seconds == live_secs');
  assert.equal(seconds(areas), kpis.live_secs, 'Σ 分区 seconds == live_secs');
  // The wire shapes mirror src/history/query.rs relay_shares().
  for (const row of channels) assert.ok(row.key.startsWith(`${row.platform}:`), `${row.key} is platform-prefixed`);
  for (const row of areas) assert.ok(!('platform' in row), 'area rows carry no platform');
  assert.deepEqual(areas.map(r => r.label), ['吃鸡行动', '英雄联盟', '守望先锋'], 'labels resolve through areas.json');
  // serde skips empty vectors: an empty archive has no share keys at all.
  const [, empty] = historyRoute('/api/history/summary', new URLSearchParams(), 'empty', data => ({ success: true, data }), NOW);
  assert.ok(!('channel_shares' in empty.data) && !('area_shares' in empty.data));
});

test('every fixture session row carries area_v2 / area_name', () => {
  const q = new URLSearchParams({ from: String(NOW - 7 * DAY), to: String(NOW), limit: '500' });
  const [status, reply] = historyRoute('/api/history/sessions', q, 'populated', data => ({ success: true, data }), NOW);
  assert.equal(status, 200);
  assert.ok(reply.data.items.length > 0);
  for (const s of reply.data.items) {
    assert.equal(typeof s.area_v2, 'number', `${s.channel_name} has a numeric 分区 id`);
    assert.equal(typeof s.area_name, 'string', `${s.channel_name} has a resolved 分区 name`);
  }
});

test('③ 时长与排行: the ring is the default share view, the button flips both maps', async () => {
  const view = await readFile(new URL('../src/js/analytics.js', import.meta.url), 'utf8');
  const css = await readFile(new URL('../src/styles.css', import.meta.url), 'utf8');
  const format = await readFile(new URL('../src/js/analytics-format.js', import.meta.url), 'utf8');

  // Ring by default, treemap one click away; the icon shows the target view.
  assert.match(view, /let shareView = 'ring';/);
  assert.match(view, /shareView === 'treemap' \? shareTreemap\(rows\) : shareRing\(rows\)/);
  assert.match(view, /button\.setAttribute\('aria-pressed', String\(map\)\)/);
  assert.match(view, /'切换为环形图'/, 'the pressed (treemap) state offers the ring');
  assert.match(view, /'切换为矩形树图'/, 'the ring state offers the treemap');
  assert.match(view, /function shareViewIcon\(target\)/);
  assert.match(view, /if \(lastShareRange\) renderDurationRank\(lastShareRange\)/, 'the toggle repaints in place');

  // Rings are drawn in pathLength units, chained end to end by the helper.
  assert.match(format, /export function ringSlices\(rows\) \{/);
  assert.match(view, /const slices = ringSlices\(rows\);/);
  assert.match(view, /pathLength: 100,/);
  assert.match(view, /'stroke-dasharray': slice\.dash/);
  assert.match(view, /'stroke-dashoffset': slice\.offset/);
  // The svg is decorative; every number lives in the legend instead.
  assert.match(view, /const plot = svg\('svg', \{ viewBox: `0 0 \$\{RING_VIEW\} \$\{RING_VIEW\}`, 'aria-hidden': 'true'/);
  assert.match(view, /el\('small', 'analytics-share-amount', `\$\{formatHours\(slice\.seconds\)\} 小时`\)/);
  assert.match(view, /el\('span', 'analytics-share-pct', formatPercent\(slice\.share\)\)/);
  assert.match(view, /analytics-share-track/);
  // Hover / focus / click all drive the same highlight, and the button says so.
  assert.match(view, /button\.addEventListener\('mouseenter'/);
  assert.match(view, /button\.addEventListener\('focus'/);
  assert.match(view, /button\.addEventListener\('click', \(\) => \{ state\.pinned = !state\.pinned; sync\(\); \}\)/);
  assert.match(view, /node\.dataset\.active = ''/);

  // One ramp per map still comes from the section, both views included.
  assert.match(view, /section\.dataset\.tone = tone;/);
  assert.doesNotMatch(view, /analytics-treemap\[data-tone/, 'the tone lives on the section now');
  assert.match(css, /\.analytics \.analytics-share\[data-tone="teal"\] \{ --tone: var\(--teal\); \}/);
  assert.match(css, /\.analytics-share-arc\[data-active\] \{ stroke-width: 6; \}/);
  assert.match(css, /\.analytics-share-view\[aria-pressed="true"\] \{ color: var\(--brand\); border-color: var\(--brand\); \}/);
  assert.match(css, /\.analytics-share-key-btn:focus-visible \{ outline: 2px solid var\(--brand\)/);
  // Both columns share one geometry (R7): the ring strip has a fixed height and
  // the legend rows one fixed height, so the pies' centres and every row line up
  // even when the two lists hold a different number of rows.
  // The share ring keeps its own namespace: `.analytics-ring` is the
  // reliability donut svg and must never be restyled or reused.
  assert.match(view, /el\('div', 'analytics-share-ring'\)/);
  assert.match(css, /\.analytics \.analytics-share-ring \{\n  display: flex;\n  flex-wrap: wrap;/);
  assert.match(css, /\.analytics \.analytics-share-ring \{[^}]*height: var\(--share-ring-size/);
  assert.match(css, /\.analytics \.analytics-share-legend \{[^}]*grid-auto-rows: var\(--share-row-h/);
});

test('统计 KPI row: 弹幕 and 新增粉丝 replace 平均恢复 and 开播场次', async () => {
  const view = await readFile(new URL('../src/js/analytics.js', import.meta.url), 'utf8');
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');

  // The two tiles the operator asked for take the freed slots, with a
  // previous-period delta like every other count tile.
  assert.match(view, /\{ key: 'danmu', name: '弹幕', unit: '条', fmt: formatCount, delta: \(a, b\) => a - b, dUnit: '' \},/);
  assert.match(view, /\{ key: 'add_fans', name: '新增粉丝', unit: '人', fmt: formatCount, delta: \(a, b\) => a - b, dUnit: '' \},/);
  assert.doesNotMatch(view, /name: '平均恢复'/, 'the recovery average is no longer a KPI tile');
  assert.doesNotMatch(view, /name: '开播场次'/, 'the session count is no longer a KPI tile');
  // Both metrics survive where they still carry meaning: 平均恢复 in the
  // 可靠性 text line, 开播场次 in the 时长与排行 sub line.
  assert.match(view, /\['平均恢复', k\.recover_secs_avg == null \? DASH/);
  assert.match(view, /sub\.push\(`\$\{formatCount\(kpis\.sessions\)\} 场`\)/, '开播场次 is still reported by the 时长与排行 sub line');

  // One name for new followers everywhere it is read.
  assert.match(view, /activitySection\('新增粉丝排行', summary\.rankings\.add_fans, '人', labels, 'teal'\)/);
  // 转播时长 joins them as the headline leaderboard, in hours and all exact (m02939).
  assert.match(view, /activitySection\('转播时长排行', summary\.rankings\.duration, '小时', labels, 'ok', \{ fmt: formatHours \}\)/);
  assert.doesNotMatch(view, /涨粉/, 'the old 涨粉 wording is gone from the view');
  assert.doesNotMatch(html, /涨粉/);
});

test('排行面板: 前三名领奖台 + 渐变热度条，不足三项时只出清单', async () => {
  const view = await readFile(new URL('../src/js/analytics.js', import.meta.url), 'utf8');
  const css = await readFile(new URL('../src/styles.css', import.meta.url), 'utf8');
  const responsive = await readFile(new URL('../src/responsive.css', import.meta.url), 'utf8');

  // Bounds (R4): a full podium plus two rows; the podium needs three entries
  // and an avatar source, so area columns and short columns stay plain lists.
  assert.match(view, /const PODIUM_MAX = 3;/);
  assert.match(view, /const RANK_MAX = 5;/);
  assert.match(view, /const tiered = rows\.length >= PODIUM_MAX;/, 'a half-filled podium must not render');
  assert.match(view, /const listed = podium \? rows\.slice\(PODIUM_MAX\) : rows;/);
  assert.match(view, /const first = podium \? PODIUM_MAX \+ 1 : 1;/);
  assert.match(view, /list\.setAttribute\('start', String\(first\)\)/);
  assert.match(view, /ranks\?\.channels/, 'channel ranks consume the full-range response');
  assert.match(view, /ranks\?\.areas/, 'area ranks consume the full-range response');
  assert.match(view, /rankBoard\('按频道', channelRank, key => labels\.get\(key\) \|\| key, unit, tone, \{ photos: true, fmt \}\)/);
  assert.match(view, /rankBoard\('按分区', areaRank, areaLabelOf, unit, tone, \{ photos: false, fmt, max: Math\.min\(RANK_MAX, channelRows\.length\), tipOf: areaTipOf \}\)/);
  // 排行 ignores platforms: one channel is one competitor, shown without YT/TW (m02676).
  assert.match(view, /put\(channelRankKey\(s\), s\.channel_name \|\| s\.channel_id\);/);
  assert.match(view, /put\(row\.label, row\.label\);/);
  assert.doesNotMatch(view, /rankColumn\(/, 'the old dot-on-track column is gone');
  assert.doesNotMatch(view, /analytics-rank-dot/, 'the dot marker is replaced by the heatbar');

  // Podium markup, avatar, crown/medal and tier colours (R1/R7).
  assert.match(view, /const board = el\('ol', 'analytics-podium'\);/);
  assert.match(view, /slot\.dataset\.tier = String\(i \+ 1\);/);
  // Compact stack (m02849): avatar+mark, name, number, share — no pedestal.
  assert.match(view, /const body = el\('span', 'analytics-podium-body'\);/);
  assert.match(view, /el\('b', 'analytics-podium-value', text\.amount\)/);
  assert.match(view, /el\('small', 'analytics-podium-share', text\.pct\)/);
  assert.match(view, /slot\.append\(head, body\);/);
  assert.doesNotMatch(view, /analytics-podium-block/, 'no filled square pad: the avatar and the mark carry the tier');
  assert.match(view, /function rankAvatar\(name, key\) \{/);
  assert.match(view, /const url = channelAvatar\(key, channelPhotos, channelIds\);/, 'live photo, then Holodex image, then monogram');
  assert.match(view, /img\.addEventListener\('error', \(\) => \{ img\.replaceWith\(face\); \}\);/, 'a failing photo swaps itself for the letter mark');
  assert.match(view, /wrap\.dataset\.photo = '';/);
  assert.match(view, /el\('span', 'analytics-rank-face', letterMark\(name\)\)/);
  assert.match(view, /function podiumMark\(tier\) \{/);
  assert.match(view, /if \(tier !== 1\) return podiumMedal\(tier\);/, 'only the winner keeps the crest: #2/#3 get the supplied medals');
  // #1 (R4a): the shield/plate/numeral crest stays, now with the crown on top
  // and the same ribbon the #2/#3 medals wear, on one shared 40×44 canvas.
  assert.match(view, /function podiumMark\(tier\) \{[\s\S]*?viewBox: '0 0 40 44'/, 'the crest rides the supplied 40×44 medal canvas');
  assert.match(view, /d: 'm11 27-3 14 7-3 4 5 3-14m-1 0 4 14 4-5 7 3-5-14',\n      fill: '#e9b648',\n      stroke: '#a66b13',\n      'stroke-width': '\.7',\n      'stroke-linejoin': 'round',/, 'the winner wears the same ribbon path in its own gold, never the silver one');
  assert.match(view, /class: 'leaderboard-podium-icon',\n    width: '34',\n    height: '38',/, 'the crest shares the medal footprint: one silhouette for all three');
  assert.match(view, /'aria-label': '冠军 · 1'/);
  assert.match(view, /class: 'analytics-mark-shield'/);
  assert.match(view, /class: 'analytics-mark-plate'/);
  assert.match(view, /const numeral = svg\('g', \{\n    fill: 'none',\n    stroke: '#a66b13',/, 'the winner numeral is stroked in the crest’s own brown gold');
  assert.match(view, /numeral\.append\(svg\('path', \{ d: 'm17 18\.5 3-3v12m-3 0h6' \}\)\);/, 'the numeral ink is centred on the crest, not dropped to a baseline');
  assert.doesNotMatch(view, /analytics-mark-number/, 'the winner numeral is drawn like #2/#3, never typeset');
  assert.match(view, /d: 'm12 10-2-7 6 3 4-5 4 5 6-3-2 7Z'/, 'the crown is the supplied path, verbatim');
  assert.match(view, /fill: '#e9b648',\n      stroke: '#a66b13',\n      'stroke-width': '0\.8',\n      'stroke-linejoin': 'round',/, 'the crown keeps its supplied ink');
  assert.match(view, /mark\.append\(\n    crest,\n    numeral,/, 'the numeral rides the crest and the crown still paints last');
  assert.doesNotMatch(view, /analytics-mark-wing/, 'the old wings are gone');
  assert.doesNotMatch(view, /analytics-mark-crown/, 'the old crown is replaced by the supplied path');
  // #2/#3 (R4a): the supplied 34×38 medals, ribbon and numeral included.
  assert.match(view, /class: 'leaderboard-podium-icon'/);
  assert.match(view, /width: '34',\n    height: '38',\n    viewBox: '0 0 40 44',/, 'the mark keeps the supplied 34×38 box, so the viewBox is never squashed');
  assert.match(view, /role: 'img',\n    'aria-label': bronze \? '季军 · 3' : '亚军 · 2',/, 'role and the supplied aria labels are kept');
  // The auto id the markup was authored with would collide across three boards.
  assert.match(view, /const id = `analytics-medal-\$\{tier\}-\$\{\+\+medalSeq\}`;/, 'gradient ids are unique per instance');
  assert.match(view, /d: 'm11 27-3 14 7-3 4 5 3-14m-1 0 4 14 4-5 7 3-5-14'/);
  assert.match(view, /svg\('circle', \{ cx: '20', cy: '20', r: '14', fill: `url\(#\$\{id\}\)`/, 'silver is the coin');
  assert.match(view, /d: 'm20 5 6 3 6 2 2 6 1 6-4 5-4 5-7 2-7-2-4-5-4-5 1-6 2-6 6-2Z'/, 'bronze is the shaped body');
  assert.match(view, /svg\('circle', \{ cx: '20', cy: '20', r: '10\.5', fill: 'none', stroke: '#fff', 'stroke-opacity': '\.6' \}\)/, 'both medals keep the inner ring');
  assert.match(view, /'M16 15\.5c4-3 8-1 8 2 0 2-2 3-4 3 2 0 4 1 4 3 0 3-4 5-8 2'/, 'the bronze numeral keeps its shape');
  assert.match(view, /'M16 17a4 4 0 0 1 8 0c0 3-8 5-8 9h8'/, 'the silver numeral keeps its shape');
  assert.match(view, /const mark = el\('span', 'analytics-podium-mark'\);/);
  // Visual order is 2-1-3 with the winner in the middle; the DOM stays 1-2-3.
  assert.match(css, /\.analytics \.analytics-rank-col\[data-tone="ok"\] \{ --tone: var\(--ok\); \}/, '转播时长 ranked in the ok tone');
  assert.match(css, /\.analytics \.analytics-podium-slot\[data-tier="1"\] \{ --tier: var\(--medal-1\); order: 2; \}/);
  assert.match(css, /\.analytics \.analytics-podium-slot\[data-tier="2"\] \{ --tier: var\(--medal-2\); order: 1; \}/);
  assert.match(css, /\.analytics \.analytics-podium-slot\[data-tier="3"\] \{ --tier: var\(--medal-3\); order: 3; \}/);
  // Rank metals are tokens, so both themes get their own alloy.
  assert.match(css, /\.analytics \{\n  --medal-1: #f2c14e;\n  --medal-2: #cbd5e6;\n  --medal-3: #e0a273;\n\}/);
  assert.match(css, /html\.light-theme \.analytics \{\n  --medal-1: #a9760c;\n  --medal-2: #6d7a8d;\n  --medal-3: #9a5a2b;\n\}/);
  assert.match(css, /\.analytics \.analytics-podium-slot\[data-tier="1"\] \.analytics-rank-avatar \{ width: 54px; height: 54px; \}/, 'the winner stands taller');
  assert.match(responsive, /\.analytics \.analytics-podium-slot \{\n    \/\* Stacked rows read top-down[\s\S]*?order: 0;/);
  assert.doesNotMatch(view, /analytics-podium-rank/, 'the ordinal line is gone: the mark carries the rank');
  // Both ranking columns span the same vertical box (m02784).
  assert.match(css, /\.analytics \.analytics-rank-grid \{[\s\S]*?align-items: stretch;/);
  assert.match(css, /\.analytics \.analytics-rank-col \{ --tone: var\(--brand\); display: flex; flex-direction: column;/);
  assert.match(css, /\.analytics \.analytics-rank-list \{[\s\S]*?flex: 1 1 auto;[\s\S]*?align-content: space-between;/);
  assert.match(css, /\.analytics \.analytics-podium-body \{[\s\S]*?align-items: center;/);
  assert.match(css, /\.analytics \.analytics-podium-value \{[\s\S]*?font-size: var\(--fs-lg\)/);
  assert.doesNotMatch(css, /analytics-podium-share \{[\s\S]{0,240}?repeating-linear-gradient\(/, 'the figure stays clean: no hatch over a number');
  assert.match(css, /\.analytics \.analytics-podium-mark \{\n  position: absolute;[\s\S]*?top: -23px;\n  right: -9px;\n  width: 34px;\n  height: 38px;/, 'one 34×38 mark box for all three tiers, so none is clipped');
  assert.doesNotMatch(css, /analytics-podium-slot\[data-tier="1"\] \.analytics-podium-mark/, 'no per-tier mark size: the crest shares the medal footprint');
  assert.match(css, /\.analytics \.analytics-mark-shield \{[\s\S]*?fill: var\(--tier, var\(--brand\)\);/);
  assert.doesNotMatch(css, /analytics-mark-number/, 'the typeset-numeral rule left with the <text> it styled');
  assert.match(responsive, /\.analytics \.analytics-podium-mark \{ top: -14px; right: -7px; \}/, 'the medal is not shrunk at ≤560: only the offsets move');
  assert.match(css, /\.analytics \.analytics-rank-face \{[\s\S]*?color-mix\(in srgb, var\(--tier, var\(--tone, var\(--brand\)\)\) 30%/);

  // The podium is channel-only (R8/R9): area rows carry the tier on the badge —
  // and only from a real top three on (m03033).
  assert.match(view, /const tiered = rows\.length >= PODIUM_MAX;/);
  assert.match(view, /const podium = photos === true && tiered;/);
  assert.match(view, /const ctx = \{ labelOf, share, unit, total, podium, photos, fmt, tiered, tipOf \};/);
  assert.match(view, /if \(!ctx\.podium && ctx\.tiered && i < PODIUM_MAX\) item\.dataset\.tier = String\(i \+ 1\);/);
  // A column with no rows is dropped and the survivor spans the width (m03037).
  assert.match(view, /const channelRows = rankRows\(channelRank, RANK_MAX\);/);
  assert.match(view, /const areaRows = rankRows\(areaRank, RANK_MAX\);/);
  assert.match(view, /if \(!channelRows\.length && !areaRows\.length\) \{/);
  assert.match(view, /grid\.dataset\.single = '';/);
  assert.match(view, /rankBoard\('按频道', channelRank, key => labels\.get\(key\) \|\| key, unit, tone, \{ photos: true, fmt, single: true \}\)/);
  assert.match(view, /rankBoard\('按分区', areaRank, areaLabelOf, unit, tone, \{ photos: false, fmt, single: true, tipOf: areaTipOf \}\)/);
  assert.match(view, /max: Math\.min\(RANK_MAX, channelRows\.length\)/, 'the 分区 list is capped by the channel layout');
  assert.match(view, /function rankBoard\(title, rank, labelOf, unit, tone, \{ photos = false, fmt = null, max = RANK_MAX, single = false, tipOf = null \} = \{\}\) \{/);
  assert.match(view, /const rows = rankRows\(rank, max\);/);
  assert.match(view, /if \(single\) column\.dataset\.single = '';/);
  assert.match(css, /\.analytics \.analytics-rank-grid\[data-single\] \{ grid-template-columns: minmax\(0, 1fr\); \}/);
  assert.match(css, /\.analytics \.analytics-rank-col\[data-single\] \.analytics-podium \{[\s\S]*?width: 100%;[\s\S]*?max-width: 460px;[\s\S]*?margin-inline: auto;/);
  assert.match(css, /\.analytics \.analytics-rank-item\[data-tier="1"\] \.analytics-rank-idx \{ background: var\(--medal-1\); \}/);
  assert.match(css, /\.analytics \.analytics-rank-item\[data-tier="2"\] \.analytics-rank-idx \{ background: var\(--medal-2\); \}/);
  assert.match(css, /\.analytics \.analytics-rank-item\[data-tier="3"\] \.analytics-rank-idx \{ background: var\(--medal-3\); \}/);

  // List rows repeat the avatar; area rows (no avatar source) never do (R7/R8).
  assert.match(view, /if \(ctx\.photos\) \{\n    item\.dataset\.avatar = '';/);
  assert.match(css, /\.analytics \.analytics-rank-item\[data-avatar\] \{[\s\S]*?'avatar idx name value'/);
  assert.match(css, /\.analytics \.analytics-rank-item \.analytics-rank-avatar \{[\s\S]*?width: 22px;/);

  // Heatbar: gradient fill on the share scale, hatched when apportioned (R2).
  assert.match(view, /const bar = el\('span', 'analytics-rank-bar'\);/);
  assert.match(view, /bar\.setAttribute\('aria-hidden', 'true'\)/);
  assert.match(view, /fill\.style\.setProperty\('--t', String\(ctx\.max > 0 \? row\.value \/ ctx\.max : 0\)\)/);
  assert.match(css, /\.analytics \.analytics-rank-fill \{[\s\S]*?width: calc\(var\(--t, 0\) \* 100%\)/);
  assert.match(css, /\.analytics \.analytics-rank-fill \{[\s\S]*?linear-gradient\(/);
  assert.doesNotMatch(css, /analytics-rank-bar::after/, 'the 50% threshold tick is deleted: a bar only encodes its own value');
  assert.doesNotMatch(css, /data-estimated/, 'no hatched fill: an apportioned row keeps the same gradient');
  const rankRules = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)].filter(match => /analytics-(?:rank|podium)/.test(match[1])).map(match => match[2]).join('\n');
  assert.doesNotMatch(rankRules, /repeating-linear-gradient/, 'no hatch texture remains on the rank bars');
  // Equal bar lengths (R4b): one fixed figure column, right-aligned figures, so
  // a longer percentage can never shorten its bar.
  assert.match(css, /\.analytics \.analytics-rank-item \{[\s\S]*?--rank-figure: 5\.5rem;\n  grid-template-columns: auto minmax\(0, 1fr\) var\(--rank-figure\);/);
  assert.match(css, /\.analytics \.analytics-rank-item\[data-avatar\] \{[\s\S]*?grid-template-columns: auto auto minmax\(0, 1fr\) var\(--rank-figure\);/);
  assert.match(css, /\.analytics \.analytics-rank-value \{[\s\S]*?text-align: end;[\s\S]*?font-variant-numeric: tabular-nums;[\s\S]*?white-space: nowrap;/);
  assert.match(css, /\.analytics \.analytics-rank-share \{[\s\S]*?text-align: end;[\s\S]*?font-variant-numeric: tabular-nums;/);
  assert.match(view, /if \(row\.estimated\) item\.dataset\.estimated = '';/, 'the attribute stays: title and aria still carry the fact');
  assert.match(view, /if \(row\.estimated\) slot\.dataset\.estimated = '';/, 'apportioned podium shares keep the attribute too');

  // Metric copy (R3/R4b): percentage and raw value share one source.
  assert.match(view, /const shareText = formatPercent\(share\(row\)\);/);
  assert.match(view, /const pct = shareText;/, 'no ≈ prefix: the share is exact text, the caveat moves to title/aria');
  assert.doesNotMatch(view, /row\.estimated \? '≈' : ''/, 'the ≈ glyph is gone from the figure');
  assert.match(view, /const show = fmt \|\| \(v => formatCount\(Math\.round\(v\)\)\);/);
  assert.match(view, /const value = show\(row\.value\);/);
  assert.match(view, /const amount = value;/, 'the visible figure drops the 量词 (m02850)');
  assert.doesNotMatch(view, /`\$\{value\} \$\{unit\}`/, 'no 人/条 suffix on a rendered number');
  assert.match(view, /const ratio = `\$\{value\} \/ \$\{show\(total\)\} \$\{unit\}`;/);
  assert.match(view, /const aria = `第 \$\{i \+ 1\} 名 \$\{name\}，\$\{value\} \$\{unit\}，占 \$\{shareText\}\$\{apportioned \? `，\$\{apportioned\}` : ''\}`;/, 'the aria label keeps the unit and carries the apportioned caveat');
  assert.match(view, /const apportioned = row\.estimated \? '按转播时长分摊' : '';/, 'one source for the caveat');
  assert.match(view, /const tip = \[tipOf \? tipOf\(row\.key\) : '', apportioned\]\.filter\(Boolean\)\.join\(' · '\);/, 'the title carries the caveat');
  assert.match(view, /el\('span', 'analytics-rank-share', text\.pct\)/);
  assert.match(view, /const total = rankTotal\(rank\);/);

  // Semantics and narrow layout (R5/R6).
  assert.match(view, /head\.append\(el\('h3', 'analytics-share-title', title\)\);/);
  assert.doesNotMatch(view, /analytics-note|占比为该列合计/, 'the explanatory note line is deleted');
  assert.match(view, /board\.setAttribute\('role', 'list'\)/);
  assert.match(view, /list\.setAttribute\('role', 'list'\)/);
  assert.match(responsive, /\.analytics \.analytics-podium \{[\s\S]*?grid-template-columns: minmax\(0, 1fr\)/);
  assert.match(responsive, /\.analytics \.analytics-podium-slot \{\n    \/\*[^\n]*\*\/\n    order: 0;\n    flex-direction: row;/, 'narrow keeps the avatar beside the block');
  assert.match(responsive, /\.analytics \.analytics-rank-avatar \{ width: 44px; height: 44px; \}/);
});

test('排行面板: 头像来自直播列表，离线频道回退 Holodex 图，最后才是字母标', async () => {
  const view = await readFile(new URL('../src/js/analytics.js', import.meta.url), 'utf8');
  const format = await readFile(new URL('../src/js/analytics-format.js', import.meta.url), 'utf8');

  // The index and its lookup are pure (see analytics-format.test.mjs).
  assert.match(format, /export function photoIndex\(rows\) \{/);
  assert.match(format, /export function photoFor\(index, key\) \{/);
  assert.match(format, /export function letterMark\(name\) \{/);
  // The list only covers live/upcoming broadcasts, so a channel that is offline
  // now still gets Holodex's generated image — the same one 直播与预告 uses.
  assert.match(format, /export function holodexChannelPhoto\(channelId\) \{/);
  assert.match(format, /export function isHolodexChannelId\(channelId\) \{/);
  assert.match(format, /export function channelIdIndex\(sessions, configIds = null\) \{/);
  assert.match(format, /export function channelAvatar\(key, photos, ids\) \{/);
  // The configured list knows every channel's YouTube id, so a channel that is
  // offline — or ran on Twitch/Niconico — still gets its Holodex avatar.
  assert.match(format, /export function youtubeChannelIds\(channels\) \{/);
  assert.match(view, /let channelPhotos = new Map\(\);/);
  assert.match(view, /let channelConfigIds = new Map\(\);/);
  assert.match(view, /let channelIds = new Map\(\);/);
  assert.match(view, /let photoVersion = 0;/);
  assert.match(view, /channelConfigIds = youtubeChannelIds\(reply\?\.channels\);/);
  assert.match(view, /deps\.getJson\('\/api\/channels', \{ signal \}\)/, 'the configured ids load alongside the photos');
  assert.match(view, /channelIds = channelIdIndex\(sessions, channelConfigIds\);/, 'the history rows and the config share one index');

  // One cached request per mount, not one per history round (m02784 follow-up).
  assert.match(view, /function loadChannelPhotos\(\) \{/);
  assert.match(view, /deps\.getJson\('\/api\/holodex\/streams', \{ signal \}\)/);
  assert.match(view, /channelPhotos = photoIndex\(reply\?\.data\);/);
  assert.match(view, /photoVersion\+\+;/);
  assert.match(view, /\}, \(\) => \{\}\);/, 'photos are decoration: a failed fetch is swallowed');
  assert.match(view, /function selectAnalyticsSection\(/, 'relay lifecycle owns the photo-loading entry point');
  assert.match(view, /photoController\?\.abort\(\);/);
  // …and it may only repaint over a payload of this range (R11).
  assert.match(view, /if \(range && \(view\.summaryKey === rangeKey\(range\) \|\| view\.sessionsKey === rangeKey\(range\)\)\) renderDurationRank\(range\);/);
  assert.match(view, /paintChanged\('duration-rank', key, \[summary, broadcasts, shareView, photoVersion\]\)/);
});

// 10-23-analytics-compact-stable (R1/R2/R3-R5). The behaviour lives in the
// pure helpers (see analytics-format.test.mjs); these check the wiring.

test('① 转播状态: hit cells are buttons in a labelled tab stop, inert cells stay spans', async () => {
  const view = await readFile(new URL('../src/js/analytics.js', import.meta.url), 'utf8');
  const css = await readFile(new URL('../src/shared.css', import.meta.url), 'utf8');
  const stripModule = await readFile(new URL('../src/js/analytics-strip.js', import.meta.url), 'utf8');
  const styles = await readFile(new URL('../src/styles.css', import.meta.url), 'utf8');
  const responsive = await readFile(new URL('../src/responsive.css', import.meta.url), 'utf8');

  // Only a run overlapping a 场次 becomes a control; Enter/Space come from the tag.
  assert.match(view, /const seg = el\(hit \? 'button' : 'span', hit \? 'analytics-strip-seg analytics-strip-seg--hit' : 'analytics-strip-seg'\);/);
  assert.match(view, /seg\.dataset\.state = run\.state;/);
  assert.match(view, /seg\.style\.flexGrow = String\(run\.count\);/);
  assert.match(view, /seg\.setAttribute\('aria-label', stripCellName\(group\.name, run\.state, stripClock\(r, run\.start\)\)\);/);
  assert.match(view, /seg\.addEventListener\('click', \(\) => openSessionDetail\(hit\.id\)\);/);
  // Merged runs: both the per-channel rows and the aggregate strip.
  assert.equal((view.match(/stripRuns\(/g) || []).length, 2, 'both strips merge their cells');
  assert.match(view, /for \(const run of stripRuns\(cells\)\) \{\n      const hit = runHit\(g\.list, run, r\.to\);/);
  assert.match(view, /strip\.append\(stripSeg\(g, run, r, hit, stripStateLabel\(run\.state\)\)\);/);

  // R2: the default row is one aggregate strip plus the channel count, built
  // from the same cells so an aggregate run can open the same 场次.
  assert.match(view, /const cells = aggregateCells\(rows, STRIP_CELLS\);/);
  assert.match(view, /const quiet = rows\.filter\(row => !row\.cells\.some\(cell => cell\.state === 'live'\)\)\.length;/);
  assert.match(view, /const summary = summaryText\(rows\.length, quiet\);/);
  // The count sits in the name column and the strip in the same grid slot as the
  // channel strips, so the aggregate blocks line up with the rows below (m01724).
  assert.match(view, /summaryRow\.append\(el\('span', 'analytics-strip-count', summary\.text\), aggregate\);/);
  assert.match(styles, /\.analytics \.analytics-strip-panel \{\n  --strip-columns: minmax\(0, 12rem\) minmax\(0, 1fr\) 6\.5rem;\n  --strip-gap: var\(--sp-3\);\n\}/, '两条共用一套列宽和一个间距');
  // The summary strip, the channel rows and the legend all read that one gap;
  // no seam may fall back to the figure's tighter default.
  assert.match(styles, /\.analytics \.analytics-strip-panel \.analytics-chart \{ gap: var\(--strip-gap\); \}/, '汇总条与分条同距');
  assert.match(styles, /\.analytics \.analytics-strips \{ display: grid; gap: var\(--strip-gap\); list-style: none; \}/, '分条之间同距');
  assert.match(styles, /\.analytics \.analytics-strip-detail \{ display: grid; gap: var\(--strip-gap\); \}/, '图例与分条同距');
  assert.match(styles, /\.analytics \.analytics-strip-row \{[\s\S]*?grid-template-columns: var\(--strip-columns\);/, '频道条用这套列宽');
  assert.match(styles, /\.analytics \.analytics-strip-summary \{[\s\S]*?grid-template-columns: var\(--strip-columns\);/, '汇总条用同一套列宽');
  assert.match(styles, /\.analytics \.analytics-strip--summary \{ min-width: 0; height: 18px; \}/, '汇总条只留自己的高度');
  assert.match(responsive, /\.analytics \.analytics-strip-panel \{ --strip-columns: minmax\(0, 1fr\) auto; \}/, '窄屏两列时两条也一起换');
  // The detail list scrolls, so its box is narrower than the summary row by the
  // scrollbar; the row reads that width back instead of guessing a gutter.
  assert.match(view, /function syncStripGutter\(\) \{/);
  assert.match(view, /summaryRow\.style\.paddingInlineEnd = `\$\{Math\.max\(0, scroll\.offsetWidth - scroll\.clientWidth\)\}px`;/);
  assert.match(view, /setBody\('strip', fig\);\n  syncStripGutter\(\);/, '一次绘制之后就要对齐格宽');
  assert.match(view, /aggregate\.setAttribute\('aria-label', summary\.label\);/);
  assert.match(view, /for \(const run of stripRuns\(cells\)\) \{\n    const hit = aggregateHit\(rows, run, r\.to\);/);
  assert.match(view, /aggregate\.append\(stripSeg\(hit\?\.group, run, r, hit\?\.session, aggregateRunNote\(rows, run\)\)\);/);

  // The per-channel rows live in the detail container, closed by default.
  assert.match(view, /detail\.id = 'analytics-strip-detail';/);
  assert.match(view, /detail\.hidden = !view\.stripOpen;/);
  assert.match(view, /detail\.append\(scroll, legend\);/);
  assert.match(view, /stripOpen: false/);
  // 显示更多 only flips hidden/aria/label on the prebuilt list: no refetch.
  assert.match(view, /function applyStripToggle\(\) \{/);
  assert.match(view, /toggle\.hidden = !detail;/);
  assert.match(view, /toggle\.setAttribute\('aria-expanded', String\(open\)\);/);
  assert.match(view, /toggle\.textContent = toggleLabel\(open\);/);
  assert.match(view, /\$\('analytics-strip-toggle'\)\.addEventListener\('click', \(\) => \{[\s\S]{0,160}?applyStripToggle\(\);/);
  // The old copy (转播中 · 无活动) is gone: the count is the only visible text.
  assert.doesNotMatch(view, /个频道 · \$\{formatCount\(liveCount\)\} 转播中/);

  // The scroll box is the tab stop; the row keeps one text equivalent per
  // channel and must not be a role="img" holding focusable children.
  assert.match(view, /scroll\.tabIndex = 0;/);
  assert.match(view, /scroll\.setAttribute\('role', 'group'\);/);
  assert.match(view, /scroll\.setAttribute\('aria-label', stripScrollLabel\(rows\.length\)\);/);
  // One channel name is one row even when it streams to YouTube and Twitch:
  // the strip shares 排行's name-first key, not `platform:channel_id`.
  assert.match(view, /const key = channelRankKey\(s\) \|\| DASH;/, '同名频道跨平台共用一条');
  assert.match(view, /if \(!group\.platforms\.includes\(s\.platform\)\) group\.platforms\.push\(s\.platform\);/);
  assert.match(view, /g\.platforms\.sort\(\(a, b\) => platformOrder\(a\) - platformOrder\(b\)\);/, '平台顺序稳定，刷新不翻转');
  assert.match(view, /const uptime = stripUptime\(g\.list, r\.from, r\.to\);/, '双平台同时直播的时长取并集');
  assert.match(view, /g\.platforms\.forEach\(\(platform, i\) => \{/);
  assert.match(view, /strip\.setAttribute\('role', 'group'\);/);
  assert.match(view, /strip\.setAttribute\('aria-label', stripChannelSummary\(g\.name, g\.platforms\.map\(platformName\)\.join\('、'\), uptime, failures\)\);/, '读屏把两个平台都念出来');
  assert.doesNotMatch(view, /const key = `\$\{s\.platform\}:\$\{s\.channel_id\}`;/, '旧的分平台键已删除');
  assert.doesNotMatch(view, /strip\.setAttribute\('role', 'img'\)/);

  // Both rings are reachable: the scroll landmark and each hit run.
  assert.match(css, /\.analytics-strip-scroll:focus-visible \{/);
  assert.match(css, /\.analytics-strip-seg--hit:focus-visible \{/);
  assert.match(css, /\.analytics-strip-seg--hit \{ cursor: pointer; \}/, 'a hit run still reads as a control');
  // The global `button { min-height: 38px }` must not reach a run: a flex item's
  // automatic minimum would lift the whole strip, so the reset pins the run to
  // its track (R2).
  const segReset = css.slice(css.indexOf('.analytics-strip-seg {'), css.indexOf('.analytics-strip-seg--hit'));
  assert.match(segReset, /min-width: 0;/);
  assert.match(segReset, /min-height: 0;/, 'a run never inherits the action-button minimum');

  // R2: the collapsed panel is one row; the toggle owns the 44px tap target.
  assert.match(styles, /\.analytics \.analytics-strip \{ display: flex; align-items: stretch; gap: 2px; height: 22px; \}/);
  assert.match(styles, /\.analytics \.analytics-strip-seg \{ flex: 1 1 0; min-width: 2px; border-radius: 2px; background: var\(--surface-4\); \}/);
  assert.match(styles, /\.analytics \.analytics-strip-seg\[data-state="gap"\] \{/);
  assert.match(styles, /\.analytics \.analytics-legend \.analytics-strip-seg \{ flex: 0 0 10px; height: 10px; \}/);
  assert.match(styles, /\.analytics \.analytics-strip--summary \{ min-width: 0; height: 18px; \}/);
  assert.match(styles, /\.analytics \.analytics-strip-panel \.panel__body \{ padding-block: var\(--sp-3\); \}/);
  // The old per-cell class is gone from every module this panel owns.
  const legacyCell = ['analytics', 'strip', 'cell'].join('-');
  assert.doesNotMatch(view + styles + stripModule, new RegExp(legacyCell));
  assert.match(responsive, /\.analytics #analytics-strip-toggle \{ min-height: 44px; min-width: 44px; \}/);

  // Legend: four states only — idle is deliberately unnamed everywhere.
  assert.match(view, /for \(const state of \['live', 'warn', 'fail', 'gap'\]\) \{/);
  assert.match(view, /const sw = el\('span', 'analytics-strip-seg analytics-swatch'\);/);
  assert.doesNotMatch(view, /源未开播/);

  // The pure helpers keep the visible count and the a11y label apart, and merge
  // contiguous cells into runs the view can paint as one bar each.
  assert.match(stripModule, /export function stripRuns\(cells\) \{/);
  assert.match(stripModule, /export function summaryText\(total, trouble = 0\) \{/);
  assert.match(stripModule, /const text = `\$\{formatCount\(total\)\} 个频道`;/);
  assert.match(stripModule, /label: `转播状态汇总：\$\{text\}\$\{quiet\}`/);
});

test('② 图注: 推流时长 and 开播日历 are focusable figures named by a pure helper', async () => {
  const view = await readFile(new URL('../src/js/analytics.js', import.meta.url), 'utf8');
  const format = await readFile(new URL('../src/js/analytics-format.js', import.meta.url), 'utf8');

  assert.match(format, /export function hoursFigureSummary\(buckets\) \{/);
  assert.match(format, /export function calendarFigureSummary\(days, pad = 0\) \{/);
  assert.match(view, /const ariaSummary = hoursFigureSummary\(buckets\);/);
  assert.match(view, /if \(ariaSummary\) fig\.setAttribute\('aria-label', ariaSummary\);/);
  assert.match(view, /fig\.setAttribute\('aria-label', calendarFigureSummary\(days, pad\)\);/);
  // One name per figure: the tab stop carries it, the plot stays decorative.
  assert.equal((view.match(/fig\.setAttribute\('tabindex', '0'\);/g) || []).length, 2, 'both figures are tab stops');
  assert.match(view, /fig\.setAttribute\('role', 'group'\);/);
  assert.doesNotMatch(view, /bars\.setAttribute\('aria-label'/);
  assert.doesNotMatch(view, /grid\.setAttribute\('role', 'img'\)/);
});

test('④ 非破坏刷新: the pending cue replaces the stale note and adds no layout box', async () => {
  const view = await readFile(new URL('../src/js/analytics.js', import.meta.url), 'utf8');
  const shared = await readFile(new URL('../src/shared.css', import.meta.url), 'utf8');
  const css = await readFile(new URL('../src/styles.css', import.meta.url), 'utf8');

  assert.doesNotMatch(view, /analytics-stale/, 'the in-flow stale paragraph is gone');
  assert.doesNotMatch(shared, /\.analytics-stale/, 'its CSS is gone with it');
  assert.doesNotMatch(css, /\.analytics-stale/);
  assert.match(view, /function setPending\(key, tone = ''\) \{/);
  assert.match(view, /function clearPending\(key\) \{/);
  assert.match(view, /body\.dataset\.pendingTone = tone;/);
  assert.match(view, /for \(const key of roundKeys\) if \(!bodyOf\(key\)\?\.dataset\.loaded\) setPending\(key\);/);
  assert.match(css, /\.analytics \.analytics-refresh-note/, 'failed refreshes have a visible status region');

  // R1 silent loading: no badge over the content, no hatch animation, no
  // opacity change — the cached rows stay readable and in place. The only cue
  // is a 2px line on the top edge, and it animates transform/opacity only.
  assert.match(shared, /\.panel__body--pending::after \{\n  content: '';/);
  assert.match(shared, /animation: pending-line 1\.4s var\(--ease\) infinite;/);
  assert.match(shared, /@keyframes pending-line \{/);
  assert.doesNotMatch(shared, /pending-stripe/, 'the animated hatch is gone');
  assert.doesNotMatch(shared, /正在刷新…/, 'no badge covers the cached content');
  assert.doesNotMatch(shared, /\.panel__body--pending::before/, 'the silent cue is a single line, not a badge');
  assert.doesNotMatch(shared, /\.panel__body--pending \{[^}]*opacity:/, 'a refresh never dims the panel');
  // A failed refresh keeps the line but stops moving, and the level is said in
  // plain words out of flow for screen readers instead of over the table.
  assert.match(shared, /\.panel__body--pending\[data-pending-tone="error"\]::after \{/);
  assert.match(shared, /@media \(prefers-reduced-motion: reduce\) \{\n  \.panel__body--pending::after \{/);
  assert.match(view, /\[data-pending-note\]/);
  assert.match(view, /刷新失败，显示缓存数据/);
});

test('④ 非破坏刷新: an identical payload and a foreign-range payload paint nothing', async () => {
  const view = await readFile(new URL('../src/js/analytics.js', import.meta.url), 'utf8');

  // Per-panel signature of the last paint, keyed by the range it came from.
  assert.match(view, /const painted = new Map\(\);/);
  assert.match(view, /function paintChanged\(name, key, payload\) \{/);
  assert.match(view, /const signature = JSON\.stringify\(payload\) \?\? 'null';/);
  assert.match(view, /if \(last && last\.key === key && last\.signature === signature\) return false;/);
  for (const guard of [
    /paintChanged\('kpis', rangeKey\(r\), \[summary, empty\]\)/,
    /paintChanged\('strip', rangeKey\(r\), \[sessions, coverageFrom\]\)/,
    /paintChanged\('hours', rangeKey\(r\), \[summary\]\)/,
    /paintChanged\('duration-rank', key, \[summary, broadcasts, shareView, photoVersion\]\)/,
    /paintChanged\('audience', key, \[stats, view\.sessions, view\.summaryKey === key \? view\.summary : null, keep\]\)/,
    /paintChanged\('quality', rangeKey\(r\), \[stats\]\)/,
    /paintChanged\('reliability', view\.summaryKey, \[summary\]\)/,
    /paintChanged\('calendar', view\.summaryKey, \[summary, calendarSelection\]\)/,
    /paintChanged\('nodes', view\.summaryKey, \[summary\]\)/,
    /paintChanged\('events', rangeKey\(view\.range\), \[data\]\)/,
  ]) assert.match(view, guard);

  // A stats payload that lands before its sessions must not blank 观众.
  assert.match(view, /if \(view\.sessionsKey !== key\) return;/);
  assert.match(view, /view\.sessionsKey = currentKey;/);
  assert.match(view, /view\.summaryKey = currentKey;/);
  assert.match(view, /view\.statsKey = currentKey;/);
  assert.match(view, /view\.statsKey === rangeKey\(view\.range\) \? view\.stats : null/);
  // And the strip comes back where the reader left it.
  assert.match(view, /const scrollTop = previous\?\.scrollTop \?\? 0;/);
  assert.match(view, /scroll\.scrollTop = scrollTop;/);
});

test('⑤ 图表复用: a stale hit repaints the mounted chart instead of rebuilding it', async () => {
  const view = (await Promise.all(['analytics.js', 'analytics-charts.js'].map(name => readFile(new URL(`../src/js/${name}`, import.meta.url), 'utf8')))).join('\n');

  // Same panel, same span, same series/marks: only the samples move.
  assert.match(view, /function sameChartShape\(old, next\) \{/);
  assert.match(view, /if \(host\?\._spec && sameChartShape\(host\._spec, spec\)\) \{/);
  assert.match(view, /entry\.chart\.setData\(chartData\(next\)\);/);
  // The handler reads the host spec, so an in-place repaint needs no rebind…
  assert.match(view, /const spec = host\._spec;/);
  assert.match(view, /bindChartKeys\(host\);/);
  // A range or epoch switch is the one legitimate rebuild: another span fails
  // the shape check, and the epoch path drops every cached signature.
  assert.match(view, /&& old\.span === next\.span/);
  assert.match(view, /onReset: \(\) => painted\.clear\(\)/);
  assert.match(view, /onReset\(\);/);
  // …and destroyChartsIn stays a detail-dialog teardown, never a panel repaint.
  const targets = [...view.matchAll(/destroyChartsIn\(([^)]*)\);/g)].map(m => m[1]);
  assert.ok(targets.length > 0, 'the detail dialog still tears its charts down');
  for (const target of targets) {
    assert.match(target, /^(body|\$\('analytics-detail-body'\))$/, `${target} is a detail body, not a chart panel`);
  }
});

test('推流可靠性: 故障原因 folds labels and prints the share on the bar scale', async () => {
  const view = await readFile(new URL('../src/js/analytics.js', import.meta.url), 'utf8');
  const fmt = await readFile(new URL('../src/js/analytics-format.js', import.meta.url), 'utf8');

  // Labels are folded once, before the rows are built…
  assert.match(view, /const folded = reasonRows\(reasons\);/);
  assert.doesNotMatch(view, /reasonLabel\(/, 'a per-row label lookup cannot merge duplicates');
  assert.match(fmt, /export const REASON_MAX = 5;/);
  assert.match(fmt, /export function reasonRows\(reasons, max = REASON_MAX\)/);
  // …the caption now states the failure total and drops the 告警 claim…
  assert.match(view, /故障原因 · 共 \$\{formatCount\(folded\.total\)\} 次异常退出/);
  assert.doesNotMatch(view, /异常退出与告警/);
  // …the bar width is the share, so bar and text share one scale…
  assert.match(view, /fill\.style\.width = `\$\{reason\.share \* 100\}%`/);
  assert.match(view, /`\$\{formatCount\(reason\.count\)\} 次 · \$\{formatPercent\(reason\.share\)\}`/);
  // …the bar itself is decorative, the row carries an accessible name…
  assert.match(view, /track\.setAttribute\('aria-hidden', 'true'\)/);
  assert.match(view, /占异常退出的 \$\{formatPercent\(reason\.share\)\}/);
  // …and the aggregate tail is marked, not silently mixed in.
  assert.match(view, /li\.dataset\.tail = ''/);
  assert.match(view, /fill\.style\.setProperty\('--swatch', 'var\(--text-mute\)'\)/);
});

test('近事件: notify titles use the backend labeler copy, not a raw event key', async () => {
  const rust = await readFile(new URL('../../src/notify/labels.rs', import.meta.url), 'utf8');
  const mock = await import('../mock/history-fixtures.mjs');

  for (const [key, label] of Object.entries(mock.NOTIFY_LABEL)) {
    if (key === 'bili.live_switch:1') {
      assert.ok(rust.includes('strip_prefix("bili.live_switch:")'), 'the ledger ordinal is stripped');
      assert.ok(rust.includes('B站线路切换（第 {seq} 次）'), 'the ordinal stays in the label');
      continue;
    }
    assert.ok(rust.includes(`"${key}" => "${label}"`), `${key} => ${label} in src/notify/labels.rs`);
  }
  // The mock renders the same sentences the history layer builds.
  assert.equal(mock.notifyTitle('bili.live_end'), 'QQ 通知已送达：B站下播');
  assert.equal(mock.notifyTitle('bili.live_start'), 'QQ 通知已送达：B站开播');
  assert.equal(mock.notifyTitle('bili.live_switch:1'), 'QQ 通知已送达：B站线路切换（第 1 次）');
  // An unforeseen rule keeps the raw key inside a marked fallback.
  assert.equal(mock.notifyTitle('made.up'), 'QQ 通知已送达：未知通知（made.up）');
  for (const label of Object.values(mock.NOTIFY_LABEL)) assert.doesNotMatch(label, /^[a-z][a-z.]*$/, label);
});

// ---------- R3: 刷新节流 ----------

const analyticsView = () => readFile(new URL('../src/js/analytics.js', import.meta.url), 'utf8');

// One function body out of a module, so a slice can run the real logic in a vm.
async function sliceFunction(name) {
  const view = await analyticsView();
  const found = view.match(new RegExp(`function ${name}\\([\\s\\S]*?\\n}\\n`));
  assert.ok(found, `${name} still exists in analytics.js`);
  return found[0];
}

// The stale hint and the auto-refresh timer, running for real over a fake
// button and select. A round is only ever observed through `rounds`.
async function staleHarness() {
  const view = await analyticsView();
  const rhythm = view.slice(view.indexOf('// ---------- 刷新节奏 ----------'), view.indexOf('async function refresh('));
  assert.ok(rhythm.includes('let historyStale = false'), 'the stale flag and its painter sit together');
  const note = view.match(/export function noteHistory\(\)[\s\S]*?\n}\n/);
  assert.ok(note, 'noteHistory is a module export');
  const button = {
    title: '',
    dataset: {},
    attrs: { 'aria-label': '刷新统计' },
    getAttribute(name) { return this.attrs[name] ?? null; },
    setAttribute(name, value) { this.attrs[name] = String(value); },
    removeAttribute(name) { delete this.attrs[name]; },
  };
  const select = { value: '0' };
  const rounds = [];
  const ticks = [];
  const ctx = {
    $: id => (id === 'analytics-refresh-btn' ? button : id === 'analytics-autorefresh' ? select : { open: false }),
    refresh: options => rounds.push(options || {}),
    hoverPause: false,
    analyticsSection: 'relay', usagePanel: null,
    deps: { isDashboardVisible: () => true },
    setInterval: (callback, ms) => ticks.push({ callback, ms }),
    clearInterval: () => {},
  };
  const code = [
    'let autoTimer = 0;',
    rhythm,
    await sliceFunction('startAutoRefresh'),
    note[0].replace('export ', ''),
    'globalThis.start = startAutoRefresh;',
    'globalThis.note = noteHistory;',
    'globalThis.paint = paintStale;',
    'globalThis.setStale = value => { historyStale = value; };',
    'globalThis.isStale = () => historyStale;',
  ].join('\n');
  vm.runInNewContext(code, ctx);
  return { ctx, button, select, rounds, ticks, start: ctx.start, note: ctx.note, paint: ctx.paint, setStale: ctx.setStale, isStale: ctx.isStale };
}

test('R3: preset ranges are minute-aligned so an unchanged round repaints nothing', async () => {
  const pick = await sliceFunction('roundedRange');
  const ctx = { presetRange, prefs: { range: { preset: '24h' } } };
  vm.runInNewContext(`${pick}\n${await sliceFunction('resolvedRange')}\nglobalThis.resolved = resolvedRange;`, ctx);
  for (const preset of ['24h', '7d', '30d']) {
    ctx.prefs.range = { preset };
    const range = ctx.resolved();
    assert.equal(range.preset, preset);
    assert.equal(range.from % 60, 0, `${preset} from is minute-aligned`);
    assert.equal(range.to % 60, 0, `${preset} to is minute-aligned`);
    assert.ok(range.to > range.from);
    assert.deepEqual(ctx.resolved(), range, 'two rounds inside the same minute are keyed the same');
  }
  ctx.prefs.range = { preset: 'bogus' };
  assert.equal(ctx.resolved().preset, '7d', 'an unknown preset falls back to the default window');
  ctx.prefs.range = { preset: 'custom', from: NOW, to: NOW + 600 };
  assert.deepEqual({ ...ctx.resolved() }, { preset: 'custom', from: NOW, to: NOW + 600 }, 'a custom range keeps the reader\'s exact bounds');
});

test('R3: a history push only marks the view stale; the dot needs 自动刷新=关', async () => {
  const harness = await staleHarness();
  const { ctx, button, select } = harness;
  ctx.history = () => { throw new Error('noteHistory must not fetch history'); };
  harness.note();
  assert.equal(harness.isStale(), true, 'the push is remembered');
  assert.equal(harness.rounds.length, 0, 'a push never pulls a round by itself');
  // 自动刷新=关 is the shipped default: the reader gets the hint instead.
  assert.equal(button.dataset.stale, '', 'the refresh button grows a stale dot');
  assert.equal(button.title, '有新数据，点此刷新');
  assert.equal(button.getAttribute('aria-label'), '有新数据，点此刷新');
  select.value = '60';
  harness.paint();
  assert.equal(button.dataset.stale, undefined, '自动刷新 on: the timer owns the round, no dot');
  assert.equal(button.getAttribute('aria-label'), '刷新统计', 'the resting label comes back');
  assert.equal(button.getAttribute('title'), null, 'the markup had no title, so none is invented');
});

test('AI statistics stops relay work and its source charts before starting shared usage reads', async () => {
  const calls = [];
  const elements = new Map();
  const get = id => {
    if (!elements.has(id)) elements.set(id, { open: false, hidden: false, attrs: {}, setAttribute(key, value) { this.attrs[key] = value; }, close() { this.open = false; } });
    return elements.get(id);
  };
  const context = {
    analyticsSection: 'relay', generation: 0, liveTimer: 10, autoTimer: 11,
    root: { classList: { toggle: (...args) => calls.push(['class', ...args]) } }, $: get,
    refreshController: { abort: () => calls.push('cancel-refresh') }, eventsController: { abort: () => calls.push('cancel-events') },
    detailController: { abort: () => calls.push('cancel-detail') }, photoController: { abort: () => calls.push('cancel-photos') },
    clearDetailState: () => calls.push('clear-detail-state'),
    clearInterval: timer => calls.push(['stop-timer', timer]), destroyAllCharts: () => calls.push('destroy'),
    usagePanel: { mount: () => calls.push('usage-mount'), unmount: () => calls.push('usage-unmount') },
    startLive: () => calls.push('live'), startAutoRefresh: () => calls.push('auto'), loadChannelPhotos: () => calls.push('photos'), refresh: () => calls.push('refresh'),
  };
  vm.runInNewContext(`${await sliceFunction('selectAnalyticsSection')}\nglobalThis.select = selectAnalyticsSection;`, context);
  context.select('usage');
  assert.equal(context.analyticsSection, 'usage');
  assert.equal(context.generation, 1);
  assert.equal(context.liveTimer, 0);
  assert.equal(context.autoTimer, 0);
  assert.ok(calls.includes('cancel-refresh') && calls.includes('cancel-events'));
  assert.ok(calls.indexOf('destroy') < calls.indexOf('usage-mount'));
  assert.equal(calls.includes('refresh'), false);
  context.select('relay');
  assert.deepEqual(calls.slice(-5), ['usage-unmount', 'live', 'auto', 'photos', 'refresh']);
  assert.equal(get('analytics-usage').hidden, true);
});

test('AI selection leaves the existing relay auto-refresh timer stopped', async () => {
  const harness = await staleHarness();
  harness.select.value = '30';
  harness.ctx.analyticsSection = 'usage';
  harness.start();
  assert.equal(harness.ticks.length, 0);
  let notifications = 0;
  harness.ctx.usagePanel = { noteHistory() { notifications++; } };
  harness.note();
  assert.equal(notifications, 1);
  assert.equal(harness.rounds.length, 0);
});

test('R3: the auto-refresh tick runs only while the view is stale', async () => {
  const { ctx, button, select, rounds, ticks, start, setStale } = await staleHarness();
  select.value = '60';
  start();
  assert.equal(ticks.length, 1);
  assert.equal(ticks[0].ms, 60_000);
  ticks[0].callback();
  assert.equal(rounds.length, 0, 'a quiet view makes the tick a no-op');
  setStale(true);
  ticks[0].callback();
  assert.equal(rounds.length, 1, 'a stale view pulls one round');
  assert.equal(rounds[0].force, true, '…and it is a forced round');
  ctx.hoverPause = true;
  ticks[0].callback();
  assert.equal(rounds.length, 1, 'hovering still pauses a stale round');
  ctx.hoverPause = false;
  ctx.deps.isDashboardVisible = () => false;
  ticks[0].callback();
  assert.equal(rounds.length, 1, 'a hidden dashboard still pauses');
  select.value = '0';
  start();
  assert.equal(ticks.length, 1, '自动刷新=关 creates no timer at all');
  setStale(true);
  assert.equal(button.dataset.stale, '', 'and the stale hint comes back with it');
});

test('R3: delayed loading cue and abort cleanup remain wired', async () => {
  const view = await analyticsView();
  assert.match(view, /const PENDING_CUE_MS = 400;/);
  const body = view.slice(view.indexOf('async function refresh('), view.indexOf('\nfunction selectRange('));
  assert.doesNotMatch(body, /for \(const key of roundKeys\) setPending\(key\);/, 'nothing is painted immediately');
  assert.match(body, /const cue = setTimeout\(\(\) => \{/, 'the cue is deferred');
  assert.match(body, /if \(!bodyOf\(key\)\?\.dataset\.loaded\) setPending\(key\);/, 'only panels with nothing painted');
  assert.match(body, /\}, PENDING_CUE_MS\);/, '…by exactly that delay');
  assert.match(body, /clearTimeout\(cue\)/, 'the round end clears the timer');
  assert.match(body, /controller\.signal\.addEventListener\('abort', \(\) => clearTimeout\(cue\)/, 'an aborted round clears it too');
  assert.match(body, /historyStale = false;\n  paintStale\(\);/, 'a round spends the stale hint');
  assert.match(view, /export function noteHistory\(/, 'history invalidation remains exported');
  assert.doesNotMatch(view.slice(view.indexOf('export function noteHistory(')), /history\(|refresh\(/, 'noteHistory never fetches');
});

// ---------- task-3: the feed belongs to the view, not to the minute ----------

async function eventKeyHarness() {
  const code = [await sliceFunction('scopeParam'), await sliceFunction('eventKey'), 'globalThis.key = eventKey;'].join('\n');
  const view = { range: { preset: '24h', from: NOW - DAY, to: NOW }, eventFilter: 'all' };
  const ctx = { view, prefs: { scope: '' }, eventFilter };
  vm.runInNewContext(code, ctx);
  return { ctx, view, key: ctx.key };
}

test('task-3: a preset range plus filter plus scope is the events feed identity', async () => {
  const { ctx, view, key } = await eventKeyHarness();
  const first = key();
  assert.equal(first, 'all:all:24h', 'the key names the view, never the bounds');
  view.range = { preset: '24h', from: NOW - DAY + 60, to: NOW + 60 };
  assert.equal(key(), first, 'a minute later the same view keeps the feed');
  view.range = { preset: '7d', from: NOW - 7 * DAY, to: NOW };
  assert.equal(key(), 'all:all:7d', 'another preset is another feed');
  view.range = { preset: '24h', from: NOW - DAY, to: NOW };
  view.eventFilter = 'anomaly';
  assert.equal(key(), 'anomaly:all:24h', 'another filter is another feed');
  view.eventFilter = 'all';
  ctx.prefs.scope = 'node:7';
  assert.equal(key(), 'all:node:7:24h', 'another node scope is another feed');
  ctx.prefs.scope = '';
  view.range = { preset: 'custom', from: NOW - 7200, to: NOW };
  assert.equal(key(), `all:all:custom:${NOW - 7200}:${NOW}`, 'a custom range keeps its bounds');
  view.range = { preset: 'custom', from: NOW - 7100, to: NOW };
  assert.notEqual(key(), `all:all:custom:${NOW - 7200}:${NOW}`, 'a moved custom bound is another feed');
  view.range = { preset: 'custom', from: NOW - 7200, to: NOW };
  assert.equal(key(), `all:all:custom:${NOW - 7200}:${NOW}`, 'coming back to the same bounds restores the key');
});

// The real eventFeed/eventKey/eventWindowRows/renderEvents over a fake DOM, so
// the "a new-minute round must not collapse 加载更多" path runs as code, not as
// a regex. paintEvents/eventFooter/markLoaded only paint; the state is what
// `view.events` ends up with.
async function feedHarness() {
  const code = [
    await sliceFunction('scopeParam'),
    await sliceFunction('eventFeed'),
    await sliceFunction('eventKey'),
    await sliceFunction('eventWindowRows'),
    await sliceFunction('renderEvents'),
    'globalThis.render = renderEvents;',
  ].join('\n');
  const view = { range: { preset: '24h', from: NOW - DAY, to: NOW }, eventFilter: 'all', events: null };
  const ctx = {
    view,
    prefs: { scope: '' },
    eventFilter, eventWindow, withinWindow, mergeFeed, pageState, EVENT_PAGE, calendarRangeLabel,
    $: () => ({}),
    rangeKey: range => `${range?.from}:${range?.to}`,
    paintChanged: () => true,
    paintEvents() {},
    markLoaded() {},
    eventFooter() {},
  };
  vm.runInNewContext(code, ctx);
  return { ctx, view, render: ctx.render };
}

const eventRows = (from, count) => Array.from({ length: count }, (_, index) => ({
  id: `e${index}`, at: from + index * 30, kind: 'stream.failed', severity: 'warn', title: `事件 ${index}`,
}));

test('task-3: a new-minute round keeps the opened rows and drops ones outside the window', async () => {
  const { view, render } = await feedHarness();
  const aged = { id: 'aged', at: NOW - DAY, kind: 'x', severity: 'info', title: 'aged' };
  render({ items: [aged, ...eventRows(NOW - 6000, 12)], next_cursor: null, more: false });
  assert.equal(view.events.key, 'all:all:24h');
  assert.equal(view.events.shown, EVENT_PAGE, 'the feed starts with one page');
  assert.equal(view.events.items.length, 13);

  // 加载更多 had opened a second page before the round.
  view.events.shown = 2 * EVENT_PAGE;

  // The automatic round lands in the next minute: same view, so the same feed.
  view.range = { preset: '24h', from: NOW - DAY + 60, to: NOW + 60 };
  render({ items: eventRows(NOW - 6000, 12), next_cursor: null, more: false });
  assert.equal(view.events.key, 'all:all:24h', 'the key did not move with the minute');
  assert.equal(view.events.shown, 2 * EVENT_PAGE, 'the rows the reader opened survive the round');
  assert.equal(view.events.items.some(row => row.id === 'aged'), false, 'a row that left the 24 h window drops');
  assert.equal(view.events.items.length, 12);

  view.range = { preset: 'custom', from: NOW - 7200, to: NOW };
  render({ items: eventRows(NOW - 6000, 12), next_cursor: null, more: false });
  assert.equal(view.events.shown, EVENT_PAGE, 'another view starts back at one page');
  assert.equal(view.events.items.some(row => row.id === 'aged'), false);
});

test('task-3: renderEvents folds a same-view page in, trimming the buffer', async () => {
  const view = await analyticsView();
  const body = view.slice(view.indexOf('function renderEvents('), view.indexOf('\n// ---------- 本场详情 ----------'));
  assert.match(body, /const rows = eventWindowRows\(page\.items\);/);
  assert.match(body, /feed\.items = fresh \? rows : mergeFeed\(eventWindowRows\(feed\.items\), rows\);/, 'the merged branch re-trims the old buffer against the live window');
  assert.match(body, /feed\.shown = Math\.min\(fresh \? EVENT_PAGE : Math\.max\(EVENT_PAGE, feed\.shown\), feed\.items\.length\);/);
  const key = view.slice(view.indexOf('function eventKey()'), view.indexOf('function eventList()'));
  assert.doesNotMatch(key, /rangeKey/, 'the feed key is not the sliding bounds');
  assert.match(key, /scopeParam\(\)\.scope \|\| 'all'/, 'the scope token reuses the one scope reader');
  assert.match(key, /:custom:\$\{view\.range\?\.from\}:\$\{view\.range\?\.to\}/, 'a custom range keeps its bounds');
});
