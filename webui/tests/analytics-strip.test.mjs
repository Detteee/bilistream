import test from 'node:test';
import assert from 'node:assert/strict';
import { STRIP_CELLS, aggregateCells, stripCellTitle, stripRuns, stripUptime, summaryText, toggleLabel } from '../src/js/analytics-strip.js';

// One channel row as stripCells() shapes it: state plus the cell's time range.
const row = (name, states) => ({
  name,
  cells: states.map((state, i) => ({ state, start: i * 100, end: (i + 1) * 100 })),
});

test('aggregateCells: 一格取全频道最严重的状态，异常不被在播掩盖', () => {
  const rows = [
    row('甲', ['live', 'fail', 'idle', 'gap']),
    row('乙', ['idle', 'warn', 'idle', 'gap']),
    row('丙', ['fail', 'live', 'gap', 'gap']),
  ];
  const out = aggregateCells(rows, 4);
  assert.equal(out.length, 4);
  assert.deepEqual(out.map(c => c.state), ['fail', 'fail', 'idle', 'gap']);
  assert.deepEqual(out.map(c => c.live), [1, 1, 0, 0]);
  assert.deepEqual(out.map(c => c.trouble), [1, 2, 0, 0]);
  // the aggregate keeps the per-channel cell's range, so a hit can be resolved
  assert.equal(out[1].start, 100);
  assert.equal(out[1].end, 200);
});

// The one-line strip is read against the channel strips below it: if 在播 won a
// shared cell, every reconnect that happens while other channels are live would
// disappear from the summary (m01724).
test('aggregateCells: 同格的在播不会吞掉重连/中断', () => {
  const state = rows => aggregateCells(rows, 1)[0].state;
  assert.equal(state([row('甲', ['live']), row('乙', ['warn'])]), 'warn', '一次重连要在汇总行上看得见');
  assert.equal(state([row('甲', ['live']), row('乙', ['fail'])]), 'fail', '一次中断优先于在播');
  assert.equal(state([row('甲', ['live']), row('乙', ['idle'])]), 'live', '安静的格才由在播上色');
  assert.equal(state([row('甲', ['warn']), row('乙', ['fail'])]), 'fail', '两害相权取其重');
});

test('aggregateCells: 异常状态优先于空闲，计数与格数一致', () => {
  const [cell] = aggregateCells([row('甲', ['warn']), row('乙', ['fail'])], 1);
  // A cell carries numbers only: the run's tooltip is named in renderStrips.
  assert.deepEqual(cell, { state: 'fail', live: 0, trouble: 2, start: 0, end: 100 });
});

test('aggregateCells: 无频道在播时不解释 idle，未记录仍然点名', () => {
  const out = aggregateCells([row('甲', ['idle', 'gap'])], 2);
  assert.deepEqual(out.map(c => c.state), ['idle', 'gap']);
});

test('aggregateCells: 容忍空输入、坏行与非法格数', () => {
  assert.deepEqual(aggregateCells(undefined, 2).map(c => c.state), ['gap', 'gap']);
  assert.deepEqual(aggregateCells([{ name: '无格' }, null, { name: '坏', cells: [{ state: 'bogus' }] }], 1).map(c => c.state), ['gap']);
  assert.deepEqual(aggregateCells([row('甲', ['live'])], 0), []);
  assert.equal(aggregateCells([row('甲', ['live'])], 2.9).length, 2);
  assert.equal(aggregateCells([row('甲', ['live'])]).length, STRIP_CELLS);
});

test('stripCellTitle: 频道数只用于计数，状态用统一词表', () => {
  // Without names the live run can only count; with names it lists them, and a
  // run too long to list says how many were left out.
  assert.equal(stripCellTitle('live', 2, 0), '2 个频道');
  assert.equal(stripCellTitle('live', 2, 0, ['甲', '乙']), '甲、乙');
  assert.equal(stripCellTitle('live', 2, 0, ['甲', '甲', '乙']), '甲、乙');
  assert.equal(stripCellTitle('live', 7, 0, ['甲', '乙', '丙', '丁', '戊', '己', '庚']), '甲、乙、丙、丁、戊、己 等 7 个频道');
  assert.equal(stripCellTitle('warn', 0, 1), '1 个频道重连');
  assert.equal(stripCellTitle('fail', 0, 3, ['甲', '乙']), '3 个频道异常中断');
  assert.equal(stripCellTitle('focus', 0, 0), '0 个频道focus');
  // idle is unnamed: no explanation, no dangling separator; 未记录 names itself.
  assert.equal(stripCellTitle('gap', 0, 0), '未记录');
  assert.equal(stripCellTitle('idle', 2, 0), '');
  assert.equal(stripCellTitle('idle', 0, 3, ['甲']), '');
});

test('stripRuns: 整条同状态就是一段', () => {
  const cells = row('甲', ['gap', 'gap', 'gap']).cells;
  const runs = stripRuns(cells);
  assert.equal(runs.length, 1);
  assert.equal(runs[0].state, 'gap');
  assert.equal(runs[0].count, 3);
  assert.equal(runs[0].index, 0);
  assert.equal(runs[0].start, 0);
  assert.equal(runs[0].end, 300);
  assert.equal(runs[0].cells.length, 3);
});

