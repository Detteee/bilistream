import test from 'node:test';
import assert from 'node:assert/strict';
import { controllerDocument } from './helpers/controller-dom.mjs';

globalThis.window = { configData: {} };
globalThis.document = controllerDocument();

const { state } = await import('../src/js/state.js');
const {
  applyLocalMonitorToggleAvailability,
  isConfirmedLocalMonitorOwner,
  synchronizeDashboardForClusterState,
  updateLocalMonitorControlState,
} = await import('../src/js/cluster.js');

function localOwnerSnapshot({ held = false, ffmpegRunning = false, receipt } = {}) {
  const confirmed = ffmpegRunning || (receipt?.active === true && receipt.completed === true && receipt.completed_epoch === 7);
  return {
    enabled: true,
    local_node_id: 'ca',
    active_owner: 'ca',
    nodes: [{
      node_id: 'ca',
      is_local: true,
      role: 'active',
      ffmpeg_running: ffmpegRunning,
      execution: {
        held,
        stamp: { node_id: 'ca', owner: 'ca', epoch: 7 },
        receipt,
      },
    }],
    dashboard: {
      schema_version: 1,
      execution_epoch: 7,
      selected_owner: 'ca',
      confirmed_owner: confirmed && !held ? 'ca' : null,
      handoff_phase: confirmed && !held ? 'stable' : 'pending',
      local_monitoring: confirmed && !held ? 'allowed' : 'pending',
      nodes: [{
        node_id: 'ca', availability: 'ready', readiness: confirmed && !held ? 'ready' : 'pending',
        selected: true, confirmed: confirmed && !held,
      }],
    },
  };
}

test('a selected local owner is not confirmed until execution is released and active', () => {
  const pendingPromotion = localOwnerSnapshot({ held: true });
  assert.equal(isConfirmedLocalMonitorOwner(pendingPromotion), false);

  const confirmedPromotion = localOwnerSnapshot({
    receipt: { active: true, completed: true, completed_epoch: 7 },
  });
  assert.equal(isConfirmedLocalMonitorOwner(confirmedPromotion), true);

  const wrongEpoch = localOwnerSnapshot({
    receipt: { active: true, completed: true, completed_epoch: 6 },
  });
  assert.equal(isConfirmedLocalMonitorOwner(wrongEpoch), false);

  assert.equal(isConfirmedLocalMonitorOwner(localOwnerSnapshot({ ffmpegRunning: true })), true);
  assert.equal(isConfirmedLocalMonitorOwner({
    local_node_id: 'ca',
    active_owner: 'ca',
    nodes: [{ node_id: 'ca', is_local: true, role: 'active' }],
  }), false, 'an active role without execution evidence cannot confirm promotion');
});

test('pending, standby and active roles have distinct monitor switch states', () => {
  const ids = [
    'youtube-monitor-toggle',
    'twitch-monitor-toggle',
    'niconico-monitor-toggle',
    'bili-danmaku-command-toggle',
    'priority-toggle',
  ];
  const controls = new Map(ids.map(id => [id, document.node(id, 'input')]));

  applyLocalMonitorToggleAvailability({ enabled: true }, false, true);
  for (const input of controls.values()) {
    assert.equal(input.disabled, true);
    assert.equal(input.indeterminate, true);
    assert.equal(input.getAttribute('aria-checked'), 'mixed');
    assert.equal(input.dataset.clusterMonitorState, 'pending');
  }

  applyLocalMonitorToggleAvailability({ enabled: true }, false, false);
  for (const input of controls.values()) {
    assert.equal(input.disabled, true);
    assert.equal(input.indeterminate, false);
    assert.equal(input.dataset.clusterMonitorState, 'standby');
    assert.equal(input.getAttribute('aria-checked'), null);
  }

  applyLocalMonitorToggleAvailability({ enabled: false }, true, false);
  for (const input of controls.values()) {
    assert.equal(input.disabled, false);
    assert.equal(input.indeterminate, false);
    assert.equal(input.dataset.clusterMonitorState, undefined);
  }
});

test('versioned disabled projection keeps the local monitor switches editable', () => {
  const disabled = {
    enabled: false,
    local_node_id: 'local',
    dashboard: {
      schema_version: 1,
      selected_owner: null,
      confirmed_owner: null,
      handoff_phase: 'disabled',
      local_monitoring: 'disabled',
      nodes: [],
    },
  };

  assert.equal(updateLocalMonitorControlState(disabled), true);
  for (const id of ['youtube-monitor-toggle', 'twitch-monitor-toggle', 'niconico-monitor-toggle', 'bili-danmaku-command-toggle', 'priority-toggle']) {
    const input = document.getElementById(id);
    assert.equal(input.disabled, false);
    assert.equal(input.indeterminate, false);
    assert.equal(input.dataset.clusterMonitorState, undefined);
    assert.match(input.getAttribute('aria-label'), /启用/);
  }
});

