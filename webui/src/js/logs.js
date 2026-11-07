// logs.js — the 系统日志 page.
//
// The table is shared with the QQ log panel below it (see `log-view.js`); this
// module is only this page's wiring plus the parsers the tests import. Records
// emitted by the notify module are asked for by `scope=notify` by the sibling
// panel, so this one is `scope=system` and the two tables never show the same line.

import { createLogView, parseLogLine, logLineLevel } from './log-view.js';

const systemView = createLogView({
  view: 'logs',
  scope: 'system',
  ids: {
    output: 'log-output',
    scroll: 'log-scroll',
    filter: 'log-filter-input',
    copy: 'copy-logs-btn',
    clear: 'clear-logs-btn',
    refresh: 'refresh-logs-btn',
    autoScroll: 'auto-scroll-checkbox',
    status: 'log-status',
  },
});

const initLogControls = () => systemView.bind();
const startLogRefresh = () => systemView.start();
const clearLogs = () => systemView.clear();
const refreshLogs = () => systemView.refresh();
const renderLogs = cleared => systemView.render(cleared);

export {
  initLogControls,
  startLogRefresh,
  clearLogs,
  refreshLogs,
  renderLogs,
  parseLogLine,
  logLineLevel,
};
