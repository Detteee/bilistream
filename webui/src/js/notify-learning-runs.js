import { sharedRead, sharedBinding, sameSharedBinding } from './notify-shared.js';
import { contentAudience } from './notify-assistant-common.js';
import { revealNotifyTarget } from './notify-navigation.js';
import { openLearned } from './notify-learned.js';
import { formatUtc8Seconds } from './notify-state.js';

export const RUN_OUTCOMES = {running:'正在整理',empty:'本次无新增',proposed:'有内容待确认',failed:'整理未完成',revoked:'范围或授权已变化',capacity:'本次达到容量上限'};
const COUNTERS = [['received','收到消息'],['admitted','纳入整理'],['dropped','未纳入的输入消息'],['model_attempts','模型调用'],['search_requests','搜索请求'],['page_requests','读页请求']];
const REJECTIONS = {shape:'候选格式不符',sources:'引用来源无效',quote:'引文无法核验',missing_context:'缺少所回答的问题',no_new_evidence:'缺少本次新依据',alias:'术语或别名依据不足',replacement:'更正目标未提供',expiry:'截止时间依据无效',invalid_proposal:'未通过内容校验',
  doc_authority:'与授权文档冲突',source_window_empty:'原文窗口为空',source_window_kind:'原文来源类型无效',source_window_binding:'原文来源绑定不一致',source_window_invalid:'原文窗口未通过校验'};
const FAILURE_REASONS = {cancelled:'整理任务已取消',binding_changed:'来源绑定已变化',already_consumed:'本批输入已处理',timeout:'整理超时',revoked:'范围或授权已变化',
  input_budget:'输入超过本轮容量',response_size:'模型响应过长',response_json:'模型响应不是有效 JSON',store:'存储操作未完成',capacity:'可用容量不足',
  commit:'结果写入未完成',model:'模型请求未完成',source_capacity:'原文窗口超过存储容量',other:'其他未分类原因'};
