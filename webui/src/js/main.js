// 面板版本：页头注入的快照号，吐出到控制台，一眼能看出页面是不是这一版的。
const assetVersion = document.querySelector('meta[name="asset-version"]')?.content || '';
if (assetVersion) console.info('[bilistream] 面板版本', assetVersion);

// main.js — view router, login gate, SSE wakeup, and timers.

import { isDashboardVisible, showNotification } from './dom.js';
import { initTooltips } from './tooltip.js';
import { initPlatformCardLinks } from './platform-links.js';
import { state, isViewActive, invalidateManagedData } from './state.js';
import { ensureWebUiAccess, getJson, postJson } from './api.js';
import { initAccountMenu } from './account-menu.js';
import { formatNetworkRate, formatSpeedRatio, formatFps } from './format.js';
import { createAnalyticsLoader } from './analytics-loader.js';
import { createNotifyLoader } from './notify-loader.js';
import { configureEventStream, initEventStream } from './events.js';
import { startLogRefresh, initLogControls, refreshLogs } from './logs.js';
import { initNotifyLogs, startNotifyLogRefresh, refreshNotifyLogs } from './notify-logs.js';
import { initManagementControls, loadManagementListsOnce } from './manage.js';
import { showUploads } from './uploads.js';
import {
  initAntiCollisionControls,
  initSystemSettingsActions,
  initFooterUpdateControls,
  initThemeControls,
  loadSystemConfig,
  loadVersion,
  autoCheckUpdates,
  loadTheme,
  reloadServerConfig,
} from './settings.js';
import { checkSetupStatus, initSetupControls } from './setup.js';
import { initCropModalControls } from './crop.js';
import { initClusterControls, startClusterRefresh, refreshClusterStatus } from './cluster.js';
import { initClusterMembership, refreshMembership } from './cluster-membership.js';
import {
  applyStreamListConfig,
  initDashboardControls,
  initStreamListFold,
  initHolodexLoginModalControls,
  initFaceAuthModalControls,
  initStatusRefresh,
  maybeLoadStreamList,
  startStreamListDurationTicker,
  stopStreamListDurationTicker,
  loadChannelData,
  setOnAir,
} from './overview.js';
import { initStreamLayoutControls } from './stream-layout.js';
import {
  refreshNetworkStatus,
  refreshStatus,
  updatePriorityToggleAvailability,
} from './status-refresh.js';
import { initAreaModalControls, switchToStream } from './switch-flow.js';
import { invalidateDashboardReads } from './dashboard-state.js';

const VIEW_IDS = ['overview', 'uploads', 'manage', 'settings', 'logs', 'analytics', 'notify'];
const viewsLoaded = new Set();

// 统计 is a lazy chunk (W14 P1). It must not import stateful app modules, so
// the few it needs are injected here.
const analytics = createAnalyticsLoader({
  importer: () => import('./analytics.js'),
  getView: () => document.getElementById('view-analytics'),
  deps: { getJson, postJson, showNotification, isDashboardVisible, formatNetworkRate, formatSpeedRatio, formatFps },
  reload: () => window.location.reload(),
  isActive: () => isViewActive('analytics'),
});

const notify = createNotifyLoader({
  importer: () => import('./notify-panel.js'),
  getView: () => document.getElementById('view-notify'),
  // Saved-view activation waits for the setup gate to reveal the dashboard.
  // Otherwise an import error can focus a button while its ancestor is hidden.
  isActive: () => isViewActive('notify') && isDashboardVisible() && document.documentElement.classList.contains('app-ready'),
  reload: () => window.location.reload(),
});

document.addEventListener('bilistream:open-model-editor', event => {
  const target = event.detail;
  if (target?.role === 'planner' || target?.role === 'image_generation') {
    activateView('notify');
    notify.openModelEditor({ role: target.role, returnTo: 'analytics' });
    return;
  }
  if (!target || typeof target.providerId !== 'string' || typeof target.modelId !== 'string') return;
  activateView('notify');
  notify.openModelEditor({ providerId: target.providerId, modelId: target.modelId, returnTo: 'analytics' });
});
document.addEventListener('bilistream:open-memory-settings', () => {
  activateView('notify');
  notify.openMemorySettings();
});
document.addEventListener('bilistream:open-judge-settings', () => {
  activateView('notify');
  notify.openJudgeSettings();
});
document.addEventListener('bilistream:open-ai-usage', event => {
  if (analytics.queueUsageTarget(event.detail)) activateView('analytics');
});
document.addEventListener('bilistream:show-ai-usage', () => {
  if (analytics.queueWorkspace('usage')) activateView('analytics');
});

