import test from 'node:test';
import assert from 'node:assert/strict';
import {
  compactTokens, exactTokens, purposeOf, purposeName, protocolName, modelPair, parseModelPair, modelSettingsTarget, summaryMetrics, activityCounts, trendRows, purposeRows,
  contextHealth, operationRows, operationSummary, contextSources, omissionRows, cacheInfo, coverageNotes,
  contextQuery, cursorValue, queryMatches,
} from '../src/js/analytics-usage-format.js';
import { createUsageData } from '../src/js/analytics-usage-data.js';
import { createHistoryClient } from '../src/js/analytics-history.js';
import { usageFixtures, usageRoute, usageTotals } from '../mock/usage-fixtures.mjs';

const NOW = 1_800_000_000;
const query = { from: NOW - 86400, to: NOW, tz_offset_min: 480, limit: 25 };
const fixtures = usageFixtures(NOW);
const byId = id => structuredClone(fixtures.find(row => row.attempt_id === `local:1:${id}`));
const tick = () => new Promise(resolve => setImmediate(resolve));
const deferred = () => {
  let resolve, reject;
  const promise = new Promise((success, failure) => { resolve = success; reject = failure; });
  return { promise, resolve, reject };
};
const response = (name, params, mode = 'populated') => usageRoute(`/api/history/${name}`, new URLSearchParams(params), mode, data => ({ data }), NOW)[1].data;

test('nullable Token values distinguish unknown, explicit zero and SI abbreviations', () => {
  assert.equal(exactTokens(null), '未知');
  assert.equal(exactTokens(undefined), '未知');
  assert.equal(exactTokens(0), '0');
  assert.equal(compactTokens(null), '—');
  assert.equal(compactTokens(1000000), '1M');
  assert.equal(compactTokens(32000), '32K');
});

test('reply category follows actual scene regardless of linked community memory', () => {
  const row = byId('10010');
  row.started.attribution.scene = 'bili_room';
  row.started.attribution.memory_domain_ref = 'qq-community';
  assert.equal(purposeOf(row), 'danmaku');
  row.started.attribution.purpose = 'vision';
  assert.equal(purposeOf(row), 'vision');
  row.started.attribution.purpose = 'reply';
  row.started.attribution.scene = 'qq_direct';
  assert.equal(purposeOf(row), 'chat');
});

test('provider-model identity preserves duplicate model names and separator characters', () => {
  const pair = { provider_id: 'a/b', model_id: 'model:one/二' };
  assert.deepEqual(parseModelPair(modelPair(pair)), pair);
  assert.notEqual(modelPair(pair), modelPair({ ...pair, provider_id: 'other' }));
  assert.deepEqual(parseModelPair('broken'), {});
  assert.deepEqual(parseModelPair('[1,2]'), {});
});

test('total-only responses remain in totals and unallocated trend with coverage', () => {
  const totals = usageTotals([byId('10001'), byId('10002'), byId('10003')]);
  const metrics = summaryMetrics(totals);
  assert.equal(totals.total_tokens, 2345);
  assert.equal(totals.unallocated_tokens, 2345);
  assert.equal(metrics[0].value, '2.3K');
  assert.equal(metrics[0].detail, '2 / 3 次有总量回执');
  assert.equal(metrics[1].value, '0');
  assert.equal(metrics[1].detail, '1 / 3 次已知输入');
  const [row] = trendRows({ buckets: [{ at: NOW, totals }] });
  assert.equal(row.input + row.output + row.unallocated, row.total);
  assert.equal(row.unknown, 1);
});

test('no measured totals and no records do not claim zero tokens', () => {
  assert.equal(summaryMetrics(usageTotals([byId('10002')]))[0].value, '—');
  assert.equal(summaryMetrics(usageTotals([]))[0].value, '—');
  assert.equal(summaryMetrics(usageTotals([]))[3].value, '0');
  const rows = purposeRows({ purposes: [] });
  assert.equal(rows.length, 11);
  assert.equal(rows.find(row => row.key === 'learning').totals, null);
});

test('business activity counts are distinct per node and stay separate from attempts', () => {
  const operation = response('ai-usage', { ...query, operation_id: 'example-growth' });
  assert.equal(operation.totals.attempts, 3);
  assert.deepEqual(activityCounts(operation), { operations: 1, batches: 0, basis: '按节点分别去重' });
  const batch = response('ai-usage', { ...query, batch_id: 'example-learning-batch' });
  assert.equal(activityCounts(batch).batches, 2, 'same batch on local and tokyo nodes counts two executions');
  const local = response('ai-usage', { ...query, batch_id: 'example-learning-batch', scope: 'local' });
  assert.equal(activityCounts(local).batches, 1);
  assert.equal(activityCounts({ operation_count: 9, batch_count: 4 }).operations, null, 'missing basis does not invent a global distinct count');
  assert.deepEqual(activityCounts({ activity_count_basis: 'per_node', operation_count: 0, batch_count: 0 }), { operations: 0, batches: 0, basis: '按节点分别去重' });
});

