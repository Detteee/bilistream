import { STICKER_IDS, STICKER_PATH, STICKER_PAGE_SIZE, stickerUiState, stickerBrowseItems, stickerCategoryLabel,
  stickerRuleSelection, normalizeStickerRules, filterStickerCommunity, stickerReviewDraft, STICKER_PERSPECTIVES, STICKER_SOURCE_LABELS } from './notify-llm-sticker-view.js';
import { indexHealthLine } from './notify-llm-resource.js';
import { modelRoleValues, modelRolePlan } from './notify-llm-view.js';
import { formatUtc8 } from './notify-state.js';
import { renderBiliStickers } from './notify-llm-bili-stickers.js';
import { publishNotifyScope } from './notify-scope-status.js';

export function renderStickerCollectionStatus(doc,state,current) {
  const ui=stickerUiState(state),el=doc.getElementById(STICKER_IDS['collect-state']);if(!el)return;
  const collection=ui.collectionDraft||{enabled:current?.collectImages===true,budget:current?.imageExtraHourly??6};
  const roles=state.modelRoleDraft||modelRoleValues(current),vision=modelRolePlan(current?.providers,roles.replyRoutes,roles.vision).vision;
  const usage=ui.collectionStatus;
  const counter=usage&&!ui.collectionDraft&&usage.extra_limit===Number(collection.budget)?(usage.extra_remaining===0?'额外调用额度已用完，正常接话仍继续。':`本小时额外调用已用 ${usage.extra_used} / ${usage.extra_limit} 次。`):`额外调用每小时最多 ${collection.budget} 次。`;
  const text=!collection.enabled?'图片收集已关闭。':!vision?'尚无可用的 Image View 模型，请到「模型与通道」设置；当前无法收集。':`${counter}${ui.collectionDraft?'设置尚未保存。':''}`;
  if(el.textContent!==text)el.textContent=text;
}

export function publishStickerScopes(doc,state,current) {
  const ui=stickerUiState(state),gallery=current?.stickerGallery || {packs:[],rules:normalizeStickerRules()};
  const pack=gallery.packs.find(pack=>pack.id===ui.pack);
  const dirty=ui.rulesDraft!==null && JSON.stringify(ui.rulesDraft)!==JSON.stringify(gallery.rules);
  const packDirty=ui.packDraft && (!ui.packDraft.edit||ui.packDraft.name!==pack?.name||ui.packDraft.enabled!==pack?.enabled);
  const categoryDirty=ui.categoryDraft && (!ui.categoryDraft.old||ui.categoryDraft.name!==ui.categoryDraft.old
    ||ui.categoryDraft.description!==(pack?.categories[ui.categoryDraft.old]?.description || ''));
  const reviewBaseline=ui.review.draft?stickerReviewDraft(ui.review.draft.item,gallery):null;
  const reviewDirty=reviewBaseline && ['pack_id','category','name','tags','usage','perspective'].some(key=>reviewBaseline[key]!==ui.review.draft[key]);
  for(const [id,label,target,changed] of [
    ['stickers-rules','图库使用规则','rule-save',dirty],
    ['stickers-pack','表情包设置','pack-editor',packDirty],
    ['stickers-category','图库分类','category-editor',categoryDirty],
  ])publishNotifyScope({id,label,target:STICKER_IDS[target],state:changed?'dirty':'clean'},doc);
  publishNotifyScope({id:'stickers-review',label:'图片审核',target:STICKER_IDS['review-editor'],
    state:ui.review.stale?'error':reviewDirty?'dirty':'clean',detail:ui.review.stale?'请重新读取并核对所选图片，原审核草稿保留。':''},doc);
  publishNotifyScope({id:'stickers-meaning',label:'图片群内理解',target:STICKER_IDS['meaning-editor'],
    state:ui.meaningDraft?.stale?'error':ui.meaningDraft && (ui.meaningDraft.usage!==ui.meaningDraft.item.understanding?.usage
      ||ui.meaningDraft.perspective!==ui.meaningDraft.item.understanding?.perspective)?'dirty':'clean'},doc);
}

