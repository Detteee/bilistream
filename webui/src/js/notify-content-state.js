import { sharedBinding, sameSharedBinding } from './notify-shared-binding.js';

export const CONTENT_KINDS = { knowledge:'知识', glossary:'术语与梗', episode:'事件记忆', member_note:'成员备注', style:'表达风格', character_association:'角色关联', character_profile:'角色资料', admin_rule:'管理员约束' };
export const CONTENT_STATUS = { observed:'有来源的观察', user_confirmed:'用户已确认', public_source:'公开来源支持', candidate:'待核对', retracted:'已撤销', disabled:'已停用' };
export const CONTENT_REASONS = { eligible:'可供参考', candidate:'待核对', disabled:'已停用', retracted:'已撤销', not_yet_valid:'尚未生效', expired:'已到期', source_unavailable:'来源或适用范围已失效' };
export const CONTENT_USES = { event_recall:'事件记忆', member_context:'成员备注', reply_knowledge:'相关回复的知识参考', knowledge_tool:'知识检索工具', learning_comparison:'后续学习的已有内容比较', reply_correction:'原会话的已确认纠正', approved_expression_sample:'批准后的原会话表达示例', expression_style:'表达风格参考', administrator_rule:'管理员约束', character_association:'角色关联' };

export function contentTitle(value, memberDisplay) {
  return value?.kind === 'member_note' ? memberDisplay || '成员备注' : value?.topic || '学习变化';
}

export function contentCharacterProfile(value) {
  if (value?.kind !== 'character_profile') return null;
  try {
    const profile = JSON.parse(value.text);
    return typeof profile?.id === 'string' && typeof profile.description === 'string' ? profile : null;
  } catch { return null; }
}

export function contentExcerpt(value) {
  return value?.kind === 'character_profile' ? contentCharacterProfile(value)?.description || '请在角色资料目录中读取。' : value?.text || '';
}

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

export function sourceScope(source) {
  const scope = source?.source_scope;
  if (scope?.kind === 'qq_group') return `QQ 群 ${scope.local_id}`;
  if (scope?.kind === 'bili_room') return `Bili 直播间 ${scope.room_id}`;
  if (scope?.kind === 'direct') return '原私聊';
  return '';
}

export function contentExpression(value) {
  if (value?.kind !== 'style' || value.predicate !== 'expression_sample') return null;
  try {
    const sample = JSON.parse(value.text);
    const valid = text => typeof text === 'string' && text.trim() && [...text].length <= 120 && !/[\u0000-\u001f\u007f-\u009f]/.test(text);
    return sample && valid(sample.cue) && valid(sample.response) && Object.keys(sample).sort().join(',') === 'cue,response' ? sample : null;
  } catch { return null; }
}

export function contentQuery(filters = {}, cursor = null) {
  const query = { kinds:filters.kind ? [filters.kind] : [], statuses:[], q:String(filters.q || '').trim(), limit:25 };
  if (query.q.length > 128 || query.q.split(/\s+/).filter(Boolean).length > 8) throw new Error('关键词最多 128 字、8 个词。');
  if (filters.status === 'usable') query.usable = true;
  else if (filters.status === 'unusable') { query.usable = false; query.statuses = Object.keys(CONTENT_STATUS); }
  else if (filters.status && filters.status !== 'all') query.statuses = [filters.status];
  else if (filters.status === 'all') query.statuses = Object.keys(CONTENT_STATUS);
  if (filters.audience) query.audience = structuredClone(filters.audience);
  if (filters.domain) query.domain = structuredClone(filters.domain);
  if (cursor) query.cursor = cursor;
  return query;
}

export function currentEntry(raw) {
  if (!raw || typeof raw.id !== 'string' || !raw.id || !Number.isSafeInteger(raw.revision) || raw.revision < 1
      || !Object.hasOwn(CONTENT_KINDS, raw.value?.kind) || typeof raw.value.text !== 'string') return null;
  return raw;
}

export function entryPublishable(entry) {
  return Boolean(currentEntry(entry) && ['knowledge','glossary'].includes(entry.value.kind)
    && entry.value.audience?.kind === 'global' && entry.qualification?.usable === true);
}

export function contentRetention(entry, halfDays = 14) {
  return entry?.value?.kind === 'episode'
    ? `事件召回按 ${halfDays} 天半衰期降低新鲜度权重；这不是自动删除期限。到期、停用或来源失效后不再采用。`
    : '此类内容没有按年龄或使用次数自动遗忘。有效期、停用、撤销及来源资格决定能否采用；清理变更记录不会删除它。';
}

export function operationKey(epoch) {
  if (!Number.isSafeInteger(epoch) || epoch < 1) throw new Error('管理格式尚未启用，请重新读取状态。');
  return { epoch, id:globalThis.crypto?.randomUUID?.() || `op_${Date.now()}_${Math.random().toString(36).slice(2)}` };
}

export function receiptMatches(receipt, key) {
  return Boolean(receipt && receipt.epoch === key?.epoch && receipt.operation_id === key?.id && receipt.result?.kind);
}

export function createContentState() {
  return {
    filters:{ q:'', kind:'', status:'' }, items:[], total:0, page:0, cursors:[null], next:null,
    selected:new Set(), detail:null, selectedId:null, drafts:new Map(), binding:null, epoch:0,
    readVersion:0, detailVersion:0, loaded:false, stale:false, loading:false, busy:false, pending:null,
    receive(data, page, binding) {
      if (!Array.isArray(data.items) || data.items.length > 50 || !Number.isSafeInteger(data.total) || data.total < 0 || !data.items.every(currentEntry)) throw new Error('当前目录响应不完整，保留原列表。');
      this.items = data.items; this.total = data.total; this.page = page; this.next = data.next_cursor || null;
      this.epoch = data.operation_epoch; this.binding = sharedBinding(binding); this.loaded = true; this.stale = false;
      this.selected.clear(); this.cursors[page + 1] = this.next; this.cursors.length = page + 2;
    },
    draft(detail) {
      const entry = detail.entry;
      const held = this.drafts.get(entry.id);
      if (held?.dirty) return held;
      const value = entry.value;
      const draft = { id:entry.id, expected_revision:entry.revision, text:value.text, context:value.context || '', status:value.status,
        valid_from:value.valid_from ?? null, expires_at:value.expires_at ?? null, binding:sharedBinding(detail),
        management_binding:structuredClone(detail.management_binding), epoch:detail.operation_epoch, dirty:false };
      this.drafts.set(entry.id, draft); return draft;
    },
    draftCurrent(draft, detail) {
      return !draft.needsBaseline && draft.expected_revision === detail?.entry?.revision && sameSharedBinding(draft.binding, detail)
        && JSON.stringify(draft.management_binding) === JSON.stringify(detail.management_binding);
    },
    writable(allowed, current) {
      return Boolean(allowed && this.epoch > 0 && !this.stale && !this.loading && !this.busy && !this.pending && sameSharedBinding(this.binding, current));
    },
  };
}
