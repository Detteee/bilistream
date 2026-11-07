import { sharedRead, sharedWrite, sharedBinding, sameSharedBinding, sharedOutcomeUnknown } from './notify-shared.js';
import { activateLlmTab } from './notify-llm-tabs.js';
import { revealNotifyTarget } from './notify-navigation.js';
import { publishNotifyScope } from './notify-scope-status.js';
import { formatUtc8 } from './notify-state.js';

export const LEARNING_KINDS = { knowledge:'知识', glossary:'术语与梗', episode:'事件记忆', member_note:'成员备注', style:'表达风格', character_association:'角色关联', admin_rule:'管理员约束' };
const AUTHORS = { learning:'AI 整理', operator:'人工编辑', administrator:'管理员纠正' };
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
    && (!term || `${change.topic} ${change.predicate} ${change.context}`.toLowerCase().includes(term)));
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

export function batchLine(batch) {
  const usage=batch.usage || {};
  const count=key=>Number.isSafeInteger(usage[key]) ? usage[key] : '未知';
  const results=batch.results || [];
  const applied=results.filter(result=>['applied','unchanged'].includes(result.status)).length;
  const conflicts=results.filter(result=>result.status==='conflict').length;
  const rejected=results.filter(result=>result.status==='rejected').length;
  const outcome=batch.usage_complete&&usage.model_attempts>0&&usage.processed===0&&!results.length?'整理未完成，没有有效结果':batch.usage_complete&&usage.processed>0&&!results.length?'本次无新增':batch.finished_at?'处理结束':'处理中';
  return `${formatUtc8(batch.at)} · ${outcome} · 已完成 ${applied} / 冲突 ${conflicts} / 作废 ${rejected} · 收到 ${count('received')} / 保留 ${count('retained')} / 处理 ${count('processed')} / 丢失 ${count('lost')} · 模型 ${count('model_attempts')} 次 / 搜索 ${count('search_requests')} 次 / 读页 ${count('page_requests')} 次 / 缓存 ${count('cache_hits')} 次${batch.usage_complete!==true?' · 用量尚未完成核对':''}`;
}

export function batchUsageTarget(batch, now = Math.floor(Date.now() / 1000)) {
  const batchId = batch?.usage_batch_id;
  if (typeof batchId !== 'string' || !/^[A-Za-z0-9_-]{1,128}$/.test(batchId)) return null;
  if (!Number.isSafeInteger(now) || now < 0 || !Number.isSafeInteger(batch.at) || batch.at < 0 || batch.at > now) return null;
  const to = now + 1;
  return { batchId, from: Math.max(batch.at, to - 90 * 86400), to, scope: 'cluster' };
}

export function pendingCompleted(pending, detail, changes) {
  if (!pending?.request || detail?.change?.id !== pending.id || !sameSharedBinding(pending.binding,detail)) return false;
  const {kind,body}=pending.request;
  if (kind==='review') return Boolean(detail.change.reviewed_at);
  if (kind==='revert') return changes.some(change=>change.reverts===pending.id);
  return detail.current?.revision===body.expected_revision+1
    && ['text','context','status'].every(field=>detail.current.value[field]===body[field]);
}