const SKIPS = {existing:'相同提案已存在',duplicate:'同范围事实重复',denied:'该提案已被拒绝',expired:'提交时已到期'};
const LOOKUPS = {not_requested:'未请求查词',invalid_request:'查词请求无效',output_full:'候选已达上限',disabled:'查词已关闭',unauthorized:'未获准查询该术语',budget:'模型调用已达上限',unavailable:'查词条件不可用',search_failed:'搜索未完成',no_evidence:'未取得可用公开依据',no_definition:'模型未给出定义',model_failed:'定义生成未完成',invalid_definition:'定义未通过校验',proposed:'已形成查词候选'};
const diagnosticCounter = value => Number.isSafeInteger(value)&&value>=0&&value<=8;
const reasonCounts = (value,labels) => value&&typeof value==='object'&&!Array.isArray(value)&&Object.entries(value).every(([key,count])=>Object.hasOwn(labels,key)&&diagnosticCounter(count)&&count>0);
const total = counts => Object.values(counts).reduce((sum,count)=>sum+count,0);
function validDiagnostics(run) {
  const value=run.diagnostics;if(value==null)return true;
  return typeof value==='object'&&!Array.isArray(value)
    && Object.keys(value).every(key=>['candidates','validated','rejected','lookup','skipped','proposed'].includes(key))
    && ['candidates','validated','proposed'].every(key=>diagnosticCounter(value[key]))
    && reasonCounts(value.rejected,REJECTIONS)&&reasonCounts(value.skipped,SKIPS)&&Object.hasOwn(LOOKUPS,value.lookup)
    && value.candidates===value.validated+total(value.rejected)
    && value.validated+Number(value.lookup==='proposed')<=8
    && value.validated+Number(value.lookup==='proposed')===value.proposed+total(value.skipped)
    && value.proposed===run.pending_ids.length&&run.outcome===(value.proposed?'proposed':'empty')
    && run.model_attempts>0&&(value.lookup!=='proposed'||run.model_attempts===2);
}
const exactScope = run => run.origin?.kind && run.domain?.kind && run.audience?.kind ? JSON.stringify([run.origin,run.domain,run.audience]) : null;
export function validLearningRun(run) {
  return run && typeof run.id==='string' && run.id && RUN_OUTCOMES[run.outcome] && Number.isSafeInteger(run.started_at)
    && Array.isArray(run.pending_ids) && Array.isArray(run.accepted_ids)
    && [...run.pending_ids,...run.accepted_ids].every(id=>typeof id==='string'&&id)
    && (run.failure_reason == null || ['failed','revoked'].includes(run.outcome)
      && typeof run.failure_reason === 'string' && Object.hasOwn(FAILURE_REASONS,run.failure_reason))
    && COUNTERS.every(([key])=>Number.isSafeInteger(run[key])&&run[key]>=0)&&validDiagnostics(run);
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

export function learningRunTrace(run, { configWriter } = {}) {
  const writer = String(configWriter ?? '').trim();
  const hasUsage = run && run.usage != null && typeof run.usage === 'object' && !Array.isArray(run.usage);
  const usageState = hasUsage ? run.usage.state : null;
  const usageKnown = hasUsage && usageState === 'complete'
    && Number.isFinite(Number(run.usage.total_tokens ?? run.usage.total));
  const execute = run?.execute_node || run?.executed_on || run?.executor_node || run?.execution_node;
  const reason = typeof run?.failure_reason === 'string' && Object.hasOwn(FAILURE_REASONS,run.failure_reason)
    ? FAILURE_REASONS[run.failure_reason] : null;
  return {
    id: run?.id ? String(run.id) : '',
    started: formatUtc8Seconds(run?.started_at),
    finished: run?.finished_at == null ? '尚未结束' : formatUtc8Seconds(run.finished_at),
    configWriter: writer
      ? `配置写入节点：${writer}。这是当前共享配置的保存节点，不是这次整理的执行节点，也不能当作该批次的历史来源。`
      : '配置写入节点：未知（尚未取得当前共享配置的写入节点）。',
    executor: execute
      ? `执行节点：${execute}`
      : '执行节点：未记录（此列表未提供实际执行节点，不能把配置写入节点当作执行节点）。',
    usage: usageKnown
      ? `模型用量：${Number(run.usage.total_tokens ?? run.usage.total)} Token（${usageState}）。`
      : '模型用量：未知（未记录），不能把缺失值显示为零。',
    reservation: run?.outcome === 'running'
      ? (Number.isSafeInteger(run.reserved_slots) && run.reserved_slots > 0
        ? `当前预约：${run.reserved_slots} 槽 / ${run.reserved_bytes ?? '未记录'} 字节。`
        : '当前预约：未记录或尚未占用；不能把缺失值显示为零。')
      : '当前预约已释放。历史预约变化未随此列表提供，不能把现在的 0 当作从未预约。',
    failure: run?.outcome === 'failed' ? `失败原因：${reason || '未知（未记录）'}。`
      : run?.outcome === 'revoked' && reason ? `终止原因：${reason}。` : '',
    pendingNote: run?.pending_ids?.length
      ? `有 ${run.pending_ids.length} 项待确认，尚未作为已学习内容生效；需审核通过后才会采用。`
      : '',
  };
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
  function diagnostics(run) {
    const value=run.diagnostics;
    if(value==null)return node('p','候选与落库诊断：未知（未记录完整诊断）。','settings-help-text');
    const list=node('dl',null,'notify-learning-run-metrics');
    for(const [label,count] of [['模型候选',value.candidates],['校验通过',value.validated],['校验拒绝',total(value.rejected)],['落库跳过',total(value.skipped)],['新增提案',value.proposed]])list.append(node('dt',label),node('dd',String(count)));
    for(const [counts,labels] of [[value.rejected,REJECTIONS],[value.skipped,SKIPS]])for(const [key,count] of Object.entries(counts))list.append(node('dt',labels[key]),node('dd',String(count)));
    list.append(node('dt','查词结果'),node('dd',LOOKUPS[value.lookup]));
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
    const configWriter=sharedBinding(getView())?.writer||state.binding?.writer||'';
    const signature=JSON.stringify([state.items,configWriter]);
    if(signature!==listSignature){
      listSignature=signature;
      const focus=list.contains?.(doc.activeElement)?doc.activeElement?.id:null;
      const rows=learningRunGroups(state.items).map(group=>{
      const run=group.items[0];const row=node('article',null,'notify-learning-run');
      const head=node('div',null,'notify-learning-run-head');head.append(node('strong',group.items.length>1?`连续 ${group.items.length} 次无新增`:RUN_OUTCOMES[run.outcome]),node('time',formatUtc8Seconds(run.started_at)));
      row.append(head,node('p',learningRunScope(run),'settings-help-text'));
      if(run.id){const idLine=node('p',null,'settings-help-text');const code=node('code',run.id);code.id=`notify-learning-run-id-${run.id}`;idLine.append('批次 ID：',code,' ');const copy=node('button','复制批次 ID','btn-ghost compact-btn');copy.type='button';copy.addEventListener('click',()=>{if(typeof navigator!=='undefined'&&navigator.clipboard?.writeText)navigator.clipboard.writeText(run.id);});idLine.append(copy);row.append(idLine);}
      if(run.pending_ids.length||run.accepted_ids.length)row.append(node('p',`${run.pending_ids.length} 项待确认 · ${run.accepted_ids.length} 项已保存。待确认尚未作为已学习内容生效。`, 'settings-help-text'),links(run));

      let detail=disclosures.get(run.id);
      if(!detail){detail=node('details',null,'disclosure-panel disclosure-panel--detail');disclosures.set(run.id,detail);}
      const summary=node('summary','查看过程、诊断、用量与来源');summary.id=`notify-learning-run-${run.id}`;
      const body=node('div',null,'notify-learning-run-detail');
      for(const item of group.items){const section=node('section');const trace=learningRunTrace(item,{configWriter});section.append(node('p',`${trace.started}${item.finished_at?` → ${trace.finished}`:' · 尚未结束'}`,'settings-help-text'),metrics(item),diagnostics(item),node('p',trace.usage,'settings-help-text'),node('p',trace.reservation,'settings-help-text'),node('p',trace.configWriter,'settings-help-text'),node('p',trace.executor,'settings-help-text'));if(trace.failure)section.append(node('p',trace.failure,'settings-help-text'));if(trace.pendingNote)section.append(node('p',trace.pendingNote,'settings-help-text'));body.append(section);}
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
