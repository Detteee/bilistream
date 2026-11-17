import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { test } from 'node:test';
import {
  DASH, orDash, formatCount, formatHours, formatPercent, formatAbsolute, formatRelative, formatRange,
  formatOffset, formatDelta, resolutionLabel, displayStepLabel, precisionLine, bucketFor, presetRange, customRange, HISTORY_MAX_DAYS, retentionLine, retentionTierRows, coverageLine,
  stripCells, sparkPath, ringArcs, endReasonLabel, sessionEnd,
  relaySecs, channelShareKey, channelRankKey, areaShareKey, activityRank, durationRank, rankRows, rankTotal, treemapTiles, ringSlices, areaLabel,
  bandRange, plotX, REASON_MAX, reasonLabel, reasonRows, letterMark, photoIndex, photoFor,
  UNKNOWN_AREA_BUCKET, areaBucketKey, areaLabelTip,
  holodexChannelPhoto, isHolodexChannelId, channelIdIndex, channelAvatar, youtubeChannelIds,
  stripStateLabel, stripCellName, stripScrollLabel, stripChannelSummary, hoursFigureSummary, calendarFigureSummary, rangeKey,
} from '../src/js/analytics-format.js';

// Local-time constructors keep these tests independent of the runner's zone.
const at = (...parts) => new Date(...parts).getTime() / 1000;
const NOW = at(2026, 9, 11, 16, 30);

test('orDash and number formatters show -- for missing values', () => {
  for (const missing of [null, undefined, NaN, Infinity]) {
    assert.equal(orDash(missing), DASH);
    assert.equal(formatCount(missing), DASH);
    assert.equal(formatHours(missing), DASH);
    assert.equal(formatPercent(missing), DASH);
  }
  assert.equal(orDash(0), '0');
  assert.equal(formatCount(1234567.4), '1,234,567');
  assert.equal(formatHours(5400), '1.5');
  assert.equal(formatPercent(0.9876), '98.8%');
  assert.equal(orDash(7200, formatHours), '2');
});

test('absolute and relative times use MM-DD HH:mm in local time', () => {
  assert.equal(formatAbsolute(at(2026, 9, 1, 9, 5), NOW), '10-01 09:05');
  assert.equal(formatAbsolute(at(2025, 0, 2, 3, 4), NOW), '2025-01-02 03:04');
  assert.equal(formatRelative(NOW - 30, NOW), '刚刚');
  assert.equal(formatRelative(NOW - 125, NOW), '2 分钟前');
  assert.equal(formatRelative(NOW - 3 * 3600, NOW), '3 小时前');
  assert.equal(formatRelative(at(2026, 9, 9, 8, 0), NOW), '10-09 08:00');
  assert.equal(formatRelative(NOW + 60, NOW), '刚刚');
  assert.equal(formatRelative(null, NOW), DASH);
  assert.equal(formatRange(at(2026, 9, 10, 16, 30), NOW, NOW), '10-10 16:30 ～ 10-11 16:30');
});

test('offset label and coverage line', () => {
  assert.equal(formatOffset(8), '(UTC+8)');
  assert.equal(formatOffset(-5), '(UTC−5)');
  assert.equal(formatOffset(0), '(UTC+0)');
  assert.equal(coverageLine(null, NOW), '尚未开始记录');
  assert.equal(coverageLine(at(2026, 9, 1, 0, 0), NOW, 'tokyo-1', 8), '现存覆盖：2026-10-01 00:00 ～ 2026-10-11 16:30 (UTC+8) · tokyo-1');
  assert.equal(coverageLine(at(2024, 9, 11, 16, 30), NOW, '全部节点', 8), '现存覆盖：2024-10-11 16:30 ～ 2026-10-11 16:30 (UTC+8) · 全部节点');
});

test('formatDelta signs and tones', () => {
  assert.deepEqual(formatDelta(2.34, ' 小时'), { text: '+2.3 小时', tone: 'good' });
  assert.deepEqual(formatDelta(-3, ' 次', true), { text: '−3 次', tone: 'good' });
  assert.deepEqual(formatDelta(4, ' 次', true), { text: '+4 次', tone: 'bad' });
  assert.deepEqual(formatDelta(0, '%'), { text: '±0%', tone: '' });
  assert.deepEqual(formatDelta(null), { text: DASH, tone: '' });
});

test('resolution labels distinguish all retained tiers and unknown inputs', () => {
  for (const [resolution, label] of [['raw', '原始采样'], ['1m', '每分钟汇总'], ['5m', '每 5 分钟汇总'], ['15m', '每 15 分钟汇总'], ['1h', '每小时汇总']]) {
    assert.equal(resolutionLabel(resolution), label);
  }
  for (const unknown of [null, undefined, '', 'mixed', 'day', 60, 'toString']) assert.equal(resolutionLabel(unknown), '未知');
});

test('display steps are separate from the returned source resolution', () => {
  for (const [step, label] of [[10, '每 10 秒'], [60, '每 1 分钟'], [90, '每 90 秒'], [300, '每 5 分钟'], [900, '每 15 分钟'], [3600, '每 1 小时'], [21600, '每 6 小时'], [86400, '每 1 天'], [172800, '每 2 天']]) {
    assert.equal(displayStepLabel(step), label);
  }
  for (const invalid of [null, undefined, '3600', 0, -1, 1.5, Infinity, NaN, Number.MAX_SAFE_INTEGER + 1]) assert.equal(displayStepLabel(invalid), '未知');
  assert.equal(precisionLine({ resolution: '5m', step: 21600 }), '显示步长：每 6 小时 · 数据精度：每 5 分钟汇总');
  assert.equal(precisionLine({ resolution: '1m', step: 86400 }), '显示步长：每 1 天 · 数据精度：每分钟汇总');
  assert.equal(precisionLine({ resolution: '1h' }), '显示步长：未知 · 数据精度：每小时汇总');
  assert.equal(precisionLine({ step: 60 }), '显示步长：每 1 分钟 · 数据精度：未知');
  assert.equal(precisionLine(null), '显示步长：未知 · 数据精度：未知');
});

test('range presets retain short buckets and support fixed 365-day and 730-day years', () => {
  assert.equal(bucketFor({ preset: '24h' }).bucket, 'hour');
  assert.equal(bucketFor({ preset: '7d' }).bucket, '6h');
  for (const preset of ['30d', '90d', '1y', '2y']) assert.equal(bucketFor({ preset }).bucket, 'day');
  assert.equal(bucketFor({ preset: 'custom', from: 0, to: 3 * 86400 }).bucket, 'hour');
  assert.equal(bucketFor({ preset: 'custom', from: 0, to: 3 * 86400 + 1 }).bucket, 'day');
  for (const [preset, days] of [['24h', 1], ['7d', 7], ['30d', 30], ['90d', 90], ['1y', 365], ['2y', 730]]) {
    assert.deepEqual(presetRange(preset, NOW), { preset, from: NOW - days * 86400, to: NOW });
  }
  assert.equal(HISTORY_MAX_DAYS, 730);
  for (const unknown of ['3y', 'custom', 'toString', undefined]) assert.throws(() => presetRange(unknown));
});

