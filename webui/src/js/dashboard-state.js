// Shared read generation for dashboard projections. Mutations, visibility
// changes and authoritative event wakeups invalidate all in-flight reads.
// Individual controllers still keep their own request guards for coalescing.

let readGeneration = 0;

export const CLUSTER_DASHBOARD_SCHEMA_VERSION = 1;
const HANDOFF_PHASES = new Set(['disabled', 'stable', 'pending', 'recovering', 'recovery_required']);
const LOCAL_MONITORING_STATES = new Set([
  'disabled', 'allowed', 'standby', 'uploader_only', 'draining', 'network_unstable',
  'pending', 'unknown', 'no_quorum', 'owner_disagreement', 'uncommitted', 'blocked',
]);
const NODE_AVAILABILITIES = new Set(['ready', 'unknown', 'offline', 'draining', 'network_unstable', 'unhealthy']);
const NODE_READINESS_STATES = new Set(['ready', 'unknown', 'pending', 'blocked']);

function normalizedState(value, allowed, fallback) {
  return typeof value === 'string' && allowed.has(value) ? value : fallback;
}

function legacyNodeReadiness(node) {
  if (!node) return 'unknown';
  if (node.execution_role === 'uploader_only' || node.draining || node.role === 'draining'
    || node.network_unstable || node.role === 'unhealthy') return 'blocked';
  if (node.health?.stale || node.health?.healthy === false || node.waiting_for_heartbeat) return 'unknown';
  return 'ready';
}

function legacyAvailability(node) {
  if (!node) return 'unknown';
  if (node.draining || node.role === 'draining') return 'draining';
  if (node.network_unstable) return 'network_unstable';
  if (node.health?.stale || node.waiting_for_heartbeat || !node.last_seen) return 'unknown';
  if (node.role === 'unhealthy' || node.health?.healthy === false || node.healthy === false) return 'unhealthy';
  return 'ready';
}

function legacyConfirmedOwner(cluster, node) {
  if (!cluster?.active_owner || cluster.active_owner !== node?.node_id) return false;
  const execution = node?.execution;
  if (!execution) return false;
  const stamp = execution.stamp;
  return execution.held === false
    && stamp?.node_id === node.node_id
    && stamp?.owner === node.node_id
    && execution.receipt?.active === true
    && execution.receipt?.completed === true
    && execution.receipt?.completed_epoch === stamp.epoch;
}

// Convert the versioned backend projection while retaining a deliberately
// conservative compatibility view for older nodes. Missing dashboard data
// never claims a confirmed owner or a completed handoff.
export function projectClusterDashboard(cluster) {
  if (!cluster) {
    return {
      available: false,
      schemaVersion: CLUSTER_DASHBOARD_SCHEMA_VERSION,
      executionEpoch: null,
      selectedOwner: null,
      confirmedOwner: null,
      handoffPhase: 'pending',
      localMonitoring: 'pending',
      nodes: new Map(),
      legacy: false,
    };
  }

  const raw = cluster.dashboard;
  const versioned = raw?.schema_version === CLUSTER_DASHBOARD_SCHEMA_VERSION
    && Array.isArray(raw.nodes);
  const selectedOwner = versioned
    ? (raw.selected_owner || null)
    : (cluster.active_owner || null);
  const localNode = (cluster.nodes || []).find(node => node.is_local)
    || (cluster.nodes || []).find(node => node.node_id === cluster.local_node_id);
  const confirmedOwner = versioned
    ? (raw.confirmed_owner || null)
    : ((cluster.nodes || []).find(node => legacyConfirmedOwner(cluster, node))?.node_id || null);
  const handoffPhase = versioned
    ? normalizedState(raw.handoff_phase, HANDOFF_PHASES, 'pending')
    : cluster.enabled === false ? 'disabled' : selectedOwner && confirmedOwner === selectedOwner ? 'stable' : 'pending';
  const localMonitoring = versioned
    ? normalizedState(raw.local_monitoring, LOCAL_MONITORING_STATES, 'uncommitted')
    : cluster.enabled === false ? 'standby'
      : localNode?.execution_role === 'uploader_only' ? 'uploader_only'
        : localNode?.draining ? 'draining'
          : localNode?.network_unstable ? 'network_unstable'
            : confirmedOwner === cluster.local_node_id ? 'allowed'
              : selectedOwner === cluster.local_node_id ? 'pending' : 'standby';
  const projectionNodes = new Map();
  for (const node of cluster.nodes || []) {
    const projected = versioned ? raw.nodes.find(item => item?.node_id === node.node_id) : null;
    const availability = projected || !versioned ? legacyAvailability(node) : 'unknown';
    let readiness = projected || !versioned ? legacyNodeReadiness(node) : 'unknown';
    if (!versioned && node.node_id === selectedOwner && !legacyConfirmedOwner(cluster, node)
      && readiness === 'ready') {
      readiness = 'pending';
    }
    projectionNodes.set(node.node_id, {
      nodeId: node.node_id,
      availability: normalizedState(projected?.availability, NODE_AVAILABILITIES, availability),
      readiness: normalizedState(projected?.readiness, NODE_READINESS_STATES, readiness),
      selected: versioned ? projected?.selected === true : node.node_id === selectedOwner,
      confirmed: versioned ? projected?.confirmed === true : node.node_id === confirmedOwner,
    });
  }
  return {
    available: true,
    schemaVersion: versioned ? raw.schema_version : null,
    executionEpoch: versioned && Number.isFinite(raw.execution_epoch) ? raw.execution_epoch : null,
    selectedOwner,
    confirmedOwner,
    handoffPhase,
    localMonitoring,
    localNodeId: cluster.local_node_id || null,
    nodes: projectionNodes,
    legacy: !versioned,
  };
}

export function clusterReadinessLabel(projection, nodeId) {
  const node = projection?.nodes?.get(nodeId);
  if (!node) return '';
  if (projection.handoffPhase === 'recovery_required' && node.selected) return '重启待恢复';
  if (!node.selected) return '';
  if (node.readiness === 'pending') return '交接待确认';
  if (node.readiness === 'unknown') return '活跃状态待确认';
  return '';
}

export function clusterStateDisplay(cluster, projection) {
  if (!cluster) return { state: 'unknown', label: '状态未知' };
  if (!cluster.enabled) return { state: 'disabled', label: '未启用' };
  if (projection?.handoffPhase === 'recovery_required') {
    return { state: 'unknown', label: '重启待恢复' };
  }
  if (projection?.handoffPhase === 'recovering') {
    return { state: 'unknown', label: '推流恢复中' };
  }
  if (projection?.selectedOwner && projection.confirmedOwner === projection.selectedOwner) {
    const owner = (cluster.nodes || []).find(node => node.node_id === projection.confirmedOwner);
    return { state: 'live', label: owner?.name || projection.confirmedOwner };
  }
  if (projection?.selectedOwner) return { state: 'unknown', label: '交接待确认' };
  return { state: 'offline', label: '暂无活跃节点' };
}

export function dashboardReadGeneration() {
  return readGeneration;
}

export function dashboardReadIsCurrent(generation) {
  return generation === readGeneration;
}

export function invalidateDashboardReads() {
  readGeneration += 1;
  return readGeneration;
}

