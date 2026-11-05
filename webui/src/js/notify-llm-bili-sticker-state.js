import { STICKER_PATH, STICKER_PERSPECTIVES } from './notify-llm-sticker-view.js';

export const BILI_EMOTE_PATH = `${STICKER_PATH}/bilibili`;
export const BILI_EMOTE_PAGE_SIZE = 24;
export const BILI_EMOTE_IDS = Object.fromEntries([
  'panel','read','refresh','recognize','room','status','count','filter','grid','empty','prev','next','page',
  'editor','context','enabled','usage','perspective','save','reanalyze','cancel','error','result',
].map(key => [key, `notify-bili-emote-${key}`]));

export function biliEmoteState(state) {
  state.biliEmotes ??= {data:null,draft:null,stale:false,filter:'',page:0,error:'',result:''};
  return state.biliEmotes;
}
export function normalizeBiliEmotes(raw) {
  if (!Number.isSafeInteger(raw?.revision) || raw.revision < 0 || !Number.isSafeInteger(raw.room_id)
    || raw.room_id < 0 || !Array.isArray(raw.entries) || raw.entries.length > 128
    || raw.entries.some(row => typeof row?.emoticon_unique !== 'string' || !row.emoticon_unique
      || typeof row.name !== 'string' || typeof row.usage !== 'string'
      || !Object.hasOwn(STICKER_PERSPECTIVES,row.perspective))) return null;
  if (new Set(raw.entries.map(row => row.emoticon_unique)).size !== raw.entries.length) return null;
  return {...raw,available:raw.available===true,image_view_ready:raw.image_view_ready===true,working:raw.working===true};
}
export function biliEmoteDraft(item,data) {
  return {item,room_id:data.room_id,expected_revision:data.revision,usage:item.usage,
    perspective:item.perspective,enabled:item.enabled!==false};
}
export function acceptBiliEmotes(ui,raw,{saved=false}={}) {
  const data=normalizeBiliEmotes(raw);
  if (!data) throw new Error('invalid emote response');
  const draft=ui.draft;
  ui.data=data;ui.stale=false;
  if (!draft) return;
  const item=data.room_id===draft.room_id && data.entries.find(row => row.emoticon_unique===draft.item.emoticon_unique);
  if (!item) {
    draft.expected_revision=null;ui.stale=true;
    ui.error='房间已变化或这张表情已不存在。草稿已保留，请选择当前房间的表情。';
  } else if (saved) ui.draft=biliEmoteDraft(item,data);
  else {
    draft.item=item;draft.expected_revision=data.revision;
  }
}
export function biliEmoteProblem(draft) {
  const usage=String(draft?.usage||'').trim();
  if (Array.from(usage).length>160) return '表情用途最多 160 个字。';
  return Object.hasOwn(STICKER_PERSPECTIVES,draft?.perspective) ? '' : '请选择有效的表情视角。';
}
export function biliEmotePayload(draft) {
  return {expected_revision:draft.expected_revision,emoticon_unique:draft.item.emoticon_unique,
    enabled:draft.enabled,usage:draft.usage.trim(),perspective:draft.perspective};
}
export function biliEmoteError(error) {
  if(error?.status===409)return '房间表情已更新。草稿已保留，请重新读取后确认再保存。';
  if(error?.status===400)return '用途、视角或所选表情无效，请检查编辑内容。';
  if(error?.status===403)return '账号、节点或登录状态已变化。草稿已保留，请重新读取。';
  if(error?.status===404)return '这张表情或房间尚未就绪，请刷新房间表情；草稿已保留。';
  return '操作尚未确认完成。草稿已保留，请重新读取后检查结果。';
}
export function biliEmoteStatus(item) {
  return {pending:'尚未理解',ready:'已理解 · 已缓存',manual:'已手动填写',failed:'理解未完成',review:'图片已更新 · 待确认'}[item.state] || '尚未理解';
}
export function biliEmotePermission(item,data) {
  if (!data.available) return '当前账号权限待确认';
  return item.sendable ? '当前账号可发送' : item.locked_reason || '当前账号不可发送';
}
export function biliEmoteRows(ui) {
  const query=ui.filter.trim().toLocaleLowerCase();
  return (ui.data?.entries||[]).filter(row => !query || `${row.name} ${row.package||''} ${row.usage}`.toLocaleLowerCase().includes(query));
}
export function biliEmoteImage(url) {
  // The backend validates catalog CDN URLs; avoid accepting executable schemes
  // or arbitrary origins from a malformed response in the browser as well.
  try { const value=new URL(url); return value.protocol==='https:' && /(^|\.)hdslb\.com$/.test(value.hostname) && !value.username && !value.password ? value.href : ''; }
  catch { return ''; }
}
