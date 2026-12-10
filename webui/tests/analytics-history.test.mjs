import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import vm from 'node:vm';
import { createHistoryClient, historyStateNotice, localHistoryScope, recorderNotes } from '../src/js/analytics-history.js';
import { calendarRangeLabel } from '../src/js/analytics-calendar.js';
import * as format from '../src/js/analytics-format.js';
import { controllerDocument } from './helpers/controller-dom.mjs';

const tick = () => new Promise(resolve => setImmediate(resolve));
const deferred = () => {
  let resolve, reject;
  const promise = new Promise((a, b) => { resolve = a; reject = b; });
  return { promise, resolve, reject };
};
const busy = () => Object.assign(new Error('统计查询繁忙'), { status: 429 });

test('all history reads including detail and revalidation share two slots', async () => {
  let active = 0, peak = 0, now = 0;
  const calls = [];
  const client = createHistoryClient(async path => {
    active++;
    peak = Math.max(peak, active);
    if (active > 2) throw busy();
    calls.push(path);
    await tick();
    active--;
    return { data: { path } };
  }, { now: () => now });
  const names = ['summary', 'sessions', 'stats', 'events'];
  await Promise.all(names.map(name => client.request(name)));
  assert.equal(peak, 2);
  now = 31_000;
  const cached = [];
  const results = await Promise.all([
    ...names.map(name => client.request(name, {}, { onCached: data => cached.push(data) })),
    client.request('sessions', { id: 'peer:1:1' }),
    client.request('stats', { session: 'peer:1:1' }),
  ]);
  assert.equal(cached.length, 4);
  assert.equal(results.length, 6);
  assert.equal(calls.length, 10);
  assert.equal(peak, 2, 'detail reads cannot bypass the refresh queue');
});

test('superseded queued reads are removed while active reads retain their slots', async () => {
  const releases = [];
  const calls = [];
  let active = 0, peak = 0;
  const client = createHistoryClient(async path => {
    const release = deferred();
    releases.push(release);
    calls.push(path);
    peak = Math.max(peak, ++active);
    await release.promise;
    active--;
    return { data: path };
  });
  const old = new AbortController();
  const requests = ['summary', 'sessions', 'stats', 'events'].map(name => client.request(name, { from: 1 }, { signal: old.signal }));
  const settled = Promise.allSettled(requests);
  assert.equal(calls.length, 2);
  old.abort();
  assert.ok((await settled).every(r => r.status === 'rejected' && r.reason.name === 'AbortError'));
  const latest = client.request('summary', { from: 2 });
  assert.equal(calls.length, 2, 'a cancelled HTTP read may still occupy the server');
  releases[0].resolve();
  await tick();
  assert.equal(calls.length, 3);
  assert.match(calls[2], /from=2/);
  releases[1].resolve();
  releases[2].resolve();
  await latest;
  assert.equal(peak, 2);
  assert.ok(!calls.some(path => /stats|events/.test(path)), 'obsolete pending jobs never hit the server');
});

test('deduplication keeps a shared request alive for its remaining consumer', async () => {
  const reply = deferred();
  let calls = 0;
  const client = createHistoryClient(async () => { calls++; return reply.promise; });
  const controller = new AbortController();
  const old = client.request('stats', {}, { signal: controller.signal });
  const rejection = assert.rejects(old, { name: 'AbortError' });
  const current = client.request('stats');
  controller.abort();
  reply.resolve({ data: { value: 7 } });
  await rejection;
  assert.deepEqual(await current, { value: 7 });
  assert.equal(calls, 1);
});

test('another client consuming admission gets bounded 429 recovery', async () => {
  let attempts = 0;
  const waits = [];
  const client = createHistoryClient(async () => {
    if (++attempts < 3) throw busy();
    return { data: { value: 12 } };
  }, { delay: async ms => { waits.push(ms); } });
  assert.deepEqual(await client.request('summary'), { value: 12 });
  assert.deepEqual(waits, [250, 500]);
  let refused = 0;
  const blocked = createHistoryClient(async () => { refused++; throw busy(); }, { delay: async () => {} });
  await assert.rejects(blocked.request('events'), { status: 429 });
  assert.equal(refused, 5, 'persistent overload cannot retry indefinitely');
});

test('stale data paints once and revalidation errors remain visible to the caller', async () => {
  let now = 0, failed = false;
  const client = createHistoryClient(async () => {
    if (failed) throw new Error('peer timed out');
    return { data: { value: 10 } };
  }, { now: () => now });
  await client.request('summary');
  now = 31_000;
  failed = true;
  const cached = [];
  await assert.rejects(client.request('summary', {}, { onCached: data => cached.push(data) }), /peer timed out/);
  assert.deepEqual(cached, [{ value: 10 }]);
});

test('clearing cache prevents an old in-flight response replacing a forced refresh', async () => {
  const oldReply = deferred();
  let calls = 0;
  const client = createHistoryClient(async () => ++calls === 1 ? oldReply.promise : { data: 'new' });
  const old = client.request('summary');
  client.clear();
  assert.equal(await client.request('summary'), 'new');
  oldReply.resolve({ data: 'old' });
  await old;
  assert.equal(await client.request('summary'), 'new');
  assert.equal(calls, 2);
});

