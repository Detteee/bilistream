import test from 'node:test';
import assert from 'node:assert/strict';
import { createStickerFixture } from '../mock/sticker-fixtures.mjs';
if(!globalThis.document)globalThis.document={addEventListener(){}};
const {bindStickerManager}=await import('../src/js/notify-llm-sticker-forms.js');
const {renderStickerManager}=await import('../src/js/notify-llm-sticker-cards.js');
const {STICKER_IDS,STICKER_PATH,normalizeStickerGallery,normalizeStickerReview,stickerReviewPath,stickerMeaningProblem}=await import('../src/js/notify-llm-sticker-view.js');
const {llmView,llmPatch,llmPatchMatches,validateLlmPatch}=await import('../src/js/notify-llm-view.js');

class Element {
  constructor(tag='div') {this.tagName=tag.toUpperCase();this.children=[];this.listeners=new Map();this.dataset={};this.attributes={};this.id='';this.className='';this.value='';this.hidden=false;this.disabled=false;this.checked=false;this._text='';this.classList={toggle(){},add(){},remove(){}};}
  set textContent(text){this._text=String(text??'');this.children=[];}
  get textContent(){return this._text+this.children.map(child=>child.textContent).join('');}
  append(...nodes){for(const node of nodes)if(node){node.parentElement=this;node.parentNode=this;this.children.push(node);}}
  appendChild(node){this.append(node);return node;}
  replaceChildren(...nodes){this.children=[];this._text='';this.append(...nodes);}
  setAttribute(key,value){this.attributes[key]=String(value);}
  getAttribute(key){return this.attributes[key];}
  addEventListener(key,fn){this.listeners.set(key,fn);}
  dispatch(key){return this.listeners.get(key)?.({target:this,preventDefault(){},stopPropagation(){}});}
  click(){return this.dispatch('click');}
  focus(){}
  scrollIntoView(){}
  remove(){if(this.parentElement)this.parentElement.children=this.parentElement.children.filter(child=>child!==this);}
}
function documentFixture(){
  const map=new Map(),created=[];const root=new Element();
  const doc={body:root,createElement(tag){const el=new Element(tag);created.push(el);return el;},getElementById:id=>map.get(id)||created.findLast(el=>el.id===id),querySelectorAll:selector=>selector==='[data-sticker-tab]'?tabs:[],addEventListener(){}};
  const tabs=['library','review','market','rules','collection'].map(tab=>{const el=new Element('button');el.dataset.stickerTab=tab;return el;});
  for(const id of Object.values(STICKER_IDS)){const el=new Element();el.id=id;el.parentElement=new Element('label');map.set(id,el);}
  root.querySelectorAll=()=>[...map.values(),...created].filter(el=>['INPUT','SELECT','TEXTAREA','BUTTON'].includes(el.tagName)||map.has(el.id));
  map.set('notify-llm-stickers',root);
  return {doc,tabs,els:Object.fromEntries(Object.entries(STICKER_IDS).map(([key,id])=>[key,map.get(id)]))};
}
const reply=(status,body)=>({ok:status<300,status,text:async()=>JSON.stringify(body)});
const change=(el,value,event='input')=>{el.value=value;return el.dispatch(event);};
async function harness(run,options={}){
  const prior={document:globalThis.document,fetch:globalThis.fetch,window:globalThis.window};
  const {doc,els,tabs}=documentFixture(),fixture=createStickerFixture(()=>1804300000),calls=[],notifications=[],confirmations=[];
  const state={busy:false};let dirty=0;
  const current={ready:true,collectImages:false,imageExtraHourly:6,providers:[],stickerGallery:normalizeStickerGallery(fixture.view())};
  globalThis.document=doc;globalThis.window={confirm:text=>{confirmations.push(text);return options.confirm??true;}};
  const request=request=>{const url=new URL(request.path,'http://localhost');return fixture.route(request.method,url.pathname,request.body,url.searchParams);};
  globalThis.fetch=async(path,init={})=>{
    const req={path:String(path),method:init.method||'GET',body:JSON.parse(init.body||'{}'),signal:init.signal};calls.push(req);
    const override=await options.respond?.(req,{fixture,current,request});
    const [status,body]=override||request(req);return reply(status,body);
  };
  let manager;const render=()=>renderStickerManager(doc,state,current,manager.handlers,state.busy);
  manager=bindStickerManager({doc,state,getView:()=>current,render,setBusy:value=>{state.busy=value;},reload:async()=>{current.stickerGallery=normalizeStickerGallery(fixture.view());},onDirty:()=>dirty++,notify:(text,tone)=>notifications.push({text,tone})});
  manager.wire();render();
  try{await run({doc,els,tabs,fixture,current,state,manager,render,calls,notifications,confirmations,dirty:()=>dirty});}
  finally{globalThis.document=prior.document;globalThis.fetch=prior.fetch;if(prior.window===undefined)delete globalThis.window;else globalThis.window=prior.window;}
}
const selectFirst=({els})=>els['review-grid'].children[0].click();

