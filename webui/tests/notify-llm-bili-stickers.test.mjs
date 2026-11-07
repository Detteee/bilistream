import test from 'node:test';
import assert from 'node:assert/strict';
import { createBiliEmoteFixture } from '../mock/bili-emote-fixtures.mjs';
import { BILI_EMOTE_IDS, BILI_EMOTE_PATH, biliEmoteImage } from '../src/js/notify-llm-bili-sticker-state.js';
if(!globalThis.document)globalThis.document={addEventListener(){}};
const {bindBiliStickers,renderBiliStickers}=await import('../src/js/notify-llm-bili-stickers.js');

class Element {
  constructor(tag='div'){this.tagName=tag.toUpperCase();this.children=[];this.value='';this.checked=false;this.hidden=false;this.disabled=false;this.dataset={};this.listeners=new Map();this.attributes={};this._text='';}
  set textContent(value){this._text=String(value??'');this.children=[];}
  get textContent(){return this._text+this.children.map(child=>child.textContent).join('');}
  get options(){return this.children;}
  append(...children){this.children.push(...children);}
  replaceChildren(...children){this._text='';this.children=children;}
  setAttribute(key,value){this.attributes[key]=String(value);}
  addEventListener(event,handler){this.listeners.set(event,handler);}
  dispatch(event){return this.listeners.get(event)?.({target:this});}
  click(){return this.dispatch('click');}
  focus(){}
}
function documentFixture(){
  const els=Object.fromEntries(Object.keys(BILI_EMOTE_IDS).map(key=>[key,new Element()]));
  const events=new Map();
  return {els,doc:{getElementById:id=>els[Object.keys(BILI_EMOTE_IDS).find(key=>BILI_EMOTE_IDS[key]===id)],
    createElement:tag=>new Element(tag),addEventListener:(event,fn)=>events.set(event,fn),dispatchEvent:event=>events.get(event.type)?.(event)}};
}
const change=(el,value,event='input')=>{el.value=value;el.dispatch(event);};
async function harness(run,respond){
  const old={document:globalThis.document,window:globalThis.window,fetch:globalThis.fetch};
  const {doc,els}=documentFixture(),fixture=createBiliEmoteFixture(),state={busy:false,stickersUI:{tab:'bilibili'}},calls=[],notices=[],confirms=[],scopes=new Map();
  doc.addEventListener('bilistream:notify-scope-change',event=>scopes.set(event.detail.id,event.detail));
  globalThis.document=doc;globalThis.window={confirm:text=>{confirms.push(text);return true;}};
  const route=req=>fixture.route(req.method,req.path,req.body);
  globalThis.fetch=async(path,options={})=>{
    const req={path:String(path),method:options.method||'GET',body:JSON.parse(options.body||'{}')};calls.push(req);
    const [status,body]=await respond?.(req,{fixture,route})||route(req);
    return {ok:status<300,status,text:async()=>JSON.stringify(body)};
  };
  let manager;const render=()=>renderBiliStickers(doc,state,manager.handlers,state.busy);
  manager=bindBiliStickers({doc,state,getView:()=>({ready:true}),render,setBusy:value=>state.busy=value,notify:message=>notices.push(message)});
  manager.wire();render();
  try{await run({doc,els,fixture,state,calls,notices,confirms,manager,render,scopes});}
  finally{Object.assign(globalThis,old);}
}
const select=(env,index=0)=>env.els.grid.children[index].click();

test('native emote scope distinguishes pristine reads and actual edits without extra requests',async()=>{
  await harness(async env=>{
    const {manager,els,scopes,calls,state}=env;
    const scope=()=>scopes.get('bili-emotes');
    assert.equal(scope().state,'unloaded');
    await manager.open();select(env);
    assert.equal(scope().state,'clean');
    assert.equal(scope().target,BILI_EMOTE_IDS.panel);
    const original=els.usage.value;
    change(els.usage,'本地用途草稿');
    assert.equal(scope().state,'dirty');
    assert.equal(JSON.stringify(scope()).includes('本地用途草稿'),false);
    change(els.usage,original);
    assert.equal(scope().state,'clean');
    els.enabled.checked=!state.biliEmotes.draft.item.enabled;els.enabled.dispatch('change');
    assert.equal(scope().state,'dirty');
    await els.save.click();
    assert.equal(scope().state,'clean');
    assert.deepEqual(calls.map(call=>call.method),['GET','PUT']);
  });
});