test('empty purpose categories use explicit current-version instrumentation capabilities', () => {
  const rows = purposeRows({ purposes: [], instrumented_purposes: ['reply', 'memory'] });
  assert.equal(rows.find(row => row.key === 'chat').emptyLabel, '无调用');
  assert.equal(rows.find(row => row.key === 'danmaku').emptyLabel, '无调用');
  assert.equal(rows.find(row => row.key === 'learning').emptyLabel, '待接入');
  assert.equal(purposeRows({ purposes: [] }).find(row => row.key === 'learning').emptyLabel, '未记录');
  assert.equal(purposeRows({ purposes: [], instrumented_purposes: ['learning'] }).find(row => row.key === 'learning').emptyLabel, '无调用');
});

test('separate judge model settings use their dedicated navigation event', () => {
  const judge = modelSettingsTarget(byId('10006'));
  assert.equal(judge.event, 'bilistream:open-judge-settings');
  assert.equal(judge.label, '查看接话判定设置');
  assert.deepEqual(judge.detail, { returnTo: 'analytics' });
  const regular = modelSettingsTarget(byId('10012'));
  assert.equal(regular.event, 'bilistream:open-model-editor');
  assert.deepEqual(regular.detail, { providerId: 'p1', modelId: 'deepseek-flash', returnTo: 'analytics' });
});

test('生图规划和图片生成显示独立用途，并导航至各自设置', () => {
  const row = byId('10012');
  row.started.attribution.purpose = 'image_plan';
  assert.equal(purposeName(purposeOf(row)), '生图规划');
  assert.deepEqual(modelSettingsTarget(row), { event: 'bilistream:open-model-editor', label: '查看生图规划线路', detail: { role: 'planner', returnTo: 'analytics' } });
  row.started.attribution.purpose = 'image_generation';
  row.started.model.protocol = 'images';
  assert.equal(purposeName(purposeOf(row)), '图片生成');
  assert.equal(protocolName(row.started.model.protocol), 'Images API');
  assert.deepEqual(modelSettingsTarget(row), { event: 'bilistream:open-model-editor', label: '查看图片生成设置', detail: { role: 'image_generation', returnTo: 'analytics' } });
  assert.equal(contextHealth(row).ratio, null);
  assert.match(contextHealth(row).reason, /不使用文字上下文窗口/);
  const categories = purposeRows({ purposes: [], instrumented_purposes: ['image_plan', 'image_generation'] });
  assert.equal(categories.find(item => item.key === 'image_generation').emptyLabel, '无调用');
});

test('fixture images separate planning from one image request and preserve unknown usage', () => {
  const planned = response('ai-usage/requests', { ...query, display_group: 'image_plan' });
  const generated = response('ai-usage/requests', { ...query, display_group: 'image_generation' });
  assert.equal(planned.items.length, 1); assert.equal(generated.items.length, 1);
  assert.equal(planned.items[0].started.attribution.operation_id, generated.items[0].started.attribution.operation_id);
  assert.equal(generated.items[0].started.model.protocol, 'images');
  assert.equal(generated.items[0].usage.total_tokens, null);
  assert.equal(generated.items[0].usage.state, 'missing');
  const totals = response('ai-usage', { ...query, display_group: 'image_generation' });
  assert.equal(totals.totals.unknown_total_attempts, 1);
  assert.equal(totals.totals.known_total_attempts, 0);
  assert.ok(totals.instrumented_purposes.includes('image_plan'));
  assert.ok(totals.instrumented_purposes.includes('image_generation'));
});

test('context uses a request window snapshot and preserves signed output headroom', () => {
  const row = byId('10012');
  const health = contextHealth(row);
  assert.equal(health.ratio, 15000 / 32000);
  assert.equal(health.margin, 32000 - 15000 - 8192);
  assert.equal(health.tone, 'ok');
  assert.equal(contextHealth(byId('10007')).margin, -7192);
  assert.equal(contextHealth(byId('10007')).tone, 'danger');
  row.started.context.requested_output_tokens = null;
  assert.equal(contextHealth(row).margin, null);
  assert.equal(contextHealth(row).ratio, 15000 / 32000);
});

test('unknown window, missing input, unsupported protocol or changed actual model never shows healthy', () => {
  for (const id of ['10002', '10004', '10005', '10006']) {
    const health = contextHealth(byId(id));
    assert.equal(health.ratio, null, id);
    assert.equal(health.tone, 'unknown', id);
    assert.ok(health.reason.length > 0, id);
  }
  const row = byId('10003');
  assert.equal(contextHealth(row).ratio, 0);
  row.usage.state = 'invalid';
  assert.equal(contextHealth(row).ratio, null);
});