export function createReviewState() {
  return {
    changes:[], batches:[], corrections:[], diagnostics:[], diagnosticsScope:null, publication:'unknown', selected:null, detail:null, filter:{}, busy:false, pending:null, drafts:new Map(), revertSelections:new Map(),
    loaded:false, stale:false, error:'', detailLoading:false, selectionVersion:0, updatedAt:null, binding:null,
    receive(data) { this.binding=sharedBinding(data); this.changes=data.changes || []; this.batches=data.batches || []; this.corrections=data.corrections || []; this.diagnosticsScope=data.diagnostics_scope; this.diagnostics=data.diagnostics_scope==='current_process'&&Array.isArray(data.diagnostics)?data.diagnostics.slice(0,32):[]; this.publication=data.publication || 'unknown'; this.loaded=true; this.stale=false; this.error=''; this.updatedAt=Math.floor(Date.now()/1000); },
    select(id, detail) { this.selectionVersion++; this.selected=id; this.detail=detail; this.detailLoading=false; },
    mutationAllowed(writable) { return writable && this.loaded && !this.stale && !this.detailLoading && !this.busy && !this.pending; },
    markPending(id, operation, request, committed=false) { this.pending={id,operation,request,binding:request?.binding || this.binding,committed,checked:false}; },
    editDraft(entry,binding=this.binding) {
      const held=this.drafts.get(entry.id);
      if(held?.dirty)return held;
      const draft={expected_revision:entry.revision,text:entry.value.text,context:entry.value.context,status:entry.value.status,binding:sharedBinding(binding),dirty:false};
      this.drafts.set(entry.id,draft);return draft;
    },
  };
}

