// status-cards.js — renderers for the Bilibili / YouTube / Twitch / Niconico
// status cards. Shared by the admin dashboard and the public status page, so
// the two never drift. Pure painting: no fetching, no config writes.
//
// Every lookup is null-safe on purpose — the public page ships a trimmed
// markup (no quality / crop / HLS cache rows, no platform-card graph) and
// simply omits the elements it does not want. Node cards still paint the
// shared 60s history plot from the last heartbeat.

import { setElementDisplay, setElementText } from './dom.js';
import { diagnosticRows, diagnosticSummary } from './account-diagnostics.js';
import { sourceStateClass, sourceStateForPayload, sourceStateLabel } from './cluster-health.js';
import {
  activeRoomLock,
  asBitrateHistory,
  biliRoomStats,
  compactFollower,
  formatAreaText,
  formatLockEnd,
  formatFps,
  formatHlsCacheStatus,
  formatLiveClock,
  formatLiveDuration,
  formatNetworkRate,
  formatScheduledStart,
  formatSpeedRatio,
  formatStreamTime,
  getQualityDisplayText,
} from './format.js';

const biliNetworkHistoryLimit = 60;
// One column per second, matching ffmpeg NETWORK_HISTORY_SAMPLE_MS.

let lastBiliNetworkLive = false;
let lastBiliNetworkQuality = null;
let roomLockActive = false;

/// True while this node runs a publisher, including a stalled publisher.
export function isBiliNetworkLive() {
  return lastBiliNetworkLive;
}

export function getBiliNetworkQuality() {
  return lastBiliNetworkQuality;
}

function setStatusIndicator(id, stateClass, checkError = null, stateLabel = '') {
  const indicator = document.getElementById(id);
  if (indicator) {
    indicator.className = ['status-indicator', stateClass].join(' ');
    indicator.title = checkError ? '状态检查失败：' + checkError : '';
    const label = stateLabel || '';
    if (checkError) indicator.setAttribute('aria-label', `状态：${label || '未知'}。检查失败：${checkError}`);
    else if (label) indicator.setAttribute('aria-label', `状态：${label}`);
    else if (typeof indicator.removeAttribute === 'function') indicator.removeAttribute('aria-label');

    // Keep a short textual state next to the dot. The dot remains a visual
    // supplement, so screen readers and monochrome displays receive the same
    // information. Existing markup needs no generated asset change.
    const labelId = `${id}-state-label`;
    let text = document.getElementById(labelId);
    if (!text && indicator.parentElement && typeof document.createElement === 'function') {
      text = document.createElement('span');
      text.id = labelId;
      text.className = 'status-state-text';
      indicator.parentElement.appendChild(text);
    }
    if (text) {
      text.className = `status-state-text ${stateClass}`;
      text.textContent = label;
      text.hidden = !label;
    }
  }
}

// Mirrors the Bilibili room state into the top bar so the current state
// is readable from every view. Absent on the public page.
export function updateAppLiveBadge(isLive, lockLabel = '') {
  const badge = document.getElementById('app-live-badge');
  const text = document.getElementById('app-live-badge-text');
  if (!badge) return;

  const locked = !!lockLabel;
  badge.classList.toggle('is-live', !!isLive && !locked);
  badge.classList.toggle('is-locked', locked);
  badge.title = locked ? lockLabel : 'Bilibili 直播间状态';
  if (text) {
    text.textContent = locked ? '封禁中' : isLive ? '直播中' : '未开播';
  }
}

function paintBiliRoomLock(bili) {
  const lock = activeRoomLock(bili);
  roomLockActive = !!lock;
  document.getElementById('bili-lock-row')?.classList.toggle('hidden', !lock);
  if (lock) {
    setElementText('bili-lock-end', lock.lockTill ? formatLockEnd(lock.lockTill) : '封禁中');
  }
  const start = document.getElementById('startLiveBtn');
  if (start) {
    start.disabled = !!lock;
    start.title = lock
      ? (lock.lockTill ? `房间封禁中，解封时间 ${formatLockEnd(lock.lockTill)}` : '房间封禁中')
      : '开始直播';
  }
  return lock;
}