test('35k cumulative operation input has 46.875% peak occupancy in a 32k window', () => {
  const rows = ['10012', '10010', '10011'].map(byId);
  const summary = operationSummary(rows);
  assert.equal(summary.input, 35000);
  assert.equal(summary.peak, .46875);
  assert.equal(summary.inputKnown, 3);
  assert.deepEqual(operationRows(rows).map(row => row.delta), [null, 4000, 3000]);
});

test('equal-second context attempts use numeric sequence order across decimal digit boundaries', () => {
  const rows = [11, 2, 10].map(sequence => {
    const row = byId('10010');
    row.attempt_id = `local:1:${sequence}`;
    row.started.sequence = sequence;
    row.usage.input_tokens = sequence * 1000;
    return row;
  });
  assert.deepEqual(operationRows(rows).map(row => row.request.started.sequence), [2, 10, 11]);
  assert.deepEqual(operationRows(rows).map(row => row.delta), [null, 8000, 1000]);
});

test('growth comparison breaks across model, protocol, stage and operation changes', () => {
  for (const change of [
    row => { row.started.model.model_id = 'fallback'; },
    row => { row.started.model.provider_id = 'other'; },
    row => { row.started.model.protocol = 'responses'; },
    row => { row.started.attribution.stage = 'fallback'; },
    row => { row.started.attribution.operation_id = 'other-op'; },
  ]) {
    const rows = ['10010', '10011'].map(byId);
    change(rows[1]);
    assert.equal(operationRows(rows)[1].delta, null);
  }
});

test('cache ratios do not subtract cached input from context occupancy', () => {
  const row = byId('10012');
  assert.equal(cacheInfo(row.usage).ratio, .4);
  assert.equal(contextHealth(row).ratio, 15000 / 32000);
  assert.equal(cacheInfo({ input_tokens: 0, cache_read_tokens: 0 }).ratio, null);
  assert.equal(cacheInfo({ input_tokens: 0, cache_read_tokens: 0 }).text, '0 Token');
  assert.equal(cacheInfo({}).text, '未返回缓存用量');
});

test('text composition stays in characters and omission counts remain unknown', () => {
  const row = byId('10008');
  const sources = contextSources(row.started.context);
  assert.equal(sources.reduce((total, source) => total + source.chars, 0), 6200);
  assert.equal(sources[0].label, '人格与规则');
  const omissions = omissionRows(row.started.context);
  assert.equal(omissions[0].detail, '32 项 · 4,600 字符');
  assert.equal(omissions[1].detail, '数量未记录');
  assert.equal(contextHealth(row).tone, 'ok');
  assert.equal(omissions.length, 2, 'low occupancy does not erase actual omissions');
});

test('coverage surfaces missing nodes, disabled local history, loss and retained range', () => {
  const notes = coverageNotes({ partial: true, coverage: { loss_count: 3, retained_from: NOW - 86400 }, missing_nodes: [{ node_id: 'old-node', reason: 'version' }] }, { node_id: 'local', enabled: false }, 'local');
  assert.ok(notes.some(note => note.includes('已关闭')));
  assert.ok(notes.some(note => note.includes('old-node')));
  assert.ok(notes.some(note => note === '3 条历史事件未保存，计量覆盖可能不完整。'));
  assert.ok(notes.some(note => note.includes('不代表全部消耗')));
  assert.ok(notes.some(note => note.includes('现存记录')));
  assert.deepEqual(coverageNotes(null, { enabled: false }, ''), ['本节点记录已关闭，已有历史仍可读取。'], 'recorder metadata explicitly describes only this node');
});

test('context query keeps the exact source and strips unrelated filters', () => {
  const request = byId('10012');
  assert.deepEqual(contextQuery({ ...query, display_group: 'chat', model_id: 'other', scene: 'bili_room', cursor: 'old', batch_id: 'batch' }, request), { from: query.from, to: query.to, tz_offset_min: 480, scope: 'local', id: request.attempt_id });
  assert.equal(cursorValue([123, 'node:1:2']), '123~node:1:2');
});

test('response validation rejects stale query, unexpected facets and unsupported schema', () => {
  const data = { version: 1, query: { ...query, display_group: null } };
  assert.equal(queryMatches(data, query), true);
  assert.equal(queryMatches({ ...data, version: 2 }, query), false);
  assert.equal(queryMatches({ ...data, query: { ...query, to: NOW - 1 } }, query), false);
  assert.equal(queryMatches({ ...data, query: { ...query, scene: 'bili_room' } }, query), false);
});

