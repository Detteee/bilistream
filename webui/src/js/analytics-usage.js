import uPlot from 'uplot';
import { formatCount, formatPercent, formatAbsolute, formatMonthDay, formatClockShort, customRange } from './analytics-format.js';
import {
  PURPOSES, SCENES, compactTokens, exactTokens, tokenNumber, purposeName, purposeOf, sceneName, protocolName,
  outcomeName, usageStateName, modelPair, parseModelPair, modelSettingsTarget, summaryMetrics, activityCounts, totalValue, trendRows,
  purposeRows, coverageNotes, contextHealth, operationRows, operationSummary, contextSources,
  omissionRows, cacheInfo,
} from './analytics-usage-format.js';
import { createUsageData } from './analytics-usage-data.js';
import { dailyUsage, dailyUsageText, dailyUsageDescription } from './analytics-usage-heatmap.js';
import { calendarDate, calendarRangeLabel, rangeInputValues, calendarNavigation, bindCalendarKeys } from './analytics-calendar.js';

const STAGES = {
  initial: '首次请求', tool_continuation: '工具续轮', fallback: '回退重试', image_facts: '图片识别',
  live_view: '查看直播', video_view: '查看视频', local_extract: '提取资料', external_reconcile: '核对资料',
  consolidation: '整理记忆', judge: '接话判定', probe: '模型测试', other: '其他阶段',
};
const element = (tag, className = '', text = null) => {
  const node = document.createElement(tag);
  node.className = className;
  if (text !== null) node.textContent = text;
  return node;
};
const button = (text, action, className = 'btn-secondary compact-btn') => {
  const node = element('button', className, text);
  node.type = 'button';
  node.addEventListener('click', action);
  return node;
};
const note = text => element('p', 'usage-note', text);
function panel(title, subtitle) {
  const box = element('section', 'usage-panel');
  const head = element('div', 'usage-panel-head');
  const heading = element('div');
  heading.append(element('h3', '', title));
  if (subtitle) heading.append(note(subtitle));
  head.append(heading);
  const body = element('div', 'usage-panel-body');
  box.append(head, body);
  return { box, head, body };
}
function facts(rows) {
  const list = element('dl', 'usage-facts');
  for (const [label, value] of rows) {
    const row = element('div');
    row.append(element('dt', '', label), element('dd', '', value));
    list.append(row);
  }
  return list;
}
function table(headings, rows) {
  const grid = element('table', 'usage-table');
  const head = element('thead');
  const line = element('tr');
  for (const label of headings) {
    const cell = element('th', '', label);
    cell.scope = 'col';
    line.append(cell);
  }
  head.append(line);
  const body = element('tbody');
  for (const cells of rows) {
    const row = element('tr');
    cells.forEach((value, index) => {
      const cell = element('td');
      cell.dataset.label = headings[index];
      if (value instanceof Node) cell.append(value);
      else cell.textContent = value;
      row.append(cell);
    });
    body.append(row);
  }
  grid.append(head, body);
  return grid;
}
function track(value, total, className = '') {
  const bar = element('span', `usage-track ${className}`);
  const fill = element('span', 'usage-fill');
  fill.style.width = `${total > 0 && tokenNumber(value) ? Math.min(100, value / total * 100) : 0}%`;
  bar.setAttribute('aria-hidden', 'true');
  bar.append(fill);
  return bar;
}
function replaceKeepingFocus(host, children) {
  const focused = host.contains(document.activeElement) ? document.activeElement.id : '';
  const scrollTop = host.scrollTop;
  host.replaceChildren(...children);
  if (focused) document.getElementById(focused)?.focus({ preventScroll: true });
  host.scrollTop = scrollTop;
}
function options(select, entries) {
  const signature = JSON.stringify(entries);
  if (select.dataset.options === signature) return;
  const value = select.value;
  select.replaceChildren(...entries.map(([key, label]) => new Option(label, key)));
  if ([...select.options].some(option => option.value === value)) select.value = value;
  select.dataset.options = signature;
}

