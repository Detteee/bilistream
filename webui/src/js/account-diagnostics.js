// account-diagnostics.js — the Bilibili account permission rows as data.
//
// The backend normalizes every upstream permission line to `status` /
// `recover_time`, or omits the line entirely when the answer did not carry it,
// and reports whether the last refresh reached Bilibili at all
// (`account_diagnostics_state`). Turning that into the four hover-panel rows is
// pure data work with no DOM and no credentials, so it lives here and stays
// shareable with the public page (see sharedPublicModules in build.mjs).

import { formatLockEnd } from './format.js';

/// Shown under the traffic row: losing the recommendation slot is not a lock.
export const TRAFFIC_NOTE = '流量推荐受限：失去 24 小时 / 7 天推荐资格，直播间未被锁定。';

const ROWS = [
  { key: 'traffic', label: '流量推荐', row: 'account-menu-traffic-row', value: 'account-menu-traffic-end', untilId: 'account-menu-traffic-until', noteId: 'account-menu-traffic-note', field: 'traffic_permission' },
  { key: 'live-perm', label: '直播权限', row: 'account-menu-live-perm-row', value: 'account-menu-live-perm-end', untilId: 'account-menu-live-perm-until', field: 'live_permission' },
  { key: 'cover-perm', label: '封面权限', row: 'account-menu-cover-perm-row', value: 'account-menu-cover-perm-end', untilId: 'account-menu-cover-perm-until', field: 'cover_permission' },
  { key: 'room-ban', label: '房间封禁', row: 'account-menu-room-ban-row', value: 'account-menu-room-ban-end', untilId: 'account-menu-room-ban-until', field: 'room_ban' },
];

/// One permission line: `normal`, `restricted`, or `missing` when the upstream
/// answer omitted the field — a malformed answer must never read as 正常.
export function lineState(line) {
  if (!line || !Number.isFinite(line.status)) {
    return 'missing';
  }
  return line.status === 0 ? 'normal' : 'restricted';
}

/// The line state, or the refresh's own state when Bilibili was never reached.
function rowState(line, source) {
  if (source === 'ok') {
    return lineState(line);
  }
  return source === 'request-failed' ? 'request-failed' : 'unavailable';
}

function rowText(line, state) {
  switch (state) {
    case 'request-failed':
      return '请求失败';
    case 'unavailable':
      return '未配置登录信息';
    case 'missing':
      return '未获取';
    case 'restricted': {
      const till = formatLockEnd(line?.recover_time);
      return till ? `受限至 ${till}` : '受限';
    }
    default:
      return '正常';
  }
}

/// The four rows in a stable order, whichever state the last refresh left them
/// in. `source` is `ok`, `request-failed`, or `unavailable`.
export function diagnosticRows(diagnostics, source = 'unavailable') {
  return ROWS.map(row => {
    const line = diagnostics?.[row.field] ?? null;
    const state = rowState(line, source);
    return {
      ...row,
      state,
      text: rowText(line, state),
      until: state === 'restricted' ? (formatLockEnd(line?.recover_time) || '') : '',
      note: row.key === 'traffic' && state === 'restricted' ? TRAFFIC_NOTE : '',
    };
  });
}

/// One line for the collapsed row: it stays readable even when nothing could be
/// read, so the row never goes blank.
export function diagnosticSummary(diagnostics, source = 'unavailable') {
  if (source !== 'ok') {
    return source === 'request-failed' ? '请求失败' : '未配置登录信息';
  }
  const rows = diagnosticRows(diagnostics, source);
  const restricted = rows.filter(row => row.state === 'restricted');
  const missing = rows.filter(row => row.state === 'missing');
  const parts = [];
  if (restricted.length) {
    parts.push(`${restricted.map(row => row.label).join(' · ')} 受限`);
  } else {
    parts.push(missing.length === rows.length ? '本次未获取到诊断' : '全部正常');
  }
  if (missing.length && restricted.length) {
    parts.push('部分字段未获取');
  }
  return parts.join(' · ');
}
