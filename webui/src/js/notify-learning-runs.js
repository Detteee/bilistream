import { sharedRead, sharedBinding, sameSharedBinding } from './notify-shared.js';
import { contentAudience } from './notify-assistant-common.js';
import { revealNotifyTarget } from './notify-navigation.js';
import { openLearned } from './notify-learned.js';
import { formatUtc8 } from './notify-state.js';

export const RUN_OUTCOMES = {running:'正在整理',empty:'本次无新增',proposed:'有内容待确认',failed:'整理未完成',revoked:'范围或授权已变化',capacity:'本次达到容量上限'};
const COUNTERS = [['received','收到消息'],['admitted','纳入整理'],['dropped','未纳入'],['model_attempts','模型调用'],['search_requests','搜索请求'],['page_requests','读页请求']];
const exactScope = run => run.origin?.kind && run.domain?.kind && run.audience?.kind ? JSON.stringify([run.origin,run.domain,run.audience]) : null;
export function validLearningRun(run) {
  return run && typeof run.id==='string' && run.id && RUN_OUTCOMES[run.outcome] && Number.isSafeInteger(run.started_at)
    && Array.isArray(run.pending_ids) && Array.isArray(run.accepted_ids)
    && [...run.pending_ids,...run.accepted_ids].every(id=>typeof id==='string'&&id)
    && COUNTERS.every(([key])=>Number.isSafeInteger(run[key])&&run[key]>=0);
}
export function learningRunGroups(items) {
  const groups=[];
  for(const item of items) {
    const last=groups.at(-1);const scope=exactScope(item);
    if(item.outcome==='empty'&&scope&&last?.scope===scope&&last.items[0].outcome==='empty')last.items.push(item);
    else groups.push({scope,items:[item]});
  }
  return groups;
}
export function learningRunScope(run) {
  const source=run.origin?.kind==='qq_group'?`QQ 群 ${run.origin.local_id}`:run.origin?.kind==='bili_room'?`Bili 直播间 ${run.origin.room_id}`:run.origin?.kind==='direct'?'原私聊':'来源未提供';
  return `${source} · ${contentAudience(run.audience)}`;
}
export function createLearningActivity({doc=document,read=sharedRead,getView=()=>null}={}) {
  const state={items:[],loaded:false,available:false,loading:false,stale:false,binding:null,page:0,cursors:[null],next:null};
  let sequence=0;let listSignature='';const disclosures=new Map();
  const el=id=>doc.getElementById(`notify-learning-${id}`);
  const node=(tag,text,css)=>{const value=doc.createElement(tag);if(text!=null)value.textContent=text;if(css)value.className=css;return value;};
  const message=text=>{if(el('message'))el('message').textContent=text;};
  function metrics(run) {
    const list=node('dl',null,'notify-learning-run-metrics');
    for(const [key,label] of COUNTERS)list.append(node('dt',label),node('dd',String(run[key])));
    return list;
  }
  function links(run) {
    const actions=node('div',null,'notify-content-actions');
    for(const [ids,label,kind] of [[run.pending_ids,'查看待确认内容','pending'],[run.accepted_ids,'查看已保存内容','accepted']])ids.forEach((id,index)=>{
      const button=node('button',`${label}${ids.length>1?` ${index+1}`:''}`,'btn-secondary compact-btn');button.type='button';button.dataset.learnedId=id;
      button.id=`notify-learning-${run.id}-${kind}-${id}`;
      button.addEventListener('click',()=>openLearned({id},doc));actions.append(button);
    });
    return actions;
  }
  function paint() {
    const list=el('list');if(!list)return;
    const signature=JSON.stringify(state.items);
    if(signature!==listSignature){
      listSignature=signature;
      const focus=list.contains?.(doc.activeElement)?doc.activeElement?.id:null;
      const rows=learningRunGroups(state.items).map(group=>{
      const run=group.items[0];const row=node('article',null,'notify-learning-run');
      const head=node('div',null,'notify-learning-run-head');head.append(node('strong',group.items.length>1?`连续 ${group.items.length} 次无新增`:RUN_OUTCOMES[run.outcome]),node('time',formatUtc8(run.started_at)));
      row.append(head,node('p',learningRunScope(run),'settings-help-text'));
      if(run.pending_ids.length||run.accepted_ids.length)row.append(node('p',`${run.pending_ids.length} 项待确认 · ${run.accepted_ids.length} 项已保存`),links(run));
      let detail=disclosures.get(run.id);
      if(!detail){detail=node('details',null,'disclosure-panel disclosure-panel--detail');disclosures.set(run.id,detail);}
      const summary=node('summary','查看过程与用量');summary.id=`notify-learning-run-${run.id}`;
      const body=node('div',null,'notify-learning-run-detail');
      for(const item of group.items){const section=node('section');section.append(node('p',`${formatUtc8(item.started_at)}${item.finished_at?` → ${formatUtc8(item.finished_at)}`:' · 尚未结束'}`,'settings-help-text'),metrics(item));body.append(section);}
      detail.replaceChildren(summary,body);row.append(detail);return row;
    });
      list.replaceChildren(...rows);
      if(focus)(doc.getElementById(focus)||el('refresh'))?.focus?.({preventScroll:true});
      for(const id of disclosures.keys())if(!state.items.some(run=>run.id===id))disclosures.delete(id);
    }
    const text=!state.loaded?state.loading?'正在读取学习活动…':'尚未读取学习活动。':!state.available?'学习活动暂不可读取。':!state.items.length?'当前没有学习活动。':`${state.stale?'上次读取 · ':''}本页 ${state.items.length} 次整理 · 第 ${state.page+1} 页`;
    if(el('summary'))el('summary').textContent=text;
    if(el('empty')){el('empty').hidden=state.items.length>0;el('empty').textContent=text;}
    for(const id of ['overview','notify-overview-learning-state']){const target=id==='overview'?el(id):doc.getElementById(id);if(target)target.textContent=text;}
    if(el('refresh'))el('refresh').disabled=state.loading;
    if(el('prev'))el('prev').disabled=state.loading||state.page===0;
    if(el('next'))el('next').disabled=state.loading||!state.next;
    el('panel')?.setAttribute('aria-busy',String(state.loading));
  }
  async function refresh(page=0) {
    const version=++sequence;const authority=sharedBinding(getView());state.loading=true;message('');paint();
    try {
      const query={limit:25};if(page)query.cursor=state.cursors[page];
      const response=await read('learning_runs',query,page?state.binding:null);
      if(version!==sequence||authority&&!sameSharedBinding(authority,getView()))return;
      const data=response?.data;
      if(!response?.success||!data||typeof data.available!=='boolean'||!Array.isArray(data.items)||data.items.length>50||!data.items.every(validLearningRun))throw new Error(response?.message||'学习活动响应不完整。');
      state.available=data.available;state.loaded=true;state.items=data.available?data.items:[];state.binding=sharedBinding(response);state.stale=false;state.page=page;state.next=data.next_cursor||null;state.cursors[page+1]=state.next;state.cursors.length=page+2;
    }catch(error){if(version===sequence){state.stale=state.loaded;message(`${error.message}${state.loaded?' 显示上次读取的活动。':''}`);}}
    finally{if(version===sequence){state.loading=false;paint();}}
  }
  function availabilityChanged(){if(state.binding&&!sameSharedBinding(state.binding,getView())){sequence++;state.loading=false;state.stale=true;message('保存节点已变化，请重新读取活动。');}paint();}
  function wire() {
    el('refresh')?.addEventListener('click',()=>refresh());el('prev')?.addEventListener('click',()=>refresh(state.page-1));el('next')?.addEventListener('click',()=>refresh(state.page+1));el('candidates')?.addEventListener('click',()=>openLearned({state:'pending'},doc));
    for(const button of doc.querySelectorAll?.('[data-learning-review]')||[])button.addEventListener('click',()=>{revealNotifyTarget('notify-learning-panel',{focus:true,doc});if(!state.loaded&&!state.loading)refresh();});
    doc.addEventListener?.('bilistream:notify-page-change',event=>{if(event.detail?.page==='assistants/learning'&&!state.loaded&&!state.loading)refresh();});paint();
  }
  return {state,wire,refresh,availabilityChanged};
}
