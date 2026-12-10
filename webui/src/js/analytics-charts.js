/*! uPlot v1.6.32 (μPlot) | Copyright (c) 2025, Leon Sorokin | MIT License | https://github.com/leeoniya/uPlot */
// uPlot's own header is a plain /** */ comment that esbuild drops, so the
// notice above (a legal comment) keeps the MIT attribution in the bundle.
import uPlot from 'uplot';
import { orDash, formatCount, formatMonthDay, formatClockShort, isolatedPointIndices, bandRange, plotX } from './analytics-format.js';
import { calendarDate, calendarRangeLabel } from './analytics-calendar.js';

const DAY = 86400;

export function createCharts({ getRoot, getRange, drillRange, el, onReset }) {
const charts = new Map();
const figures = new Map();
// ---------- uPlot ----------
function cssVar(name) {
  return getComputedStyle(getRoot() || document.documentElement).getPropertyValue(name).trim();
}
function mix(color, alpha) {
  return `color-mix(in srgb, ${color} ${Math.round(alpha * 100)}%, transparent)`;
}
// Same panel, same span, same series, same marks: only the samples differ, so
// the figure can be repainted in place (R3).
// Only what the uPlot options bake in has to match; the band, the marks, the
// caption and the data are all repainted in place (R3, R6).
function sameChartShape(old, next) {
  return old.id === next.id
    && old.span === next.span
    && old.series.length === next.series.length;
}
function chartFigure(id, caption, stats, series, span, summary, marks = [], broadcastBand = null) {
  const spec = { id, stats, series, span, marks, broadcastBand };
  const prior = figures.get(id);
  const host = prior?.querySelector('.analytics-uplot');
  if (host?._spec && sameChartShape(host._spec, spec)) {
    const cap = prior.querySelector('.analytics-caption');
    if (cap) cap.replaceChildren(document.createTextNode(caption), chartLegend(series, marks, broadcastBand));
    const sr = prior.querySelector('.sr-only');
    if (sr) sr.textContent = summary;
    paintChartCoverage(prior, stats);
    setChartData(host, spec);
    return prior;
  }
  const fig = el('figure', 'analytics-chart analytics-section');
  const cap = el('figcaption', 'analytics-caption', caption);
  cap.id = `analytics-${id}-cap`;
  cap.append(chartLegend(series, marks, broadcastBand));
  const fresh = el('div', 'analytics-uplot');
  fresh.id = `analytics-${id}-chart`;
  fresh.tabIndex = 0;
  fresh.setAttribute('role', 'img');
  fresh.setAttribute('aria-labelledby', cap.id);
  const sr = el('p', 'sr-only', summary);
  sr.id = `analytics-${id}-sum`;
  fresh.setAttribute('aria-describedby', sr.id);
  const live = el('p', 'analytics-caption analytics-chart-readout');
  live.setAttribute('aria-live', 'polite');
  fresh._pending = { ...spec, live };
  fig.append(cap, fresh, sr, live);
  if (id === 'audience' || id === 'quality') {
    const interval = el('button', 'btn-secondary compact-btn analytics-interval-open', '查看所选时间段');
    interval.type = 'button';
    interval.hidden = true;
    interval.addEventListener('click', () => {
      if (fresh._interval) drillRange(fresh._interval, interval.id);
    });
    interval.id = `analytics-${id}-interval`;
    fig.append(interval);
    fresh._intervalButton = interval;
  }
  paintChartCoverage(fig, stats);
  figures.set(id, fig);
  return fig;
}
function paintChartCoverage(figure, stats) {
  const effective = stats?.effective_range;
  const requested = stats?.requested_range;
  let note = figure.querySelector('.analytics-effective-range');
  const differs = [effective?.from, effective?.to, requested?.from, requested?.to].every(Number.isFinite)
    && (effective.from !== requested.from || effective.to !== requested.to);
  if (!differs) { note?.remove(); return; }
  if (!note) {
    note = el('p', 'settings-help-text analytics-effective-range');
    figure.append(note);
  }
  note.textContent = `图表汇总覆盖：${calendarRangeLabel(effective.from, effective.to)}。所选范围保持 ${calendarRangeLabel(requested.from, requested.to)}，事件与请求按所选范围查询。`;
}
function chartReadout(spec, index) {
  const timestamp = spec?.stats?.ts?.[index];
  if (!Number.isFinite(timestamp) || !spec.live) return;
  const start = Math.max(timestamp, spec.stats.effective_range?.from ?? timestamp);
  const step = spec.stats.step;
  const end = Number.isSafeInteger(step) && step > 0 ? Math.min(timestamp + step, spec.stats.effective_range?.to ?? timestamp + step) : null;
  const time = end > start ? calendarRangeLabel(start, end) : `${calendarDate(start)} ${formatClockShort(start)}`;
  spec.live.textContent = `${time}：${spec.series.map(series => {
    const values = spec.stats.series?.[series.key];
    const bounds = Number.isFinite(values?.min?.[index]) && Number.isFinite(values?.max?.[index]) ? `（最小 ${orDash(values.min[index])}，最大 ${orDash(values.max[index])}）` : '';
    return `${series.label} 均值 ${orDash(values?.mean?.[index])}${bounds}`;
  }).join('；')}`;
}
function selectChartInterval(host, chart) {
  const range = getRange();
  if (!host._intervalButton || !range) return;
  const from = Math.max(range.from, Math.ceil(chart.scales.x.min));
  const to = Math.min(range.to, Math.floor(chart.scales.x.max));
  const selected = to > from && (from > range.from || to < range.to);
  host._interval = selected ? { from, to } : null;
  host._intervalButton.hidden = !selected;
  host._intervalButton.title = selected ? calendarRangeLabel(from, to) : '';
}
// A 段 switch is a gap in the samples, so mark it with one dashed warn line.
// The word lives in the figure legend, not on every line: a label per mark
// collides with the series as soon as the night had more than one switch.
function drawInterrupts(u, marks) {
  if (!marks?.length) return;
  const { ctx, bbox } = u;
  const top = bbox.top;
  const bottom = bbox.top + bbox.height;
  const left = bbox.left;
  const right = bbox.left + bbox.width;
  const color = cssVar('--warn') || '#d69a00';
  ctx.save();
  ctx.strokeStyle = color;
  ctx.fillStyle = color;
  ctx.lineWidth = 1.5;
  ctx.setLineDash([4, 3]);
  for (const t of marks) {
    const x = Math.round(plotX(u, t)) + 0.5;
    if (!Number.isFinite(x) || x < left || x > right) continue;
    ctx.beginPath();
    ctx.moveTo(x, top);
    ctx.lineTo(x, bottom);
    ctx.stroke();
  }
  ctx.restore();
}
// When a specific broadcast is selected, fill a subtle theme-token background
// band covering the broadcast's time range (and all its segments).
function drawBroadcastBand(u, band) {
  if (!band) return;
  const span = bandRange(band.from, band.to, u.bbox, t => plotX(u, t));
  if (!span) return;
  const { ctx, bbox } = u;
  ctx.save();
  ctx.fillStyle = mix(cssVar('--brand') || '#00a1d6', 0.1);
  ctx.fillRect(span.left, bbox.top, span.right - span.left, bbox.height);
  ctx.restore();
}
// Every figure names its series once, in the caption row: the line colour is
// the only cue inside the plot, and a 场 switch adds one dashed 中断 entry.
function chartLegend(series, marks, broadcastBand = null) {
  const legend = el('span', 'analytics-chart-legend');
  for (const s of series) {
    const item = el('span', 'analytics-legend-item');
    const swatch = el('span', s.band ? 'analytics-legend-line analytics-legend-band' : 'analytics-legend-line');
    swatch.style.background = cssVar(s.tone) || cssVar('--brand');
    item.append(swatch, el('span', '', s.label));
    legend.append(item);
  }
  if (broadcastBand) {
    const item = el('span', 'analytics-legend-item');
    item.append(el('span', 'analytics-legend-band-fill'), el('span', '', '本场'));
    legend.append(item);
  }
  if (marks?.length) {
    const item = el('span', 'analytics-legend-item');
    item.append(el('span', 'analytics-legend-mark'), el('span', '', '中断'));
    legend.append(item);
  }
  return legend;
}
function mountPendingCharts(container) {
  if (!container) return;
  for (const host of container.querySelectorAll('.analytics-uplot')) {
    if (host._pending) mountChart(host, host._pending);
  }
}
function uplotOptions(series, span, width, host) {
  const font = `11px ${cssVar('--font-sans') || 'sans-serif'}`;
  const axis = { stroke: cssVar('--text-mute'), grid: { stroke: cssVar('--line'), width: 1 }, ticks: { stroke: cssVar('--line') }, font };
  const timeFmt = (plot, splits) => {
    const visibleSpan = plot.scales?.x?.max - plot.scales?.x?.min || span;
    let previous = '';
    return splits.map(timestamp => {
      const label = visibleSpan <= DAY ? formatClockShort(timestamp) : visibleSpan > 90 * DAY ? calendarDate(timestamp).slice(0, 7) : formatMonthDay(timestamp);
      const repeated = label === previous;
      previous = label;
      return repeated ? '' : label;
    });
  };
  const scales = { x: { time: true } };
  const uSeries = [{}];
  const bands = [];
  const axes = [{ ...axis, values: timeFmt, space: 80 }];
  series.forEach((s, index) => {
    const color = cssVar(s.tone) || cssVar('--brand');
    const scale = index === 0 ? 'y' : `y${index}`;
    scales[scale] = {};
    axes.push({ ...axis, scale, side: index === 0 ? 3 : 1, size: 56, grid: index === 0 ? axis.grid : { show: false },
      values: (u, splits) => splits.map(v => formatCount(v)) });
    uSeries.push({ label: s.label, scale, stroke: color, width: 1.5,
      points: { show: false, size: 4, fill: color, filter: (u, i) => isolatedPointIndices(u.data[i]) },
      spanGaps: false });
    if (s.band) {
      uSeries.push({ label: `${s.label} 最小`, scale, stroke: 'transparent', points: { show: false } });
      uSeries.push({ label: `${s.label} 最大`, scale, stroke: 'transparent', points: { show: false } });
      bands.push({ series: [uSeries.length - 1, uSeries.length - 2], fill: mix(color, 0.18) });
    }
  });
  return {
    width, height: 180, legend: { show: false }, cursor: { drag: { x: true, y: false } },
    scales, axes, series: uSeries, bands,
    // Both hooks read the host's current spec, so a repaint can retarget the
    // 场次 band without rebuilding the chart (and flashing the panel).
    // drawClear runs before the grid and the series, so the band can only sit
    // under the data lines; the 中断 marks belong on top of them.
    hooks: {
      drawClear: [u => drawBroadcastBand(u, host._spec?.broadcastBand ?? null)],
      draw: [u => drawInterrupts(u, host._spec?.marks)],
      setCursor: [plot => chartReadout(host._spec, plot.cursor.idx)],
      setSelect: [plot => { if (plot.select.width > 0) host._selectedInterval = true; }],
      setScale: [(plot, scale) => { if (scale === 'x' && host._selectedInterval) selectChartInterval(host, plot); }],
    },
  };
}
function chartData({ stats, series }) {
  const data = [stats.ts];
  for (const s of series) {
    const col = stats.series?.[s.key] || {};
    data.push(col.mean || stats.ts.map(() => null));
    if (s.band) data.push(col.min || stats.ts.map(() => null), col.max || stats.ts.map(() => null));
  }
  return data;
}
// Arrow keys walk the samples. The handler reads the host's current spec, so an
// in-place repaint needs no rebind and no second closure over the old payload.
function bindChartKeys(host) {
  let announce = 0;
  host.onkeydown = event => {
    const spec = host._spec;
    const chart = charts.get(host)?.chart;
    const step = event.key === 'ArrowRight' ? 1 : event.key === 'ArrowLeft' ? -1 : 0;
    if (!step || !chart || !spec?.stats?.ts?.length) return;
    event.preventDefault();
    const idx = Math.max(0, Math.min(spec.stats.ts.length - 1, (chart.cursor.idx ?? -1) + step));
    chart.setCursor({ left: chart.valToPos(spec.stats.ts[idx], 'x'), top: 10 });
    clearTimeout(announce);
    announce = setTimeout(() => {
      chartReadout(spec, idx);
    }, 250);
  };
}
// In-place repaint: the mounted instance keeps its options, its ResizeObserver
// and its keyboard handler; only the data and the spec move (R3).
function setChartData(host, spec) {
  const entry = charts.get(host);
  const next = { ...spec, live: host._spec?.live || null };
  host._selectedInterval = false;
  if (host._intervalButton) host._intervalButton.hidden = true;
  host._spec = next;
  if (!entry) {
    host._pending = next;
    return;
  }
  entry.spec = next;
  entry.chart.setData(chartData(next));
  if (next.live) next.live.textContent = '';
}
function mountChart(host, spec) {
  destroyChart(host);
  const { series, span } = spec;
  // The draw hooks read host._spec, and uPlot draws inside its constructor.
  host._spec = spec;
  const chart = new uPlot(uplotOptions(series, span, Math.max(240, host.clientWidth || 480), host), chartData(spec), host);
  for (const canvas of host.querySelectorAll('canvas')) canvas.setAttribute('aria-hidden', 'true');
  let frame = 0;
  const resize = new ResizeObserver(() => {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(() => { if (host.clientWidth) chart.setSize({ width: host.clientWidth, height: 180 }); });
  });
  resize.observe(host);
  charts.set(host, { chart, resize, spec });
  bindChartKeys(host);
  host._pending = null;
}
function destroyChart(host) {
  const entry = charts.get(host);
  if (entry) {
    entry.chart.destroy();
    entry.resize.disconnect();
    charts.delete(host);
  }
  // A destroyed host must not be reused by chartFigure.
  for (const [id, fig] of figures) if (fig.contains(host)) figures.delete(id);
}
function destroyChartsIn(container) {
  for (const host of [...charts.keys()]) if (container.contains(host)) destroyChart(host);
}
function destroyAllCharts() {
  for (const host of [...charts.keys()]) destroyChart(host);
  // The signature map and the figure cache hold whole payloads: drop them so a
  // closed view does not keep them reachable.
  figures.clear();
  onReset();
}
function rebuildCharts() {
  const specs = [...charts].map(([host, entry]) => [host, entry.spec]);
  destroyAllCharts();
  for (const [host, spec] of specs) {
    if (host.isConnected) mountChart(host, spec);
  }
}


return { chartFigure, mountPendingCharts, destroyChart, destroyChartsIn, destroyAllCharts, rebuildCharts, chartHostsIn: container => [...charts.keys()].filter(host => container.contains(host)) };
}
