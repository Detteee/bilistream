import { contentAudience } from './notify-assistant-common.js';
import { formatUtc8 } from './notify-state.js';
export { contentAudience as learnedAudience } from './notify-assistant-common.js';

export const LEARNED_KINDS = {fact:'事实',term:'术语',expression:'表达示例'};
export const LEARNED_STATES = {pending:'待确认',enabled:'使用中',disabled:'已停用'};
export const LEARNED_FIELDS = {
  fact:[['subject','主题','input'],['statement','内容','textarea'],['qualifiers','限定条件（一行一项）','lines'],['retrieval_phrases','常见问法（一行一项）','lines']],
  term:[['term','术语','input'],['aliases','同义称呼（一行一项）','lines'],['meaning','含义','textarea'],['context','适用语境','textarea']],
  expression:[['cue','实际场景 / 对方的话','textarea'],['reply','回应示例','textarea'],['scene','使用场景','textarea']],
};
const stringList = value => Array.isArray(value) && value.every(item => typeof item === 'string');
const UTC8_SECONDS = 8 * 60 * 60;

export function learnedDeadlineInput(seconds) {
  if (!Number.isSafeInteger(seconds) || seconds <= 0) return '';
  const time = new Date((seconds + UTC8_SECONDS) * 1000);
  if (!Number.isFinite(time.getTime())) return '';
  const iso = time.toISOString();
  return iso.length === 24 ? iso.slice(0, 19) : '';
}

export function parseLearnedDeadline(value) {
  if (value === '') return null;
  const timestamp = value.length === 16 ? `${value}:00` : value;
  if (!/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}$/.test(timestamp)) return NaN;
  const seconds = Date.parse(`${timestamp}+08:00`) / 1000;
  return learnedDeadlineInput(seconds) === timestamp ? seconds : NaN;
}

export function learnedExpired(item) {
  return Number.isSafeInteger(item.expires_at) && item.expires_at <= Date.now() / 1000;
}

export function learnedDeadlineLabel(item) {
  const value = learnedDeadlineInput(item.expires_at);
  if (!value) return '';
  const time = value.replace('T', ' ');
  return `${learnedExpired(item) ? '已过召回截止' : '召回截止'} ${time}（UTC+8）`;
}

export function validLearnedContent(kind, value) {
  if (!value || typeof value !== 'object') return false;
  return (LEARNED_FIELDS[kind] || []).every(([key,,type]) => type === 'lines' ? stringList(value[key]) : typeof value[key] === 'string')
    && Boolean(LEARNED_FIELDS[kind]);
}
export function learnedItem(raw) {
  if (!raw || typeof raw.id !== 'string' || !raw.id || !Number.isSafeInteger(raw.revision) || raw.revision < 1
    || !LEARNED_STATES[raw.state] || !validLearnedContent(raw.kind,raw.content) || !raw.audience || !Array.isArray(raw.evidence)) return null;
  return raw;
}
export function learnedTitle(item) {
  return item.kind === 'fact' ? item.content.subject : item.kind === 'term' ? item.content.term : item.content.scene || item.content.cue;
}
export function learnedText(item) {
  const value=item.content;
  return item.kind==='fact' ? [value.statement,...value.qualifiers].filter(Boolean).join('\n')
    : item.kind==='term' ? [value.meaning,value.context].filter(Boolean).join('\n') : `${value.cue}\n→ ${value.reply}`;
}
export function learnedContentProblem(kind,value) {
  if (!validLearnedContent(kind,value)) return '请填写完整的内容。';
  const required={fact:['subject','statement'],term:['term','meaning'],expression:['cue','reply','scene']}[kind];
  if (required.some(key=>!value[key].trim())) return '请填写主题和正文；表达示例须同时填写场景、原话与回应。';
  if (new TextEncoder().encode(JSON.stringify(value)).length>8192) return '内容过长，请保留完整而简洁的表述。';
  return '';
}
export function emptyLearnedContent(kind) {
  return Object.fromEntries(LEARNED_FIELDS[kind].map(([key,,type])=>[key,type==='lines'?[]:'']));
}
export function learnedRelayContext(evidence) {
  const context = evidence.context;
  if (!context || typeof context.title !== 'string' || !context.title.trim()) return null;
  const details = ['当时转播（理解背景）'];
  if (Number.isSafeInteger(context.room_id) && context.room_id > 0) details.push(`直播间 ${context.room_id}`);
  if (Number.isSafeInteger(context.observed_at) && context.observed_at > 0
    && Number.isFinite(new Date(context.observed_at * 1000).getTime())) details.push(formatUtc8(context.observed_at));
  return {title:context.title,label:details.join(' · ')};
}
function evidenceMarkdown(source) {
  const quote = `> ${String(source.excerpt || '').replaceAll('\n','\n> ')}`;
  const context = learnedRelayContext(source);
  if (!context) return quote;
  const title = context.title.replace(/[\\`*_{}\[\]<>()#+.!|~-]/g, '\\$&');
  return `${quote}\n\n${context.label}\n\n${title}`;
}
export function learnedMarkdown(items) {
  return items.map(item => {
    const scope = `范围：${contentAudience(item.audience)} · ${LEARNED_STATES[item.state]}`;
    const deadline = learnedDeadlineLabel(item);
    return [
      `### ${learnedTitle(item)}`, '', learnedText(item), '',
      deadline ? `${scope}\n${deadline}` : scope,
      ...(item.evidence || []).map(evidenceMarkdown),
    ].join('\n');
  }).join('\n\n');
}
export function learnedQuery({kind,state='',q='',audience=null},cursor=null) {
  if (!LEARNED_KINDS[kind]) throw new Error('请选择事实、术语或表达示例。');
  const query={kind,q:q.trim(),limit:25};
  if ([...query.q].length>128) throw new Error('查询最多 128 字。');
  if (state) {if(!LEARNED_STATES[state])throw new Error('内容状态无效。');query.state=state;}
  if (audience) query.audience=structuredClone(audience);
  if (cursor) query.cursor=cursor;
  return query;
}