test('custom ranges use the shared 730-day bound regardless of local retention', () => {
  const now = at(2026, 10, 8);
  for (const localRetention of [1, 90, 730, 1000, undefined]) {
    assert.deepEqual(customRange('2024-11-08', '2026-11-07', localRetention, now), { preset: 'custom', from: now - 730 * 86400, to: now });
    assert.ok(customRange('2024-11-07', '2026-11-07', localRetention, now).error);
    assert.ok(customRange('2024-11-07', '2024-11-07', localRetention, now).error, 'a short range beyond the age bound is rejected');
  }
  assert.deepEqual(customRange('2025-02-01', '2025-02-01', 1, now), { preset: 'custom', from: at(2025, 1, 1), to: at(2025, 1, 2) });
  for (const invalid of ['', '2025-02-29', '2026-02-30', '2026-13-01', '2026-00-01', '2026-11-00', '2026-11-32']) {
    assert.ok(customRange(invalid, '2026-11-07', 730, now).error);
    assert.ok(customRange('2025-01-01', invalid, 730, now).error);
  }
});

test('inclusive custom end dates follow local calendar days across DST', () => {
  const previous = process.env.TZ;
  try {
    process.env.TZ = 'America/New_York';
    const now = at(2026, 10, 8);
    const spring = customRange('2026-03-08', '2026-03-08', undefined, now);
    const autumn = customRange('2026-11-01', '2026-11-01', undefined, now);
    assert.equal(spring.from, at(2026, 2, 8));
    assert.equal(spring.to, at(2026, 2, 9));
    assert.equal(spring.to - spring.from, 23 * 3600);
    assert.equal(autumn.to, at(2026, 10, 2));
    assert.equal(autumn.to - autumn.from, 25 * 3600);
  } finally {
    if (previous === undefined) delete process.env.TZ;
    else process.env.TZ = previous;
  }
});

test('retention line reads the API values', () => {
  const line = '本节点生效保留：原始采样 7 天 · 指标 90 天 · 逐条明细 180 天。';
  assert.equal(retentionLine({ raw_days: 7, rollup_days: 90, event_days: 180, event_rows: 200000 }), line);
  assert.match(retentionLine(null), /原始采样 -- 天/);
  assert.deepEqual(retentionTierRows({ tiers: [
    { from_days: 0, to_days: 30, step_seconds: 60 }, { from_days: 30, to_days: 90, step_seconds: 300 },
    { from_days: 90, to_days: 365, step_seconds: 900 }, { from_days: 365, to_days: 730, step_seconds: 3600 },
  ] }), [
    { age: '0–30 天', precision: '每 1 分钟' }, { age: '30–90 天', precision: '每 5 分钟' },
    { age: '90–365 天', precision: '每 15 分钟' }, { age: '365–730 天', precision: '每 1 小时' },
  ]);
  assert.deepEqual(retentionTierRows(null), []);
});

test('stripCells paints worst state per cell and hatches before coverage', () => {
  const from = 0, to = 4800;
  const cells = stripCells([
    { started_at: 1000, ended_at: 2000, gaps: [[1500, 1550, 'reconnecting']] },
    { started_at: 3000, ended_at: null, gaps: [[3100, 3150, 'failed'], [3120, 3130, 'reconnecting']] },
  ], from, to, 48, 500);
  assert.equal(cells.length, 48);
  assert.deepEqual(cells.slice(0, 6).map(c => c.state), ['gap', 'gap', 'gap', 'gap', 'gap', 'idle']);
  assert.equal(cells[10].state, 'live');
  assert.equal(cells[15].state, 'warn');
  assert.equal(cells[19].state, 'live');
  assert.equal(cells[20].state, 'idle');
  assert.equal(cells[31].state, 'fail');
  assert.equal(cells[47].state, 'live', 'open session runs to the end of the range');
});

test('stripCells clips sessions outside the range and ignores junk', () => {
  const cells = stripCells([{ started_at: -500, ended_at: 50 }, { started_at: null }, { started_at: 9000, ended_at: 9900 }], 0, 4800);
  assert.equal(cells[0].state, 'live');
  assert.ok(cells.slice(1).every(c => c.state === 'idle'));
  assert.ok(stripCells(null, 0, 4800).every(c => c.state === 'idle'));
});

test('sparkPath scales, breaks on null and keeps spikes when downsampling', () => {
  assert.equal(sparkPath([0, 10], 0, 10, 100, 20), 'M0 20L100 0');
  assert.equal(sparkPath([0, null, 10], 0, 10, 100, 20), 'M0 20M100 0');
  assert.equal(sparkPath([], 0, 1, 100, 20), '');
  const values = Array.from({ length: 5000 }, (_, i) => (i === 2500 ? 100 : 1));
  const d = sparkPath(values, 0, 100, 120, 30);
  assert.ok(d.split(/[ML]/).filter(Boolean).length <= 240);
  assert.match(d, / 0(?=L|M|$)/, 'the spike reaches the top edge');
});

test('ringArcs splits a circumference between ok and fail', () => {
  assert.deepEqual(ringArcs(3, 1), { rate: 0.75, ok: '75 25', fail: '25 75', failOffset: -75 });
  assert.equal(ringArcs(0, 0).rate, null);
  assert.equal(ringArcs(5, null).rate, 1);
});

test('formatDelta rounds before choosing sign and tone', () => {
  assert.deepEqual(formatDelta(0.04, ' 小时'), { text: '±0 小时', tone: '' });
  assert.deepEqual(formatDelta(-0.04, ' 小时'), { text: '±0 小时', tone: '' });
  assert.deepEqual(formatDelta(0.05, '%'), { text: '+0.1%', tone: 'good' });
});

test('stripCells skips malformed gaps', () => {
  const cells = stripCells([{ started_at: 0, ended_at: 4800, gaps: [null, [null, 60, 'failed'], 'x', [100, 'y', 'failed']] }], 0, 4800);
  assert.equal(cells[0].state, 'live');
  assert.equal(cells[1].state, 'fail', 'a gap with no end runs to the session end');
  assert.ok(cells.every(c => c.state !== 'gap'));
});

test('bucketFor tolerates a missing or partial range', () => {
  assert.equal(bucketFor(undefined).bucket, 'hour');
  assert.equal(bucketFor({ preset: 'custom' }).bucket, 'hour');
});

test('sparkPath handles very large arrays without min/max', () => {
  const big = Array.from({ length: 200000 }, (_, i) => i % 97);
  assert.ok(sparkPath(big, null, null, 120, 30).startsWith('M'));
  assert.equal(sparkPath([null, null], null, null, 10, 10), '');
});