export function setPlatformLiveInfoVisibility(platform, isLive) {
  const rowIds = platform === 'youtube'
    ? ['yt-title-row', 'yt-topic-row']
    : platform === 'twitch'
      ? ['tw-title-row', 'tw-game-row']
      : platform === 'niconico'
        ? ['nc-title-row']
        : platform === 'priority'
        ? ['priority-title-row']
        : [];
  for (const id of rowIds) {
    const row = document.getElementById(id);
    if (row) {
      row.style.display = isLive ? '' : 'none';
    }
  }
}


function sliceNetworkHistory(series, width) {
  const start = Math.max(0, series.length - width);
  return series.slice(start);
}

/// The dashboard sets the monitor switches from config, with its own debounced
/// save, so the renderer must not fight it there. A read-only page has no
/// config to read, so it takes the value out of the status payload instead.
function monitorToggleValue(enabled, options) {
  return options.readonly ? enabled : undefined;
}

// Public status values are text, while the dashboard keeps editable switches.
function applyToggle(id, checked, readonly) {
  const toggle = document.getElementById(id);
  if (!toggle) {
    return;
  }
  if (readonly && toggle.hasAttribute('data-readonly-state')) {
    const known = typeof checked === 'boolean';
    const state = known ? (checked ? 'on' : 'off') : 'unknown';
    const text = known
      ? (checked ? toggle.dataset.onText || '开启' : toggle.dataset.offText || '关闭')
      : '状态未知';
    if (toggle.dataset.state !== state) toggle.dataset.state = state;
    if (toggle.textContent !== text) toggle.textContent = text;
    return;
  }
  if (typeof checked === 'boolean' && (readonly || toggle.dataset.saving !== 'true')) {
    toggle.checked = checked;
  }
  if (readonly) {
    toggle.disabled = true;
    toggle.setAttribute('aria-disabled', 'true');
    toggle.closest('.toggle-switch')?.classList.add('is-locked');
  }
}

function networkBarHeight(value, maxRate, heightScale) {
  if (!(value > 0) || !(maxRate > 0)) {
    return 0;
  }
  return Math.max(2, Math.round((value / maxRate) * heightScale));
}

function setNodeText(target, value) {
  if (!target) {
    return;
  }
  if (typeof target === 'string') {
    setElementText(target, value);
    return;
  }
  target.textContent = value;
}

function setNetworkBarHeight(bar, heightPercent) {
  const visible = heightPercent > 0;
  bar.style.height = visible ? `${heightPercent}%` : '0';
  bar.classList.toggle('active', visible);
}

function createBiliNetworkBar(type, heightPercent) {
  const bar = document.createElement('span');
  bar.className = `bili-network-bar ${type}`;
  setNetworkBarHeight(bar, heightPercent);
  return bar;
}

function createNetworkColumn(mode) {
  const column = document.createElement('span');
  column.className = 'bili-network-column';
  if (mode === 'both' || mode === 'cache') {
    column.appendChild(createBiliNetworkBar('cache', 0));
  }
  if (mode === 'both' || mode === 'push') {
    column.appendChild(createBiliNetworkBar('push', 0));
  }
  return column;
}

function paintNetworkColumn(column, mode, cacheValue, pushValue, maxRate, heightScale) {
  const bars = column.children;
  if (mode === 'both') {
    setNetworkBarHeight(bars[0], networkBarHeight(cacheValue, maxRate, heightScale));
    setNetworkBarHeight(bars[1], networkBarHeight(pushValue, maxRate, heightScale));
    return;
  }
  const value = mode === 'cache' ? cacheValue : pushValue;
  setNetworkBarHeight(bars[0], networkBarHeight(value, maxRate, heightScale));
}