export function renderStickerManager(doc,state,current,handlers,disabled = false) {
  const els=Object.fromEntries(Object.entries(STICKER_IDS).map(([key,id])=>[key,doc.getElementById(id)]));
  if(!els.library)return;
  const ui=stickerUiState(state), gallery=current?.stickerGallery || {packs:[],items:[],rules:normalizeStickerRules(),groups:[]};
  const node=(tag,text='',className='')=>{const el=doc.createElement(tag);el.textContent=text;if(className)el.className=className;return el;};
  const button=(label,action,className='')=>{const el=node('button',label,`btn-ghost compact-btn ${className}`);el.type='button';el.disabled=disabled;el.addEventListener('click',action);return el;};
  const options=(select,entries,value)=>{
    if(!select)return;
    select.replaceChildren(...entries.map(([id,label])=>{const option=node('option',label);option.value=id;option.selected=id===String(value);return option;}));
    select.value=String(value);
  };
  const set=(key,text)=>{if(els[key])els[key].textContent=text;};
  if(!gallery.packs.some(pack=>pack.id===ui.pack)) {
    ui.pack=gallery.packs[0]?.id || '';ui.category='*';ui.page=0;ui.selected.clear();
  }
  const pack=gallery.packs.find(pack=>pack.id===ui.pack), categories=Object.entries(pack?.categories || {});
  if(ui.category!=='*' && !pack?.categories[ui.category])ui.category='*';
  for(const tab of ['library','market','rules','review','collection'])if(els[tab])els[tab].hidden=ui.tab!==tab;
  const viewingNode=doc.defaultView?.configData?.cluster?.node_id||globalThis.window?.configData?.cluster?.node_id;
  set('scope',`当前图库${viewingNode?`位于 ${viewingNode}`:''}，表情包、图片和选包规则按节点保存；共用 AI 设置中的图片收集策略会同步。`);
  for(const el of doc.querySelectorAll('[data-sticker-tab]')) {
    const active=el.dataset.stickerTab===ui.tab;el.setAttribute('aria-pressed',String(active));el.classList.toggle('is-active',active);el.disabled=disabled;
  }
  for(const el of doc.getElementById('notify-llm-stickers')?.querySelectorAll('input,select,textarea,button') || [])el.disabled=disabled;
  const collection=ui.collectionDraft || {enabled:current?.collectImages===true,budget:current?.imageExtraHourly??6};
  if(els['collect-enabled'])els['collect-enabled'].checked=collection.enabled;
  if(els['collect-budget']){els['collect-budget'].value=String(collection.budget);els['collect-budget'].disabled=disabled||!collection.enabled;}
  renderStickerCollectionStatus(doc,state,current);
  options(els['browse-pack'],gallery.packs.map(pack=>[pack.id,`${pack.name}${pack.enabled?'':'（停用）'}`]),ui.pack);
  options(els['browse-category'],[['*','全部分类'],...categories.map(([id])=>[id,stickerCategoryLabel(id)])],ui.category);
  set('pack-title',pack?.name || '我的图库');
  els['pack-list']?.replaceChildren(...gallery.packs.map(entry=>{
    const row=button('',()=>{
      handlers.stickerBrowsePack?.(entry.id);
      [...els['pack-list'].children].find(choice=>choice.dataset.packId===ui.pack)?.focus?.({preventScroll:true});
    },'notify-sticker-pack-row');
    row.dataset.packId=entry.id;row.setAttribute('aria-pressed',String(entry.id===ui.pack));
    const count=gallery.items.filter(item=>item.pack_id===entry.id).length;
    const content=node('span','','notify-sticker-pack-copy');content.append(node('strong',entry.name),node('small',entry.enabled?'可在规则中选用':'已停用'));
    row.append(content,node('span',String(count),'notify-sticker-pack-count'));return row;
  }));
  if(els['pack-list']&&!gallery.packs.length)els['pack-list'].append(node('p','新建表情包，开始整理图片。','notify-resource-empty'));
  els['category-list']?.replaceChildren(...[['*','全部图片'],...categories.map(([id])=>[id,stickerCategoryLabel(id)])].map(([id,label])=>{
    const row=button(label,()=>{
      handlers.stickerBrowseCategory?.(id);
      [...els['category-list'].children].find(choice=>choice.dataset.category===ui.category)?.focus?.({preventScroll:true});
    },'notify-sticker-category-chip');
    row.dataset.category=id;row.setAttribute('aria-pressed',String(id===ui.category));return row;
  }));
  set('info',pack ? [pack.enabled?'已启用':'已停用',`${pack.version || ''}`,pack.description,pack.source && `来源：${pack.source.repo} · ${pack.source.ref}`,pack.author && `作者：${pack.author}`,pack.maintainer && pack.maintainer!==pack.author && `维护者：${pack.maintainer}`,pack.license && `许可：${pack.license}`].filter(Boolean).join(' · ') : '还没有表情包，可以新建或从资源广场安装。');
  set('export-note',pack?.export_skipped?`导出 ZIP 时会跳过 ${pack.export_skipped} 张限定群、参考专用、由插件管理或单独停用的图片。`:'');
  if(els['export-note'])els['export-note'].hidden=!pack?.export_skipped;
  const counter=doc.getElementById('notify-llm-sticker-count');if(counter)counter.textContent=`${gallery.packs.length} 个包 · ${gallery.items.length} 张`;
  if(gallery.error && els.error){els.error.hidden=false;els.error.textContent=gallery.error;}
  for(const key of ['pack-edit','pack-delete','pack-export','category-new'])if(els[key])els[key].disabled=disabled || !pack;
  for(const key of ['category-edit','category-delete','upload'])if(els[key])els[key].disabled=disabled || !pack || ui.category==='*';

  els['pack-editor'].hidden=!ui.packDraft;
  if(ui.packDraft) {
    for(const [key,field] of [['pack-id','id'],['pack-name','name']])if(els[key] && els[key].value!==ui.packDraft[field])els[key].value=ui.packDraft[field];
    els['pack-id'].readOnly=ui.packDraft.edit===true;
    els['pack-enabled'].checked=ui.packDraft.enabled!==false;
    els['pack-enabled'].parentElement.hidden=!ui.packDraft.edit;
  }
  els['category-editor'].hidden=!ui.categoryDraft;
  if(ui.categoryDraft)for(const [key,field] of [['category-name','name'],['category-description','description']])if(els[key] && els[key].value!==ui.categoryDraft[field])els[key].value=ui.categoryDraft[field];
  const all=stickerBrowseItems(gallery,ui.pack,ui.category,ui.filter), pages=Math.max(1,Math.ceil(all.length/STICKER_PAGE_SIZE));
  ui.page=Math.min(ui.page,pages-1);
  const shown=all.slice(ui.page*STICKER_PAGE_SIZE,(ui.page+1)*STICKER_PAGE_SIZE);
  ui.selected=new Set([...ui.selected].filter(id=>gallery.items.some(item=>item.id===id && item.pack_id===ui.pack)));
  const selectionStatus=()=>{
    set('selected-count',ui.selected.size ? `已选 ${ui.selected.size} 张` : '未选择图片');
    if(els.bulk)els.bulk.hidden=!ui.selected.size;
    for(const key of ['move','delete'])els[key].disabled=disabled || !ui.selected.size;
    els['select-page'].checked=shown.length>0 && shown.every(item=>ui.selected.has(item.id));
    els['select-page'].indeterminate=shown.some(item=>ui.selected.has(item.id)) && !els['select-page'].checked;
  };
  els.grid.replaceChildren(...shown.map(item=>{
    const tile=node('article','','notify-sticker-tile notify-resource-image-tile');tile.dataset.itemId=item.id;
    const localId=item.generated?.local_id ?? item.understanding?.local_id;
    const group=gallery.groups.find(group=>group.local_id===localId);
    const scope=item.reference_only ? '仅作角色参考，不作为聊天表情发送' : item.disabled ? '此图片已单独停用' : localId ? `仅供 ${group?.label || `群 ${localId}`} 使用` : item.plugin_owner ? '由来源插件管理，并按使用规则选用' : '按使用规则选用';
    const image=node('img');image.src=`${STICKER_PATH}/${encodeURIComponent(item.file)}`;image.alt=item.name;image.loading='lazy';image.decoding='async';
    const missing=node('span','图片暂不可用','notify-resource-image-fallback');missing.hidden=true;
    image.addEventListener('error',()=>{tile.classList.add('image-missing');image.hidden=true;missing.hidden=false;},{once:true});
    const check=node('input');check.type='checkbox';check.checked=ui.selected.has(item.id);check.disabled=disabled;check.setAttribute('aria-label',`选择 ${item.name}`);
    check.addEventListener('change',()=>{if(check.checked)ui.selected.add(item.id);else ui.selected.delete(item.id);selectionStatus();});
    const selection=node('label','','notify-resource-image-select');selection.append(check,node('span',`选择 ${item.name}`,'sr-only'));
    const title=node('span',item.name,'notify-sticker-image-name');title.title=item.name;
    const detail=node('details','','notify-sticker-detail disclosure-panel disclosure-panel--detail');
    const summary=node('summary','图片详情');summary.setAttribute('aria-label',`${item.name} 的图片详情`);
    const content=node('div','','notify-sticker-detail-body');
    const close=button('收起详情',()=>{detail.open=false;tile.classList.remove('is-expanded');ui.itemDetail=null;summary.focus();});
    function showDetail() {
      if(!detail.open) {tile.classList.remove('is-expanded');if(ui.itemDetail===item.id)ui.itemDetail=null;return;}
      ui.itemDetail=item.id;tile.classList.add('is-expanded');
      if(content.children.length)return;
      const original=node('img');original.src=image.src;original.alt=item.name;original.decoding='async';
      const metadata=node('dl');
      const values=[['所属包',pack?.name || '未记录'],['分类',stickerCategoryLabel(item.category)],['标签',item.tags.join('、') || '无'],
        ['所属包来源',pack?.source ? [pack.source.repo,pack.source.ref].filter(Boolean).join(' · ') || '未记录' : '未记录'],
        ...(item.generated ? [['图片来源',item.generated.source || '群内图片生成']] : []),
        ['群内用途',item.understanding?.usage || '未记录'],
        ['使用范围',scope],
        ...(item.understanding ? [['画面',item.understanding.facts?.visual || '未记录'],['视角',STICKER_PERSPECTIVES[item.understanding.perspective] || '不确定']] : [])];
      for(const [label,value] of values)metadata.append(node('dt',label),node('dd',value));
      content.append(original,metadata);
      if(typeof item.disabled==='boolean'&&!item.reference_only){
        const label=node('label','','notify-llm-check-row');const enabled=node('input');enabled.type='checkbox';enabled.checked=!item.disabled;enabled.disabled=disabled;
        enabled.setAttribute('aria-label',`允许「${item.name}」作为表情候选`);
        enabled.addEventListener('change',()=>{handlers.stickerSetDisabled?.(item,!enabled.checked);});
        label.append(enabled,node('span','允许作为表情候选'));content.append(label);
        if(item.plugin_owner)content.append(node('p','来源插件、素材所属包与群使用规则仍需允许使用。','settings-help-text'));
      }
      content.append(close);
    }
    detail.append(summary,content);detail.open=ui.itemDetail===item.id;
    detail.addEventListener('toggle',showDetail);
    detail.addEventListener('keydown',event=>{
      if(event.key==='Escape'&&detail.open){event.preventDefault();event.stopPropagation();close.click();}
    });
    const open=button('',()=>{detail.open=true;showDetail();summary.focus();},'notify-sticker-image-button');
    open.setAttribute('aria-label',`查看 ${item.name} 的完整图片与用途`);open.append(image,missing);
    tile.append(open,selection,title);if(ui.category==='*')tile.append(node('small',stickerCategoryLabel(item.category),'settings-help-text'));
    if(item.tags.length)tile.append(node('small',item.tags.join(' · '),'settings-help-text'));
    const states=node('div','','notify-resource-image-states');
    if(item.generated)states.append(node('small','生成图片'));
    if(item.reference_only)states.append(node('small','仅作角色参考'));
    if(item.disabled)states.append(node('small','单独停用'));
    if(item.plugin_owner)states.append(node('small','来源插件管理'));
    if(localId)states.append(node('small',scope));
    if(states.children.length)tile.append(states);
    const actions=node('div','','notify-resource-image-actions');
    const edit=button('改标签',event=>{event.preventDefault();event.stopPropagation();handlers.stickerEditTags?.(item);});
    edit.setAttribute('aria-label',`修改 ${item.name} 的标签`);actions.append(edit);
    if(item.understanding) {
      const meaning=button('编辑理解',event=>{event.preventDefault();event.stopPropagation();handlers.stickerMeaningEdit?.(item);});
      meaning.setAttribute('aria-label',`编辑 ${item.name} 的群内理解`);actions.append(meaning);
    }
    tile.append(actions,detail);showDetail();
    return tile;
  }));
  if(!shown.length){
    const empty=node('div','','notify-resource-empty');
    empty.append(node('strong',ui.filter?'没有匹配的图片':pack?'这个分类还没有图片':'尚未建立图库'),
      node('p',ui.filter?'换一个名字或标签，或清空搜索后查看全部图片。':pack?'选择或新建分类后，可上传图片；也可以从资源广场安装表情包。':'新建一个表情包，或到资源广场选择现成内容。'));
    els.grid.append(empty);
  }
  selectionStatus();set('count',`${all.length} 张${ui.category==='*'?'':` · ${pack?.categories[ui.category]?.description || ''}`}`);
  set('page-label',`${ui.page+1} / ${pages}`);els['page-prev'].disabled=disabled || ui.page===0;els['page-next'].disabled=disabled || ui.page>=pages-1;
  if(!gallery.packs.some(pack=>pack.id===ui.targetPack))ui.targetPack=ui.pack;
  options(els['target-pack'],gallery.packs.map(pack=>[pack.id,pack.name]),ui.targetPack);
  const target=gallery.packs.find(pack=>pack.id===ui.targetPack), targetCategories=Object.keys(target?.categories || {});
  if(!targetCategories.includes(ui.targetCategory))ui.targetCategory=targetCategories[0] || '';
  options(els['target-category'],targetCategories.map(id=>[id,stickerCategoryLabel(id)]),ui.targetCategory);
  const uploadCategory=ui.category==='*' ? categories[0]?.[0] : ui.category;
  if(els['upload-open'])els['upload-open'].disabled=disabled||!pack;
  if(els.upload)els.upload.disabled=disabled||!pack||!uploadCategory||!els['upload-file']?.files?.length;
  set('upload-destination',pack && uploadCategory ? `保存到 ${pack.name} / ${stickerCategoryLabel(uploadCategory)}` : '新建一个表情包后即可上传图片。');

  const groups=gallery.groups.length ? gallery.groups : current?.participation?.groups || [];
  options(els['rule-scope'],[['default','默认（未单独设置的会话）'],...groups.map(group=>[String(group.local_id),group.label || `群 ${group.local_id}`])],ui.ruleScope);
  const rules=ui.rulesDraft || gallery.rules, selection=stickerRuleSelection(rules,ui.ruleScope);
  els['rule-inherit-row'].hidden=ui.ruleScope==='default';els['rule-inherit'].checked=selection.inherit;
  const rulePacks=[...selection.ids.map(id=>gallery.packs.find(pack=>pack.id===id)).filter(Boolean),...gallery.packs.filter(pack=>!selection.ids.includes(pack.id))];
  els['rule-packs'].replaceChildren(...rulePacks.map(pack=>{
    const row=node('div','','notify-sticker-rule-row'), label=node('label','','notify-sticker-check'), checkbox=node('input');
    const index=selection.ids.indexOf(pack.id);checkbox.type='checkbox';checkbox.checked=index>=0;checkbox.disabled=disabled || selection.inherit;
    checkbox.addEventListener('change',()=>handlers.stickerRuleToggle(pack.id,checkbox.checked));
    label.append(checkbox,node('span',`${pack.name}${pack.enabled?'':'（停用）'}${index===0?' · 主包':''}`));row.append(label);
    if(index>=0 && !selection.inherit) {
      const controls=node('span','','notify-sticker-actions');
      const up=button('↑',()=>handlers.stickerRuleMove(pack.id,-1)),down=button('↓',()=>handlers.stickerRuleMove(pack.id,1));
      up.setAttribute('aria-label',`上移 ${pack.name}`);down.setAttribute('aria-label',`下移 ${pack.name}`);
      up.disabled=disabled || index===0;down.disabled=disabled || index===selection.ids.length-1;controls.append(up,down);row.append(controls);
    }
    return row;
  }));
  set('rule-summary',selection.inherit ? '沿用默认选包；取消勾选后可为这个群单独设置。' : selection.ids.length ? `按顺序使用 ${selection.ids.length} 个包，第一项优先。` : '当前选择为空，这个范围不发表情。');
  const dirty=ui.rulesDraft!==null && JSON.stringify(ui.rulesDraft)!==JSON.stringify(gallery.rules);
  els['rule-dirty'].hidden=!dirty;els['rule-save'].disabled=disabled || !dirty;els['rule-reset'].disabled=disabled || !dirty;

  if(els['community-health']) els['community-health'].textContent = ui.communityLoaded ? indexHealthLine(ui.communityMeta) : '';
  const indexFailed = ui.communityLoaded && ui.communityMeta?.sources?.[0]?.ok === false;
  els['community-list'].replaceChildren(...(indexFailed ? [] : filterStickerCommunity(ui.community,ui.communityQuery)).map(pack=>{
    const card=node('article','','notify-sticker-community-card');
    if(pack.previews?.[0]){const preview=node('img');preview.src=pack.previews[0];preview.alt=pack.name;preview.loading='lazy';preview.referrerPolicy='no-referrer';preview.addEventListener('error',()=>preview.hidden=true,{once:true});card.append(preview);}
    const text=node('div');text.append(node('strong',pack.name),node('p',pack.description,'settings-help-text'),node('small',[pack.maintainer,pack.license,pack.verified?'索引已审核':'社区投稿'].filter(Boolean).join(' · '),'settings-help-text'));
    const installed=gallery.packs.some(held=>held.id===pack.id), install=button(installed?'已安装':'安装',()=>handlers.stickerInstallCommunity(pack.id));install.disabled=disabled || installed;
    if(installed) text.append(button('编辑',()=>handlers.stickerEditInstalled?.(pack.id)));
    text.append(install);card.append(text);return card;
  }));
  if(!ui.communityLoaded)els['community-list'].append(node('p','打开资源广场后加载社区表情包。','settings-help-text'));
  else if(!indexFailed && !els['community-list'].children.length)els['community-list'].append(node('p','没有匹配的表情包。','settings-help-text'));

  const input=(key,value)=>{if(els[key] && els[key].value!==String(value??''))els[key].value=String(value??'');};
  const error=(key,text)=>{set(key,text||'');if(els[key])els[key].hidden=!text;};
  const facts=(container,item,meaning=false)=>{
    if(!container)return;
    const fact=meaning?item.understanding?.facts:item.facts;
    const group=meaning?gallery.groups.find(group=>group.local_id===item.understanding.local_id)?.label||`群 ${item.understanding.local_id}`:item.group_label||`群 ${item.local_id}`;
    const image=node('img');image.src=`${STICKER_PATH}/${encodeURIComponent(item.file)}`;image.alt=meaning?item.name:item.suggested_name||'待审图片';image.loading='lazy';
    const text=node('div'),list=node('dl');
    text.append(node('strong',`${group}${!meaning&&!item.group_bound?'（已解绑，只能丢弃）':''}`));
    for(const [label,value] of [['图中文字',fact?.visible_text||'未识别到文字'],['画面',fact?.visual||'未提供'],[meaning?'原始用途建议':'初步用途（待核对）',fact?.suggested_usage||'不确定'],['图片视角',STICKER_PERSPECTIVES[fact?.perspective]||'不确定'],
      ...(!meaning?[['来源',STICKER_SOURCE_LABELS[item.source?.kind]||'图片'],['来源文字',item.source?.text||'无文字'],['收到时间',formatUtc8(item.first_seen_at)],['待审到期',formatUtc8(item.expires_at)]]:[])])list.append(node('dt',label),node('dd',value));
    text.append(list);container.replaceChildren(image,text);
  };
  if(els.review) {
    const review=ui.review,data=review.data,draft=review.draft;
    const groups=new Map((data?.groups||gallery.groups).map(group=>[String(group.local_id),group.label||`群 ${group.local_id}`]));
    for(const item of data?.items||[])if(!groups.has(String(item.local_id)))groups.set(String(item.local_id),item.group_label||`群 ${item.local_id}`);
    if(review.group&&!groups.has(review.group))groups.set(review.group,`群 ${review.group}（当前筛选）`);
    options(els['review-group'],[['','全部群'],...groups],review.group);
    set('review-refresh',data?'重新读取待审':'读取待审图片');
    set('review-count',data?`当前筛选 ${data.total} 张 · 全部待审 ${data.counts.total} / ${data.limits.pending} 张 · 每群最多 ${data.limits.per_group} 张 · 最多保留 7 天${data.counts.total>=data.limits.pending||data.counts.bytes>=data.limits.bytes?' · 待审容量已满':''}`:'');
    set('review-empty',data?'当前筛选下没有待审图片。':'点击「读取待审图片」查看待审列表。');
    els['review-empty'].hidden=Boolean(data?.items.length);
    els['review-grid'].replaceChildren(...(data?.items||[]).map(item=>{
      const card=button('',()=>handlers.stickerReviewSelect?.(item),'notify-sticker-review-tile');
      card.dataset.reviewId=item.id;card.setAttribute('aria-pressed',String(draft?.item.id===item.id));
      card.setAttribute('aria-label',`审核 ${item.suggested_name||'图片'} · ${item.group_label||`群 ${item.local_id}`}`);
      const image=node('img');image.src=`${STICKER_PATH}/${encodeURIComponent(item.file)}`;image.alt=item.suggested_name||'待审图片';image.loading='lazy';
      card.append(image,node('strong',item.suggested_name||'待审图片'),node('small',item.group_label||`群 ${item.local_id}`),node('small',STICKER_SOURCE_LABELS[item.source?.kind]||'图片'));
      return card;
    }));
    set('review-page',data?`${data.page} / ${data.pages}`:'—');
    els['review-prev'].disabled=disabled||!data||data.page<=1;els['review-next'].disabled=disabled||!data||data.page>=data.pages;
    els['review-editor'].hidden=!draft;
    if(draft) {
      facts(els['review-context'],draft.item);
      const packs=gallery.packs.map(pack=>[pack.id,`${pack.name}${pack.enabled?'':'（停用）'}`]);
      if(draft.pack_id&&!packs.some(([id])=>id===draft.pack_id))packs.push([draft.pack_id,`${draft.pack_id}（已不存在）`]);
      options(els['review-pack'],[['','选择表情包'],...packs],draft.pack_id);
      const target=gallery.packs.find(pack=>pack.id===draft.pack_id),categories=Object.keys(target?.categories||{}).map(id=>[id,id]);
      if(draft.category&&!categories.some(([id])=>id===draft.category))categories.push([draft.category,`${draft.category}（已不存在）`]);
      options(els['review-category'],[['','选择分类'],...categories],draft.category);
      for(const field of ['name','tags','usage'])input(`review-${field}`,draft[field]);
      options(els['review-perspective'],Object.entries(STICKER_PERSPECTIVES),draft.perspective);
      const known=data?.items.some(item=>item.id===draft.item.id),fresh=!review.stale&&Number.isSafeInteger(draft.expected_revision)&&known;
      els['review-approve'].disabled=disabled||!fresh||!draft.item.group_bound||!target?.categories[draft.category];
      els['review-discard'].disabled=disabled||!fresh;
    }
    error('review-error',review.error);set('review-result',review.result);
  }
  if(els['meaning-editor']) {
    const draft=ui.meaningDraft;
    els['meaning-editor'].hidden=!draft;
    if(draft) {
      facts(els['meaning-context'],draft.item,true);input('meaning-usage',draft.usage);
      options(els['meaning-perspective'],Object.entries(STICKER_PERSPECTIVES),draft.perspective);
      els['meaning-save'].disabled=disabled||draft.stale||!Number.isSafeInteger(draft.expected_revision);
      error('meaning-error',draft.error);set('meaning-result',draft.result||'');
    }
  }
  publishStickerScopes(doc,state,current);
  renderBiliStickers(doc,state,handlers,disabled);
}
