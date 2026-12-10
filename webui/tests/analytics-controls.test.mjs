import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import vm from 'node:vm';
import * as format from '../src/js/analytics-format.js';
import * as usageFormat from '../src/js/analytics-usage-format.js';
import * as calendar from '../src/js/analytics-calendar.js';
import * as heatmap from '../src/js/analytics-usage-heatmap.js';
import { createUsageData } from '../src/js/analytics-usage-data.js';
import { createHistoryClient, recorderNotes, historyStateNotice } from '../src/js/analytics-history.js';
import { usageRoute } from '../mock/usage-fixtures.mjs';
import { ControllerElement, controllerDocument } from './helpers/controller-dom.mjs';

const source = await readFile(new URL('../src/js/analytics-usage.js', import.meta.url), 'utf8');
const relaySource = await readFile(new URL('../src/js/analytics.js', import.meta.url), 'utf8');
const chartSource = await readFile(new URL('../src/js/analytics-charts.js', import.meta.url), 'utf8');
const markup = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
const DAY = 86400;
const NOW = Math.floor(Date.now() / 60000) * 60;
const tick = () => new Promise(resolve => setImmediate(resolve));

class Element extends ControllerElement {
  get options() { return this.children.filter(child => child.tagName === 'OPTION'); }
  matches(selector) {
    if (selector.startsWith('#')) return this.id === selector.slice(1);
    if (selector.startsWith('.')) return this.classList.contains(selector.slice(1));
    const match = /^([a-z]+)?(?:\[([^=\]]+)(?:="([^"]*)")?\])?$/.exec(selector);
    if (!match || match[1] && this.tagName.toLowerCase() !== match[1]) return false;
    if (!match[2]) return true;
    const key = match[2];
    const value = key.startsWith('data-') ? this.dataset[key.slice(5).replace(/-([a-z])/g, (_, letter) => letter.toUpperCase())] : this[key] ?? this.getAttribute(key);
    return match[3] === undefined ? value != null : value === match[3];
  }
  querySelectorAll(selector) {
    return this.children.flatMap(child => [...(child.matches?.(selector) ? [child] : []), ...child.querySelectorAll(selector)]);
  }
  querySelector(selector) { return this.querySelectorAll(selector)[0] || null; }
  toggleAttribute(key, force) { if (force) this.setAttribute(key, ''); else this.removeAttribute(key); }
  showModal() { this.open = true; }
  close() { this.open = false; this.dispatch('close'); }
}

function documentFixture() {
  const doc = controllerDocument();
  doc.createElement = tag => new Element(tag, doc);
  doc.createTextNode = text => { const node = doc.createElement('text'); node.textContent = text; return node; };
  doc.body = doc.createElement('body');
  const container = doc.createElement('section');
  doc.body.append(container);
  for (const match of markup.matchAll(/<([a-z][a-z0-9]*)\b[^>]*\bid="(usage-[^"]+)"[^>]*>/g)) {
    const node = doc.createElement(match[1]);
    node.id = match[2];
    container.append(node);
  }
  doc.getElementById = id => doc.body.querySelector(`#${id}`);
  return { doc, container };
}

function usageHarness() {
  const { doc, container } = documentFixture();
  const requests = [];
  let held = null;
  let activeRequests = 0;
  let peak = 0;
  const client = createHistoryClient(async path => {
    activeRequests++;
    peak = Math.max(peak, activeRequests);
    const url = new URL(path, 'http://local');
    requests.push(url);
    if (held) await held.promise;
    await tick();
    activeRequests--;
    return { data: url.pathname.endsWith('/status') ? { node_id: 'local', cluster_nodes: ['local', 'tokyo-1'] } : usageRoute(url.pathname, url.searchParams, 'populated', data => data, NOW)[1] };
  });
  const window = { scrollY: 0, scrollTo({ top }) { this.scrollY = top; } };
  const observer = class { observe() {} disconnect() {} };
  const context = vm.createContext({ ...format, ...usageFormat, ...calendar, ...heatmap, createUsageData,
    calendarNavigation: (days, selection, onChange, options) => calendar.calendarNavigation(days, selection, onChange, { ...options, doc }),
    document: doc, window, Node: Element, MutationObserver: observer, ResizeObserver: observer,
    Option: function (text, value) { const node = doc.createElement('option'); node.textContent = text; node.value = value; return node; },
    Date: class extends Date { static now() { return NOW * 1000; } },
  });
  const code = source.replace(/^import[\s\S]*?from\s+['"][^'"]+['"];\s*/gm, '').replace('export function createUsagePanel', 'function createUsagePanel');
  vm.runInContext(`${code}\nglobalThis.createPanel = createUsagePanel;`, context);
  const panel = context.createPanel(container, { historyClient: client, isVisible: () => true });
  const get = id => doc.getElementById(`usage-${id}`);
  const idle = async () => {
    for (let tries = 0; tries < 100 && get('refresh').disabled; tries++) await tick();
    assert.equal(get('refresh').disabled, false, 'request round settled');
  };
  return { panel, get, doc, window, requests, idle, client, peak: () => peak,
    hold() { let resolve; const promise = new Promise(done => { resolve = done; }); held = { promise, resolve }; },
    release() { const previous = held; held = null; previous.resolve(); },
    query: () => [...requests].reverse().find(url => url.pathname === '/api/history/ai-usage')?.searchParams,
  };
}