test('native emote pending scope survives edits and failed reread until existing readback succeeds',async()=>{
  let release,started,failRead=false;
  const seen=new Promise(resolve=>started=resolve);
  await harness(async env=>{
    const {manager,els,scopes,calls}=env;const scope=()=>scopes.get('bili-emotes');
    await manager.open();select(env);change(els.usage,'等待中的用途');
    const saving=els.save.click();await seen;
    assert.equal(scope().state,'saving');
    release();await saving;
    assert.equal(scope().state,'pending');
    change(els.usage,'继续编辑但仍需核对');
    assert.equal(scope().state,'pending');
    failRead=true;await els.read.click();
    assert.equal(scope().state,'pending');
    failRead=false;await els.read.click();
    assert.equal(scope().state,'dirty');
    assert.equal(els.usage.value,'继续编辑但仍需核对');
    assert.equal(calls.filter(call=>call.method==='PUT').length,1);
  },req=>{
    if(req.method==='PUT')return new Promise((resolve,reject)=>{release=()=>reject(new TypeError('network failed'));started();});
    if(failRead)throw new TypeError('read failed');
  });
});

test('open reads saved metadata only; page/filter/preview require no paid call',async()=>{
  await harness(async env=>{
    const {els,calls,manager}=env;assert.equal(calls.length,0);await manager.open();
    assert.deepEqual(calls.map(call=>call.method),['GET']);assert.equal(els.grid.children.length,24);assert.equal(els.page.textContent,'1 / 2');
    await manager.open();assert.equal(calls.length,1);els.next.click();assert.equal(els.grid.children.length,3);
    change(els.filter,'房间表情 03');assert.equal(els.grid.children.length,1);assert.match(els.grid.textContent,/需要粉丝牌等级 3/);
    select(env);assert.match(els.context.textContent,/图中文字.*我先躺会儿.*画面事实.*猫咪/);assert.equal(calls.length,1);
  });
});
test('edit exact CAS payload, adopts sanitized meaning and can manually understand pending emotes',async()=>{
  await harness(async env=>{
    const {manager,els,calls,fixture}=env;await manager.open();select(env,1);
    assert.match(els.context.textContent,/尚无已保存/);change(els.usage,'想休息\n接得住');change(els.perspective,'self','change');
    await els.save.click();assert.deepEqual(calls.at(-1),{method:'PUT',path:BILI_EMOTE_PATH,body:{expected_revision:4,emoticon_unique:'room_2',enabled:true,usage:'想休息\n接得住',perspective:'self'}});
    assert.equal(els.usage.value,'想休息 接得住');assert.equal(fixture.view().entries[1].state,'manual');assert.match(els.context.textContent,/已手动填写/);
    assert.match(els.result.textContent,/已保存/);
  });
});
test('409 keeps edits and blocks mutations until explicit read; selecting the same item cannot clear conflict',async()=>{
  await harness(async env=>{
    const {manager,els,calls,fixture,scopes}=env;await manager.open();select(env);change(els.usage,'保留的草稿');fixture.change();
    await els.save.click();assert.equal(els.save.disabled,true);assert.equal(els.usage.value,'保留的草稿');assert.match(els.error.textContent,/草稿已保留/);
    assert.equal(scopes.get('bili-emotes').state,'conflict');
    select(env);await els.save.click();assert.equal(calls.filter(call=>call.method==='PUT').length,1);
    await els.read.click();assert.equal(els.usage.value,'保留的草稿');assert.equal(els.save.disabled,false);
    assert.equal(scopes.get('bili-emotes').state,'dirty');
    await els.save.click();assert.equal(calls.at(-1).body.expected_revision,5);
  });
});
test('malformed success/network errors keep draft and demand readback; failed read retains directory',async()=>{
  let failRead=false;
  await harness(async env=>{
    const {manager,els,notices}=env;await manager.open();select(env);change(els.usage,'编辑不丢失');
    await els.save.click();assert.equal(els.save.disabled,true);assert.equal(notices.length,0);assert.equal(els.usage.value,'编辑不丢失');
    failRead=true;await els.read.click();assert.equal(els.grid.children.length,24);assert.equal(els.usage.value,'编辑不丢失');assert.equal(els.save.disabled,true);
  },req=>{if(req.method==='PUT')return [200,{success:true,data:{}}];if(failRead)throw new TypeError('network failed');});
});
test('validation error permits correction without losing fields',async()=>{
  await harness(async env=>{
    await env.manager.open();select(env);change(env.els.usage,'保留');await env.els.save.click();
    assert.equal(env.els.save.disabled,false);assert.equal(env.els.usage.value,'保留');assert.match(env.els.error.textContent,/检查编辑内容/);
  },req=>req.method==='PUT'?[400,{success:false,message:'private upstream detail'}]:null);
});
test('room replacement cannot attach old draft to same native identifier',async()=>{
  await harness(async env=>{
    await env.manager.open();select(env);change(env.els.usage,'旧房间用途');env.fixture.change({room_id:888});await env.els.read.click();
    assert.equal(env.els.save.disabled,true);assert.equal(env.els.usage.value,'旧房间用途');assert.match(env.els.error.textContent,/房间已变化/);
  });
});
test('explicit recognition sends selected identifier or missing batch and refuses unavailable Image View',async()=>{
  await harness(async env=>{
    const {manager,els,calls,fixture,confirms}=env;await manager.open();select(env);await els.reanalyze.click();
    assert.deepEqual(calls.at(-1).body,{expected_revision:4,emoticon_unique:'room_1'});assert.match(confirms[0],/Image View/);assert.equal(els.reanalyze.disabled,true);
    fixture.change({working:false});await els.read.click();await els.recognize.click();assert.equal(calls.at(-1).body.emoticon_unique,null);
    fixture.change({working:false,image_view_ready:false});await els.read.click();const before=calls.length;await els.recognize.click();
    assert.equal(calls.length,before);assert.equal(els.recognize.disabled,true);assert.match(els.status.textContent,/手动填写/);
  });
});
test('duplicate actions are blocked and browser auth epoch discards late successful response',async()=>{
  let release,started;const seen=new Promise(resolve=>started=resolve);
  await harness(async env=>{
    const {manager,els,calls,doc,notices}=env;await manager.open();select(env);change(els.usage,'保留登录前的草稿');
    const pending=els.save.click();await seen;await els.save.click();assert.equal(calls.filter(call=>call.method==='PUT').length,1);
    doc.dispatchEvent({type:'webui-auth-changed'});assert.equal(els.save.disabled,true);release();await pending;
    assert.equal(notices.length,0);assert.equal(els.save.disabled,true);assert.equal(els.usage.value,'保留登录前的草稿');assert.match(els.error.textContent,/登录状态已变化/);
  },(req,{route})=>req.method==='PUT'?new Promise(resolve=>{release=()=>resolve(route(req));started();}):null);
});
test('thumbnail source is restricted to the validated CDN',()=>{
  assert.equal(biliEmoteImage('https://i0.hdslb.com/bfs/x.png'),'https://i0.hdslb.com/bfs/x.png');
  for(const url of ['javascript:alert(1)','http://i0.hdslb.com/x','https://i0.hdslb.com.evil/x','https://user:secret@i0.hdslb.com/x'])assert.equal(biliEmoteImage(url),'');
});