test('ETag revalidation retains stale rows on 304 and replaces changed peer data on 200', async () => {
  let now = 0;
  const requests = [];
  const replies = [
    { data: { peers: ['ca'], missing_nodes: ['jp'] }, etag: '"one"' },
    { notModified: true, etag: '"one"' },
    { data: { peers: ['ca', 'jp'], missing_nodes: [] }, etag: '"two"' },
  ];
  const client = createHistoryClient(async (path, options) => {
    requests.push({ path, options });
    return replies.shift();
  }, { now: () => now });
  const first = await client.request('summary');
  now = 31_000;
  const painted = [];
  assert.equal(await client.request('summary', {}, { onCached: value => painted.push(value) }), first);
  assert.deepEqual(painted, [first]);
  assert.equal(requests[1].options.etag, '"one"');
  now = 32_000;
  assert.equal(await client.request('summary'), first, '304 refreshes the cache age');
  assert.equal(requests.length, 2);
  now = 62_000;
  assert.deepEqual(await client.request('summary'), { peers: ['ca', 'jp'], missing_nodes: [] });
  assert.equal(requests[2].options.etag, '"one"');
});

test('an old 304 cannot resurrect a cache cleared during revalidation', async () => {
  let now = 0, calls = 0;
  const delayed = deferred();
  const client = createHistoryClient(async (_path, options) => {
    calls++;
    if (calls === 1) return { data: 'old', etag: '"old"' };
    if (calls === 2) {
      assert.equal(options.etag, '"old"');
      return delayed.promise;
    }
    assert.equal(options.etag, undefined, 'a forced refresh has no old validator');
    return { data: 'new', etag: '"new"' };
  }, { now: () => now });
  await client.request('summary');
  now = 31_000;
  const old = client.request('summary');
  client.clear();
  assert.equal(await client.request('summary'), 'new');
  delayed.resolve({ notModified: true, etag: '"old"' });
  await old;
  assert.equal(await client.request('summary'), 'new');
  assert.equal(calls, 3);
});

test('a 304 without a retained representation retries once without a validator', async () => {
  const options = [];
  const client = createHistoryClient(async (_path, request) => {
    options.push(request);
    return options.length === 1 ? { notModified: true } : { data: 'fresh', etag: '"fresh"' };
  });
  assert.equal(await client.request('sessions'), 'fresh');
  assert.equal(options.length, 2);
  assert.equal(options[1].etag, undefined);
  let attempts = 0;
  const broken = createHistoryClient(async () => { attempts++; return { notModified: true }; });
  await assert.rejects(broken.request('events'), /缓存已失效/);
  assert.equal(attempts, 2);
});

const source = await readFile(new URL('../src/js/analytics.js', import.meta.url), 'utf8');
const chartSource = await readFile(new URL('../src/js/analytics-charts.js', import.meta.url), 'utf8');
const refreshSource = source.slice(source.indexOf('async function refresh('), source.indexOf('\nfunction selectRange('));
const historySource = source.slice(source.indexOf('async function history('), source.indexOf('\nfunction roundedRange('));
const retentionSource = source.slice(source.indexOf('let retentionSeen ='), source.indexOf('\nfunction applyMissing('));

function presentationHarness() {
  class Element {
    constructor(tag='div', className='', text='') { this.tagName=tag;this.className=className;this.value=text;this.children=[];this.dataset={};this.attributes={};this.classList={add(){},remove(){}}; }
    get textContent() { return this.value+this.children.map(child=>child.textContent).join(''); }
    set textContent(value) { this.value=String(value);this.children=[]; }
    append(...children) { children.forEach(child=>{child.parent=this;this.children.push(child);}); }
    replaceChildren(...children) { this.value='';this.children=[];this.append(...children); }
    setAttribute(key,value) { this.attributes[key]=String(value); }
    addEventListener(key,listener) { this[key]=listener; }
    querySelector() { return this.children.find(child=>Object.hasOwn(child.dataset,'pendingNote')) || null; }
    contains(node) { return this.children.some(child=>child===node||child.contains(node)); }
    remove() { this.parent.children=this.parent.children.filter(child=>child!==this); }
  }
  const nodes=new Map();
  const node=key=>{if(!nodes.has(key))nodes.set(key,new Element());return nodes.get(key);};
  const values={...format,generation:0,view:{range:{from:1,to:2}},prefs:{scope:''},charts:new Map(),painted:new Map(),refresh(){values.retries++;},retries:0,
    bodyOf:node,$:node,el:(tag,className,text)=>new Element(tag,className,text),svg:tag=>new Element(tag),applyStripToggle(){},destroyChart(){},chartHostsIn:container=>[...values.charts.keys()].filter(host=>container.contains(host))};
  const context=vm.createContext(values);
  const helpers=source.slice(source.indexOf('function setBody('),source.indexOf('function valueWithUnit('));
  const rangeKeySource=source.slice(source.indexOf('const moduleRangeKey ='),source.indexOf('\nfunction setBody('));
  const retention=source.slice(source.indexOf('function renderRetention('),source.indexOf('async function refresh('));
  vm.runInContext(`${rangeKeySource}\n${helpers}\n${retention}`,context);
  return {context,node,Element};
}