test('包目录与分类入口复用浏览状态，不改会话选包或产生请求',async()=>{
  await harness(async({els,state,current,calls})=>{
    const before=structuredClone(current.stickerGallery.rules);
    state.stickersUI.selected.add(current.stickerGallery.items[0].id);
    await els['pack-list'].children.find(row=>row.dataset.packId==='reactions').click();
    assert.equal(state.stickersUI.pack,'reactions');assert.equal(els['browse-pack'].value,'reactions');
    assert.equal(els['pack-title'].textContent,'日常反应');assert.equal(state.stickersUI.selected.size,0);
    assert.equal(els['pack-list'].children.find(row=>row.dataset.packId==='reactions').attributes['aria-pressed'],'true');
    await els['category-list'].children.find(row=>row.dataset.category==='happy').click();
    assert.equal(state.stickersUI.category,'happy');assert.equal(els['browse-category'].value,'happy');
    assert.equal(els['category-list'].children.find(row=>row.dataset.category==='happy').attributes['aria-pressed'],'true');
    assert.deepEqual(current.stickerGallery.rules,before);assert.equal(calls.length,0);
  });
});

test('包目录切换保留未确认放弃的编辑草稿',async()=>{
  await harness(async({els,state,calls,confirmations})=>{
    await els['pack-edit'].click();await change(els['pack-name'],'保留的包名');
    await els['pack-list'].children.find(row=>row.dataset.packId==='reactions').click();
    assert.equal(state.stickersUI.pack,'local');assert.equal(els['pack-name'].value,'保留的包名');
    assert.equal(state.stickersUI.packDraft.name,'保留的包名');assert.equal(confirmations.length,1);assert.equal(calls.length,0);
  },{confirm:false});
});

test('图库先浏览图片，收集配置独立切换且保留草稿和选包规则',async()=>{
  await harness(async({els,tabs,state,current,calls,dirty})=>{
    const before=structuredClone(current.stickerGallery.rules);
    assert.equal(els.library.hidden,false);assert.equal(els.collection.hidden,true);
    await tabs.find(tab=>tab.dataset.stickerTab==='collection').click();
    assert.equal(els.library.hidden,true);assert.equal(els.collection.hidden,false);
    els['collect-enabled'].checked=true;await els['collect-enabled'].dispatch('change');
    await change(els['collect-budget'],'9');
    await tabs.find(tab=>tab.dataset.stickerTab==='library').click();
    assert.equal(els.collection.hidden,true);assert.equal(els.library.hidden,false);
    await tabs.find(tab=>tab.dataset.stickerTab==='collection').click();
    assert.equal(els['collect-budget'].value,'9');assert.equal(state.stickersUI.collectionDraft.enabled,true);
    assert.ok(dirty()>0);assert.deepEqual(current.stickerGallery.rules,before);assert.equal(calls.length,0);
    assert.match(els.scope.textContent,/按节点保存/);
  });
});

