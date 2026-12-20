// state.js — extracted from app.js

export const state = {
  channelsData: null,
  areasData: null,
  managedDataGeneration: 0,
  activeView: 'overview',
  monitorToggleSaveState: new Map(),
  // Until the first authoritative cluster snapshot arrives, monitor writes
  // stay fenced. A standalone response explicitly opens them.
  localNodeCanEnableMonitorToggles: false,
  clusterMonitorAccess: 'unknown',
  hooks: {},
};

// Global config data for access across functions
window.configData = {
  enable_lol_monitor: false,
  riot_api_key: '',
  holodex_api_key: '',
  youtube_api_key: '',
  show_priority_channel: false,
  show_twitch: true,
  show_niconico: false,
  youtube_rss_enabled: true,
  priority_channel: {},
  cluster: {},
  bilibili: {},
  youtube: {},
  twitch: {},
  niconico: {}
};
function mergeConfigData(config) {
  window.configData = {
    ...window.configData,
    ...config,
    niconico: { ...window.configData.niconico, ...config.niconico },
    cluster: { ...window.configData.cluster, ...config.cluster },
    priority_channel: { ...window.configData.priority_channel, ...config.priority_channel },
    bilibili: { ...window.configData.bilibili, ...config.bilibili },
    youtube: { ...window.configData.youtube, ...config.youtube },
    twitch: { ...window.configData.twitch, ...config.twitch }
  };
  applyDashboardCardVisibility();
  return window.configData;
}
// Presentation is independent of the monitor and automatic-switch toggles.
function applyDashboardCardVisibility(config = window.configData) {
  for (const [platform, visible] of [['priority', config.show_priority_channel === true], ['twitch', config.show_twitch !== false], ['niconico', config.show_niconico === true], ['cluster', config.cluster?.enabled === true]]) {
    const card = document.querySelector(`.card[data-platform="${platform}"]`);
    if (card) card.classList.toggle('hidden', !visible);
  }
  const columns = 2 + Number(config.show_twitch !== false) + Number(config.show_niconico === true);
  const dashboard = document.querySelector('.dashboard');
  dashboard?.style.setProperty('--platform-columns', columns);
  for (const platform of ['twitch', 'niconico']) {
    const card = document.querySelector(`.card[data-platform="${platform}"]`);
    card?.classList.toggle('dashboard-wide-last', columns === 3 && (platform === 'niconico' ? config.show_niconico === true : config.show_niconico !== true));
  }
}
function updateMonitorToggleStates(config = window.configData) {
  const youtubeToggle = document.getElementById('youtube-monitor-toggle');
  const twitchToggle = document.getElementById('twitch-monitor-toggle');
  const niconicoToggle = document.getElementById('niconico-monitor-toggle');
  const canEnable = state.localNodeCanEnableMonitorToggles;

  if (youtubeToggle) {
    applyMonitorToggleConfigState(youtubeToggle, 'youtube-monitor-toggle', canEnable && config.youtube?.enable_monitor !== false);
  }
  if (twitchToggle) {
    applyMonitorToggleConfigState(twitchToggle, 'twitch-monitor-toggle', canEnable && config.twitch?.enable_monitor !== false);
  }
  if (niconicoToggle) {
    applyMonitorToggleConfigState(niconicoToggle, 'niconico-monitor-toggle', canEnable && config.niconico?.enable_monitor === true);
  }
}

function syncMonitorTogglesWithClusterRole(config = window.configData) {
  updateMonitorToggleStates(config);
  const danmakuEnabled = state.localNodeCanEnableMonitorToggles
    && config.bilibili?.enable_danmaku_command !== false;
  updateDanmakuCommandToggle(danmakuEnabled);
}

