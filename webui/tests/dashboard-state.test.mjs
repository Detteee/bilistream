import test from 'node:test';
import assert from 'node:assert/strict';
import {
  clusterReadinessLabel,
  clusterStateDisplay,
  dashboardReadGeneration,
  dashboardReadIsCurrent,
  invalidateDashboardReads,
  projectClusterDashboard,
} from '../src/js/dashboard-state.js';

test('dashboard projection keeps selected owner pending until a receipt confirms promotion', () => {
  const projected = projectClusterDashboard({
    enabled: true,
    local_node_id: 'ny',
    active_owner: 'ca',
    nodes: [{
      node_id: 'ca',
      role: 'active',
      health: { healthy: true },
      last_seen: 1,
      execution: {
        held: false,
        stamp: { node_id: 'ca', owner: 'ca', epoch: 9 },
        receipt: { active: true, completed: false, completed_epoch: 9 },
      },
    }, { node_id: 'ny', role: 'standby', health: { healthy: true }, last_seen: 1 }],
    dashboard: {
      schema_version: 1,
      execution_epoch: 9,
      selected_owner: 'ca',
      confirmed_owner: null,
      handoff_phase: 'pending',
      local_monitoring: 'pending',
      nodes: [{ node_id: 'ca', availability: 'ready', readiness: 'pending', selected: true, confirmed: false }],
    },
  });
  assert.equal(projected.selectedOwner, 'ca');
  assert.equal(projected.confirmedOwner, null);
  assert.equal(projected.handoffPhase, 'pending');
  assert.equal(projected.localMonitoring, 'pending');
  assert.equal(projected.nodes.get('ca').readiness, 'pending');
});

test('legacy payloads conservatively map missing dashboard fields to unknown or pending', () => {
  const projected = projectClusterDashboard({
    enabled: true,
    local_node_id: 'sg',
    active_owner: 'ca',
    nodes: [{ node_id: 'sg', is_local: true, execution_role: 'uploader_only', role: 'standby', last_seen: 1, health: { healthy: true } }],
  });
  assert.equal(projected.legacy, true);
  assert.equal(projected.localMonitoring, 'uploader_only');
  assert.equal(projected.handoffPhase, 'pending');
  assert.equal(projected.nodes.get('sg').readiness, 'blocked');
});

test('dashboard read invalidation monotonically fences late responses', () => {
  const before = dashboardReadGeneration();
  const after = invalidateDashboardReads();
  assert.equal(after, before + 1);
  assert.equal(dashboardReadGeneration(), after);
  assert.equal(dashboardReadIsCurrent(before), false);
  assert.equal(dashboardReadIsCurrent(after), true);
});

test('a response that resolves after invalidation cannot be committed to the view', async () => {
  let resolveResponse;
  const response = new Promise(resolve => { resolveResponse = resolve; });
  const generation = dashboardReadGeneration();
  let painted = null;
  const read = (async () => {
    const snapshot = await response;
    if (dashboardReadIsCurrent(generation)) painted = snapshot;
  })();
  invalidateDashboardReads();
  resolveResponse({ owner: 'old' });
  await read;
  assert.equal(painted, null);
});

test('owner status copy names pending transfer, uncertain authority and failed restart recovery', () => {
  assert.equal(clusterReadinessLabel({ handoffPhase: 'pending', localNodeId: 'ca', nodes: new Map([['ca', { selected: true, readiness: 'pending' }]]) }, 'ca'), '交接待确认');
  assert.equal(clusterReadinessLabel({ handoffPhase: 'pending', localNodeId: 'ca', nodes: new Map([['ca', { selected: true, readiness: 'unknown' }]]) }, 'ca'), '活跃状态待确认');
  assert.equal(clusterReadinessLabel({ handoffPhase: 'recovery_required', localNodeId: 'ca', nodes: new Map([['ca', { selected: true, readiness: 'ready' }]]) }, 'ca'), '重启待恢复');
});

test('cluster header labels only a receipt-confirmed owner as active', () => {
  assert.deepEqual(clusterStateDisplay({ enabled: true, nodes: [] }, {
    handoffPhase: 'pending', selectedOwner: 'ca', confirmedOwner: null,
  }), { state: 'unknown', label: '交接待确认' });
  assert.deepEqual(clusterStateDisplay({ enabled: true, nodes: [{ node_id: 'ca', name: 'CA' }] }, {
    handoffPhase: 'stable', selectedOwner: 'ca', confirmedOwner: 'ca',
  }), { state: 'live', label: 'CA' });
});

