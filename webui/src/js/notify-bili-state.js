// Pure room-panel state. Dirty policy drafts survive fresh runtime status.
export function createBiliDraft() {
  let revision = 0;
  let baseline = null;
  let draft = null;
  const clone = value => value == null ? null : structuredClone(value);
  return {
    receive(data) {
      if (!data?.policy) return;
      if (baseline === null || JSON.stringify(draft) === JSON.stringify(baseline)) {
        baseline = clone(data.policy);
        draft = clone(data.policy);
        revision = data.policy_revision;
      }
    },
    replace(data) {
      baseline = clone(data.policy);
      draft = clone(data.policy);
      revision = data.policy_revision;
    },
    edit(patch) { if (draft) Object.assign(draft, patch); },
    get value() { return clone(draft); },
    get dirty() { return baseline !== null && JSON.stringify(draft) !== JSON.stringify(baseline); },
    payload() { return { expected_revision: revision, policy: clone(draft) }; },
  };
}

export function accountLine(account = {}) {
  const id = account.identity;
  const name = id ? `${id.name || '机器人'} · UID ${id.uid}` : '未绑定专用账号';
  const state = { valid: '登录已验证', invalid: '登录失效', unknown: '待验证' }[account.health] || '待验证';
  const effective = account.effective_sender === 'bot' ? '专用账号发送'
    : account.effective_sender === 'main' ? '主账号发送通知与指令；聊天回复暂停' : '等待账号与节点就绪';
  return { name, state: account.configured ? state : '待绑定', effective };
}

export function lengthLine(capability) {
  if (!capability?.confirmed) return `长度未确认，暂按 ${capability?.units || 20} 单位处理`;
  return `每条最多 ${capability.units} 单位`;
}

export function nodeLine(owner) {
  if (typeof owner === 'string') return owner || '等待节点';
  return owner?.node_id || owner?.selected || owner?.holder || owner?.current || '等待节点';
}

export function sourceRows(documents, selected = {}) {
  return (documents || []).slice(0, 128).map(doc => ({
    id: doc.id, title: doc.title || doc.filename || '未命名文档',
    reply: selected[doc.id]?.reply || 'off', caption: Boolean(selected[doc.id]?.caption), eligible: doc.scope?.all_assistant_groups === true,
  }));
}

export function deliveryLine(send) {
  if (!send) return '尚无发送结果';
  const state = { api_accepted:'接口已接受，回显待确认', room_observed:'已观察到房间回显', rejected:'发送被拒绝', unconfirmed:'发送结果未确认', failed:'发送失败', partial:'部分发送', retired:'已因账号或节点变化取消', busy:'发送繁忙，未排队重放' }[send.state] || '发送结果待确认';
  return state;
}

export function assistantLine(assistant, policy) {
  if (!policy?.enabled) return '聊天回复已关闭';
  if (assistant?.ready) return '聊天回复已就绪';
  if (assistant?.wait_until) return '正在恢复上一节点的调用与静默状态';
  return '聊天回复等待账号、模型或节点同步';
}
