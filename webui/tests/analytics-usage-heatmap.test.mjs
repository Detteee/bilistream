import test from 'node:test';
import assert from 'node:assert/strict';
import { dailyUsage, dailyUsageText, dailyUsageDescription } from '../src/js/analytics-usage-heatmap.js';
import { createUsageData } from '../src/js/analytics-usage-data.js';
import { usageRoute } from '../mock/usage-fixtures.mjs';

const DAY = 86400;
const FEBRUARY = Date.parse('2024-02-28T00:00:00Z') / 1000;
const FIELDS = ['total_tokens', 'attempts', 'known_total_attempts', 'unknown_total_attempts', 'pending_attempts', 'failed_attempts'];
const emptyTotals = () => Object.fromEntries([...FIELDS.map(field => [field, 0]), ['overflow', false]]);
const receipt = (total, overrides = {}) => ({
  ...emptyTotals(), total_tokens: total ?? 0, attempts: 1,
  known_total_attempts: total === null ? 0 : 1, unknown_total_attempts: total === null ? 1 : 0,
  ...overrides,
});
function summary({ from = FEBRUARY, to = from + DAY, step = 3600, offset = 0, receipts = [] } = {}) {
  const start = Math.floor((from + offset * 60) / step) * step - offset * 60;
  const buckets = Array.from({ length: Math.ceil((to - start) / step) }, (_, index) => ({ at: start + index * step, totals: emptyTotals() }));
  const totals = emptyTotals();
  for (const [at, value] of receipts) {
    if (at < from || at >= to) continue;
    const bucket = buckets[Math.floor((at - start) / step)];
    for (const field of FIELDS) {
      bucket.totals[field] += value[field];
      totals[field] += value[field];
    }
    bucket.totals.overflow ||= value.overflow;
    totals.overflow ||= value.overflow;
  }
  return { version: 1, query: { from, to, tz_offset_min: offset }, step, buckets, totals };
}

test('daily usage sums actual hourly receipts without scaling partial query buckets', () => {
  const from = FEBRUARY + 23 * 3600 + 17;
  const to = from + DAY;
  const payload = summary({ from, to, receipts: [
    [from, receipt(120)], [FEBRUARY + DAY, receipt(300)], [to - 1, receipt(600)], [to, receipt(9999)],
  ] });
  const result = dailyUsage(payload);
  assert.equal(result.available, true);
  assert.deepEqual(result.days.map(day => [day.date, day.totals.total_tokens, day.totals.attempts]), [['2024-02-28', 120, 1], ['2024-02-29', 900, 2]]);
  assert.deepEqual(result.days.map(day => day.interval), ['[23:00:17, 24:00:00)', '[00:00:00, 23:00:17)']);
  assert.ok(result.days.every(day => day.partial));
  assert.equal(result.maxTokens, 900);
  assert.deepEqual(result.days.map(day => day.level), [1, 4]);
});

test('fixed positive, negative and quarter-hour offsets define days independently of local DST', () => {
  for (const offset of [480, -480, 345, -210, -720, 840]) {
    const midnight = FEBRUARY - offset * 60;
    const result = dailyUsage(summary({ from: midnight - 60, to: midnight + 60, offset, receipts: [[midnight - 1, receipt(10)], [midnight, receipt(20)]] }));
    assert.deepEqual(result.days.map(day => [day.date, day.totals.total_tokens]), [['2024-02-27', 10], ['2024-02-28', 20]], String(offset));
    assert.deepEqual(result.days.map(day => day.weekday), [1, 2]);
    assert.deepEqual(result.days.map(day => day.interval), ['[23:59:00, 24:00:00)', '[00:00:00, 00:01:00)']);
  }
  assert.equal(dailyUsage(summary({ offset: 345 })).timezone, 'UTC+05:45');
  assert.equal(dailyUsage(summary({ offset: -210 })).timezone, 'UTC−03:30');
});