test('module errors separate technical details and retain only matching cached data', () => {
  const {context,node,Element}=presentationHarness();
  const raw='NetworkError: <script>untrusted detail</script>';
  context.setError('audience',new Error(raw));
  const card=node('audience').children[0];
  assert.equal(card.className,'analytics-error');
  assert.match(card.children[1].textContent,/暂时无法加载/);
  assert.ok(!card.children[1].textContent.includes(raw));
  assert.equal(card.children.at(-1).tagName,'details');
  assert.equal(card.children.at(-1).children[1].textContent,raw);
  card.children[2].children[0].click();
  assert.equal(context.retries,1);
  assert.equal(node('audience').attributes['aria-busy'],'false');
  context.setPending('audience');
  assert.equal(node('audience').children[0],card,'a delayed sibling cannot overwrite a settled failure');
  context.generation++;
  context.setPending('audience');
  assert.match(node('audience').textContent,/正在加载/);
  const chart=new Element('figure','','retained chart');
  node('audience').replaceChildren(chart);
  context.markLoaded('audience');
  context.setError('audience',new Error(raw));
  assert.equal(node('audience').children[0],chart);
  const note=node('audience').children[1];
  assert.match(note.textContent,/刷新失败，显示缓存数据/);
  assert.equal(note.children.at(-1).children[1].textContent,raw);
  assert.equal(node('audience').dataset.pendingTone,'error');
  context.clearPending('audience');
  assert.deepEqual(node('audience').children,[chart]);
  context.prefs.scope='peer';
  context.setError('audience',new Error(raw));
  assert.equal(node('audience').children[0].className,'analytics-error');
  assert.equal(node('audience').dataset.loaded,undefined);
  context.markLoaded('audience');
  context.setEmpty('audience','没有记录');
  assert.equal(node('audience').dataset.loadedKey,undefined);
});

test('retention presentation keeps actual durations, tier values and recorder warnings separate', () => {
  const {context,node}=presentationHarness();
  context.recorderNotes=recorderNotes;
  context.renderRetention({space_pressure:true,compaction_deferred:true,db_bytes:10485760,wal_bytes:1048576,retention:{raw_days:7,rollup_days:90,event_days:180,max_mb:512,tiers:[{from_days:0,to_days:90,step_seconds:300}]}});
  assert.deepEqual(node('analytics-retention-facts').children.map(fact=>fact.children.map(item=>item.textContent)),[['原始采样','7天'],['指标','90天'],['逐条明细','180天']]);
  assert.equal(node('analytics-retention-tiers').children[1].textContent,'0–90 天每 5 分钟');
  const notes=node('analytics-recorder-status');
  assert.equal(notes.children.length,3);
  assert.match(notes.children[0].textContent,/本节点历史空间不足/);
  assert.match(notes.children[1].textContent,/汇总暂缓，保留较细数据/);
  assert.match(notes.children[2].textContent,/10.0 MiB \/ 512 MiB，WAL 1.0 MiB/);
  assert.equal(notes.dataset.tone,'warn');
  context.renderRetention(null);
  assert.ok(node('analytics-retention-facts').children.every(fact=>fact.children[1].textContent==='--天'));
  assert.match(node('analytics-retention-tiers').textContent,/暂未提供精度分层/);
  assert.equal(notes.hidden,true);
});

test('a delayed refresh can repaint an identical empty calendar after its loading state', () => {
  const {context,node}=presentationHarness();
  const calendarSource=source.slice(source.indexOf('function renderCalendar('),source.indexOf('async function drillRange('));
  const signatureSource=source.slice(source.indexOf('function paintChanged('),source.indexOf('\nconst prefs ='));
  context.calendarSelection={};
  context.view.summaryKey='same-range';
  vm.runInContext(`${signatureSource}\n${calendarSource}`,context);
  context.renderCalendar({calendar:[]});
  assert.match(node('calendar').textContent,/没有日历记录/);
  context.setPending('calendar');
  assert.match(node('calendar').textContent,/正在加载/);
  context.renderCalendar({calendar:[]});
  context.clearPending('calendar');
  assert.match(node('calendar').textContent,/没有日历记录/);
  assert.equal(node('calendar').attributes['aria-busy'],'false');
});
const NOW = 1_790_000_000;