function networkGraphMode(options) {
  if (options.series === 'cache' || options.series === 'push') {
    return options.series;
  }
  return options.showCache ? 'both' : 'push';
}

/// Paints a 60s × 1 Hz RX/TX plot. Always one column per second: dropping
/// to 32 on a 520px viewport made full-width node cards draw fat bars.
/// Cluster and public pages redraw this at their own poll, not at 1 Hz.
export function paintNetworkGraph(graph, options = {}) {
  if (!graph) {
    return;
  }

  const mode = networkGraphMode(options);
  const pushHistory = asBitrateHistory(options.pushHistory);
  const cacheHistory = mode === 'push' ? [] : asBitrateHistory(options.cacheHistory);

  graph.classList.toggle('single-sided', mode === 'push');
  graph.classList.toggle('spark-tx', mode === 'push' && !!options.series);
  graph.classList.toggle('spark-rx', mode === 'cache');

  const activeSeries = mode === 'cache'
    ? cacheHistory
    : mode === 'both'
      ? cacheHistory.concat(pushHistory)
      : pushHistory;
  const maxRate = options.maxRate > 0 ? options.maxRate : Math.max(1, ...activeSeries);
  setNodeText(options.scaleEl, formatNetworkRate(maxRate));
  const graphWidth = options.columnLimit || biliNetworkHistoryLimit;
  setNodeText(options.windowEl, `−${graphWidth}s`);
  const pushSeries = sliceNetworkHistory(pushHistory, graphWidth);
  const cacheSeries = sliceNetworkHistory(cacheHistory, graphWidth);
  const heightScale = mode === 'both' ? 50 : 100;

  const needsRebuild = graph.childElementCount !== graphWidth
    || graph.dataset.mode !== mode;
  if (needsRebuild) {
    graph.dataset.mode = mode;
    const fragment = document.createDocumentFragment();
    for (let i = 0; i < graphWidth; i += 1) {
      fragment.appendChild(createNetworkColumn(mode));
    }
    graph.replaceChildren(fragment);
  }

  for (let i = 0; i < graphWidth; i += 1) {
    const pushValue = pushSeries[i - (graphWidth - pushSeries.length)] || 0;
    const cacheValue = cacheSeries[i - (graphWidth - cacheSeries.length)] || 0;
    paintNetworkColumn(
      graph.children[i],
      mode,
      cacheValue,
      pushValue,
      maxRate,
      heightScale
    );
  }
}

function renderBiliNetworkGraph(showCache, pushHistory, cacheHistory) {
  paintNetworkGraph(document.getElementById('bili-network-graph'), {
    showCache,
    pushHistory,
    cacheHistory,
    scaleEl: 'bili-network-scale',
    windowEl: 'bili-network-window',
  });
}

function historyHasSignal(series) {
  return series.some((value) => value > 0);
}

function wrapMeterSpark(meter, { series, history, maxRate }) {
  if (!meter || !historyHasSignal(history)) {
    return;
  }

  const row = document.createElement('div');
  row.className = 'cluster-network-row';
  meter.replaceWith(row);

  const spark = document.createElement('div');
  spark.className = 'bili-network-graph cluster-network-spark';
  spark.setAttribute('aria-hidden', 'true');
  spark.title = '−60s → now';
  row.append(meter, spark);

  paintNetworkGraph(spark, {
    series,
    pushHistory: series === 'push' ? history : [],
    cacheHistory: series === 'cache' ? history : [],
    maxRate,
  });
}