test('sessionEnd: cut wins, then warning stop, then the end-reason code', () => {
  assert.deepEqual(
    sessionEnd({ end_reason: 'bili_stopped', end_cut_off: true, end_warning_stop: true, end_detail: ' 当前直播间涉嫌违规 ' }),
    { label: 'B站 切断直播', tone: 'danger', detail: '当前直播间涉嫌违规' },
  );
  assert.deepEqual(
    sessionEnd({ end_reason: 'bili_stopped', end_warning_stop: true, end_detail: '直播内容不适宜' }),
    { label: 'B站 违规警示 · 已自动停播', tone: 'warn', detail: '直播内容不适宜' },
  );
  // Stock fallbacks arrive as an absent field from the backend; the label
  // still shows and no muted line is rendered.
  assert.deepEqual(
    sessionEnd({ end_reason: 'bili_stopped', end_warning_stop: true }),
    { label: 'B站 违规警示 · 已自动停播', tone: 'warn', detail: '' },
  );
  assert.deepEqual(sessionEnd({ end_reason: 'user_stop' }), { label: endReasonLabel('user_stop'), tone: '', detail: '' });
  assert.deepEqual(sessionEnd({ end_reason: 'bili_stopped' }), { label: endReasonLabel('bili_stopped'), tone: '', detail: '' });
  // Older peers omit both fields.
  assert.deepEqual(sessionEnd(undefined), { label: DASH, tone: '', detail: '' });
});

// ---- 时长与排行: recorded-seconds shares (analytics-format.js:628-769) ----

test('relaySecs clips a 场次 to the range at both ends', () => {
  const range = { from: at(2026, 9, 1, 0, 0), to: at(2026, 9, 1, 12, 0) };
  const span = range.to - range.from;
  assert.equal(relaySecs({ started_at: range.from + 60, ended_at: range.from + 120 }, range), 60, 'fully inside counts its own length');
  assert.equal(relaySecs({ started_at: range.from - 600, ended_at: range.from + 60 }, range), 60, 'start before from clips at from');
  assert.equal(relaySecs({ started_at: range.to - 60, ended_at: range.to + 600 }, range), 60, 'end after to clips at to');
  assert.equal(relaySecs({ started_at: range.from - 600, ended_at: range.to + 600 }, range), span, 'covering the range counts the whole range');
  assert.equal(relaySecs({ started_at: range.to + 5, ended_at: range.to + 50 }, range), 0, 'entirely after the range is zero');
  assert.equal(relaySecs({ started_at: range.from + 500, ended_at: range.from + 400 }, range), 0, 'an inverted 场次 never goes negative');
  assert.equal(relaySecs({ started_at: range.from + 300 }, range), range.to - (range.from + 300), 'a missing ended_at runs to range.to');
  assert.equal(relaySecs({ started_at: range.from + 300, ended_at: null }, range), range.to - (range.from + 300), 'a null ended_at runs to range.to');
  assert.equal(relaySecs({ started_at: 'nope', ended_at: range.to }, range), 0, 'a non-numeric started_at contributes nothing');
  assert.equal(relaySecs({ ended_at: range.to }, range), 0, 'an absent started_at contributes nothing');
  assert.equal(relaySecs(null, range), 0);
});

test('share keys mirror the backend channel / area key formats', () => {
  assert.equal(channelShareKey({ platform: 'YT', channel_id: 'UC1' }), 'YT:UC1');
  assert.equal(channelShareKey({ platform: 'TW', channel_id: '', channel_name: 'demo_games' }), 'TW:demo_games', 'the name stands in for an absent id');
  assert.equal(channelShareKey({ platform: 'YT', channel_name: '示例频道 001' }), 'YT:示例频道 001');
  assert.equal(areaShareKey({ area_v2: 235 }), '235');
  assert.equal(areaShareKey({ area_v2: 0 }), '0', 'area 0 is a real id, not unknown');
  assert.equal(areaShareKey({ area_v2: null }), 'unknown');
  assert.equal(areaShareKey({}), 'unknown');
});

test('channelRankKey merges platforms: one channel is one competitor', () => {
  assert.equal(channelRankKey({ platform: 'YT', channel_id: 'UC1', channel_name: '示例频道 001' }), '示例频道 001');
  assert.equal(channelRankKey({ platform: 'TW', channel_id: 'demo_games', channel_name: '示例频道 002' }), '示例频道 002');
  assert.equal(
    channelRankKey({ platform: 'YT', channel_id: 'UC1', channel_name: '示例频道 001' }),
    channelRankKey({ platform: 'TW', channel_id: 'demo_games', channel_name: '示例频道 001' }),
    'the same channel on two platforms shares one rank',
  );
  assert.equal(channelRankKey({ platform: 'YT', channel_id: 'UC9' }), 'UC9', 'the id stands in for an absent name');
  assert.equal(channelRankKey({ channel_name: '  示例频道 001  ' }), '示例频道 001', 'the name is trimmed');
  assert.equal(channelRankKey({}), '');
  assert.equal(channelRankKey(null), '');
  assert.equal(channelRankKey(undefined), '');
});

test('activityRank is exact for one 段 and apportioned by relay seconds across several', () => {
  const range = { from: at(2026, 9, 1, 0, 0), to: at(2026, 9, 1, 12, 0) };
  const seg = (offset, seconds, extra = {}) => ({ started_at: range.from + offset, ended_at: range.from + offset + seconds, ...extra });

  const exact = activityRank(
    [{ bili: { danmu: 100 }, segments: [seg(10, 60, { platform: 'YT', channel_id: 'A' })] }],
    'danmu', channelShareKey, range,
  );
  assert.deepEqual([...exact.entries()], [['YT:A', { value: 100, estimated: false }]], 'one 段 is exact');

  // 100 弹幕 over two 分区 relayed 60 s / 40 s → 60 / 40, both apportioned.
  const split = activityRank(
    [{ bili: { danmu: 100 }, segments: [seg(10, 60, { area_v2: 80 }), seg(100, 40, { area_v2: 86 })] }],
    'danmu', areaShareKey, range,
  );
  assert.deepEqual([...split.entries()], [['80', { value: 60, estimated: true }], ['86', { value: 40, estimated: true }]], 'the keyOf of each 段 is used');

  // An exact 场 and an apportioned 场 on one key: the values add, estimated wins.
  const mixed = activityRank([
    { bili: { add_fans: 10 }, segments: [seg(10, 60, { platform: 'YT', channel_id: 'A' })] },
    { bili: { add_fans: 10 }, segments: [seg(10, 60, { platform: 'YT', channel_id: 'A' }), seg(100, 40, { platform: 'YT', channel_id: 'B' })] },
  ], 'add_fans', channelShareKey, range);
  assert.deepEqual([...mixed.entries()], [['YT:A', { value: 16, estimated: true }], ['YT:B', { value: 4, estimated: true }]]);
});