export function createUsagePanel(container, { historyClient, isVisible }) {
  const get = id => container.querySelector(`#usage-${id}`);
  const filters = { days: '7', scene: '', display_group: '', pair: '', scope: '', extra: {} };
  let range = null;
  const timezone = -new Date().getTimezoneOffset();
  let active = false;
  let tab = 'overview';
  let selected = null;
  let detail = null;
  let chart = null;
  let chartStep = null;
  let chartObserver = null;
  let themeObserver = null;
  let trend = [];
  let trendIndex = 0;
  let daily = null;
  let dayRange = '';
  let calendarSelection = {};
  let navigationVersion = 0;
  const rangeReturns = [];
  const dayCells = new Map();
  const signatures = new Map();
  const modelOptions = new Map();
  const nodeOptions = new Set();
  const visible = () => active && isVisible();
  const data = createUsageData({ historyClient, isVisible: visible, paint });
  const summary = panel('用量趋势', '每个时间段的已知总量 · 按请求开始时间统计');
  const trendHost = element('div', 'usage-chart');
  trendHost.id = 'usage-chart';
  trendHost.tabIndex = 0;
  trendHost.setAttribute('role', 'group');
  trendHost.setAttribute('aria-label', 'Token 趋势。左右方向键查看时间段，下方可展开数据表。');
  const readout = note('选择时间段查看输入、输出与未分配用量。');
  readout.id = 'usage-chart-readout';
  readout.setAttribute('aria-live', 'polite');
  trendHost.setAttribute('aria-describedby', readout.id);
  const legend = element('div', 'usage-legend');
  for (const [key, label] of [['input', '输入'], ['output', '输出'], ['unallocated', '未分配']]) {
    const mark = element('span', `usage-legend-${key}`, label);
    legend.append(mark);
  }
  summary.head.append(legend);
  const trendData = element('details', 'usage-data disclosure-panel disclosure-panel--detail');
  trendData.id = 'usage-trend-data';
  trendData.append(element('summary', '', '查看趋势数据表'));
  const trendTable = element('div', 'usage-table-wrap');
  trendData.append(trendTable);
  summary.body.append(trendHost, readout, trendData);
  const heatmap = panel('每日已知 Token', '当前筛选内按请求开始时间分日，未返回的用量不补为零。');
  heatmap.box.classList.add('usage-heatmap');
  heatmap.box.id = 'usage-heatmap';
  const heatmapStatus = note('正在读取计量记录…');
  heatmapStatus.id = 'usage-heatmap-status';
  heatmapStatus.setAttribute('role', 'status');
  const heatmapInfo = note('');
  heatmapInfo.id = 'usage-heatmap-info';
  const heatmapFigure = element('figure', 'usage-heatmap-figure');
  const heatmapNavigation = element('div');
  const heatmapScroll = element('div', 'usage-heatmap-scroll');
  const heatmapMonths = element('div', 'usage-heatmap-months');
  const heatmapGrid = element('div', 'usage-heatmap-grid');
  heatmapScroll.append(heatmapMonths, heatmapGrid);
  bindCalendarKeys(heatmapGrid);
  const heatmapLegend = element('figcaption', 'usage-heatmap-legend');
  const heatmapScale = element('span', 'usage-heatmap-scale');
  heatmapLegend.append(heatmapScale);
  for (const [state, label] of [['empty', '未记录请求'], ['zero', '已知零值'], ['unknown', '总量未知']]) {
    const key = element('span', 'usage-heatmap-key');
    const swatch = element('span', 'usage-heatmap-swatch');
    swatch.dataset.state = state;
    swatch.setAttribute('aria-hidden', 'true');
    key.append(swatch, document.createTextNode(label));
    heatmapLegend.append(key);
  }
  for (const [attribute, label] of [['partial', '部分日'], ['unknown', '含未知回执']]) {
    const key = element('span', 'usage-heatmap-key');
    const swatch = element('span', 'usage-heatmap-swatch');
    swatch.dataset.state = 'zero';
    swatch.dataset[attribute] = '';
    swatch.setAttribute('aria-hidden', 'true');
    key.append(swatch, document.createTextNode(label));
    heatmapLegend.append(key);
  }
  heatmapFigure.append(heatmapScroll, heatmapLegend);
  const heatmapData = element('details', 'usage-data disclosure-panel disclosure-panel--detail');
  heatmapData.id = 'usage-heatmap-data';
  heatmapData.append(element('summary', '', '查看每日数据表'));
  const heatmapTable = element('div', 'usage-table-wrap');
  heatmapTable.id = 'usage-heatmap-table';
  heatmapTable.tabIndex = 0;
  heatmapTable.setAttribute('role', 'region');
  heatmapTable.setAttribute('aria-label', '每日已知 Token 与请求记录');
  heatmapData.append(heatmapTable);
  heatmap.body.append(heatmapStatus, heatmapInfo, heatmapNavigation, heatmapFigure, heatmapData);
  const purposes = panel('按用途', '当前筛选内的用量分布');
  purposes.box.id = 'usage-purposes';
  const models = panel('提供商与模型', '按实际请求模型统计');
  models.box.id = 'usage-models';
  const breakdown = element('div', 'usage-split');
  breakdown.append(purposes.box, models.box);
  const requestPanel = panel('请求明细', '重试与工具续轮各记录一次请求');
  const requestCount = note('');
  requestCount.id = 'usage-request-count';
  requestPanel.head.append(requestCount);
  const requestRows = element('div', 'usage-table-wrap');
  requestRows.id = 'usage-request-rows';
  const requestError = note('');
  requestError.id = 'usage-request-error';
  requestError.setAttribute('role', 'status');
  const more = button('加载更多', () => data.more());
  more.id = 'usage-more';
  const requestFooter = element('div', 'usage-footer');
  requestFooter.append(requestError, more);
  requestPanel.body.append(requestRows, requestFooter);
  get('overview').append(summary.box, heatmap.box, breakdown, requestPanel.box);
  options(get('purpose'), [['', '全部用途'], ...PURPOSES]);
  options(get('scene'), [['', '全部场景'], ...SCENES]);

  function changed(key, value) {
    const signature = JSON.stringify(value);
    if (signatures.has(key) && signatures.get(key) === signature) return false;
    signatures.set(key, signature);
    return true;
  }
  function query() {
    if (!range) {
      const to = Math.floor(Date.now() / 60000) * 60;
      range = { from: to - Number(filters.days) * 86400, to };
    }
    return {
      from: range.from, to: range.to, tz_offset_min: timezone, limit: 25,
      ...(filters.scope ? { scope: filters.scope } : {}),
      ...(filters.scene ? { scene: filters.scene } : {}),
      ...(filters.display_group ? { display_group: filters.display_group } : {}),
      ...parseModelPair(filters.pair), ...filters.extra,
    };
  }
  function refresh(force = false) {
    if (!visible()) return;
    const version = ++navigationVersion;
    get('range-label').textContent = calendarRangeLabel(query().from, query().to);
    return data.refresh(query(), { force }).then(() => {
      if (version === navigationVersion && tab === 'context' && visible()) ensureContext(true);
    });
  }
  function syncRangeControls() {
    get('range').value = filters.days;
    get('custom').hidden = filters.days !== 'custom';
    const values = rangeInputValues(query());
    get('from').value = values.from;
    get('to').value = values.to;
    get('range-back').hidden = !rangeReturns.length;
    for (const [id, field] of [['purpose', 'display_group'], ['scene', 'scene'], ['model', 'pair'], ['scope', 'scope']]) get(id).value = filters[field];
  }
  function rememberRange(focusId = document.activeElement?.id) {
    const current = query();
    rangeReturns.push({ filters: { ...filters, extra: { ...filters.extra } }, range: { from: current.from, to: current.to, fixed: true },
      calendar: { ...calendarSelection }, tab, selected, scroll: window.scrollY, focusId,
      tableOpen: heatmapData.open, tableScroll: heatmapTable.scrollTop });
    if (rangeReturns.length > 8) rangeReturns.shift();
  }
  async function openDay(day, focusId) {
    rememberRange(focusId);
    filters.days = 'custom';
    range = { from: day.from, to: day.to };
    selected = null;
    calendarSelection = {};
    syncRangeControls();
    const pending = refresh();
    const version = navigationVersion;
    switchTab('overview');
    await pending;
    if (!visible() || version !== navigationVersion) return;
    requestCount.tabIndex = -1;
    requestCount.focus({ preventScroll: true });
    requestPanel.box.scrollIntoView({ block: 'start' });
  }
  async function restoreRange() {
    const snapshot = rangeReturns.pop();
    if (!snapshot) return;
    Object.assign(filters, snapshot.filters);
    range = snapshot.range;
    calendarSelection = snapshot.calendar;
    selected = snapshot.selected;
    if (filters.days === 'batch' && !get('range').querySelector('option[value="batch"]')) get('range').append(new Option('批次时间范围', 'batch'));
    syncRangeControls();
    const pending = refresh();
    const version = navigationVersion;
    switchTab(snapshot.tab);
    await pending;
    if (!visible() || version !== navigationVersion) return;
    heatmapData.open = snapshot.tableOpen;
    heatmapTable.scrollTop = snapshot.tableScroll;
    document.getElementById(snapshot.focusId)?.focus({ preventScroll: true });
    window.scrollTo({ top: snapshot.scroll, behavior: 'instant' });
  }
  function changeFilter(name, value) {
    if (name === 'days' && value === 'custom') {
      const current = query();
      range = { from: current.from, to: current.to };
      filters.days = value;
      syncRangeControls();
      return;
    }
    filters[name] = value;
    if (name === 'days') {
      range = null;
      filters.extra = {};
      calendarSelection = {};
      rangeReturns.length = 0;
      get('range').querySelector('option[value="batch"]')?.remove();
      syncRangeControls();
    }
    selected = null;
    if (name !== 'extra' && !filters.extra.batch_id) filters.extra = {};
    get('purpose').value = filters.display_group;
    get('model').value = filters.pair;
    refresh();
  }
  function switchTab(next) {
    tab = next;
    get('metrics').hidden = next === 'context';
    get('activity-summary').hidden = next === 'context';
    get('coverage-panel').hidden = next === 'context';
    get('title').textContent = next === 'context' ? '上下文健康' : 'AI 用量';
    get('subtitle').textContent = next === 'context' ? '逐次查看输入、配置窗口与裁剪证据。' : '看见模型消耗，也看见每次请求的上下文。';
    for (const name of ['overview', 'context']) {
      get(name).hidden = next !== name;
      get(`tab-${name}`).setAttribute('aria-pressed', String(next === name));
    }
    if (next === 'context') { destroyChart(); ensureContext(); }
    else { paint(data.state); drawChart(); }
  }
  function ensureContext(reload = false) {
    const requests = data.state.requests?.items || [];
    const candidate = selected || requests[0];
    if (!candidate) { paintContext(data.state); return; }
    selected = candidate;
    const current = data.state.context?.request;
    if (reload || current?.attempt_id !== candidate.attempt_id || current?.node !== candidate.node || !current?.outcome) data.context(candidate);
    else paintContext(data.state);
  }
  function openContext(request) {
    selected = request;
    get('detail').close();
    switchTab('context');
    get('context-select').focus({ preventScroll: true });
  }
  function openModel(request) {
    const target = modelSettingsTarget(request);
    if (target) document.dispatchEvent(new CustomEvent(target.event, { detail: target.detail }));
  }
  function sameOperation(request) {
    rememberRange();
    get('detail').close();
    filters.extra = { operation_id: request.started.attribution.operation_id };
    filters.display_group = filters.pair = filters.scene = '';
    get('purpose').value = get('model').value = get('scene').value = '';
    syncRangeControls();
    switchTab('overview');
    refresh();
  }
  function openDetail(request) {
    detail = request;
    const model = request.started.model;
    const attribution = request.started.attribution;
    get('detail-title').textContent = `${purposeName(purposeOf(request))} · ${formatAbsolute(request.started.started_at)}`;
    const controls = element('div', 'usage-actions');
    controls.append(button('查看上下文', () => openContext(request)), button('同流程请求', () => sameOperation(request)), button(modelSettingsTarget(request)?.label || '模型设置', () => openModel(request)));
    if (attribution.batch_id) controls.append(button('同学习批次', () => {
      rememberRange();
      syncRangeControls();
      get('detail').close(); changeFilter('extra', { batch_id: attribution.batch_id });
    }));
    if (attribution.memory_domain_ref) controls.append(button('同记忆域', () => {
      rememberRange();
      syncRangeControls();
      get('detail').close(); changeFilter('extra', { memory_domain_ref: attribution.memory_domain_ref });
    }));
    get('detail-body').replaceChildren(
      facts([
        ['模型', `${model.provider_id} / ${model.model_id}`], ['回执模型', request.reported_model || '未返回'],
        ['协议', protocolName(model.protocol)],
        ['场景', sceneName(attribution.scene)], ['来源节点', request.node],
        ['状态', `${outcomeName(request)}${request.http_status ? ` · HTTP ${request.http_status}` : ''}`],
        ['耗时', tokenNumber(request.elapsed_ms) ? `${formatCount(request.elapsed_ms)} ms` : '未完成'],
        ['输入 / 输出', `${exactTokens(request.usage.input_tokens)} / ${exactTokens(request.usage.output_tokens)}`],
        ['总量', exactTokens(request.usage.total_tokens)], ['用量回执', usageStateName(request.usage)],
        ['缓存读取 / 写入', `${exactTokens(request.usage.cache_read_tokens)} / ${exactTokens(request.usage.cache_write_tokens)}`],
        ['推理 Token', exactTokens(request.usage.reasoning_tokens)], ['执行阶段', STAGES[attribution.stage] || '未记录'],
        ['原始用途', purposeName(attribution.origin_purpose === 'reply' ? attribution.scene === 'bili_room' ? 'danmaku' : 'chat' : attribution.origin_purpose)],
        ['知识范围', { global_topics: '全局知识', community: '社区记忆' }[attribution.knowledge_scope] || '未记录'],
      ]),
      note('缓存与推理是输入、输出的子项，不额外加入总量。'), controls,
    );
    get('detail').showModal();
  }
  function paint(state) {
    get('refresh').disabled = state.loading;
    get('refresh').textContent = state.loading ? '刷新中…' : '刷新';
    container.setAttribute('aria-busy', String(state.loading));
    get('filter-note').textContent = filters.extra.batch_id ? `关联学习批次：${filters.extra.batch_id} · 重置筛选可返回全部` : Object.keys(filters.extra).length ? '已限定关联请求 · 重置可返回全部' : '按用途查看消耗，也可进一步筛选场景、模型与节点。';
    const errors = Object.entries(state.errors).filter(([area]) => area !== 'context' && area !== 'requests').map(([, message]) => message);
    get('error').textContent = `${errors.join(' ')}${errors.length && state.summary ? ' 刷新失败，显示上次读取的数据。' : ''}`;
    get('error').hidden = !errors.length;
    const notes = coverageNotes(state.summary, state.status, filters.scope);
    const unknown = state.summary?.totals.unknown_total_attempts;
    if (unknown > 0) notes.unshift(`${formatCount(unknown)} 次请求总量未知，未按零计入。`);
    get('coverage').textContent = notes.join(' · ') || (state.loading ? '正在读取计量记录…' : '仅统计已保存的请求回执。');
    get('coverage').dataset.tone = state.summary?.partial || state.summary?.coverage?.partial || state.summary?.missing_nodes?.length ? 'warn' : '';
    const activity = activityCounts(state.summary);
    get('operation-count').textContent = exactTokens(activity.operations);
    get('batch-count').textContent = exactTokens(activity.batches);
    get('activity-basis').textContent = activity.basis;
    if (changed('metrics', state.summary?.totals)) {
      const cells = summaryMetrics(state.summary?.totals).map(metric => {
        const cell = element('div', 'usage-metric');
        const value = element('div', 'usage-metric-value', metric.value);
        value.id = `usage-kpi-${metric.key}`;
        value.title = metric.title;
        cell.append(value, element('div', 'usage-metric-label', metric.label), note(metric.detail));
        return cell;
      });
      get('metrics').replaceChildren(...cells);
    }
    const nodes = state.status?.cluster_nodes || state.summary?.included_nodes || [];
    for (const node of nodes) {
      const key = typeof node === 'string' ? node : node.node_id || node.node;
      if (key && key !== 'local') nodeOptions.add(key);
    }
    for (const node of state.summary?.missing_nodes || []) if (node.node_id || node.node) nodeOptions.add(node.node_id || node.node);
    options(get('scope'), [[filters.scope === 'cluster' ? 'cluster' : '', '全部节点'], ['local', '本节点'], ...[...nodeOptions].map(key => [key, key])]);
    get('scope').value = filters.scope;
    for (const group of state.summary?.models || []) if (group.provider_id && group.model_id) modelOptions.set(modelPair(group), `${group.provider_id} / ${group.model_id}`);
    options(get('model'), [['', '全部模型'], ...modelOptions]);
    get('model').value = filters.pair;
    if (changed('summary', state.summary)) {
      trend = trendRows(state.summary);
      paintTrend();
      paintHeatmap(state.summary);
      paintBreakdown(state.summary);
      paintCoverage(state.summary);
    }
    heatmapStatus.textContent = state.errors.summary ? state.summary ? '刷新失败，保留上次读取的每日记录。' : '每日记录读取失败，请刷新重试。' : state.loading ? state.summary ? '正在刷新，当前显示上次读取的每日记录。' : '正在读取计量记录…' : daily?.reason || '';
    heatmapStatus.hidden = !heatmapStatus.textContent;
    heatmapStatus.dataset.tone = state.errors.summary ? 'warn' : '';
    if (changed('requests', [state.requests?.items, !state.requests && state.loading])) paintRequests(state.requests?.items || []);
    requestCount.textContent = state.requests ? `已加载 ${formatCount(state.requests.items.length)} 次` : state.loading ? '正在加载…' : '尚未读取';
    requestError.textContent = state.errors.requests ? `${state.errors.requests}${state.requests ? ' 显示上次读取的明细。' : ''}` : state.requests?.pagination_blocked ? '部分节点未返回，暂不能继续翻页。请刷新后重试。' : state.requests?.partial ? '明细覆盖不完整，当前仅列出已返回的请求。' : '';
    requestError.dataset.tone = state.errors.requests ? 'danger' : '';
    more.hidden = !state.requests?.more;
    more.disabled = state.loading || state.paging || !state.requests?.next_cursor;
    more.textContent = state.paging ? '正在加载…' : '加载更多';
    paintContextSelector(state);
    if (tab === 'context') paintContext(state);
  }
  function paintCoverage(payload) {
    const rows = (payload?.per_node || []).map(source => [source.node || source.node_id, source.coverage?.recording_since ? formatAbsolute(source.coverage.recording_since) : '未记录', source.coverage?.retained_from ? formatAbsolute(source.coverage.retained_from) : '暂无记录', source.coverage?.partial ? '覆盖不完整' : '已返回', formatCount(source.coverage?.loss_count), [source.coverage?.pruned_before ? `已清理 ${formatAbsolute(source.coverage.pruned_before)} 前的记录` : '', source.coverage?.interrupted_at ? `中断于 ${formatAbsolute(source.coverage.interrupted_at)}` : ''].filter(Boolean).join(' · ') || '—']);
    get('coverage-nodes').replaceChildren(rows.length ? table(['节点', '开始记录', '现存起点', '覆盖', '丢失事件', '维护记录'], rows) : note('尚无来源节点信息。'));
  }
  function paintBreakdown(payload) {
    const total = payload?.totals?.total_tokens || 0;
    const rows = purposeRows(payload).map(row => {
      const value = totalValue(row.totals);
      const choice = button('', () => changeFilter('display_group', filters.display_group === row.key ? '' : row.key), 'usage-breakdown-row');
      choice.id = `usage-purpose-${row.key}`;
      choice.setAttribute('aria-pressed', String(filters.display_group === row.key));
      choice.append(element('span', '', row.label), track(value, total), element('span', 'usage-number', row.totals ? value === null ? '未知' : compactTokens(value) : row.emptyLabel));
      choice.title = row.totals ? `${formatCount(row.totals.attempts)} 次请求 · ${formatCount(row.totals.unknown_total_attempts)} 次总量未知` : row.emptyLabel === '待接入' ? '当前版本尚未接入此用途的计量' : '当前筛选内没有调用记录；节点覆盖见来源覆盖';
      return choice;
    });
    replaceKeepingFocus(purposes.body, rows);
    const modelRows = (payload?.models || []).map(group => {
      const choice = button('', () => changeFilter('pair', filters.pair === modelPair(group) ? '' : modelPair(group)), 'usage-model-row');
      choice.id = `usage-model-choice-${encodeURIComponent(modelPair(group))}`;
      choice.disabled = !group.provider_id || !group.model_id;
      choice.setAttribute('aria-pressed', String(filters.pair === modelPair(group)));
      const text = element('span', 'usage-model-name');
      text.append(element('strong', '', group.model_id || '其他模型'), element('small', '', group.provider_id || '分组合计'));
      const value = element('span', 'usage-number');
      value.append(element('strong', '', totalValue(group.totals) === null ? '未知' : compactTokens(group.totals.total_tokens)), element('small', '', `${formatCount(group.totals.attempts)} 次请求`));
      choice.append(text, value);
      return choice;
    });
    const totals = payload?.totals;
    if (totals) {
      const ratio = totals.cache_input_tokens > 0 ? totals.cache_read_matched_tokens / totals.cache_input_tokens : null;
      modelRows.push(note(`缓存复用 ${ratio === null ? '未知' : formatPercent(ratio)} · ${formatCount(totals.cache_known_attempts)} / ${formatCount(totals.attempts)} 次可比较`));
      modelRows.push(note(`推理用量 ${totals.reasoning_known_attempts ? compactTokens(totals.reasoning_tokens) : '未知'} · ${formatCount(totals.reasoning_known_attempts)} 次有回执`));
    }
    if (!payload?.purposes?.some(group => group.key === 'learning')) {
      const learning = purposeRows(payload).find(row => row.key === 'learning');
      modelRows.push(note(learning.emptyLabel === '待接入' ? '持续学习：当前版本尚未接入计量。' : learning.emptyLabel === '无调用' ? '持续学习：当前版本已接入，当前筛选内没有调用记录。' : '持续学习：当前筛选内未记录请求，接入状态未返回。'));
    }
    replaceKeepingFocus(models.body, modelRows.length ? modelRows : [note('当前筛选内没有已保存的请求。')]);
  }
  function paintRequests(requests) {
    if (!requests.length) {
      requestRows.replaceChildren(note(data.state.loading ? '正在读取请求…' : '此筛选范围内没有已保存的请求。未记录的用量不会补为零。'));
      return;
    }
    const rows = requests.map(request => {
      const model = request.started.model;
      const when = button(formatAbsolute(request.started.started_at), () => openDetail(request), 'usage-link');
      when.id = `usage-request-${encodeURIComponent(request.node)}-${encodeURIComponent(request.attempt_id)}`;
      when.dataset.attempt = request.attempt_id;
      const modelCell = element('span', 'usage-model-name');
      modelCell.append(element('span', '', model.model_id), element('small', '', model.provider_id));
      const total = element('span', 'usage-number', exactTokens(request.usage.total_tokens));
      total.title = usageStateName(request.usage);
      return [when, purposeName(purposeOf(request)), sceneName(request.started.attribution.scene), modelCell, total, outcomeName(request)];
    });
    replaceKeepingFocus(requestRows, [table(['时间 / 详情', '用途', '场景', '模型', 'Token', '状态'], rows)]);
  }
  function paintTrend() {
    trendIndex = Math.min(trendIndex, Math.max(0, trend.length - 1));
    trendTable.replaceChildren(trend.length ? table(['时间段', '已分配输入', '已分配输出', '未分配', '总量未知请求'], trend.map(row => [formatAbsolute(row.at), row.known ? exactTokens(row.input) : '—', row.known ? exactTokens(row.output) : '—', row.known ? exactTokens(row.unallocated) : '—', formatCount(row.unknown)])) : note('当前范围没有趋势记录。'));
    if (chart && chartStep !== data.state.summary?.step) destroyChart();
    if (chart) chart.setData(chartData());
    else drawChart();
    trendReadout();
  }
  function paintHeatmap(payload) {
    daily = dailyUsage(payload);
    heatmapFigure.hidden = heatmapData.hidden = heatmapInfo.hidden = heatmapNavigation.hidden = !daily.available;
    if (!daily.available) return;
    const { timezone, maxTokens, overflow } = daily;
    const navigation = calendarNavigation(daily.days, calendarSelection, (selection, focusId) => {
      calendarSelection = selection;
      paintHeatmap(payload);
      document.getElementById(focusId)?.focus({ preventScroll: true });
    }, { prefix: 'usage-calendar' });
    const days = navigation.window.days;
    calendarSelection = { year: navigation.window.year, month: navigation.window.month };
    replaceKeepingFocus(heatmapNavigation, [navigation.node]);
    heatmapInfo.textContent = `按查询时区 ${timezone} 分日 · ${days[0].date} 至 ${days.at(-1).date} · 显示 ${days.length} / ${daily.days.length} 个自然日${days.some(day => day.partial) ? '，边界日仅含查询区间' : ''}。仅显示已记录的已知量；节点与记录覆盖见来源覆盖。`;
    const key = `${payload.query.from}:${payload.query.to}:${days[0].at}:${days.at(-1).at}:${timezone}`;
    if (dayRange !== key) {
      dayRange = key;
      dayCells.clear();
      const pad = days[0].weekday;
      const weeks = Math.ceil((days.length + pad) / 7);
      heatmapScroll.style.setProperty('--weeks', String(weeks));
      const cells = ['一', '二', '三', '四', '五', '六', '日'].map(label => element('span', 'usage-heatmap-weekday', label));
      for (let index = 0; index < pad; index++) cells.push(element('span', 'usage-heatmap-padding'));
      const months = [element('span')];
      let previousMonth = '';
      for (let week = 0; week < weeks; week++) {
        const day = days[Math.max(0, week * 7 - pad)];
        const month = day.date.slice(0, 7);
        months.push(element('span', 'usage-heatmap-month', month !== previousMonth ? month : ''));
        previousMonth = month;
      }
      for (const day of days) {
        const cell = button('', () => openDay(day, `usage-calendar-day-${day.date}`), 'usage-heatmap-day');
        cell.id = `usage-calendar-day-${day.date}`;
        cell.dataset.day = day.date;
        dayCells.set(day.at, cell);
        cells.push(cell);
      }
      for (let index = days.length + pad; index < weeks * 7; index++) cells.push(element('span', 'usage-heatmap-padding'));
      heatmapMonths.replaceChildren(...months);
      heatmapGrid.replaceChildren(...cells);
    }
    for (const day of days) {
      const cell = dayCells.get(day.at);
      cell.dataset.state = day.state;
      cell.dataset.level = day.level || '';
      cell.toggleAttribute('data-partial', day.partial);
      cell.toggleAttribute('data-unknown', day.state !== 'unknown' && day.totals.unknown_total_attempts > 0);
      cell.title = dailyUsageDescription(day);
      cell.setAttribute('aria-label', `${cell.title} · 查看当日请求`);
    }
    const scale = [];
    if (maxTokens > 0) {
      scale.push(element('span', '', '少'));
      for (let level = 1; level <= 4; level++) {
        const swatch = element('span', 'usage-heatmap-swatch');
        Object.assign(swatch.dataset, { state: 'known', level: String(level) });
        swatch.setAttribute('aria-hidden', 'true');
        scale.push(swatch);
      }
      scale.push(element('span', '', `多 · 当前范围内相对量级，单日最高 ${exactTokens(maxTokens)} Token`));
    } else scale.push(element('span', '', overflow ? '计数超出可靠显示范围，暂不划分量级。' : '当前范围没有已知正值，暂不划分量级。'));
    heatmapScale.replaceChildren(...scale);
    const rows = days.map(day => {
      const choice = button(`${day.date} · 周${'一二三四五六日'[day.weekday]}`, () => openDay(day, `usage-calendar-table-${day.date}`), 'usage-link');
      choice.id = `usage-calendar-table-${day.date}`;
      return [choice,
      `${day.interval}${day.partial ? ' · 部分日' : ''}`,
      dailyUsageText(day),
      ...['attempts', 'unknown_total_attempts', 'pending_attempts', 'failed_attempts'].map(field => day.state === 'overflow' ? '无法可靠合计' : exactTokens(day.totals[field])),
      ];
    });
    replaceKeepingFocus(heatmapTable, [table(['日期', '查询交集（左含右不含）', '已知用量', '请求数', '总量未知', '进行中', '未成功'], rows)]);
  }
  function chartData() {
    return [trend.map(row => row.at), ...['total', 'output', 'input'].map(key => trend.map(row => !row.known ? null : key === 'output' ? row.input + row.output : row[key]))];
  }
  function trendReadout() {
    const row = trend[trendIndex];
    readout.textContent = row ? row.known ? `${formatAbsolute(row.at)} · 已分配输入 ${exactTokens(row.input)} · 已分配输出 ${exactTokens(row.output)} · 未分配 ${exactTokens(row.unallocated)} · ${formatCount(row.unknown)} 次总量未知` : `${formatAbsolute(row.at)} · ${row.attempts ? `${formatCount(row.unknown)} 次总量未知` : '未记录请求'}` : '当前范围没有趋势记录。';
  }
  function destroyChart() {
    chartObserver?.disconnect();
    chartObserver = null;
    chart?.destroy();
    chart = null;
    chartStep = null;
  }
  function drawChart() {
    if (!visible() || tab !== 'overview' || chart || !trend.length || !trendHost.clientWidth) return;
    const style = getComputedStyle(container);
    const color = name => style.getPropertyValue(name).trim();
    const bars = uPlot.paths.bars({ size: [0.72, 44] });
    const step = data.state.summary?.step || 86400;
    chartStep = step;
    const series = (label, fill) => ({ label, paths: bars, fill, stroke: fill, points: { show: false }, width: 0, spanGaps: false });
    chart = new uPlot({
      width: trendHost.clientWidth, height: 230, padding: [16, 12, 0, 0],
      legend: { show: false }, select: { show: false }, cursor: { drag: { x: false, y: false }, points: { show: false } },
      scales: { x: { time: true, range: (plot, min, max) => [min - step / 2, max + step / 2] }, y: { range: (plot, min, max) => [0, Math.max(1, max || 1) * 1.12] } },
      axes: [
        { stroke: color('--text-mute'), grid: { show: false }, ticks: { show: false }, font: '11px system-ui', size: 32,
          splits: plot => trend.filter((row, index) => index % Math.max(1, Math.ceil(trend.length / Math.max(2, plot.width / 85))) === 0).map(row => row.at),
          values: (plot, values) => values.map(value => step >= 86400 ? calendarDate(value, data.state.summary?.query?.tz_offset_min) : `${formatMonthDay(value)} ${formatClockShort(value)}`) },
        { stroke: color('--text-mute'), grid: { stroke: color('--line'), width: 1 }, ticks: { show: false }, font: '11px system-ui', size: 46, values: (plot, values) => values.map(compactTokens) },
      ],
      series: [{}, series('已知总量', color('--warn')), series('输入与输出', color('--brand')), series('输入', color('--teal'))],
      hooks: { setCursor: [plot => { if (plot.cursor.idx != null) { trendIndex = plot.cursor.idx; trendReadout(); } }] },
    }, chartData(), trendHost);
    chartObserver = new ResizeObserver(() => {
      if (chart && trendHost.clientWidth) chart.setSize({ width: trendHost.clientWidth, height: 230 });
    });
    chartObserver.observe(trendHost);
  }
  function paintContextSelector(state) {
    const requests = new Map((state.requests?.items || []).map(request => [`${request.node}:${request.attempt_id}`, request]));
    if (selected) requests.set(`${selected.node}:${selected.attempt_id}`, selected);
    options(get('context-select'), [['', '选择一次请求'], ...[...requests].map(([key, request]) => [key, `${formatAbsolute(request.started.started_at)} · ${purposeName(purposeOf(request))} · ${request.started.model.model_id}`])]);
    get('context-select').value = selected ? `${selected.node}:${selected.attempt_id}` : '';
  }
  function paintContext(state) {
    const message = state.errors.context ? `${state.errors.context}${state.context?.request ? ' 显示上次读取的快照。' : ''}` : state.contextLoading ? '正在读取请求快照…' : '';
    get('context-status').textContent = message;
    get('context-status').dataset.tone = state.errors.context ? 'danger' : '';
    get('context-retry').hidden = !state.errors.context;
    const request = state.context?.request;
    get('context-model').disabled = !request;
    get('context-model').textContent = modelSettingsTarget(request)?.label || '编辑该模型';
    if (!changed('context', [state.context, Boolean(selected)])) return;
    if (!request) {
      get('context-body').replaceChildren(note(state.context && !state.context.request ? '此请求已不在来源节点的保留记录中。' : '选择一次已保存的请求，查看当时的上下文快照。'));
      return;
    }
    const snapshot = request.started.context;
    const health = contextHealth(request);
    const capacity = panel('上下文占用', `${request.started.model.provider_id} / ${request.started.model.model_id}`);
    const main = element('div', 'usage-capacity-main');
    const value = element('strong', 'usage-capacity-value', health.ratio === null ? '—' : formatPercent(health.ratio));
    value.id = 'usage-context-ratio';
    const badge = element('span', 'usage-health', health.label);
    badge.dataset.tone = health.tone;
    main.append(value, badge);
    const meter = element('div', 'usage-capacity-meter');
    meter.setAttribute('aria-hidden', 'true');
    for (let index = 0; index < 40; index++) {
      const block = element('span');
      if (health.ratio !== null) block.dataset.fill = index / 40 < health.ratio ? 'input' : tokenNumber(health.cap) && index / 40 < health.ratio + health.cap / health.window ? 'reserved' : '';
      meter.append(block);
    }
    const margin = health.margin === null ? '未知' : `${health.margin < 0 ? '−' : ''}${formatCount(Math.abs(health.margin))} Token`;
    capacity.body.append(main, note(`${exactTokens(health.input)} 输入 / ${exactTokens(health.window)} 配置窗口`), meter, facts([
      ['本次请求输出上限', `${exactTokens(health.cap)} Token`], ['配置余量（扣除输出预留）', margin],
    ]));
    if (health.reason) capacity.body.append(note(health.reason));
    if (health.margin < 0) {
      const deficit = note('输入与输出预留已超过配置窗口。');
      deficit.dataset.tone = 'warn';
      capacity.body.append(deficit);
    }
    capacity.body.append(note('窗口来自请求当时的配置。75% 与 90% 为展示阈值；缓存仍占用上下文。'));
    const operation = panel('同一流程的请求变化', '逐次实际输入 · 模型或计量基准变化时不比较增长');
    const sequence = operationRows(state.context.operation);
    const sequenceList = element('div', 'usage-operation');
    const peakInput = Math.max(1, ...sequence.map(row => row.health.input || 0));
    for (const [index, row] of sequence.entries()) {
      const item = button('', () => { selected = row.request; data.context(row.request); paintContextSelector(data.state); }, 'usage-operation-row');
      item.id = `usage-operation-${encodeURIComponent(row.request.node)}-${encodeURIComponent(row.request.attempt_id)}`;
      item.setAttribute('aria-pressed', String(row.request.attempt_id === request.attempt_id));
      const title = element('span', 'usage-operation-title');
      title.append(element('span', '', `${index + 1}. ${STAGES[row.request.started.attribution.stage] || '请求'}`), element('small', '', row.request.started.model.model_id));
      const count = element('span', 'usage-number', compactTokens(row.health.input));
      count.append(element('small', '', row.delta === null ? index === 0 ? '起点' : '基准不同或未知' : `${row.delta < 0 ? '−' : '+'}${compactTokens(Math.abs(row.delta))}`));
      item.append(title, track(row.health.input, peakInput), count);
      sequenceList.append(item);
    }
    const aggregate = operationSummary(state.context.operation);
    const operationText = note(`已知累计输入 ${compactTokens(aggregate.input)} · 单次峰值 ${aggregate.peak === null ? '未知' : formatPercent(aggregate.peak)}（${aggregate.peakKnown}/${aggregate.attempts} 次可评估）`);
    operationText.id = 'usage-context-operation-summary';
    operation.body.append(sequenceList, operationText);
    if (state.context.more) operation.body.append(note('此流程记录较多，仅展示当前返回的部分请求。'));
    const cache = cacheInfo(request.usage);
    operation.body.append(facts([['本次缓存读取', cache.text], ['缓存写入', exactTokens(request.usage.cache_write_tokens)], ['推理 Token', exactTokens(request.usage.reasoning_tokens)]]));
    const sources = panel('上下文组成', '最终请求的 Unicode 字符数 · 字符占比不等于 Token 占比');
    sources.box.id = 'usage-context-sources';
    const sourceRows = contextSources(snapshot);
    const sourceTotal = sourceRows.reduce((sum, row) => sum + row.chars, 0);
    for (const row of sourceRows) {
      const line = element('div', 'usage-breakdown-row');
      line.append(element('span', '', row.label), track(row.chars, sourceTotal), element('span', 'usage-number', `${formatCount(row.chars)} 字符`));
      sources.body.append(line);
    }
    if (!sourceRows.length) sources.body.append(note('未记录文本来源组成。'));
    const shapeKnown = snapshot.capture_state !== 'unsupported' && snapshot.request;
    sources.body.append(facts([
      ['图片', shapeKnown ? `${formatCount(snapshot.request.images)} 张` : '未知'],
      ['消息 / 工具定义 / 工具结果', shapeKnown ? [snapshot.request.messages, snapshot.request.tool_definitions, snapshot.request.tool_results].map(formatCount).join(' / ') : '未知'],
    ]), note(snapshot.capture_state === 'complete' ? '来源组成已完整记录。' : snapshot.capture_state === 'unsupported' ? '此协议尚未采集上下文结构。' : '来源组成部分可见；未分类文本保留在「未分类文本」中。'));
    const omissions = panel('省略与裁剪', '容量占用较低时，也可能已有内容未选入');
    const omitted = omissionRows(snapshot);
    omissions.body.append(omitted.length ? facts(omitted.map(row => [row.label, row.detail])) : note(snapshot.capture_state === 'complete' ? '未记录到省略项。' : '省略信息不完整，不能确认是否发生过裁剪。'));
    const memory = button('查看记忆设置', () => document.dispatchEvent(new CustomEvent('bilistream:open-memory-settings', { detail: { returnTo: 'analytics' } })));
    omissions.body.append(memory);
    const top = element('div', 'usage-split');
    const bottom = element('div', 'usage-split');
    top.append(capacity.box, operation.box);
    bottom.append(sources.box, omissions.box);
    const evidence = note(`${formatAbsolute(request.started.started_at)} · ${sceneName(request.started.attribution.scene)} · 来源节点 ${request.node} · ${usageStateName(request.usage)}`);
    const coverage = coverageNotes(state.context, state.status, request.node);
    replaceKeepingFocus(get('context-body'), [evidence, top, bottom, ...(coverage.length ? [note(coverage.join(' · '))] : [])]);
  }

  for (const [id, field] of [['range', 'days'], ['purpose', 'display_group'], ['scene', 'scene'], ['model', 'pair'], ['scope', 'scope']]) get(id).addEventListener('change', event => changeFilter(field, event.target.value));
  for (const name of ['overview', 'context']) get(`tab-${name}`).addEventListener('click', () => switchTab(name));
  get('apply').addEventListener('click', () => {
    const result = customRange(get('from').value, get('to').value);
    get('custom-error').textContent = result.error || '';
    if (result.error) return;
    range = { from: result.from, to: result.to };
    filters.days = 'custom';
    calendarSelection = {};
    rangeReturns.length = 0;
    selected = null;
    syncRangeControls();
    refresh();
  });
  get('range-back').addEventListener('click', restoreRange);
  get('refresh').addEventListener('click', () => { if (!['batch', 'custom'].includes(filters.days) && !range?.fixed) range = null; refresh(true); });
  get('reset').addEventListener('click', () => {
    if (filters.days === 'batch') {
      filters.days = 'custom';
      get('range').querySelector('option[value="batch"]')?.remove();
    }
    Object.assign(filters, { scene: '', display_group: '', pair: '', scope: '', extra: {} });
    for (const id of ['scene', 'purpose', 'model', 'scope']) get(id).value = '';
    selected = null;
    syncRangeControls();
    refresh();
  });
  get('context-select').addEventListener('change', event => {
    const request = data.state.requests?.items.find(item => `${item.node}:${item.attempt_id}` === event.target.value);
    if (request) { selected = request; data.context(request); }
  });
  get('context-model').addEventListener('click', () => openModel(data.state.context?.request));
  get('context-retry').addEventListener('click', () => { if (selected) data.context(selected); });
  get('detail-close').addEventListener('click', () => get('detail').close());
  get('detail').addEventListener('close', () => { detail = null; });
  trendHost.addEventListener('keydown', event => {
    if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key) || !trend.length) return;
    event.preventDefault();
    trendIndex = event.key === 'Home' ? 0 : event.key === 'End' ? trend.length - 1 : Math.min(trend.length - 1, Math.max(0, trendIndex + (event.key === 'ArrowLeft' ? -1 : 1)));
    chart?.setCursor({ left: chart.valToPos(trend[trendIndex].at, 'x'), top: 0 });
    trendReadout();
  });
  return {
    mount(target = null) {
      active = true;
      container.hidden = false;
      themeObserver?.disconnect();
      themeObserver = new MutationObserver(() => { destroyChart(); drawChart(); });
      themeObserver.observe(document.documentElement, { attributes: true, attributeFilter: ['class'] });
      if (target) {
        if (data.state.query) rememberRange();
        Object.assign(filters, { days: 'batch', scene: '', display_group: '', pair: '', scope: target.scope, extra: { batch_id: target.batch_id } });
        range = { from: target.from, to: target.to };
        selected = null;
        calendarSelection = {};
        if (!get('range').querySelector('option[value="batch"]')) get('range').append(new Option('批次时间范围', 'batch'));
        get('range').value = 'batch';
        syncRangeControls();
        for (const id of ['scene', 'purpose', 'model']) get(id).value = '';
        switchTab('overview');
        refresh();
        get('title').tabIndex = -1;
        get('title').focus({ preventScroll: true });
        get('title').scrollIntoView({ block: 'center' });
      } else if (data.state.summary && data.state.requests) {
        paint(data.state);
        if (tab === 'context') ensureContext();
      } else refresh();
      drawChart();
    },
    unmount() {
      active = false;
      data.cancel();
      destroyChart();
      themeObserver?.disconnect();
      themeObserver = null;
      if (detail || get('detail').open) get('detail').close();
    },
    refresh,
    noteHistory() { get('refresh').title = '有新的计量记录，点击刷新'; },
  };
}