test('library detail opens the complete image without selecting it or inventing per-image provenance',async()=>{
  await harness(async({els,state,current,calls})=>{
    const tile=els.grid.children[0];
    assert.equal(tile.tagName,'ARTICLE');
    const open=tile.children.find(node=>node.className.includes('notify-sticker-image-button'));
    const details=tile.children.find(node=>node.tagName==='DETAILS');
    const item=current.stickerGallery.items.find(item=>item.id===tile.dataset.itemId);
    assert.equal(details.open,false);
    await open.click();
    assert.equal(details.open,true);
    assert.equal(state.stickersUI.selected.size,0);
    const body=details.children[1];
    assert.equal(body.children[0].src,`${STICKER_PATH}/${encodeURIComponent(item.file)}`);
    assert.match(body.textContent,/所属包来源/);
    if(!item.understanding)assert.match(body.textContent,/群内用途未记录/);
    details.listeners.get('keydown')({key:'Escape',preventDefault(){},stopPropagation(){}});
    assert.equal(details.open,false);
    assert.equal(calls.length,0);
  });
});

test('群内已收录生成图显示实际群范围与来源，不展示再次批准或编造识图事实',async()=>{
  await harness(async({els,current,render,calls})=>{
    const item=current.stickerGallery.items.find(item=>item.id===els.grid.children[0].dataset.itemId);
    delete item.understanding;
    item.generated={local_id:1,operation_id:'generation-operation',source:'生成模型：fixture-image'};
    const group=current.stickerGallery.groups.find(group=>group.local_id===1);
    render();
    const tile=els.grid.children.find(tile=>tile.dataset.itemId===item.id);
    assert.match(tile.textContent,/生成图片/);
    assert.ok(tile.textContent.includes(`仅供 ${group?.label || '群 1'} 使用`));
    tile.children.find(node=>node.className.includes('notify-sticker-image-button')).click();
    assert.match(tile.textContent,/图片来源生成模型：fixture-image/);
    assert.doesNotMatch(tile.textContent,/批准|编辑理解|画面/);
    assert.equal(calls.length,0);
  });
});

test('单独停用图片显示真实状态，候选开关提交精确成员及图库修订',async()=>{
  await harness(async({els,current,render,calls})=>{
    const item=current.stickerGallery.items.find(item=>item.id===els.grid.children[0].dataset.itemId);item.disabled=true;item.plugin_owner={identity:{plugin_id:'source-plugin'}};
    const revision=current.stickerGallery.revision;render();const tile=els.grid.children.find(tile=>tile.dataset.itemId===item.id);
    assert.match(tile.textContent,/单独停用/);assert.match(tile.textContent,/来源插件管理/);
    tile.children.find(node=>node.className.includes('notify-sticker-image-button')).click();
    const body=tile.children.find(node=>node.tagName==='DETAILS').children[1];const label=body.children.find(node=>node.tagName==='LABEL');
    assert.equal(label.children[0].checked,false);assert.match(body.textContent,/来源插件、素材所属包与群使用规则/);
    label.children[0].checked=true;label.children[0].dispatch('change');await new Promise(resolve=>setImmediate(resolve));
    assert.equal(calls.length,1);assert.equal(calls[0].path,`${STICKER_PATH}/tags`);
    assert.deepEqual(calls[0].body,{id:item.id,tags:item.tags,disabled:false,expected_revision:revision});
  },{respond:(request,{current})=>request.path.endsWith('/tags')?[200,{success:true,data:{sticker:{id:request.body.id,disabled:request.body.disabled},revision:current.stickerGallery.revision+1}}]:null});
});

test('参考专用素材详情说明用途，不显示普通聊天表情范围',async()=>{
  await harness(async({els,current,render})=>{
    const item=current.stickerGallery.items.find(item=>item.id===els.grid.children[0].dataset.itemId);
    delete item.understanding;item.reference_only=true;render();
    const tile=els.grid.children.find(tile=>tile.dataset.itemId===item.id);
    tile.children.find(node=>node.className.includes('notify-sticker-image-button')).click();
    assert.match(tile.textContent,/仅作角色参考，不作为聊天表情发送/);
    assert.doesNotMatch(tile.textContent,/按使用规则选用|编辑理解/);
  });
});