test('durationRank sums each segment clip, so nothing is apportioned', () => {
  const range = { from: 0, to: 100_000 };
  const broadcasts = [
    { segments: [
      { started_at: 1_000, ended_at: 4_600, members: [] },
      { started_at: 10_000, ended_at: 28_000, members: [] },
    ] },
    { segments: [{ started_at: 0, ended_at: 3_600, members: [] }] },
  ];
  const byChannel = durationRank(broadcasts, segment => `c${segment.started_at}`, range);
  assert.equal(byChannel.get('c1000').value, 3_600);
  assert.equal(byChannel.get('c10000').value, 18_000);
  assert.equal(byChannel.get('c0').value, 3_600);
  assert.ok([...byChannel.values()].every(row => row.estimated === false), 'relay time is measured, never estimated');
  const merged = durationRank(broadcasts, () => 'same', range);
  assert.equal(merged.get('same').value, 25_200, 'every 段 of both 场次 lands on the one key');
  assert.equal(merged.get('same').estimated, false);
  // Clipped by the range, and an open segment counts up to the range end.
  const clipped = durationRank([{ segments: [{ started_at: 0, ended_at: null, members: [] }] }], () => 'k', { from: 99_000, to: 100_000 });
  assert.equal(clipped.get('k').value, 1_000);
  assert.equal(durationRank([], () => 'k', range).size, 0);
  assert.equal(durationRank(null, () => 'k', range).size, 0);
});

test('activityRank drops zero, absent and out-of-range 场次', () => {
  const range = { from: at(2026, 9, 1, 0, 0), to: at(2026, 9, 1, 12, 0) };
  const seg = (offset, seconds, extra = {}) => ({ started_at: range.from + offset, ended_at: range.from + offset + seconds, ...extra });
  const empty = activityRank([
    { bili: { danmu: 0 }, segments: [seg(10, 60)] },
    { bili: { danmu: null }, segments: [seg(10, 60)] },
    { bili: {}, segments: [seg(10, 60)] },
    { bili: { danmu: 5 }, segments: [] },
    { bili: { danmu: 5 }, segments: [seg(12 * 3600 + 10, 60)] },
  ], 'danmu', channelShareKey, range);
  assert.equal(empty.size, 0, 'no count, no segments or no in-range seconds leaves the map empty');

  // A 段 outside the range still gets its (zero) key; rankRows is what drops it.
  const partial = activityRank([
    { bili: { danmu: 10 }, segments: [seg(10, 60, { platform: 'YT', channel_id: 'A' }), seg(12 * 3600 + 600, 300, { platform: 'YT', channel_id: 'B' })] },
  ], 'danmu', channelShareKey, range);
  assert.deepEqual([...partial.entries()], [['YT:A', { value: 10, estimated: true }], ['YT:B', { value: 0, estimated: true }]]);
  assert.deepEqual(rankRows(partial), [{ key: 'YT:A', value: 10, estimated: true }]);
});

test('rankRows sorts by value, caps the list and drops non-positive rows', () => {
  const rank = new Map([
    ['a', { value: 3, estimated: false }],
    ['b', { value: 9, estimated: true }],
    ['c', { value: 0, estimated: false }],
    ['d', { value: -2, estimated: true }],
    ['e', { value: 7, estimated: false }],
    ['f', { value: 5, estimated: false }],
    ['g', { value: 1, estimated: false }],
  ]);
  assert.deepEqual(rankRows(rank, 3), [
    { key: 'b', value: 9, estimated: true },
    { key: 'e', value: 7, estimated: false },
    { key: 'f', value: 5, estimated: false },
  ]);
  assert.deepEqual(rankRows(rank).map(r => r.key), ['b', 'e', 'f', 'a', 'g'], 'the default cap is 6 项');
  assert.deepEqual(rankRows(new Map()), []);
});

test('rankTotal sums every positive value, so a capped row still knows its share', () => {
  const rank = new Map([
    ['a', { value: 3, estimated: false }],
    ['b', { value: 9, estimated: true }],
    ['c', { value: 0, estimated: false }],
    ['d', { value: -2, estimated: true }],
    ['e', { value: 7.5, estimated: false }],
  ]);
  assert.equal(rankTotal(rank), 19.5, 'zero and negative rows never enter the denominator');
  assert.equal(rankTotal(new Map()), 0);
  assert.equal(rankTotal(undefined), 0, 'a missing column ranks nothing');
  assert.equal(rankTotal(new Map([['x', { value: NaN }], ['y', {}]])), 0);
});

test('photoIndex keys avatars by channel id and name, skipping rows without one', () => {
  const index = photoIndex([
    { channel_id: 'UC1', channel_name: '示例频道 001', channel_photo: '/a.png' },
    { channel_id: 'demo_games', channel_name: '示例频道 002', channel_photo: ' https://cdn.example/b.png ' },
    { channel_name: '示例频道 004', channel_photo: '/d.png' },
    { channel_id: 'UC5', channel_name: '示例频道 001', channel_photo: '/e.png' },
    null,
    'nope',
  ]);
  assert.equal(index.get('UC1'), '/a.png');
  assert.equal(index.get('示例频道 001'), '/a.png', 'the name is a fallback key');
  assert.equal(index.get('demo_games'), 'https://cdn.example/b.png', 'the URL is trimmed');
  assert.equal(index.get('示例频道 004'), '/d.png', 'a name-only row still matches');
  assert.equal(index.get('UC5'), '/e.png');
  assert.equal(photoIndex(null).size, 0);
  assert.equal(photoIndex(undefined).size, 0);

  // Rank keys are `platform:channel`; the index is keyed by the channel part.
  assert.equal(photoFor(index, 'YT:UC1'), '/a.png');
  assert.equal(photoFor(index, 'TW:demo_games'), 'https://cdn.example/b.png');
  assert.equal(photoFor(index, '演示频道'), '', 'an unknown channel has no photo');
  assert.equal(photoFor(index, 'YT:演示频道'), '');
  assert.equal(photoFor(new Map(), 'YT:UC1'), '');
  assert.equal(photoFor(null, 'YT:UC1'), '', 'a missing index never throws');
  assert.equal(photoFor(index, ''), '');
});

