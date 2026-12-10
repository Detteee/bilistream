import { getJson, postJson, putJson, deleteJson, fetchWithWebUiAuth, readJsonApiResponse } from './api.js';
import { parseStickerTags, stickerTagsProblem } from './notify-llm-view.js';
import { STICKER_IDS, STICKER_PATH, STICKER_PAGE_SIZE, STICKER_ARCHIVE_BYTES, stickerUiState,
  stickerPackPath, stickerCategoryPath, stickerUploadTo, stickerBrowseItems, stickerRuleSelection,
  stickerRuleChange, stickerRuleMove, normalizeStickerRules, stickerGithubSource, stickerImageProblem,
  normalizeStickerGallery, normalizeStickerReview, stickerReviewPath, stickerReviewDraft, stickerMeaningProblem, stickerReviewError, STICKER_APPROVAL_HELP } from './notify-llm-sticker-view.js';
import { indexHealthLine } from './notify-llm-resource.js';
import { renderStickerCollectionStatus, publishStickerScopes } from './notify-llm-sticker-cards.js';
import { bindBiliStickers } from './notify-llm-bili-stickers.js';

export function bindStickerManager({doc,state,getView,render,setBusy,reload,notify,onDirty}) {
  const ui=stickerUiState(state);
  const bili=bindBiliStickers({doc,state,getView,render,setBusy,notify});
  const elements=()=>Object.fromEntries(Object.entries(STICKER_IDS).map(([key,id])=>[key,doc.getElementById(id)]));
  const gallery=()=>getView()?.stickerGallery || {packs:[],items:[],rules:normalizeStickerRules(),groups:[]};
  const ready=()=>Boolean(getView()?.ready && !state.busy);
  const message=error=>error?.body?.message || error?.message || String(error);
  const resultData=response=>response?.data ?? response;
  const confirm=text=>typeof window==='undefined' || window.confirm(text);
  function clearError() {const el=elements().error;if(el){el.hidden=true;el.textContent='';}}
  function showError(error) {const els=elements();if(els.result)els.result.textContent='';if(els.error){els.error.hidden=false;els.error.textContent=message(error);els.error.scrollIntoView?.({block:'nearest'});}}
  async function run(action,success='已保存。',pending='') {
    if(!ready())return;
    clearError();setBusy(true);render();
    if(elements().result)elements().result.textContent=pending;
    let completed='';
    try {
      const value=await action();completed=typeof success==='function'?success(value):success;
      setBusy(false);await reload();render();
      if(elements().result)elements().result.textContent=completed;
      notify?.(completed,'success');
    } catch(error) {setBusy(false);render();showError(completed?new Error(`${completed} 列表暂时无法刷新，请重新读取核对：${message(error)}`):error);}
  }
  async function raw(path,file) {
    return fetchWithWebUiAuth(path,{method:'POST',headers:{'Content-Type':'application/octet-stream'},body:file,replayAfterLogin:false},readJsonApiResponse);
  }
  function closeDrafts() {
    if((ui.packDraft || ui.categoryDraft) && !confirm('放弃当前包或分类的未保存编辑？'))return false;
    ui.packDraft=null;ui.categoryDraft=null;return true;
  }
  function browsePack(id) {
    if(!ready() || !closeDrafts()){render();return;}
    ui.pack=id;ui.category='*';ui.page=0;ui.selected.clear();clearError();render();
  }
  function browseCategory(id) {
    if(!ready() || !closeDrafts()){render();return;}
    ui.category=id;ui.page=0;render();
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
  function install(payload) {
    return run(async()=>installed(await postJson(`${STICKER_PATH}/install`,payload,{replayAfterLogin:false,timeoutMs:300000})),
      '安装完成，在「使用规则」选择聊天使用的包。','正在下载并校验表情包，大包可能需要几分钟。');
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
    const pack=gallery().packs.find(pack=>pack.id===ui.pack);
    const category=ui.category==='*' ? Object.keys(pack?.categories||{})[0] : ui.category;
    if(!category || !files.length || problem){showError(new Error(problem || '选择一个分类和要上传的图片。'));return;}
    for(const file of files) {const problem=stickerImageProblem(file);if(problem){showError(new Error(`${file.name}：${problem}`));return;}}
    await run(async()=>{
      let uploaded=0;
      try {
        for(const file of files) {
          const label=name || Array.from(file.name.replace(/\.[^.]+$/,'')).slice(0,64).join('');
          await raw(stickerUploadTo(ui.pack,category,label,tags),file);uploaded++;
        }
      } catch(error) {
        if(uploaded){await reload();throw new Error(`已上传 ${uploaded} 张，其余未完成：${message(error)}`);}
        throw error;
      }
      els['upload-file'].value='';els['upload-name'].value='';els['upload-tags'].value='';
      if(els['upload-selection'])els['upload-selection'].textContent='尚未选择文件';
    },'图片已上传。');
  }
  async function exportPack() {
    const skipped=gallery().packs.find(pack=>pack.id===ui.pack)?.export_skipped||0;
    if(skipped&&!confirm(`导出将跳过 ${skipped} 张限定群、参考专用、由插件管理或单独停用的图片。继续导出其余图片？`))return;
    await run(async()=>{
      const response=await fetchWithWebUiAuth(stickerPackPath(ui.pack,'/export'));
      if(!response.ok || response.headers.get('content-type')?.includes('json')){await readJsonApiResponse(response);throw new Error('导出未完成。');}
      const url=URL.createObjectURL(await response.blob()),link=doc.createElement('a');
      link.href=url;link.download=`${ui.pack}.zip`;doc.body.append(link);link.click();link.remove();setTimeout(()=>URL.revokeObjectURL(url),1000);
    },'表情包已导出。');
  }
  function settings() {
    if(!elements()['collect-enabled'])return null;
    return ui.collectionDraft || {enabled:getView()?.collectImages===true,budget:getView()?.imageExtraHourly??6};
  }
  function changeCollection() {
    if(!ready())return;
    const els=elements();
    ui.collectionDraft={enabled:els['collect-enabled'].checked,budget:els['collect-budget'].value};
    onDirty?.();render();
  }
  function adoptGallery(raw) {
    if(!Number.isSafeInteger(raw?.revision)||!Array.isArray(raw.items)||!Array.isArray(raw.packs))throw new Error('invalid gallery response');
    getView().stickerGallery=normalizeStickerGallery(raw);
  }
  const confirmedMeaning=(meaning,localId,perspective)=>meaning?.local_id===localId
    && typeof meaning.usage==='string' && !stickerMeaningProblem(meaning.usage,meaning.perspective)
    && meaning.perspective===perspective;
  function acceptReview(raw) {
    const data=normalizeStickerReview(raw);
    if(!data)throw new Error('invalid review response');
    ui.review.data=data;ui.review.page=data.page;
    const draft=ui.review.draft;
    if(draft) {
      const item=data.items.find(item=>item.id===draft.item.id);
      if(item){draft.item=item;draft.expected_revision=data.revision;ui.review.stale=false;}
      else {ui.review.stale=false;draft.expected_revision=null;ui.review.error='这张图片已不在当前页，编辑草稿仍保留；请定位条目后再操作。';}
    } else ui.review.stale=false;
  }
  async function readReview() {
    acceptReview(resultData(await getJson(stickerReviewPath(ui.review.page,ui.review.group))));
  }
  async function refreshReview() {
    if(!ready())return;
    ui.review.error='';ui.review.result='';setBusy(true);render();
    try {await readReview();}
    catch(error){ui.review.stale=true;ui.review.error=stickerReviewError(error);}
    finally {setBusy(false);render();}
  }
  function selectReview(item) {
    if(!ready())return;
    if(ui.review.draft?.item.id===item.id){ui.review.draft.item=item;ui.review.draft.expected_revision=ui.review.data.revision;}
    else {
      if(ui.review.draft&&!confirm('放弃当前图片的审核草稿，改为查看另一张？'))return;
      ui.review.draft={...stickerReviewDraft(item,gallery()),expected_revision:ui.review.data.revision};
    }
    if(!ui.review.stale)ui.review.error='';ui.review.result='';render();elements()['review-name']?.focus();
  }
  async function reviewDecision(approve) {
    const review=ui.review,draft=review.draft;
    if(!ready()||!draft||review.stale||!Number.isSafeInteger(draft.expected_revision))return;
    const tags=parseStickerTags(draft.tags),target=gallery().packs.find(pack=>pack.id===draft.pack_id);
    const problem=approve?(!draft.item.group_bound?'这个群已解绑，只能丢弃待审图片。':!target?.categories[draft.category]?'请选择现有表情包和分类。':
      !draft.name.trim()||Array.from(draft.name.trim()).length>64?'图片名称需填写 1–64 个字。':stickerTagsProblem(tags)||stickerMeaningProblem(draft.usage,draft.perspective)):'';
    if(problem){review.error=problem;render();return;}
    if(!approve&&!confirm('丢弃这张待审图片？它不会加入表情候选。'))return;
    review.error='';review.result='';setBusy(true);render();
    try {
      const path=`${STICKER_PATH}/review/${encodeURIComponent(draft.item.id)}`;
      const body={expected_revision:draft.expected_revision};
      const response=resultData(await (approve?putJson(path,{...body,action:'approve',pack_id:draft.pack_id,category:draft.category,name:draft.name.trim(),tags,usage:draft.usage.trim(),perspective:draft.perspective}):deleteJson(path,body)));
      if(!normalizeStickerReview(response?.review)||response.gallery?.revision<=draft.expected_revision)throw new Error('unconfirmed review');
      if(approve&&!response.gallery?.items?.some(item=>!gallery().items.some(previous=>previous.id===item.id)
        && item.file===draft.item.file && item.pack_id===draft.pack_id && item.category===draft.category
        && item.name===draft.name.trim() && confirmedMeaning(item.understanding,draft.item.local_id,draft.perspective)))throw new Error('missing approved item');
      adoptGallery(response.gallery);review.draft=null;review.stale=false;
      const success=approve?`图片已收录。${STICKER_APPROVAL_HELP}`:'待审图片已丢弃。';
      if(review.group||review.page!==1) {
        try {await readReview();}catch {review.stale=true;review.error='操作已完成，列表暂时无法刷新，请重新读取。';}
      } else acceptReview(response.review);
      review.result=success;notify?.(success,'success');
    } catch(error) {
      review.error=stickerReviewError(error);
      if(error?.status!==400)review.stale=true;
    } finally {setBusy(false);render();}
  }
  function editMeaning(item) {
    if(!ready()||!item.understanding)return;
    if(ui.meaningDraft?.item.id===item.id){render();elements()['meaning-usage']?.focus();return;}
    if(ui.meaningDraft&&ui.meaningDraft.item.id!==item.id&&!confirm('放弃当前图片的含义草稿？'))return;
    ui.meaningDraft={item,usage:item.understanding.usage,perspective:item.understanding.perspective,expected_revision:gallery().revision,stale:false,error:'',result:''};
    render();elements()['meaning-usage']?.focus();
  }
  async function refreshMeaning() {
    const draft=ui.meaningDraft;if(!ready()||!draft)return;
    draft.error='';draft.result='';setBusy(true);render();
    try {
      adoptGallery(resultData(await getJson(STICKER_PATH)));
      const item=gallery().items.find(item=>item.id===draft.item.id&&item.understanding);
      if(!item){draft.stale=true;draft.error='这张图片已不存在或不再含群内理解；编辑草稿仍保留。';}
      else {draft.item=item;draft.expected_revision=gallery().revision;draft.stale=false;draft.result='已重新读取图库，编辑草稿已保留，请检查后保存。';}
    } catch(error){draft.stale=true;draft.error=stickerReviewError(error);}
    finally {setBusy(false);render();}
  }
  async function saveMeaning() {
    const draft=ui.meaningDraft;if(!ready()||!draft||draft.stale||!Number.isSafeInteger(draft.expected_revision))return;
    const problem=stickerMeaningProblem(draft.usage,draft.perspective);if(problem){draft.error=problem;render();return;}
    draft.error='';draft.result='';setBusy(true);render();
    try {
      const raw=resultData(await putJson(`${STICKER_PATH}/items/${encodeURIComponent(draft.item.id)}/meaning`,{expected_revision:draft.expected_revision,usage:draft.usage.trim(),perspective:draft.perspective}));
      const saved=raw?.items?.find(item=>item.id===draft.item.id)?.understanding;
      if(raw?.revision<=draft.expected_revision||!confirmedMeaning(saved,draft.item.understanding.local_id,draft.perspective))throw new Error('unconfirmed meaning');
      adoptGallery(raw);draft.item=gallery().items.find(item=>item.id===draft.item.id);draft.usage=saved.usage;draft.expected_revision=gallery().revision;draft.result='群内理解已保存。';
      notify?.(draft.result,'success');
    } catch(error){draft.error=stickerReviewError(error);if(error?.status!==400)draft.stale=true;}
    finally {setBusy(false);render();}
  }
  const handlers={...bili.handlers,stickerBrowsePack:browsePack,stickerBrowseCategory:browseCategory,stickerRuleToggle:ruleToggle,stickerRuleMove:ruleMove,stickerReviewSelect:selectReview,stickerMeaningEdit:editMeaning,
    stickerSetDisabled:(item,disabled)=>{
      if(!ready()||typeof item.disabled!=='boolean'||item.reference_only||!Number.isSafeInteger(gallery().revision))return;
      const expected=gallery().revision;
      return run(async()=>{
        const data=resultData(await putJson(`${STICKER_PATH}/tags`,{id:item.id,tags:item.tags,disabled,expected_revision:expected},{replayAfterLogin:false}));
        if(data?.sticker?.id!==item.id||data.sticker.disabled!==disabled||!Number.isSafeInteger(data.revision)||data.revision<=expected)throw new Error('图片使用状态尚未确认，请重新读取图库核对；不会自动重试。');
      },disabled?'图片已单独停用。':'图片允许作为候选，仍遵守来源插件、素材所属包和群使用规则。');
    },
    stickerEditTags:item=>{
      if(!ready() || typeof window==='undefined')return;
      const raw=window.prompt(`修改「${item.name}」的标签：最多 4 个，每个最多 8 字，用逗号分隔。`,item.tags.join(', '));
      if(raw===null)return;
      const tags=parseStickerTags(raw),problem=stickerTagsProblem(tags);
      if(problem){showError(new Error(problem));return;}
      return run(()=>putJson(`${STICKER_PATH}/tags`,{id:item.id,tags}),'图片标签已保存。');
    },
    stickerInstallCommunity:id=>install({community_id:id}),
    stickerEditInstalled:id=>{
      if(!ready() || !closeDrafts())return;
      ui.pack=id;ui.tab='library';ui.category='*';ui.page=0;ui.selected.clear();
      editPack(true);
    },
  };
  function wire() {
    const els=elements();if(!els.library)return;
    bili.wire();
    const on=(key,event,action)=>els[key]?.addEventListener(event,action);
    const scopeChanged=()=>publishStickerScopes(doc,state,getView());
    on('collect-enabled','change',changeCollection);on('collect-budget','input',changeCollection);
    on('review-refresh','click',refreshReview);
    on('review-group','change',()=>{if(!ready())return;ui.review.group=els['review-group'].value;ui.review.page=1;return refreshReview();});
    on('review-prev','click',()=>{if(!ready()||!ui.review.data||ui.review.page<=1)return;ui.review.page--;return refreshReview();});
    on('review-next','click',()=>{if(!ready()||!ui.review.data||ui.review.page>=ui.review.data.pages)return;ui.review.page++;return refreshReview();});
    on('review-pack','change',()=>{if(!ui.review.draft)return;ui.review.draft.pack_id=els['review-pack'].value;ui.review.draft.category=Object.keys(gallery().packs.find(pack=>pack.id===ui.review.draft.pack_id)?.categories||{})[0]||'';render();});
    for(const field of ['category','name','tags','usage','perspective'])on(`review-${field}`,['category','perspective'].includes(field)?'change':'input',()=>{if(ui.review.draft)ui.review.draft[field]=els[`review-${field}`].value;scopeChanged();});
    on('review-approve','click',()=>reviewDecision(true));on('review-discard','click',()=>reviewDecision(false));
    on('review-cancel','click',()=>{if(ready()){ui.review.draft=null;ui.review.error='';render();}});
    for(const field of ['usage','perspective'])on(`meaning-${field}`,field==='usage'?'input':'change',()=>{if(ui.meaningDraft)ui.meaningDraft[field]=els[`meaning-${field}`].value;scopeChanged();});
    on('meaning-save','click',saveMeaning);on('meaning-refresh','click',refreshMeaning);
    on('meaning-cancel','click',()=>{if(ready()){ui.meaningDraft=null;render();}});
    for(const tab of doc.querySelectorAll('[data-sticker-tab]'))tab.addEventListener('click',()=>{
      if(!ready())return;ui.tab=tab.dataset.stickerTab;if(elements().result)elements().result.textContent='';clearError();render();if(ui.tab==='market' && !ui.communityLoaded)loadCommunity();if(ui.tab==='bilibili')return bili.open();
    });
    on('browse-pack','change',()=>browsePack(els['browse-pack'].value));
    on('browse-category','change',()=>browseCategory(els['browse-category'].value));
    on('upload-open','click',()=>{
      if(!ready())return;
      const panel=els['upload-panel'];
      if(panel){panel.open=true;panel.scrollIntoView?.({block:'nearest'});}
      els['upload-file']?.focus?.();
    });
    on('upload-file','change',()=>{
      const files=[...(els['upload-file'].files||[])];
      if(els['upload-selection'])els['upload-selection'].textContent=files.length ? `已选择 ${files.length} 张 · ${(files.reduce((total,file)=>total+file.size,0)/1024/1024).toFixed(1)} MiB` : '尚未选择文件';
      render();
    });
    on('clear-selection','click',()=>{ui.selected.clear();render();els['select-page']?.focus?.();});
    on('filter','input',()=>{ui.filter=els.filter.value;ui.page=0;render();});
    on('pack-new','click',()=>editPack(false));on('pack-edit','click',()=>editPack(true));
    for(const [key,field] of [['pack-id','id'],['pack-name','name']])on(key,'input',()=>{if(ui.packDraft)ui.packDraft[field]=els[key].value;scopeChanged();});
    on('pack-enabled','change',()=>{if(ui.packDraft)ui.packDraft.enabled=els['pack-enabled'].checked;scopeChanged();});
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
    for(const [key,field] of [['category-name','name'],['category-description','description']])on(key,'input',()=>{if(ui.categoryDraft)ui.categoryDraft[field]=els[key].value;scopeChanged();});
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
      if(!ready() || !ui.selected.size)return;
      const source=gallery().packs.find(pack=>pack.id===ui.pack);
      const target=gallery().packs.find(pack=>pack.id===ui.targetPack);
      const ids=[...ui.selected];
      const names=gallery().items.filter(item=>ids.includes(item.id)&&item.pack_id===ui.pack).map(item=>item.name);
      if(names.length!==ids.length){showError(new Error('所选图片已变化，请重新读取后选择。'));return;}
      const selection=`「${source?.name || ui.pack}」中已选 ${ids.length} 张（${names.slice(0,3).join('、')}${names.length>3?'等':''}，含筛选外的已选图片）`;
      if(!confirm(action==='move'?`将${selection}移到「${target?.name || ui.targetPack} / ${ui.targetCategory}」？`:`删除${selection}？`))return;
      const body={pack_id:ui.pack,ids,action,...(action==='move'?{target_pack:ui.targetPack,category:ui.targetCategory}:{})};
      return run(async()=>{
        const response=resultData(await postJson(`${STICKER_PATH}/items/bulk`,body));
        if(!Number.isSafeInteger(response?.changed)||response.changed<0)throw new Error('操作结果未确认，请重新读取图库核对；不会自动重试。');
        ui.selected.clear();return response.changed;
      },count=>`${action==='move'?'已移动':'已删除'} ${count} 张图片。`);
    });
    on('community-refresh','click',loadCommunity);
    on('community-search','input',()=>{ui.communityQuery=els['community-search'].value;render();});
    on('github-install','click',()=>{
      if(!ready())return;let source;
      try{source=stickerGithubSource(els['github-repo'].value,els['github-ref'].value,els['github-subpath'].value);}catch(error){showError(error);return;}
      return install({source});
    });
    on('import','click',()=>{
      const file=els['import-file']?.files?.[0];
      if(!file || file.size>STICKER_ARCHIVE_BYTES){showError(new Error(file?'ZIP 最多 128 MiB。':'选择 ZIP 表情包。'));return;}
      run(async()=>{installed(await raw(`${STICKER_PATH}/import`,file));els['import-file'].value='';},'ZIP 已导入，在「使用规则」选择聊天使用的包。');
    });
    on('rule-scope','change',()=>{ui.ruleScope=els['rule-scope'].value;render();});
    on('rule-inherit','change',()=>{if(!ready())return;const selection=stickerRuleSelection(rules(),ui.ruleScope);ui.rulesDraft=stickerRuleChange(rules(),ui.ruleScope,selection.ids,els['rule-inherit'].checked);render();});
    on('rule-reset','click',()=>{if(ready()){ui.rulesDraft=null;render();}});
    on('rule-save','click',()=>run(async()=>{await putJson(`${STICKER_PATH}/rules`,rules());ui.rulesDraft=null;},'使用规则已保存。'));
  }
  function status(raw) {
    ui.collectionStatus=raw&&['extra_used','extra_limit','extra_remaining'].every(key=>Number.isSafeInteger(raw[key])&&raw[key]>=0)?raw:null;
    renderStickerCollectionStatus(doc,state,getView());
  }
  function collectionControls(disabled) {
    const els=elements();
    if(els['collect-enabled'])els['collect-enabled'].disabled=disabled;
    if(els['collect-budget'])els['collect-budget'].disabled=disabled||!settings()?.enabled;
  }
  return {wire,handlers,settings,status,collectionControls,refreshStatus:()=>renderStickerCollectionStatus(doc,state,getView()),settingsDirty:()=>ui.collectionDraft!==null,settingsSaved:()=>{ui.collectionDraft=null;}};
}