test('bulk movement confirms exact selected scope and displays only the API changed count',async()=>{
  await harness(async({els,state,current,calls,confirmations,render})=>{
    const ui=state.stickersUI;
    const items=current.stickerGallery.items.filter(item=>item.pack_id===ui.pack).slice(0,2);
    for(const item of items)ui.selected.add(item.id);
    ui.targetPack=ui.pack;ui.targetCategory=items[0].category;
    render();
    await els.move.click();
    assert.equal(calls.length,1);
    assert.equal(calls[0].path,`${STICKER_PATH}/items/bulk`);
    assert.deepEqual(calls[0].body.ids,items.map(item=>item.id));
    assert.match(confirmations[0],new RegExp(`已选 ${items.length} 张`));
    assert.match(confirmations[0],/移到/);
    assert.equal(els.result.textContent,`已移动 ${items.length} 张图片。`);
    assert.equal(ui.selected.size,0);
  });
});

test('cancelling bulk deletion preserves selection and produces no write',async()=>{
  await harness(async({els,state,current,calls,confirmations,render})=>{
    const item=current.stickerGallery.items.find(item=>item.pack_id===state.stickersUI.pack);
    state.stickersUI.selected.add(item.id);render();
    await els.delete.click();
    assert.equal(calls.length,0);
    assert.equal(state.stickersUI.selected.has(item.id),true);
    assert.match(confirmations[0],/删除.*已选 1 张/);
  },{confirm:false});
});

