import { sharedRead, sharedWrite, sharedBinding, sameSharedBinding, sharedOutcomeUnknown } from './notify-shared.js';
import { activateNotifyPage } from './notify-navigation.js';
import { publishNotifyScope } from './notify-scope-status.js';
import { operationKey, receiptMatches } from './notify-assistant-common.js';
import { learnedEvidence, learnedReplacement, learnedHistory, replacementReady, learnedSourceRecord } from './notify-learned-detail.js';
import { LEARNED_FIELDS, LEARNED_KINDS, LEARNED_STATES, learnedItem, learnedTitle, learnedText, learnedAudience,
  learnedContentProblem, emptyLearnedContent, learnedDeadlineInput, learnedDeadlineLabel, learnedExpired, learnedMarkdown,
  learnedQuery, parseLearnedDeadline, learnedChatFact, learnedSourceReady, learnedSourceWindow } from './notify-learned-model.js';

export function openLearned(detail={},doc=document) {
  const EventType=doc.defaultView?.CustomEvent || globalThis.CustomEvent;
  if(EventType)doc.dispatchEvent(new EventType('bilistream:open-learned',{detail}));
}

export function createLearnedBrowser({doc=document,prefix='notify-learned',kind='fact',getView=()=>null,canWrite=()=>false,
  read=sharedRead,write=sharedWrite,confirm=text=>window.confirm(text),copy=text=>navigator.clipboard.writeText(text)}={}) {
  const state={kind,items:[],scopes:[],available:false,loaded:false,loading:false,busy:false,stale:false,epoch:0,binding:null,
    page:0,cursors:[null],next:null,total:0,filters:{state:'',q:'',audience:null},selected:null,reference:null,draft:null,pending:null,readVersion:0,replacement:null,
    detailLoading:false,detailError:null};
  const element=id=>doc.getElementById(`${prefix}-${id}`);
  const node=(tag,text,className)=>{const value=doc.createElement(tag);if(text!=null)value.textContent=text;if(className)value.className=className;return value;};
  const button=(label,action,kind='btn-secondary')=>{const value=node('button',label,kind);value.type='button';value.addEventListener('click',action);return value;};
  const message=(text,error=false)=>{const value=element('message');if(value){value.textContent=text;value.classList.toggle('is-invalid',error);}};
  const writable=()=>state.available&&canWrite()&&!state.loading&&!state.detailLoading&&!state.detailError&&!state.busy&&!state.stale&&!state.pending&&sameSharedBinding(state.binding,getView());
  const selectedItem=()=>state.reference?.id===state.selected?state.reference:state.items.find(item=>item.id===state.selected);
  let timer;
  let detailSignature = '';
  let detailRead = 0;
  let replacementRead = 0;
  let returnFocus = null;
  const resetReplacement = () => { replacementRead++; state.replacement = null; };
  const resetDetail = () => { detailRead++; state.detailLoading = false; state.detailError = null; };
  function detailItem(response, id, binding) {
    const item = learnedItem(response?.data?.item);
    if (!response?.success || response.data.available !== true || !item || item.id !== id || !sameSharedBinding(response,binding)) {
      throw new Error('完整来源读取失败，请重新打开此项。');
    }
    return item;
  }
  function focusDetail(editing = false) {
    const fieldName = state.draft?.expiryOnly ? 'expiry' : LEARNED_FIELDS[state.kind][0][0];
    const field = editing ? element(`field-${fieldName}`) : element('detail-heading');
    field?.focus?.({preventScroll:true});
    element('detail')?.scrollIntoView?.({block:'nearest'});
  }
  function publish() {
    publishNotifyScope({id:prefix,label:kind==='expression'?'表达示例':'知识内容',target:`${prefix}-panel`,
      state:state.pending?'pending':state.draft?.dirty?'dirty':'clean',detail:state.pending?'保存结果待核对，原操作不会重发。':''},doc);
    if(element('recover')){element('recover').hidden=!state.pending;element('recover').disabled=state.busy;}
    if(element('end-wait')){element('end-wait').hidden=!state.pending?.checked;element('end-wait').disabled=state.busy;}
  }
  function paintScopes() {
    const selector=element('scope');if(!selector)return;
    const selected=state.filters.audience?JSON.stringify(state.filters.audience):'';
    const rows=[['','全部范围'],...state.scopes.map(scope=>[JSON.stringify(scope.audience),scope.label])];
    if(selected&&!rows.some(([value])=>value===selected))rows.push([selected,'原范围当前不可用']);
    selector.replaceChildren(...rows.map(([value,label])=>{const option=node('option',label);option.value=value;return option;}));selector.value=selected;
  }
  function paintList() {
    const list=element('list');if(!list)return;
    const selector = element('state');
    for (const option of selector?.options || []) {
      if (['review','historical'].includes(option.value)) option.hidden = state.kind !== 'fact';
    }
    if (selector) selector.value = state.filters.state;
    if(element('query')&&doc.activeElement!==element('query'))element('query').value=state.filters.q;
    const focus=list.contains?.(doc.activeElement)?doc.activeElement?.id:null;
    list.replaceChildren(...state.items.map(item=>{
      const row=button('',()=>open(item.id),'notify-learned-row');row.id=`${prefix}-item-${item.id}`;
      row.setAttribute('aria-pressed',String(state.selected===item.id));
      row.append(node('strong',learnedTitle(item)),node('span',learnedText(item),'notify-learned-preview'),
        node('small',`${LEARNED_STATES[item.state]} · ${learnedAudience(item.audience)}${item.seen_at?' · 已看':''}`));
      return row;
    }));
    if(focus)doc.getElementById(focus)?.focus?.({preventScroll:true});
    if(element('empty')){element('empty').hidden=state.items.length>0;element('empty').textContent=state.loading?'正在读取…':!state.loaded?'读取后可查看当前内容。':!state.available?'内容当前不可读取，请重新读取。':`这个范围还没有${LEARNED_KINDS[state.kind]}。`;}
    if(element('summary'))element('summary').textContent=state.loaded?`${state.stale?'上次读取 · ':''}${state.total} 项 · 第 ${state.page+1} 页`:'';
    if(element('new'))element('new').disabled=!writable();
    if(element('copy'))element('copy').disabled=!state.items.length||state.loading;
    if(element('prev'))element('prev').disabled=state.loading||state.page===0;
    if(element('next'))element('next').disabled=state.loading||!state.next;
    if(element('refresh'))element('refresh').disabled=state.busy;
    element('panel')?.setAttribute('aria-busy',String(state.loading||state.busy));publish();
  }
  function paintDetail() {
    const host=element('detail');if(!host)return;
    const draft=state.draft;const item=selectedItem();
    host.hidden=!draft&&!item;if(host.hidden){host.replaceChildren();detailSignature='';return;}
    const signature=JSON.stringify([state.selected,item,draft?.id,draft?.revision,draft?.expiryOnly,draft?.conflict,writable(),state.pending,state.replacement,state.detailLoading,state.detailError]);
    if(signature===detailSignature)return;detailSignature=signature;
    const focused=host.contains?.(doc.activeElement)?doc.activeElement:null;
    const selection=focused&&Number.isInteger(focused.selectionStart)?[focused.selectionStart,focused.selectionEnd]:null;
    const historyOpen=host.querySelector?.('[data-learned-disclosure="history"]')?.open===true;
    const sourceOpen=host.dataset.learnedItemId===item?.id
      && host.querySelector?.('[data-learned-disclosure="source"]')?.open===true;
    const headingText = draft?.expiryOnly ? '编辑召回截止时间'
      : draft ? draft.id ? '编辑内容' : `添加${LEARNED_KINDS[state.kind]}` : learnedTitle(item);
    const heading=node('h4',headingText);
    heading.id=`${prefix}-detail-heading`;heading.tabIndex=-1;
    host.replaceChildren(heading);
    host.dataset.learnedItemId=item?.id || '';
    if(item)host.append(node('p',`${LEARNED_STATES[item.state]} · ${learnedAudience(item.audience)}`,'settings-help-text'));
    if(state.detailLoading)host.append(node('p','正在读取完整原文…','settings-help-text'));
    if(state.detailError)host.append(node('p',state.detailError,'settings-help-text is-invalid'));
    if (learnedChatFact(item)) {
      host.append(node('p', '模型建议仅用于审核和搜索；允许引用后使用完整原文。', 'settings-help-text'));
    }
    if (draft?.expiryOnly) {
      const field = node('label', '召回截止时间（UTC+8，留空表示无截止）', 'control-group');
      const input = node('input');
      input.type = 'datetime-local';
      input.step = '1';
      input.id = `${prefix}-field-expiry`;
      input.value = draft.expiry;
      input.disabled = !writable() || !sameSharedBinding(draft.binding, state.binding) || draft.conflict;
      input.addEventListener('input', () => {
        draft.expiry = input.value;
        draft.invalidExpiry = input.validity?.badInput === true;
        draft.dirty = true;
        message('');
        publish();
      });
      field.append(input);
      host.append(field);
    } else if(draft){
      if(learnedChatFact(item))host.append(node('h5','编辑模型建议（原文保持不变）'));
      for(const [key,label,type] of LEARNED_FIELDS[state.kind]){
        const field=node('label',label,'control-group');const input=node(type==='input'?'input':'textarea');
        input.id=`${prefix}-field-${key}`;input.value=type==='lines'?draft.content[key].join('\n'):draft.content[key];
        if(type==='input')input.type='text';else input.rows=key==='statement'||key==='meaning'||key==='reply'?4:2;
        input.disabled=!writable()||!sameSharedBinding(draft.binding,state.binding)||draft.conflict;
        input.addEventListener('input',()=>{draft.content[key]=type==='lines'?input.value.split('\n').map(value=>value.trim()).filter(Boolean):input.value;draft.dirty=true;message('');publish();});field.append(input);host.append(field);
      }
      if(!draft.id){
        const label=node('label','适用范围','control-group');const select=node('select');select.id=`${prefix}-create-scope`;
        const options=[{label:'请选择范围',audience:null},...state.scopes];
        select.append(...options.map(scope=>{const option=node('option',scope.label);option.value=scope.audience?JSON.stringify(scope.audience):'';return option;}));
        select.value=draft.audience?JSON.stringify(draft.audience):'';select.disabled=!writable();
        select.addEventListener('change',()=>{draft.audience=select.value?JSON.parse(select.value):null;draft.dirty=true;publish();});label.append(select);host.append(label);
      }
    }else if(!item.replaces){
      if (learnedChatFact(item)) host.append(node('h5','模型建议（不作为引用）'));
      if(item.kind==='expression'){
        host.append(node('blockquote',item.content.cue),node('blockquote',item.content.reply));
        host.append(node('p',item.content.scene,'settings-help-text'));
      }else host.append(node('p',learnedText(item),'notify-learned-text'));
      if(item.kind==='term'&&item.content.aliases.length)host.append(node('p',`同义称呼：${item.content.aliases.join('、')}`,'settings-help-text'));
      const deadline = learnedDeadlineLabel(item);
      if (deadline) host.append(node('p', deadline, 'settings-help-text'));
    }
    if(draft?.conflict)host.append(node('p','当前内容已变化。原草稿保留，请核对后重新编辑。','settings-help-text is-invalid'));
    if(item){
      if(item.replaces)host.append(learnedReplacement(doc,item,state.replacement));
      else if(learnedChatFact(item)){
        host.append(learnedEvidence(doc,item.evidence,'模型引用的原句'));
        host.append(learnedSourceRecord(doc,item,sourceOpen));
      }
      else if(!learnedSourceWindow(item))host.append(learnedEvidence(doc,item.evidence));
      const history=learnedHistory(doc,item);
      if(history){history.open=historyOpen;host.append(history);}
    }
    const actions=node('div',null,'notify-content-actions');
    const action=(label,callback,css)=>{const value=button(label,callback,css);value.id=`${prefix}-action-${actions.children.length}`;value.disabled=!writable()||Boolean(draft?.conflict);actions.append(value);return value;};
    if(draft){
      const chatFactEdit = !draft.expiryOnly && item?.kind === 'fact' && item.evidence.some(source => source.source?.kind === 'message');
      action(draft.expiryOnly ? '保存截止时间' : chatFactEdit ? '保存为待确认' : '保存内容',save,'btn-primary');
    }
    else{
      if(item.state!=='enabled'){
        const accept=action(learnedChatFact(item)?'允许引用原文':item.state==='pending'?'确认并使用':'启用',()=>command('accept'),'btn-primary');
        accept.disabled ||= Boolean(item.replaces&&!replacementReady(item,state.replacement)) || learnedExpired(item) || !learnedSourceReady(item);
      }
      if(item.state==='enabled')action('停用',()=>command('disable'));
      const editButton=action('编辑',()=>edit(item));
      editButton.disabled ||= !learnedSourceReady(item);
      if (item.kind === 'fact') action('编辑截止时间', () => edit(item, true), 'btn-ghost');
      if(!item.seen_at)action('标为已看',()=>command('mark_seen'),'btn-ghost');
      if(item.state==='pending')action('拒绝提案',()=>command('reject'),'btn-ghost btn-danger');
      actions.append(button('复制 Markdown',()=>copyText([item]),'btn-ghost'));
      if(['fact','term'].includes(item.kind)&&!learnedChatFact(item)&&item.state==='enabled'&&item.audience.kind==='global'){
        action('整理至公开文档',()=>doc.dispatchEvent(new (doc.defaultView?.CustomEvent||globalThis.CustomEvent)('bilistream:prepare-publication',{detail:{entries:[{id:item.id,revision:item.revision}],binding:state.binding}})),'btn-ghost');
      }
    }
    const closeButton=button(draft?'放弃编辑':'关闭详情',close,'btn-ghost');closeButton.disabled=state.busy||Boolean(state.pending);actions.append(closeButton);host.append(actions);
    if(focused?.id){const restored=doc.getElementById(focused.id);restored?.focus?.({preventScroll:true});if(selection)restored?.setSelectionRange?.(...selection);}
  }
  function close(){
    if(state.busy||state.pending||state.draft?.dirty&&!confirm('放弃这项内容的未保存改动？'))return;
    const selected=state.selected;
    resetReplacement();resetDetail();state.draft=null;state.selected=null;state.reference=null;paintList();paintDetail();publish();
    (element(`item-${selected}`)||doc.getElementById(returnFocus)||element('new')||element('refresh'))?.focus?.({preventScroll:true});
  }
  async function open(id){
    if(state.busy||state.pending||state.draft?.dirty&&!confirm('放弃这项内容的未保存改动？'))return;
    returnFocus=doc.activeElement?.id||null;
    resetReplacement();resetDetail();state.draft=null;state.selected=id;state.reference=null;message('');
    const item=selectedItem();
    const version=detailRead;const binding=state.binding;
    state.detailLoading=Boolean(learnedChatFact(item)&&item.content.source_record);
    paintList();paintDetail();focusDetail();
    if (state.detailLoading) {
      try {
        const response = await read('learned_item', {id}, binding);
        if (version !== detailRead || state.selected !== id || !sameSharedBinding(binding, state.binding) || !sameSharedBinding(binding, getView())) return;
        const detailed=detailItem(response,id,binding);
        if(detailed.kind!==item.kind||detailed.revision<item.revision)throw new Error('内容修订已变化，请重新读取。');
        state.reference = detailed;
      } catch (error) {
        if(version===detailRead&&state.selected===id&&sameSharedBinding(binding,getView())){state.detailError=error.message;message(error.message,true);}
      } finally {
        if(version===detailRead){state.detailLoading=false;paintList();paintDetail();}
      }
    }
    if(version===detailRead)await loadReplacement();
  }
  async function loadReplacement(){
    const item=selectedItem();
    if(!item?.replaces){resetReplacement();return;}
    const version=++replacementRead;const binding=state.binding;
    state.replacement={loading:true,item:null,error:null};paintDetail();
    try{
      const response=await read('learned_item',{id:item.replaces.id},binding);
      if(version!==replacementRead||selectedItem()!==item||!sameSharedBinding(binding,getView()))return;
      const target=detailItem(response,item.replaces.id,binding);
      state.replacement={loading:false,item:target,error:null};
      if(!replacementReady(item,state.replacement))state.replacement.error='被替换的原修订已变化，请核对新的更正提案。';
    }catch(error){if(version===replacementRead)state.replacement={loading:false,item:null,error:error.message};}
    finally{if(version===replacementRead)paintDetail();}
  }
  function showReference(response){
    if(state.busy||state.pending){message('原保存结果尚未确认。请先核对原操作，当前草稿已保留。',true);return false;}
    const data=response?.data;
    if(!response?.success||!learnedItem(data?.item)||!Number.isSafeInteger(data.operation_epoch)||!sameSharedBinding(response,getView()))throw new Error('所引用的内容未读取完整。');
    if(state.draft?.dirty&&!confirm('放弃当前未保存编辑并查看这项内容？'))return false;
    returnFocus=doc.activeElement?.id||null;resetReplacement();resetDetail();state.readVersion++;state.loading=false;state.draft=null;
    if (state.kind !== data.item.kind) {
      Object.assign(state, { items: [], total: 0, page: 0, cursors: [null], next: null });
      state.filters.state = '';
    }
    state.kind=data.item.kind;state.reference=data.item;state.selected=data.item.id;state.epoch=data.operation_epoch;state.binding=sharedBinding(response);
    state.scopes=Array.isArray(data.scopes)?data.scopes:[];state.available=data.available===true;state.loaded=true;state.stale=false;
    detailSignature='';paintScopes();paintList();paintDetail();message('已读取所引用的当前内容。');focusDetail();void loadReplacement();return true;
  }
  function edit(item, expiryOnly = false) {
    if(!writable()||!expiryOnly&&!learnedSourceReady(item))return;
    detailSignature = '';
    state.draft = {id:item.id, revision:item.revision, audience:item.audience, binding:state.binding, dirty:false, conflict:false, expiryOnly};
    if (expiryOnly) state.draft.expiry = learnedDeadlineInput(item.expires_at);
    else state.draft.content = Object.fromEntries(LEARNED_FIELDS[item.kind].map(([name]) => [name,structuredClone(item.content[name])]));
    paintDetail();focusDetail(true);
  }
  function create(){if(!writable()||state.draft?.dirty&&!confirm('放弃当前编辑，添加新内容？'))return;returnFocus=element('new')?.id;resetReplacement();resetDetail();detailSignature='';state.selected=null;state.reference=null;state.draft={id:null,content:emptyLearnedContent(state.kind),audience:state.filters.audience,binding:state.binding,dirty:false};paintDetail();focusDetail(true);}
  async function refresh(page=0){
    if(state.busy)return false;resetReplacement();resetDetail();clearTimeout(timer);const version=++state.readVersion;const observed=sharedBinding(getView());state.loading=true;message('');paintList();paintDetail();
    try{
      const result=await read('learned_catalogue',learnedQuery({kind:state.kind,...state.filters},page?state.cursors[page]:null),page?state.binding:null);
      if(version!==state.readVersion||observed&&!sameSharedBinding(observed,getView()))return;
      const data=result?.data;if(!result?.success||!data)throw new Error(result?.message||'知识读取未完成。');
      if(data.available===false){state.available=false;state.loaded=true;state.stale=state.items.length>0;message('内容暂不可用，已有草稿保留。');return;}
      if(!Array.isArray(data.items)||data.items.length>50||!data.items.every(learnedItem)||!Number.isSafeInteger(data.total)||!Number.isSafeInteger(data.operation_epoch))throw new Error('内容响应不完整，已保留上次读取。');
      state.items=data.items;state.total=data.total;state.epoch=data.operation_epoch;state.binding=sharedBinding(result);
      state.scopes=Array.isArray(data.scopes)?data.scopes.filter(scope=>typeof scope.label==='string'&&scope.audience):[];
      state.page=page;state.next=data.next_cursor||null;state.cursors[page+1]=state.next;state.cursors.length=page+2;
      state.available=true;state.loaded=true;state.stale=false;
      if(state.selected){
        resetDetail();const selected=state.selected;const reading=detailRead;
        const detail=await read('learned_item',{id:selected},state.binding);
        if(version!==state.readVersion||!sameSharedBinding(state.binding,getView()))return;
        if(reading===detailRead&&selected===state.selected)state.reference=detailItem(detail,selected,state.binding);
      }
      if(state.draft){const held=selectedItem();state.draft.conflict=!sameSharedBinding(state.draft.binding,state.binding)||Boolean(state.draft.id&&held?.revision!==state.draft.revision);}
      await loadReplacement();return version===state.readVersion;
    }catch(error){if(version===state.readVersion){state.stale=true;message(error.message,true);}return false;}
    finally{if(version===state.readVersion){state.loading=false;paintScopes();paintList();paintDetail();}}
  }
  function adoptResult(data,payload){
    const receipt=data?.receipt??data;
    const version=receipt?.result?.kind==='entries'?receipt.result.entries?.[0]:null;
    if(!version||typeof version.id!=='string'||!version.id||!Number.isSafeInteger(version.revision)||version.revision<1){
      throw Object.assign(new Error('保存结果未包含完整内容标识，请核对原回执。'),{outcomeUncertain:true});
    }
    resetReplacement();resetDetail();state.draft=null;
    state.selected=payload.action==='reject'?null:version.id;
    state.reference=learnedItem(data?.item)&&data.item.id===state.selected?data.item:null;
    if (doc.defaultView?.CustomEvent) doc.dispatchEvent(new doc.defaultView.CustomEvent('bilistream:learned-changed'));
  }
  async function send(operation,payload){
    const binding=state.draft?.binding||state.binding;state.busy=true;message('正在保存…');paintList();paintDetail();
    try{
      const result=await write(operation,payload,binding);
      if(!receiptMatches(result?.data?.receipt,payload.operation)||!sameSharedBinding(binding,getView()))throw Object.assign(new Error('保存结果待核对。'),{outcomeUncertain:true});
      adoptResult(result.data,payload);state.busy=false;
      if(await refresh())message('已保存。');
      return true;
    }catch(error){
      if(sharedOutcomeUnknown(error))state.pending={operation:payload.operation,binding,payload,checked:false};
      else if(error.status===409&&state.draft)state.draft.conflict=true;
      message(state.pending?'保存结果待核对。读取原操作回执后继续；不会重复提交。':error.message,true);return false;
    }finally{state.busy=false;paintList();paintDetail();publish();}
  }
  async function save(){
    if(!writable()||!state.draft||state.draft.conflict)return;
    const draft=state.draft;
    if (draft.expiryOnly) {
      const expiry = parseLearnedDeadline(draft.expiry);
      if (draft.invalidExpiry || (expiry !== null && (!Number.isSafeInteger(expiry) || expiry <= Date.now() / 1000))) {
        message('请选择有效的未来截止时间，或留空。', true);
        return;
      }
      await send('learned_command', {operation:operationKey(state.epoch), id:draft.id,
        expected_revision:draft.revision, action:'set_expiry', content:{expires_at:expiry}});
      return;
    }
    const problem=learnedContentProblem(state.kind,draft.content);if(problem){message(problem,true);return;}
    if(!draft.audience||!state.scopes.some(scope=>JSON.stringify(scope.audience)===JSON.stringify(draft.audience))&&!draft.id){message('请选择当前可用的适用范围。',true);return;}
    const operation=operationKey(state.epoch);
    await send(draft.id?'learned_command':'learned_create',draft.id?{operation,id:draft.id,expected_revision:draft.revision,action:'edit',content:draft.content}
      :{operation,kind:state.kind,content:draft.content,audience:draft.audience});
  }
  async function command(action){
    if(!writable())return;const item=selectedItem();if(!item)return;
    if (action === 'accept' && !learnedSourceReady(item)) { message('请先完整读取并核对可引用的原文。',true); return; }
    if (action === 'accept' && learnedExpired(item)) {
      message('此事实已过召回截止时间。', true);
      return;
    }
    if(action==='accept'&&item.replaces&&!replacementReady(item,state.replacement)){
      message('请先重新读取并核对被替换的原修订。',true);return;
    }
    if(action==='reject'&&!confirm(`拒绝这项提案「${learnedTitle(item)}」？`))return;
    await send('learned_command',{operation:operationKey(state.epoch),id:item.id,expected_revision:item.revision,action});
  }
  async function recover(){
    const pending=state.pending;if(!pending||state.busy)return;
    state.busy=true;paintList();
    try{
      const result=await read('learned_operation',pending.operation,pending.binding);
      if(!receiptMatches(result?.data?.receipt??result?.data,pending.operation))throw new Error('原操作结果尚未确认。');
      adoptResult(result.data,pending.payload);state.pending=null;state.busy=false;
      if(await refresh())message('已通过原回执确认保存，没有重复提交。');
    }catch(error){pending.checked=true;message(`原操作结果仍未确认：${error.message}`,true);}
    finally{state.busy=false;paintList();paintDetail();publish();}
  }
  async function copyText(items){
    const binding=state.binding;
    try{
      const complete=[];
      for(const item of items){
        if(learnedChatFact(item)&&item.content.source_record&&!learnedSourceWindow(item)){
          const response=await read('learned_item',{id:item.id},binding);
          const current=detailItem(response,item.id,binding);
          if(!sameSharedBinding(binding,getView())||current.kind!==item.kind||current.revision!==item.revision||!learnedSourceWindow(current))throw new Error('完整来源或修订已变化，请重新读取后复制。');
          complete.push(current);
        }else complete.push(item);
      }
      if(!sameSharedBinding(binding,getView()))throw new Error('保存节点已变化，请重新读取后复制。');
      await copy(learnedMarkdown(complete));message(`已复制 ${items.length} 项 Markdown，保留范围和来源。`);
    }catch(error){message(error.message||'复制未完成，请检查浏览器权限。',true);}
  }
  function setKind(next, filters) {
    if (!Object.hasOwn(LEARNED_KINDS, next)) return false;
    if (next === state.kind && !filters) return true;
    if (state.busy || state.pending || state.draft?.dirty && !confirm('放弃当前未保存的编辑并切换列表？')) return false;
    if (filters) state.filters = filters;
    else if (['review', 'historical'].includes(state.filters.state)) state.filters.state = 'pending';
    Object.assign(state, { kind: next, items: [], selected: null, reference: null, draft: null,
      page: 0, total: 0, cursors: [null], next: null, loaded: false, available: false });
    refresh();
    return true;
  }
  function availabilityChanged(){if(state.binding&&!sameSharedBinding(state.binding,getView())){resetReplacement();resetDetail();state.readVersion++;state.loading=false;state.stale=true;if(state.draft)state.draft.conflict=true;message('保存节点已变化。草稿保留，请重新读取。');}paintList();paintDetail();}
  function wire(){
    element('refresh')?.addEventListener('click',()=>refresh());element('new')?.addEventListener('click',create);element('copy')?.addEventListener('click',()=>copyText(state.items));
    element('prev')?.addEventListener('click',()=>refresh(state.page-1));element('next')?.addEventListener('click',()=>refresh(state.page+1));element('recover')?.addEventListener('click',recover);
    element('end-wait')?.addEventListener('click',()=>{if(state.pending?.checked&&confirm('结束等待并保留未确认的原操作记录？这不证明保存失败，不会重发。')){state.lastUnresolved=state.pending;state.pending=null;state.stale=true;message('原操作未重发。请重新读取并核对现有内容。');paintList();publish();}});
    element('state')?.addEventListener('change',()=>{state.filters.state=element('state').value;refresh();});
    element('scope')?.addEventListener('change',()=>{state.filters.audience=element('scope').value?JSON.parse(element('scope').value):null;refresh();});
    element('query')?.addEventListener('input',()=>{state.filters.q=element('query').value;clearTimeout(timer);state.readVersion++;timer=setTimeout(()=>refresh(),250);});
    paintList();
  }
  return {state,wire,refresh,setKind,open,showReference,create,save,command,recover,close,focusDetail,availabilityChanged};
}

