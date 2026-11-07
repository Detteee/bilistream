// notify-logs.js — the QQ half of the log stream, shown under 系统日志 on 日志.
//
// `scope=notify` is the server's split by emitting module (`logging::scope`),
// not a text search: a QQ failure and a stream failure often read the same, and
// only the module tag tells them apart. Both tables live on the same page now,
// one after the other, so a bot failure can be read next to the runtime around it.

import { createLogView } from './log-view.js';

const notifyView = createLogView({
  view: 'logs',
  scope: 'notify',
  ids: {
    output: 'notify-log-output',
    scroll: 'notify-log-scroll',
    filter: 'notify-log-filter-input',
    copy: 'notify-log-copy-btn',
    clear: 'notify-log-clear-btn',
    refresh: 'notify-log-refresh-btn',
    autoScroll: 'notify-log-auto-scroll',
    status: 'notify-log-status',
  },
});

const initNotifyLogs = () => notifyView.bind();
const startNotifyLogRefresh = () => notifyView.start();
const refreshNotifyLogs = () => notifyView.refresh();
const clearNotifyLogs = () => notifyView.clear();

export { initNotifyLogs, startNotifyLogRefresh, refreshNotifyLogs, clearNotifyLogs };