test('real usage controls query 730 days, navigate a historical month and restore range, filters, focus and scroll', async () => {
  const view = usageHarness();
  view.panel.mount();
  await view.idle();
  view.get('purpose').value = 'learning';
  await view.get('purpose').dispatch('change');
  await view.idle();
  view.get('range').value = '730';
  await view.get('range').dispatch('change');
  await view.idle();
  assert.equal(Number(view.query().get('to')) - Number(view.query().get('from')), 730 * DAY);
  assert.equal(view.query().get('display_group'), 'learning');
  const oldYear = String(new Date(NOW * 1000).getFullYear() - 1);
  view.get('calendar-year').value = oldYear;
  const callsBeforeNavigation = view.requests.length;
  await view.get('calendar-year').dispatch('change');
  view.get('calendar-month').value = `${oldYear}-02`;
  await view.get('calendar-month').dispatch('change');
  assert.equal(view.requests.length, callsBeforeNavigation, 'year/month navigation reuses accepted daily summary');
  const choice = view.get('calendar-day-' + oldYear + '-02-01');
  assert.ok(choice, 'historical day is reachable from the native controls');
  assert.match(choice.title, new RegExp(`${oldYear}-02-01`));
  assert.equal(choice.getAttribute('aria-label'), `${choice.title} · 查看当日请求`);
  assert.equal(view.get('heatmap-data'), null, 'daily data stays on calendar cells without a duplicate table');
  choice.focus();
  view.window.scrollY = 812;
  await choice.dispatch('click');
  await view.idle();
  assert.equal(calendar.calendarDate(Number(view.query().get('from')), -new Date().getTimezoneOffset()), `${oldYear}-02-01`);
  assert.equal(Number(view.query().get('to')) - Number(view.query().get('from')), DAY);
  assert.equal(view.query().get('display_group'), 'learning');
  assert.equal(view.get('range').value, 'custom');
  assert.equal(view.get('range-back').hidden, false);
  await view.get('range-back').dispatch('click');
  await view.idle();
  assert.equal(view.get('range').value, '730');
  assert.equal(view.get('purpose').value, 'learning');
  assert.equal(view.get('calendar-year').value, oldYear);
  assert.equal(view.get('calendar-month').value, `${oldYear}-02`);
  assert.equal(view.window.scrollY, 812);
  assert.equal(view.doc.activeElement.id, choice.id);
  assert.equal(view.peak(), 2);
});

test('usage custom dates stay fixed on refresh and malformed dates never request', async () => {
  const view = usageHarness();
  view.panel.mount();
  await view.idle();
  view.get('range').value = 'custom';
  await view.get('range').dispatch('change');
  assert.ok(view.get('from').value);
  const year = new Date(NOW * 1000).getFullYear() - 1;
  view.get('from').value = `${year}-02-30`;
  view.get('to').value = `${year}-03-01`;
  const calls = view.requests.length;
  await view.get('apply').dispatch('click');
  assert.equal(view.requests.length, calls);
  assert.ok(view.get('custom-error').textContent);
  view.get('from').value = `${year}-02-01`;
  view.get('to').value = `${year}-02-02`;
  await view.get('apply').dispatch('click');
  await view.idle();
  const identity = view.query().toString();
  await view.get('refresh').dispatch('click');
  await view.idle();
  assert.equal(view.query().toString(), identity);
  assert.equal(view.get('from').value, `${year}-02-01`);
  assert.equal(view.get('to').value, `${year}-02-02`);
});

