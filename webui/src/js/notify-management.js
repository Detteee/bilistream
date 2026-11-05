export function nodeManagementUrl(config, nodeId) {
  const cluster = config?.cluster;
  const name = typeof nodeId === 'string' ? nodeId.trim() : '';
  if (!cluster || !name) return '';
  const raw = name === cluster.node_id ? cluster.public_api_url
    : (Array.isArray(cluster.peers) ? cluster.peers : []).find(peer => peer?.node_id === name)?.api_url;
  if (typeof raw !== 'string' || raw.length > 2048 || /[\u0000-\u0020\u007f\\]/.test(raw)) return '';
  try {
    const url = new URL(raw);
    if (!['http:', 'https:'].includes(url.protocol) || !url.hostname || url.username || url.password
      || url.search || url.hash || raw.includes('?') || raw.includes('#')) return '';
    return url.href;
  } catch {
    return '';
  }
}

export function settingsWriterView(status, config) {
  const unknown = { writable: false, state: 'unknown', nodeId: '', url: '', text: '正在确认设置保存节点…' };
  if (!status || !Object.hasOwn(status, 'openid_writer')) return unknown;
  const writer = status.openid_writer;
  const nodeId = typeof writer?.node_id === 'string' ? writer.node_id.trim() : '';
  if (!nodeId || status.worker_running === false || status.worker === 'stopped') {
    return { ...unknown, state: 'waiting', text: '等待可写节点；仍可查看设置与文档，已有草稿会保留。' };
  }
  if (writer.is_local === true) {
    if (Number.isSafeInteger(status.bot_profile?.pending_revision) && status.bot_profile.pending_revision > 0) {
      return { writable: false, state: 'pending', nodeId, url: '', text: '正在接收共用设置；仍可查看，已有草稿会保留。' };
    }
    return { writable: true, state: 'local', nodeId, url: '', text: `共用设置在本节点 ${nodeId} 保存，更新后自动同步。` };
  }
  return { writable: false, state: 'remote', nodeId, url: nodeManagementUrl(config, nodeId),
    text: `共用设置由 ${nodeId} 管理；本页可查看，已有草稿会保留。` };
}