test('stripRuns: 合并连续同状态的格，首尾与格数都能还原', () => {
  const cells = row('甲', ['live', 'live', 'live', 'idle', 'fail', 'fail']).cells;
  const runs = stripRuns(cells);
  assert.deepEqual(runs.map(r => r.state), ['live', 'idle', 'fail']);
  assert.deepEqual(runs.map(r => r.count), [3, 1, 2]);
  assert.deepEqual(runs.map(r => r.index), [0, 3, 4]);
  // start/end come from the run's own cells; the middle run keeps both.
  assert.equal(runs[0].start, 0);
  assert.equal(runs[0].end, 300);
  assert.equal(runs[1].start, 300);
  assert.equal(runs[1].end, 400);
  assert.equal(runs[2].end, 600);
  // the slice survives so a caller can still reach the 场次 behind a run
  assert.equal(runs[0].cells.length, 3);
  assert.equal(runs[0].cells[2], cells[2]);
  // no cell is lost or duplicated by the merge
  assert.equal(runs.reduce((n, run) => n + run.count, 0), cells.length);
});

test('stripRuns: 交替状态逐格成段，端点的段贴住数组两端', () => {
  const runs = stripRuns(row('甲', ['live', 'fail', 'live']).cells);
  assert.deepEqual(runs.map(r => r.state), ['live', 'fail', 'live']);
  assert.deepEqual(runs.map(r => r.count), [1, 1, 1]);
  assert.deepEqual(runs.map(r => r.index), [0, 1, 2]);
  assert.equal(runs[0].start, 0);
  assert.equal(runs[runs.length - 1].end, 300, 'the last run ends at the strip end');
});

test('stripRuns: 未知或缺失状态按 gap 合并，坏输入不抛', () => {
  assert.deepEqual(stripRuns(undefined), []);
  assert.deepEqual(stripRuns([]), []);
  assert.deepEqual(stripRuns('garbage'), []);
  const runs = stripRuns([
    { state: 'live', start: 0, end: 10 },
    {},
    { state: 'bogus', start: 10, end: 20 },
    null,
  ]);
  assert.deepEqual(runs.map(r => r.state), ['live', 'gap']);
  assert.deepEqual(runs.map(r => r.count), [1, 3]);
  assert.equal(runs[1].index, 1);
  // a malformed trailing cell never erases the last range we know
  assert.equal(runs[1].end, 20);
  assert.equal(runs[1].cells.length, 3);
  assert.equal(runs.reduce((n, run) => n + run.count, 0), 4);
});

test('stripUptime: 跨平台同时直播只算一次，故障只在两端都不可用时扣减', () => {
  const sessions = [
    { started_at: 0, ended_at: 100, gaps: [[20, 40, 'failed']] },
    { started_at: 50, ended_at: 150, gaps: [[100, 130, 'failed']] },
  ];
  // live union 0–150 = 150; healthy 20–40 and 100–130 are lone outages, so
  // 100/150 remains available.
  assert.ok(Math.abs(stripUptime(sessions, 0, 200) - 2 / 3) < 1e-12);
  // Overlapping failures from two sessions only count where neither platform
  // was healthy: 20–40 and 60–80 fail alone, 40–60 fails on both → 80% healthy.
  const overlap = [
    { started_at: 0, ended_at: 100, gaps: [[20, 60, 'failed']] },
    { started_at: 0, ended_at: 100, gaps: [[40, 80, 'failed']] },
  ];
  assert.equal(stripUptime(overlap, 0, 100), 0.8);
  // A failure on one platform is not downtime while the other is still live.
  const covered = [
    { started_at: 0, ended_at: 100, gaps: [[20, 40, 'failed']] },
    { started_at: 0, ended_at: 100 },
  ];
  assert.equal(stripUptime(covered, 0, 100), 1);
});

test('stripUptime: 只扣 failed，未知结束按范围结束，空数据没有可用率', () => {
  assert.equal(stripUptime([{ started_at: 0, ended_at: 100, gaps: [[20, 50, 'warn']] }], 0, 100), 1);
  assert.equal(stripUptime([{ started_at: 50 }], 0, 100), 1, '未结束的场次按范围结束裁剪');
  assert.equal(stripUptime([{ started_at: -50, ended_at: 150 }], 0, 100), 1);
  assert.equal(stripUptime([], 0, 100), null);
  assert.equal(stripUptime([{ started_at: 0, ended_at: 10 }], 20, 20), null);
  assert.equal(stripUptime([{ started_at: 'bad' }], 0, 100), null);
  assert.equal(stripUptime([{ started_at: null, ended_at: 100 }], 0, 100), null, '缺失开始时间不算 0');
  assert.equal(stripUptime([{ started_at: 0, ended_at: 100, gaps: [[null, 50, 'failed']] }], 0, 100), 1, '坏故障起点不扣时长');
});

test('summaryText: 可见文字只留频道数，无活动只进无障碍标签', () => {
  const trouble = summaryText(23, 3);
  assert.equal(trouble.text, '23 个频道');
  assert.equal(trouble.label, '转播状态汇总：23 个频道，3 个无活动');
  assert.doesNotMatch(trouble.text, /转播中|无活动|异常/);
  const healthy = summaryText(57);
  assert.equal(healthy.text, '57 个频道');
  assert.equal(healthy.label, '转播状态汇总：57 个频道');
  // 0 / 负数 / NaN 异常数都不出现在标签里
  assert.equal(summaryText(5, 0).label, '转播状态汇总：5 个频道');
  assert.equal(summaryText(5, -1).label, '转播状态汇总：5 个频道');
  assert.equal(summaryText(5, NaN).label, '转播状态汇总：5 个频道');
});

test('toggleLabel: 展开时收起，收起时显示更多', () => {
  assert.equal(toggleLabel(false), '显示更多');
  assert.equal(toggleLabel(true), '收起');
  assert.equal(toggleLabel(undefined), '显示更多');
});