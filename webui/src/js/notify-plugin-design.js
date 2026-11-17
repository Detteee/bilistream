import { operationKey, receiptMatches } from './notify-assistant-common.js';
import { sharedBinding, sameSharedBinding, sharedOutcomeUnknown } from './notify-shared.js';
import { publishNotifyScope } from './notify-scope-status.js';
import { characterReferenceFileProblem } from './notify-character-upload.js';
import { emptyCharacterDesign, validateDesign, REFERENCE_PURPOSES } from './notify-plugin-state.js';
import { pluginDom } from './notify-plugin-dom.js';

export function createPluginDesignEditor({doc,getView,canWrite,read,write,commit,onBrowse}) {
  const element=key=>doc.getElementById(`notify-plugin-design-${key}`);
  const {make,button,input,select,field}=pluginDom(doc);
  const state={character_id:'',items:[],default:null,draft:null,binding:null,catalogueBinding:null,dirty:false,conflict:false,loading:false,version:0,readVersion:0,previewVersion:0,page:0,total:0,next:null,drafts:new Map(),roleSelection:new Map(),referenceData:null,referencePending:null,uploadPending:null};
  const message=text=>{if(element('message'))element('message').textContent=text;};
  const editable=()=>canWrite()&&!state.loading&&!state.referencePending&&!state.uploadPending&&!state.conflict&&sameSharedBinding(state.binding,getView());
  const responseData=async promise=>{const result=await promise;if(!result?.data)throw new Error('外观资料响应不完整。');return result.data;};

  function remember(){if(state.draft)state.drafts.set(state.draft.id,{draft:state.draft,binding:state.binding,dirty:state.dirty,conflict:state.conflict});}
  function changed(){state.dirty=true;state.version++;state.previewVersion++;remember();if(element('preview'))element('preview').hidden=true;message('外观版本有未保存修改。');availabilityChanged();}
  function availabilityChanged(){
    if(state.binding&&!sameSharedBinding(state.binding,getView()))state.conflict=true;
    for(const key of ['name','text','enabled','gallery','reference-file','reference-source'])if(element(key))element(key).disabled=!editable();
    for(const key of ['save','upload','bind','copy','gallery-load'])if(element(key))element(key).disabled=!editable()||!state.draft;
    if(element('new'))element('new').disabled=!canWrite()||state.loading||!!state.referencePending||!!state.uploadPending;
    if(element('preview-button'))element('preview-button').disabled=state.loading||!state.draft;
    for(const key of ['default','delete'])if(element(key))element(key).disabled=!editable()||!state.draft?.revision||state.dirty;
    if(element('clear-default'))element('clear-default').disabled=!editable()||!state.default?.design_id;
    if(element('discard'))element('discard').disabled=state.loading||!!state.referencePending||!!state.uploadPending||!state.dirty&&!state.conflict;
    if(element('rebase')){element('rebase').hidden=!state.conflict;element('rebase').disabled=state.loading||!sameSharedBinding(state.catalogueBinding,getView());}
    for(const node of element('references')?.querySelectorAll('button,input,select')||[])node.disabled=!editable()||node.dataset.boundary==='true';
    if(element('recover-reference'))element('recover-reference').hidden=!state.referencePending&&!state.uploadPending;
    if(element('bytes'))element('bytes').textContent=`${new TextEncoder().encode(state.draft?.description||'').length.toLocaleString()} / 8,192 字节`;
    publishNotifyScope({id:'plugin-design',label:'角色外观版本',target:'notify-plugin-design-panel',state:state.referencePending||state.uploadPending?'pending':state.conflict?'conflict':state.dirty||[...state.drafts.values()].some(item=>item.dirty)?'dirty':'clean',detail:state.conflict?'原外观草稿保留，请重新读取核对。':''},doc);
  }
  function paintReferences(){
    const host=element('references');if(!host)return;
    const bindings=state.draft?.reference_bindings||[];
    host.replaceChildren(...bindings.map((binding,index)=>{
      const row=make('li',null,'notify-plugin-reference');
      const source=binding.source;const label=source?.kind==='artwork'?'已保存作品':source?.kind==='association'?'已绑定图库素材':'参考来源未读取';
      row.append(make('strong',label));
      const purpose=select(Object.entries(REFERENCE_PURPOSES),binding.purpose);purpose.disabled=!editable();purpose.setAttribute('aria-label',`参考 ${index+1} 的用途`);
      purpose.addEventListener('change',()=>{binding.purpose=purpose.value;changed();});
      const enabled=input('','checkbox');enabled.checked=binding.enabled!==false;enabled.disabled=!editable();enabled.addEventListener('change',()=>{binding.enabled=enabled.checked;changed();});
      row.append(field('用途',purpose),field('采用此参考',enabled));
      const actions=make('div',null,'notify-plugin-actions');
      actions.append(button('查看参考图片',()=>previewReference(binding),'btn-ghost compact-btn'));
      for(const [action,text]of[['up','上移'],['down','下移'],['remove','移除']]){
        const control=button(text,()=>{if(!editable())return;if(action==='remove')bindings.splice(index,1);else{const target=index+(action==='up'?-1:1);[bindings[index],bindings[target]]=[bindings[target],bindings[index]];}changed();paintReferences();},'btn-ghost compact-btn');
        control.dataset.boundary=String(action==='up'&&index===0||action==='down'&&index===bindings.length-1);control.disabled=!editable()||control.dataset.boundary==='true';actions.append(control);
      }
      row.append(actions);return row;
    }));
    if(element('reference-empty'))element('reference-empty').hidden=bindings.length>0;
  }
  function paintEditor(){
    const draft=state.draft;
    if(element('editor'))element('editor').hidden=!draft;
    if(!draft)return;
    element('name').value=draft.name;element('text').value=draft.description;element('enabled').checked=draft.enabled!==false;
    element('baseline').textContent=state.conflict?'版本或保存节点已变化，保留原文和参考，请重新读取比较。':draft.revision?`修订 ${draft.revision} · ${draft.provenance==='user_supplied'?'用户编辑的外观':'采用来源的外观'}${draft.plugin_id?' · 由插件管理':' · 独立资料'}`:'新外观版本 · 保存后可设为默认';
    paintReferences();availabilityChanged();
  }
  function paintList(){
    const host=element('list');if(!host)return;
    host.replaceChildren(...state.items.map(design=>{
      const row=button('',()=>edit(design),'notify-plugin-design-row');row.dataset.designId=design.id;
      row.append(make('strong',design.name),make('small',`${state.default?.design_id===design.id?'默认版本 · ':''}${design.enabled?'可用':'已停用'} · ${design.reference_bindings?.length||0} 张参考`));
      return row;
    }));
    if(!state.items.length)host.append(make('p','尚未保存外观版本，可创建文字设定并绑定参考图。','settings-help-text'));
    if(element('list-summary'))element('list-summary').textContent=`${state.total} 个已保存版本 · 第 ${state.page+1} 页`;
    if(element('prev'))element('prev').disabled=state.loading||!state.page;
    if(element('next'))element('next').disabled=state.loading||state.next==null;
  }
  function edit(design){
    remember();const held=state.drafts.get(design.id);
    state.draft=held?.dirty?held.draft:structuredClone(design);state.binding=held?.dirty?held.binding:state.catalogueBinding;
    state.dirty=held?.dirty===true;state.conflict=state.dirty&&(held.conflict||design.revision!==held.draft.revision||!sameSharedBinding(held.binding,state.catalogueBinding));
    state.roleSelection.set(state.character_id,design.id);state.version++;state.previewVersion++;paintEditor();element('name')?.focus?.();
  }
  function newDesign(copy=false){
    if(!canWrite()||state.loading||state.referencePending||state.uploadPending||!state.character_id)return;
    remember();
    const design=copy&&state.draft?structuredClone(state.draft):emptyCharacterDesign(state.character_id);
    Object.assign(design,{id:globalThis.crypto?.randomUUID?.()||`design_${Date.now()}`,revision:0,generation:0,updated_at:0,plugin_id:null,deleted:false});
    if(copy)design.name=`${design.name} · 副本`;
    state.draft=design;state.binding=state.catalogueBinding;state.dirty=true;state.conflict=false;state.roleSelection.set(state.character_id,design.id);state.version++;remember();paintEditor();element('name')?.focus?.();
  }
  async function open(characterId,binding,page=0){
    if(!characterId)return;
    if(state.referencePending||state.uploadPending){message('参考操作仍待核对，原外观草稿保留；先核对后切换。');return;}
    remember();const previousCharacter=state.character_id;state.character_id=characterId;state.loading=true;
    const version=++state.readVersion;const authority=sharedBinding(binding||getView());if(element('panel'))element('panel').hidden=false;message('正在读取外观版本…');availabilityChanged();
    try{
      const data=await responseData(read('plugin_read',{action:'designs',character_id:characterId,offset:page*25,limit:25},authority));
      if(version!==state.readVersion||!sameSharedBinding(authority,getView()))return;
      if(!Array.isArray(data.items)||!Number.isSafeInteger(data.total))throw new Error('外观版本列表不完整，原草稿保留。');
      state.items=data.items;state.total=data.total;state.page=page;state.next=data.next;state.default=data.default||null;state.catalogueBinding=sharedBinding(data);
      const savedId=state.roleSelection.get(characterId);const held=savedId&&state.drafts.get(savedId);
      if(previousCharacter!==characterId){state.draft=held?.draft||null;state.dirty=held?.dirty===true;state.binding=held?.binding||state.catalogueBinding;state.conflict=held?.conflict===true;}
      else if(!state.draft)state.binding=state.catalogueBinding;
      if(state.draft){
        const current=state.items.find(item=>item.id===state.draft.id);
        if(state.dirty){state.conflict=state.conflict||!sameSharedBinding(state.binding,data)||Boolean(current&&current.revision!==state.draft.revision);}
        else if(current){state.draft=structuredClone(current);state.binding=state.catalogueBinding;state.conflict=false;}
      }
      message('');paintList();paintEditor();
    }catch(error){if(version===state.readVersion)message(error.message);}
    finally{if(version===state.readVersion){state.loading=false;paintList();availabilityChanged();}}
  }
  async function save(){
    if(!editable()||!state.draft)return;
    try{
      const design=validateDesign(state.draft);const version=state.version;
      const result=await commit('design_save',{design},design.revision||0,state.binding);
      if(!result)return;
      if(state.version===version){state.dirty=false;state.drafts.delete(design.id);state.draft=null;await open(state.character_id,state.binding);const data=await responseData(read('plugin_read',{action:'design',id:design.id},state.catalogueBinding));if(data.design)edit(data.design);message('外观版本已保存，角色关联保持原选择。');}
    }catch(error){if(error?.status===409)state.conflict=true;message(error.message);availabilityChanged();}
  }
  async function setDefault(){
    if(!editable()||!state.draft?.revision||state.dirty){message('先保存此版本，再设为默认。');return;}
    try{const result=await commit('design_default',{character_id:state.character_id,design_id:state.draft.id},state.default?.revision||0,state.binding);
    if(result){await open(state.character_id,state.binding);message('已设为此角色的默认外观。');}}catch(error){message(error.message);}
  }
  async function clearDefault(){
    if(!editable()||!state.default?.design_id)return;
    try{const result=await commit('design_default',{character_id:state.character_id,design_id:null},state.default.revision,state.catalogueBinding);if(result){await open(state.character_id,state.catalogueBinding);message('默认外观已清空，其他版本保留。');}}catch(error){message(error.message);}
  }
  async function remove(){
    if(!editable()||!state.draft?.revision)return;
    if(!globalThis.confirm?.(`删除外观版本「${state.draft.name}」？参考图片保留，默认版本将明确清空。`))return;
    try{const result=await commit('design_delete',{id:state.draft.id},state.draft.revision,state.binding);
    if(result){state.drafts.delete(state.draft.id);state.roleSelection.delete(state.character_id);state.dirty=false;state.draft=null;await open(state.character_id,state.binding);}}catch(error){message(error.message);}
  }
  async function preview(){
    if(!state.draft)return;
    const version=++state.previewVersion;const id=state.draft.id;
    try{
      const data=await responseData(read('plugin_read',{action:'design_preview',design:validateDesign(state.draft),request:element('request')?.value||''},state.binding));
      if(version!==state.previewVersion||state.draft?.id!==id)return;
      const host=element('preview');host.hidden=false;host.textContent=data.prompt||'未返回组合内容。';
    }catch(error){if(version===state.previewVersion)message(error.message);}
  }
  async function rebase(){
    if(!state.draft||!state.conflict||!sameSharedBinding(state.catalogueBinding,getView()))return;
    const draft=state.draft;
    try{
      const data=draft.revision?await responseData(read('plugin_read',{action:'design',id:draft.id},state.catalogueBinding)):null;
      if(state.draft!==draft||!sameSharedBinding(state.catalogueBinding,getView()))return;
      if(data?.design?.deleted)throw new Error('此版本已被删除，请复制草稿为新版本。');
      if(!globalThis.confirm?.('保留当前外观正文和参考，采用刚读取的服务器修订作为新的保存基线？请先核对冲突内容。'))return;
      state.binding=state.catalogueBinding;state.draft.revision=data?.design?.revision||0;state.draft.generation=data?.design?.generation||0;state.conflict=false;changed();paintEditor();
    }catch(error){message(error.message);}
  }
  async function discard(){
    if(!state.draft||!globalThis.confirm?.('放弃当前外观版本草稿，并重新读取已保存内容？'))return;
    const id=state.draft.id;state.drafts.delete(id);state.roleSelection.delete(state.character_id);state.draft=null;state.dirty=false;state.conflict=false;await open(state.character_id,getView());
    const saved=state.items.find(item=>item.id===id);if(saved)edit(saved);
  }
  async function previewReference(binding){
    const version=++state.previewVersion;const id=state.draft?.id;
    try{
      let handle=binding.source?.handle;
      if(binding.source?.kind==='artwork'){
        const data=await responseData(read('plugin_read',{action:'artwork',id:binding.source.artwork_id},state.binding));
        if(data.artwork?.revision!==binding.source.expected_revision)throw new Error('此作品参考修订已变化，请重新选择。');handle=data.artwork.reference;
      }
      if(!handle)throw new Error('此参考尚未绑定实际图片。');
      const data=await responseData(read('characters',{},state.binding));
      const association=data.associations?.find(item=>item.id===handle.entry_id&&item.revision===handle.revision&&item.association?.sha256===handle.sha256);
      if(!association?.file)throw new Error('保存节点上此参考图片不可用。');
      const asset=await responseData(read('character_asset',{file:association.file},state.binding));
      if(version!==state.previewVersion||state.draft?.id!==id)return;
      if(!/^image\/(png|jpeg|gif|webp)$/.test(asset.content_type)||typeof asset.base64!=='string'||asset.base64.length>8*1024*1024)throw new Error('参考预览响应不完整。');
      const image=make('img');image.src=`data:${asset.content_type};base64,${asset.base64}`;image.alt='所选参考图片';image.className='notify-plugin-reference-preview';
      const host=element('reference-preview');if(host){host.hidden=false;host.replaceChildren(image,button('关闭图片',()=>{host.hidden=true;host.replaceChildren();},'btn-ghost'));}
    }catch(error){if(version===state.previewVersion)message(error.message);}
  }
  async function gallery(){
    if(!editable())return;
    try{
      const data=await responseData(read('characters',{},state.binding));if(!sameSharedBinding(data,state.binding))return;state.referenceData=data;
      const picker=element('gallery');picker.replaceChildren(...(data.assets||[]).map(asset=>{const option=make('option',`${asset.name}${asset.reference_only?' · 仅作参考':''}`);option.value=asset.file;return option;}));
      element('reference-fields').hidden=false;message('选择素材并填写来源说明后绑定；外观版本仍需单独保存。');
    }catch(error){message(error.message);}
  }
  function acceptAssociation(data,pending){
    if(!sameSharedBinding(data,pending.binding)||data.publication!=='current')return false;
    const row=data.associations?.find(item=>item.file===pending.file&&item.association?.type==='asset');
    const association=row?.association;
    if(!row||row.revision!==pending.expected_revision+1||association.reference!==true||association.sha256!==pending.sha256||row.status!=='user_confirmed'||association.depicted?.length!==1||association.depicted[0].character_id!==pending.character_id)return false;
    if(state.draft?.id!==pending.design_id||!sameSharedBinding(pending.binding,state.binding))return false;
    const handle={entry_id:row.id,revision:row.revision,sha256:association.sha256,audience:row.audience,characters:[pending.character_id]};
    state.draft.reference_bindings.push({id:globalThis.crypto?.randomUUID?.()||`ref_${Date.now()}`,source:{kind:'association',handle},purpose:'identity',enabled:true});
    state.referenceData=data;state.referencePending=null;changed();paintReferences();message('参考素材关联已保存；请保存此外观版本以采用绑定。');return true;
  }
  async function bindReference(){
    if(!editable()||!state.draft||!state.referenceData?.initialized)return;
    const file=element('gallery')?.value;const asset=state.referenceData.assets?.find(item=>item.file===file);
    const source=String(element('reference-source')?.value||'').trim();if(!asset||!source){message('请选择图库素材并填写来源说明。');return;}
    const old=state.referenceData.associations?.find(item=>item.file===file);
    if(old&&!globalThis.confirm?.('此素材已有角色关联，继续将替换为当前角色的形象参考？'))return;
    let operation;try{operation=operationKey(state.referenceData.operation_epoch);}catch(error){message(error.message);return;}
    const body={type:'asset',file,depicted:[{character_id:state.character_id,region:'同一角色',role:'外观参考'}],variant:state.draft.name,source,reference:true,enabled:true,
      expected_revision:old?.revision||0,operation_epoch:operation.epoch,operation_id:operation.id};
    const pending={...body,sha256:asset.sha256,character_id:state.character_id,design_id:state.draft.id,binding:state.binding};
    state.loading=true;availabilityChanged();let sent=false;
    try{
      await write('character_save',body,state.binding);sent=true;
      const data=await responseData(read('characters',{},state.binding));if(!acceptAssociation(data,pending))throw new Error('参考关联已提交，结果仍待核对。');
    }catch(error){if(sent||sharedOutcomeUnknown(error))state.referencePending=pending;message(state.referencePending?'参考绑定结果待核对；保留原操作，点重新核对，不会重复保存。':error.message);}
    finally{state.loading=false;availabilityChanged();}
  }
  async function upload(){
    if(!editable()||!state.draft)return;
    const file=element('reference-file')?.files?.[0];const problem=characterReferenceFileProblem(file);if(problem){message(problem);return;}
    const binding=state.binding;state.loading=true;availabilityChanged();let pending=null;
    try{
      if(!globalThis.crypto?.subtle)throw new Error('通过 HTTPS 或 localhost 打开页面才能校验图片。');
      const bytes=new Uint8Array(await file.arrayBuffer());const digest=new Uint8Array(await crypto.subtle.digest('SHA-256',bytes));const sha256=[...digest].map(value=>value.toString(16).padStart(2,'0')).join('');
      let binary='';for(let offset=0;offset<bytes.length;offset+=32768)binary+=String.fromCharCode(...bytes.subarray(offset,offset+32768));
      if(bytes.length!==file.size||!sameSharedBinding(binding,getView()))throw new Error('文件或保存节点发生变化，请重新核对。');
      pending={operation_id:`r${sha256}`,sha256,binding,design_id:state.draft.id};
      const data=await responseData(write('character_reference_upload',{operation_id:pending.operation_id,sha256,name:[...file.name].slice(0,64).join(''),base64:btoa(binary)},binding));
      if(data.operation_id!==pending.operation_id||data.asset?.sha256!==sha256||data.asset?.bytes!==bytes.length||!sameSharedBinding(data,binding))throw new Error('上传结果仍待核对。');
      state.loading=false;await gallery();if(element('gallery'))element('gallery').value=data.asset.file;message('图片已上传；填写来源并绑定，再保存外观版本。');
    }catch(error){if(pending&&sharedOutcomeUnknown(error))state.uploadPending=pending;message(state.uploadPending?'上传结果待核对，原文件保留；重新核对不会重传。':error.message);}
    finally{state.loading=false;availabilityChanged();}
  }
  async function recoverReference(){
    const pending=state.referencePending||state.uploadPending;if(!pending||state.loading)return;
    state.loading=true;availabilityChanged();
    try{
      if(state.referencePending){const key={epoch:pending.operation_epoch,id:pending.operation_id};const {receipt}=await responseData(read('character_operation',key,pending.binding));if(!receiptMatches(receipt,key)||!receipt.operation_kind?.startsWith('character_'))throw new Error('原参考操作回执尚未确认。');const data=await responseData(read('characters',{},pending.binding));if(!acceptAssociation(data,pending))throw new Error('原参考绑定结果仍未确认。');}
      else{const data=await responseData(read('character_reference_upload_status',{operation_id:pending.operation_id},pending.binding));if(data.operation_id!==pending.operation_id||data.asset?.sha256!==pending.sha256)throw new Error('上传结果仍未确认。');state.uploadPending=null;state.loading=false;await gallery();element('gallery').value=data.asset.file;message('原上传已确认，可继续绑定素材；尚未保存外观版本。');}
    }catch(error){message(error.message);}
    finally{state.loading=false;availabilityChanged();}
  }
  function addArtwork(work){
    if(!editable()||!state.draft)return false;
    if(!work.revision||!work.reference){message('先将作品保存为角色参考，再加入外观版本。');return false;}
    if(!work.reference.characters?.includes(state.character_id)){message('此图片尚未关联当前角色，请先为该角色保存参考。');return false;}
    if(state.draft.reference_bindings.some(binding=>binding.source?.kind==='artwork'&&binding.source.artwork_id===work.id)){message('此作品已在当前版本的参考列表中，可编辑其用途。');return true;}
    state.draft.reference_bindings.push({id:globalThis.crypto?.randomUUID?.()||`ref_${Date.now()}`,source:{kind:'artwork',artwork_id:work.id,expected_revision:work.revision},purpose:'identity',enabled:true});
    changed();paintReferences();return true;
  }
  function wire(){
    element('new')?.addEventListener('click',()=>newDesign());element('copy')?.addEventListener('click',()=>newDesign(true));
    element('save')?.addEventListener('click',save);element('default')?.addEventListener('click',setDefault);element('delete')?.addEventListener('click',remove);
    element('clear-default')?.addEventListener('click',clearDefault);element('rebase')?.addEventListener('click',rebase);element('discard')?.addEventListener('click',discard);
    element('reload')?.addEventListener('click',()=>open(state.character_id,getView(),state.page));
    element('prev')?.addEventListener('click',()=>open(state.character_id,state.catalogueBinding,state.page-1));element('next')?.addEventListener('click',()=>open(state.character_id,state.catalogueBinding,state.page+1));
    element('request')?.addEventListener('input',()=>{state.previewVersion++;if(element('preview'))element('preview').hidden=true;});
    element('preview-button')?.addEventListener('click',preview);element('gallery-load')?.addEventListener('click',gallery);element('bind')?.addEventListener('click',bindReference);
    element('upload')?.addEventListener('click',upload);element('recover-reference')?.addEventListener('click',recoverReference);
    element('browse')?.addEventListener('click',()=>onBrowse?.(state.character_id));
    for(const [key,property,event]of[['name','name','input'],['text','description','input'],['enabled','enabled','change']])element(key)?.addEventListener(event,()=>{if(!editable()||!state.draft)return;state.draft[property]=property==='enabled'?element(key).checked:element(key).value;changed();});
  }
  return {wire,open,save,addArtwork,availabilityChanged,state};
}