export function createKnowledgeHub(options={}) {
  const doc=options.doc||document;
  const browser=createLearnedBrowser({...options,doc});
  let tab='fact';
  let referenceVersion=0;
  function select(next, filters){
    if(!['fact','term','documents'].includes(next))return;
    if(next!=='documents'&&!browser.setKind(next, filters))return;
    tab=next;
    for(const button of [...(doc.querySelectorAll?.('[data-knowledge-view]') || [])])button.setAttribute('aria-pressed',String(button.dataset.knowledgeView===next));
    for(const node of [...(doc.querySelectorAll?.('[data-knowledge-content]') || [])])node.hidden=node.dataset.knowledgeContent!== (next==='documents'?'documents':'learned');
    return true;
  }
  function wire(){browser.wire();for(const button of [...(doc.querySelectorAll?.('[data-knowledge-view]') || [])])button.addEventListener('click',()=>select(button.dataset.knowledgeView));
    for(const name of ['bilistream:prepare-publication','bilistream:open-knowledge-document','bilistream:show-knowledge-documents'])doc.addEventListener(name,()=>select('documents'));
    doc.addEventListener('bilistream:notify-page-change',event=>{referenceVersion++;if(event.detail?.page==='resources/knowledge'&&!browser.state.loaded&&!browser.state.loading&&tab!=='documents')browser.refresh();});
    doc.addEventListener('bilistream:open-learned',async event=>{
      const detail=event.detail||{};const version=++referenceVersion;
      if(detail.id){
        const binding=sharedBinding(options.getView?.());
        try{
          const response=await (options.read||sharedRead)('learned_item',{id:detail.id},binding);
          if(version!==referenceVersion||!sameSharedBinding(binding,options.getView?.()))return;
          const target=response.data?.item?.kind==='expression'?options.expressionBrowser?.():browser;
          if(!target)throw new Error('表达示例当前不可读取。');
          if(!target.showReference(response))return;
          if(target===browser)select(response.data.item.kind);
          activateNotifyPage(target===browser?'resources/knowledge':'resources/persona',{doc});
          target.focusDetail();
        }catch(error){if(version!==referenceVersion||!sameSharedBinding(binding,options.getView?.()))return;const target=doc.getElementById('notify-learned-message');if(target)target.textContent=`所引用的内容不可读取：${error.message}`;activateNotifyPage('resources/knowledge',{doc});}
        return;
      }
      if (detail.state === 'pending') {
        const kind = detail.kind || 'fact';
        const filters = {state: detail.filter || 'pending', q: '', audience: null};
        const expression = kind === 'expression';
        const opened = expression ? options.expressionBrowser?.()?.setKind(kind, filters) : select(kind, filters);
        if (opened) activateNotifyPage(expression ? 'resources/persona' : 'resources/knowledge', {
          doc, target: expression ? 'notify-expression-panel' : 'notify-learned-panel',
        });
        return;
      }
      if(detail.state&&LEARNED_STATES[detail.state])browser.state.filters.state=detail.state;
      if(detail.audience)browser.state.filters.audience=detail.audience;
      select(detail.kind==='term'?'term':'fact');activateNotifyPage('resources/knowledge',{doc});if(!browser.state.loading)browser.refresh();
    });select('fact');
  }
  return {...browser,wire,select};
}