function dialogHarness(reply = async () => ({ ts: [] })) {
  const doc = controllerDocument();
  const ids = ['analytics-detail', 'analytics-detail-title', 'analytics-detail-body', 'analytics-detail-navigation',
    'analytics-detail-pagination', 'analytics-detail-records', 'analytics-session-prev', 'analytics-session-next',
    'analytics-session-page-note', 'analytics-refresh-btn', 'analytics-aud-session', 'analytics-aud-detail'];
  for (const id of ids) {
    const node = doc.node(id, id.includes('records') || id === 'analytics-aud-session' ? 'select' : 'div');
    node.focus = () => { doc.activeElement = node; };
    node.prepend = child => node.insertBefore(child, node.firstElementChild);
    node.clientWidth = 600;
  }
  const dialog = doc.getElementById('analytics-detail');
  dialog.open = false;
  dialog.showModal = () => { dialog.open = true; };
  const range = { from: NOW - 86400, to: NOW };
  const session = (id, hour = 1) => ({ id, broadcast_id: `broadcast-${id}`, platform: 'YT', channel_id: `channel-${id}`,
    channel_name: `示例频道 ${id}`, node: 'ny', started_at: NOW - hour * 3600, ended_at: NOW - hour * 3600 + 600 });
  const calls = [];
  const paints = [];
  const element = (tag, className = '', text) => {
    const node = doc.createElement(tag);
    node.className = className;
    if (text != null) node.textContent = text;
    return node;
  };
  const context = vm.createContext({ ...format, AbortController, DAY: 86400, mounted: true, generation: 1,
    detailController: null, sessionPageController: null, detailState: null, prefs: { scope: 'ny' },
    view: { range, sessions: [session('001')], sessionsKey: format.rangeKey(range), summary: { kpis: { live_secs: 12345 } },
      sessionsPage: { cursor: null, next: 'page-2', previous: [], loading: false, missing: false, error: '' } },
    $: id => doc.getElementById(id), el: element,
    Option: function (label, value) { const node = element('option', '', label);node.value = value;return node; },
    scopeParam: () => ({ scope: 'ny' }), AUDIENCE_HINT: '观众说明', destroyChartsIn() {}, mountPendingCharts() {},
    audienceTiles: () => element('div'), errorText: error => error.message,
    chartFigure: (_id, _caption, stats) => element('figure', '', stats.marker),
    renderStrips() {}, renderDurationRank() { paints.push('rank'); }, renderAudience() { paints.push('audience'); },
    applyMissing() {}, applyRetention() {},
    history: async (name, params, options) => { calls.push({ name, params, options });return reply(name, params, options); },
  });
  const selected = source.slice(source.indexOf('function selectedBroadcast('), source.indexOf('function renderAudience('));
  const pages = source.slice(source.indexOf('function paintSessionPage('), source.indexOf('// ---------- 5 推流质量'));
  const details = source.slice(source.indexOf('function clearDetailState('), source.indexOf('// ---------- orchestration'));
  vm.runInContext(`${selected}\n${pages}\n${details}`, context);
  return { context, doc, calls, paints, session };
}

test('dialog paging updates the displayed record and keeps range totals independent', async () => {
  let harness;
  harness = dialogHarness(async (name, params) => name === 'sessions'
    ? { items: params.cursor ? [harness.session('002', 2)] : [harness.session('001')], next_cursor: params.cursor ? null : 'page-2' }
    : { ts: [], marker: params.session });
  const { context, doc, calls } = harness;
  context.syncDetailButton();
  assert.equal(doc.getElementById('analytics-aud-detail').hidden, false, 'aggregate view retains access to records');
  context.openBroadcast(null);
  await tick();
  assert.equal(doc.getElementById('analytics-detail-records').value, 'broadcast-001');
  assert.match(doc.getElementById('analytics-detail-body').textContent, /示例频道 001/);
  await context.loadSessionPage('next');
  await tick();
  assert.equal(doc.getElementById('analytics-detail-records').value, 'broadcast-002');
  assert.match(doc.getElementById('analytics-detail-body').textContent, /示例频道 002/);
  assert.doesNotMatch(doc.getElementById('analytics-detail-body').textContent, /示例频道 001/);
  assert.match(doc.getElementById('analytics-session-page-note').textContent, /第 2 页/);
  assert.equal(doc.getElementById('analytics-session-next').disabled, true);
  assert.equal(context.view.summary.kpis.live_secs, 12345);
  const query = calls.find(call => call.name === 'sessions').params;
  assert.equal(query.limit, 50);
  assert.equal(query.cursor, 'page-2');
  assert.equal(query.scope, 'ny');
  await context.loadSessionPage('previous');
  assert.equal(doc.getElementById('analytics-detail-records').value, 'broadcast-001');
  assert.equal(doc.getElementById('analytics-session-prev').disabled, true);
});

test('failed, empty and missing-node dialog pages keep honest accepted state', async () => {
  let mode = 'failure';
  const { context, doc, session } = dialogHarness(async name => {
    if (name !== 'sessions') return { ts: [] };
    if (mode === 'failure') throw new Error('offline');
    return { items: mode === 'empty' ? [] : [session('002')], next_cursor: 'page-3', missing_nodes: mode === 'missing' ? [{ node_id: 'peer' }] : [] };
  });
  context.openBroadcast(null);
  await context.loadSessionPage('next');
  assert.equal(context.view.sessionsPage.cursor, null);
  assert.equal(doc.getElementById('analytics-detail-records').value, 'broadcast-001');
  assert.match(doc.getElementById('analytics-detail-body').textContent, /示例频道 001/);
  assert.match(doc.getElementById('analytics-session-page-note').textContent, /读取失败/);
  mode = 'empty';
  await context.loadSessionPage('next');
  assert.equal(doc.getElementById('analytics-detail-records').disabled, true);
  assert.match(doc.getElementById('analytics-detail-body').textContent, /本页没有转播记录/);
  assert.equal(doc.getElementById('analytics-session-prev').disabled, false);
  context.clearDetailState();
  doc.getElementById('analytics-detail').open = false;
  context.syncDetailButton();
  assert.equal(doc.getElementById('analytics-aud-detail').hidden, false);
  context.openBroadcast(null);
  assert.equal(doc.getElementById('analytics-session-prev').disabled, false);
  mode = 'missing';
  await context.loadSessionPage('next');
  assert.equal(doc.getElementById('analytics-session-next').disabled, true);
  assert.match(doc.getElementById('analytics-session-page-note').textContent, /部分节点缺失/);
});

