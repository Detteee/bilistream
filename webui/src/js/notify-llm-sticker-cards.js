import { STICKER_IDS, STICKER_PATH, STICKER_PAGE_SIZE, stickerUiState, stickerBrowseItems,
  stickerRuleSelection, normalizeStickerRules, filterStickerCommunity } from './notify-llm-sticker-view.js';
import { indexHealthLine } from './notify-llm-resource.js';

export function renderStickerManager(doc,state,current,handlers,disabled = false) {
  const els=Object.fromEntries(Object.entries(STICKER_IDS).map(([key,id])=>[key,doc.getElementById(id)]));
  if(!els.library)return;
  const ui=stickerUiState(state), gallery=current?.stickerGallery || {packs:[],items:[],rules:normalizeStickerRules(),groups:[]};
  const node=(tag,text='',className='')=>{const el=doc.createElement(tag);el.textContent=text;if(className)el.className=className;return el;};
  const button=(label,action,className='')=>{const el=node('button',label,`btn-ghost compact-btn ${className}`);el.type='button';el.disabled=disabled;el.addEventListener('click',action);return el;};
  const options=(select,entries,value)=>{
    if(!select)return;
    select.replaceChildren(...entries.map(([id,label])=>{const option=node('option',label);option.value=id;option.selected=id===String(value);return option;}));
  };
  const set=(key,text)=>{if(els[key])els[key].textContent=text;};
  if(!gallery.packs.some(pack=>pack.id===ui.pack)) {
    ui.pack=gallery.packs[0]?.id || '';ui.category='*';ui.page=0;ui.selected.clear();
  }
  const pack=gallery.packs.find(pack=>pack.id===ui.pack), categories=Object.entries(pack?.categories || {});
  if(ui.category!=='*' && !pack?.categories[ui.category])ui.category='*';
  for(const tab of ['library','market','rules'])if(els[tab])els[tab].hidden=ui.tab!==tab;
  for(const el of doc.querySelectorAll('[data-sticker-tab]')) {
    const active=el.dataset.stickerTab===ui.tab;el.setAttribute('aria-pressed',String(active));el.classList.toggle('is-active',active);el.disabled=disabled;
  }
  for(const el of doc.getElementById('notify-llm-stickers')?.querySelectorAll('input,select,textarea,button') || [])el.disabled=disabled;
  options(els['browse-pack'],gallery.packs.map(pack=>[pack.id,`${pack.name}${pack.enabled?'':'（停用）'}`]),ui.pack);
  options(els['browse-category'],[['*','全部分类'],...categories.map(([id])=>[id,id])],ui.category);
  set('info',pack ? [pack.enabled?'已启用':'已停用',`${pack.version || ''}`,pack.description,pack.source && `来源：${pack.source.repo} · ${pack.source.ref}`,pack.author && `作者：${pack.author}`,pack.maintainer && pack.maintainer!==pack.author && `维护者：${pack.maintainer}`,pack.license && `许可：${pack.license}`].filter(Boolean).join(' · ') : '还没有表情包，可以新建或从资源广场安装。');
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
    for(const key of ['move','delete'])els[key].disabled=disabled || !ui.selected.size;
    els['select-page'].checked=shown.length>0 && shown.every(item=>ui.selected.has(item.id));
    els['select-page'].indeterminate=shown.some(item=>ui.selected.has(item.id)) && !els['select-page'].checked;
  };
  els.grid.replaceChildren(...shown.map(item=>{
    const tile=node('label','','notify-sticker-tile');tile.dataset.itemId=item.id;
    const image=node('img');image.src=`${STICKER_PATH}/${encodeURIComponent(item.file)}`;image.alt=item.name;image.loading='lazy';image.decoding='async';
    image.addEventListener('error',()=>tile.classList.add('image-missing'),{once:true});
    const check=node('input');check.type='checkbox';check.checked=ui.selected.has(item.id);check.disabled=disabled;check.setAttribute('aria-label',`选择 ${item.name}`);
    check.addEventListener('change',()=>{if(check.checked)ui.selected.add(item.id);else ui.selected.delete(item.id);selectionStatus();});
    const title=node('span',item.name,'notify-sticker-image-name');title.title=item.name;
    tile.append(image,check,title);if(ui.category==='*')tile.append(node('small',item.category,'settings-help-text'));
    if(item.tags.length)tile.append(node('small',item.tags.join(' · '),'settings-help-text'));
    const edit=button('改标签',event=>{event.preventDefault();event.stopPropagation();handlers.stickerEditTags?.(item);});
    edit.setAttribute('aria-label',`修改 ${item.name} 的标签`);tile.append(edit);
    return tile;
  }));
  if(!shown.length)els.grid.append(node('p','这个分类还没有图片。','settings-help-text'));
  selectionStatus();set('count',`${all.length} 张${ui.category==='*'?'':` · ${pack?.categories[ui.category]?.description || ''}`}`);
  set('page-label',`${ui.page+1} / ${pages}`);els['page-prev'].disabled=disabled || ui.page===0;els['page-next'].disabled=disabled || ui.page>=pages-1;
  if(!gallery.packs.some(pack=>pack.id===ui.targetPack))ui.targetPack=ui.pack;
  options(els['target-pack'],gallery.packs.map(pack=>[pack.id,`移到 ${pack.name}`]),ui.targetPack);
  const target=gallery.packs.find(pack=>pack.id===ui.targetPack), targetCategories=Object.keys(target?.categories || {});
  if(!targetCategories.includes(ui.targetCategory))ui.targetCategory=targetCategories[0] || '';
  options(els['target-category'],targetCategories.map(id=>[id,id]),ui.targetCategory);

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
}