test('a photo-less row still yields Holodex\'s channel image for a YouTube id', () => {
  const yt = 'UCX4WL24YEOUYd7qDsFSLDOw';
  const url = `https://holodex.net/statics/channelImg/${yt}/100.png`;
  // The live list only carries live/upcoming broadcasts, and even those rows
  // may have no photo — the ranking still needs an avatar for the channel.
  const bare = photoIndex([{ channel_id: yt, channel_name: 'テスト配信者甲' }]);
  assert.equal(bare.get(yt), url);
  assert.equal(bare.get('テスト配信者甲'), url);

  // A real photo from any row wins over the generated one.
  const mixed = photoIndex([
    { channel_id: yt, channel_name: 'テスト配信者甲' },
    { channel_id: yt, channel_name: 'テスト配信者甲', channel_photo: '/x.png' },
  ]);
  assert.equal(mixed.get(yt), '/x.png');
  assert.equal(mixed.get('テスト配信者甲'), '/x.png');

  // Twitch logins and niconico ids have no Holodex channel image.
  const others = photoIndex([
    { channel_id: 'demo_games', channel_name: '示例频道 002' },
    { channel_id: '12345', channel_name: 'ニコ生' },
  ]);
  assert.equal(others.size, 0);
  assert.equal(others.get('demo_games'), undefined);
  assert.equal(others.get('ニコ生'), undefined);

  assert.equal(isHolodexChannelId(yt), true);
  assert.equal(isHolodexChannelId('UC1'), false, 'too short for a channel id');
  assert.equal(isHolodexChannelId('demo_games'), false);
  assert.equal(isHolodexChannelId(''), false);
  assert.equal(isHolodexChannelId(null), false);
  assert.equal(holodexChannelPhoto(yt), url);
  assert.equal(holodexChannelPhoto(` ${yt} `), url, 'the id is trimmed');
  assert.equal(holodexChannelPhoto('   '), '');
  assert.equal(holodexChannelPhoto(null), '');
});

test('youtubeChannelIds reads the configured channel list, aliases included', () => {
  const yt = 'UCX4WL24YEOUYd7qDsFSLDOw';
  const index = youtubeChannelIds([
    { name: 'テスト配信者甲', platforms: { youtube: yt, twitch: 'kamito' } },
    { name: '示例频道 002', platforms: { twitch: 'demo_games' } },
    { name: '示例频道 003', platforms: { youtube: 'UC1' } },
    { name: '别名频道', niconico_name: 'ニコ別名', aliases: ['別名', '  '], platforms: { yt: 'UCX4WL24YEOUYd7qDsFSLDOw' } },
    null,
    'nope',
  ]);
  assert.equal(index.get('テスト配信者甲'), yt, 'the YouTube id is the one Holodex can render');
  assert.equal(index.get('示例频道 002'), undefined, 'without a YouTube id there is nothing to render');
  assert.equal(index.get('示例频道 003'), undefined, 'a too-short id is not a channel id');
  assert.equal(index.get('别名频道'), yt, 'the yt key is accepted too');
  assert.equal(index.get('ニコ別名'), yt, 'the niconico name is an alternate key');
  assert.equal(index.get('別名'), yt, 'so are the aliases');
  assert.equal(youtubeChannelIds(null).size, 0);
  assert.equal(youtubeChannelIds(undefined).size, 0);
});

test('channelIdIndex maps the merged channel key back to its platform id', () => {
  const yt = 'UCX4WL24YEOUYd7qDsFSLDOw';
  const ids = channelIdIndex([
    { platform: 'YT', channel_id: yt, channel_name: 'テスト配信者甲' },
    { platform: 'TW', channel_id: 'kamito', channel_name: 'テスト配信者甲' },
    { channel_id: '', channel_name: '空' },
    { channel_id: 'UC2', channel_name: '   ' },
    null,
  ]);
  assert.equal(ids.get('テスト配信者甲'), yt, 'the first id for a name wins');
  assert.equal(ids.size, 1, 'blank names and blank ids add nothing');
  assert.equal(channelIdIndex(null).size, 0);
  assert.equal(channelIdIndex(undefined).size, 0);

  // The configured channel list fills the YouTube ids a 场次 may not carry:
  // a Twitch broadcast still knows its channel's UC id, and a channel that
  // never ran in this range is covered as well.
  const config = youtubeChannelIds([
    { name: 'テスト配信者甲', platforms: { youtube: yt } },
    { name: '示例频道 002', platforms: { youtube: 'UCX4WL24YEOUYd7qDsFSLDOw', twitch: 'demo_games' } },
    { name: '从未开播', platforms: { youtube: 'UCaaaaaaaaaaaaaaaaaaaaaa' } },
  ]);
  const merged = channelIdIndex([
    { platform: 'TW', channel_id: 'kamito', channel_name: 'テスト配信者甲' },
    { platform: 'TW', channel_id: 'demo_games', channel_name: '示例频道 002' },
    { platform: 'YT', channel_id: 'UCbbbbbbbbbbbbbbbbbbbbbb', channel_name: '另有频道' },
  ], config);
  assert.equal(merged.get('テスト配信者甲'), yt, 'the configuration covers a Twitch-only 场次');
  assert.equal(merged.get('示例频道 002'), 'UCX4WL24YEOUYd7qDsFSLDOw', 'a YouTube id beats the Twitch login');
  assert.equal(merged.get('从未开播'), 'UCaaaaaaaaaaaaaaaaaaaaaa');
  assert.equal(merged.get('另有频道'), 'UCbbbbbbbbbbbbbbbbbbbbbb', 'a history row still fills its own key');
  assert.equal(channelIdIndex([], config).size, 3);
});

test('channelAvatar prefers the live photo, then Holodex, then a monogram', () => {
  const yt = 'UCX4WL24YEOUYd7qDsFSLDOw';
  const url = `https://holodex.net/statics/channelImg/${yt}/100.png`;
  const photos = photoIndex([
    { channel_id: 'demo_games', channel_name: '示例频道 002', channel_photo: '/b.png' },
  ]);
  const ids = channelIdIndex([
    { platform: 'YT', channel_id: yt, channel_name: 'テスト配信者甲' },
    { platform: 'TW', channel_id: 'demo_games', channel_name: '示例频道 002' },
  ]);
  assert.equal(channelAvatar('TW:demo_games', photos, ids), '/b.png', 'the platform key resolves');
  assert.equal(channelAvatar('示例频道 002', photos, ids), '/b.png', 'so does the merged name key');
  assert.equal(channelAvatar('テスト配信者甲', photos, ids), url, 'offline channels use the Holodex image');
  assert.equal(channelAvatar('YT:テスト配信者甲', photos, ids), url);
  assert.equal(channelAvatar('テスト配信者甲', null, ids), url, 'a missing photo index still falls back');
  assert.equal(channelAvatar('テスト配信者甲', photos, null), '', 'without ids there is no fallback');
  assert.equal(channelAvatar('demo_games', new Map(), ids), '', 'a Twitch id has no generated image');
  assert.equal(channelAvatar('没有这个频道', photos, ids), '');
  assert.equal(channelAvatar('', photos, ids), '');
});

test('letterMark mirrors the account badge: first character, uppercased, ? when blank', () => {
  assert.equal(letterMark('示例频道 003'), '示');
  assert.equal(letterMark('demo_games'), 'D');
  assert.equal(letterMark('  spaced  '), 'S');
  assert.equal(letterMark(''), '?');
  assert.equal(letterMark('   '), '?');
  assert.equal(letterMark(null), '?');
  assert.equal(letterMark(undefined), '?');
});

