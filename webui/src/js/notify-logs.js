// notify-logs.js — the QQ half of the log stream, shown on the 通知 page.
//
// `scope=notify` is the server's split by emitting module (`logging::scope`),
// not a text search: a QQ failure and a stream failure often read the same, and
// only the module tag tells them apart. Keeping it here means 系统日志 stays the
// stream/runtime half and this panel is everything the bot did.

import { createLogView } from './log-view.js';

const notifyView = createLogView({
  view: 'notify',
  scope: 'notify',
  ids: {
    output: 'notify-log-output',
    scroll: 'notify-log-scroll',
    filter: 'notify-log-filter-input',
    copy: 'notify-log-copy-btn',
    clear: 'notify-log-clear-btn',
    refresh: 'notify-log-refresh-btn',
    autoScroll: 'notify-log-auto-scroll',
  },
});

const initNotifyLogs = () => notifyView.bind();
const startNotifyLogRefresh = () => notifyView.start();
const refreshNotifyLogs = () => notifyView.refresh();
const clearNotifyLogs = () => notifyView.clear();

export { initNotifyLogs, startNotifyLogRefresh, refreshNotifyLogs, clearNotifyLogs };