/// Mirrored plot for a narrow node card, plus a sparkline beside each meter
/// when the network column is wide enough. Skips when this snapshot has no
/// samples yet, so a brand-new restream is meters-only until the first window.
export function mountNetworkHistory(panel, network, options = {}) {
  const showCache = !!options.showCache;
  const pushHistory = asBitrateHistory(network?.stream_bitrate_history);
  const cacheHistory = showCache ? asBitrateHistory(network?.stream_cache_bitrate_history) : [];
  if (!historyHasSignal(pushHistory) && !historyHasSignal(cacheHistory)) {
    return false;
  }

  const maxRate = Math.max(1, ...pushHistory, ...cacheHistory);
  const meters = panel.querySelector('.bili-network-meters');

  const mirror = document.createElement('div');
  mirror.className = 'cluster-network-mirror';

  const graph = document.createElement('div');
  graph.className = 'bili-network-graph';

  const axis = document.createElement('div');
  axis.className = 'bili-network-graph-axis';
  axis.setAttribute('aria-hidden', 'true');

  const windowEl = document.createElement('span');
  const scaleEl = document.createElement('span');
  scaleEl.className = 'bili-network-scale';
  const nowEl = document.createElement('span');
  nowEl.textContent = 'now';
  axis.append(windowEl, scaleEl, nowEl);
  mirror.append(graph, axis);
  panel.insertBefore(mirror, meters);

  paintNetworkGraph(graph, {
    showCache,
    pushHistory,
    cacheHistory,
    maxRate,
    scaleEl,
    windowEl,
  });

  wrapMeterSpark(options.pushMeter, {
    series: 'push',
    history: pushHistory,
    maxRate,
  });
  wrapMeterSpark(options.cacheMeter, {
    series: 'cache',
    history: cacheHistory,
    maxRate,
  });
  return true;
}

function applySpeedTone(element, speed) {
  if (!element) {
    return;
  }
  if (!Number.isFinite(speed) || speed <= 0) {
    delete element.dataset.tone;
    return;
  }
  element.dataset.tone = speed > 0.97 ? 'ok' : speed > 0.94 ? 'warn' : 'danger';
}

function meterDetail(timeSecs, fps) {
  const time = formatStreamTime(timeSecs);
  if (!Number.isFinite(fps) || fps < 0) {
    return time;
  }
  return `${time} · ${formatFps(fps)} fps`;
}

function updateBiliNetworkMeter(kind, metrics) {
  setElementText(`bili-network-${kind}-rate`, formatNetworkRate(metrics.bitrateKbps));
  const speedEl = document.getElementById(`bili-network-${kind}-speed-ratio`);
  if (speedEl) {
    speedEl.textContent = formatSpeedRatio(metrics.speed);
    applySpeedTone(speedEl, metrics.speed);
  }
  setElementText(`bili-network-${kind}-time`, metrics.detail);
}

function setLiveStatHidden(id, hidden) {
  const el = document.getElementById(id);
  if (!el) {
    return;
  }
  const item = typeof el.closest === 'function' ? el.closest('.bili-live-stat, .info-row') : null;
  (item || el).classList.toggle('hidden', hidden);
}

/// 开播 only when get_info returned a start time. On the admin card it lives
/// inside the publisher network panel; a spare hides it so the cluster card
/// can own the same number.
function paintBiliLiveStats(bili, options = {}) {
  const { showNetwork = true } = options;
  const stats = document.getElementById('bili-live-stats');
  const { liveStartTs } = biliRoomStats(bili);
  const publishing = bili.ffmpeg_running === true;
  const locked = !!activeRoomLock(bili);
  const show = liveStartTs != null
    && !locked
    && !options.hideRoomStats
    && (!showNetwork || publishing);
  stats?.classList.toggle('hidden', !show);
  setLiveStatHidden('bili-live-time', !show);
  if (liveStartTs != null) {
    setElementText('bili-live-time', formatLiveDuration(liveStartTs));
    const liveClock = formatLiveClock(liveStartTs);
    setElementText('bili-live-time-label', liveClock ? `开播 ${liveClock}` : '开播');
  } else {
    setElementText('bili-live-time-label', '开播');
  }
}