function loadViewData(name) {
  switch (name) {
    case 'overview':
      maybeLoadStreamList();
      refreshNetworkStatus();
      break;
    case 'manage':
      loadManagementListsOnce();
      break;
    case 'settings':
      loadSystemConfig();
      break;
    case 'notify':
      // QQ 通知 has its own endpoint and save contract, so it owns its own
      // view and its own first-load fetch instead of riding on 系统设置.
      notify.mount();
      break;
    case 'logs':
      // 系统日志 and QQ 日志 are two halves of one stream; both live here now,
      // so opening the page loads both tables instead of waiting for the timer.
      refreshLogs();
      refreshNotifyLogs();
      break;
    case 'analytics':
      analytics.mount();
      break;
  }
}

function setUploadAvailability(available) {
  const tab = document.getElementById('tab-uploads');
  if (!tab) return;
  tab.hidden = !available;
  if (!available && isViewActive('uploads')) activateView('overview');
  markNavOverflow();
}

function activateView(name, options = {}) {
  if (!VIEW_IDS.includes(name) || document.getElementById(`tab-${name}`)?.hidden) {
    name = 'overview';
  }

  state.activeView = name;
  showUploads(name === 'uploads');

  for (const id of VIEW_IDS) {
    const panel = document.getElementById(`view-${id}`);
    const tab = document.getElementById(`tab-${id}`);
    const selected = id === name;

    panel?.classList.toggle('is-active', selected);
    if (tab) {
      tab.classList.toggle('is-active', selected);
      tab.setAttribute('aria-selected', selected ? 'true' : 'false');
    }
  }

  try {
    localStorage.setItem('activeView', name);
  } catch (error) {
    // Storage can be unavailable in private windows; navigation still works.
  }

  if (name !== 'analytics') analytics.unmount();
  document.getElementById(`tab-${name}`)?.scrollIntoView?.({ block: 'nearest', inline: 'nearest' });
  markNavOverflow();

  if (!viewsLoaded.has(name)) {
    viewsLoaded.add(name);
    loadViewData(name);
  } else if (options.reload || name === 'overview' || name === 'analytics' || name === 'notify') {
    // 统计 refetches on every activation, like 日志.
    // The 直播与预告 panel catches up every time the overview comes back.
    loadViewData(name);
  }
  if (name === 'overview') startStreamListDurationTicker();
  else stopStreamListDurationTicker();
}

// R4: mark which edges of the scrolling tab row are clipped (edge fade in CSS).
function markNavOverflow() {
  const nav = document.querySelector('.tabbar__inner');
  if (!nav) return;
  const max = nav.scrollWidth - nav.clientWidth - 1;
  const x = nav.scrollLeft;
  nav.dataset.overflow = max <= 0 ? '' : x <= 0 ? 'end' : x >= max ? 'start' : 'both';
}

function initAccountBadge() {
  initAccountMenu();
}

function initViewRouter() {
  const tabs = Array.from(document.querySelectorAll('.tab[data-view]'));
  const nav = document.querySelector('.tabbar__inner');
  nav?.addEventListener('scroll', markNavOverflow, { passive: true });
  window.addEventListener('resize', markNavOverflow);

  tabs.forEach(tab => {
    if (tab.dataset.view === 'analytics') {
      // P4: start fetching the chunk on intent; import() is memoised.
      for (const type of ['pointerenter', 'focus', 'touchstart']) {
        tab.addEventListener(type, analytics.prefetch, { once: true, passive: true });
      }
    }
    tab.addEventListener('click', () => activateView(tab.dataset.view));
    tab.addEventListener('keydown', event => {
      const offset = event.key === 'ArrowRight' ? 1 : event.key === 'ArrowLeft' ? -1 : 0;
      if (!offset) return;

      event.preventDefault();
      const visible = tabs.filter(item => !item.hidden);
      const next = visible[(visible.indexOf(tab) + offset + visible.length) % visible.length];
      next.focus();
      activateView(next.dataset.view);
    });
  });

  let saved = null;
  try {
    saved = localStorage.getItem('activeView');
  } catch (error) {
    // Ignore unavailable storage and fall back to the default view.
  }

  activateView(saved || 'overview');
}

