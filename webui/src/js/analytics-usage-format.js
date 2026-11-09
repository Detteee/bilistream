import { formatCount, formatPercent, formatAbsolute } from './analytics-format.js';
import { localHistoryScope, recorderNotes } from './analytics-history.js';

export const PURPOSES = [
  ['chat', '聊天'], ['danmaku', '弹幕回复'], ['vision', '识图'], ['memory', '记忆整理'],
  ['image_plan', '生图规划'], ['image_generation', '图片生成'],
  ['learning', '持续学习'], ['judge', '接话判定'], ['caption', '开播附句'], ['probe', '调试测试'], ['other', '其他用途'],
];
export const SCENES = [
  ['qq_group', 'QQ 群聊'], ['qq_direct', 'QQ 私聊'], ['bili_room', 'B 站弹幕'],
  ['cross_channel', '跨渠道'], ['background', '后台任务'], ['admin', '管理测试'],
];
const SOURCE_NAMES = {
  persona_rules: '人格与规则', current_input: '当前输入', history: '聊天历史', memory: '事件记忆',
  member_facts: '成员备注', knowledge: '知识资料', meme: '梗词含义', aliases: '称呼与别名',
  tool_definitions: '工具定义', tool_results: '工具结果', visual_description: '图像描述', other: '未分类文本',
};
const OMISSION_NAMES = {
  transcript_lines: '历史行数限制', transcript_characters: '历史字符限制', private_history: '私聊历史限制',
  alias_limit: '别名字符限制', knowledge_skipped: '知识未选入', knowledge_excerpt: '知识摘录',
  memory_limit: '事件记忆限制', member_facts_limit: '成员备注限制', meme_limit: '梗词限制',
  rich_text: '富文本裁剪', rich_structure: '富文本结构简化', images_removed: '移除图片后重试',
  source_unavailable: '来源不可用', other: '其他省略',
};
const OUTCOMES = {
  success: '成功', http_error: 'HTTP 错误', timeout: '超时', transport_error: '连接失败',
  invalid_response: '响应无效', cancelled: '已取消', retired: '已终止', interrupted: '进程中断',
};
export const tokenNumber = value => typeof value === 'number' && Number.isFinite(value) && value >= 0;
export const exactTokens = value => tokenNumber(value) ? formatCount(value) : '未知';
export function compactTokens(value) {
  if (!tokenNumber(value)) return '—';
  if (value >= 1e6) return `${(value / 1e6).toLocaleString('en-US', { maximumFractionDigits: 2 })}M`;
  if (value >= 1e3) return `${(value / 1e3).toLocaleString('en-US', { maximumFractionDigits: 1 })}K`;
  return formatCount(value);
}
export function purposeOf(request) {
  const attribution = request?.started?.attribution || {};
  return attribution.purpose === 'reply' ? attribution.scene === 'bili_room' ? 'danmaku' : 'chat' : attribution.purpose || 'other';
}
export const purposeName = key => PURPOSES.find(([value]) => value === key)?.[1] || '其他用途';
export const sceneName = key => SCENES.find(([value]) => value === key)?.[1] || '未记录场景';
export const protocolName = key => ({ chat_completions: 'Chat Completions', responses: 'Responses',
  anthropic_messages: 'Anthropic Messages', typesafe: 'TypeSafe', images: 'Images API' }[key] || '未记录协议');