test('community and GitHub installs use the longer deadline, show progress and block duplicates without changing rules',async context=>{
  const timeouts=[],schedule=globalThis.setTimeout;
  context.mock.method(globalThis,'setTimeout',(callback,delay,...args)=>{timeouts.push(delay);return schedule(callback,delay,...args);});
  let release;
  await harness(async env=>{
    const {els,state,manager,current,calls,notifications}=env;
    const savedRules=structuredClone(current.stickerGallery.rules);
    state.stickersUI.rulesDraft={default_packs:['reactions'],groups:{1:[]}};
    const draftRules=structuredClone(state.stickersUI.rulesDraft);
    els['github-repo'].value='owner/large-pack';els['github-ref'].value='release/chat';els['github-subpath'].value='packs/v1..2';
    for(const source of ['community','github']) {
      state.stickersUI.tab='market';env.render();els.result.textContent='先前安装完成。';
      const before=calls.length;
      const pending=source==='community'?manager.handlers.stickerInstallCommunity('community-reactions'):els['github-install'].click();
      assert.equal(timeouts.at(-1),300000);
      assert.equal(state.busy,true);assert.equal(els['github-install'].disabled,true);assert.equal(els['github-repo'].disabled,true);
      assert.match(els.result.textContent,/正在下载并校验表情包.*几分钟/);
      assert.equal(els.result.textContent.includes('先前安装完成'),false);
      await manager.handlers.stickerInstallCommunity('community-reactions');await els['github-install'].click();
      assert.equal(calls.length,before+1);
      assert.equal(calls.at(-1).path,`${STICKER_PATH}/install`);
      assert.deepEqual(calls.at(-1).body,source==='community'?{community_id:'community-reactions'}:{source:{type:'github',repo:'owner/large-pack',ref:'release/chat',subpath:'packs/v1..2'}});
      release();await pending;
      assert.equal(state.busy,false);assert.equal(els['github-install'].disabled,false);
      assert.match(els.result.textContent,/安装完成/);assert.equal(els.result.textContent.includes('正在下载'),false);
      assert.deepEqual(current.stickerGallery.rules,savedRules);assert.deepEqual(state.stickersUI.rulesDraft,draftRules);
    }
    assert.equal(notifications.length,2);
    await els['community-refresh'].click();assert.equal(timeouts.at(-1),10000);
    state.stickersUI.packDraft={edit:false,id:'custom-pack',name:'自建包',enabled:true};env.render();
    await els['pack-save'].click();assert.equal(timeouts.at(-1),60000);
    assert.equal(current.stickerGallery.packs.some(pack=>pack.id==='custom-pack'),true);
  },{respond:(req,{request})=>req.path===`${STICKER_PATH}/install`?new Promise(resolve=>{release=()=>resolve(request(req));}):null});
});
test('failed remote installs clear stale success and pending text while preserving source, selection and rules',async()=>{
  for(const status of [400,409,401]) {
    await harness(async env=>{
      const {els,state,current,calls,notifications}=env;
      const savedRules=structuredClone(current.stickerGallery.rules),pack=state.stickersUI.pack;
      state.stickersUI.tab='market';state.stickersUI.rulesDraft={default_packs:[],groups:{1:[]}};
      const draftRules=structuredClone(state.stickersUI.rulesDraft);
      els['github-repo'].value='owner/large-pack';els['github-ref'].value='release';els['github-subpath'].value='memes';
      els['import-file'].value='local-pack.zip';els.result.textContent='先前安装完成。';
      await els['github-install'].click();
      assert.equal(calls.length,1);assert.equal(calls[0].method,'POST');assert.equal(notifications.length,0);
      assert.equal(els.result.textContent,'');assert.equal(els.error.hidden,false);
      assert.match(els.error.textContent,status===401?/登录已失效.*确认状态/:/安装被拒绝/);
      assert.equal(state.busy,false);assert.equal(els['github-install'].disabled,false);assert.equal(els['github-repo'].disabled,false);
      assert.equal(els['github-repo'].value,'owner/large-pack');assert.equal(els['github-ref'].value,'release');assert.equal(els['github-subpath'].value,'memes');assert.equal(els['import-file'].value,'local-pack.zip');
      assert.equal(state.stickersUI.pack,pack);assert.equal(state.stickersUI.tab,'market');
      assert.deepEqual(current.stickerGallery.rules,savedRules);assert.deepEqual(state.stickersUI.rulesDraft,draftRules);
      els.result.textContent='先前安装完成。';els['github-repo'].value='bad/source/path';
      await els['github-install'].click();assert.equal(calls.length,1);assert.equal(els.result.textContent,'');
      assert.match(els.error.textContent,/GitHub/);
    },{respond:req=>req.path===`${STICKER_PATH}/install`?[status,{success:false,message:'安装被拒绝'}]:null});
  }
});
test('remote install timeout waits five minutes and requires readback without replaying the write',async context=>{
  context.mock.timers.enable({apis:['setTimeout']});
  await harness(async env=>{
    const {els,state,manager,calls,notifications}=env;
    state.stickersUI.tab='market';els.result.textContent='先前安装完成。';
    const pending=manager.handlers.stickerInstallCommunity('large-pack');
    assert.equal(calls.length,1);
    context.mock.timers.tick(60000);assert.equal(calls[0].signal.aborted,false);assert.equal(state.busy,true);
    context.mock.timers.tick(239999);assert.equal(calls[0].signal.aborted,false);
    context.mock.timers.tick(1);await pending;
    assert.equal(calls[0].signal.aborted,true);assert.equal(calls.length,1);assert.equal(notifications.length,0);
    assert.equal(state.busy,false);assert.equal(els['github-install'].disabled,false);
    assert.equal(els.result.textContent,'');assert.match(els.error.textContent,/请求超时.*刷新确认操作结果后再重试/);
    assert.equal(state.stickersUI.tab,'market');
  },{respond:req=>req.path===`${STICKER_PATH}/install`?new Promise((resolve,reject)=>req.signal.addEventListener('abort',()=>reject(req.signal.reason),{once:true})):null});
});

