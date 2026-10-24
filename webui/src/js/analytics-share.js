// analytics-share.js — pure share helpers for the 时长与排行 columns (R7/R8).
// No DOM, no network, no imports: this file is bundled into the lazy
// analytics.js chunk, and importing an app module would make esbuild emit a
// third shared chunk, which build.mjs rejects.

/**
 * Rows rendered per column, the 其他 aggregate included (R7: both columns show
 * at most eight bars). The tail is the eighth row when the list is longer.
 */
export const SHARE_MAX = 8;

/**
 * Merge share rows by channel NAME (R8). The backend keys 频道时长 by
 * `{platform}:{channel_id}`, so one person streaming to YouTube and Twitch
 * arrives as two rows; 转播时长排行 groups by name (`channelRankKey`), and the
 * two columns must agree. Rows are trimmed and grouped case-sensitively; the
 * label of a group is the trimmed name (identical by construction), the
 * platform of the first row that carries one is kept as a representative, and
 * a row without a label can only stand for its own `key`. `seconds` always
 * leaves as a finite number, so a numeric string on the wire still sums.
 */
export function mergeSharesByName(rows) {
  const merged = new Map();
  for (const row of rows || []) {
    if (!row) continue;
    const key = String(row.key ?? '');
    const label = typeof row.label === 'string' ? row.label.trim() : '';
    const name = label || key;
    if (!name) continue;
    const seconds = Number(row.seconds);
    const add = Number.isFinite(seconds) ? seconds : 0;
    const seen = merged.get(name);
    if (seen) {
      seen.seconds += add;
      if (!seen.platform && row.platform) seen.platform = row.platform;
      continue;
    }
    merged.set(name, { key, label: name, platform: row.platform || '', seconds: add });
  }
  return [...merged.values()];
}

/**
 * Bucket share rows for one column: drop rows without time, sort by seconds and
 * keep at most `max`. A longer list keeps the top `max - 1` rows and folds the
 * rest into one `其他 N 项` aggregate with `tail: true`, which still carries a
 * bar, an arc and a legend row — so `其他` is never invisible. `share` is
 * recomputed over the rows kept, which makes `Σ share ≈ 1` for the column even
 * after the merge and the aggregate. Callers merge first (频道时长, R8).
 */
export function shareBuckets(shares, max = SHARE_MAX) {
  const limit = Math.max(1, Math.floor(Number(max)) || SHARE_MAX);
  const rows = (shares || [])
    .filter(row => Number(row?.seconds) > 0)
    .map(row => ({ ...row, seconds: Number(row.seconds) }))
    .sort((a, b) => b.seconds - a.seconds);
  const total = rows.reduce((n, row) => n + row.seconds, 0);
  if (!(total > 0)) return [];
  const head = rows.length > limit ? rows.slice(0, limit - 1) : rows;
  const out = head.map(row => ({ ...row, share: row.seconds / total }));
  const rest = rows.slice(head.length);
  if (rest.length) {
    const seconds = rest.reduce((n, row) => n + row.seconds, 0);
    out.push({ label: `其他 ${rest.length} 项`, tail: true, seconds, share: seconds / total });
  }
  return out;
}