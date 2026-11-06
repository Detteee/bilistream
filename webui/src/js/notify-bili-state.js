// Pure room-panel state. Dirty policy drafts survive fresh runtime status.
export function createBiliDraft() {
  let revision = 0;
  let baseline = null;
  let draft = null;
  let conflict = false;
  const raw = { talk: '50', task_limit: '60', judge_limit: '60' };
  const clone = value => value == null ? null : structuredClone(value);
  const number = (field, minimum, maximum) => {
    const text = raw[field].trim();
    const value = /^\d+$/.test(text) ? Number(text) : NaN;
    return Number.isSafeInteger(value) && value >= minimum && value <= maximum ? value : null;
  };
  const errors = () => {
    if (!draft) return {};
    const result = {};
    if (number('talk', 0, 100) === null) result.talk = '插话意愿请填写 0–100 的整数。';
    for (const [field, label] of [['task_limit', '回复任务上限'], ['judge_limit', '接话判断上限']]) {
      if (draft[field] != null && number(field, 1, 1200) === null) result[field] = `${label}请填写 1–1200 的整数。`;
    }
    return result;
  };
  const value = () => draft && ({
    ...clone(draft), talk: number('talk', 0, 100),
    task_limit: draft.task_limit == null ? null : number('task_limit', 1, 1200),
    judge_limit: draft.judge_limit == null ? null : number('judge_limit', 1, 1200),
  });
  const dirty = () => baseline !== null && (Object.keys(errors()).length > 0 || JSON.stringify(value()) !== JSON.stringify(baseline));
  const replace = data => {
    baseline = clone(data.policy);
    draft = clone(data.policy);
    revision = data.policy_revision;
    conflict = false;
    for (const field of Object.keys(raw)) if (draft[field] != null) raw[field] = String(draft[field]);
  };
  return {
    receive(data) {
      if (!data?.policy || conflict || dirty()) return false;
      replace(data);
      return true;
    },
    replace,
    rebase(data) {
      baseline = clone(data.policy);
      revision = data.policy_revision;
      conflict = false;
    },
    edit(patch) {
      if (!draft) return;
      Object.assign(draft, patch);
      for (const field of Object.keys(raw)) if (patch[field] != null) raw[field] = String(patch[field]);
    },
    editNumber(field, text) { if (draft && Object.hasOwn(raw, field)) raw[field] = String(text); },
    setLimit(field, enabled) { if (draft && ['task_limit', 'judge_limit'].includes(field)) draft[field] = enabled ? 1 : null; },
    markConflict() { conflict = true; },
    get conflict() { return conflict; },
    get value() { return clone(draft); },
    get inputs() { return { ...raw }; },
    get errors() { return errors(); },
    get dirty() { return dirty(); },
    payload() {
      const error = Object.values(errors())[0];
      if (error) throw new Error(error);
      if (conflict) throw new Error('请先读取最新版本并确认保留草稿，再保存。');
      return { expected_revision: revision, policy: value() };
    },
  };
}

export function biliManagementView(status, config = {}) {
  const account = status?.account || {};
  const owner = typeof status?.mechanical_node === 'string' ? status.mechanical_node : '';
  const local = config.cluster?.node_id || '';
  const writable = account.writer_local === true && account.sync_ready === true;
  const bind = writable && account.takeover_ready === true;
  let kind = 'pending';
  let text = '正在读取账号与直播间设置的管理状态。';
  if (status && typeof account.writer_local === 'boolean' && typeof account.sync_ready === 'boolean') {
    if (!owner && !account.writer_local) {
      kind = 'no_active'; text = '当前没有可管理账号与直播间设置的转播节点，请等待节点就绪后刷新。';
    } else if (!account.writer_local && owner && local && owner !== local) {
      kind = 'remote'; text = `账号与直播间设置由 ${owner} 管理；本节点可查阅和预览。`;
    } else if (account.writer_local !== true) {
      kind = 'held'; text = '本节点暂不能修改账号与直播间设置，请等待节点恢复后刷新。';
    } else if (account.sync_ready !== true) {
      kind = 'sync'; text = '账号与直播间设置正在同步，完成后可在本节点修改。';
    } else {
      kind = 'local'; text = '本节点可管理账号与直播间设置。';
    }
    if (account.takeover_ready === false) text += '候选节点能力尚未就绪，暂不能绑定账号、启用学习、聊天或观看画面。';
  }
  return { kind, text, owner, writable, bind, memoryWritable: status?.assistant?.holder_ready === true };
}

export function policySummary(policy = {}) {
  const limit = value => value == null ? '不限' : `${value} 次/小时`;
  return `${modeLabel(policyMode(policy))}，记忆${policy.memory_link ? `关联群 ${policy.memory_link.group_local_id}` : '本房间独立'}；画面观看${policy.live_view ? '开启' : '关闭'}，插话意愿 ${policy.talk}；回复任务${limit(policy.task_limit)}，接话判断${limit(policy.judge_limit)}；记住直播间里的事${policy.episodic ? '开启' : '关闭'}，观众备注${policy.members ? '开启' : '关闭'}；知识来源 ${Object.keys(policy.knowledge_docs || {}).length} 个。`;
}

