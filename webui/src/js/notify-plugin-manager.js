import { sharedRead, sharedWrite, sharedBinding, sameSharedBinding, sharedOutcomeUnknown } from './notify-shared.js';
import { operationKey, receiptMatches } from './notify-content-state.js';
import { activateNotifyPage, revealNotifyTarget } from './notify-navigation.js';
import { publishNotifyScope } from './notify-scope-status.js';
import { pluginFromResponse, pluginOrigin, pluginIsImage, pluginStateLine, pluginPackageProblem, pluginUrl } from './notify-plugin-state.js';
import { pluginDom } from './notify-plugin-dom.js';
import { createPluginImageEditor } from './notify-plugin-image.js';
import { createPluginArtworkBrowser } from './notify-plugin-artworks.js';
import { createPluginDesignEditor } from './notify-plugin-design.js';
import { createPluginView } from './notify-plugin-view.js';

export function createPluginManager({doc=document,getView,getConfig=()=>globalThis.window?.configData,canWrite,read=sharedRead,write=sharedWrite,onProvider}) {
  const element=key=>doc.getElementById(`notify-plugin-${key}`);
  const {make,button,link,select,field}=pluginDom(doc);
  const state={loaded:false,initialized:false,revision:0,epoch:0,binding:null,plugins:[],market:[],tab:'installed',query:'',kind:'',selectedId:'',detail:null,
    screen:'list',content:'characters',stale:false,readiness:null,loading:false,detailLoading:false,busy:false,pending:null,readVersion:0,detailVersion:0,publication:'current',confirmation:null,visible:false,marketLoaded:false,marketVersion:0,abandoned:[]};
  const message=text=>{if(element('message'))element('message').textContent=text;};
  const writable=binding=>canWrite()&&state.loaded&&state.initialized&&!state.stale&&!state.loading&&!state.detailLoading&&!state.busy&&!state.pending&&state.publication!=='pending'&&sameSharedBinding(binding||state.binding,getView());
  const view=createPluginView({doc,state,getView,canWrite,onDetail:openDetail,onToggle:toggle});
  const imageEditor=createPluginImageEditor({doc,getView,canWrite:()=>writable(imageEditor.state.binding),commit,onProviders:()=>{onProvider?.();revealNotifyTarget('notify-llm-provider-title',{doc});}});
  const designEditor=createPluginDesignEditor({doc,getView,canWrite:()=>writable(designEditor.state.catalogueBinding||designEditor.state.binding),read,write,commit,onBrowse:characterId=>openSource({character_id:characterId})});
  const artworks=createPluginArtworkBrowser({doc,getView,getConfig,getPlugins:()=>state.plugins,canWrite:()=>writable(artworks.state.binding),read,commit,onBrowseSource:()=>openSource({mode:'catalogue',character_id:'',types:[]}),onManageGallery:()=>revealNotifyTarget('notify-sticker-library',{doc}),onReference:work=>{
    if(designEditor.addArtwork(work)){
      if(state.screen==='saved')showStandaloneDesign();
      else{state.content='design';artworks.close();view.layout();}
      doc.getElementById('notify-plugin-design-editor')?.scrollIntoView?.({block:'nearest'});
    }else message('先打开要编辑的外观版本，再从「已保存作品」添加参考。');
  }});

  async function query(payload,binding=state.binding) {
    const result=await read('plugin_read',payload,binding);const data=result?.data;
    if(!data||typeof data!=='object')throw new Error('插件响应不完整，已有内容保留。');
    return data;
  }
  function availabilityChanged(){
    const available=writable();
    if(element('refresh'))element('refresh').disabled=state.loading||state.busy;
    if(element('install-submit'))element('install-submit').disabled=!available;
    if(element('install-url-submit'))element('install-url-submit').disabled=!available;
    if(element('recover')){element('recover').hidden=!state.pending;element('recover').disabled=state.busy;}
    if(element('repair-import')){element('repair-import').hidden=!state.pending?.repair;element('repair-import').disabled=state.busy||!sameSharedBinding(state.pending?.binding,getView());}
    if(element('cancel-import')){element('cancel-import').hidden=!state.pending?.staged;element('cancel-import').disabled=state.busy||!sameSharedBinding(state.pending?.binding,getView());}
    if(element('end-wait')){element('end-wait').hidden=!state.pending?.checked;element('end-wait').disabled=state.busy;}
    if(element('publication'))element('publication').hidden=state.publication!=='pending';
    view.availability(available);
    imageEditor.availabilityChanged();designEditor.availabilityChanged();artworks.availabilityChanged();
    publishNotifyScope({id:'plugins',label:'插件管理',target:'notify-plugin-panel',state:state.pending||state.publication==='pending'?'pending':state.busy?'saving':state.stale?'error':state.loaded?'clean':'unloaded',detail:state.pending?'原插件操作待核对，不会重复提交。':''},doc);
  }
  function mutationButton(text,action,className){const control=button(text,action,className);control.dataset.pluginMutation='';return control;}

  function paintList(){
    const source=state.tab==='market'?mergeMarket().filter(plugin=>state.market.some(offered=>offered.id===plugin.id)):state.plugins.filter(plugin=>plugin.installed);
    view.list(source);
    availabilityChanged();
  }
  function mergeMarket(){
    const entries=new Map(state.market.map(item=>[item.id,item]));
    for(const plugin of state.plugins){
      const offered=entries.get(plugin.id);
      entries.set(plugin.id,{...plugin,...(offered?.version&&offered.version!==plugin.version&&offered.download_url?{available_version:offered.version,update_url:offered.download_url,update_sha256:offered.sha256}:{})});
    }
    return [...entries.values()];
  }
  async function refresh({keepDetail=true}={}){
    if(state.loading)return;
    const version=++state.readVersion;const authority=sharedBinding(getView());state.loading=true;message('');paintList();
    try{
      const data=await query({action:'overview'},null);
      if(version!==state.readVersion||authority&&!sameSharedBinding(authority,getView()))return;
      if(!Array.isArray(data.plugins)||!Number.isSafeInteger(data.revision)||typeof data.initialized!=='boolean'||!Number.isSafeInteger(data.operation_epoch))throw new Error('插件状态响应不完整。');
      const plugins=data.plugins.map(pluginFromResponse);const binding=sharedBinding(data);
      if(!binding||!sameSharedBinding(binding,getView()))throw new Error('插件保存节点已变化，请重新读取。');
      state.plugins=plugins;state.initialized=data.initialized===true;
      state.revision=data.revision;state.epoch=data.operation_epoch;state.binding=binding;state.publication=data.publication||'current';state.readiness=data.readiness||null;state.loaded=true;state.stale=false;
      if(keepDetail&&state.selectedId)await openDetail(state.selectedId,{focus:false});
      else if(keepDetail&&state.screen==='saved')openSaved();
    }catch(error){if(version===state.readVersion){state.stale=true;message(error.message);}}
    finally{if(version===state.readVersion){state.loading=false;paintList();}}
  }
  async function market(){
    const version=++state.marketVersion;
    try{
      const entered=element('market-url')?.value.trim();const url=entered?pluginUrl(entered):null;
      if(entered&&(!url||!url.startsWith('https:')))throw new Error('市场索引需使用已有 HTTPS 地址。');
      const data=await query({action:'market',...(url?{url}:{})},state.binding);
      if(version!==state.marketVersion||!sameSharedBinding(data,getView()))return;
      if(!Array.isArray(data.market))throw new Error('插件索引响应不完整，原列表已保留。');
      state.market=data.market.map(pluginFromResponse);state.marketLoaded=true;
      const health=data.source_health||{};
      if(element('market-health'))element('market-health').textContent=health.ok===false?`市场来源暂不可用：${health.error||'请重试'}`:health.note||(health.configured===false?'尚未配置外部市场索引，可导入 ZIP 或填写已有 HTTPS 插件地址。':'已读取外部市场索引，安装前请核对版本与来源。');
      paintList();
    }catch(error){if(version===state.marketVersion&&element('market-health'))element('market-health').textContent=`市场来源暂不可用：${error.message}。已安装插件仍可管理。`;}
  }
  function paintDetail(){
    const data=state.detail;const plugin=data?.plugin;if(!plugin)return;
    element('detail-title').textContent=plugin.name;element('detail-description').textContent=plugin.description;
    element('detail-state').textContent=`${pluginOrigin(plugin)} · ${pluginStateLine(plugin)}`;
    const actions=element('detail-actions');actions.replaceChildren();
    if(plugin.installed){
      actions.append(mutationButton(plugin.enabled?'停用插件':'启用插件',()=>toggle(plugin),plugin.enabled?'btn-secondary':'btn-primary'));
      if(plugin.origin==='system')actions.append(mutationButton('重置插件配置',()=>resetImage(plugin),'btn-ghost'));
      else actions.append(mutationButton('卸载…',()=>prepareUninstall(plugin),'btn-ghost btn-danger'));
      if(plugin.available_version&&plugin.update_url)actions.append(mutationButton(`审阅来源版本 ${plugin.available_version}`,()=>{
        if(globalThis.confirm?.(`当前来源版本 ${plugin.version}，索引提供 ${plugin.available_version}。安装这个来源包？已有角色正文、已保存作品与外观版本保留，之后按需审阅采用。`))installUrl(plugin.update_url,plugin.update_sha256);
      },'btn-secondary'));
    }else if(plugin.download_url){actions.append(mutationButton('下载并安装',()=>installUrl(plugin.download_url,plugin.sha256),'btn-primary'));}
    else actions.append(button('导入插件 ZIP',()=>{showList('market');element('install').open=true;element('install-file')?.focus?.();},'btn-secondary'));
    if(pluginIsImage(plugin)){imageEditor.show(plugin,data);artworks.close();}
    else{
      artworks.updatePlugin(plugin);
      const list=element('character-list');list.replaceChildren(...plugin.profiles.map(character=>{
        const row=make('article',null,'notify-plugin-character-row');const text=make('div');text.append(make('strong',character.name||character.id),make('p',character.description||'','settings-help-text'));
        const adopted=state.plugins.find(item=>item.id===plugin.id)?.members.find(item=>item.character_id===character.id&&!item.deleted);
        const controls=make('div',null,'notify-plugin-actions');controls.append(button('查看作品',()=>openSource({character_id:character.id}),'btn-secondary compact-btn'));
        if(adopted)controls.append(button('编辑外观',()=>openDesign(character.id),'btn-ghost compact-btn'));
        else controls.append(mutationButton('采用角色资料',()=>adoptCharacter(character),'btn-ghost compact-btn'));
        text.append(make('small',adopted?`${adopted.enabled?'采用':'单独停用'}${!plugin.enabled?' · 所属插件已停用':''}`:'候选资料 · 尚未采用','settings-help-text'));
        row.append(text,controls);return row;
      }));
      if(!plugin.profiles.length)list.append(make('p',plugin.installed?'此插件暂无可用角色资料。':'安装后可以浏览完整角色和作品目录。','settings-help-text'));
    }
    const source=element('detail-source');source.replaceChildren(make('p',`${plugin.origin==='system'?'随程序版本更新':`资料版本 ${plugin.version||'未提供'}`} · ${plugin.author||'来源署名未提供'}`),link(plugin.homepage,'查看插件来源'));
    view.layout();availabilityChanged();
  }
  async function openDetail(id,{focus=true}={}){
    if(!state.loaded)await refresh({keepDetail:false});
    const version=++state.detailVersion;
    if(state.selectedId!==id){
      artworks.close();state.detail=null;state.content='characters';
      if(element('content-design'))element('content-design').hidden=true;
      element('character-list')?.replaceChildren();element('detail-actions')?.replaceChildren();
      element('detail-title').textContent='正在读取插件…';element('detail-description').textContent='';element('detail-state').textContent='';
    }
    state.screen='detail';state.selectedId=id;state.confirmation=null;
    state.detailLoading=true;view.layout();availabilityChanged();
    const fromMarket=mergeMarket().find(plugin=>plugin.id===id);
    if(fromMarket&&!fromMarket.installed){state.detailLoading=false;state.detail={...state.binding,plugin:fromMarket};paintDetail();if(focus)element('detail-title')?.focus?.();return;}
    try{
      const data=await query({action:'detail',plugin_id:id});
      if(version!==state.detailVersion||!sameSharedBinding(data,getView()))return;
      const plugin={...fromMarket,...pluginFromResponse(data.plugin)};
      if(!Array.isArray(data.characters))throw new Error('插件角色列表响应不完整。');
      plugin.profiles=data.characters;
      plugin.source_id=data.source?.descriptor?.id||'';
      state.detail={...data,plugin};state.detailLoading=false;paintDetail();if(focus)element('detail-title')?.focus?.();
    }catch(error){if(version===state.detailVersion){state.stale=true;message(error.message);availabilityChanged();}}
    finally{if(version===state.detailVersion){state.detailLoading=false;availabilityChanged();}}
  }

  async function commit(action,payload,expectedRevision,binding=state.binding,{refresh:shouldRefresh=true}={}){
    if(!writable(binding))throw new Error(state.pending?'原插件操作待核对，请先重新核对结果。':'插件暂不可写，请重新读取状态或完成初始化。');
    const operation=operationKey(state.epoch);const body={action,...payload,expected_revision:expectedRevision,operation};
    const pending={body:structuredClone(body),binding:sharedBinding(binding),checked:false};state.busy=true;message('正在保存…');availabilityChanged();
    let received=false;
    try{
      const result=await write('plugin_write',body,binding);received=true;
      if(!receiptMatches(result?.data?.receipt,operation))throw new Error('插件写入结果缺少原操作回执。');
      if(!sameSharedBinding(result,getView()))throw new Error('保存节点已变化，原操作仍待核对。');
      if(result.data.publication==='pending'){state.pending=pending;state.publication='pending';message('操作已保存，仍待发布；请核对原操作，不会重复提交。');return null;}
      if(action==='sticker_import'&&(result.data.local_import?.available!==true||result.data.local_import?.phase!=='ready')){state.pending={...pending,checked:!!result.data.local_import,repair:result.data.local_import?result.data:null};message('作品资料已保存，保存节点的图片仍待恢复。核对后可恢复原导入。');return null;}
      state.pending=null;state.publication='current';message(result.message||'插件操作已保存。');
      if(shouldRefresh)await refresh();return result.data;
    }catch(error){
      if(action==='sticker_import'&&error?.body?.data?.outcome==='not_committed'&&error.body.data.local_import?.phase==='staged_uncommitted'){
        state.pending=pending;message('图片已暂存，作品资料未保存；请核对原操作后取消暂存。原选择与草稿保留。');return null;
      }
      if(received||sharedOutcomeUnknown(error)){state.pending=pending;if(error?.body?.data?.outcome==='committed')state.publication='pending';message('原插件操作结果待核对；草稿和选择已保留，不会重复提交。');return null;}
      message(error.message);throw error;
    }finally{state.busy=false;availabilityChanged();}
  }
  async function recover(){
    if(!state.pending||state.busy)return;const pending=state.pending;pending.staged=null;pending.repair=null;state.busy=true;availabilityChanged();
    try{
      const data=await query({action:'operation',operation:pending.body.operation},pending.binding);
      pending.checked=true;
      if(pending.cancelRequested&&data.receipt===null&&data.outcome==='not_committed'&&data.local_import?.phase==='absent'){
        state.abandoned.push(pending);state.pending=null;artworks.invalidateImportTargets();await refresh();message('原暂存素材已不存在，未发现共享提交；原选择与草稿保留，未重新提交导入。');return;
      }
      if(pending.body.action==='sticker_import'&&data.receipt===null&&data.outcome==='not_committed'&&data.local_import?.phase==='staged_uncommitted'&&data.local_import.item&&Number.isSafeInteger(data.gallery_revision)){
        pending.staged=data;pending.repair=null;message('图片仅已暂存，作品资料尚未保存，当前不能作为表情发送。可以取消此暂存；原选择与草稿保留。');return;
      }
      if(!receiptMatches(data.receipt,pending.body.operation)||data.publication==='pending')throw new Error('原操作结果尚未完成发布，请保留原操作继续核对。');
      pending.staged=null;
      if(pending.body.action==='sticker_import'&&(data.local_import?.available!==true||data.local_import?.phase!=='ready')){pending.repair=data;message('已确认原导入资料，保存节点的图片仍待恢复；可恢复原导入，不会新建操作或重复收录。');return;}
      state.pending=null;state.publication='current';artworks.resolved(pending.body);await refresh();message('已确认原操作结果；未重复提交。');
    }catch(error){pending.checked=true;message(`${error.message} 原草稿和操作仍保留。`);}
    finally{state.busy=false;availabilityChanged();}
  }
  async function cancelImport(){
    const pending=state.pending;const staged=pending?.staged;
    if(!staged||state.busy||!sameSharedBinding(pending.binding,getView()))return;
    if(!globalThis.confirm?.('取消这次尚未保存作品资料的图片暂存？原作品选择和外观草稿保留，不会重新提交导入。'))return;
    state.busy=true;pending.staged=null;pending.cancelRequested=true;availabilityChanged();
    try{
      const result=await write('plugin_write',{action:'import_cancel',operation:pending.body.operation,expected_revision:staged.gallery_revision,plugin_id:pending.body.plugin_id},pending.binding);
      const operation=result?.data?.operation;
      if(!sameSharedBinding(result,pending.binding)||result.data?.outcome!=='cancelled'||operation?.id!==pending.body.operation.id||operation?.epoch!==pending.body.operation.epoch)throw new Error('暂存取消结果仍待核对，请读取原操作结果。');
      state.pending=null;artworks.invalidateImportTargets();await refresh();message('已取消这次图片暂存；作品资料未保存，原选择与草稿保留。');
    }catch(error){message(`${error.message} 原操作仍保留，请重新核对，不会重复导入。`);}
    finally{state.busy=false;availabilityChanged();}
  }
  async function repairImport(){
    const pending=state.pending;if(!pending?.repair||state.busy||!sameSharedBinding(pending.binding,getView()))return;
    state.busy=true;availabilityChanged();
    try{
      const result=await write('plugin_write',{action:'import_recover',operation:pending.body.operation,expected_revision:pending.repair.gallery_revision,plugin_id:pending.body.plugin_id},pending.binding);
      if(!receiptMatches(result?.data?.receipt,pending.body.operation)||result.data.local_import?.available!==true||result.data.local_import?.phase!=='ready')throw new Error('原导入图片仍待恢复，请核对原操作。');
      state.pending=null;state.publication='current';artworks.resolved(pending.body);await refresh();message('原导入图片已恢复，群使用规则保持原设置。');
    }catch(error){message(error.message);}
    finally{state.busy=false;availabilityChanged();}
  }
  async function initialize(){
    if(state.busy||state.pending||!canWrite())return;
    try{
      const preview=await query({action:'initialize_preview'});
      if(!preview.readiness?.all_members_ready||!preview.operation_epoch){message(preview.message||preview.reason||'先在学习与审查中完成管理初始化，并等待各节点就绪。');return;}
      if(!globalThis.confirm?.('启用插件管理，并保留当前图片生成设置与启用状态？新角色资料不会自动安装。'))return;
      const operation=operationKey(preview.operation_epoch);
      const body={action:'activate',operation,expected_revision:preview.revision||0,expected_config_revision:preview.expected_config_revision};
      state.busy=true;availabilityChanged();let received=false;
      try{
        const result=await write('plugin_write',body,sharedBinding(preview));received=true;
        if(!receiptMatches(result.data?.receipt,operation))throw new Error('初始化回执仍待核对。');
        await refresh();message('插件管理已启用，原图片设置已保留。');
      }catch(error){if(received||sharedOutcomeUnknown(error))state.pending={body,binding:sharedBinding(preview),checked:false};message(error.message);}
      finally{state.busy=false;availabilityChanged();}
    }catch(error){message(error.message);}
  }
  async function toggle(plugin){
    try{
      const impact=plugin.enabled?await query({action:'impact',plugin_id:plugin.id}):null;
      if(plugin.enabled&&!globalThis.confirm?.(`停用「${plugin.name}」？${impact?.affected_count||0} 项受管理资料及相关能力将停止使用，已保存内容保留。`))return;
      await commit('toggle',{plugin_id:plugin.id,enabled:!plugin.enabled,...(impact?{impact_hash:impact.impact_hash}:{})},plugin.revision,state.binding);
    }catch{}
  }
  async function resetImage(plugin){
    if(!globalThis.confirm?.('停用图片生成并重置它的规划线路、图像型号和额度设置？共用提供商、消费记录和图库图片保留。'))return;
    try{await commit('reset_image_settings',{},plugin.revision,state.binding);}catch{}
  }
  async function adoptCharacter(character){
    try{
      const current=await read('character_detail',{id:character.id},state.binding).catch(error=>error.status===404?{data:null}:Promise.reject(error));
      const revision=current.data?.revision||0;
      if(revision&&!globalThis.confirm?.(`「${character.name||character.id}」已有资料。保留当前正文并纳入插件管理？之后将受插件启停控制。`))return;
      await commit('adopt',{plugin_id:state.detail.plugin.id,characters:[{character_id:character.id,expected_revision:revision,adopt_existing:revision>0,enabled:current.data?.status!=='disabled',...(revision?{profile:current.data.profile}:{})}]},state.detail.plugin.revision,state.binding);
    }catch(error){message(error.message);}
  }
  async function prepareUninstall(plugin){
    try{
      const data=await query({action:'impact',plugin_id:plugin.id});
      state.confirmation={plugin,data,binding:state.binding};const host=element('confirmation');view.layout();
      host.replaceChildren(make('h3',`卸载「${plugin.name}」`),make('p','可将资料与已保存作品保留为独立内容，或删除插件管理的内容。保留后恢复各资料原有启用意图，插件重新安装也不会自动认领它们。'));
      const items=data.members;
      if(!Array.isArray(items))throw new Error('卸载影响响应不完整，请重新读取。');
      const mode=select([['keep','默认保留为独立资料'],['delete','默认删除插件资料']],'keep');mode.dataset.dispositionMode='';host.append(field('卸载处理',mode));
      const list=make('div',null,'notify-plugin-dispositions');
      for(const item of items){const choice=select([['','按默认处理'],['keep','保留为独立资料'],['delete','删除此资料']], '');choice.dataset.dispositionId=`${item.kind}:${item.id}`;list.append(field(`${{character:'角色',artwork:'作品',design:'外观'}[item.kind]||item.kind} · ${item.name||item.id}${item.modified?' · 已有手工修改':''}`,choice));}
      host.append(list);
      if(data.references?.length)host.append(make('p',`将影响 ${data.references.length} 条现存关联，请核对后确认。`,'settings-help-text'));
      const confirm=mutationButton('确认卸载',()=>uninstall(),'btn-secondary btn-danger');host.append(confirm,button('取消',()=>{state.confirmation=null;view.layout();},'btn-ghost'));
      availabilityChanged();
    }catch(error){message(error.message);}
  }
  async function uninstall(){
    const held=state.confirmation;if(!held)return;
    const dispositions=Object.fromEntries([...(element('confirmation')?.querySelectorAll('[data-disposition-id]')||[])].filter(node=>node.value).map(node=>[node.dataset.dispositionId,node.value]));
    const mode=element('confirmation')?.querySelector('[data-disposition-mode]')?.value||'keep';
    try{const result=await commit('uninstall',{plugin_id:held.plugin.id,impact_hash:held.data.impact_hash,dispositions,mode},held.data.expected_revision,held.binding,{refresh:false});if(result){showList();await refresh({keepDetail:false});}}catch{}
  }
  async function installUrl(value,sha256){
    const url=pluginUrl(value||element('install-url')?.value);
    if(!url||!url.startsWith('https:')){message('填写可用的 HTTPS 插件 ZIP 地址。');return;}
    try{const result=await commit('install',{url,...(sha256?{expected_sha256:sha256}:{})},state.revision,state.binding);if(result)showList('installed');}catch{}
  }
  async function installFile(){
    const file=element('install-file')?.files?.[0];const problem=pluginPackageProblem(file);if(problem){message(problem);return;}
    try{
      const binding=state.binding;const bytes=new Uint8Array(await file.arrayBuffer());if(!sameSharedBinding(binding,getView()))throw new Error('保存节点已变化，请重新读取。');
      let binary='';for(let offset=0;offset<bytes.length;offset+=32768)binary+=String.fromCharCode(...bytes.subarray(offset,offset+32768));
      const result=await commit('install',{zip_base64:btoa(binary)},state.revision,binding);if(result)showList('installed');
    }catch(error){message(error.message);}
  }
  async function openSource(options={}){
    if(state.detailLoading)return;
    let plugin=state.detail?.plugin;
    if(!plugin||pluginIsImage(plugin))plugin=state.plugins.find(item=>!pluginIsImage(item)&&item.installed);
    if(!plugin){showList('market');message('先安装角色资料插件，再浏览来源作品。');element('install').open=true;element('install-file')?.focus?.();return;}
    if(state.selectedId!==plugin.id)await openDetail(plugin.id,{focus:false});
    if(state.detail?.plugin?.id!==plugin.id)return;
    artworks.open(state.detail.plugin,state.binding,{mode:'catalogue',...options});
    state.content='artworks';view.layout();
    element('artwork-panel')?.scrollIntoView?.({block:'start'});
  }
  async function openDesign(characterId){
    state.content='design';artworks.close();
    if(element('content-design'))element('content-design').hidden=false;
    view.layout();
    const version=state.detailVersion;await designEditor.open(characterId,state.binding);
    if(version===state.detailVersion&&state.screen==='detail'&&state.content==='design')element('design-panel')?.scrollIntoView?.({block:'start'});
  }
  function showStandaloneDesign(){
    state.screen='design';state.selectedId='';state.detailVersion++;state.detailLoading=false;state.detail=null;state.confirmation=null;artworks.close();
    element('detail-title').textContent='角色外观版本';element('detail-description').textContent='保存角色描述、外观版本与参考图。';
    element('detail-actions')?.replaceChildren();element('detail-state').textContent='共用角色资料 · 每个外观版本独立保存';
    view.layout();
  }
  function openSaved(){
    state.screen='saved';state.selectedId='';state.detailVersion++;state.detailLoading=false;state.detail=null;state.confirmation=null;
    element('detail-title').textContent='已保存作品';element('detail-description').textContent='包含插件管理的作品与卸载后保留的独立资料。';
    element('detail-state').textContent='已保存作品资料 · 图片需另行导入图库或保存为参考';element('detail-actions').replaceChildren();
    element('detail-source').replaceChildren();
    view.layout();
    artworks.open({id:'',profiles:[],enabled:false},state.binding,{mode:'selected',character_id:'',types:[]});
    element('detail-title')?.focus?.({preventScroll:true});
  }
  function showList(tab=state.tab){
    const previousId=state.selectedId;
    state.tab=tab;state.screen='list';state.selectedId='';state.detail=null;state.detailVersion++;state.detailLoading=false;state.confirmation=null;
    artworks.close();paintList();
    const target=[...(element('list')?.querySelectorAll('[data-plugin-detail]')||[])].find(control=>control.dataset.pluginDetail===previousId);
    (target||element(tab==='market'?'tab-market':'tab-installed'))?.focus?.({preventScroll:true});
  }
  async function open(options={}){
    activateNotifyPage('resources/plugins',{doc,focus:true});state.visible=true;
    if(!state.loaded)await refresh({keepDetail:false});
    if(options.plugin_id)await openDetail(options.plugin_id);
    if(options.purpose==='design'&&options.character_id){
      showStandaloneDesign();
      await designEditor.open(options.character_id,state.binding);
    }else if(options.types||options.character_id||options.purpose==='meme')await openSource(options);
    if(element('return-usage'))element('return-usage').hidden=options.returnTo!=='analytics';
  }
  function wire(){
    imageEditor.wire();artworks.wire();designEditor.wire();
    element('refresh')?.addEventListener('click',()=>refresh());element('initialize')?.addEventListener('click',initialize);
    element('market-read')?.addEventListener('click',market);
    for(const tab of ['market','installed'])element(`tab-${tab}`)?.addEventListener('click',()=>{showList(tab);if(tab==='market'&&!state.marketLoaded)market();});
    element('query')?.addEventListener('input',()=>{state.query=element('query').value;paintList();});element('kind')?.addEventListener('change',()=>{state.kind=element('kind').value;paintList();});
    element('install-submit')?.addEventListener('click',installFile);element('install-url-submit')?.addEventListener('click',()=>installUrl());
    element('recover')?.addEventListener('click',recover);
    element('repair-import')?.addEventListener('click',repairImport);
    element('cancel-import')?.addEventListener('click',cancelImport);
    element('end-wait')?.addEventListener('click',()=>{if(state.pending?.checked&&globalThis.confirm?.('结束原操作等待？这不会确认成功或失败，也不会重复提交；草稿保持原样。')){state.abandoned.push(state.pending);state.pending=null;message('已结束原操作等待，原结果仍未确定；原操作证据保留，请重新读取后比较。');availabilityChanged();}});
    element('detail-back')?.addEventListener('click',()=>showList());
    element('browse-all')?.addEventListener('click',()=>openSource());
    element('content-artworks')?.addEventListener('click',()=>openSource());
    element('content-characters')?.addEventListener('click',()=>{state.content='characters';artworks.close();view.layout();});
    element('content-design')?.addEventListener('click',()=>{state.content='design';artworks.close();view.layout();});
    element('saved-works')?.addEventListener('click',async()=>{if(!state.loaded)await refresh({keepDetail:false});if(state.loaded)openSaved();});
    element('browse-memes')?.addEventListener('click',()=>openSource({types:['meme'],character_id:'deepseek.whale'}));
    element('return-usage')?.addEventListener('click',()=>doc.dispatchEvent?.(new CustomEvent('bilistream:show-ai-usage')));
    doc.addEventListener?.('bilistream:notify-page-change',event=>{state.visible=event.detail?.page==='resources/plugins';if(state.visible&&!state.loaded)refresh();});
    doc.addEventListener?.('bilistream:open-plugin',event=>open(event.detail||{}));
    for(const node of doc.querySelectorAll?.('[data-plugin-open]')||[])node.addEventListener('click',()=>open({plugin_id:node.dataset.pluginOpen||undefined,purpose:node.dataset.pluginPurpose,types:node.dataset.pluginPurpose==='meme'?['meme']:undefined,character_id:node.dataset.pluginCharacter}));
    paintList();
  }
  return {wire,open,refresh,openDetail,availabilityChanged,commit,recover,state,imageEditor,artworks,designEditor};
}