test('closed dialog and newer record selection reject late page and stats responses', async () => {
  const page = deferred();
  const oldStats = deferred();
  const harness = dialogHarness(async (name, params) => name === 'sessions' ? page.promise
    : params.session === '001' ? oldStats.promise : { ts: [NOW], marker: 'current record' });
  const { context, doc, session } = harness;
  context.view.sessions.push(session('002', 2));
  context.openBroadcast(null);
  context.detailState.id = 'broadcast-002';
  context.renderRangeDetail();
  await tick();
  oldStats.resolve({ ts: [NOW], marker: 'obsolete record' });
  await tick();
  assert.match(doc.getElementById('analytics-detail-body').textContent, /current record/);
  assert.doesNotMatch(doc.getElementById('analytics-detail-body').textContent, /obsolete record/);
  const loading = context.loadSessionPage('next');
  const signal = harness.calls.find(call => call.name === 'sessions').options.signal;
  doc.getElementById('analytics-detail').open = false;
  context.clearDetailState();
  assert.equal(signal.aborted, true);
  page.resolve({ items: [session('003', 3)], next_cursor: null });
  await loading;
  assert.equal(context.view.sessionsPage.cursor, null);
  assert.equal(context.view.sessions[0].id, '001');
  assert.equal(doc.getElementById('analytics-detail').open, false);
});

test('detached record lookup hides the range navigator and cannot reopen after close', async () => {
  const pending = deferred();
  const { context, doc, session } = dialogHarness(async name => name === 'sessions' ? pending.promise : { ts: [] });
  context.openSessionDetail('outside');
  assert.equal(doc.getElementById('analytics-detail-navigation').hidden, true);
  assert.equal(doc.getElementById('analytics-detail-pagination').hidden, true);
  doc.getElementById('analytics-detail').open = false;
  context.clearDetailState();
  pending.resolve({ items: [session('outside')] });
  await tick();
  assert.equal(doc.getElementById('analytics-detail').open, false);
  assert.doesNotMatch(doc.getElementById('analytics-detail-body').textContent, /示例频道 outside/);
});

test('an aborted older page cannot settle the busy state of a reopened dialog', async () => {
  const oldPage = deferred();
  const newPage = deferred();
  let pages = 0;
  const { context, doc, session } = dialogHarness(async name => name === 'sessions'
    ? (++pages === 1 ? oldPage.promise : newPage.promise) : { ts: [] });
  context.openBroadcast(null);
  const oldRequest = context.loadSessionPage('next');
  doc.getElementById('analytics-detail').open = false;
  context.clearDetailState();
  context.openBroadcast(null);
  const newRequest = context.loadSessionPage('next');
  oldPage.reject(Object.assign(new Error('old aborted request'), { name: 'AbortError' }));
  await oldRequest;
  assert.equal(context.view.sessionsPage.loading, true);
  assert.equal(doc.getElementById('analytics-session-next').disabled, true);
  newPage.resolve({ items: [session('002')], next_cursor: null });
  await newRequest;
  assert.equal(context.view.sessionsPage.loading, false);
  assert.equal(doc.getElementById('analytics-detail-records').value, 'broadcast-002');
});

test('node availability uses recorded coverage and leaves zero or unknown coverage empty', () => {
  const nodeSource = source.slice(source.indexOf('function renderNodes('), source.indexOf('// ---------- 9 最近事件'));
  const rendered = [];
  const element = (tag, className = '', textContent = '') => ({
    tag, className, textContent, dataset: {}, children: [],
    append(...children) { this.children.push(...children); },
    replaceChildren(...children) { this.children = children; },
  });
  const nodes = [
    { node_id: 'known', node_observed_secs: 1200, down_secs: 120 },
    { node_id: 'zero', node_observed_secs: 0, down_secs: 0 },
    { node_id: 'older-peer', down_secs: 0 },
    { node_id: 'unknown-down', node_observed_secs: 1200, down_secs: null },
  ];
  vm.runInNewContext(`${nodeSource}\nrenderNodes(summary);`, {
    ...format, summary: { per_node: nodes },
    view: { status: { cluster_nodes: nodes.map(n => n.node_id) }, range: { from: 0, to: 7 * 86400 } },
    prefs: { scope: '' }, moduleEl: () => ({}), $: () => element('select'), el: element,
    Option: function (name, value) { return { name, value }; },
    setBody: (_name, body) => rendered.push(body), markLoaded() {},
    // The signature guard is a plain "did the payload move" predicate; every
    // paint here is meant to land, so the double always says changed.
    paintChanged: () => true,
  });
  const rows = rendered[0].children[0].children[1].children;
  assert.deepEqual(rows.map(row => row.children[2].textContent), [format.formatPercent(0.9), format.DASH, format.DASH, format.DASH]);
});

