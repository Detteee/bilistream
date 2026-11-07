import test from 'node:test';
import assert from 'node:assert/strict';

if(!globalThis.document)globalThis.document={addEventListener(){}};
const {createCharacterEditor,characterSaveMatches}=await import('../src/js/notify-llm-characters.js');

class Element {
  constructor(){this.value='';this.checked=false;this.children=[];this.listeners=new Map();}
  replaceChildren(...children){this.children=children;}
  addEventListener(type,listener){this.listeners.set(type,listener);}
  dispatch(type){return this.listeners.get(type)?.({target:this});}
}

const binding={writer:'ny',namespace:'a'.repeat(64)};
const metadata={version:1,writable:true,writer:'ny',binding};
const fixture=publication=>({shared_edit:metadata,publication,identity:'character-a',cards:[{id:'character-a',name:'角色 A',aliases:[],description:'',source:'',version:'1'}],assets:[{file:'sample.png',name:'素材'}],associations:[]});
const response=(status,body)=>({status,ok:status<300,text:async()=>JSON.stringify({...body,shared_edit:metadata})});

async function withEditor(run){
  const original={document:globalThis.document,window:globalThis.window,fetch:globalThis.fetch};
  const nodes=new Map(['panel','type','persona','asset','character','depicted','variant','source','reference','enabled','save','refresh','message','access','catalog','persona-fields','asset-fields','preview'].map(id=>[`notify-character-${id}`,new Element()]));
  const events=[];const calls=[];let next=()=>response(200,{success:true,data:fixture('current')});
  const doc={getElementById:id=>nodes.get(id),createElement:()=>new Element(),dispatchEvent:event=>events.push(event)};
  globalThis.document=doc;globalThis.window={confirm:()=>true};
  globalThis.fetch=async(path,init={})=>{
    const body=JSON.parse(init.body||'{}');
    if(body.operation==='character_asset')return response(200,{success:true,data:{content_type:'image/png',base64:'AA=='}});
    calls.push({path,method:init.method||'GET',body});return next();
  };
  const element=id=>nodes.get(`notify-character-${id}`);
  element('type').value='asset';
  const view={sharedEdit:metadata,personas:{cards:[]}};
  const editor=createCharacterEditor({doc,getView:()=>view,canWrite:()=>true,writeHint:()=>''});
  editor.wire();await element('refresh').dispatch('click');
  try{await run({doc,element,editor,view,events,calls,respond:callback=>{next=callback;},scope:()=>events.findLast(event=>event.detail.id==='characters')?.detail});}
  finally{globalThis.document=original.document;globalThis.fetch=original.fetch;if(original.window===undefined)delete globalThis.window;else globalThis.window=original.window;}
}

test('character draft scope updates without repaint and clears only after confirmed object discard',async()=>{
  await withEditor(async({doc,element,events,calls,scope})=>{
    const input=element('source');doc.activeElement=input;input.value='private source draft';input.dispatch('input');
    assert.equal(scope().state,'dirty');assert.equal(scope().target,'notify-character-panel');
    assert.equal(element('source'),input);assert.equal(doc.activeElement,input);
    assert.ok(!JSON.stringify(events).includes('private source draft'));
    element('panel').open=false;element('panel').dispatch('toggle');assert.equal(scope().state,'dirty');
    globalThis.window.confirm=()=>false;element('type').value='persona';element('type').dispatch('change');
    assert.equal(element('type').value,'asset');assert.equal(scope().state,'dirty');
    globalThis.window.confirm=()=>true;element('type').value='persona';await element('type').dispatch('change');
    assert.equal(scope().state,'clean');assert.equal(calls.length,1);
  });
});

test('committed and unknown character writes stay pending through navigation and failed reads',async()=>{
  for(const outcome of ['committed','unknown'])await withEditor(async({element,editor,calls,respond,scope})=>{
    element('depicted').value='character-a | left | actor';element('depicted').dispatch('input');
    respond(()=>{if(outcome==='unknown')throw new TypeError('network unavailable');return response(503,{success:false,data:{outcome:'committed'}});});
    await element('save').dispatch('click');
    assert.equal(scope().state,'pending');assert.equal(element('save').disabled,true);
    element('panel').open=false;element('panel').dispatch('toggle');editor.availabilityChanged();
    assert.equal(scope().state,'pending');await element('save').dispatch('click');assert.equal(calls.length,2);
    await element('refresh').dispatch('click');assert.equal(scope().state,'pending');
    respond(()=>response(200,{success:true,data:fixture('pending')}));
    await element('refresh').dispatch('click');assert.equal(scope().state,'pending');
    const saved=calls.find(call=>call.body.operation==='character_save').body.payload;
    const landed={...fixture('current'),associations:[{file:saved.file,association:{...saved},entry:{revision:1,value:{status:'user_confirmed'}}}]};
    respond(()=>response(200,{success:true,data:landed}));
    await element('refresh').dispatch('click');assert.equal(scope().state,'clean');
    assert.equal(calls.filter(call=>call.body.operation==='character_save').length,1);
  });
});

test('character conflict remains visible until explicit accepted reread',async()=>{
  await withEditor(async({element,calls,respond,scope})=>{
    element('variant').value='local variant';element('variant').dispatch('input');
    respond(()=>response(409,{success:false,message:'conflict'}));await element('save').dispatch('click');
    assert.equal(scope().state,'conflict');assert.equal(element('variant').value,'local variant');
    globalThis.window.confirm=()=>false;await element('refresh').dispatch('click');
    assert.equal(scope().state,'conflict');assert.equal(calls.length,2);
    globalThis.window.confirm=()=>true;respond(()=>response(200,{success:true,data:fixture('current')}));
    await element('refresh').dispatch('click');assert.equal(scope().state,'clean');
  });
});

test('character draft and its write retain the loaded writer after another editor changes namespace',async()=>{
  await withEditor(async({element,view,calls,respond,scope})=>{
    element('variant').value='retained original';element('variant').dispatch('input');
    view.sharedEdit={version:1,writable:true,writer:'jp',binding:{writer:'jp',namespace:'b'.repeat(64)}};
    respond(()=>response(409,{success:false,data:{code:'shared_binding_changed',outcome:'not_sent'},message:'writer changed'}));
    await element('save').dispatch('click');
    const sent=calls.find(call=>call.body.operation==='character_save');
    assert.deepEqual(sent.body.binding,binding);
    assert.equal(sent.body.payload.variant,'retained original');
    assert.equal(scope().state,'conflict');assert.equal(element('variant').value,'retained original');
  });
});

test('character pending verification needs matching namespace, revision and exact association',()=>{
  const body={type:'asset',file:'sample.png',expected_revision:0,enabled:true,depicted:[],variant:'blue',source:'source',reference:false};
  const data={...fixture('current'),associations:[{file:body.file,association:{...body},entry:{revision:1,value:{status:'user_confirmed'}}}]};
  assert.equal(characterSaveMatches(data,{body,binding}),true);
  assert.equal(characterSaveMatches({...data,shared_edit:{...metadata,binding:{writer:'ny',namespace:'b'.repeat(64)}}},{body,binding}),false);
  assert.equal(characterSaveMatches({...data,publication:'pending'},{body,binding}),false);
  assert.equal(characterSaveMatches({...data,associations:[{...data.associations[0],association:{...body,variant:'other'}}]},{body,binding}),false);
});
