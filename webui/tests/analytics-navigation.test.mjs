import test from 'node:test';
import assert from 'node:assert/strict';
import { createAnalyticsLoader, usageNavigationTarget } from '../src/js/analytics-loader.js';
import { createUsageData } from '../src/js/analytics-usage-data.js';
import { createHistoryClient } from '../src/js/analytics-history.js';
import { usageRoute } from '../mock/usage-fixtures.mjs';

const NOW = 1800000000;
const target = { batchId: 'lb_0123456789abcdef', from: NOW - 3600, to: NOW, scope: 'cluster' };
const deferred = () => {
  let resolve;
  const promise = new Promise(done => { resolve = done; });
  return { promise, resolve };
};

test('batch navigation accepts bounded canonical identifiers and UTC-second ranges only', () => {
  assert.deepEqual(usageNavigationTarget(target, NOW), { batch_id: target.batchId, from: target.from, to: target.to, scope: 'cluster' });
  assert.deepEqual(usageNavigationTarget({ ...target, scope: undefined }, NOW), { batch_id: target.batchId, from: target.from, to: target.to, scope: 'cluster' });
  assert.ok(usageNavigationTarget({ ...target, batchId: `lb_${'a'.repeat(64)}`, from: NOW - 730 * 86400 }, NOW));
  assert.ok(usageNavigationTarget({ ...target, from: NOW - 731 * 86400, to: NOW - 730 * 86400 }, NOW), 'batch navigation bounds span, not age');
  assert.ok(usageNavigationTarget({ ...target, to: NOW + 1 }, NOW));
  assert.ok(usageNavigationTarget({ ...target, to: NOW + 60 }, NOW));
  for (const patch of [
    { batchId: '' }, { batchId: 'x'.repeat(129) }, { batchId: 'batch&scene=admin' }, { batchId: 'batch/../../' },
    { batchId: '批次' }, { batchId: 'batch\n' }, { scope: 'other-node' }, { scope: 'local' },
    { from: -1 }, { from: NOW }, { from: NOW + 1 }, { from: NOW - 730 * 86400 - 1 },
    { to: NOW + 61 }, { to: NOW * 1000 }, { from: String(NOW - 100) }, { from: NOW - .5 },
  ]) assert.equal(usageNavigationTarget({ ...target, ...patch }, NOW), null, JSON.stringify(patch));
  assert.equal(usageNavigationTarget(null, NOW), null);
  assert.equal(usageNavigationTarget([], NOW), null);
});

test('batch navigation copies an allowlisted target and drops arbitrary query fields', () => {
  const detail = { ...target, scene: 'bili_room', display_group: 'vision', provider_id: 'injected', limit: 100, cursor: 'old', id: 'unrelated' };
  const normalized = usageNavigationTarget(detail, NOW);
  assert.deepEqual(Object.keys(normalized).sort(), ['batch_id', 'from', 'scope', 'to']);
  detail.batchId = 'changed';
  assert.equal(normalized.batch_id, target.batchId);
});

test('pending batch navigation mounts the lazy module once with the latest exact batch', async () => {
  const imported = deferred();
  const calls = [];
  let imports = 0;
  const view = {};
  const loader = createAnalyticsLoader({ importer: () => { imports++; return imported.promise; }, getView: () => view, deps: {}, reload() {}, isActive: () => true });
  const first = { ...target, to: 100, from: 1, batchId: 'batch-first' };
  const latest = { ...first, batchId: 'batch-latest' };
  assert.equal(loader.queueUsageTarget(first), true);
  const mounting = loader.mount();
  assert.equal(loader.queueUsageTarget(latest), true);
  assert.equal(loader.mount(), mounting);
  imported.resolve({ mountAnalytics: (...args) => calls.push(args) });
  await mounting;
  assert.equal(imports, 1);
  assert.equal(calls.length, 1);
  assert.equal(calls[0][0], view);
  assert.deepEqual(calls[0][2], { batch_id: 'batch-latest', from: 1, to: 100, scope: 'cluster' });
  await loader.mount();
  assert.equal(calls[1][2], null);
});