test('the real uPlot options draw isolated retained samples without joining gaps', () => {
  const optionsSource = chartSource.slice(chartSource.indexOf('function uplotOptions('), chartSource.indexOf('\nfunction mountChart('));
  const options = vm.runInNewContext(`${optionsSource}\nuplotOptions([{ label: '码率', tone: '--brand' }], 600, 600)`, {
    ...format, DAY: 86400, cssVar: () => '#00aa00', mix: x => x,
  });
  const data = [[0, 10, 20, 30, 40, 50, 60, 70], [null, 17, null, null, 29, null, 8, 9]];
  const series = options.series[1];
  assert.equal(series.spanGaps, false);
  assert.deepEqual(series.points.filter({ data }, 1), [1, 4]);
  assert.equal(series.points.size, 4);
  assert.equal(series.points.fill, '#00aa00');
  assert.equal(format.isolatedPointIndices([null, null]), null);
});

// Run the real orchestration and real request client. Rendering is observed
// at the DOM boundary, so a correct helper alone cannot hide skipped routes
// or an obsolete refresh painting the page.
function refreshHarness(getJson, statusScope = '', range = { from: NOW - 600, to: NOW, preset: 'custom' }) {
  const painted = { notices: [], errors: [], summaries: [], sessions: [], stats: [], events: [] };
  const elements = new Map();
  const element = id => {
    if (!elements.has(id)) elements.set(id, {
      disabled: false, textContent: '', dataset: {}, clientWidth: 800,
      querySelector() { return null; }, append() {}, replaceChildren() {},
    });
    return elements.get(id);
  };
  const ctx = vm.createContext({
    ...format, calendarRangeLabel, AbortController, createHistoryClient, historyStateNotice, localHistoryScope, recorderNotes,
    mounted: true, generation: 0, refreshController: null, eventsController: null, sessionPageController: null, detailState: null, analyticsSection: 'relay',
    historyClient: createHistoryClient(getJson), prefs: { scope: statusScope, quality: 'range' },
    view: { sessions: [], stats: null },
    // R3: a push only marks the view stale and the deferred cue needs a timer;
    // both stay inert here so a round is observed through its routes alone.
    historyStale: false, paintStale() {}, PENDING_CUE_MS: 400,
    setTimeout: () => 0, clearTimeout() {},
    NotSupported: class NotSupported extends Error {}, NOT_SUPPORTED: 'unsupported',
    $: element, bodyOf: element,
    el: () => ({ dataset: {}, setAttribute() {} }),
    resolvedRange: () => range,
    roundedRange: r => ({ from: r.from, to: r.to }),
    scopeParam: () => statusScope ? { scope: statusScope } : {},
    eventParams: r => ({ from: r.from, to: r.to, ...(statusScope ? { scope: statusScope } : {}) }),
    setLoading() {}, restoreOrder() {},
    paintChanged: () => true, setPending() {}, clearPending() {},
    showNotice: (text, tone) => { painted.notices.push({ text, tone }); },
    applyMissing: missing => { painted.missing = missing; },
    setError: (key, error) => { painted.errors.push({ key, message: error.message }); },
    emptyAll: text => { painted.empty = text; },
    renderKpis: summary => { painted.summaries.push(summary); }, renderRetention() {},
    failSessionPage() { ctx.view.sessionsPage = { previous: [], error: '场次暂不可用', loading: false }; },
    renderHours() {}, renderReliability() {}, renderCalendar() {}, renderNodes() {}, paintSessionPage() {}, syncDetailButton() {}, renderRangeDetail() {},
    renderStrips: sessions => { painted.sessions.push(sessions); },
    // paintSessions paints both panels; a missing stub here is a hole the round
    // no longer swallows, so it must exist even though this suite watches the
    // strip alone.
    renderDurationRank() {},
    renderAudience: stats => { painted.stats.push(stats); },
    renderQualityRange() {},
    renderEvents: data => { painted.events.push(data); },
    errorText: error => error.message,
  });
  vm.runInContext(`${retentionSource}\n${historySource}\n${refreshSource}\nglobalThis.refresh = refresh;`, ctx);
  return { ctx, painted, elements, refresh: ctx.refresh };
}

const peerData = {
  summary: { kpis: { live_secs: 600 }, coverage: { from: NOW - 600 }, missing_nodes: [] },
  sessions: { items: [{ id: 'ny:boot:1', node: 'ny', started_at: NOW - 600 }], missing_nodes: [] },
  stats: { ts: [NOW - 100], series: { bitrate: { mean: [456] } }, missing_nodes: [] },
  events: { items: [], missing_nodes: [] },
};