function applyPriorityAutoRestartToggle(config = window.configData) {
  const autoRestartToggle = document.getElementById('priority-auto-restart-toggle');
  if (autoRestartToggle && config.priority_channel) {
    applyMonitorToggleConfigState(autoRestartToggle, 'priority-auto-restart-toggle', !!config.priority_channel.auto_restart);
  }
}
function applyMonitorToggleConfigState(toggle, toggleId, enabled) {
  const toggleState = state.monitorToggleSaveState.get(toggleId);
  if (toggleState?.timer || toggleState?.inFlight) {
    return;
  }

  toggle.checked = enabled;
  if (toggleState) {
    toggleState.confirmed = enabled;
    toggleState.desired = enabled;
  }
}
function updateDanmakuCommandToggle(enabled) {
  const toggle = document.getElementById('bili-danmaku-command-toggle');
  if (toggle && typeof enabled === 'boolean') {
    applyMonitorToggleConfigState(toggle, 'bili-danmaku-command-toggle', enabled);
  }
}
// Stored as holodex_monitor_gate; the switch shows the inverse, yt-dlp 兜底.
function applyHolodexMonitorGateToggle(enabled) {
  const toggle = document.getElementById('holodex-monitor-gate-toggle');
  if (toggle) {
    toggle.checked = !enabled;
  }
}

export function invalidateManagedData() {
  state.managedDataGeneration += 1;
  state.channelsData = null;
  state.areasData = null;
  for (const id of ['channels-content', 'areas-content']) {
    const list = document.getElementById(id);
    if (list) delete list.dataset.loaded;
  }
}
function isViewActive(name) {
  return state.activeView === name;
}
function createAreaOption(value, label) {
  const option = document.createElement('option');
  option.value = value;
  option.textContent = label;
  return option;
}

function createSelectOption(value, label) {
  return createAreaOption(value, label);
}
function normalizeAreaData(data) {
  return Array.isArray(data) ? { areas: data } : (data || { areas: [] });
}
function getAreaList(data = state.areasData) {
  return normalizeAreaData(data).areas || [];
}
/// Bilibili's catch-all 其他单机. Pinned first in every picker so it is not
/// buried in id order.
const DEFAULT_AREA_ID = 235;

function isDefaultArea(area) {
  return Number(area?.id) === DEFAULT_AREA_ID;
}

function getSortedAreas(areas) {
  const defaults = [];
  const rest = [];
  for (const area of areas || []) {
    (isDefaultArea(area) ? defaults : rest).push(area);
  }
  return defaults.concat(rest);
}
function appendAreaOptions(select, areas, includeId = false) {
  getSortedAreas(areas).forEach(area => {
    const label = includeId ? `${area.name} (${area.id})` : area.name;
    select.appendChild(createAreaOption(area.id, label));
  });
}
function restreamNameForPlatform(channel, platform) {
  if (platform === 'niconico') {
    const niconicoName = (channel.niconico_name || '').trim();
    if (niconicoName) return niconicoName;
  }
  return channel.name;
}
function createPlatformChannelOption(channel, platform) {
  const platforms = channel.platforms || {};
  const restreamName = restreamNameForPlatform(channel, platform);
  const option = createSelectOption(
    JSON.stringify({
      id: platforms[platform],
      name: restreamName
    }),
    restreamName
  );
  if (platform === 'niconico' && channel.name && channel.name !== restreamName) {
    option.title = channel.name;
  }
  return option;
}
function appendPlatformChannelOptions(select, platform) {
  if (!state.channelsData || !Array.isArray(state.channelsData.channels)) return;

  state.channelsData.channels.forEach(channel => {
    const platforms = channel.platforms || {};
    if (platforms[platform]) {
      select.appendChild(createPlatformChannelOption(channel, platform));
    }
  });
}
// Helper function to get area name by ID
function getAreaName(areaId) {
  if (!state.areasData || !state.areasData.areas) return areaId.toString();
  const area = state.areasData.areas.find(a => a.id === areaId);
  return area ? area.name : areaId.toString();
}

export {
  applyDashboardCardVisibility,
  mergeConfigData,
  updateMonitorToggleStates,
  syncMonitorTogglesWithClusterRole,
  applyPriorityAutoRestartToggle,
  applyMonitorToggleConfigState,
  updateDanmakuCommandToggle,
  applyHolodexMonitorGateToggle,
  isViewActive,
  createAreaOption,
  createSelectOption,
  normalizeAreaData,
  getAreaList,
  getSortedAreas,
  appendAreaOptions,
  createPlatformChannelOption,
  appendPlatformChannelOptions,
  getAreaName,
};
