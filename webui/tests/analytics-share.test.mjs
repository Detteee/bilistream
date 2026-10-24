import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { test } from 'node:test';
import { SHARE_MAX, mergeSharesByName, shareBuckets } from '../src/js/analytics-share.js';
import { ringSlices, treemapTiles } from '../src/js/analytics-format.js';

// Wire shape of `channel_shares` / `area_shares` in /api/history/summary:
// `{ key, label, platform, seconds }`, seconds as a number.
const row = (label, platform, seconds, key = `${platform}:${label}`) => ({ key, label, platform, seconds });
const channelRows = n => Array.from({ length: n }, (_, i) => row(`频道${i}`, 'youtube', (n - i) * 60, `youtube:${i}`));
const sum = rows => rows.reduce((n, r) => n + r.seconds, 0);

test('mergeSharesByName folds one channel name across platforms into one row (R8)', () => {
  const merged = mergeSharesByName([
    row('Kamito', 'youtube', 95040),   // 26.4 h
    row('Kamito', 'twitch', 18360),    // 5.1 h
    row('狐白うる', 'youtube', 3600),
  ]);
  assert.equal(merged.length, 2, 'the two Kamito rows are one competitor');
  const kamito = merged.find(r => r.label === 'Kamito');
  assert.equal(kamito.seconds, 113400, '26.4 h + 5.1 h = 31.5 h, the 转播时长排行 total');
  assert.equal(kamito.platform, 'youtube', 'one representative platform, the first that had one');
  assert.equal(kamito.key, 'youtube:Kamito', 'the first key is kept for debugging');
  assert.equal(typeof kamito.seconds, 'number');
  assert.equal(sum(merged), 60 * 60 * (31.5 + 1), 'merging conserves the total seconds');

  // Different names (and names differing only in case) stay separate rows.
  const apart = mergeSharesByName([row('Kamito', 'youtube', 60), row('kamito', 'twitch', 30), row('Other', 'youtube', 10)]);
  assert.deepEqual(apart.map(r => r.label), ['Kamito', 'kamito', 'Other']);
});

test('mergeSharesByName trims labels and falls back to key when the name is empty', () => {
  const spaced = mergeSharesByName([row(' Kamito ', 'youtube', 60), row('Kamito', 'twitch', 30)]);
  assert.deepEqual(spaced.map(r => [r.label, r.seconds]), [['Kamito', 90]], 'surrounding whitespace does not split a channel');

  const unnamed = mergeSharesByName([
    { key: 'youtube:UCabc', label: '   ', platform: 'youtube', seconds: 60 },
    { key: 'twitch:xyz', label: null, platform: 'twitch', seconds: 30 },
    { key: 'niconico:1', platform: 'niconico', seconds: 10 },
  ]);
  assert.deepEqual(unnamed.map(r => r.label), ['youtube:UCabc', 'twitch:xyz', 'niconico:1'], 'an unlabelled row can only stand for its key');
  assert.equal(unnamed[0].seconds, 60);
});

test('mergeSharesByName is order independent and always yields numeric seconds', () => {
  const rows = [row('b', 'youtube', 30), row('a', 'youtube', 60), row('b', 'twitch', '90'), row('a', 'twitch', 10)];
  const digest = input => mergeSharesByName(input)
    .map(({ label, seconds }) => [label, seconds])
    .sort((x, y) => (x[0] < y[0] ? -1 : x[0] > y[0] ? 1 : 0));
  assert.deepEqual(digest(rows), [['a', 70], ['b', 120]]);
  assert.deepEqual(digest([...rows].reverse()), digest(rows), 'input order does not change the totals');
  assert.ok(mergeSharesByName(rows).every(r => typeof r.seconds === 'number'), 'a numeric string on the wire still sums as a number');

  assert.deepEqual(mergeSharesByName(null), []);
  assert.deepEqual(mergeSharesByName([]), []);
  assert.deepEqual(mergeSharesByName([null, undefined]), []);
});

test('shareBuckets keeps a list of up to SHARE_MAX rows untouched (R7)', () => {
  const rows = shareBuckets([row('a', '', 60, 'a'), row('b', '', 30, 'b'), row('c', '', 30, 'c')]);
  assert.deepEqual(rows.map(r => r.label), ['a', 'b', 'c'], 'sorted by seconds, largest first');
  assert.deepEqual(rows.map(r => r.share), [0.5, 0.25, 0.25]);
  assert.equal(rows.reduce((n, r) => n + r.share, 0), 1, 'the column totals 100%');
  assert.ok(rows.every(r => !r.tail), 'a short column has no aggregate row');

  const eight = shareBuckets(channelRows(8));
  assert.equal(SHARE_MAX, 8);
  assert.equal(eight.length, 8, 'exactly eight rows still fit');
  assert.ok(eight.every(r => !r.tail));
  assert.equal(eight[7].label, '频道7');
});

test('shareBuckets folds a longer list into seven rows plus 其他 (R7)', () => {
  const raw = channelRows(10);
  const rows = shareBuckets(raw);
  assert.equal(rows.length, 8, 'both columns render at most eight bars');
  assert.deepEqual(rows.slice(0, 7).map(r => r.label), raw.slice(0, 7).map(r => r.label));
  const tail = rows[7];
  assert.equal(tail.tail, true, 'only the aggregate row is a tail');
  assert.equal(rows.filter(r => r.tail).length, 1);
  assert.equal(tail.label, '其他 3 项', 'the folded count is visible in the label');
  assert.equal(tail.seconds, sum(raw.slice(7)), '其他 equals the sum of the rows it hides');
  assert.ok(Math.abs(rows.reduce((n, r) => n + r.share, 0) - 1) < 1e-12, 'the aggregate keeps the column at 100%');
  assert.ok(Math.abs(tail.share - tail.seconds / sum(raw)) < 1e-12);
  assert.ok(rows.slice(0, 7).every((r, i) => i === 0 || r.seconds <= rows[i - 1].seconds), 'the kept rows stay sorted');
});