test('every blocked monitor gate has a visible short state for assistive text', () => {
  const states = [
    ['no_quorum', '无多数确认'],
    ['owner_disagreement', '节点分歧'],
    ['uncommitted', '待持久化'],
    ['blocked', '执行受阻'],
    ['uploader_only', '仅投稿'],
    ['draining', '维护中'],
    ['network_unstable', '网络不稳'],
  ];
  for (const [stateName, label] of states) {
    applyLocalMonitorToggleAvailability({ enabled: true }, false, false, stateName);
    const input = document.getElementById('youtube-monitor-toggle');
    assert.equal(input.disabled, true, stateName);
    assert.equal(input.dataset.clusterMonitorState, stateName);
    assert.match(input.getAttribute('aria-label'), new RegExp(label));
  }
});

test('pending promotion skips config reload; confirmation reloads config before status', async () => {
  const previousHooks = state.hooks;
  const calls = [];
  let configReloaded = false;
  const youtubeToggle = document.node('youtube-monitor-toggle', 'input');
  window.configData = { youtube: { enable_monitor: false } };
  state.localNodeCanEnableMonitorToggles = true;
  state.hooks = {
    reloadServerConfig: async () => {
      calls.push('config');
      window.configData.youtube.enable_monitor = true;
      configReloaded = true;
      return window.configData;
    },
    refreshStatus: async () => {
      calls.push('status');
      if (configReloaded) assert.equal(window.configData.youtube.enable_monitor, true);
      else assert.equal(window.configData.youtube.enable_monitor, false);
    },
  };

  try {
    updateLocalMonitorControlState(localOwnerSnapshot({ held: true }));
    assert.equal(state.localNodeCanEnableMonitorToggles, false, 'a selected-but-held owner cannot edit monitor switches');
    assert.equal(youtubeToggle.indeterminate, true);
    assert.equal(youtubeToggle.disabled, true);

    await synchronizeDashboardForClusterState(localOwnerSnapshot({ held: true }));
    assert.deepEqual(calls, ['status']);

    calls.length = 0;
    window.configData.youtube.enable_monitor = false;
    configReloaded = false;
    applyLocalMonitorToggleAvailability(localOwnerSnapshot(), false, true);
    await synchronizeDashboardForClusterState(localOwnerSnapshot({
      receipt: { active: true, completed: true, completed_epoch: 7 },
    }));
    assert.deepEqual(calls, ['config', 'status']);
    assert.equal(window.configData.youtube.enable_monitor, true, 'the fresh server config replaces the stale all-off state');
    assert.equal(youtubeToggle.disabled, false, 'the completed config reload unlocks the confirmed active owner');
    assert.equal(youtubeToggle.indeterminate, false);
    assert.equal(youtubeToggle.dataset.clusterMonitorState, undefined);
    assert.equal(youtubeToggle.checked, true, 'the fresh config value is visible after the pending state clears');
  } finally {
    state.hooks = previousHooks;
  }
});

test('a failed config reload keeps confirmed-owner switches pending until a later read succeeds', async () => {
  const previousHooks = state.hooks;
  const previousSetTimeout = globalThis.setTimeout;
  const previousClearTimeout = globalThis.clearTimeout;
  const calls = [];
  let attempt = 0;
  let scheduledRetry = false;
  const youtubeToggle = document.node('youtube-monitor-toggle', 'input');
  state.localNodeCanEnableMonitorToggles = false;
  state.hooks = {
    reloadServerConfig: async () => {
      calls.push('config');
      attempt += 1;
      if (attempt === 1) return null;
      window.configData.youtube.enable_monitor = true;
      return window.configData;
    },
    refreshStatus: async () => calls.push('status'),
  };
  globalThis.setTimeout = callback => {
    scheduledRetry = typeof callback === 'function';
    return 1;
  };
  globalThis.clearTimeout = () => {};

  try {
    window.configData = { youtube: { enable_monitor: false } };
    const confirmed = localOwnerSnapshot({
      receipt: { active: true, completed: true, completed_epoch: 7 },
    });
    await synchronizeDashboardForClusterState(confirmed);
    assert.deepEqual(calls, ['config', 'status']);
    assert.equal(scheduledRetry, true);
    assert.equal(youtubeToggle.disabled, true);
    assert.equal(youtubeToggle.indeterminate, true);
    assert.equal(youtubeToggle.dataset.clusterMonitorState, 'pending');

    calls.length = 0;
    await synchronizeDashboardForClusterState(confirmed);
    assert.deepEqual(calls, ['config', 'status']);
    assert.equal(youtubeToggle.disabled, false);
    assert.equal(youtubeToggle.indeterminate, false);
    assert.equal(youtubeToggle.checked, true);
  } finally {
    state.hooks = previousHooks;
    globalThis.setTimeout = previousSetTimeout;
    globalThis.clearTimeout = previousClearTimeout;
  }
});