export function createLearningReview({ doc=document, read=sharedRead, write=sharedWrite, getView=()=>null, canWrite=()=>false, writeHint=()=>'', confirm=text=>window.confirm(text) }={}) {
  const state=createReviewState();
  const rowNodes=new Map();
  let detailSignature='';
  const element=id=>doc.getElementById(`notify-learning-${id}`);
  const node=(tag,text,className)=>{ const value=doc.createElement(tag); if(text!=null)value.textContent=text; if(className)value.className=className; return value; };
  const message=(text,failed=false)=>{ if(element('message')) { element('message').textContent=text; element('message').classList.toggle('is-invalid',failed); } };
  const result=async promise=>{ const response=await promise; if(!response?.success)throw new Error(response?.message || '操作未完成'); return response.data; };
  const mutationAllowed=()=>state.mutationAllowed(canWrite())&&sameSharedBinding(state.binding,state.detail);
  function publish() {
    const drafts=[...state.drafts.values()].filter(draft=>draft.dirty);
    publishNotifyScope({id:'learning',label:'学习内容',target:'notify-learning-panel',state:state.pending?'pending':drafts.length?'dirty':'clean',detail:state.pending?'保留原操作，重新读取核对；不会自动重放。':drafts.length?`${drafts.length} 项编辑草稿` : ''},doc);
  }
  function closeDetail() {
    const selected=state.selected;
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
    const buttons=rows.map(change=>{
      let button=rowNodes.get(change.id);
      if(!button){button=node('button',null,'notify-learning-row');button.type='button';button.id=`notify-learning-change-${change.id}`;button.addEventListener('click',()=>open(change.id));rowNodes.set(change.id,button);}
      button.setAttribute('aria-pressed',String(change.id===state.selected));
      const signature=JSON.stringify(change);
      if(button.dataset.signature!==signature)button.replaceChildren(node('strong',change.topic || '学习变化'),node('span',`${change.kind==='style'&&change.predicate==='expression_sample'?'表达样本':LEARNING_KINDS[change.kind] || change.kind} · ${AUTHORS[change.author] || change.author}`),
        node('small',`${formatUtc8(change.at)} · ${change.reviewed_at ? '已看' : '未看'} · 当次：${LEARNING_STATUS[change.status] || change.status}${change.reverts ? change.revert_fields?.length ? ' · 部分撤销' : ' · 撤销修订' : ''}`));
      button.dataset.signature=signature;
      return button;
    });
    if(list){const old=[...list.children];if(old.length!==buttons.length||old.some((button,index)=>button!==buttons[index]))list.replaceChildren(...buttons);list.scrollTop=scrollTop;}
    if(focused)doc.getElementById(focused)?.focus?.({preventScroll:true});
    for(const id of rowNodes.keys())if(!state.changes.some(change=>change.id===id))rowNodes.delete(id);
    if(element('empty')){
      element('empty').hidden=rows.length>0;
      element('empty').textContent=!state.loaded?state.busy?'正在读取最近学习变化…':state.error?'学习记录读取失败，请重新读取。':'尚未读取学习记录。':!state.changes.length?'本次读取的最近记录中没有学习变化。':'最近 100 条变化中没有匹配项，可清除筛选。';
    }
    const unread=state.changes.filter(change=>!change.reviewed_at).length;
    const summary=state.loaded?`${state.stale?'上次读取：':''}最近 ${state.changes.length} 项变更 · 发布：${state.publication==='current'?'本机已发布':state.publication==='pending'?'已保存，待发布':'待核对'} · 阅读：${unread} 项未看${state.updatedAt?` · ${formatUtc8(state.updatedAt)}`:''}${state.stale?' · 内容陈旧，重新读取成功前不能修改':''}`:state.busy?'正在读取最近学习…':state.error?'读取失败，学习状态未知':'尚未读取学习记录';
    if(element('summary'))element('summary').textContent=summary;
    if(element('overview'))element('overview').textContent=summary;
    const overview=doc.getElementById('notify-overview-learning-state');if(overview)overview.textContent=summary;
    const filters=[state.filter.kind?`类型：${LEARNING_KINDS[state.filter.kind] || state.filter.kind}`:'',state.filter.state?`状态：${{read:'已看',unread:'未看'}[state.filter.state] || LEARNING_STATUS[state.filter.state] || state.filter.state}`:'',state.filter.query?`关键词：${state.filter.query}`:''].filter(Boolean);
    if(element('filter-summary'))element('filter-summary').textContent=`最近 100 条变化 / 20 个批次 · 已读摘要本地筛选${state.loaded?` · 匹配 ${rows.length} 条`:''}${filters.length?` · ${filters.join('；')}`:''}`;
    if(element('filter-clear'))element('filter-clear').hidden=!filters.length;
    const batches=state.batches.slice(0,20);
    element('batches')?.replaceChildren(...batches.map(batch=>{
      const row=node('div');
      row.append(node('p',batchLine(batch),'settings-help-text'));
      const reasons=[...new Set((batch.results || []).filter(result=>result.status==='rejected').map(result=>LEARNING_REASONS[result.reason] || '该步骤未采用'))];
      if(reasons.length)row.append(node('p',`已保存的步骤结果：${reasons.join('；')}`,'settings-help-text'));
      const target=batchUsageTarget(batch);
      if(target){
        const action=node('button','查看 Token 用量','btn-secondary compact-btn');action.type='button';
        action.dataset.learningUsage=target.batchId;
        action.dataset.learningBatch=batch.id;
        action.addEventListener('click',()=>{
          const detail=batchUsageTarget(batch);
          if(detail)doc.dispatchEvent(new CustomEvent('bilistream:open-ai-usage',{detail}));
        });
        row.append(action);
        if(target.from>batch.at)row.append(node('p','仅查看最近 90 天的本批次记录，更早用量不在本次范围内。','settings-help-text'));
      }else row.append(node('p',batch.usage_batch_id?'批次时间或统计标识不可用。':'此记录未关联 Token 统计。','settings-help-text'));
      return row;
    }));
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
    const signature=JSON.stringify([detail,state.selected,state.busy,state.detailLoading,state.stale,state.pending,canWrite()]);
    if(detailSignature===signature){availabilityChanged();return;}
    detailSignature=signature;
    const focused=container.contains?.(doc.activeElement)?doc.activeElement?.id:null;
    const scrollTop=container.scrollTop;
    const opened=[...(container.querySelectorAll?.('details[open]') || [])].map(section=>section.dataset.learningSection);
    container.hidden=!detail;
    if(!detail){ container.replaceChildren(); return; }
    const change=detail.change;
    const heading=node('h4',change.after.value.topic); heading.tabIndex=-1;
    const metadata=node('p',`${LEARNING_KINDS[change.after.value.kind]} · ${AUTHORS[change.author]} · 修订 ${change.before?.revision || 0} → ${change.after.revision} · ${audienceLabel(change.after.value.audience)}`,'settings-help-text');
    const currentStatus=node('p',detail.current ? `当前修订 ${detail.current.revision} · ${LEARNING_STATUS[detail.current.value.status] || detail.current.value.status} · ${audienceLabel(detail.current.value.audience)}` : '当前对象已不存在','settings-help-text');
    const diff=node('div',null,'notify-learning-diff');
    for(const row of changeDiff(changeText(change.before),changeText(change.after))){
      const prefix={removed:'− 删除 ',added:'+ 新增 ',same:'  '}[row.kind];
      diff.append(node('pre',prefix+row.text,`notify-learning-diff-${row.kind}`));
    }
    const sources=node('details'); sources.append(node('summary',`来源证据（${detail.evidence?.length || 0}）`));
    for(const evidence of detail.evidence || []){
      const row=node('div',null,'notify-learning-source');
      row.append(node('p',`${evidence.label || evidence.source?.kind || '来源'} · 收录于 ${formatUtc8(evidence.observed_at)}${evidence.occurred_at ? ` · 发生于 ${formatUtc8(evidence.occurred_at)}` : ' · 原始发生时间未记录'}`,'settings-help-text'),node('blockquote',evidence.excerpt));
      if(evidence.query)row.append(node('p',`检索：${evidence.query}${evidence.provider ? ` · ${evidence.provider}` : ''} · ${evidence.page ? '页面正文' : '搜索摘要'}`,'settings-help-text'));
      const url=evidence.url || evidence.source?.url;
      if(url){try{const parsed=new URL(url);if(['http:','https:'].includes(parsed.protocol)&&!parsed.username&&!parsed.password){const link=node('a','打开原始来源');link.href=url;link.target='_blank';link.rel='noopener noreferrer';row.append(link);}}catch{}}
      sources.append(row);
    }
    const actions=node('div',null,'notify-llm-actions');
    const close=node('button','关闭详情','btn-ghost');close.type='button';close.addEventListener('click',closeDetail);
    const review=node('button',change.reviewed_at?'已看过':'标为已看','btn-secondary');review.type='button';
    review.dataset.learningMutation='review';
    review.disabled=!mutationAllowed()||Boolean(change.reviewed_at);
    review.addEventListener('click',()=>mutate('review'));
    const revert=node('button','撤销此项','btn-ghost btn-danger');revert.type='button';
    revert.dataset.learningMutation='revert';
    revert.disabled=!mutationAllowed()||!detail.can_revert;
    revert.addEventListener('click',()=>mutate('revert'));
    actions.append(review,revert,close);
    const hint=node('p',canWrite() ? '' : writeHint(),'settings-help-text');hint.dataset.learningAccess='';
    container.replaceChildren(heading,metadata,currentStatus,diff,sources,actions,hint);
    sources.dataset.learningSection='evidence';
    if(change.reverts)container.append(node('p',change.revert_fields?.length ? `部分撤销：${change.revert_fields.map(field=>REVERT_FIELDS[field] || field).join('、')}` : '此修订撤销了一次先前变化','settings-help-text'));
    if(!detail.can_revert){
      const current=node('details'); current.open=true; current.append(node('summary',detail.current ? '当前对象已变化，保留后续修改' : '对象已删除或历史不可恢复'),node('pre',changeText(detail.current),'notify-learning-current'));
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
    const sampleType=change.after.value.kind==='style'&&change.after.value.predicate==='expression_sample';
    if(sampleType&&detail.current){
      const value=detail.current.value;const sample=expressionSample(value);
      const section=node('section',null,'notify-learning-expression');
      section.append(node('h4','表达样本'),node('p',audienceLabel(value.audience),'settings-help-text'));
      if(sample){
        section.append(node('strong','场景'),node('blockquote',sample.cue),node('strong','回应'),node('blockquote',sample.response),
          node('p','批准后仅在此互动范围作为表达参考；来源原句保持不变。','settings-help-text'));
        for(const [status,label,action] of [['user_confirmed','批准此样本','approve'],['disabled','拒绝 / 停用','reject']]){
          const button=node('button',label,'btn-secondary');button.type='button';button.dataset.learningMutation=action;
          button.disabled=!mutationAllowed()||value.status===status||value.status==='retracted';
          button.addEventListener('click',()=>mutate('edit',{expected_revision:detail.current.revision,text:value.text,context:value.context,status}));section.append(button);
        }
      }else section.append(node('p','样本格式无效，请重新读取或撤销此项。','settings-help-text'));
      container.append(section);
    }
    if(!sampleType&&!['episode','member_note','admin_rule','character_association'].includes(change.after.value.kind)&&detail.current){
      const draft=state.editDraft(detail.current,sharedBinding(detail));const conflict=draft.expected_revision!==detail.current.revision||!sameSharedBinding(draft.binding,detail);
      const edit=node('details');edit.dataset.learningSection='edit';edit.append(node('summary','编辑当前内容 / 停用'));
      edit.open=draft.dirty;
      const text=node('textarea');text.rows=5;text.value=draft.text;text.setAttribute('aria-label','当前学习内容');
      const context=node('textarea');context.rows=2;context.value=draft.context;context.setAttribute('aria-label','适用语境');
      const status=node('select');status.setAttribute('aria-label','内容状态');
      for(const [value,label] of Object.entries(LEARNING_STATUS)){if(value==='public_source'&&draft.status!=='public_source')continue;const option=node('option',label);option.value=value;status.append(option);}status.value=draft.status;
      for(const [field,input,event] of [['text',text,'input'],['context',context,'input'],['status',status,'change']]){input.id=`notify-learning-edit-${field}`;input.addEventListener(event,()=>{draft[field]=input.value;draft.dirty=true;draftNotice.hidden=false;discard.hidden=false;publish();});}
      const save=node('button','保存当前修订','btn-primary');save.type='button';save.disabled=!mutationAllowed()||conflict;
      save.dataset.learningMutation='edit';
      save.dataset.learningConflict=String(conflict);
      save.addEventListener('click',()=>{
        if(draft.status==='public_source'&&(draft.text!==detail.current.value.text||draft.context!==detail.current.value.context)){message('修改正文或语境后，请选择与当前依据相符的内容状态。',true);return;}
        mutate('edit',{expected_revision:draft.expected_revision,text:draft.text,context:draft.context,status:draft.status},draft.binding);
      });
      edit.append(text,context,status,save);container.append(edit);
      const draftNotice=node('p',conflict?`草稿的保存节点或修订已变化（原修订 ${draft.expected_revision}，当前 ${detail.current.revision}）。当前草稿保留，可先比较再重新编辑。`:`未保存草稿 · 基于修订 ${draft.expected_revision}`,'settings-help-text');
      draftNotice.hidden=!draft.dirty;
      const discard=node('button','放弃草稿并载入当前内容','btn-secondary');discard.type='button';discard.disabled=state.busy;discard.hidden=!draft.dirty;
      discard.addEventListener('click',()=>{if(confirm('放弃此项未保存的内容，并载入刚读取的服务器修订？')){state.drafts.delete(detail.current.id);detailSignature='';paintDetail();publish();}});edit.append(draftNotice,discard);
    }
    if(state.pending?.checked && !state.pending.committed && state.pending.request){
      const resume=node('button','重试原操作','btn-secondary');resume.type='button';resume.disabled=!canWrite()||state.busy;
      resume.dataset.learningResume='';
      resume.addEventListener('click',resumePending);container.append(resume);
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
  async function refresh() {
    if(state.busy)return;
    const moved=state.pending&&(state.pending.moved||sharedBinding(getView())&&!sameSharedBinding(state.pending.binding,getView()));
    if(moved&&!confirm('保存节点已变化。读取当前权威学习内容用于核对？原操作和草稿保留，不会重试。'))return;
    state.busy=true; message('');paintList();availabilityChanged();
    if(state.pending)state.pending.checked=false;
    const selectionVersion=state.selectionVersion;
    const selected=state.selected;
    const binding=moved?null:state.pending?.binding || null;
    try { state.receive(await result(read('learning_list',{},binding)));if(state.pending)state.pending.checkedBinding=state.binding;paintList();
      if(selected&&state.selected===selected&&state.selectionVersion===selectionVersion){
        const detail=await result(read('learning_detail',{id:selected},state.binding));
        if(state.selected===selected&&state.selectionVersion===selectionVersion)state.detail=detail;
      }
      if(state.pending){
        const pendingDetail=state.selected===state.pending.id ? state.detail : await result(read('learning_detail',{id:state.pending.id},state.binding));
        const completed=pendingCompleted(state.pending,pendingDetail,state.changes);
        if(completed&&state.publication==='current'){state.pending=null;message('已核对当前修订，操作已完成。');}
        else {state.pending.checked=true;message(state.pending.committed ? '操作已保存，发布或当前内容仍待核对。请稍后重新读取；不会重复提交。' : '已重新读取，原操作结果尚未确认。可核对后使用同一操作标识重试。');}
      }
    } catch(error){if(state.pending&&error?.body?.data?.code==='shared_binding_changed')state.pending.moved=true;state.error=error.message;state.stale=state.loaded;message(`${error.message}${state.loaded?' · 显示上次读取的内容，请重新读取后再修改。':''}`,true);} finally{state.busy=false;paintList();paintDetail();}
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
    const id=state.selected;const operation=globalThis.crypto?.randomUUID?.() || `op_${Date.now()}_${Math.random().toString(36).slice(2)}`;
    const selectionVersion=state.selectionVersion;
    const current=state.detail.current;
    const body=kind==='review'?undefined:{expected_revision:current.revision,operation_id:operation,...values};
    const action=`learning_${kind}`;
    const payload={id:kind==='edit'?current.id:id,...(body?{body}:{})};
    state.busy=true;message('');paintDetail();
    let committed=false;
    try{
      await result(write(action,payload,binding));
      committed=true;
      if(kind==='edit')state.drafts.delete(current.id);
      state.receive(await result(read('learning_list',{},binding)));const detail=await result(read('learning_detail',{id},binding));
      if(state.selected===id&&state.selectionVersion===selectionVersion)state.detail=detail;
      message(kind==='review'?'已标为看过，内容状态保持不变':'已保存新的修订');
    }catch(error){
      state.stale=true;
      if(committed||sharedOutcomeUnknown(error))state.markPending(id,operation,{kind,action,payload,body,binding},committed||error?.body?.data?.outcome==='committed');
      message(error.status===409?'对象已被后续修改，当前内容保留。请重新读取比较。':state.pending?'操作结果待核对，请重新读取；不会重复提交。':error.message,true);
    }finally{state.busy=false;paintList();paintDetail();}
  }
  async function resumePending() {
    const pending=state.pending;
    if(!pending?.checked || pending.committed || !pending.request || !canWrite() || state.busy || state.stale || !sameSharedBinding(pending.binding,state.binding))return;
    state.busy=true;message('');
    try{const {action,payload}=pending.request;await result(write(action,payload,pending.binding));pending.committed=true;}
    catch(error){if(error?.body?.data?.outcome==='committed')pending.committed=true;message(error.message,true);}finally{state.busy=false;await refresh();}
  }
  function availabilityChanged() {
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
    element('refresh')?.addEventListener('click',refresh);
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
      if(!revealNotifyTarget('notify-learning-panel',{focus:true,doc}))activateLlmTab('memory');
      if(!state.loaded)refresh();
    });
    doc.addEventListener?.('bilistream:notify-page-change',event=>{
      if(event.detail?.page==='assistants/learning'){if(!state.loaded)refresh();}
      else {state.selectionVersion++;state.detailLoading=false;}
    });
    element('panel')?.addEventListener('toggle',()=>{if(element('panel').open){if(!state.loaded)refresh();}else{state.selectionVersion++;state.detailLoading=false;}});
    paintList();paintDetail();
  }
  return {wire,refresh,open,close:closeDetail,changeFilter,state,availabilityChanged};
}