/// Paints the platform-card meters, and the bar graph when `options.showGraph`
/// is set. The public Bilibili card still omits that graph; node cards paint
/// the same 60s window from the heartbeat snapshot instead.
export function renderBiliNetworkPanel(bili, options = {}) {
  const { showGraph = true } = options;
  const panel = document.getElementById('bili-network-panel');
  if (!panel) {
    return;
  }

  // A room lock uses the same info rows as an idle card. The live graph
  // would stack a second block on that row.
  if (roomLockActive) {
    panel.classList.add('hidden');
    panel.classList.remove('single-sided');
    document.getElementById('bili-network-graph')?.replaceChildren();
    lastBiliNetworkLive = false;
    lastBiliNetworkQuality = null;
    return;
  }

  lastBiliNetworkLive = bili.ffmpeg_running === true;
  lastBiliNetworkQuality = lastBiliNetworkLive
    ? (Number.isFinite(bili.stream_speed)
      ? (bili.stream_speed > 0.97 ? '流畅' : bili.stream_speed > 0.94 ? '波动' : '卡顿')
      : bili.stream_quality || null)
    : null;
  const hasCache = !!bili.hls_cache_active;
  // Spare / idle-owner room-live state belongs on the multi-server card.
  if (!lastBiliNetworkLive) {
    panel.classList.add('hidden');
    panel.classList.remove('single-sided');
    document.getElementById('bili-network-graph')?.replaceChildren();
    return;
  }

  panel.classList.remove('hidden');
  panel.classList.toggle('single-sided', !hasCache);

  updateBiliNetworkMeter('push', {
    bitrateKbps: bili.stream_bitrate_kbps,
    speed: bili.stream_speed,
    detail: meterDetail(bili.stream_time_secs, bili.stream_fps)
  });

  const cacheMeter = document.getElementById('bili-network-cache-meter');
  setElementDisplay(cacheMeter, hasCache, '');
  if (hasCache) {
    updateBiliNetworkMeter('cache', {
      bitrateKbps: bili.stream_cache_bitrate_kbps,
      speed: bili.stream_cache_speed,
      detail: formatStreamTime(bili.stream_cache_time_secs)
    });
  }

  if (showGraph) {
    renderBiliNetworkGraph(
      hasCache,
      asBitrateHistory(bili.stream_bitrate_history),
      hasCache ? asBitrateHistory(bili.stream_cache_bitrate_history) : []
    );
  }
}

export function renderBilibiliCard(bili, options = {}) {
  const { readonly = false, showNetwork = true } = options;

  const lock = paintBiliRoomLock(bili);
  const lockLabel = lock
    ? (lock.lockTill ? `解封 ${formatLockEnd(lock.lockTill)}` : '房间封禁中')
    : '';
  setStatusIndicator(
    'bili-status',
    bili.is_live && !lock ? 'status-live' : lock ? 'status-locked' : 'status-offline'
  );
  updateAppLiveBadge(bili.is_live, lockLabel);
  setElementText('bili-title', bili.title || '-');
  setElementText('bili-area', formatAreaText(bili.area_name, bili.area_id));
  paintBiliLiveStats(bili, options);
  paintAccountBadge(bili);

  if (showNetwork) {
    renderBiliNetworkPanel(bili, options);
  } else {
    lastBiliNetworkLive = bili.ffmpeg_running === true;
    lastBiliNetworkQuality = null;
    document.getElementById('bili-network-panel')?.classList.add('hidden');
    document.getElementById('bili-network-graph')?.replaceChildren();
  }

  applyToggle('bili-danmaku-command-toggle', bili.enable_danmaku_command, readonly);
}

/// Last identity the backend reported. A transient refresh may omit
/// `account_identity` while Bilibili re-authenticates; the header keeps the
/// last good chip instead of flashing away. The backend carries a last-good
/// identity itself — this only covers an omitted field in the payload.
let lastAccountIdentity = null;