export const outcomeName = request => request?.outcome ? OUTCOMES[request.outcome] || '未知状态' : '进行中';
export function usageStateName(usage) {
  return { complete: '完整回执', partial: '部分回执', invalid: '回执字段异常', unsupported: '协议未支持计量', missing: '未返回用量' }[usage?.state] || '未返回用量';
}
export const modelPair = model => JSON.stringify([model?.provider_id || '', model?.model_id || '']);
export function parseModelPair(value) {
  try {
    const pair = JSON.parse(value);
    if (Array.isArray(pair) && pair.length === 2 && pair.every(item => typeof item === 'string')) return { provider_id: pair[0], model_id: pair[1] };
  } catch {}
  return {};
}
export function totalValue(totals) {
  return totals?.known_total_attempts > 0 ? totals.total_tokens : null;
}
export function activityCounts(summary) {
  const supported = summary?.activity_count_basis === 'per_node';
  return {
    operations: supported && tokenNumber(summary.operation_count) ? summary.operation_count : null,
    batches: supported && tokenNumber(summary.batch_count) ? summary.batch_count : null,
    basis: supported ? '按节点分别去重' : '去重口径未返回',
  };
}
export function summaryMetrics(totals = {}) {
  const count = totals.attempts;
  const known = totals.known_total_attempts;
  return [
    { key: 'total', label: '已知 Token', value: compactTokens(totalValue(totals)), detail: tokenNumber(count) ? `${formatCount(known)} / ${formatCount(count)} 次有总量回执` : '尚未加载', title: exactTokens(totalValue(totals)) },
    { key: 'input', label: '输入 Token', value: compactTokens(totals.input_known_attempts > 0 ? totals.input_tokens : null), detail: tokenNumber(count) ? `${formatCount(totals.input_known_attempts)} / ${formatCount(count)} 次已知输入` : '尚未加载', title: exactTokens(totals.input_known_attempts > 0 ? totals.input_tokens : null) },
    { key: 'output', label: '输出 Token', value: compactTokens(totals.output_known_attempts > 0 ? totals.output_tokens : null), detail: tokenNumber(count) ? `${formatCount(totals.output_known_attempts)} / ${formatCount(count)} 次已知输出` : '尚未加载', title: exactTokens(totals.output_known_attempts > 0 ? totals.output_tokens : null) },
    { key: 'attempts', label: '模型请求', value: compactTokens(count), detail: tokenNumber(count) ? `${formatCount(totals.failed_attempts)} 次未成功 · ${formatCount(totals.pending_attempts)} 次进行中` : '尚未加载', title: formatCount(count) },
  ];
}
export function trendRows(summary) {
  return (summary?.buckets || []).map(bucket => ({
    at: bucket.at, input: bucket.totals.allocated_input_tokens, output: bucket.totals.allocated_output_tokens,
    unallocated: bucket.totals.unallocated_tokens, total: bucket.totals.total_tokens,
    unknown: bucket.totals.unknown_total_attempts, attempts: bucket.totals.attempts, known: bucket.totals.known_total_attempts,
  }));
}
export function purposeRows(summary) {
  const groups = new Map((summary?.purposes || []).map(group => [group.key, group.totals]));
  return PURPOSES.map(([key, label]) => {
    const totals = groups.get(key) || null;
    const instrumented = Array.isArray(summary?.instrumented_purposes) ? summary.instrumented_purposes.includes(['chat', 'danmaku'].includes(key) ? 'reply' : key) : null;
    return { key, label, totals, emptyLabel: instrumented === null ? '未记录' : instrumented ? '无调用' : '待接入' };
  });
}
export function modelSettingsTarget(request) {
  const model = request?.started?.model;
  if (!model?.provider_id || !model.model_id) return null;
  if (model.provider_id === '__judge__') return { event: 'bilistream:open-judge-settings', label: '查看接话判定设置', detail: { returnTo: 'analytics' } };
  const purpose = purposeOf(request);
  if (purpose === 'image_plan' || purpose === 'image_generation') return {
    event: 'bilistream:open-model-editor', label: purpose === 'image_plan' ? '查看生图规划线路' : '查看图片生成设置',
    detail: { role: purpose === 'image_plan' ? 'planner' : 'image_generation', returnTo: 'analytics' },
  };
  return { event: 'bilistream:open-model-editor', label: '编辑该模型', detail: { providerId: model.provider_id, modelId: model.model_id, returnTo: 'analytics' } };
}
export function coverageNotes(data, status, scope = '') {
  const notes = recorderNotes(status);
  const coverage = data?.coverage;
  const missing = data?.missing_nodes || [];
  const local = localHistoryScope(status, scope);
  if (local && status?.enabled === false) notes.push('当前选择本节点的已有记录。');
  if (missing.length) notes.push(`部分节点未返回：${missing.map(item => item.node_id || item.node || '未知节点').join('、')}。`);
  if (coverage?.partial || data?.partial || data?.per_node?.some(source => source.coverage?.partial)) notes.push('记录覆盖不完整；已知总量不代表全部消耗。');
  const losses = data?.per_node?.length ? data.per_node.reduce((sum, source) => sum + (source.coverage?.loss_count || 0), 0) : coverage?.loss_count || 0;
  if (losses) notes.push(`${formatCount(losses)} 条历史事件未保存，计量覆盖可能不完整。`);
  if (coverage?.recording_since) notes.push(`开始记录 ${formatAbsolute(coverage.recording_since)}`);
  if (coverage?.retained_from) notes.push(`现存记录始于 ${formatAbsolute(coverage.retained_from)}`);
  if (coverage?.pruned_before) notes.push(`已清理 ${formatAbsolute(coverage.pruned_before)} 前的历史。`);
  if (coverage?.interrupted_at) notes.push(`记录曾于 ${formatAbsolute(coverage.interrupted_at)} 中断。`);
  if (data?.groups_truncated) notes.push('分组超过显示上限，汇总仍包含全部请求。');
  if (data?.totals?.overflow) notes.push('用量超过计数上限，当前合计不完整。');
  return notes;
}
export function contextHealth(request) {
  const model = request?.started?.model || {};
  const context = request?.started?.context || {};
  const input = request?.usage?.input_tokens;
  const window = model.context_window_tokens;
  const cap = context.requested_output_tokens;
  let reason = '';
  if (!request) reason = '选择一次请求查看快照';
  else if (model.protocol === 'images') reason = '图片生成不使用文字上下文窗口';
  else if (['typesafe', 'unknown'].includes(model.protocol)) reason = '此协议没有可用的容量合同';
  else if (request.reported_model && request.reported_model !== model.model_id) reason = '回执模型与配置模型不同，容量基准不确定';
  else if (request.usage?.state === 'invalid') reason = '回执字段异常，无法可靠计算占用';
  else if (!tokenNumber(window) || window === 0) reason = '请求当时未配置上下文窗口';
  else if (!tokenNumber(input)) reason = request.outcome ? '未返回输入 Token' : '请求进行中，等待输入用量';
  const ratio = reason ? null : input / window;
  return {
    input, window, cap, ratio, reason,
    margin: ratio !== null && tokenNumber(cap) ? window - input - cap : null,
    tone: ratio === null ? 'unknown' : ratio >= 0.9 ? 'danger' : ratio >= 0.75 ? 'warn' : 'ok',
    label: ratio === null ? '无法评估' : ratio >= 0.9 ? '接近上限' : ratio >= 0.75 ? '占用偏高' : '容量充足',
  };
}
export function operationRows(requests) {
  let previous = null;
  return [...(requests || [])].sort((first, second) => first.started.started_at - second.started.started_at || first.started.sequence - second.started.sequence || first.attempt_id.localeCompare(second.attempt_id)).map(request => {
    const health = contextHealth(request);
    const model = request.started.model;
    const attribution = request.started.attribution;
    const basis = JSON.stringify([request.node, attribution.operation_id, model.provider_id, model.model_id, model.protocol, model.context_window_tokens, attribution.stage]);
    const compatible = previous?.basis === basis && health.ratio !== null && previous.health.ratio !== null;
    const row = { request, health, compatible, delta: compatible ? health.input - previous.health.input : null, basis };
    previous = row;
    return row;
  });
}
export function operationSummary(requests) {
  const rows = operationRows(requests);
  const inputs = rows.filter(row => tokenNumber(row.health.input));
  const ratios = rows.map(row => row.health.ratio).filter(value => value !== null);
  return {
    input: inputs.length ? inputs.reduce((sum, row) => sum + row.health.input, 0) : null,
    inputKnown: inputs.length, attempts: rows.length,
    peak: ratios.length ? Math.max(...ratios) : null, peakKnown: ratios.length,
  };
}
export function contextSources(context) {
  return (context?.sources || []).map(source => ({ ...source, label: SOURCE_NAMES[source.kind] || SOURCE_NAMES.other }));
}
export function omissionRows(context) {
  return (context?.omissions || []).map(item => ({
    label: OMISSION_NAMES[item.kind] || OMISSION_NAMES.other,
    detail: [tokenNumber(item.items) ? `${formatCount(item.items)} 项` : '', tokenNumber(item.chars) ? `${formatCount(item.chars)} 字符` : ''].filter(Boolean).join(' · ') || '数量未记录',
  }));
}
export function cacheInfo(usage = {}) {
  const ratio = tokenNumber(usage.cache_read_tokens) && usage.input_tokens > 0 ? usage.cache_read_tokens / usage.input_tokens : null;
  return { ratio, text: ratio === null ? tokenNumber(usage.cache_read_tokens) ? `${formatCount(usage.cache_read_tokens)} Token` : '未返回缓存用量' : `${formatPercent(ratio)} · ${formatCount(usage.cache_read_tokens)} Token` };
}
export function cursorValue(cursor) {
  return Array.isArray(cursor) ? `${cursor[0]}~${cursor[1]}` : typeof cursor === 'string' ? cursor : '';
}
export function contextQuery(query, request) {
  return { from: query.from, to: query.to, tz_offset_min: query.tz_offset_min, scope: request.node, id: request.attempt_id };
}
export function queryMatches(data, query) {
  if (data?.version !== 1 || !data.query) return false;
  const filters = ['purpose', 'display_group', 'scene', 'provider_id', 'model_id', 'scope_ref', 'memory_domain_ref', 'operation_id', 'batch_id', 'id'];
  if (!filters.every(key => (data.query[key] || '') === (query[key] || ''))) return false;
  return Object.entries(query).every(([key, value]) => {
    if (key === 'scope' || value === '' || value == null) return true;
    return key === 'cursor' ? cursorValue(data.query[key]) === value : data.query[key] === value;
  });
}