test('leaving during lazy loading discards queued navigation without painting a hidden view', async () => {
  const imported = deferred();
  let active = true;
  const calls = [];
  const loader = createAnalyticsLoader({ importer: () => imported.promise, getView: () => ({}), deps: {}, reload() {}, isActive: () => active });
  loader.queueUsageTarget({ ...target, from: 1, to: 100 });
  const mounting = loader.mount();
  active = false;
  loader.unmount();
  imported.resolve({ mountAnalytics: (...args) => calls.push(args) });
  assert.equal(await mounting, null);
  assert.equal(calls.length, 0);
  active = true;
  await loader.mount();
  assert.equal(calls[0][2], null);
});

test('generic usage entry selects the lazy workspace without inventing a batch query', async () => {
  const calls=[];
  let imports=0;
  const loader=createAnalyticsLoader({importer:async()=>{imports++;return {mountAnalytics:(...args)=>calls.push(args)};},getView:()=>({}),deps:{},reload(){}});
  assert.equal(loader.queueUsageTarget({ ...target, from: 1, to: 100 }),true);
  assert.equal(loader.queueWorkspace('unknown'),false);
  assert.equal(loader.queueWorkspace('usage'),true);
  assert.equal(imports,0);
  await loader.mount();
  assert.equal(imports,1);
  assert.equal(calls[0][2],null);
  assert.equal(calls[0][3],'usage');
  await loader.mount();
  assert.equal(calls[1][3],null);
  assert.equal(usageNavigationTarget({}),null);
});

test('invalid navigation does not import the analytics module or replace queued valid state', async () => {
  let imports = 0;
  let mountedTarget;
  const loader = createAnalyticsLoader({ importer: async () => { imports++; return { mountAnalytics(view, deps, received) { mountedTarget = received; } }; }, getView: () => ({}), deps: {}, reload() {} });
  assert.equal(loader.queueUsageTarget({ ...target, from: 1, to: 100 }), true);
  assert.equal(loader.queueUsageTarget({ ...target, batchId: '<invalid>' }), false);
  assert.equal(imports, 0);
  await loader.mount();
  assert.equal(mountedTarget.batch_id, target.batchId);
});

test('batch receiver summary and request list share one filtered query and clear without leftovers', async () => {
  const urls = [];
  let active = 0, peak = 0;
  const client = createHistoryClient(async path => {
    peak = Math.max(peak, ++active);
    urls.push(path);
    await new Promise(resolve => setImmediate(resolve));
    active--;
    const url = new URL(path, 'http://local');
    return { data: url.pathname.endsWith('/status') ? {} : usageRoute(url.pathname, url.searchParams, 'populated', value => value, NOW)[1] };
  });
  const store = createUsageData({ historyClient: client, isVisible: () => true, paint() {} });
  const linked = usageNavigationTarget({ batchId: 'example-learning-batch', from: NOW - 86400, to: NOW, scope: 'cluster', scene: 'bili_room' }, NOW);
  await store.refresh({ ...linked, limit: 25, tz_offset_min: 480 });
  assert.equal(peak, 2);
  assert.equal(store.state.summary.query.batch_id, 'example-learning-batch');
  assert.ok(store.state.requests.items.length > 0);
  assert.ok(store.state.requests.items.every(row => row.started.attribution.batch_id === 'example-learning-batch'));
  assert.equal(store.state.summary.totals.attempts, store.state.requests.items.length);
  assert.ok(urls.filter(path => path.includes('ai-usage')).every(path => path.includes('batch_id=example-learning-batch') && !path.includes('scene=')));
  await store.refresh({ from: linked.from, to: linked.to, limit: 25, tz_offset_min: 480 });
  assert.equal(store.state.summary.query.batch_id, undefined);
  assert.ok(store.state.requests.items.some(row => row.started.attribution.batch_id === null));
});