test('shareBuckets drops empty time, honours max and never marks a kept row as tail', () => {
  const rows = shareBuckets([
    row('a', '', 60, 'a'),
    row('zero', '', 0, 'z'),
    row('negative', '', -5, 'n'),
    row('nan', '', NaN, 'x'),
    row('string', '', '30', 's'),
  ]);
  assert.deepEqual(rows.map(r => r.label), ['a', 'string'], 'zero, negative and non-numeric seconds are not bars');
  assert.deepEqual(rows.map(r => r.seconds), [60, 30], 'seconds leave as numbers');

  const capped = shareBuckets(channelRows(5), 3);
  assert.equal(capped.length, 3);
  assert.deepEqual(capped.slice(0, 2).map(r => r.label), ['频道0', '频道1']);
  assert.equal(capped[2].label, '其他 3 项', 'max - 1 rows plus the aggregate');

  assert.deepEqual(shareBuckets(channelRows(3), 1).map(r => [r.label, r.tail]), [['其他 3 项', true]], 'a single slot is the aggregate');

  assert.deepEqual(shareBuckets(null), []);
  assert.deepEqual(shareBuckets([], 8), []);
  assert.deepEqual(shareBuckets([row('zero', '', 0, 'z')]), []);
});

test('频道时长 merges before bucketing so its rows and percentages match 转播时长排行 (R8)', () => {
  const channels = [
    row('Kamito', 'youtube', 95040),
    row('Kamito', 'twitch', 18360),
    ...channelRows(9).map(r => ({ ...r, seconds: r.seconds * 100 })),
  ];
  const merged = shareBuckets(mergeSharesByName(channels));
  assert.equal(merged.length, 8);
  const kamito = merged.find(r => r.label === 'Kamito');
  assert.equal(kamito.seconds, 113400, 'the merged channel is one bar, not two');
  assert.ok(Math.abs(merged.reduce((n, r) => n + r.share, 0) - 1) < 1e-12, '频道时长 still totals 100%');
  // 分区时长 keeps the server rows, but its own column also totals 100%.
  const areas = shareBuckets([{ key: 'a', label: 'A', seconds: 300 }, { key: 'b', label: 'B', seconds: 100 }]);
  assert.deepEqual(areas.map(r => r.share), [0.75, 0.25]);

  // The same buckets feed the ring and the treemap, so arcs and tiles agree.
  const slices = ringSlices(merged);
  assert.equal(slices.length, merged.length, 'one arc per bucket row, 其他 included');
  assert.ok(Math.abs(slices.reduce((n, s) => n + Number(s.dash.split(' ')[0]), 0) - 100) < 1e-3, 'the arcs close the ring');
  const tiles = treemapTiles(merged, 100, 50);
  assert.equal(tiles.length, merged.length, 'one tile per bucket row, 其他 included');
  assert.ok(Math.abs(tiles.reduce((n, t) => n + t.w * t.h, 0) - 5000) < 1e-6, 'the tiles fill the 2:1 box');
});

test('③ 时长与排行: the view buckets both columns and the ramp matches eight rows', async () => {
  const view = await readFile(new URL('../src/js/analytics.js', import.meta.url), 'utf8');
  const css = await readFile(new URL('../src/styles.css', import.meta.url), 'utf8');
  const format = await readFile(new URL('../src/js/analytics-format.js', import.meta.url), 'utf8');

  assert.match(view, /import \{ SHARE_MAX, mergeSharesByName, shareBuckets \} from '\.\/analytics-share\.js';/);
  assert.match(view, /const channels = shareBuckets\(mergeSharesByName\(summary\?\.channel_shares\), SHARE_MAX\);/);
  assert.match(view, /const areas = shareBuckets\(summary\?\.area_shares, SHARE_MAX\);/, '分区时长 keeps the server rows');
  assert.doesNotMatch(view, /treemapRows|TREEMAP_MAX/, 'treemapRows became shareBuckets');
  assert.doesNotMatch(format, /export function treemapRows/, 'the old bucketing helper is gone');

  const ramp = view.match(/const RING_MIX = \[([^\]]*)\]/);
  assert.ok(ramp, 'the ring ramp stays one constant');
  assert.equal(ramp[1].split(',').filter(v => v.trim()).length, 8, 'eight rows need exactly eight ramp steps');

  // R7 alignment is a CSS contract: an explicit pair, a fixed ring strip and
  // fixed legend rows, so the two columns cannot drift apart.
  assert.match(css, /\.analytics \.analytics-shares \{[^}]*grid-template-columns: repeat\(2, minmax\(0, 1fr\)\);/);
  assert.match(css, /\.analytics \.analytics-share \{[^}]*flex-direction: column;/);
  assert.match(css, /\.analytics \.analytics-share-ring \{[^}]*height: var\(--share-ring-size/);
  assert.match(css, /\.analytics \.analytics-share-chart \{[^}]*height: 132px;/);
  assert.match(css, /\.analytics \.analytics-share-legend \{[^}]*grid-auto-rows: var\(--share-row-h/);
  assert.match(css, /\.analytics-share-key--tail/, 'the aggregate row keeps the tail styling in the legend too');
});