test('treemapTiles fills the box, never overlaps, stays in bounds and keeps row order', () => {
  const assertCoverage = (tiles, width, height) => {
    const box = width * height;
    const area = tiles.reduce((n, t) => n + t.w * t.h, 0);
    assert.ok(Math.abs(area - box) < 1e-6, `tiles cover the box (${area} vs ${box})`);
    for (const t of tiles) {
      assert.ok(t.x >= -1e-9 && t.y >= -1e-9, `${t.label} starts inside the box`);
      assert.ok(t.x + t.w <= width + 1e-9 && t.y + t.h <= height + 1e-9, `${t.label} ends inside the box`);
    }
    for (let i = 0; i < tiles.length; i++) {
      for (let j = i + 1; j < tiles.length; j++) {
        const a = tiles[i], b = tiles[j];
        const ox = Math.min(a.x + a.w, b.x + b.w) - Math.max(a.x, b.x);
        const oy = Math.min(a.y + a.h, b.y + b.h) - Math.max(a.y, b.y);
        assert.ok(Math.max(0, ox) * Math.max(0, oy) < 1e-6, `${a.label} and ${b.label} do not overlap`);
      }
    }
  };

  const seconds = [4200, 3000, 2400, 1500, 900, 600, 300, 200, 120];
  const total = seconds.reduce((n, s) => n + s, 0) + 90 + 60;
  // treemapTiles only reads `share`; bucketing (top N + 其他) lives in shareBuckets.
  const rows = seconds.map((value, i) => ({ label: `示例频道 ${String(i + 1).padStart(3, '0')}`, share: value / total }));
  rows.push({ label: '其他 2 项', tail: true, share: (90 + 60) / total });
  assert.equal(rows.length, 10, 'nine ranked tiles plus one 其他 tile');
  const tiles = treemapTiles(rows, 260, 150);
  assert.deepEqual(tiles.map(t => t.label), rows.map(r => r.label), 'order is preserved');
  assertCoverage(tiles, 260, 150);
  assert.ok(Math.abs(tiles.reduce((n, t) => n + t.share, 0) - 1) < 1e-9, 'tile shares still sum to 1');

  // A long thin box forces squarify into several strips; coverage still holds.
  const thin = [{ label: 'a', share: 0.5 }, { label: 'b', share: 0.3 }, { label: 'c', share: 0.1 }, { label: 'd', share: 0.06 }, { label: 'e', share: 0.04 }];
  const thinTiles = treemapTiles(thin, 200, 2);
  assertCoverage(thinTiles, 200, 2);
  assert.ok(new Set(thinTiles.map(t => t.x.toFixed(6))).size > 1, 'the layout wraps into more than one strip');

  assert.deepEqual(treemapTiles([], 100, 100), []);
  assert.deepEqual(treemapTiles([{ label: '零', share: 0 }], 100, 100), []);
  const single = treemapTiles([{ label: 'only', share: 1 }], 100, 60);
  assert.deepEqual(single.map(t => [t.x, t.y, t.w, t.h]), [[0, 0, 100, 60]], 'a single tile is the whole box');
});

test('treemapTiles keeps tiles near-square instead of one thin full-width strip', () => {
  const rows = [{ label: 'a', share: 0.37 }, { label: 'b', share: 0.34 }, { label: 'c', share: 0.29 }];
  const tiles = treemapTiles(rows, 100, 50);
  assert.equal(new Set(tiles.map(t => t.x.toFixed(6))).size, 3, 'equal rows wrap into columns, not one stacked band');
  for (const tile of tiles) {
    const ratio = Math.max(tile.w / tile.h, tile.h / tile.w);
    assert.ok(ratio <= 2, `${tile.label} stays near-square (aspect ${ratio.toFixed(2)})`);
  }
});

test('ringSlices chains dasharray and offset in pathLength units', () => {
  const slices = ringSlices([
    { label: 'a', seconds: 60, share: 0.6 },
    { label: 'b', seconds: 40, share: 0.4 },
  ]);
  assert.deepEqual(slices.map(s => s.dash), ['60.0000 40.0000', '40.0000 60.0000']);
  assert.deepEqual(slices.map(s => s.offset), ['0', '-60.0000'], 'each arc starts where the last one ended');
  assert.deepEqual(slices.map(s => s.percent), [60, 40]);

  // Rows that do not add up to 1 are renormalised, so the ring always closes.
  const uneven = ringSlices([{ label: 'a', share: 3 }, { label: 'b', share: 1 }]);
  assert.deepEqual(uneven.map(s => s.dash), ['75.0000 25.0000', '25.0000 75.0000']);
  assert.equal(uneven[1].offset, '-75.0000');

  assert.equal(ringSlices([{ label: 'only', share: 1 }])[0].dash, '100.0000 0.0000');
  assert.deepEqual(ringSlices(null), []);
  assert.deepEqual(ringSlices([]), []);
  assert.deepEqual(ringSlices([{ label: 'x', share: 0 }, { label: 'y', share: NaN }, { label: 'z' }]), []);
});

test('bandRange clips the 场次 band into the plot box, else drops it', () => {
  // The plot x axis counts Unix seconds, so the band never gets converted.
  const day = at(2026, 9, 23);
  const plan = { left: 20, width: 200 };
  const scale = t => plan.left + ((t - day) / 3600) * 10; // 10 px per hour

  assert.deepEqual(
    bandRange(day + 3600, day + 7200, plan, scale),
    { left: 30, right: 40 },
    'the band lands where the scale puts it',
  );
  assert.deepEqual(
    bandRange(day - 3600, day + 72 * 3600, plan, scale),
    { left: 20, right: 220 },
    'a band wider than the plot clips to the box',
  );
  assert.equal(bandRange(day - 7200, day - 3600, plan, scale), null, 'left of the box');
  assert.equal(bandRange(day + 400 * 3600, day + 401 * 3600, plan, scale), null, 'right of the box');
  assert.equal(bandRange(day + 3600, day + 3600, plan, scale), null, 'zero width');
  assert.equal(bandRange(day + 7200, day + 3600, plan, scale), null, 'inverted span');
  assert.equal(bandRange(NaN, day + 7200, plan, scale), null, 'missing start');
  assert.equal(bandRange(day + 3600, undefined, plan, () => NaN), null, 'a dead scale paints nothing');

  // Canvas bbox at dpr=2: toPos must already be canvas pixels, matching plotX.
  const dpr = 2;
  const canvas = { left: plan.left * dpr, width: plan.width * dpr };
  const canvasScale = t => canvas.left + ((t - day) / 3600) * 10 * dpr;
  assert.deepEqual(
    bandRange(day + 3600, day + 7200, canvas, canvasScale),
    { left: 60, right: 80 },
    'a 2x canvas band keeps the same hours at twice the pixels',
  );
});

