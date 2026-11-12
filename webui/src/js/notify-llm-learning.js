import { sharedRead, sharedWrite, sharedBinding, sameSharedBinding, sharedOutcomeUnknown } from './notify-shared.js';
import { revealNotifyTarget } from './notify-navigation.js';
import { publishNotifyScope } from './notify-scope-status.js';
import { formatUtc8 } from './notify-state.js';
import { openContent } from './notify-content.js';
import { operationKey, receiptMatches } from './notify-content-state.js';
import { historyChange, learningGroups, learningRowView, learningTitle, LEARNING_AUTHORS as AUTHORS } from './notify-learning-view.js';
import { createLearningDebug } from './notify-learning-debug.js';

export const LEARNING_KINDS = { knowledge:'知识', glossary:'术语与梗', episode:'事件记忆', member_note:'成员备注', style:'表达风格', character_association:'角色关联', character_profile:'角色资料', admin_rule:'管理员约束' };
export const LEARNING_STATUS = { observed:'有来源的观察', user_confirmed:'用户已确认', public_source:'公开来源支持', candidate:'待核对', retracted:'已撤销', disabled:'已停用' };
const REVERT_FIELDS = {text:'内容',context:'适用语境',status:'内容状态',valid_from:'开始时间',expires_at:'到期时间'};
const LEARNING_REASONS = {
  covered:'已有资料覆盖，省略重复提案', pending_repeated:'待核条目暂无独立新证据',
  ignored_input:'命令或非聊天输入不参与学习', metadata_insufficient:'仅有标题或运行资料，证据不足',
  comparison_limited:'本轮资料覆盖有限', comparison_unavailable:'比较资料暂不可读',
  conflict_pending:'有冲突或证据不足，保留待核', context_changed:'资料或授权已变化，旧结果未采用',
  legacy_comparison_missing:'原批次缺少资料比较保证，剩余步骤已结束',
  comparison_context_changed:'资料或授权已变化，剩余步骤已结束', external_gap_mismatch:'外部补充不对应本轮缺口，已省略',
  authorization_changed:'提交时授权已变化', source_rejected:'来源已失效', batch_expired:'批次已过期',
  scoped_overlap:'同批已保留局部内容，暂不重复公开',
};

export function learningDiagnosticLine(diagnostic) {
  const reason=LEARNING_REASONS[diagnostic?.reason];
  if(!reason || !Number.isSafeInteger(diagnostic.count) || diagnostic.count<1)return null;
  const scope=String(diagnostic.scope || '').replace(/^qq_group:/,'QQ 群 ').replace(/^bili_room:/,'Bili 直播间 ');
  return `${formatUtc8(diagnostic.at)} · ${scope || '限定会话'} · ${reason}：${diagnostic.count}`;
}

export function audienceLabel(audience) {
  if (audience?.kind === 'global') return '相关公共话题';
  if(audience?.kind==='conversation'){
    if(audience.origin?.kind==='qq_group')return `仅 QQ 群 ${audience.origin.local_id} 的互动`;
    if(audience.origin?.kind==='bili_room')return `仅 Bili 直播间 ${audience.origin.room_id} 的互动`;
  }
  const domain = audience?.domain;
  if (domain?.kind === 'qq_group') return `${audience.kind === 'member' ? '具体成员 · ' : ''}群 ${domain.local_id} 社区`;
  if (domain?.kind === 'bili_room') return `${audience.kind === 'member' ? '具体成员 · ' : ''}直播间 ${domain.room_id}`;
  return '限定会话';
}

export function expressionSample(value) {
  if(value?.kind!=='style'||value.predicate!=='expression_sample')return null;
  try{
    const sample=JSON.parse(value.text);
    const valid=text=>typeof text==='string'&&text.trim()&&[...text].length<=120&&!/[\u0000-\u001f\u007f-\u009f]/.test(text);
    return sample&&valid(sample.cue)&&valid(sample.response)
      && Object.keys(sample).sort().join(',')==='cue,response'?sample:null;
  }catch{return null;}
}

export function filterChanges(changes, { kind = '', state = '', query = '' } = {}) {
  const term = query.trim().toLowerCase();
  return changes.filter(change => (!kind || change.kind === kind)
    && (!state || state === 'unread' && !change.reviewed_at || state === 'read' && Boolean(change.reviewed_at) || state === change.status)
    && (!term || `${change.member_display || ''} ${change.topic} ${change.predicate} ${change.context} ${change.text || ''}`.toLowerCase().includes(term)));
}

export function changeDiff(before = '', after = '') {
  const originalBefore=String(before).split('\n');
  const originalAfter=String(after).split('\n');
  const previous = originalBefore.slice(0, 256);
  const next = originalAfter.slice(0, 256);
  const length = Array.from({length:previous.length + 1}, () => new Uint16Array(next.length + 1));
  for (let left=previous.length-1;left>=0;left--) for (let right=next.length-1;right>=0;right--) {
    length[left][right] = previous[left] === next[right] ? length[left+1][right+1]+1 : Math.max(length[left+1][right],length[left][right+1]);
  }
  const rows=[];
  let left=0; let right=0;
  while (left < previous.length || right < next.length) {
    if (left < previous.length && right < next.length && previous[left] === next[right]) rows.push({kind:'same',text:previous[left++]}), right++;
    else if (left < previous.length && (right === next.length || length[left+1][right] >= length[left][right+1])) rows.push({kind:'removed',text:previous[left++]});
    else rows.push({kind:'added',text:next[right++]});
  }
  if(originalBefore.length>256||originalAfter.length>256)rows.push({kind:'same',text:'差异仅显示前 256 行；完整当前内容请在编辑区查看。'});
  return rows;
}