/// Paints the account control in the appbar header and the hover panel that
/// carries the diagnosis. The chip is a button so keyboard focus can open the
/// panel; the panel itself is CSS `:hover` / `:focus-within`.
function paintAccountBadge(bili) {
  const badge = document.getElementById('account-badge');
  if (!badge) return;
  const identity = bili.account_identity;
  if (identity?.uname) {
    lastAccountIdentity = { ...lastAccountIdentity, ...identity };
  }
  const menu = document.getElementById('account-menu');
  if (!lastAccountIdentity?.uname) {
    badge.classList.add('hidden');
    menu?.classList.add('hidden');
    return;
  }
  badge.classList.remove('hidden');
  menu?.classList.remove('hidden');

  const current = lastAccountIdentity;
  const letter = (current.uname.trim()[0] || '?').toUpperCase();
  // nav's `face` first, then the diagnostics payload's `head_img`.
  paintAccountAvatar(current.face || bili.account_diagnostics?.head_img || '', letter, `${current.uname} 头像`);

  const compact = compactFollower(current.follower);
  setElementText('account-panel-uname', current.uname);
  setElementText('account-panel-follower', compact ? `${compact} 粉丝` : '');
  const label = compact
    ? `账号 ${current.uname} · ${compact} 粉丝`
    : `账号 ${current.uname}`;
  // No `title`: the native tooltip would cover the hover panel this chip opens.
  badge.setAttribute('aria-label', label);

  paintAccountPanelDiagnostics(bili);
}

/// The panel's four account permission rows, always readable in every state.
function paintAccountPanelDiagnostics(bili) {
  const diagnostics = bili.account_diagnostics ?? null;
  const source = bili.account_diagnostics_state || 'unavailable';
  // A summary that just repeats the restricted row labels (`… 受限`) adds
  // noise; the mixed `受限 · 部分字段未获取` suffix still carries information.
  const summary = diagnosticSummary(diagnostics, source);
  const redundant = summary.endsWith('受限');
  const summaryEl = document.getElementById('account-menu-summary');
  setElementText('account-menu-summary', redundant ? '' : summary);
  summaryEl?.classList.toggle('hidden', redundant);
  summaryEl?.classList.toggle('is-ok', summary === '全部正常');
  for (const row of diagnosticRows(diagnostics, source)) {
    const el = document.getElementById(row.row);
    if (!el) continue;
    if (el.dataset.state !== row.state) el.dataset.state = row.state;
    setElementText(row.value, row.state === 'restricted' ? '受限' : row.text);
    setElementText(row.untilId, row.until ? `至 ${row.until}` : '');
    document.getElementById(row.untilId)?.classList.toggle('hidden', !row.until);
    if (row.noteId) {
      setElementText(row.noteId, row.note);
      document.getElementById(row.noteId)?.classList.toggle('hidden', !row.note);
    }
  }
}

/// Paints both avatar slots: the header chip and the larger one in the panel.
function paintAccountAvatar(source, letter, alt) {
  paintAvatar('account-avatar', 'account-avatar-fallback', source, letter, alt);
  paintAvatar('account-panel-avatar', 'account-panel-avatar-fallback', source, letter, alt);
}

/// Swaps between an avatar image and its letter fallback. The error listener
/// is bound once per image and covers both an empty and a broken `src`; the
/// inline `onerror` this replaces never ran under the page's `script-src
/// 'self'`.
function paintAvatar(imageId, fallbackId, source, letter, alt) {
  const avatar = document.getElementById(imageId);
  const fallback = document.getElementById(fallbackId);
  if (!avatar) return;
  avatar.alt = alt;
  // `failed` marks a URL that really broke, so later ticks with the same URL
  // keep the letter mark instead of flashing a broken image. A payload with no
  // URL at all only hides the image: the face may come back unchanged.
  const showFallback = (failed = false) => {
    if (failed) avatar.dataset.broken = 'true';
    avatar.style.display = 'none';
    if (fallback) {
      fallback.textContent = letter;
      fallback.classList.remove('hidden');
    }
  };
  if (!avatar.dataset.fallbackBound) {
    avatar.dataset.fallbackBound = 'true';
    avatar.addEventListener('error', () => showFallback(true));
  }
  if (!source) {
    showFallback();
    return;
  }
  // A status tick re-runs this with the same URL, so an unchanged image is left
  // alone — re-assigning `src` refetches, and re-showing a failed one flashes a
  // broken icon. A new URL always gets a fresh try.
  const shown = avatar.getAttribute('src');
  if (shown === source && avatar.dataset.broken === 'true') return;
  avatar.style.display = '';
  fallback?.classList.add('hidden');
  if (shown !== source) {
    delete avatar.dataset.broken;
    avatar.src = source;
  }
}