test('midnight-exclusive queries preserve leap days, month changes and bounded 7/30/90/365/730-day grids', () => {
  const leap = dailyUsage(summary({ from: FEBRUARY, to: FEBRUARY + 3 * DAY, step: DAY }));
  assert.deepEqual(leap.days.map(day => day.date), ['2024-02-28', '2024-02-29', '2024-03-01']);
  assert.ok(leap.days.every(day => !day.partial));
  for (const count of [7, 30, 90, 365, 730]) {
    const from = FEBRUARY + 8 * 3600;
    const rolling = dailyUsage(summary({ from, to: from + count * DAY, step: DAY }));
    assert.equal(rolling.days.length, count + 1);
    assert.equal(rolling.days.filter(day => day.partial).length, 2);
    assert.equal(rolling.days.reduce((total, day) => total + day.to - day.from, 0), count * DAY);
    assert.equal(dailyUsage(summary({ to: FEBRUARY + count * DAY, step: DAY })).days.length, count);
  }
});

test('hour, six-hour and day buckets project the same totals including short batch intervals', () => {
  const from = FEBRUARY - 345 * 60 + 23 * 3600 + 59;
  const to = from + 7211;
  const receipts = [[from, receipt(8400)], [from + 3600, receipt(2200)], [to - 1, receipt(12600)]];
  const results = [3600, 21600, DAY].map(step => dailyUsage(summary({ from, to, step, offset: 345, receipts })));
  assert.deepEqual(results[0], results[1]);
  assert.deepEqual(results[1], results[2]);
  assert.equal(results[0].days.reduce((total, day) => total + day.totals.total_tokens, 0), 23200);
  assert.deepEqual(results[0].days.map(day => day.totals.attempts), [1, 2]);
});

test('empty, unknown, known-zero and mixed daily receipts remain distinct', () => {
  const result = dailyUsage(summary({ to: FEBRUARY + 5 * DAY, step: DAY, receipts: [
    [FEBRUARY + DAY, receipt(null, { pending_attempts: 1 })],
    [FEBRUARY + 2 * DAY, receipt(0)],
    [FEBRUARY + 3 * DAY, receipt(500)],
    [FEBRUARY + 3 * DAY + 60, receipt(null, { failed_attempts: 1 })],
    [FEBRUARY + 4 * DAY, receipt(0)],
    [FEBRUARY + 4 * DAY + 60, receipt(null)],
  ] }));
  assert.deepEqual(result.days.map(day => day.state), ['empty', 'unknown', 'zero', 'known', 'zero']);
  assert.deepEqual(result.days.map(day => day.level), [null, null, null, 4, null]);
  assert.deepEqual(result.days.map(dailyUsageText), ['未记录请求', '总量未知', '已知 0 Token', '已知 500 Token', '已知 0 Token']);
  assert.match(dailyUsageDescription(result.days[1]), /1 次总量未知 · 1 次进行中/);
  assert.match(dailyUsageDescription(result.days[3]), /2 次请求 · 1 次总量未知 · 1 次未成功/);
  assert.match(dailyUsageDescription(result.days[4]), /已知 0 Token · 2 次请求 · 1 次总量未知/);
});

test('linear levels use only daily totals in the accepted filtered range and have no synthetic zero scale', () => {
  const result = dailyUsage(summary({ to: FEBRUARY + 5 * DAY, step: DAY, receipts: [1, 250, 500, 750, 1000].map((value, index) => [FEBRUARY + index * DAY, receipt(value)]) }));
  assert.deepEqual(result.days.map(day => day.level), [1, 1, 2, 3, 4]);
  assert.equal(result.maxTokens, 1000);
  for (const value of [null, 0]) {
    const emptyScale = dailyUsage(summary({ receipts: [[FEBRUARY, receipt(value)]] }));
    assert.equal(emptyScale.maxTokens, 0);
    assert.equal(emptyScale.days[0].level, null);
  }
});

