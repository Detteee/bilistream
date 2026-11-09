import { contentAudience, contentTitle, CONTENT_KINDS, CONTENT_STATUS, CONTENT_REASONS } from './notify-content-state.js';
import { formatUtc8 } from './notify-state.js';

export const LEARNING_AUTHORS = { learning:'AI 整理', operator:'人工编辑', administrator:'管理员纠正' };

export function learningTitle(value, memberDisplay) {
  return contentTitle(value,memberDisplay);
}

export function historyChange(item) {
  const change = item.change;
  return { ...change, ...change.after.value, revision:change.after.revision,
    member_display:item.member_display ?? null, group_key:item.group_key ?? null, group_kind:item.group_kind ?? null,
    current_target:item.current_target ?? null, source_labels:item.source_labels ?? [], stage:item.stage ?? null };
}

export function learningGroups(changes) {
  const groups = [];
  const proven = new Map();
  for (const change of changes) {
    const key = typeof change.group_key === 'string' && change.group_key
      && ['target','projection'].includes(change.group_kind) ? `${change.group_kind}:${change.group_key}` : null;
    let group = key ? proven.get(key) : null;
    if (!group) {
      group = { key:key || `change:${change.id}`, kind:key ? change.group_kind : null, changes:[] };
      groups.push(group);
      if (key) proven.set(key, group);
    }
    group.changes.push(change);
  }
  return groups;
}

export function learningSourceLabel(change) {
  if (Array.isArray(change.source_labels) && change.source_labels.length) return change.source_labels.join('、');
  const origin = change.audience?.origin;
  if (origin?.kind === 'bili_room') return `B站弹幕 · 直播间 ${origin.room_id}`;
  if (origin?.kind === 'qq_group') return `QQ 群 ${origin.local_id}`;
  return '';
}

export function learningStateLine(change) {
  const historical = CONTENT_STATUS[change.status] || change.status || '未知';
  const beforeStatus = change.before?.value?.status || change.before_status;
  const transition = beforeStatus && beforeStatus !== change.status
    ? `当次：${CONTENT_STATUS[beforeStatus] || beforeStatus} → ${historical}` : null;
  const current = change.current_target;
  if (!current) return `${transition || `当时：${historical}`} · 当前状态未读取`;
  if (!current.exists) return `${transition || `当时：${historical}`} · 当前对象已不存在`;
  const status = CONTENT_STATUS[current.status] || current.status || '未知';
  const reason = CONTENT_REASONS[current.reason];
  const changed = current.status !== change.status || current.revision !== change.revision;
  const eligibility = current.usable ? '' : reason && reason !== status ? ` · ${reason}` : '';
  return `${transition ? `${transition}${changed ? ` · 当前：${status}` : ''}` : changed ? `当时：${historical} → 当前：${status}` : `当前：${status}`}${eligibility}`;
}

export function learningRowView(change) {
  let preview = String(change.text || '').trim();
  if (change.kind === 'style' && change.predicate === 'expression_sample') {
    try {
      const sample = JSON.parse(preview);
      if (typeof sample.cue === 'string' && typeof sample.response === 'string') preview = `${sample.cue} → ${sample.response}`;
    } catch {}
  }
  const stage = {local:'本地整理',public_review:'公开复核',operator:'人工修改'}[change.stage];
  const origin = learningSourceLabel(change);
  return {
    title:learningTitle(change,change.member_display),
    preview:preview || '此项没有文本内容',
    scope:contentAudience(change.audience),
    meta:[change.kind === 'style' && change.predicate === 'expression_sample' ? '表达样本' : CONTENT_KINDS[change.kind] || change.kind,
      stage || LEARNING_AUTHORS[change.author] || change.author,origin].filter(Boolean).join(' · '),
    state:learningStateLine(change),
    time:`${formatUtc8(change.at)} · ${change.reviewed_at ? '已看' : '未看'}${change.reverts ? change.revert_fields?.length ? ' · 部分撤销' : ' · 撤销修订' : ''}`,
  };
}
