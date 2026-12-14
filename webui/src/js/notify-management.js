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

export function settingsWriterView(status, config, shared) {
  const unknown = { writable: false, state: 'unknown', nodeId: '', url: '', text: '正在确认设置保存节点…' };
  if (shared !== undefined) {
    if (!shared?.binding || shared.version !== 1) {
      return { ...unknown, text: '共用设置尚未读取完成；已有草稿保留，请重新读取后保存。' };
    }
    const writer = status?.openid_writer;
    if (status?.worker_running === false || status?.worker === 'stopped') {
      return { ...unknown, state: 'waiting', text: '等待可写节点；已有草稿保留，请稍后重新读取。' };
    }
    if (writer?.is_local === true && status?.bot_profile?.pending_revision > 0) {
      return { ...unknown, state: 'pending', nodeId: shared.writer, text: '正在接收共用设置；已有草稿保留，请稍后重新读取。' };
    }
    if (status && Object.hasOwn(status, 'openid_writer') && writer?.node_id !== shared.writer) {
      return { ...unknown, state: 'changed', nodeId: shared.writer,
        text: `保存节点已变化${writer?.node_id ? `为 ${writer.node_id}` : ''}，已有草稿保留；请重新读取并核对后保存。` };
    }
    if (shared.writable !== true) {
      return { ...unknown, state: 'readonly', nodeId: shared.writer,
        text: `当前只读，保存节点为 ${shared.writer}。已有草稿保留，请重新读取后再试。` };
    }
    return { writable: true, state: writer?.is_local ? 'local' : 'remote', nodeId: shared.writer, url: '',
      text: `可在本页编辑；由 ${shared.writer} 保存后自动同步到其他节点。` };
  }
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