test('plotX asks uPlot for canvas pixels so HiDPI does not slide the 本场 band', () => {
  const min = 0;
  const max = 7 * 86400;
  const plotLeftCss = 40;
  const plotWidthCss = 700;
  const fake = dpr => ({
    bbox: { left: plotLeftCss * dpr, width: plotWidthCss * dpr },
    valToPos(val, scale, can = false) {
      const pct = (val - min) / (max - min);
      return can ? pct * plotWidthCss * dpr + plotLeftCss * dpr : pct * plotWidthCss;
    },
  });
  const noon = 2 * 86400 + 12.5 * 3600;
  const dpr1 = fake(1);
  const dpr2 = fake(2);
  const mixed = u => u.valToPos(noon, 'x') + u.bbox.left;
  assert.equal(plotX(dpr1, noon), mixed(dpr1), 'dpr 1 is the one case the old mix lucked into');
  assert.equal(plotX(dpr2, noon), dpr2.valToPos(noon, 'x', true));
  assert.notEqual(plotX(dpr2, noon), mixed(dpr2), 'CSS valToPos + canvas bbox.left is short by cssX*(dpr-1)');
});

test('areaLabel prefers the resolved name, then 未知分区 (id), then 未记录分区', () => {
  assert.equal(areaLabel(235, '其他单机'), '其他单机', 'a resolved area_name wins');
  assert.equal(areaLabel(235, ''), '未知分区 (235)', 'an empty resolved name is not a name');
  assert.equal(areaLabel(235, null), '未知分区 (235)');
  assert.equal(areaLabel('235'), '未知分区 (235)', 'a numeric string keeps the id');
  assert.equal(areaLabel(null), '未记录分区', 'no id at all is a data gap, not an unknown area');
  assert.equal(areaLabel(undefined), '未记录分区');
  assert.equal(areaLabel(''), '未记录分区');
  assert.equal(areaLabel('nope'), '未记录分区', 'a non-numeric id has nothing to display');
  assert.equal(areaLabel(UNKNOWN_AREA_BUCKET), '未知分区', 'the merged bucket key reads as a group');
});

test('areaBucketKey folds every id the summary could not resolve into one row', () => {
  const known = new Set(['235', '646', 'unknown']);
  assert.equal(areaBucketKey('235', known), '235', 'a resolved id keeps its own row');
  assert.equal(areaBucketKey(646, known), '646', 'a numeric id folds onto the same key');
  assert.equal(areaBucketKey('999', known), UNKNOWN_AREA_BUCKET, 'an unresolvable id joins the bucket');
  assert.equal(areaBucketKey('unknown', known), 'unknown', 'no recorded id stays its own row');
  assert.equal(areaBucketKey(null, known), 'unknown');
  assert.equal(areaBucketKey('', known), 'unknown');
  assert.equal(areaBucketKey('999', new Set()), '999', 'without a summary nothing is folded');
  assert.equal(areaBucketKey('999', null), '999');
  assert.equal(areaBucketKey(UNKNOWN_AREA_BUCKET, known), UNKNOWN_AREA_BUCKET);
});

test('areaLabelTip explains an area key the summary could not label', () => {
  assert.equal(areaLabelTip(UNKNOWN_AREA_BUCKET), '多个分区不在分区目录中，已合并为一行');
  assert.equal(areaLabelTip('unknown'), '这次转播没有记录分区');
  assert.equal(areaLabelTip(null), '这次转播没有记录分区');
  assert.equal(areaLabelTip('999'), '该分区不在分区目录中，可在设置里补充');
  assert.equal(areaLabelTip(235), '该分区不在分区目录中，可在设置里补充', 'a numeric id folds like its string form');
  assert.equal(areaLabelTip('nope'), '', 'a non-numeric key is not an id');
});

// 10-23-analytics-compact-stable: the compact panels' text equivalents.

test('stripStateLabel and stripCellName share the legend vocabulary', () => {
  assert.equal(stripStateLabel('live'), '转播中');
  assert.equal(stripStateLabel('warn'), '重连');
  assert.equal(stripStateLabel('fail'), '异常中断');
  assert.equal(stripStateLabel('idle'), '', 'idle is deliberately unnamed');
  assert.equal(stripStateLabel('gap'), '未记录');
  assert.equal(stripStateLabel('mystery'), 'mystery', 'an unknown state still names itself');
  assert.equal(stripStateLabel(null), DASH);
  assert.equal(stripCellName('频道一', 'live', '10-01 09:05'), '频道一 · 转播中 · 10-01 09:05');
  assert.equal(stripCellName('', 'gap', '10-01 09:05'), '-- · 未记录 · 10-01 09:05');
  // An unnamed state drops its separator instead of leaving a dangling `·`.
  assert.equal(stripCellName('频道一', 'idle', '10-01 09:05'), '频道一 · 10-01 09:05');
});

test('stripScrollLabel names the strip region with its channel count', () => {
  assert.equal(stripScrollLabel(12), '转播状态列表，共 12 个频道，可用方向键滚动');
  assert.equal(stripScrollLabel(1234), '转播状态列表，共 1,234 个频道，可用方向键滚动');
  assert.equal(stripScrollLabel(null), '转播状态列表，共 -- 个频道，可用方向键滚动');
});

test('stripChannelSummary states availability and failures per channel', () => {
  assert.equal(stripChannelSummary('频道一', 'YouTube', 0.9875, 0), '频道一，YouTube：可用率 98.8%，无异常');
  assert.equal(stripChannelSummary('频道二', 'Twitch', null, 3), '频道二，Twitch：可用率 --，异常 3 次');
  assert.equal(stripChannelSummary('', 'Niconico', 1, 0), '--，Niconico：可用率 100%，无异常');
});

test('hoursFigureSummary totals the buckets and dates the peak', () => {
  const buckets = [
    { start: at(2026, 9, 1, 0, 0), live_secs: { YT: 3600, TW: 1800 } },
    { start: at(2026, 9, 8, 0, 0), live_secs: { YT: 7200, NC: 3600 } },
    { start: at(2026, 9, 9, 0, 0), live_secs: { TW: 600 } },
  ];
  assert.equal(hoursFigureSummary(buckets), '本范围共 4.7 小时，峰值 3 小时（10-08）');
  // One platform per bucket still totals; a tie keeps the earlier bucket.
  assert.equal(
    hoursFigureSummary([{ start: at(2026, 9, 1), live_secs: { YT: 1800 } }, { start: at(2026, 9, 2), live_secs: { NC: 1800 } }]),
    '本范围共 1 小时，峰值 0.5 小时（10-01）',
  );
  // No data is no figure: the empty state keeps its own (label-free) name.
  assert.equal(hoursFigureSummary([]), '');
  assert.equal(hoursFigureSummary(null), '');
  assert.equal(hoursFigureSummary([{ live_secs: { YT: 'x' } }, { start: 'nope', live_secs: {} }]), '');
});

