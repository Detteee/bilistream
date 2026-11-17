import { sharedRead, sharedWrite, sharedBinding, sameSharedBinding, sharedOutcomeUnknown } from './notify-shared.js';
import { contentAudience, operationKey, receiptMatches } from './notify-assistant-common.js';
import { publishNotifyScope } from './notify-scope-status.js';

export const RULE_KINDS = {instruction:'行为规则',forbidden_literal:'禁用原文'};
const sameAudience = (left,right) => JSON.stringify(left) === JSON.stringify(right);
export function validRule(rule) {
  return rule && typeof rule.id === 'string' && rule.id && Number.isSafeInteger(rule.revision) && rule.revision > 0
    && RULE_KINDS[rule.kind] && typeof rule.text === 'string' && typeof rule.enabled === 'boolean' && rule.audience;
}

export function createRulesEditor({doc=document,getView=()=>null,canWrite=()=>false,read=sharedRead,write=sharedWrite,
  confirm=text=>window.confirm(text)}={}) {
  const state={items:[],scopes:[],loaded:false,loading:false,busy:false,stale:false,binding:null,epoch:0,draft:null,pending:null};
  let sequence=0;let listSignature='';
  const el=id=>doc.getElementById(`notify-rule-${id}`);
  const node=(tag,text,css)=>{const item=doc.createElement(tag);if(text!=null)item.textContent=text;if(css)item.className=css;return item;};
  const message=(text,error=false)=>{if(el('message')){el('message').textContent=text;el('message').classList.toggle('is-invalid',error);}};
  const writable=()=>state.loaded&&!state.loading&&!state.busy&&!state.stale&&!state.pending&&canWrite()&&sameSharedBinding(state.binding,getView());
  function button(label,callback,css='btn-ghost compact-btn') {
    const item=node('button',label,css);item.type='button';item.addEventListener('click',callback);return item;
  }
  function paint() {
    if(!el('panel'))return;
    const signature=JSON.stringify([state.items,state.scopes,writable()]);
    if(signature!==listSignature){
      listSignature=signature;
      const focused=el('list').contains?.(doc.activeElement)?doc.activeElement?.id:null;
      el('list').replaceChildren(...state.items.map(rule=>{
      const row=node('article',null,'notify-rule-row');
      const copy=node('div');copy.append(node('strong',RULE_KINDS[rule.kind]),node('p',rule.text,'notify-learned-text'),
        node('small',`${rule.enabled?'使用中':'已停用'} · ${state.scopes.find(scope=>sameAudience(scope.audience,rule.audience))?.label||contentAudience(rule.audience)}${rule.available===false?' · 范围已失效':''}`));
      const actions=node('div',null,'notify-content-actions');
      const edit=button('编辑',()=>begin(rule));edit.disabled=!writable()||rule.available===false;
      const remove=button('删除',()=>removeRule(rule),'btn-ghost btn-danger compact-btn');remove.disabled=!writable();
      edit.id=`notify-rule-edit-${rule.id}`;remove.id=`notify-rule-delete-${rule.id}`;
      actions.append(edit,remove);row.append(copy,actions);return row;
      }));
      if(focused)(doc.getElementById(focused)||el('refresh'))?.focus?.({preventScroll:true});
    }
    el('empty').hidden=state.items.length>0;
    el('empty').textContent=state.loading?'正在读取规则…':!state.loaded?'读取后可管理明确的行为规则。':state.stale?'规则暂不可读取，已有草稿保留。':'还没有明确规则。添加后立即按所选范围生效。';
    el('new').disabled=!writable();el('refresh').disabled=state.busy;
    el('editor').hidden=!state.draft;
    for(const id of ['text','kind','scope','enabled','save'])el(id).disabled=!writable()||Boolean(state.draft?.conflict);
    el('cancel').disabled=state.busy||Boolean(state.pending);
    el('conflict').hidden=!state.draft?.conflict;
    el('recover').hidden=!state.pending;el('recover').disabled=state.busy;
    el('end-wait').hidden=!state.pending?.checked;el('end-wait').disabled=state.busy;
    el('panel').setAttribute('aria-busy',String(state.loading||state.busy));
    publishNotifyScope({id:'assistant-rules',label:'明确规则',target:'notify-rule-panel',
      state:state.pending?'pending':state.draft?.conflict?'conflict':state.draft?.dirty?'dirty':state.loaded?'clean':'unloaded',
      detail:state.pending?'保存结果待核对，原操作不会重发。':''},doc);
  }
  function paintScopes() {
    const selected=state.draft?.audience;
    const scopes=[{label:'请选择适用范围',audience:null},...state.scopes];
    if(selected&&!scopes.some(scope=>sameAudience(scope.audience,selected)))scopes.push({label:'原范围当前不可用',audience:selected});
    el('scope')?.replaceChildren(...scopes.map(scope=>{const option=node('option',scope.label);option.value=scope.audience?JSON.stringify(scope.audience):'';return option;}));
    if(el('scope'))el('scope').value=selected?JSON.stringify(selected):'';
  }
  function begin(rule=null) {
    if(!writable()||rule?.available===false||state.draft?.dirty&&!confirm('放弃当前规则的未保存改动？'))return;
    state.draft={id:rule?.id||'',revision:rule?.revision||0,audience:rule?.audience||null,kind:rule?.kind||'instruction',
      text:rule?.text||'',enabled:rule?.enabled!==false,binding:state.binding,dirty:false,conflict:false};
    el('heading').textContent=rule?'编辑规则':'添加规则';el('text').value=state.draft.text;el('kind').value=state.draft.kind;el('enabled').checked=state.draft.enabled;
    message('');paintScopes();paint();el('text').focus?.();
  }
  function close() {
    if(state.busy||state.pending||state.draft?.dirty&&!confirm('放弃这条规则的未保存改动？'))return;
    const id=state.draft?.id;state.draft=null;paint();
    (doc.getElementById(`notify-rule-edit-${id}`)||el('new'))?.focus?.({preventScroll:true});
  }
  async function refresh() {
    if(state.busy)return;
    const version=++sequence;const authority=sharedBinding(getView());state.loading=true;message('');paint();
    try {
      const response=await read('rules',{});if(version!==sequence||!sameSharedBinding(authority,getView()))return;
      const data=response?.data;
      if(!response?.success||!data||!Array.isArray(data.items)||!data.items.every(validRule)||!Array.isArray(data.scopes)||!Number.isSafeInteger(data.operation_epoch)||data.operation_epoch<1)throw new Error(response?.message||'规则响应不完整。');
      state.items=data.items;state.scopes=data.scopes.filter(scope=>typeof scope.label==='string'&&scope.audience);state.epoch=data.operation_epoch;
      state.binding=sharedBinding(response);state.loaded=true;state.stale=false;
      if(state.draft)state.draft.conflict=!sameSharedBinding(state.draft.binding,state.binding)||Boolean(state.draft.id&&state.items.find(rule=>rule.id===state.draft.id)?.revision!==state.draft.revision);
      paintScopes();
    } catch(error) {if(version===sequence){state.stale=true;message(error.message,true);}}
    finally {if(version===sequence){state.loading=false;paint();}}
  }
  async function send(operation,payload) {
    const binding=state.draft?.binding||state.binding;state.busy=true;message('正在保存规则…');paint();
    try {
      const response=await write(operation,payload,binding);
      if(!response?.success||!receiptMatches(response.data?.receipt,payload.operation)||!sameSharedBinding(binding,getView()))throw Object.assign(new Error('保存结果待核对。'),{outcomeUncertain:true});
      state.draft=null;state.busy=false;await refresh();message(operation==='rule_delete'?'规则已删除。':'规则已保存。');
    } catch(error) {
      if(sharedOutcomeUnknown(error))state.pending={operation:payload.operation,binding,payload,checked:false};
      else if(error.status===409&&state.draft)state.draft.conflict=true;
      message(state.pending?'保存结果待核对。核对原回执后继续；不会重复提交。':error.message,true);
    } finally {state.busy=false;paint();}
  }
  async function save() {
    const draft=state.draft;if(!writable()||!draft||draft.conflict)return;
    if(!draft.text.trim()||new TextEncoder().encode(draft.text).length>8192){message('请填写规则，最多 8192 字节。',true);el('text').focus?.();return;}
    if(!state.scopes.some(scope=>sameAudience(scope.audience,draft.audience))){message('请选择当前可用的适用范围。',true);el('scope').focus?.();return;}
    await send('rule_save',{operation:operationKey(state.epoch),id:draft.id,expected_revision:draft.revision,audience:draft.audience,kind:draft.kind,text:draft.text,enabled:draft.enabled});
  }
  async function removeRule(rule) {
    if(!writable()||!confirm(`删除这条${RULE_KINDS[rule.kind]}？`))return;
    if(state.draft?.dirty&&!confirm('删除规则会结束当前未保存编辑，继续？'))return;
    await send('rule_delete',{operation:operationKey(state.epoch),id:rule.id,expected_revision:rule.revision});
  }
  async function recover() {
    const pending=state.pending;if(!pending||state.busy)return;state.busy=true;paint();
    try {
      const response=await read('rule_operation',pending.operation,pending.binding);
      if(!response?.success||!receiptMatches(response.data?.receipt,pending.operation))throw new Error('原操作回执尚未确认。');
      state.pending=null;state.draft=null;state.busy=false;await refresh();message('已通过原回执确认保存，没有重复提交。');
    } catch(error) {pending.checked=true;message(`原操作结果仍未确认：${error.message}`,true);}
    finally {state.busy=false;paint();}
  }
  function availabilityChanged() {
    if(state.binding&&!sameSharedBinding(state.binding,getView())){sequence++;state.loading=false;state.stale=true;if(state.draft)state.draft.conflict=true;message('保存节点已变化。原草稿保留，请重新读取。');}
    paint();
  }
  function wire() {
    if(!el('panel'))return;
    el('new').addEventListener('click',()=>begin());el('refresh').addEventListener('click',refresh);el('save').addEventListener('click',save);el('cancel').addEventListener('click',close);el('recover').addEventListener('click',recover);
    for(const id of ['text','kind','scope','enabled'])el(id).addEventListener(id==='text'?'input':'change',()=>{
      if(!state.draft)return;state.draft[id==='scope'?'audience':id]=id==='enabled'?el(id).checked:id==='scope'?(el(id).value?JSON.parse(el(id).value):null):el(id).value;state.draft.dirty=true;message('');paint();
    });
    el('end-wait').addEventListener('click',()=>{if(state.pending?.checked&&confirm('结束等待并保留原操作记录？这不证明保存失败，不会重发。')){state.lastUnresolved=state.pending;state.pending=null;state.stale=true;message('原操作未重发。请重新读取并核对当前规则。');paint();}});
    doc.addEventListener('bilistream:notify-page-change',event=>{if(event.detail?.page==='resources/persona'&&!state.loaded&&!state.loading)refresh();});paint();
  }
  return {state,wire,refresh,begin,close,save,removeRule,recover,availabilityChanged};
}