test('unsafe counts and bucket/day overflow never produce precise intensity or totals', () => {
  for (const field of FIELDS) {
    for (const value of [-1, 1.5, null, Infinity, Number.MAX_SAFE_INTEGER + 1]) {
      const payload = summary({ receipts: [[FEBRUARY, receipt(100)]] });
      payload.buckets[0].totals[field] = value;
      const result = dailyUsage(payload);
      assert.equal(result.days[0].state, 'overflow', `${field}=${value}`);
      assert.equal(result.days[0].level, null);
      assert.equal(result.maxTokens, null);
      assert.equal(dailyUsageText(result.days[0]), '计数超出可靠显示范围');
      assert.doesNotMatch(dailyUsageDescription(result.days[0]), /\d+ 次请求|已知 .* Token/);
    }
  }
  const sumOverflow = dailyUsage(summary({ receipts: [[FEBRUARY, receipt(Number.MAX_SAFE_INTEGER)], [FEBRUARY + 3600, receipt(1)]] }));
  assert.equal(sumOverflow.days[0].totals.total_tokens, null);
  assert.equal(sumOverflow.days[0].state, 'overflow');
  const flagged = summary({ receipts: [[FEBRUARY, receipt(10, { overflow: true })]] });
  assert.equal(dailyUsage(flagged).days[0].state, 'overflow');
  const summaryOnly = summary({ receipts: [[FEBRUARY, receipt(10)]] });
  summaryOnly.totals.overflow = true;
  assert.equal(dailyUsage(summaryOnly).overflow, true);
  assert.equal(dailyUsage(summaryOnly).days[0].level, null);
});

test('unsupported step or misaligned, missing, duplicate and out-of-range buckets are unavailable', () => {
  const transforms = [
    payload => { payload.step = 7200; },
    payload => { payload.step = 7 * DAY; },
    payload => { payload.step = 30 * DAY; },
    payload => { payload.buckets[0].at++; },
    payload => { payload.buckets.pop(); },
    payload => { payload.buckets[1].at = payload.buckets[0].at; },
    payload => { payload.buckets[0].at -= 3600; },
  ];
  for (const change of transforms) {
    const payload = summary();
    change(payload);
    const result = dailyUsage(payload);
    assert.equal(result.available, false);
    assert.deepEqual(result.days, []);
    assert.match(result.reason, /不能按日展示/);
  }
});

test('no response and invalid windows never appear as all-zero recorded days', () => {
  for (const payload of [null, {}, { query: {} }, summary({ from: -1, to: 1 }), summary({ to: FEBRUARY }), summary({ to: FEBRUARY + 730 * DAY + 1, step: DAY }), summary({ offset: 841 })]) {
    assert.equal(dailyUsage(payload).available, false);
    assert.deepEqual(dailyUsage(payload).days, []);
  }
});

test('real summary fixtures preserve additive counts and keep operation/batch/cache outside daily totals', () => {
  const now = 1_800_000_000;
  for (const range of [1, 7, 30, 90, 365, 730]) {
    const params = new URLSearchParams({ from: now - range * DAY, to: now, tz_offset_min: 345, display_group: 'learning', scope: 'cluster' });
    const payload = usageRoute('/api/history/ai-usage', params, 'partial', value => value, now)[1];
    const result = dailyUsage(payload);
    assert.equal(result.available, true);
    for (const field of FIELDS) assert.equal(result.days.reduce((total, day) => total + day.totals[field], 0), payload.totals[field], `${range} ${field}`);
    assert.ok(result.days.every(day => !('operation_count' in day.totals) && !('batch_count' in day.totals) && !('cache_read_tokens' in day.totals)));
    assert.ok(result.days.every(day => !('coverage' in day) && !('complete' in day)));
    assert.equal(payload.partial, true, 'range coverage remains on the accepted response');
  }
});

test('daily projection consumes accepted data without extra reads and preserves same-query failure data', async () => {
  const now = 1_800_000_000;
  const query = { from: now - DAY, to: now, tz_offset_min: -210, limit: 25 };
  const calls = [];
  const projections = [];
  let failed = false;
  const controller = createUsageData({
    historyClient: { clear() {}, async request(name, params) {
      calls.push(name);
      if (failed) throw new Error('unavailable');
      return name === 'status' ? {} : usageRoute(`/api/history/${name}`, new URLSearchParams(params), 'populated', value => value, now)[1];
    } },
    isVisible: () => true,
    paint: state => projections.push(dailyUsage(state.summary)),
  });
  await controller.refresh(query);
  assert.deepEqual(calls, ['ai-usage', 'ai-usage/requests', 'status']);
  assert.equal(projections[0].available, false);
  const accepted = projections.at(-1);
  assert.equal(accepted.available, true);
  failed = true;
  await controller.refresh(query, { force: true });
  assert.deepEqual(projections.at(-1), accepted);
  assert.equal(controller.state.errors.summary, 'unavailable');
  assert.equal(calls.length, 6);
});