export function renderYouTubeCard(yt, options = {}) {
  if (!yt) {
    setStatusIndicator('yt-status', 'status-unknown', null, '未知');
    setPlatformLiveInfoVisibility('youtube', false);
    setElementText('yt-channel-name', '-');
    setElementText('yt-title', '-');
    setElementText('yt-topic', '-');
    setElementText('yt-area', '-');
    setElementText('yt-quality', '-');
    setElementText('yt-crop-status', '关闭');
    setElementText('yt-hls-cache-status', '关闭');
    applyToggle('youtube-monitor-toggle', undefined, options.readonly);
    return;
  }

  const ytState = sourceStateForPayload(yt, { disabled: yt.enable_monitor === false });
  setStatusIndicator('yt-status', sourceStateClass(ytState), yt.check_error, sourceStateLabel(ytState));
  setPlatformLiveInfoVisibility('youtube', ytState === 'live');
  setElementText('yt-channel-name', yt.channel_name || '-');
  setElementText('yt-title', yt.title || '-');
  setElementText('yt-topic', yt.topic || '-');
  setElementText('yt-area', formatAreaText(yt.area_name, yt.area_id));
  setElementText('yt-quality', yt.quality ? getQualityDisplayText(yt.quality, 'youtube') : '-');
  setElementText('yt-crop-status', yt.crop_enabled ? '开启' : '关闭');
  setElementText('yt-hls-cache-status', formatHlsCacheStatus(yt.ffmpeg_cache_enabled, yt.ffmpeg_cache_latency_secs));
  applyToggle('youtube-monitor-toggle', monitorToggleValue(yt.enable_monitor, options), options.readonly);
}

export function renderTwitchCard(tw, options = {}) {
  if (!tw) {
    setStatusIndicator('tw-status', 'status-unknown', null, '未知');
    setPlatformLiveInfoVisibility('twitch', false);
    setElementText('tw-channel-name', '-');
    setElementText('tw-title', '-');
    setElementText('tw-game', '-');
    setElementText('tw-area', '-');
    setElementText('tw-quality', '-');
    setElementText('tw-crop-status', '关闭');
    setElementText('tw-hls-cache-status', '关闭');
    applyToggle('twitch-monitor-toggle', undefined, options.readonly);
    return;
  }

  const twState = sourceStateForPayload(tw, { disabled: tw.enable_monitor === false });
  setStatusIndicator('tw-status', sourceStateClass(twState), tw.check_error, sourceStateLabel(twState));
  setPlatformLiveInfoVisibility('twitch', twState === 'live');
  setElementText('tw-channel-name', tw.channel_name || '-');
  setElementText('tw-title', tw.title || '-');
  setElementText('tw-game', tw.game || tw.topic || '-');
  setElementText('tw-area', formatAreaText(tw.area_name, tw.area_id));
  setElementText('tw-quality', tw.quality ? getQualityDisplayText(tw.quality, 'twitch') : '-');
  setElementText('tw-crop-status', tw.crop_enabled ? '开启' : '关闭');
  setElementText('tw-hls-cache-status', formatHlsCacheStatus(tw.ffmpeg_cache_enabled, tw.ffmpeg_cache_latency_secs));
  applyToggle('twitch-monitor-toggle', monitorToggleValue(tw.enable_monitor, options), options.readonly);
}

