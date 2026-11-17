import { sharedBinding, sameSharedBinding } from './notify-shared.js';
import { ARTWORK_TYPES, createArtworkState, artworkQuery, artworkSelectionKey, catalogueArtwork, savedArtwork, galleryImportTargets, sourceHealthLine } from './notify-plugin-state.js';
import { pluginDom } from './notify-plugin-dom.js';
import { nodeManagementUrl } from './notify-management.js';

export function createPluginArtworkBrowser({doc,getView,getConfig,getPlugins,canWrite,read,commit,onReference,onManageGallery,onBrowseSource}) {
  const element = key => doc.getElementById(`notify-plugin-artwork-${key}`);
  const {make,button,input,image,link} = pluginDom(doc);
  const state = createArtworkState();
  let plugin = null;
  let queryTimer;
  let active = false;
  let working = false;
  let galleryData = null;
  let galleryLoading = false;
  let galleryVersion = 0;
  const message = text => { if(element('message'))element('message').textContent=text; };
  const writable = () => active && !working && !state.loading && !state.stale && canWrite() && sameSharedBinding(state.binding,getView());
  const request = async payload => { const result=await read('plugin_read',payload,state.binding);if(!result?.data)throw new Error('作品响应不完整。');return result.data; };
  const galleryCurrent = () => galleryData && sameSharedBinding(galleryData,state.binding) && sameSharedBinding(galleryData,getView());
  const importTarget = () => {
    if(!galleryCurrent())return null;
    const pack=galleryData.packs.find(pack=>pack.id===element('target-pack')?.value);
    return pack && Object.hasOwn(pack.categories,element('target-category')?.value) ? pack : null;
  };
  const importProblem = () => {
    const sources=getPlugins?.()||[plugin];
    for(const entry of state.selected.values()){
      const source=sources.find(source=>source?.id===entry.plugin_id&&source.installed!==false);
      if(!entry.plugin_id||!source)return '所选作品包含独立保留资料或已卸载的来源。请回到来源作品库核对后再导入。';
      if(!source.enabled)return `先启用「${source.name||source.id}」，再导入它的原图。`;
    }
    return '';
  };

  function paintSelection() {
    if(element('selected-count'))element('selected-count').textContent = `已选 ${state.selected.size} 件`;
    if(element('adopt'))element('adopt').hidden = state.mode==='selected';
    if(element('adopt'))element('adopt').disabled = !writable() || state.mode==='selected' || !state.selected.size || !state.selectedCurrent(getView());
    const problem=importProblem();
    if(element('import')){element('import').disabled = !writable() || galleryLoading || !!problem || !state.selected.size || !state.selectedCurrent(getView()) || Boolean(galleryCurrent()&&!importTarget());element('import').title=problem;}
    if(element('import-help')){element('import-help').textContent=problem;element('import-help').hidden=!problem;}
    if(element('import'))element('import').textContent=element('import-fields')?.hidden?'导入到表情图库':'确认导入到表情图库';
    if(element('clear'))element('clear').disabled = working || !state.selected.size;
    if(element('select-page'))element('select-page').disabled = working || state.loading;
    for(const key of ['import-name','import-tags'])if(element(key))element(key).disabled=working;
    for(const [key,available] of [['target-pack',galleryCurrent()&&galleryData.packs.length],['target-category',importTarget()]])if(element(key))element(key).disabled=working||galleryLoading||!available;
    if(element('target-refresh'))element('target-refresh').disabled=working||galleryLoading||!sameSharedBinding(state.binding,getView());
  }

  function paint() {
    const host = element('grid');if(!host)return;
    host.replaceChildren(...state.items.map(work=>{
      const card=make('article',null,'notify-plugin-artwork-card notify-resource-artwork-card');card.dataset.workId=work.id;
      card.dataset.selected=String(state.selected.has(artworkSelectionKey(work,state.source_id)));
      const preview=button('',()=>openDetail(work),'notify-plugin-artwork-preview');preview.setAttribute('aria-label',`查看「${work.title}」`);
      if(work.preview_url)preview.append(image(work.preview_url,work.title));else preview.append(make('span','暂无预览','settings-help-text'));
      const body=make('div',null,'notify-plugin-artwork-copy');
      const title=button(work.title,()=>openDetail(work),'notify-plugin-artwork-title');
      const meta=make('p',`${work.types.map(type=>ARTWORK_TYPES[type]||type).join(' / ')}${state.mode==='selected'?` · ${work.plugin_id?'由插件管理':'独立资料'}`:''}`,'notify-plugin-artwork-meta');
      const label=make('label',null,'notify-plugin-artwork-select');const check=input('','checkbox');
      check.checked=state.selected.has(artworkSelectionKey(work,state.source_id));check.disabled=working;
      check.setAttribute('aria-label',`选择「${work.title}」`);
      check.addEventListener('change',()=>{state.select(work,check.checked);card.dataset.selected=String(check.checked);paintSelection();});
      label.append(check,make('span','选择作品'));body.append(title,meta);
      if(work.author)body.append(make('p',work.author,'notify-resource-artwork-author'));
      body.append(label);card.append(preview,body);return card;
    }));
    if(element('empty')){
      element('empty').hidden=state.items.length>0;
      element('empty').textContent=state.loading?'正在读取作品目录…':state.total===0?state.mode==='selected'?'还没有已保存作品。先浏览来源，选择作品后保存到这里；也可直接导入表情图库。':'没有匹配的作品，可以调整筛选条件。':'尚未读取作品目录。';
    }
    if(element('summary'))element('summary').textContent=state.total==null?'作品按页读取，搜索覆盖完整目录。':`${state.total} 件匹配作品 · 第 ${state.page+1} 页 · 本页 ${state.items.length} 件`;
    if(element('health'))element('health').textContent=state.mode==='selected'?`作品资料从 ${state.binding?.writer||'保存节点'} 读取；原图文件按需保存到对应节点。`:sourceHealthLine(state.health);
    if(element('guide'))element('guide').textContent=state.mode==='selected'?'这里保存作品资料。选图发到聊天需先导入表情图库，再在目标节点保存使用规则。':'先按角色或类型浏览，再选择作品。保存资料、导入表情图库与绑定外观参考分别操作。';
    if(element('browse-source'))element('browse-source').hidden=state.mode!=='selected'||state.loading;
    if(element('prev'))element('prev').disabled=state.loading||state.page===0;
    if(element('next'))element('next').disabled=state.loading||!state.next;
    for(const [key,mode] of [['all','catalogue'],['saved','selected']])element(key)?.setAttribute('aria-pressed',String(state.mode===mode));
    if(element('all'))element('all').hidden=!plugin?.id;
    if(element('saved'))element('saved').hidden=!plugin?.id;
    if(element('scope'))element('scope').hidden=!plugin?.id;
    if(element('all'))element('all').disabled=!plugin?.id;
    if(element('refresh')){element('refresh').disabled=state.loading;element('refresh').textContent=state.mode==='selected'?'重新读取作品':'刷新来源目录';}
    for(const key of ['query','type','tags','author','sort'])if(element(key))element(key).disabled=state.mode==='selected';
    for(const label of element('panel')?.querySelectorAll('[data-artwork-catalogue-filter]')||[])label.hidden=state.mode==='selected';
    element('panel')?.setAttribute('aria-busy',String(state.loading));paintSelection();
  }

  async function refresh(page=0,force=false) {
    if(!plugin)return;
    clearTimeout(queryTimer);const version=++state.readVersion;state.detailVersion++;state.loading=true;message('');paint();
    if(element('detail'))element('detail').hidden=true;
    const authority=sharedBinding(getView());
    try{
      const query=artworkQuery(state,page?state.cursors[page]:null);
      const data=await request(state.mode==='selected'?{action:'selected',plugin_id:plugin.id,character_id:state.character_id,offset:page*25,limit:25}:{action:force?'refresh':'catalogue',...query});
      if(!active||version!==state.readVersion||!sameSharedBinding(authority,getView()))return;
      state.receive(data,page,data);paint();
    }catch(error){if(active&&version===state.readVersion){state.stale=true;message(error.message || '作品目录读取失败，已有列表和选择保留。');}}
    finally{if(version===state.readVersion){state.loading=false;paint();}}
  }

  async function openDetail(work) {
    const version=++state.detailVersion;const binding=state.binding;
    const host=element('detail');if(!host)return;
    host.hidden=false;host.replaceChildren(make('p','正在读取作品详情…','settings-help-text'));
    try{
      const data=await request(state.mode==='selected'?{action:'artwork',id:work.id}:{action:'work',plugin_id:plugin.id,source_id:state.source_id,work_id:work.work_id,catalogue_stamp:state.stamp});
      if(!active||version!==state.detailVersion||!sameSharedBinding(binding,getView()))return;
      const detail=state.mode==='selected'?savedArtwork(data.artwork):catalogueArtwork(data.work);
      const head=make('div',null,'notify-plugin-artwork-detail-head');head.append(make('h4',detail.title),button('关闭详情',()=>{state.detailVersion++;host.hidden=true;},'btn-ghost compact-btn'));
      const preview=make('div',null,'notify-plugin-artwork-detail-image');if(detail.preview_url)preview.append(image(detail.preview_url,detail.title));
      const source=make('details',null,'disclosure-panel disclosure-panel--detail');source.append(make('summary','作者、来源与授权'));
      const facts=make('dl',null,'notify-plugin-source-facts');
      for(const [name,value] of [['原作者',detail.author||'未标注'],['投稿署名',detail.credit||'未标注'],['授权',detail.license_label||detail.rights?.license||detail.license||'未标注'],['授权备注',detail.license_note||'未记录']]){
        const row=make('div');row.append(make('dt',name),make('dd',value));facts.append(row);
      }
      source.append(facts,link(detail.work_url,'打开作品页'),link(detail.source_url,'原始来源'));
      const actions=make('div',null,'notify-plugin-actions');
      actions.append(button(state.selected.has(artworkSelectionKey(work,state.source_id))?'取消选择':'选择这件作品',()=>{
        state.select({...work,...detail},!state.selected.has(artworkSelectionKey(work,state.source_id)));paint();openDetail(detail);
      }));
      if(state.mode==='selected'&&onReference){
        if(detail.reference)actions.append(button('加入当前外观参考',()=>onReference(detail,state), 'btn-ghost'));
        else actions.append(button('保存为角色参考',()=>bindArtwork(detail),'btn-ghost'));
        actions.append(button('移除已保存作品',()=>removeArtwork(detail),'btn-ghost btn-danger'));
      }
      host.replaceChildren(head,preview,make('p',detail.description||'此作品未填写描述。','notify-character-description'),actions,source);head.querySelector?.('h4')?.focus?.();
    }catch(error){if(version===state.detailVersion)host.replaceChildren(make('p',error.message,'settings-help-text'),button('关闭详情',()=>{host.hidden=true;},'btn-ghost'));}
  }

  function filtersChanged() {
    for(const key of ['character','query','type','tags','author','sort'])if(element(key))state[key==='character'?'character_id':key]=element(key).value;
    state.cursors=[null];state.next=null;clearTimeout(queryTimer);queryTimer=setTimeout(()=>refresh(),200);
  }

  async function adopt() {
    if(!writable()||!state.selected.size||!state.selectedCurrent(getView()))return;
    working=true;message('正在保存所选作品…');paintSelection();
    const chosen=[...state.selected.entries()];let count=0;
    try{
      for(const [key,entry] of chosen){
        const roles=(entry.character_id?[entry.character_id]:entry.work.character_ids).map(character_id=>({character_id,variant:''}));
        const value=await commit('selection_save',{plugin_id:entry.plugin_id,source_id:entry.source_id,work_id:entry.work.work_id,
          catalogue_stamp:entry.catalogue_stamp,work_digest:entry.work.work_digest,roles},0,entry.binding,{refresh:false});
        if(!value)break;state.selected.delete(key);count++;
      }
      message(`${count} 件作品已保存。${state.selected.size?'其余选择保留，可核对结果后继续。':''}`);
    }catch(error){message(`${count} 件已保存；${error.message}。剩余选择保留。`);}
    finally{working=false;paint();}
  }

  async function bindArtwork(work){
    const character=state.character_id||work.roles?.[0]?.character_id;
    if(!character){message('先选择对应角色，再保存这件作品为角色参考。');return;}
    if(!writable())return;
    try{
      const result=await commit('reference_bind',{plugin_id:work.plugin_id||'',artwork_id:work.id,character_id:character},work.revision,state.binding);
      if(result){message('参考图片已保存，重新读取已保存作品后可加入外观版本。');await refresh(state.page);}
    }catch(error){message(error.message);}
  }

  async function removeArtwork(work){
    if(!writable()||!globalThis.confirm?.(`移除已保存作品「${work.title}」？已采用它的外观或图库依赖需先处理。`))return;
    try{
      const result=await commit('selection_delete',{id:work.id},work.revision,state.binding,{refresh:false});
      if(result){state.selected.delete(artworkSelectionKey(work,state.source_id));state.detailVersion++;element('detail').hidden=true;await refresh(0);}
    }catch(error){message(error.message);}
  }

  function paintImportTargets() {
    const packs=galleryData?.packs||[];const target=element('target-pack');if(!target)return;
    const emptyPack=make('option','尚无表情包');emptyPack.value='';
    const old=target.value;target.replaceChildren(...(packs.length?packs.map(pack=>{const option=make('option',pack.name);option.value=pack.id;return option;}):[emptyPack]));
    target.value=packs.some(pack=>pack.id===old)?old:packs[0]?.id||'';
    const categories=element('target-category');const pack=packs.find(pack=>pack.id===target.value);
    const rows=Object.entries(pack?.categories||{});const oldCategory=categories?.value;
    const emptyCategory=make('option','尚无分类');emptyCategory.value='';
    categories?.replaceChildren(...(rows.length?rows.map(([id,meta])=>{const option=make('option',id);option.value=id;option.title=meta.description;return option;}):[emptyCategory]));
    if(categories)categories.value=rows.some(([id])=>id===oldCategory)?oldCategory:rows[0]?.[0]||'';
    const writer=galleryData?.saving_node||state.binding?.writer||'尚未读取';
    if(element('saving-node'))element('saving-node').textContent=`导入到 ${writer} 的图库。表情包与图片按节点保存，其他节点新建的包不会自动出现在这里。`;
    if(element('target-status'))element('target-status').textContent=!packs.length?`${writer} 还没有表情包。请在该节点的「图库与素材」新建包和分类，再重新读取目标。`:!rows.length?'这个包还没有分类，请先在图库新建分类，再重新读取目标。':'';
    const config=getConfig?.();const local=config?.cluster?.node_id===writer;
    if(element('target-gallery'))element('target-gallery').hidden=!local;
    const management=element('target-management');const url=local?'':nodeManagementUrl(config,writer);
    if(management){management.hidden=!url;if(url)management.href=url;else management.removeAttribute('href');management.textContent=`打开 ${writer} 管理表情包`;}
    paintSelection();
  }

  async function refreshImportTargets() {
    if(!active||working||galleryLoading||!sameSharedBinding(state.binding,getView()))return;
    const version=++galleryVersion;const binding=state.binding;galleryLoading=true;galleryData=null;paintSelection();
    try{
      const data=galleryImportTargets(await request({action:'gallery_targets'}));
      if(!active||version!==galleryVersion||!sameSharedBinding(binding,state.binding)||!sameSharedBinding(binding,getView()))return;
      if(!sameSharedBinding(data,binding)||data.saving_node!==binding.writer)throw new Error('图库保存节点已变化，请重新读取目标。');
      galleryData=data;element('import-fields').hidden=false;paintImportTargets();message('');
    }catch(error){if(active&&version===galleryVersion)message(error.message||'图库目标读取失败，请重新读取目标。');}
    finally{if(version===galleryVersion){galleryLoading=false;paintSelection();}}
  }

  async function importStickers() {
    if(!writable()||galleryLoading||importProblem()||!state.selected.size||!state.selectedCurrent(getView()))return;
    const target=element('import-fields');
    if(target?.hidden||!galleryCurrent()){
      await refreshImportTargets();if(active&&galleryCurrent()&&!element('target-pack')?.disabled)element('target-pack')?.focus?.();return;
    }
    const pack=element('target-pack')?.value,category=element('target-category')?.value;
    if(!importTarget()){paintImportTargets();return;}
    const tags=String(element('import-tags')?.value||'').split(/[,，]/).map(value=>value.trim()).filter(Boolean);
    if(tags.length>4||tags.some(tag=>[...tag].length>8)){message('每张最多 4 个标签，每个最多 8 字。');return;}
    const chosen=[...state.selected.entries()];let count=0;working=true;paintSelection();
    try{
      for(const [key,entry] of chosen){
        const name=String(element('import-name')?.value||entry.work.title).trim();
        if(!name||[...name].length>64){message(`「${entry.work.title}」需要 1–64 字的图片名字，请填写后导入。`);break;}
        const value=await commit('sticker_import',{plugin_id:entry.plugin_id,source_id:entry.source_id,work_id:entry.work.work_id,...(entry.work.revision?{artwork_id:entry.work.id}:{}),
          catalogue_stamp:entry.catalogue_stamp,work_digest:entry.work.work_digest,pack_id:pack,category,name,tags,
          expected_gallery_revision:galleryData.revision},entry.work.revision||0,entry.binding,{refresh:false});
        if(!value)break;
        if(!Number.isSafeInteger(value.gallery_revision)){message('导入已提交，本机素材状态需重新读取核对；其余选择保留。');galleryData=null;break;}
        galleryData.revision=value.gallery_revision;state.selected.delete(key);count++;
      }
      message(`${count} 件已完成导入；群使用规则保持原设置。${state.selected.size?'其余选择仍保留。':''}`);
    }catch(error){message(`${count} 件已完成；${error.message}。其余选择保留，不会自动重试。`);}
    finally{working=false;paint();}
  }

  function open(value,binding,options={}) {
    galleryVersion++;galleryLoading=false;
    const changed=state.plugin_id!==value.id||state.source_id!==(value.source_id||options.source_id||'')||state.mode!==(options.mode||'catalogue');
    active=true;plugin=value;state.plugin_id=value.id;state.source_id=value.source_id||options.source_id||'';
    if(changed){state.items=[];state.total=null;state.stamp='';state.health=null;state.query='';state.author='';state.tags='';state.type='';state.character_id='';state.sort='newest';galleryData=null;if(element('import-fields'))element('import-fields').hidden=true;}
    state.binding=sharedBinding(binding);
    if(options.character_id!==undefined)state.character_id=options.character_id;
    if(options.types)state.type=options.types[0]||'';
    state.mode=options.mode||'catalogue';
    if(element('panel'))element('panel').hidden=false;
    const characters=value.profiles||[];
    const choices=[['','全部角色'],...characters.map(item=>[item.id,item.name||item.id])];
    if(state.character_id&&!choices.some(([id])=>id===state.character_id))choices.push([state.character_id,state.character_id]);
    const picker=element('character');if(picker){picker.replaceChildren(...choices.map(([id,label])=>{const option=make('option',label);option.value=id;return option;}));picker.value=state.character_id;}
    for(const key of ['type','query','tags','author','sort'])if(element(key))element(key).value=state[key];
    state.cursors=[null];state.next=null;
    refresh();
  }

  function availabilityChanged() {paintSelection();}
  function resolved(body){
    if(!['selection_save','sticker_import'].includes(body.action))return;
    const key=artworkSelectionKey({work_id:body.work_id},body.source_id);
    const held=state.selected.get(key);
    if(held&&held.work.work_digest===body.work_digest&&held.catalogue_stamp===body.catalogue_stamp)state.selected.delete(key);
    if(body.action==='sticker_import')galleryData=null;
    paint();
  }
  function wire() {
    for(const key of ['character','type','sort'])element(key)?.addEventListener('change',filtersChanged);
    for(const key of ['query','tags','author'])element(key)?.addEventListener('input',filtersChanged);
    element('prev')?.addEventListener('click',()=>refresh(state.page-1));element('next')?.addEventListener('click',()=>refresh(state.page+1));
    element('refresh')?.addEventListener('click',()=>refresh(0,state.mode==='catalogue'));
    element('browse-source')?.addEventListener('click',()=>onBrowseSource?.());
    for(const [key,mode] of [['all','catalogue'],['saved','selected']])element(key)?.addEventListener('click',()=>{
      if(mode==='catalogue'&&!plugin?.id)return;
      if(state.mode!==mode){state.items=[];state.total=null;state.stamp='';state.health=null;}
      state.mode=mode;state.cursors=[null];state.next=null;refresh();
    });
    element('clear')?.addEventListener('click',()=>{state.selected.clear();paint();});
    element('select-page')?.addEventListener('click',()=>{state.items.forEach(work=>state.select(work,true));paint();});
    element('adopt')?.addEventListener('click',adopt);element('import')?.addEventListener('click',importStickers);
    element('target-pack')?.addEventListener('change',paintImportTargets);
    element('target-category')?.addEventListener('change',paintSelection);
    element('target-refresh')?.addEventListener('click',refreshImportTargets);
    element('target-gallery')?.addEventListener('click',()=>onManageGallery?.());
  }
  return {wire,open,refresh,openDetail,adopt,importStickers,resolved,availabilityChanged,state,invalidateImportTargets(){galleryVersion++;galleryLoading=false;galleryData=null;},updatePlugin(value){if(plugin?.id===value.id)plugin=value;availabilityChanged();},close(){active=false;galleryVersion++;galleryLoading=false;clearTimeout(queryTimer);state.readVersion++;state.detailVersion++;state.loading=false;if(element('panel'))element('panel').hidden=true;}};
}