test('collection defaults and explicit patch fields preserve old callers; budget range is enforced',()=>{
  const view=llmView({config:{llm:{}}});assert.equal(view.collectImages,false);assert.equal(view.imageExtraHourly,6);
  assert.equal(Object.hasOwn(llmPatch({}), 'collect_images'),false);
  const patch=llmPatch({collectImages:true,imageExtraHourly:'12'});assert.equal(patch.collect_images,true);assert.equal(patch.image_extra_hourly,12);
  assert.equal(llmPatchMatches(patch,{...patch}),true);assert.equal(llmPatchMatches(patch,{...patch,image_extra_hourly:6}),false);
  for(const value of [0,31,1.5,''])assert.match(validateLlmPatch(llmPatch({imageExtraHourly:value}))[0],/1–30/);
  assert.equal(stickerMeaningProblem('有效用途','self'),'');assert.match(stickerMeaningProblem('','other'),/用途/);
  assert.equal(normalizeStickerReview({items:[]}),null);assert.equal(stickerReviewPath(2,'3'),`${STICKER_PATH}/review?page=2&local_id=3`);
});
test('opening review does not fetch; manual read has 24-row pages and group filtering',async()=>{
  await harness(async env=>{
    const {tabs,els,calls}=env;tabs[1].click();assert.equal(calls.length,0);
    await els['review-refresh'].click();assert.equal(calls.length,1);assert.equal(els['review-grid'].children.length,24);assert.equal(els['review-page'].textContent,'1 / 2');
    await els['review-next'].click();assert.equal(els['review-grid'].children.length,3);assert.equal(els['review-page'].textContent,'2 / 2');
    await change(els['review-group'],'1','change');assert.equal(els['review-grid'].children.length,13);assert.equal(els['review-page'].textContent,'1 / 1');
    assert.match(calls.at(-1).path,/page=1&local_id=1/);
  });
});
test('approval sends exact review DTO and adopts readback without enabling/selecting target pack',async()=>{
  await harness(async env=>{
    const {els,current,fixture,calls,notifications}=env;
    fixture.route('PUT',`${STICKER_PATH}/packs/reactions`,{name:'日常反应',enabled:false});
    current.stickerGallery=normalizeStickerGallery(fixture.view());env.render();
    await els['review-refresh'].click();selectFirst(env);
    assert.match(els['review-context'].textContent,/图中文字.*我先睡了.*来源文字.*今晚又熬夜/);
    await change(els['review-pack'],'reactions','change');change(els['review-name'],'已审困猫');change(els['review-tags'],'熬夜,自嘲');change(els['review-usage'],'本群熬夜自嘲');change(els['review-perspective'],'self','change');
    const rules=structuredClone(current.stickerGallery.rules);await els['review-approve'].click();
    const write=calls.find(call=>call.method==='PUT');assert.deepEqual(Object.keys(write.body).sort(),['action','category','expected_revision','name','pack_id','perspective','tags','usage']);
    assert.equal(write.body.pack_id,'reactions');assert.equal(write.body.expected_revision,2);
    const item=current.stickerGallery.items.find(item=>item.name==='已审困猫');assert.equal(item.understanding.local_id,1);assert.equal(item.understanding.usage,'本群熬夜自嘲');
    assert.equal(current.stickerGallery.packs.find(pack=>pack.id==='reactions').enabled,false);assert.deepEqual(current.stickerGallery.rules,rules);
    assert.equal(els['review-editor'].hidden,true);assert.match(els['review-result'].textContent,/是否参与回复仍由使用规则决定/);assert.equal(notifications.length,1);
  });
});
test('400 retains fields/filter and safe error; no successful notification',async()=>{
  await harness(async env=>{
    const {els,state,notifications}=env;await change(els['review-group'],'1','change');selectFirst(env);change(els['review-usage'],'保留这段用途');
    await els['review-approve'].click();assert.equal(state.stickersUI.review.group,'1');assert.equal(els['review-usage'].value,'保留这段用途');assert.match(els['review-error'].textContent,/审核内容/);assert.equal(els['review-error'].textContent.includes('secret'),false);assert.equal(notifications.length,0);
    assert.equal(els['review-approve'].disabled,false);
  },{respond:req=>req.method==='PUT'?[400,{success:false,message:'secret upstream detail',data:{code:'invalid_field'}}]:null});
});
test('409 requires a successful manual refresh before retry, retains draft and filter',async()=>{
  await harness(async env=>{
    const {els,fixture,state,calls}=env;await change(els['review-group'],'1','change');selectFirst(env);change(els['review-name'],'草稿名称');change(els['review-usage'],'草稿用途');
    fixture.route('PUT',`${STICKER_PATH}/tags`,{id:fixture.view().items[0].id,tags:['变化']});
    await els['review-approve'].click();assert.equal(els['review-approve'].disabled,true);assert.equal(state.stickersUI.review.stale,true);assert.equal(els['review-name'].value,'草稿名称');
    selectFirst(env);assert.equal(els['review-approve'].disabled,true,'reselect cannot bypass refresh');
    const writes=calls.filter(call=>call.method==='PUT').length;await els['review-approve'].click();assert.equal(calls.filter(call=>call.method==='PUT').length,writes);
    await els['review-refresh'].click();assert.equal(els['review-group'].value,'1');assert.equal(els['review-name'].value,'草稿名称');assert.equal(els['review-usage'].value,'草稿用途');assert.equal(els['review-approve'].disabled,false);
    await els['review-approve'].click();assert.equal(calls.filter(call=>call.method==='PUT').at(-1).body.expected_revision,2);assert.match(els['review-result'].textContent,/已收录/);
  });
});
test('invalid success envelope is not approval success; draft stays and actions require readback',async()=>{
  await harness(async env=>{
    const {els,notifications}=env;await els['review-refresh'].click();selectFirst(env);await els['review-approve'].click();
    assert.equal(els['review-editor'].hidden,false);assert.equal(els['review-approve'].disabled,true);assert.equal(notifications.length,0);assert.equal(els['review-result'].textContent,'');
  },{respond:req=>req.method==='PUT'?[200,{success:true,data:{}}]:null});
});
test('unbound groups cannot approve but can discard; filter preserved and empty state shown',async()=>{
  await harness(async env=>{
    const {els,calls}=env;await change(els['review-group'],'3','change');selectFirst(env);assert.equal(els['review-approve'].disabled,true);assert.equal(els['review-discard'].disabled,false);
    assert.match(els['review-context'].textContent,/已解绑/);await els['review-discard'].click();
    assert.deepEqual(calls.find(call=>call.method==='DELETE').body,{expected_revision:1});assert.equal(els['review-group'].value,'3');assert.equal(els['review-grid'].children.length,0);assert.equal(els['review-empty'].hidden,false);
  });
});
test('read errors keep prior records and drafts, show safe error and disable mutations',async()=>{
  let reads=0;
  await harness(async env=>{
    const {els}=env;await els['review-refresh'].click();selectFirst(env);change(els['review-usage'],'不可丢失');await els['review-refresh'].click();
    assert.equal(els['review-grid'].children.length,24);assert.equal(els['review-usage'].value,'不可丢失');assert.equal(els['review-approve'].disabled,true);assert.match(els['review-error'].textContent,/图库暂时无法读取/);
  },{respond:req=>req.method==='GET'&&++reads===2?[500,{success:false,message:'sensitive',data:{code:'gallery_corrupt'}}]:null});
});
test('busy disables repeat requests and re-enables controls after response',async()=>{
  let release;let announce;const started=new Promise(resolve=>announce=resolve);
  await harness(async env=>{
    const {els,calls}=env;await els['review-refresh'].click();selectFirst(env);
    const pending=els['review-approve'].click();await started;assert.equal(els['review-approve'].disabled,true);assert.equal(els['review-name'].disabled,true);
    await els['review-approve'].click();assert.equal(calls.filter(call=>call.method==='PUT').length,1);release();await pending;assert.equal(els['review-refresh'].disabled,false);
  },{respond:(req,{request})=>req.method==='PUT'?new Promise(resolve=>{release=()=>resolve(request(req));announce();}):null});
});
test('learned meaning editor saves only usage/perspective with library revision; scope remains fixed',async()=>{
  await harness(async env=>{
    const {els,current,manager,calls}=env;await els['review-refresh'].click();selectFirst(env);await els['review-approve'].click();
    const item=current.stickerGallery.items.find(item=>item.understanding);manager.handlers.stickerMeaningEdit(item);change(els['meaning-usage'],'新的提醒含义');change(els['meaning-perspective'],'other','change');await els['meaning-save'].click();
    const write=calls.at(-1);assert.match(write.path,/\/items\/.*\/meaning$/);assert.deepEqual(write.body,{expected_revision:2,usage:'新的提醒含义',perspective:'other'});
    assert.equal(current.stickerGallery.items.find(row=>row.id===item.id).understanding.local_id,1);assert.match(els['meaning-result'].textContent,/已保存/);
  });
});
test('meaning 409 keeps edits, refresh then manual retry uses latest revision',async()=>{
  await harness(async env=>{
    const {els,current,manager,fixture,calls}=env;await els['review-refresh'].click();selectFirst(env);await els['review-approve'].click();const item=current.stickerGallery.items.find(row=>row.understanding);manager.handlers.stickerMeaningEdit(item);
    change(els['meaning-usage'],'保留含义草稿');fixture.route('PUT',`${STICKER_PATH}/tags`,{id:item.id,tags:['新']});await els['meaning-save'].click();
    assert.equal(els['meaning-save'].disabled,true);assert.equal(els['meaning-usage'].value,'保留含义草稿');manager.handlers.stickerMeaningEdit(item);assert.equal(els['meaning-save'].disabled,true);
    await els['meaning-refresh'].click();assert.equal(els['meaning-usage'].value,'保留含义草稿');assert.equal(els['meaning-save'].disabled,false);await els['meaning-save'].click();assert.equal(calls.at(-1).body.expected_revision,3);
  });
});
test('authoritative sanitized meaning readback is accepted and shown instead of a false failed save',async()=>{
  await harness(async env=>{
    const {els,current,manager}=env;await els['review-refresh'].click();selectFirst(env);change(els['review-usage'],'第一行\n第二行');await els['review-approve'].click();
    assert.match(els['review-result'].textContent,/已收录/);
    const item=current.stickerGallery.items.find(row=>row.understanding);assert.equal(item.understanding.usage,'第一行 第二行');
    manager.handlers.stickerMeaningEdit(item);change(els['meaning-usage'],'提醒\n休息');await els['meaning-save'].click();
    assert.equal(els['meaning-usage'].value,'提醒 休息');assert.match(els['meaning-result'].textContent,/已保存/);
  },{respond:(req,{request})=>req.method==='PUT'&&Object.hasOwn(req.body,'usage')?request({...req,body:{...req.body,usage:req.body.usage.replace(/\s+/g,' ')}}):null});
});
test('export shows scoped skip count and asks before downloading; cancellation has no request',async()=>{
  await harness(async env=>{
    const {els,calls}=env;await els['review-refresh'].click();selectFirst(env);await els['review-approve'].click();
    assert.match(els['export-note'].textContent,/跳过 1 张/);const count=calls.length;await els['pack-export'].click();assert.equal(calls.length,count);assert.match(env.confirmations.at(-1),/跳过 1 张/);
  },{confirm:false});
});
test('collection uses settings draft and runtime counter updates repaint only status, not review inputs',async()=>{
  await harness(async env=>{
    const {els,manager,current,calls,dirty}=env;assert.deepEqual(manager.settings(),{enabled:false,budget:6});
    els['collect-enabled'].checked=true;els['collect-enabled'].dispatch('change');change(els['collect-budget'],'12');assert.equal(dirty(),2);assert.equal(calls.length,0);assert.deepEqual(manager.settings(),{enabled:true,budget:'12'});assert.match(els['collect-state'].textContent,/尚无可用/);
    current.collectImages=true;current.imageExtraHourly=12;current.visionProvider='p2';current.visionModel='m';current.providers=[{id:'p2',base_url:'https://example.com',set:true,models:[{id:'m',vision:true}]}];manager.settingsSaved();env.render();
    await els['review-refresh'].click();selectFirst(env);change(els['review-usage'],'保留焦点文字');const before=els['review-context'].children[0];const count=calls.length;
    manager.status({extra_used:12,extra_limit:12,extra_remaining:0});assert.match(els['collect-state'].textContent,/额度已用完/);assert.equal(els['review-usage'].value,'保留焦点文字');assert.equal(els['review-context'].children[0],before);assert.equal(calls.length,count);
    manager.status(null);assert.match(els['collect-state'].textContent,/每小时最多 12 次/);
  });
});