test('late 730-day usage responses cannot replace the newly selected custom date', async () => {
  const view = usageHarness();
  view.panel.mount();
  await view.idle();
  view.hold();
  view.get('range').value = '730';
  await view.get('range').dispatch('change');
  await tick();
  view.get('range').value = 'custom';
  await view.get('range').dispatch('change');
  const year = new Date(NOW * 1000).getFullYear() - 1;
  view.get('from').value = view.get('to').value = `${year}-02-01`;
  await view.get('apply').dispatch('click');
  view.release();
  await view.idle();
  assert.equal(view.get('range').value, 'custom');
  assert.match(view.get('heatmap-info').textContent, new RegExp(`${year}-02-01`));
  const cells = view.doc.body.querySelectorAll('.usage-heatmap-day');
  assert.equal(cells.length, 1);
  assert.equal(cells[0].dataset.day, `${year}-02-01`);
  assert.equal(view.peak(), 2);
});

test('relay restored range fields preserve exact seconds and captions use response-only precision', () => {
  const values = new Map();
  const get = id => { if (!values.has(id)) values.set(id, {}); return values.get(id); };
  const range = { preset: 'custom', from: NOW - 400 * DAY + 123, to: NOW - 400 * DAY + 300 };
  const context = vm.createContext({ ...format, ...calendar, prefs: { range }, root: { querySelectorAll: () => [] }, rangeReturns: [], $: get, resolvedRange: () => range });
  vm.runInContext(relaySource.slice(relaySource.indexOf('function syncRangeControls('), relaySource.indexOf('\nfunction selectRange(')) + '\nsyncRangeControls();', context);
  assert.deepEqual({ from: get('analytics-from').value, to: get('analytics-to').value }, calendar.rangeInputValues(range));
  const figure = new Element('figure', controllerDocument());
  const stats = { resolution: '1h', step: 3600, requested_range: range, effective_range: { from: range.from - 123, to: range.from - 123 + 3600 } };
  const renderContext = vm.createContext({ ...format, ...calendar, el: (tag, className, text = '') => { const node = new Element(tag, figure.ownerDocument); node.className = className; node.textContent = text; return node; }, figure, stats });
  vm.runInContext(chartSource.slice(chartSource.indexOf('function paintChartCoverage('), chartSource.indexOf('\nfunction chartReadout(')) + '\npaintChartCoverage(figure, stats);', renderContext);
  assert.match(figure.textContent, /图表汇总覆盖/);
  assert.match(figure.textContent, /事件与请求按所选范围查询/);
  assert.deepEqual(stats.requested_range, range);
  assert.equal(format.precisionLine(stats), '显示步长：每 1 小时 · 数据精度：每小时汇总');
});

test('real relay day and chart interval drilldown requery exact bounds and restore the selected history view', async () => {
  const doc = controllerDocument();
  const elements = new Map();
  const get = id => {
    if (!elements.has(id)) { const node = doc.createElement('div'); node.id = id; elements.set(id, node); }
    return elements.get(id);
  };
  const table = { open: true };
  const requests = [];
  const original = { preset: '2y', from: NOW - 730 * DAY, to: NOW };
  const context = vm.createContext({ ...format, ...calendar, DAY, prefs: { range: original, scope: 'peer' },
    view: { range: original, eventFilter: 'anomaly' }, calendarSelection: { year: '2025', month: '2025-02' },
    rangeReturns: [], generation: 0, mounted: true, window: { scrollY: 678, scrollTo({ top }) { this.scrollY = top; } },
    root: { querySelectorAll: () => [] }, $: get, bodyOf: () => ({ querySelector: () => table }), moduleEl: () => ({ scrollIntoView() {} }),
    writePref() {},
  });
  context.refresh = async () => {
    context.generation++;
    context.view.range = context.prefs.range;
    requests.push({ from: context.view.range.from, to: context.view.range.to, scope: context.prefs.scope });
  };
  const rangeSource = relaySource.slice(relaySource.indexOf('function syncRangeControls('), relaySource.indexOf('\nfunction startAutoRefresh('));
  const drillSource = relaySource.slice(relaySource.indexOf('async function drillRange('), relaySource.indexOf('// ---------- 8 节点对比'));
  const resolveSource = relaySource.slice(relaySource.indexOf('function resolvedRange('), relaySource.indexOf('\nfunction scopeParam('));
  vm.runInContext(`${rangeSource}\n${drillSource}\n${resolveSource}`, context);
  const day = Math.floor((NOW - 400 * DAY) / DAY) * DAY;
  await context.drillCalendarDay({ day }, 'old-calendar-day');
  assert.deepEqual(requests.at(-1), { from: day, to: day + DAY, scope: 'peer' });
  context.prefs.scope = 'local';
  context.view.eventFilter = 'all';
  context.window.scrollY = 25;
  await context.restoreRange();
  assert.deepEqual(requests.at(-1), { from: original.from, to: original.to, scope: 'peer' });
  assert.equal(context.view.eventFilter, 'anomaly');
  assert.equal(context.calendarSelection.month, '2025-02');
  assert.equal(context.window.scrollY, 678);
  assert.equal(doc.activeElement.id, 'old-calendar-day');
  const interval = { from: day + 123, to: day + 405 };
  await context.drillRange(interval, 'analytics-audience-interval');
  assert.deepEqual(requests.at(-1), { ...interval, scope: 'peer' });
  assert.equal(context.prefs.range.preset, 'custom');
});