test('a late summary repaint cannot erase a failed stats revalidation notice', async () => {
  let clock=0;
  let failing=false;
  const summary=deferred();
  const getJson=async path=>{
    const route=new URL(path,'http://test').pathname.split('/').pop();
    if(route==='status')return {data:{enabled:true,node_id:'local',writer:{state:'running'}}};
    if(failing&&route==='stats')throw new Error('stats offline');
    if(failing&&route==='summary')return summary.promise;
    return {data:peerData[route]};
  };
  const harness=refreshHarness(getJson);
  harness.ctx.historyClient=createHistoryClient(getJson,{now:()=>clock});
  const presentation=presentationHarness();
  presentation.context.view=harness.ctx.view;
  presentation.context.prefs=harness.ctx.prefs;
  for(const name of ['setError','setPending','clearPending'])harness.ctx[name]=presentation.context[name];
  harness.ctx.bodyOf=presentation.node;
  const chart=new presentation.Element('figure','','audience chart');
  harness.ctx.renderAudience=()=>{
    presentation.context.setBody('audience',chart);
    presentation.context.markLoaded('audience');
  };
  await harness.refresh();
  clock=31000;failing=true;
  const pending=harness.refresh();
  await tick();await tick();
  assert.match(presentation.node('audience').textContent,/刷新失败，显示缓存数据/);
  summary.resolve({data:peerData.summary});
  await pending;
  assert.equal(presentation.node('audience').children[0],chart);
  assert.match(presentation.node('audience').textContent,/刷新失败，显示缓存数据/);
  assert.equal(presentation.node('audience').attributes['aria-busy'],'false');
  assert.equal(presentation.node('audience').children[1].children[1].className,'btn-secondary compact-btn analytics-module-retry');
  assert.equal(harness.elements.get('analytics-refresh-btn').disabled,false);
});

test('same-range refresh retains an open records dialog page and selection', async () => {
  const requests = [];
  const harness = refreshHarness(async path => {
    const url = new URL(path, 'http://test');
    const route = url.pathname.split('/').pop();
    requests.push(url);
    if (route === 'status') return { data: { enabled: true, node_id: 'local', writer: { state: 'running' } } };
    return { data: route === 'sessions' ? { ...peerData.sessions, next_cursor: 'page-3' } : peerData[route] };
  });
  await harness.refresh();
  harness.ctx.view.sessionsPage = { cursor: 'page-2', previous: [null], next: 'page-3', loading: false, missing: false, error: '' };
  harness.ctx.detailState = { mode: 'range', key: format.rangeKey(harness.ctx.view.range), scope: '', id: 'selected-broadcast' };
  await harness.refresh({ force: true });
  const query = requests.filter(url => url.pathname.endsWith('/sessions')).at(-1).searchParams;
  assert.equal(query.get('cursor'), 'page-2');
  assert.equal(harness.ctx.view.sessionsPage.cursor, 'page-2');
  assert.equal(harness.ctx.view.sessionsPage.previous.length, 1);
  assert.equal(harness.ctx.detailState.id, 'selected-broadcast');
});

test('failed same-range refresh keeps the dialog accepted page and back stack', async () => {
  let failing = false;
  const harness = refreshHarness(async path => {
    const route = new URL(path, 'http://test').pathname.split('/').pop();
    if (route === 'status') return { data: { enabled: true, node_id: 'local', writer: { state: 'running' } } };
    if (route === 'sessions' && failing) throw new Error('page refresh offline');
    return { data: peerData[route] };
  });
  await harness.refresh();
  const acceptedRows = harness.ctx.view.sessions;
  harness.ctx.view.sessionsPage = { cursor: 'page-2', previous: [null], next: 'page-3', loading: false, missing: false, error: '' };
  harness.ctx.detailState = { mode: 'range', key: format.rangeKey(harness.ctx.view.range), scope: '', id: 'selected-broadcast' };
  const failSource = source.slice(source.indexOf('function failSessionPage('), source.indexOf('async function loadSessionPage('));
  vm.runInContext(failSource, harness.ctx);
  failing = true;
  await harness.refresh({ force: true });
  assert.equal(harness.ctx.view.sessions, acceptedRows);
  assert.equal(harness.ctx.view.sessionsPage.cursor, 'page-2');
  assert.equal(harness.ctx.view.sessionsPage.previous.length, 1);
  assert.equal(harness.ctx.view.sessionsPage.loading, false);
  assert.match(harness.ctx.view.sessionsPage.error, /显示缓存记录/);
  assert.equal(harness.ctx.detailState.id, 'selected-broadcast');
});

test('failed sessions settle both the audience dependency and pagination, then recover', async () => {
  let failing=true;
  const harness=refreshHarness(async path=>{
    const route=new URL(path,'http://test').pathname.split('/').pop();
    if(route==='status')return {data:{enabled:true,node_id:'local',writer:{state:'running'}}};
    if(route==='sessions'&&failing)throw new Error('sessions offline');
    return {data:peerData[route]};
  });
  await harness.refresh();
  assert.ok(harness.painted.errors.some(error=>error.key==='audience'&&error.message==='sessions offline'));
  assert.equal(harness.ctx.view.sessionsPage.loading,false);
  assert.match(harness.ctx.view.sessionsPage.error,/场次暂不可用/);
  failing=false;
  await harness.refresh({force:true});
  assert.equal(harness.ctx.view.sessionsPage.error,'');
  assert.equal(harness.ctx.view.sessions.length,1);
});