/// The channel id rides along on the name element's dataset so the card has
/// one row instead of two.
export function setNcChannelDisplay(name, channelId) {
  const channelSpan = document.getElementById('nc-channel-name');
  if (!channelSpan) {
    return;
  }
  channelSpan.textContent = name || '-';
  if (channelId) {
    channelSpan.dataset.channelId = channelId;
  } else {
    delete channelSpan.dataset.channelId;
  }
}

export function renderNiconicoCard(nc, options = {}) {
  const scheduledRow = document.getElementById('nc-scheduled-row');

  if (!nc) {
    setStatusIndicator('nc-status', 'status-unknown', null, '未知');
    setPlatformLiveInfoVisibility('niconico', false);
    if (scheduledRow) {
      scheduledRow.style.display = 'none';
    }
    setNcChannelDisplay('-', '');
    setElementText('nc-title', '-');
    setElementText('nc-scheduled', '-');
    setElementText('nc-area', '-');
    setElementText('nc-quality', '-');
    setElementText('nc-crop-status', '关闭');
    setElementText('nc-hls-cache-status', '关闭');
    applyToggle('niconico-monitor-toggle', undefined, options.readonly);
    return;
  }

  // An upcoming 放送予定 is worth showing even though it is not on air yet.
  const ncScheduled = !nc.is_live && !!(nc.scheduled_start || (nc.title && nc.live_id));
  const ncState = sourceStateForPayload(nc, { disabled: nc.enable_monitor === false });
  const scheduled = ncState === 'scheduled' || (ncState === 'offline' && ncScheduled);
  const ncClass = scheduled ? 'status-scheduled' : sourceStateClass(ncState);
  setStatusIndicator('nc-status', ncClass, nc.check_error, scheduled ? '已排期' : sourceStateLabel(ncState));
  setPlatformLiveInfoVisibility('niconico', ncState === 'live' || scheduled);
  if (scheduledRow) {
    scheduledRow.style.display = nc.scheduled_start && !nc.is_live ? '' : 'none';
  }
  setNcChannelDisplay(nc.channel_name, nc.channel_id);
  setElementText('nc-title', nc.title || '-');
  setElementText('nc-scheduled', nc.scheduled_start ? formatScheduledStart(nc.scheduled_start) : '-');
  setElementText('nc-area', formatAreaText(nc.area_name, nc.area_id));
  setElementText('nc-quality', nc.quality ? getQualityDisplayText(nc.quality, 'niconico') : '-');
  setElementText('nc-crop-status', nc.crop_enabled ? '开启' : '关闭');
  setElementText('nc-hls-cache-status', formatHlsCacheStatus(nc.ffmpeg_cache_enabled, nc.ffmpeg_cache_latency_secs));
  applyToggle('niconico-monitor-toggle', monitorToggleValue(nc.enable_monitor, options), options.readonly);
}

/// Paints every platform card from one `/api/status` style payload.
export function renderStatusCards(status, options = {}) {
  renderBilibiliCard(status.bilibili || {}, options);
  renderYouTubeCard(status.youtube, options);
  renderTwitchCard(status.twitch, options);
  renderNiconicoCard(status.niconico, options);
}

/// Replaces the channel/title fields with a short message when the status
/// payload could not be read at all.
export function setStatusCardsMessage(message) {
  document.querySelectorAll('[data-readonly-state]').forEach(element => {
    applyToggle(element.id, undefined, true);
  });
  for (const id of ['bili-status', 'yt-status', 'tw-status', 'nc-status']) {
    setStatusIndicator(id, 'status-unknown', null, '未知');
  }
  updateAppLiveBadge(false);
  setElementText('app-live-badge-text', '连接中断');
  renderBiliNetworkPanel({ ffmpeg_running: false });
  paintBiliLiveStats({});
  setElementText('bili-title', message);
  setElementText('yt-channel-name', message);
  setElementText('tw-channel-name', message);
  setElementText('nc-channel-name', message);
}