test('chart selection exposes a new-query action and reports the effective bucket interval without changing request identity', () => {
  const original = { from: NOW - DAY, to: NOW };
  const host = { _intervalButton: {} };
  const chart = { scales: { x: { min: NOW - 7200.2, max: NOW - 3600.7 } } };
  const context = vm.createContext({ ...format, ...calendar, getRange: () => original, host, chart });
  const selection = chartSource.slice(chartSource.indexOf('function selectChartInterval('), chartSource.indexOf('// A 段 switch'));
  vm.runInContext(`${selection}\nselectChartInterval(host, chart);`, context);
  assert.deepEqual({ ...host._interval }, { from: NOW - 7200, to: NOW - 3601 });
  assert.equal(host._intervalButton.hidden, false);
  chart.scales.x = { min: original.from - 100, max: original.to + 100 };
  context.selectChartInterval(host, chart);
  assert.equal(host._intervalButton.hidden, true);
  const spec = { stats: { ts: [1000], step: 3600, effective_range: { from: 1100, to: 4000 }, series: { online: { mean: [15], min: [3], max: [24] } } }, live: {}, series: [{ key: 'online', label: '在线' }] };
  context.spec = spec;
  vm.runInContext(chartSource.slice(chartSource.indexOf('function chartReadout('), chartSource.indexOf('\nfunction selectChartInterval(')) + '\nchartReadout(spec, 0);', context);
  assert.match(spec.live.textContent, /均值 15（最小 3，最大 24）/);
  assert.ok(spec.live.textContent.startsWith(calendar.calendarRangeLabel(1100, 4000)));
});

test('long chart axes reserve label spacing, distinguish years and regain precise time labels after zoom', () => {
  const optionsSource = chartSource.slice(chartSource.indexOf('function uplotOptions('), chartSource.indexOf('\nfunction chartData('));
  const context = vm.createContext({ ...format, ...calendar, DAY, cssVar: () => '#808080' });
  vm.runInContext(optionsSource, context);
  const seconds = (year, month, day, hour = 0) => new Date(year, month - 1, day, hour).getTime() / 1000;
  for (const width of [240, 839]) {
    const options = context.uplotOptions([], 730 * DAY, width, {});
    const axis = options.axes[0];
    assert.equal(axis.space, 80);
    assert.deepEqual([...axis.values({}, [seconds(2025, 1, 1), seconds(2025, 1, 16), seconds(2026, 1, 1)])], ['2025-01', '', '2026-01']);
    const zoom = { scales: { x: { min: seconds(2025, 1, 1), max: seconds(2025, 1, 1, 12) } } };
    assert.deepEqual([...axis.values(zoom, [seconds(2025, 1, 1, 3), seconds(2025, 1, 1, 6)])], ['03:00', '06:00']);
  }
});

test('local pressure and upgrade protection remain local metadata with existing peer history available', () => {
  const status = { node_id: 'local', cluster_nodes: ['local', 'peer'], enabled: true, writer: { state: 'running' }, space_pressure: true, retention_upgrade_pending: true, compaction_deferred: true, db_bytes: 104857600, wal_bytes: 1048576, retention: { max_mb: 512 }, dropped: { expired_samples: 3 } };
  assert.equal(historyStateNotice(status, 'peer', true), null);
  assert.equal(historyStateNotice(status, '', true), null);
  assert.match(historyStateNotice(status, 'local', true).text, /空间不足/);
  const notes = recorderNotes(status).join(' ');
  assert.match(notes, /本节点.*其他节点仍可读取/);
  assert.match(notes, /升级保护/);
  assert.match(notes, /保留较细数据.*实际返回精度/);
  assert.match(notes, /100\.0 MiB \/ 512 MiB，WAL 1\.0 MiB/);
  assert.match(notes, /3 条超期采样/);
});