test('empty or disabled local status never hides populated cluster and remote history', async () => {
  for (const scope of ['', 'ny']) for (const enabled of [true, false]) {
    const routes = [];
    let active = 0, peak = 0;
    const harness = refreshHarness(async path => {
      const route = new URL(path, 'http://test').pathname.split('/').pop();
      routes.push(route);
      peak = Math.max(peak, ++active);
      if (active > 2) throw busy();
      await tick();
      active--;
      return { data: route === 'status'
        ? { enabled, oldest_at: null, recording_since: null, node_id: 'jp', cluster_nodes: ['jp', 'ny'], writer: { state: enabled ? 'running' : 'stopped' } }
        : peerData[route] };
    }, scope);
    await harness.refresh();
    assert.deepEqual(routes.sort(), ['events', 'sessions', 'stats', 'status', 'summary']);
    assert.equal(peak, 2);
    assert.equal(harness.painted.summaries.at(-1).kpis.live_secs, 600);
    assert.equal(harness.painted.sessions.at(-1)[0].id, 'ny:boot:1');
    assert.equal(harness.painted.stats.at(-1).series.bitrate.mean[0], 456);
    assert.equal(harness.painted.empty, undefined);
    assert.deepEqual(harness.painted.errors, []);
    assert.ok(!harness.painted.notices.some(n => /开始记录|统计已关闭/.test(n.text)));
  }
});

test('local disabled and failed-writer states do not invent a recording start', async () => {
  for (const [enabled, state, expected] of [[false, 'stopped', /统计已关闭/], [true, 'error', /记录已暂停/], [true, 'running', /暂无历史数据/]]) {
    const harness = refreshHarness(async path => {
      const route = new URL(path, 'http://test').pathname.split('/').pop();
      return { data: route === 'status'
        ? { enabled, oldest_at: null, recording_since: null, node_id: 'jp', cluster_nodes: ['jp'], writer: { state } }
        : { items: [], kpis: {}, coverage: {}, series: {}, missing_nodes: [] } };
    }, 'local');
    await harness.refresh();
    assert.match(harness.painted.notices.at(-1).text, expected);
    assert.ok(!harness.painted.notices.some(n => /从.*开始记录/.test(n.text)));
  }
});

test('the coverage header keeps shorter local and longer peer archives distinct from the selected range', async () => {
  const range = { from: NOW - 730 * 86400, to: NOW, preset: '2y' };
  for (const [scope, oldest] of [['local', NOW - 21 * 86400], ['ny', NOW - 729 * 86400]]) {
    const harness = refreshHarness(async path => {
      const route = new URL(path, 'http://test').pathname.split('/').pop();
      return { data: route === 'status'
        ? { enabled: true, oldest_at: NOW - 21 * 86400, node_id: 'jp', cluster_nodes: ['jp', 'ny'], writer: { state: 'running' } }
        : route === 'summary' ? { ...peerData.summary, coverage: { from: oldest } } : peerData[route] };
    }, scope, range);
    await harness.refresh();
    assert.equal(harness.elements.get('analytics-coverage').textContent, `现存覆盖：${calendarRangeLabel(oldest, NOW)} ${format.formatOffset()} · ${scope}`);
    assert.equal(harness.elements.get('analytics-range-label').textContent, `所选范围：${calendarRangeLabel(range.from, range.to)}`);
    assert.deepEqual(harness.painted.errors, []);
  }
});

test('an accepted truncated summary names the partial chart and keeps range totals unchanged', async () => {
  let truncated = true;
  const harness = refreshHarness(async path => {
    const route = new URL(path, 'http://test').pathname.split('/').pop();
    return { data: route === 'status'
      ? { enabled: true, oldest_at: NOW - 600, node_id: 'jp', writer: { state: 'running' } }
      : route === 'summary' ? { ...peerData.summary, buckets_truncated: truncated } : peerData[route] };
  });
  await harness.refresh();
  const notice = harness.elements.get('analytics-partial-notice');
  assert.equal(notice.hidden, false);
  assert.match(notice.textContent, /推流时长图仅展示部分时间桶/);
  assert.match(notice.textContent, /范围累计仍按完整所选范围统计/);
  assert.equal(harness.painted.summaries.at(-1).kpis.live_secs, 600);
  truncated = false;
  await harness.refresh({ force: true });
  assert.equal(notice.hidden, true);
  assert.equal(notice.textContent, '');
  assert.equal(harness.painted.summaries.at(-1).kpis.live_secs, 600);
  assert.deepEqual(harness.painted.errors, []);
});

test('a superseded real refresh cannot paint old data or oversubscribe the server', async () => {
  const blocked = deferred();
  let active = 0, peak = 0, round = 1;
  const harness = refreshHarness(async path => {
    const route = new URL(path, 'http://test').pathname.split('/').pop();
    const startedRound = round;
    peak = Math.max(peak, ++active);
    if (route !== 'status' && startedRound === 1) await blocked.promise;
    active--;
    return { data: route === 'status'
      ? { enabled: true, oldest_at: null, node_id: 'jp', cluster_nodes: ['jp', 'ny'], writer: { state: 'running' } }
      : { ...peerData[route], round: startedRound } };
  });
  const old = harness.refresh();
  await tick();
  round = 2;
  const current = harness.refresh({ force: true });
  blocked.resolve();
  await Promise.all([old, current]);
  assert.equal(peak, 2);
  assert.ok(harness.painted.summaries.every(data => data.round === 2));
  assert.ok(harness.painted.events.every(data => data.round === 2));
  assert.deepEqual(harness.painted.errors, []);
});
