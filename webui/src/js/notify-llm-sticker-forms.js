import { getJson, postJson, putJson, deleteJson, fetchWithWebUiAuth, readJsonApiResponse } from './api.js';
import { parseStickerTags, stickerTagsProblem } from './notify-llm-view.js';
import { STICKER_IDS, STICKER_PATH, STICKER_PAGE_SIZE, STICKER_ARCHIVE_BYTES, stickerUiState,
  stickerPackPath, stickerCategoryPath, stickerUploadTo, stickerBrowseItems, stickerRuleSelection,
  stickerRuleChange, stickerRuleMove, normalizeStickerRules, stickerGithubSource, stickerImageProblem } from './notify-llm-sticker-view.js';
import { indexHealthLine } from './notify-llm-resource.js';

export function bindStickerManager({doc,state,getView,render,setBusy,reload,notify}) {
  const ui=stickerUiState(state);
  const elements=()=>Object.fromEntries(Object.entries(STICKER_IDS).map(([key,id])=>[key,doc.getElementById(id)]));
  const gallery=()=>getView()?.stickerGallery || {packs:[],items:[],rules:normalizeStickerRules(),groups:[]};
  const ready=()=>Boolean(getView()?.ready && !state.busy);
  const message=error=>error?.body?.message || error?.message || String(error);
  const resultData=response=>response?.data ?? response;
  const confirm=text=>typeof window==='undefined' || window.confirm(text);
  function clearError() {const el=elements().error;if(el){el.hidden=true;el.textContent='';}}
  function showError(error) {const el=elements().error;if(el){el.hidden=false;el.textContent=message(error);el.scrollIntoView?.({block:'nearest'});}}
  async function run(action,success='已保存。') {
    if(!ready())return;
    clearError();setBusy(true);render();
    try {
      await action();setBusy(false);await reload();render();
      if(elements().result)elements().result.textContent=success;
      notify?.(success,'success');
    } catch(error) {setBusy(false);render();showError(error);}
  }
  async function raw(path,file) {
    const response=await fetchWithWebUiAuth(path,{method:'POST',headers:{'Content-Type':'application/octet-stream'},body:file});
    return readJsonApiResponse(response);
  }
  function closeDrafts() {
    if((ui.packDraft || ui.categoryDraft) && !confirm('放弃当前包或分类的未保存编辑？'))return false;
    ui.packDraft=null;ui.categoryDraft=null;return true;
  }
  function browsePack(id) {
    if(!ready() || !closeDrafts()){render();return;}
    ui.pack=id;ui.category='*';ui.page=0;ui.selected.clear();clearError();render();
  }
  function editPack(edit) {
    if(!ready() || !closeDrafts())return;
    const pack=gallery().packs.find(pack=>pack.id===ui.pack);
    ui.packDraft=edit && pack ? {edit:true,id:pack.id,name:pack.name,enabled:pack.enabled} : {edit:false,id:'',name:'',enabled:true};
    clearError();render();elements()['pack-name']?.focus();
  }
  function editCategory(edit) {
    if(!ready() || !closeDrafts())return;
    const pack=gallery().packs.find(pack=>pack.id===ui.pack);
    if(!pack)return;
    ui.categoryDraft={pack:pack.id,old:edit ? ui.category : null,name:edit ? ui.category : '',description:edit ? pack.categories[ui.category]?.description || '' : ''};
    clearError();render();elements()['category-name']?.focus();
  }
  function installed(response) {
    ui.pack=resultData(response)?.installed || ui.pack;ui.category='*';ui.page=0;ui.selected.clear();ui.tab='library';
  }
  async function loadCommunity() {
    if(!ready())return;
    clearError();setBusy(true);render();
    try {
      const response=await getJson(`${STICKER_PATH}/community`);
      const data=resultData(response) || {};
      ui.community=Array.isArray(data.packs) ? data.packs : [];
      ui.communityMeta=data.meta || null;
      ui.communityLoaded=true;
      setBusy(false);await reload();render();
      const line=indexHealthLine(ui.communityMeta);
      const failed=ui.communityMeta?.sources?.[0]?.ok === false;
      if(elements().result)elements().result.textContent=line;
      notify?.(line, failed ? 'error' : 'success');
    } catch(error) {
      ui.community=[];
      ui.communityMeta={sources:[{label:'AstrBot 表情包社区索引',ok:false,error_zh:message(error)}],total:0};
      ui.communityLoaded=true;
      setBusy(false);render();
      const line=indexHealthLine(ui.communityMeta);
      if(elements().result)elements().result.textContent=line;
      notify?.(line,'error');
    }
  }
  const rules=()=>ui.rulesDraft || gallery().rules;
  function ruleToggle(id,checked) {
    if(!ready())return;
    const selection=stickerRuleSelection(rules(),ui.ruleScope);
    const ids=checked ? [...selection.ids,id] : selection.ids.filter(held=>held!==id);
    ui.rulesDraft=stickerRuleChange(rules(),ui.ruleScope,ids);render();
  }
  function ruleMove(id,direction) {
    if(!ready())return;
    const selection=stickerRuleSelection(rules(),ui.ruleScope);
    ui.rulesDraft=stickerRuleChange(rules(),ui.ruleScope,stickerRuleMove(selection.ids,id,direction));render();
  }
  async function upload() {
    if(!ready())return;
    const els=elements(), files=[...(els['upload-file']?.files || [])];
    const tags=parseStickerTags(els['upload-tags']?.value || ''),problem=stickerTagsProblem(tags);
    const name=String(els['upload-name']?.value || '').trim();
    if(ui.category==='*' || !files.length || problem){showError(new Error(problem || '选择一个分类和要上传的图片。'));return;}
    for(const file of files) {const problem=stickerImageProblem(file);if(problem){showError(new Error(`${file.name}：${problem}`));return;}}
    await run(async()=>{
      let uploaded=0;
      try {
        for(const file of files) {
          const label=name || Array.from(file.name.replace(/\.[^.]+$/,'')).slice(0,64).join('');
          await raw(stickerUploadTo(ui.pack,ui.category,label,tags),file);uploaded++;
        }
      } catch(error) {
        if(uploaded){await reload();throw new Error(`已上传 ${uploaded} 张，其余未完成：${message(error)}`);}
        throw error;
      }
      els['upload-file'].value='';els['upload-name'].value='';els['upload-tags'].value='';
    },'图片已上传。');
  }
  async function exportPack() {
    await run(async()=>{
      const response=await fetchWithWebUiAuth(stickerPackPath(ui.pack,'/export'));
      if(!response.ok || response.headers.get('content-type')?.includes('json')){await readJsonApiResponse(response);throw new Error('导出未完成。');}
      const url=URL.createObjectURL(await response.blob()),link=doc.createElement('a');
      link.href=url;link.download=`${ui.pack}.zip`;doc.body.append(link);link.click();link.remove();setTimeout(()=>URL.revokeObjectURL(url),1000);
    },'表情包已导出。');
  }
  const handlers={stickerRuleToggle:ruleToggle,stickerRuleMove:ruleMove,
    stickerEditTags:item=>{
      if(!ready() || typeof window==='undefined')return;
      const raw=window.prompt(`修改「${item.name}」的标签：最多 4 个，每个最多 8 字，用逗号分隔。`,item.tags.join(', '));
      if(raw===null)return;
      const tags=parseStickerTags(raw),problem=stickerTagsProblem(tags);
      if(problem){showError(new Error(problem));return;}
      return run(()=>putJson(`${STICKER_PATH}/tags`,{id:item.id,tags}),'图片标签已保存。');
    },
    stickerInstallCommunity:id=>run(async()=>installed(await postJson(`${STICKER_PATH}/install`,{community_id:id})),'安装完成，在「使用规则」选择聊天使用的包。'),
    stickerEditInstalled:id=>{
      if(!ready() || !closeDrafts())return;
      ui.pack=id;ui.tab='library';ui.category='*';ui.page=0;ui.selected.clear();
      editPack(true);
    },
  };
  function wire() {
    const els=elements();if(!els.library)return;
    const on=(key,event,action)=>els[key]?.addEventListener(event,action);
    for(const tab of doc.querySelectorAll('[data-sticker-tab]'))tab.addEventListener('click',()=>{
      if(!ready())return;ui.tab=tab.dataset.stickerTab;if(elements().result)elements().result.textContent='';clearError();render();if(ui.tab==='market' && !ui.communityLoaded)loadCommunity();
    });
    on('browse-pack','change',()=>browsePack(els['browse-pack'].value));
    on('browse-category','change',()=>{if(!ready() || !closeDrafts()){render();return;}ui.category=els['browse-category'].value;ui.page=0;render();});
    on('filter','input',()=>{ui.filter=els.filter.value;ui.page=0;render();});
    on('pack-new','click',()=>editPack(false));on('pack-edit','click',()=>editPack(true));
    for(const [key,field] of [['pack-id','id'],['pack-name','name']])on(key,'input',()=>{if(ui.packDraft)ui.packDraft[field]=els[key].value;});
    on('pack-enabled','change',()=>{if(ui.packDraft)ui.packDraft.enabled=els['pack-enabled'].checked;});
    on('pack-cancel','click',()=>{if(ready() && closeDrafts())render();});
    on('pack-save','click',()=>run(async()=>{
      const draft=ui.packDraft;if(!draft)return;
      if(draft.edit)await putJson(stickerPackPath(draft.id),{name:draft.name,enabled:draft.enabled});
      else await postJson(`${STICKER_PATH}/packs`,{id:draft.id,name:draft.name});
      ui.pack=draft.id;ui.category=draft.edit?ui.category:'general';ui.packDraft=null;
    },'表情包已保存。'));
    on('pack-delete','click',()=>{const pack=gallery().packs.find(pack=>pack.id===ui.pack);if(!ready() || !pack || !confirm(`删除「${pack.name}」和其中的图片？`))return;run(async()=>{await deleteJson(stickerPackPath(ui.pack));ui.pack='';ui.packDraft=null;ui.categoryDraft=null;},'表情包已删除。');});
    on('pack-export','click',exportPack);
    on('category-new','click',()=>editCategory(false));on('category-edit','click',()=>editCategory(true));
    for(const [key,field] of [['category-name','name'],['category-description','description']])on(key,'input',()=>{if(ui.categoryDraft)ui.categoryDraft[field]=els[key].value;});
    on('category-cancel','click',()=>{if(ready() && closeDrafts())render();});
    on('category-save','click',()=>run(async()=>{
      const draft=ui.categoryDraft;if(!draft)return;
      const body={name:draft.name,description:draft.description};
      if(draft.old)await putJson(stickerCategoryPath(draft.pack,draft.old),body);else await postJson(stickerPackPath(draft.pack,'/categories'),body);
      ui.category=draft.name;ui.categoryDraft=null;
    },'分类已保存。'));
    on('category-delete','click',()=>{if(!ready() || ui.category==='*' || !confirm(`删除分类「${ui.category}」和其中的图片？`))return;run(async()=>{await deleteJson(stickerCategoryPath(ui.pack,ui.category));ui.category='*';ui.categoryDraft=null;},'分类已删除。');});
    on('upload','click',upload);
    on('select-page','change',()=>{
      if(!ready())return;
      const items=stickerBrowseItems(gallery(),ui.pack,ui.category,ui.filter).slice(ui.page*STICKER_PAGE_SIZE,(ui.page+1)*STICKER_PAGE_SIZE);
      for(const item of items)if(els['select-page'].checked)ui.selected.add(item.id);else ui.selected.delete(item.id);render();
    });
    on('page-prev','click',()=>{if(ready()){ui.page=Math.max(0,ui.page-1);render();}});
    on('page-next','click',()=>{if(ready()){ui.page++;render();}});
    on('target-pack','change',()=>{ui.targetPack=els['target-pack'].value;ui.targetCategory='';render();});
    on('target-category','change',()=>{ui.targetCategory=els['target-category'].value;});
    for(const action of ['move','delete'])on(action,'click',()=>{
      if(!ready() || !ui.selected.size || (action==='delete' && !confirm(`删除所选 ${ui.selected.size} 张图片？`)))return;
      run(async()=>{await postJson(`${STICKER_PATH}/items/bulk`,{pack_id:ui.pack,ids:[...ui.selected],action,...(action==='move'?{target_pack:ui.targetPack,category:ui.targetCategory}:{})});ui.selected.clear();},action==='move'?'图片已移动。':'所选图片已删除。');
    });
    on('community-refresh','click',loadCommunity);
    on('community-search','input',()=>{ui.communityQuery=els['community-search'].value;render();});
    on('github-install','click',()=>{
      if(!ready())return;let source;
      try{source=stickerGithubSource(els['github-repo'].value,els['github-ref'].value,els['github-subpath'].value);}catch(error){showError(error);return;}
      run(async()=>installed(await postJson(`${STICKER_PATH}/install`,{source})),'安装完成，在「使用规则」选择聊天使用的包。');
    });
    on('import','click',()=>{
      const file=els['import-file']?.files?.[0];
      if(!file || file.size>STICKER_ARCHIVE_BYTES){showError(new Error(file?'ZIP 最多 64 MiB。':'选择 ZIP 表情包。'));return;}
      run(async()=>{installed(await raw(`${STICKER_PATH}/import`,file));els['import-file'].value='';},'ZIP 已导入，在「使用规则」选择聊天使用的包。');
    });
    on('rule-scope','change',()=>{ui.ruleScope=els['rule-scope'].value;render();});
    on('rule-inherit','change',()=>{if(!ready())return;const selection=stickerRuleSelection(rules(),ui.ruleScope);ui.rulesDraft=stickerRuleChange(rules(),ui.ruleScope,selection.ids,els['rule-inherit'].checked);render();});
    on('rule-reset','click',()=>{if(ready()){ui.rulesDraft=null;render();}});
    on('rule-save','click',()=>run(async()=>{await putJson(`${STICKER_PATH}/rules`,rules());ui.rulesDraft=null;},'使用规则已保存。'));
  }
  return {wire,handlers};
}