// Reloads the config and re-applies the 直播与预告 panel's key layout, which
// also refetches an open panel.
function reloadConfigAndStreamList() {
  reloadServerConfig().then(config => {
    if (config) applyStreamListConfig(config);
    else maybeLoadStreamList();
  });
}

function bindEventStream() {
  configureEventStream({
    onStatus: () => {
      invalidateDashboardReads();
      refreshStatus();
      notify.noteStatus();
    },
    onConfig: () => {
      invalidateDashboardReads();
      invalidateManagedData();
      reloadConfigAndStreamList();
      refreshStatus();
      refreshClusterStatus();
    },
    onStreamList: maybeLoadStreamList,
    onHistory: () => {
      // A history push only marks the view stale: the 自动刷新 setting — not the
      // writer's SSE cadence — decides when a round runs, so a busy history feed
      // cannot turn into a reload every few seconds.
      if (isViewActive('analytics')) analytics.noteHistory?.();
    },
    onCluster: () => {
      invalidateDashboardReads();
      refreshClusterStatus();
      if (isViewActive('settings')) refreshMembership();
    },
    onRefresh: () => {
      invalidateDashboardReads();
      invalidateManagedData();
      reloadConfigAndStreamList();
      refreshStatus();
      refreshClusterStatus();
    },
  });
}

async function boot() {
  loadTheme();
  const access = await ensureWebUiAccess();
  if (access?.uploads_only) {
    initThemeControls();
    document.title = '录像投稿 · Bilistream';
    const page = document.getElementById('main-page');
    const view = document.getElementById('view-uploads');
    page.querySelector('.tabbar').remove();
    page.querySelector('#app-live-badge').remove();
    page.querySelector('#check-updates-btn').remove();
    page.querySelector('.views').replaceChildren(view);
    view.removeAttribute('aria-labelledby');
    view.removeAttribute('role');
    view.classList.add('is-active');
    document.documentElement.classList.add('app-ready');
    showUploads(true);
    return;
  }
  setUploadAvailability(access?.uploads_available === true);
  state.hooks.setUploadAvailability = setUploadAvailability;
  state.hooks.switchToStream = switchToStream;
  state.hooks.refreshStatus = refreshStatus;
  state.hooks.reloadServerConfig = reloadServerConfig;
  state.hooks.refreshClusterStatus = refreshClusterStatus;
  state.hooks.updatePriorityToggleAvailability = updatePriorityToggleAvailability;
  state.hooks.setOnAir = setOnAir;

  bindEventStream();
  startLogRefresh();
  startNotifyLogRefresh();
  initStreamListFold();
  initStreamLayoutControls();
  initViewRouter();
  initDashboardControls();
  initAntiCollisionControls();
  initSystemSettingsActions();
  initLogControls();
  initNotifyLogs();
  initFooterUpdateControls();
  initThemeControls();
  initSetupControls();
  initCropModalControls();
  initAreaModalControls();
  initManagementControls();
  initHolodexLoginModalControls();
  initFaceAuthModalControls();
  initClusterControls();
  initClusterMembership();
  initTooltips();
  initPlatformCardLinks();
  initAccountBadge();

  document.addEventListener('visibilitychange', () => {
    if (isDashboardVisible()) {
      invalidateDashboardReads();
      startStreamListDurationTicker();
      if (isViewActive('logs')) {
        refreshLogs();
        refreshNotifyLogs();
      }
      if (isViewActive('analytics')) analytics.refreshIfVisible();
      if (isViewActive('notify')) notify.mount();
      refreshStatus();
      refreshClusterStatus();
      refreshMembership();
      maybeLoadStreamList();
    } else {
      stopStreamListDurationTicker();
    }
  });

  initEventStream();
  checkSetupStatus().then(needsSetup => {
    if (!needsSetup) {
      if (isViewActive('notify')) notify.mount();
      loadVersion();
      initStatusRefresh();
      startClusterRefresh();
      loadChannelData();
      setTimeout(autoCheckUpdates, 2000);
    }
  });
}

boot();

export {
  loadViewData,
  activateView,
  initViewRouter,
  boot,
};