test('fixture scopes purpose, scene, exact pair, domain and operation before aggregation or paging', () => {
  const summary = response('ai-usage', { ...query, scene: 'bili_room', provider_id: 'p2' });
  const page = response('ai-usage/requests', { ...query, scene: 'bili_room', provider_id: 'p2' });
  assert.ok(summary.totals.attempts > 0);
  assert.ok(page.items.every(row => row.started.attribution.scene === 'bili_room' && row.started.model.provider_id === 'p2'));
  assert.ok(summary.purposes.some(group => group.key === 'judge'));
  assert.ok(summary.purposes.some(group => group.key === 'vision'));
  const context = response('ai-usage/context', contextQuery(query, byId('10012')));
  assert.equal(context.operation.length, 3);
});

test('data controller shares the two-request queue and paginates without duplicate requests', async () => {
  let active = 0, peak = 0;
  const paths = [];
  const client = createHistoryClient(async path => {
    peak = Math.max(peak, ++active);
    paths.push(path);
    await tick();
    active--;
    const url = new URL(path, 'http://local');
    if (url.pathname.endsWith('/status')) return { data: { enabled: true } };
    return { data: usageRoute(url.pathname, url.searchParams, 'populated', value => value, NOW)[1] };
  });
  const store = createUsageData({ historyClient: client, isVisible: () => true, paint: () => {} });
  await store.refresh(query);
  assert.equal(peak, 2);
  assert.equal(store.state.requests.items.length, 25);
  await store.more();
  assert.ok(store.state.requests.items.length > 25);
  assert.equal(new Set(store.state.requests.items.map(row => row.attempt_id)).size, store.state.requests.items.length);
  assert.ok(paths.every(path => !path.includes('ai-usage') || new URL(path, 'http://local').searchParams.get('to') === String(NOW)));
});

test('superseded filters cannot paint late results and hidden views cannot fetch', async () => {
  const calls = [];
  let visible = true;
  const store = createUsageData({
    historyClient: { clear() {}, request(name, params) { const pending = deferred(); calls.push({ name, params, pending }); return pending.promise; } },
    isVisible: () => visible, paint: () => {},
  });
  const old = store.refresh(query);
  const nextQuery = { ...query, scene: 'bili_room' };
  const latest = store.refresh(nextQuery);
  for (const call of calls.slice(3)) call.pending.resolve(call.name === 'status' ? {} : response(call.name, call.params));
  await latest;
  assert.equal(store.state.summary.query.scene, 'bili_room');
  for (const call of calls.slice(0, 3)) call.pending.resolve(call.name === 'status' ? {} : response(call.name, call.params));
  await old;
  assert.equal(store.state.summary.query.scene, 'bili_room');
  visible = false;
  store.cancel();
  await store.refresh(query);
  await store.more();
  await store.context(byId('10012'));
  assert.equal(calls.length, 6);
});

test('refresh failures retain the same-query data and surface a readable error', async () => {
  let fail = false;
  const store = createUsageData({
    historyClient: { clear() {}, async request(name, params) { if (fail) throw new Error('read failed'); return name === 'status' ? {} : response(name, params); } },
    isVisible: () => true, paint: () => {},
  });
  await store.refresh(query);
  const summary = store.state.summary;
  fail = true;
  await store.refresh(query, { force: true });
  assert.equal(store.state.summary, summary);
  assert.equal(store.state.errors.summary, 'read failed');
  assert.equal(store.state.loading, false);
});

test('context selection rejects a different source and stale detail completion', async () => {
  const pending = [];
  const store = createUsageData({
    historyClient: { clear() {}, async request(name, params) {
      if (name === 'ai-usage/context') { const wait = deferred(); pending.push({ wait, params }); return wait.promise; }
      return name === 'status' ? {} : response(name, params);
    } },
    isVisible: () => true, paint: () => {},
  });
  await store.refresh(query);
  const first = store.context(byId('10010'));
  const second = store.context(byId('10012'));
  pending[1].wait.resolve(response('ai-usage/context', pending[1].params));
  await second;
  pending[0].wait.resolve(response('ai-usage/context', pending[0].params));
  await first;
  assert.equal(store.state.context.request.attempt_id, 'local:1:10012');
  const invalid = store.context(byId('10010'));
  const wrong = response('ai-usage/context', pending[2].params);
  wrong.request.node = 'other';
  pending[2].wait.resolve(wrong);
  await invalid;
  assert.match(store.state.errors.context, /来源不一致/);
});

test('incomplete node coverage blocks pagination without consuming its cursor', async () => {
  let calls = 0;
  const store = createUsageData({
    historyClient: { clear() {}, async request(name, params) { calls++; return name === 'status' ? {} : response(name, params, 'partial'); } },
    isVisible: () => true, paint: () => {},
  });
  await store.refresh(query);
  assert.equal(store.state.requests.pagination_blocked, true);
  assert.equal(store.state.requests.next_cursor, null);
  await store.more();
  assert.equal(calls, 3);
});
