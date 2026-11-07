import test from 'node:test';
import assert from 'node:assert/strict';

if(!globalThis.document)globalThis.document={addEventListener(){}};
const {createCharacterEditor}=await import('../src/js/notify-llm-characters.js');

class Element {
  constructor(){this.value='';this.checked=false;this.children=[];this.listeners=new Map();}
  replaceChildren(...children){this.children=children;}
  addEventListener(type,listener){this.listeners.set(type,listener);}
  dispatch(type){return this.listeners.get(type)?.({target:this});}
}

const fixture=publication=>({publication,identity:'character-a',cards:[{id:'character-a',name:'角色 A',aliases:[],description:'',source:'',version:'1'}],assets:[{file:'sample.png',name:'素材'}],associations:[]});
const response=(status,body)=>({status,ok:status<300,text:async()=>JSON.stringify(body)});

async function withEditor(run){
  const original={document:globalThis.document,window:globalThis.window,fetch:globalThis.fetch};
  const nodes=new Map(['panel','type','persona','asset','character','depicted','variant','source','reference','enabled','save','refresh','message','access','catalog','persona-fields','asset-fields','preview'].map(id=>[`notify-character-${id}`,new Element()]));
  const events=[];const calls=[];let next=()=>response(200,{success:true,data:fixture('ready')});
  const doc={getElementById:id=>nodes.get(id),createElement:()=>new Element(),dispatchEvent:event=>events.push(event)};
  globalThis.document=doc;globalThis.window={confirm:()=>true};
  globalThis.fetch=async(path,init={})=>{calls.push({path,method:init.method||'GET',body:JSON.parse(init.body||'{}')});return next();};
  const element=id=>nodes.get(`notify-character-${id}`);
  element('type').value='asset';
  const editor=createCharacterEditor({doc,getView:()=>({personas:{cards:[]}}),canWrite:()=>true,writeHint:()=>''});
  editor.wire();await element('refresh').dispatch('click');
  try{await run({doc,element,editor,events,calls,respond:callback=>{next=callback;},scope:()=>events.findLast(event=>event.detail.id==='characters')?.detail});}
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
    globalThis.window.confirm=()=>true;element('type').value='persona';element('type').dispatch('change');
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
    respond(()=>response(200,{success:true,data:fixture('ready')}));
    await element('refresh').dispatch('click');assert.equal(scope().state,'clean');
    assert.equal(calls.filter(call=>call.method==='PUT').length,1);
  });
});

test('character conflict remains visible until explicit accepted reread',async()=>{
  await withEditor(async({element,calls,respond,scope})=>{
    element('variant').value='local variant';element('variant').dispatch('input');
    respond(()=>response(409,{success:false,message:'conflict'}));await element('save').dispatch('click');
    assert.equal(scope().state,'conflict');assert.equal(element('variant').value,'local variant');
    globalThis.window.confirm=()=>false;await element('refresh').dispatch('click');
    assert.equal(scope().state,'conflict');assert.equal(calls.length,2);
    globalThis.window.confirm=()=>true;respond(()=>response(200,{success:true,data:fixture('ready')}));
    await element('refresh').dispatch('click');assert.equal(scope().state,'clean');
  });
});