test('calendarFigureSummary counts the recorded and failed days per week', () => {
  const days = [
    { day: at(2026, 9, 1), live_secs: 86400, failures: 0 },
    { day: at(2026, 9, 2), live_secs: 3600, failures: 2 },
    { day: at(2026, 9, 3), live_secs: 0, failures: 1 },
  ];
  assert.equal(calendarFigureSummary(days, 2), '近 1 周 2 天有记录，2 天异常');
  assert.equal(calendarFigureSummary(days, 11), '近 2 周 2 天有记录，2 天异常');
  assert.equal(calendarFigureSummary([], 0), '', 'an empty calendar has no name');
  assert.equal(calendarFigureSummary(null), '');
});

test('rangeKey pins a payload to the range it was fetched for', () => {
  assert.equal(rangeKey({ from: 100, to: 200 }), '100:200');
  assert.equal(rangeKey({ from: 0, to: 0 }), '0:0', 'epoch zero is a real range');
  assert.equal(rangeKey({ from: 100 }), '');
  assert.equal(rangeKey({ from: NaN, to: 200 }), '');
  assert.equal(rangeKey({ from: '100', to: 200 }), '', 'wire strings are not a range we fetched');
  assert.equal(rangeKey(null), '');
});

test('reasonLabel names every class ffmpeg stores, and never leaks an English one', () => {
  for (const [cls, want] of Object.entries({
    'broken pipe': '推流管道中断',
    'conversion failed': '转码失败',
    'connection reset': '连接被重置',
    'connection refused': '连接被拒绝',
    timeout: '连接超时',
    'invalid data': '数据无效',
    'end of file': '数据流提前结束',
    'permission denied': '权限不足',
    'invalid argument': '参数无效',
    'input/output error': '输入/输出错误',
    'no route to host': '主机不可达',
    'no space left on device': '磁盘空间不足',
    'protocol not found': '协议不支持',
    unknown: '未记录原因',
  })) {
    assert.equal(reasonLabel(cls), want, cls);
  }
  // The history layer keeps the HTTP code, so any 4xx/5xx reads as a real reason.
  assert.equal(reasonLabel('HTTP 403'), 'B站 返回 HTTP 403');
  assert.equal(reasonLabel('HTTP 503'), 'B站 返回 HTTP 503');
  assert.equal(reasonLabel('HTTP 42'), '其他原因', 'a two-digit code is not an HTTP failure class');
  // Older spec keys stay readable so history written before the rename keeps copy.
  assert.equal(reasonLabel('connection_reset'), reasonLabel('connection reset'));
  assert.equal(reasonLabel('http_403'), 'B站 返回 HTTP 403');
  for (const odd of [null, undefined, '', '   ', 42, {}, 'some.new.class']) {
    assert.equal(reasonLabel(odd), '其他原因', JSON.stringify(odd));
  }
});

test('reasonRows merges equal labels into one row and keeps the bar on the share scale', () => {
  // The operator's screenshot: two rows, the second from an unmapped class.
  const two = reasonRows([{ class: 'broken pipe', count: 9 }, { class: 'unknown', count: 1 }]);
  assert.deepEqual(two.items.map(r => r.label), ['推流管道中断', '未记录原因']);
  assert.equal(two.total, 10);
  assert.equal(two.items[0].count, 9);
  assert.equal(two.items[0].share, 0.9, 'the bar is the share, not a top-reason normalisation');
  assert.equal(two.items[1].share, 0.1);
  // The reported defect: two distinct unmapped classes must NOT become two 其他 rows.
  const merged = reasonRows([{ class: 'alpha', count: 3 }, { class: 'beta', count: 2 }]);
  assert.equal(merged.items.length, 1);
  assert.equal(merged.items[0].label, '其他原因');
  assert.equal(merged.items[0].count, 5);
  assert.equal(merged.items[0].share, 1);
  // An alias and its real class share copy, so they merge as well.
  const aliased = reasonRows([{ class: 'connection reset', count: 4 }, { class: 'connection_reset', count: 1 }]);
  assert.equal(aliased.items.length, 1);
  assert.equal(aliased.items[0].count, 5);
  // Equal counts sort by label, so the order cannot jitter between refreshes.
  const tied = reasonRows([{ class: 'timeout', count: 2 }, { class: 'broken pipe', count: 2 }]);
  assert.deepEqual(tied.items.map(r => r.label), ['连接超时', '推流管道中断']);
  // The list is bounded: five named rows plus one aggregate tail.
  const many = ['broken pipe', 'conversion failed', 'connection reset', 'connection refused', 'timeout', 'invalid data', 'end of file']
    .map((cls, i) => ({ class: cls, count: 7 - i }));
  const bounded = reasonRows(many);
  assert.equal(bounded.items.length, REASON_MAX + 1);
  const tail = bounded.items.at(-1);
  assert.equal(tail.tail, true);
  assert.equal(tail.label, '其他 2 类');
  assert.equal(tail.count, 3);
  assert.equal(bounded.total, 28);
  assert.ok(Math.abs(bounded.items.reduce((sum, r) => sum + r.share, 0) - 1) < 1e-9, 'shares add up to the whole');
  assert.equal(bounded.items[0].count, 7, 'the biggest reason leads');
  assert.equal(reasonRows(many, 99).items.length, 7, 'an explicit limit can lift the cap');
  // Nothing countable is no breakdown at all.
  assert.deepEqual(reasonRows(null), { total: 0, items: [] });
  assert.deepEqual(reasonRows([]), { total: 0, items: [] });
  assert.deepEqual(
    reasonRows([{ class: 'timeout', count: 0 }, { class: 'timeout', count: NaN }, {}]),
    { total: 0, items: [] },
  );
});

test('every diagnostic class the backend can store resolves to Chinese copy', async () => {
  const rust = await readFile(new URL('../../src/plugins/ffmpeg.rs', import.meta.url), 'utf8');
  const start = rust.indexOf('fn native_diagnostic_class');
  const body = rust.slice(start, rust.indexOf('struct StderrReporter', start));
  assert.ok(start > 0 && body.length > 0, 'native_diagnostic_class is the vocabulary source');
  const classes = [...body.matchAll(/\(\s*"[^"]+",\s*"([^"]+)"\s*\)/g)].map(m => m[1]);
  assert.ok(classes.length >= 13, `expected the ffmpeg class table, got ${classes.length}`);
  for (const cls of classes) {
    assert.notEqual(reasonLabel(cls), '其他原因', `${cls} would render as 其他原因`);
  }
  // The prefix arm produces `HTTP {code}`, and the history layer stores `unknown`.
  for (const prefix of ['http error ', 'server returned ', 'http/1.1 ', 'http/2 ']) {
    assert.ok(body.includes(`"${prefix}"`), prefix);
  }
  assert.notEqual(reasonLabel('HTTP 500'), '其他原因');
  assert.notEqual(reasonLabel('unknown'), '其他原因');
});
