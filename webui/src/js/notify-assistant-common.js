export function contentAudience(audience) {
  if (audience?.kind === 'global') return '相关公共话题';
  if (audience?.kind === 'conversation') {
    if (audience.origin?.kind === 'qq_group') return `仅 QQ 群 ${audience.origin.local_id} 的互动`;
    if (audience.origin?.kind === 'bili_room') return `仅 Bili 直播间 ${audience.origin.room_id} 的互动`;
    return '原私聊互动';
  }
  const domain = audience?.domain;
  if (domain?.kind === 'qq_group') return `${audience.kind === 'member' ? '具体成员 · ' : ''}群 ${domain.local_id} 社区`;
  if (domain?.kind === 'bili_room') return `${audience.kind === 'member' ? '具体成员 · ' : ''}直播间 ${domain.room_id}`;
  return '限定会话';
}

export function operationKey(epoch) {
  if (!Number.isSafeInteger(epoch) || epoch < 1) throw new Error('管理格式尚未启用，请重新读取状态。');
  return { epoch, id:globalThis.crypto?.randomUUID?.() || `op_${Date.now()}_${Math.random().toString(36).slice(2)}` };
}

export function receiptMatches(receipt, key) {
  return Boolean(receipt && receipt.epoch === key?.epoch && receipt.operation_id === key?.id && receipt.result?.kind);
}