export function changeText(entry) {
  if (!entry) return '';
  const value=entry.value;
  const sample=expressionSample(value);
  const sampleType=value.kind==='style'&&value.predicate==='expression_sample';
  return [`主题：${value.topic}`,`用途：${sampleType?'表达样本':value.predicate}`,`范围：${audienceLabel(value.audience)}`,
    `状态：${LEARNING_STATUS[value.status] || value.status}`,`语境：${value.context || '未指定'}`, sample?`场景：${sample.cue}\n回应：${sample.response}`:sampleType?'表达样本格式无效':value.text,
    `证据引用：${(value.evidence_ids || []).join('、') || '无'}`,
    `适用时间：${value.valid_from ? formatUtc8(value.valid_from) : '未指定'} → ${value.expires_at ? formatUtc8(value.expires_at) : '未指定'}`].join('\n');
}

export function batchView(batch) {
  const usage=batch.usage || {};
  const count=key=>Number.isSafeInteger(usage[key]) ? usage[key] : '未知';
  const results=batch.results || [];
  const applied=results.filter(result=>['applied','unchanged'].includes(result.status)).length;
  const conflicts=results.filter(result=>result.status==='conflict').length;
  const rejected=results.filter(result=>result.status==='rejected').length;
  const outcome=batch.usage_complete&&usage.model_attempts>0&&usage.processed===0&&!results.length?'整理未完成，没有有效结果':batch.usage_complete&&usage.processed>0&&!results.length?'本次无新增':batch.finished_at?'处理结束':'处理中';
  return {
    time:formatUtc8(batch.at),outcome,
    tone:outcome==='整理未完成，没有有效结果'||conflicts||rejected?'warn':!batch.finished_at?'pending':'neutral',
    complete:batch.usage_complete===true,
    groups:[
      {label:'结果',facts:[['已完成',applied],['冲突',conflicts],['作废',rejected]]},
      {label:'输入',facts:[['收到',count('received')],['保留',count('retained')],['处理',count('processed')],['丢失',count('lost')]]},
      {label:'工具',unit:'次',facts:[['模型',count('model_attempts')],['搜索',count('search_requests')],['读页',count('page_requests')],['缓存',count('cache_hits')]]},
    ],
  };
}

export function batchLine(batch) {
  const view=batchView(batch);
  return [view.time,view.outcome,...view.groups.map(group=>group.facts.map(([label,value])=>`${label} ${value}${group.unit?` ${group.unit}`:''}`).join(' / ')),...view.complete?[]:['用量尚未完成核对']].join(' · ');
}

export function batchUsageTarget(batch, now = Math.floor(Date.now() / 1000)) {
  const batchId = batch?.usage_batch_id;
  if (typeof batchId !== 'string' || !/^[A-Za-z0-9_-]{1,128}$/.test(batchId)) return null;
  if (!Number.isSafeInteger(now) || now < 0 || !Number.isSafeInteger(batch.at) || batch.at < 0 || batch.at > now) return null;
  const to = now + 1;
  return { batchId, from: Math.max(batch.at, to - 730 * 86400), to, scope: 'cluster' };
}

const USAGE_COUNTERS=['received','retained','processed','lost','model_attempts','search_requests','page_requests','cache_hits'];
const RESULT_STATUSES=['applied','unchanged','conflict','rejected'];
const validBatchId=value=>typeof value==='string'&&/^[A-Za-z0-9_-]{1,128}$/.test(value);
const usageCount=value=>Number.isSafeInteger(value)&&value>=0?value:null;

export function batchDebugContext(batch) {
  const usage_batch_id=batch?.usage_batch_id;
  if(!validBatchId(usage_batch_id))return null;
  const usage={};
  for(const key of USAGE_COUNTERS){
    const value=usageCount(batch.usage?.[key]);
    if(value!==null)usage[key]=value;
  }
  const results=Array.isArray(batch.results)?Object.fromEntries([
    ['total',batch.results.length],
    ...RESULT_STATUSES.map(status=>[status,batch.results.filter(result=>result?.status===status).length]),
  ]):null;
  return {
    usage_batch_id,
    finished_at:usageCount(batch.finished_at),
    usage_complete:batch.usage_complete===true?true:batch.usage_complete===false?false:null,
    usage,
    results,
  };
}

export function agreedBatchDebugContext(batches,usageBatchId) {
  if(!validBatchId(usageBatchId)||!Array.isArray(batches))return null;
  const snapshots=batches.map(batchDebugContext).filter(context=>context?.usage_batch_id===usageBatchId);
  if(!snapshots.length)return null;
  const signature=JSON.stringify(snapshots[0]);
  return snapshots.every(context=>JSON.stringify(context)===signature)?snapshots[0]:null;
}

