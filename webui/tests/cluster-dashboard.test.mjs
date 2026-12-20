import test from 'node:test';
import assert from 'node:assert/strict';
import {
  dashboardReadGeneration,
  invalidateDashboardReads,
  projectClusterDashboard,
} from '../src/js/dashboard-state.js';
import { sourceStateClass, sourceStateForPayload, sourceStateLabel } from '../src/js/cluster-health.js';

test('dashboard invalidation monotonically fences every controller read', () => {
  const before = dashboardReadGeneration();
  const after = invalidateDashboardReads();
  assert.equal(after, before + 1);
  assert.equal(dashboardReadGeneration(), after);
});

test('versioned dashboard projection keeps selected and confirmed owners separate', () => {
  const projection = projectClusterDashboard({
    enabled: true,
    local_node_id: 'ca',
    active_owner: 'ca',
    nodes: [{ node_id: 'ca', role: 'active', health: { healthy: true } }, { node_id: 'ny', role: 'standby', health: { healthy: true } }],
    dashboard: {
      schema_version: 1,
      execution_epoch: 12,
      selected_owner: 'ca',
      confirmed_owner: null,
      handoff_phase: 'pending',
      local_monitoring: 'pending',
      nodes: [
        { node_id: 'ca', availability: 'ready', readiness: 'pending', selected: true, confirmed: false },
        { node_id: 'ny', availability: 'ready', readiness: 'ready', selected: false, confirmed: false },
      ],
    },
  });
  assert.equal(projection.executionEpoch, 12);
  assert.equal(projection.selectedOwner, 'ca');
  assert.equal(projection.confirmedOwner, null);
  assert.equal(projection.handoffPhase, 'pending');
  assert.equal(projection.localMonitoring, 'pending');
  assert.equal(projection.nodes.get('ca').readiness, 'pending');
  assert.equal(projection.nodes.get('ca').readiness, 'pending');
});

test('legacy payload never invents a confirmed owner during a selected but held handoff', () => {
  const projection = projectClusterDashboard({
    enabled: true,
    local_node_id: 'ca',
    active_owner: 'ca',
    nodes: [{
      node_id: 'ca', role: 'active', draining: false, network_unstable: false,
      health: { healthy: true }, execution: { held: true, stamp: { node_id: 'ca', owner: 'ca', epoch: 4 } },
    }],
  });
  assert.equal(projection.legacy, true);
  assert.equal(projection.confirmedOwner, null);
  assert.equal(projection.handoffPhase, 'pending');
  assert.equal(projection.localMonitoring, 'pending');
});

test('legacy active role without execution evidence does not confirm promotion', () => {
  const projection = projectClusterDashboard({
    enabled: true,
    local_node_id: 'ca',
    active_owner: 'ca',
    nodes: [{ node_id: 'ca', role: 'active', health: { healthy: true } }],
  });
  assert.equal(projection.confirmedOwner, null);
  assert.equal(projection.handoffPhase, 'pending');
  assert.equal(projection.localMonitoring, 'pending');
});

test('source check failure and explicit unknown remain distinct from offline', () => {
  assert.equal(sourceStateForPayload({ check_error: 'timeout', is_live: false }), 'unknown');
  assert.equal(sourceStateForPayload({ source_state: 'unknown', is_live: true }), 'unknown');
  assert.equal(sourceStateForPayload({ source_state: 'live', is_live: true, check_error: 'timeout' }), 'unknown');
  assert.equal(sourceStateForPayload({ source_state: 'offline', is_live: false }), 'offline');
  assert.equal(sourceStateForPayload({ source_state: 'scheduled', is_live: false }), 'scheduled');
  assert.equal(sourceStateForPayload({ enabled: false }, { disabled: true }), 'disabled');
  assert.equal(sourceStateLabel('unknown'), '未知');
  assert.equal(sourceStateClass('unknown'), 'status-unknown');
});