export function policyMode(policy) { return policy?.mode || (policy?.enabled ? 'participate' : 'off'); }
export function modeLabel(mode) { return { off:'关闭', learn:'只学习', participate:'参与并学习' }[mode] || '关闭'; }
export function policyAccountError(policy, account = {}) {
  return policyMode(policy) === 'participate' && account.effective_sender === 'main' && account.ai_account_ready !== true
    ? 'AI 发言需专用账号。当前主账号可选择“只学习”。' : '';
}
export function memoryDomainLabel(link, candidates = []) {
  if (!link) return '本直播间（独立）';
  const group = candidates.find(row => row.group_local_id === link.group_local_id && row.group_binding === link.group_binding);
  return `${group?.name || `群 ${link.group_local_id}`} · 群 ${link.group_local_id}（共享）`;
}

export function memoryLinkLine(status, desired) {
  const candidates = status?.memory_link?.candidates || [];
  const current = memoryDomainLabel(status?.policy?.memory_link, candidates);
  const next = memoryDomainLabel(desired, candidates);
  const problem = {group_left:'目标群已退出',group_missing:'目标群不可用',group_binding_changed:'目标群身份已变化，请重新选择',
    memory_link_room_changed:'直播间已更换，请重新选择记忆来源',profile_pending:'目标记忆等待同步',profile_missing:'目标记忆等待同步',
    group_memory_disabled:'目标群未启用助手',assistant_disabled:'共用助手已关闭'}[status?.memory_link?.reason];
  return `${current}${current === next ? '' : ` → ${next}`}。切换保留旧资料，不搬迁历史。${problem ? ` ${problem}。` : ''}`;
}

export function biliMemoryRows(memory, query='') {
  const rows=[...(memory?.episodes || []).map(row=>({text:row.text,kind:'episode'})),
    ...(memory?.members || []).map(row=>({kind:'member',member:row,text:`${row.display_name || row.label || `成员 ${String(row.key || '').slice(0,6)}`}${row.origin?.kind==='bili_room'?` · Bili 直播间 ${row.origin.room_id}`:row.origin?.kind==='qq_group'?` · QQ 群 ${row.origin.local_id}`:''}：${row.facts || '暂无备注'}`})),
    ...(memory?.learned || []).filter(row=>!['retracted','disabled'].includes(row.value?.status)).map(row=>{
      const value=row.value;const origin=value.audience?.origin;
      const source=origin?.kind==='bili_room' ? `Bili 直播间 ${origin.room_id}` : origin?.kind==='qq_group' ? `QQ 群 ${origin.local_id}` : '';
      const member=(memory.members || []).find(member=>member.key===value.audience?.key);
      return {kind:value.kind==='member_note'?'member_note':'episode',text:`${value.kind==='member_note' ? `${member?.display_name || member?.label || '成员备注'}${source ? ` · ${source}` : ''}：` : ''}${value.text}${value.status==='candidate'?'（待核对）':''}`};
    })];
  const term=query.trim().toLowerCase();
  return rows.filter(row=>!term||`${row.text} ${JSON.stringify(row.member?.names || {})}`.toLowerCase().includes(term));
}

export function accountLine(account = {}) {
  const id = account.identity;
  const name = id ? `${id.name || '机器人'} · UID ${id.uid}` : '未绑定专用账号';
  const state = { valid: '登录已验证', invalid: '登录失效', unknown: '待验证' }[account.health] || '待验证';
  const effective = account.effective_sender === 'bot' ? '专用账号发送'
    : account.effective_sender === 'main' ? `主账号发送通知与指令；${account.learning_account_ready === true ? '只学习账号已就绪' : '可选择只学习'}，AI 发言需专用账号` : '等待账号与节点就绪';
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

export function assistantLine(assistant, policy, account = {}) {
  if (policyMode(policy) === 'learn') {
    if (account.learning_account_ready === false) return '只学习：等待登录账号就绪，聊天保持静默';
    return assistant?.learning_ready ? '只学习：正在接收和整理，聊天保持静默' : '只学习：等待接收或记忆同步，聊天保持静默';
  }
  if (policyMode(policy) === 'off') return '聊天回复已关闭';
  if (assistant?.ready) return '聊天回复已就绪';
  if (assistant?.wait_until) return '正在恢复上一节点的调用与静默状态';
  return '聊天回复等待账号、模型或节点同步';
}

export function liveViewLine(view, policy) {
  if (!policy?.live_view) return '直播画面观看已关闭';
  if (view?.ready && Number.isFinite(view.last_sample_age_secs)) {
    return `近期画面可用 · 最近采集 ${Math.max(0, Math.floor(view.last_sample_age_secs))} 秒前`;
  }
  const reasons = {
    disabled: '直播画面观看已关闭', assistant_disabled: '启用聊天回复后开始保留近期画面',
    holder_unavailable: '等待聊天助手节点就绪', remote_holder: '请到当前聊天节点查看采集状态',
    vision_unconfigured: '需要支持看图的回复模型或 Image View',
    source_unavailable: '等待转播源就绪', cache_unavailable: '当前没有可用转播缓存画面',
    capture_timeout: '采集暂未完成，稍后再试', busy: '图像处理繁忙，稍后采集',
    warming: '正在等待新的完整画面', unchanged: '等待转播缓存更新',
  };
  return reasons[view?.reason] || '直播画面暂不可用';
}