export function createReviewState() {
  return {
    changes:[], batches:[], corrections:[], diagnostics:[], diagnosticsScope:null, publication:'unknown', selected:null, detail:null, filter:{}, busy:false, pending:null, revertSelections:new Map(),
    loaded:false, stale:false, error:'', detailLoading:false, selectionVersion:0, updatedAt:null, binding:null,
    receive(data) { this.binding=sharedBinding(data); this.changes=data.changes || []; this.batches=data.batches || []; this.corrections=data.corrections || []; this.diagnosticsScope=data.diagnostics_scope; this.diagnostics=data.diagnostics_scope==='current_process'&&Array.isArray(data.diagnostics)?data.diagnostics.slice(0,32):[]; this.publication=data.publication || 'unknown'; this.loaded=true; this.stale=false; this.error=''; this.updatedAt=Math.floor(Date.now()/1000); },
    select(id, detail) { this.selectionVersion++; this.selected=id; this.detail=detail; this.detailLoading=false; },
    mutationAllowed(writable) { return writable && this.loaded && !this.stale && !this.detailLoading && !this.busy && !this.pending; },
    markPending(id, operation, request, committed=false) { this.pending={id,operation,request,binding:request?.binding || this.binding,committed,checked:false}; },
  };
}

export function createLearningReview({ doc=document, read=sharedRead, write=sharedWrite, getView=()=>null, canWrite=()=>false, writeHint=()=>'', confirm=text=>window.confirm(text) }={}) {
  const state=createReviewState();
  state.history={items:[],total:0,next:null,pages:[null],page:0,target:null,epoch:0,selected:new Set()};
  let clearPreview=null;
  const rowNodes=new Map();
  const groupNodes=new Map();
  const debug=createLearningDebug({doc,read,write,getView,canWrite,confirm});
  let detailSignature='';
  const element=id=>doc.getElementById(`notify-learning-${id}`);
  const node=(tag,text,className)=>{ const value=doc.createElement(tag); if(text!=null)value.textContent=text; if(className)value.className=className; return value; };
  const message=(text,failed=false)=>{ if(element('message')) { element('message').textContent=text; element('message').classList.toggle('is-invalid',failed); } };
  const result=async promise=>{ const response=await promise; if(!response?.success)throw new Error(response?.message || '操作未完成'); return response.data; };
  const mutationAllowed=()=>state.mutationAllowed(canWrite())&&sameSharedBinding(state.binding,state.detail);
  function publish() {
    publishNotifyScope({id:'learning',label:'学习变更记录',target:'notify-learning-panel',state:state.pending?'pending':'clean',detail:state.pending?'保留原操作，重新读取核对；不会自动重放。':''},doc);
  }
  function closeDetail() {
    const selected=state.selected;
    debug.detach('detail');
    state.select(null,null);
    paintList();paintDetail();
    rowNodes.get(selected)?.focus?.({preventScroll:true});
  }
  function changeFilter(field,value) {
    state.filter[field]=value;
    state.selectionVersion++;
    state.detailLoading=false;
    paintList();paintDetail();
  }
  function paintList() {
    const list=element('list');const focused=list?.contains?.(doc.activeElement)?doc.activeElement?.id:null;const scrollTop=list?.scrollTop;
    const rows=filterChanges(state.changes,state.filter);
    if(state.selected && !rows.some(row=>row.id===state.selected)){
      state.select(null,null);
      message('原选中变化已不在当前结果中；编辑草稿仍保留。');
    }
    const groups=learningGroups(rows);
    function changeRow(change) {
      let button=rowNodes.get(change.id);
      if(!button){button=node('button',null,'notify-learning-row');button.type='button';button.id=`notify-learning-change-${change.id}`;button.addEventListener('click',()=>open(change.id));rowNodes.set(change.id,button);}
      button.setAttribute('aria-pressed',String(change.id===state.selected));
      const signature=JSON.stringify(change);
      const view=learningRowView(change);
      if(button.dataset.signature!==signature)button.replaceChildren(node('strong',view.title),node('span',view.preview,'notify-learning-preview'),node('span',`${view.meta} · ${view.scope}`),node('small',view.state,'notify-learning-state'),node('small',view.time));
      button.dataset.signature=signature;
      if(!element('history-select'))return button;
      const row=node('div',null,'notify-history-row');const check=node('input');check.type='checkbox';check.id=`notify-learning-select-${change.id}`;check.checked=state.history.selected.has(change.id);check.dataset.learningSelect=change.id;check.setAttribute('aria-label',`选择变更：${view.title} · ${formatUtc8(change.at)}`);check.addEventListener('change',()=>{if(check.checked)state.history.selected.add(change.id);else state.history.selected.delete(change.id);element('history-select').textContent=`已选 ${state.history.selected.size} 条本页记录`;});row.append(check,button);return row;
    }
    const displayed=groups.map(group=>{
      if(group.changes.length===1)return changeRow(group.changes[0]);
      let details=groupNodes.get(group.key);
      if(!details){details=node('details',null,'notify-learning-group');details.dataset.learningGroup=group.key;groupNodes.set(group.key,details);}
      if(group.changes.some(change=>change.id===state.selected))details.open=true;
      const view=learningRowView(group.changes[0]);
      const summary=node('summary',null,'notify-learning-group-summary');
      summary.id=`notify-learning-group-${group.changes[0].id}`;
      summary.append(node('strong',view.title),node('span',view.preview,'notify-learning-preview'),node('span',`${view.meta} · ${view.scope}`),node('small',view.state,'notify-learning-state'),node('small',`${group.kind==='projection'?'同一次公开整理':'同一条内容'} · ${group.changes.length} 条变化 · 展开逐条查看与选择`));
      const children=node('div',null,'notify-learning-group-changes');children.append(...group.changes.map(changeRow));
      details.replaceChildren(summary,children);
      return details;
    });
    if(list){
      const old=[...list.children];if(old.length!==displayed.length||old.some((button,index)=>button!==displayed[index]))list.replaceChildren(...displayed);list.scrollTop=scrollTop;
    }
    if(focused)doc.getElementById(focused)?.focus?.({preventScroll:true});
    for(const id of rowNodes.keys())if(!state.changes.some(change=>change.id===id))rowNodes.delete(id);
    for(const key of groupNodes.keys())if(!groups.some(group=>group.key===key))groupNodes.delete(key);
    if(element('empty')){
      element('empty').hidden=rows.length>0;
      element('empty').textContent=!state.loaded?state.busy?'正在读取最近学习变化…':state.error?'学习记录读取失败，请重新读取。':'尚未读取学习记录。':!state.changes.length?'本次读取的历史中没有学习变化。':'本页变化中没有匹配项，可清除筛选或翻页。';
    }
    const unread=state.changes.filter(change=>!change.reviewed_at).length;
    const summary=state.loaded?`${state.stale?'上次读取：':''}最近 ${state.changes.length} 项变更 · 发布：${state.publication==='current'?'本机已发布':state.publication==='pending'?'已保存，待发布':'待核对'} · 阅读：${unread} 项未看${state.updatedAt?` · ${formatUtc8(state.updatedAt)}`:''}${state.stale?' · 内容陈旧，重新读取成功前不能修改':''}`:state.busy?'正在读取最近学习…':state.error?'读取失败，学习状态未知':'尚未读取学习记录';
    if(element('summary'))element('summary').textContent=summary;
    if(element('overview'))element('overview').textContent=summary;
    const overview=doc.getElementById('notify-overview-learning-state');if(overview)overview.textContent=summary;
    const filters=[state.filter.kind?`类型：${LEARNING_KINDS[state.filter.kind] || state.filter.kind}`:'',state.filter.state?`状态：${{read:'已看',unread:'未看'}[state.filter.state] || LEARNING_STATUS[state.filter.state] || state.filter.state}`:'',state.filter.query?`关键词：${state.filter.query}`:''].filter(Boolean);
    if(element('filter-summary'))element('filter-summary').textContent=`服务器历史共 ${state.history.total} 条 · 第 ${state.history.page+1} 页 · 本页显示 ${groups.length} 组 / ${rows.length} 条变化${groups.some(group=>group.changes.length>1)?' · 同一内容或公开整理的变化已折叠':''} · 筛选仅针对本页${filters.length?` · ${filters.join('；')}`:''}${state.history.target?' · 当前条目的变化':''}`;
    if(element('history-prev'))element('history-prev').disabled=state.busy||state.history.page===0;
    if(element('history-next'))element('history-next').disabled=state.busy||!state.history.next;
    if(element('history-reset'))element('history-reset').hidden=!state.history.target;
    if(element('history-select'))element('history-select').textContent=state.history.selected.size?`已选 ${state.history.selected.size} 条本页记录`:'选择本页记录';
    if(element('filter-clear'))element('filter-clear').hidden=!filters.length;
    const batches=state.batches.slice(0,20);
    const batchesContainer=element('batches');
    const priorBatchList=batchesContainer?.querySelector?.('.notify-learning-batch-list');
    const batchScrollTop=priorBatchList?.scrollTop || 0;
    const batchFocus=batchesContainer?.contains?.(doc.activeElement)?doc.activeElement?.id:null;
    const batchList=node('div',null,'notify-learning-batch-list');
    batchList.id='notify-learning-batch-list';
    batchList.tabIndex=0;
    batchList.setAttribute('role','region');
    batchList.setAttribute('aria-label','执行批次');
    const debugSlots=new Set();
    if(state.detail?.debug_batch_id){
      debug.mount(state.detail.debug_batch_id,state.detail,'detail',agreedBatchDebugContext(state.batches,state.detail.debug_batch_id));
      debugSlots.add('detail');
    }

    batchList.append(...batches.map(batch=>{
      const view=batchView(batch);
      const row=node('article',null,'notify-learning-batch-row');
      const head=node('div',null,'notify-learning-batch-head');
      const outcome=node('span',view.outcome,'notify-learning-batch-outcome');
      outcome.dataset.tone=view.tone;
      head.append(node('span',view.time,'notify-learning-batch-time'),outcome);
      const facts=node('div',null,'notify-learning-batch-facts');
      for(const group of view.groups){
        const metrics=node('dl',null,'notify-learning-batch-metrics');
        metrics.setAttribute('aria-label',group.label);
        for(const [label,value] of group.facts){
          const metric=node('div');
          const count=node('dd',String(value));
          if(group.unit)count.append(node('small',` ${group.unit}`));
          metric.append(node('dt',label),count);
          metrics.append(metric);
        }
        facts.append(metrics);
      }
      row.append(head,facts);
      if(!view.complete)row.append(node('p','用量尚未完成核对','notify-learning-batch-note'));
      const reasons=[...new Set((batch.results || []).filter(result=>result.status==='rejected').map(result=>LEARNING_REASONS[result.reason] || '该步骤未采用'))];
      if(reasons.length)row.append(node('p',`已保存的步骤结果：${reasons.join('；')}`,'notify-learning-batch-note'));
      const target=batchUsageTarget(batch);
      if(target){
        const action=node('button','查看 Token 用量','btn-ghost compact-btn notify-learning-batch-usage');action.type='button';
        action.id=`notify-learning-usage-${batch.id}`;
        action.dataset.learningUsage=target.batchId;
        action.dataset.learningBatch=batch.id;
        action.addEventListener('click',()=>{
          const detail=batchUsageTarget(batch);
          if(detail)doc.dispatchEvent(new CustomEvent('bilistream:open-ai-usage',{detail}));
        });
        head.append(action);
        if(target.from>batch.at)row.append(node('p','仅查看最近 730 天的本批次记录，更早用量不在本次范围内。','notify-learning-batch-note'));
      }else row.append(node('p',batch.usage_batch_id?'批次时间或统计标识不可用。':'此记录未关联 Token 统计。','notify-learning-batch-note'));
      const debugSlot=`batch:${batch.id}`;
      const input=debug.mount(batch.usage_batch_id,state.binding,debugSlot,batchDebugContext(batch));
      if(input){debugSlots.add(debugSlot);row.append(input);}
      return row;
    }));
    debug.retainSlots(debugSlots);
    batchesContainer?.replaceChildren(...batches.length?[batchList]:[]);
    batchList.scrollTop=batchScrollTop;
    if(batchFocus)doc.getElementById(batchFocus)?.focus?.({preventScroll:true});
    if(batches.some(batch=>batchUsageTarget(batch)))element('batches')?.append(node('p','本批次各阶段共用一份 Token 统计，多个入口不会重复计数；查询包含点击时已记录的后续复核。','settings-help-text'));
    if(state.loaded){
      const diagnostics=node('div');diagnostics.dataset.learningDiagnostics='';
      diagnostics.append(node('p',`省略与比较说明仅记录来源节点${state.binding?.writer?` ${state.binding.writer}`:''}本次运行；重启前或其他节点的原因未知。`,'settings-help-text'));
      const lines=state.diagnostics.map(learningDiagnosticLine).filter(Boolean);
      if(lines.length){
        for(const text of lines)diagnostics.append(node('p',text,'settings-help-text'));
      }else diagnostics.append(node('p','本次原因未记录，不能据此认定没有省略或已覆盖全部资料。','settings-help-text'));
      element('batches')?.append(diagnostics);
    }
    for(const correction of state.corrections.slice(0,8)){
      const scope=correction.scope==='direct'?'管理员私聊':String(correction.scope).replace(/^qq_group:/,'QQ 群 ').replace(/^bili_room:/,'Bili 直播间 ');
      element('batches')?.append(node('p',`${formatUtc8(correction.at)} · ${scope} · 管理纠正：${{saved:'已保存',pending:'已保存，待发布',failed:'保存未完成'}[correction.status] || '结果未知'}（本节点本次运行）`,'settings-help-text'));
    }
    publish();
  }
  function paintDetail() {
    const container=element('detail'); if(!container)return;
    const detail=state.detail;
    const agreed=detail?agreedBatchDebugContext(state.batches,detail.debug_batch_id):null;
    const signature=JSON.stringify([detail,agreed,state.selected,state.busy,state.detailLoading,state.stale,state.pending,canWrite()]);
    if(detailSignature===signature){availabilityChanged();return;}
    detailSignature=signature;
    const focused=container.contains?.(doc.activeElement)?doc.activeElement?.id:null;
    const scrollTop=container.scrollTop;
    const opened=[...(container.querySelectorAll?.('details[open]') || [])].map(section=>section.dataset.learningSection);
    container.hidden=!detail;
    if(!detail){ debug.detach('detail');container.replaceChildren(); return; }
    const change=detail.change;
    const heading=node('h4',learningTitle(change.after.value,detail.member_display)); heading.tabIndex=-1;
    const metadata=node('p',`${LEARNING_KINDS[change.after.value.kind]} · ${AUTHORS[change.author]} · 修订 ${change.before?.revision || 0} → ${change.after.revision} · ${audienceLabel(change.after.value.audience)}`,'settings-help-text');
    const currentStatus=node('p',detail.current ? `当前修订 ${detail.current.revision} · ${LEARNING_STATUS[detail.current.value.status] || detail.current.value.status} · ${audienceLabel(detail.current.value.audience)}` : '当前对象已不存在','settings-help-text');
    const diff=node('div',null,'notify-learning-diff');
    for(const row of changeDiff(changeText(change.before),changeText(change.after))){
      const prefix={removed:'− 删除 ',added:'+ 新增 ',same:'  '}[row.kind];
      diff.append(node('pre',prefix+row.text,`notify-learning-diff-${row.kind}`));
    }
    const sources=node('details',null,'disclosure-panel disclosure-panel--detail'); sources.append(node('summary',`来源证据（${detail.evidence?.length || 0}）`));
    const timeline=node('ol',null,'disclosure-timeline');
    for(const evidence of detail.evidence || []){
      const row=node('li',null,'notify-learning-source disclosure-source-card');
      const metadata=node('dl',null,'disclosure-source-meta');
      const values=[['收录时间',formatUtc8(evidence.observed_at)],['发生时间',evidence.occurred_at ? formatUtc8(evidence.occurred_at) : '未记录']];
      if(evidence.query)values.push(['检索词',evidence.query],['检索提供商',evidence.provider || '未记录'],['采用内容',evidence.page ? '页面正文' : '搜索摘要']);
      for(const [label,value] of values){const field=node('div');field.append(node('dt',label),node('dd',value));metadata.append(field);}
      row.append(node('strong',evidence.label || evidence.source?.kind || '来源'),metadata,node('blockquote',evidence.excerpt || '未保存来源摘录'));
      const url=evidence.url || evidence.source?.url;
      if(url){try{const parsed=new URL(url);if(['http:','https:'].includes(parsed.protocol)&&!parsed.username&&!parsed.password){const link=node('a','打开原始来源');link.href=url;link.target='_blank';link.rel='noopener noreferrer';row.append(link);}}catch{}}
      timeline.append(row);
    }
    sources.append(timeline.children.length ? timeline : node('p','这条变化没有可读取的来源明细。','settings-help-text'));
    const actions=node('div',null,'notify-llm-actions');
    const currentLink=node('button','查看当前内容 / 编辑 / 整理资料','btn-primary');currentLink.type='button';
    currentLink.disabled=!detail.current;
    currentLink.addEventListener('click',()=>openContent({id:detail.current.id},doc));
    const close=node('button','关闭详情','btn-ghost');close.type='button';close.addEventListener('click',closeDetail);
    const review=node('button',change.reviewed_at?'已看过':'标为已看','btn-secondary');review.type='button';
    review.dataset.learningMutation='review';
    review.disabled=!mutationAllowed()||Boolean(change.reviewed_at);
    review.addEventListener('click',()=>mutate('review'));
    const revert=node('button','撤销此项','btn-ghost btn-danger');revert.type='button';
    revert.dataset.learningMutation='revert';
    revert.disabled=!mutationAllowed()||!detail.can_revert;
    revert.addEventListener('click',()=>mutate('revert'));
    actions.append(currentLink,review,revert,close);
    const hint=node('p',canWrite() ? '' : writeHint(),'settings-help-text');hint.dataset.learningAccess='';
    container.replaceChildren(heading,metadata,currentStatus,diff,sources,actions,hint);
    const input=debug.mount(detail.debug_batch_id,detail,'detail',agreed);
    if(input)container.append(input);
    if(change.after.value.kind==='member_note'&&detail.member_display)metadata.append(node('span',` · 历史主题：${change.after.value.topic}`));
    sources.dataset.learningSection='evidence';
    if(change.reverts)container.append(node('p',change.revert_fields?.length ? `部分撤销：${change.revert_fields.map(field=>REVERT_FIELDS[field] || field).join('、')}` : '此修订撤销了一次先前变化','settings-help-text'));
    if(!detail.can_revert){
      const current=node('details',null,'disclosure-panel disclosure-panel--detail'); current.open=true; current.append(node('summary',detail.current ? '当前对象已变化，保留后续修改' : '对象已删除或历史不可恢复'),node('pre',changeText(detail.current),'notify-learning-current'));
      container.append(current);
      const fields=detail.reversible_fields || [];
      const conflicts=detail.conflicting_fields || [];
      if(fields.length && detail.current){
        let selected=state.revertSelections.get(change.id);
        if(!selected){selected=new Set(fields);state.revertSelections.set(change.id,selected);}
        for(const field of [...selected])if(!fields.includes(field))selected.delete(field);
        const partial=node('fieldset',null,'notify-learning-partial');partial.append(node('legend','只撤销未冲突部分'));
        for(const field of fields){
          const label=node('label');const checkbox=node('input');checkbox.type='checkbox';checkbox.value=field;checkbox.checked=selected.has(field);
          checkbox.addEventListener('change',()=>{if(checkbox.checked)selected.add(field);else selected.delete(field);availabilityChanged();});
          label.append(checkbox,node('span',REVERT_FIELDS[field] || field));partial.append(label);
        }
        if(conflicts.length)partial.append(node('p',`保留后续修改：${conflicts.map(field=>REVERT_FIELDS[field] || field).join('、')}`,'settings-help-text'));
        const save=node('button','撤销所选部分','btn-secondary');save.type='button';save.dataset.learningMutation='partial';
        save.disabled=!mutationAllowed()||!selected.size;
        save.addEventListener('click',()=>mutate('revert',{fields:[...selected]}));partial.append(save);container.append(partial);
      }
    }
    if(state.pending?.checkedBinding){
      const end=node('button','结束原操作等待，保留草稿','btn-secondary');end.type='button';end.disabled=state.busy;
      end.addEventListener('click',()=>{
        if(state.busy||!state.pending?.checkedBinding||!confirm('已核对当前权威内容，结束原操作等待？原操作结果仍未证明；草稿保留，不会重新提交。'))return;
        state.pending=null;message('已结束等待，原操作没有重新提交。编辑前请比较当前修订。');detailSignature='';paintDetail();publish();
      });container.append(end);
    }
    for(const section of container.querySelectorAll?.('details') || [])if(opened.includes(section.dataset.learningSection))section.open=true;
    if(focused)doc.getElementById(focused)?.focus?.({preventScroll:true});
    container.scrollTop=scrollTop;
  }
  async function refresh(page=0) {
    if(state.busy)return;
    const moved=state.pending&&(state.pending.moved||sharedBinding(getView())&&!sameSharedBinding(state.pending.binding,getView()));
    if(moved&&!confirm('保存节点已变化。读取当前权威学习内容用于核对？原操作和草稿保留，不会重试。'))return;
    debug.invalidate();
    state.busy=true; message('');paintList();availabilityChanged();
    if(state.pending)state.pending.checked=false;
    const selectionVersion=state.selectionVersion;
    const selected=state.selected;
    const binding=moved?null:state.pending?.binding || null;
    try {
      const overview=await result(read('learning_list',{},binding));
      const query={limit:25,...(state.history.target?{target_id:state.history.target}:{}),...(page&&state.history.pages[page]?{before_sequence:state.history.pages[page],history_stamp:state.history.stamp}:{})};
      const history=await result(read('learning_history',query,sharedBinding(overview)));
      state.history.items=history.items;state.history.total=history.total;state.history.next=history.next_sequence;state.history.page=page;state.history.epoch=history.operation_epoch;state.history.pages[page+1]=history.next_sequence;state.history.pages.length=page+2;state.history.selected.clear();
      state.history.stamp=history.history_stamp;
      const changes=history.items.map(historyChange);
      state.receive({...overview,changes});if(state.pending)state.pending.checkedBinding=state.binding;paintList();
      if(selected&&state.selected===selected&&state.selectionVersion===selectionVersion){
        const detail=await result(read('learning_detail',{id:selected},state.binding));
        if(state.selected===selected&&state.selectionVersion===selectionVersion)state.detail=detail;
      }
      if(state.pending){
        const receipt=await result(read('learning_operation',state.pending.operation,state.pending.binding));
        if(receiptMatches(receipt,state.pending.operation)&&state.publication==='current'){const cleared=receipt.result.kind==='history_cleared'?receipt.result.removed_count:null;state.pending=null;message(cleared!=null?`已清理 ${cleared} 条既有变更记录。当前内容保留；各副本同步尚需核验。`:'已通过原回执核对，操作已完成。');}
        else {state.pending.checked=true;message('原操作回执或发布状态尚待核对；不会重复提交。');}
      }
    } catch(error){if(state.pending){state.pending.checked=true;if(error?.body?.data?.code==='shared_binding_changed')state.pending.moved=true;}state.error=error.message;state.stale=state.loaded;message(`${error.message}${state.loaded?' · 显示上次读取的内容，请重新读取后再修改。':''}`,true);} finally{state.busy=false;paintList();paintDetail();if(!state.stale)await debug.refreshOpened();}
  }
  async function open(id) {
    if(state.busy||!filterChanges(state.changes,state.filter).some(change=>change.id===id))return;
    state.select(id,null);state.detailLoading=true;message('正在读取变化详情…');paintList();paintDetail();
    const version=state.selectionVersion;
    const current=()=>state.selected===id&&state.selectionVersion===version;
    const binding=state.binding;
    try{const detail=await result(read('learning_detail',{id},binding));if(current()&&sameSharedBinding(binding,state.binding)){state.detail=detail;message('');}}
    catch(error){if(current()){state.error=error.message;state.stale=true;message(error.message,true);}}
    finally{if(current()){state.detailLoading=false;paintList();paintDetail();element('detail')?.querySelector('h4')?.focus?.();}}
  }
  async function mutate(kind, values={},binding=sharedBinding(state.detail)) {
    if(!mutationAllowed()||!sameSharedBinding(binding,state.detail))return;
    if(kind==='revert'&&!confirm(values.fields ? '仅撤销所选未冲突字段并保存新修订？后续修改会保留。' : '撤销这一项变化，并保存新的修订？后续修改会保留，版本冲突时不会覆盖。'))return;
    const id=state.selected;const operation=operationKey(state.history.epoch);
    const selectionVersion=state.selectionVersion;
    const current=state.detail.current;
    const body=kind==='review'?{operation,change_id:id}:{operation,change_id:id,expected_revision:current.revision,fields:values.fields || []};
    const action=`learning_change_${kind}`;
    let payload=body;
    state.busy=true;message('');paintDetail();
    let committed=false;
    try{
      if(kind==='revert'){
        const currentDetail=await result(read('learning_entry',{id:current.id},binding));
        if(currentDetail.entry.revision!==current.revision)throw Object.assign(new Error('当前内容已变化，请重新读取。'),{status:409});
        payload={binding:currentDetail.management_binding,request:body};
      }
      await result(write(action,payload,binding));
      committed=true;
      const detail=await result(read('learning_detail',{id},binding));
      if(state.selected===id&&state.selectionVersion===selectionVersion)state.detail=detail;
      message(kind==='review'?'已标为看过，内容状态保持不变':'已保存新的修订');
    }catch(error){
      state.stale=true;
      if(committed||sharedOutcomeUnknown(error))state.markPending(id,operation,{kind,action,payload,body,binding},committed||error?.body?.data?.outcome==='committed');
      message(error.status===409?'对象已被后续修改，当前内容保留。请重新读取比较。':state.pending?'操作结果待核对，请重新读取；不会重复提交。':error.message,true);
    }finally{state.busy=false;paintList();paintDetail();}
  }
  async function previewHistory(all=true) {
    if(state.busy||state.pending||!canWrite()||!state.loaded||state.stale)return;
    state.busy=true;
    try{
      if(all){const data=await result(read('learning_history_preview',{},state.binding));clearPreview={operation:operationKey(data.operation_epoch),selection:{mode:'all',cutoff:data.cutoff,clear_token:data.clear_token},count:data.preview_count,binding:state.binding};}
      else {const changes=state.history.items.filter(item=>state.history.selected.has(item.change.id)).map(item=>({id:item.change.id,digest:item.digest}));if(!changes.length)return;clearPreview={operation:operationKey(state.history.epoch),selection:{mode:'selected',changes},count:changes.length,binding:state.binding};}
      const host=element('clear-preview');if(host){host.hidden=false;host.replaceChildren(node('h4',all?'清理全部变更记录':'清理明确选中的记录'),node('p',`此次预览包含 ${clearPreview.count} 条${all?'，不受当前筛选或分页限制':''}。当前已学内容、来源、批次、预算和用量保留；预览之后的学习记录仍会出现。`));const commit=node('button','确认清理此次预览','btn-secondary btn-danger');commit.type='button';commit.id='notify-learning-clear-confirm';commit.addEventListener('click',clearHistory);const cancel=node('button','取消','btn-ghost');cancel.type='button';cancel.addEventListener('click',()=>{clearPreview=null;host.hidden=true;});host.append(commit,cancel);}
    }catch(error){message(error.message,true);}finally{state.busy=false;paintList();}
  }
  async function clearHistory(){
    if(!clearPreview||state.busy||state.pending||!canWrite()||!sameSharedBinding(clearPreview.binding,getView()))return;
    const captured=clearPreview;state.busy=true;
    try{const data=await result(write('learning_history_clear',{operation:captured.operation,selection:captured.selection},captured.binding));if(!receiptMatches(data.receipt,captured.operation))throw new Error('清理回执缺失，结果待核对');clearPreview=null;element('clear-preview').hidden=true;state.select(null,null);state.busy=false;await refresh();message(`已清理 ${data.receipt.result.removed_count} 条既有变更记录。当前内容保留；权威已完成，各副本尚未核验。`);}
    catch(error){if(sharedOutcomeUnknown(error))state.pending={id:null,operation:captured.operation,binding:captured.binding,request:{action:'learning_history_clear',payload:captured},checked:false,committed:error?.body?.data?.outcome==='committed'};message(state.pending?'清理结果待核对，请重新读取原操作；不会再次提交。':error.message,true);}
    finally{state.busy=false;paintList();paintDetail();publish();}
  }
  function availabilityChanged() {
    debug.availabilityChanged();
    const writable=mutationAllowed();
    for(const button of element('detail')?.querySelectorAll?.('[data-learning-mutation]') || []){
      button.disabled=!writable || button.dataset.learningMutation==='review'&&Boolean(state.detail?.change?.reviewed_at)
        || button.dataset.learningMutation==='revert'&&!state.detail?.can_revert || button.dataset.learningConflict==='true'
        || button.dataset.learningMutation==='approve'&&['user_confirmed','retracted'].includes(state.detail?.current?.value.status)
        || button.dataset.learningMutation==='reject'&&['disabled','retracted'].includes(state.detail?.current?.value.status)
        || button.dataset.learningMutation==='partial'&&!state.revertSelections.get(state.selected)?.size;
    }
    const hint=element('detail')?.querySelector?.('[data-learning-access]');if(hint)hint.textContent=canWrite()?'':writeHint();
    const resume=element('detail')?.querySelector?.('[data-learning-resume]');if(resume)resume.disabled=!canWrite()||state.busy||Boolean(state.pending?.committed);
  }
  function wire() {
    element('refresh')?.addEventListener('click',()=>refresh());
    element('history-prev')?.addEventListener('click',()=>refresh(state.history.page-1));
    element('history-next')?.addEventListener('click',()=>refresh(state.history.page+1));
    element('history-reset')?.addEventListener('click',()=>{state.history.target=null;refresh();});
    element('history-select')?.addEventListener('click',()=>{state.history.selected=new Set(state.history.selected.size?[]:filterChanges(state.changes,state.filter).map(change=>change.id));paintList();});
    element('clear-selected')?.addEventListener('click',()=>previewHistory(false));
    element('clear-all')?.addEventListener('click',()=>previewHistory(true));
    element('candidates')?.addEventListener('click',()=>openContent({status:'candidate'},doc));
    element('show-batches')?.addEventListener('click',()=>{const host=element('batches')?.closest('details');if(host)host.open=true;element('batches')?.scrollIntoView?.({block:'nearest'});});
    doc.addEventListener?.('bilistream:open-learning-history',event=>{state.history.target=event.detail?.targetId || null;revealNotifyTarget('notify-learning-panel',{focus:true,doc});refresh();});
    if(element('panel')&&!element('filter-summary')){
      const summary=node('p',null,'settings-help-text');summary.id='notify-learning-filter-summary';
      const clear=node('button','清除筛选','btn-secondary compact-btn');clear.id='notify-learning-filter-clear';clear.type='button';
      const host=element('query')?.parentElement || element('panel');host.append(summary,clear);
    }
    element('filter-clear')?.addEventListener('click',()=>{state.filter={};state.selectionVersion++;state.detailLoading=false;for(const field of ['kind','state','query'])if(element(field))element(field).value='';paintList();paintDetail();});
    for(const field of ['kind','state','query'])element(field)?.addEventListener(field==='query'?'input':'change',()=>changeFilter(field,element(field).value));
    for(const button of doc.querySelectorAll?.('[data-learning-review]') || [])button.addEventListener('click',()=>{
      const kind=button.dataset.learningReview;
      if(kind&&Object.hasOwn(LEARNING_KINDS,kind)){changeFilter('kind',kind);if(element('kind'))element('kind').value=kind;}
      revealNotifyTarget('notify-learning-panel',{focus:true,doc});
      if(!state.loaded)refresh();
    });
    doc.addEventListener?.('bilistream:notify-page-change',event=>{
      if(event.detail?.page==='assistants/learning'){if(!state.loaded)refresh();else debug.refreshOpened();}
      else {state.selectionVersion++;state.detailLoading=false;debug.invalidate();}
    });
    element('panel')?.addEventListener('toggle',()=>{if(element('panel').open){if(!state.loaded)refresh();else debug.refreshOpened();}else{state.selectionVersion++;state.detailLoading=false;debug.invalidate();}});
    paintList();paintDetail();
  }
  return {wire,refresh,open,close:closeDetail,changeFilter,state,availabilityChanged,previewHistory,clearHistory};
}
