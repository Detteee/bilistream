import test from 'node:test';
import assert from 'node:assert/strict';
globalThis.document ??= { addEventListener() {} };
const { bindPersonaPresets } = await import('../src/js/notify-llm-preset-forms.js');

const binding={writer:'ny',namespace:'a'.repeat(64)};
const metadata={version:1,writable:true,writer:'ny',binding};
const envelope=(data,shared_edit=metadata)=>({success:true,shared_edit,data:{...data,shared_edit}});

function fixture({read,write}) {
  const nodes=new Map();
  class Element {
    constructor(){this.children=[];this.listeners={};this.hidden=false;}
    append(...children){this.children.push(...children);}
    replaceChildren(...children){this.children=children;}
    addEventListener(type,callback){this.listeners[type]=callback;}
    scrollIntoView(){}
  }
  const children=node=>node.children.flatMap(child=>[child,...children(child)]);
  const doc={createElement:()=>new Element(),getElementById:id=>nodes.get(id)||[...nodes.values()].flatMap(children).find(node=>node.id===id)};
  for(const id of ['','-health','-list','-preview','-preview-body','-preview-report','-install','-error','-refresh'])nodes.set(`notify-llm-persona-presets${id}`,new Element());
  const view={ready:true,sharedEdit:metadata,personas:{cards:[]}};
  const state={busy:false};
  const controller=bindPersonaPresets({doc,state,getView:()=>view,setBusy:value=>{state.busy=value;},reload:async()=>{},canWrite:()=>true,read,write});
  controller.wire();
  return {controller,state,view,doc};
}

test('preset preview cannot install under a different writer namespace',async()=>{
  const writes=[];
  const env=fixture({read:async operation=>envelope(operation==='persona_presets'?{presets:[{name:'sample'}],meta:{}}:{name:'sample',content:'P'.repeat(65536)}),write:async(...args)=>{writes.push(args);return envelope({});}});
  await env.controller.loadPresets();await env.controller.previewPreset('sample');
  env.view.sharedEdit={version:1,writable:true,writer:'jp',binding:{writer:'jp',namespace:'b'.repeat(64)}};
  await env.controller.installPreview();
  assert.equal(writes.length,0);assert.equal(env.state.personaPresets.preview.content.length,65536);
  assert.deepEqual(env.state.personaPresets.previewBinding,binding);
  assert.match(env.doc.getElementById('notify-llm-persona-presets-error').textContent,/保存节点或成员版本已变化/);
});

test('preset unknown result requires authoritative observation and explicit end waiting without another install',async()=>{
  const before=globalThis.window;globalThis.window={confirm:()=>true};
  let shared=metadata;const writes=[];const reads=[];
  const env=fixture({read:async(operation,payload,bound)=>{reads.push({operation,binding:bound});return envelope(operation==='persona_presets'?{presets:[{name:'sample'}],meta:{}}:operation==='settings'?{llm:{personas:{cards:[]}}}:{name:'sample',content:'draft'},shared);},
    write:async(...args)=>{writes.push(args);throw Object.assign(new Error('unknown'),{status:503,body:{data:{outcome:'unknown'}}});}});
  try{
    await env.controller.loadPresets();await env.controller.previewPreset('sample');await env.controller.installPreview();
    assert.ok(env.state.personaPresets.pending);await env.controller.installPreview();assert.equal(writes.length,1);
    shared={version:1,writable:true,writer:'jp',binding:{writer:'jp',namespace:'b'.repeat(64)}};env.view.sharedEdit=shared;
    await env.controller.loadPresets();
    assert.equal(reads.at(-1).binding,null);assert.deepEqual(env.state.personaPresets.pending.binding,binding);
    const end=env.doc.getElementById('notify-llm-persona-presets-end-wait');assert.equal(end.hidden,false);
    end.listeners.click();assert.equal(env.state.personaPresets.pending,null);assert.equal(writes.length,1);
    assert.equal(env.state.personaPresets.preview.content,'draft');assert.equal(env.state.personaPresets.previewBinding,null);
    await env.controller.installPreview();assert.equal(writes.length,1);
    assert.ok(env.state.personaPresets.unresolvedInstall);
  }finally{if(before===undefined)delete globalThis.window;else globalThis.window=before;}
});

test('ending an unknown preset install needs fresh preview and an explicit distinct-install decision',async()=>{
  const before=globalThis.window;let confirmed=true;globalThis.window={confirm:()=>confirmed};
  let writes=0;let previewReads=0;let currentReads=0;
  const env=fixture({read:async operation=>{
    if(operation==='persona_preview')previewReads++;
    if(operation==='settings')currentReads++;
    return envelope(operation==='persona_presets'?{presets:[{name:'sample'}],meta:{}}:operation==='settings'?{llm:{personas:{cards:[]}}}:{name:'sample',content:'draft'});
  },write:async()=>{writes++;throw Object.assign(new Error('unknown'),{status:503,body:{data:{outcome:'unknown'}}});}});
  try{
    await env.controller.loadPresets();await env.controller.previewPreset('sample');await env.controller.installPreview();await env.controller.loadPresets();
    env.doc.getElementById('notify-llm-persona-presets-end-wait').listeners.click();
    await env.controller.installPreview();assert.equal(writes,1);
    await env.controller.previewPreset('sample');assert.equal(previewReads,2);assert.ok(currentReads>=2);
    confirmed=false;await env.controller.installPreview();assert.equal(writes,1);
    confirmed=true;await env.controller.installPreview();assert.equal(writes,2);
    assert.ok(env.state.personaPresets.previousOutcome);
  }finally{if(before===undefined)delete globalThis.window;else globalThis.window=before;}
});

test('a bound read detecting writer movement offers current-authority recovery even before the parent refreshes',async()=>{
  const before=globalThis.window;globalThis.window={confirm:()=>true};
  const reads=[];let moved=false;let writes=0;
  const other={version:1,writable:true,writer:'jp',binding:{writer:'jp',namespace:'b'.repeat(64)}};
  const env=fixture({read:async(operation,payload,bound)=>{
    reads.push({operation,binding:bound});
    if(operation==='settings'&&moved&&bound)throw Object.assign(new Error('writer changed'),{status:409,body:{data:{code:'shared_binding_changed',outcome:'not_sent'}}});
    return envelope(operation==='persona_presets'?{presets:[{name:'sample'}],meta:{}}:operation==='settings'?{llm:{personas:{cards:[]}}}:{name:'sample',content:'draft'},moved?other:metadata);
  },write:async()=>{writes++;throw Object.assign(new Error('unknown'),{status:503,body:{data:{outcome:'unknown'}}});}});
  try{
    await env.controller.loadPresets();await env.controller.previewPreset('sample');await env.controller.installPreview();moved=true;
    await env.controller.loadPresets();assert.equal(env.state.personaPresets.pending.moved,true);
    await env.controller.loadPresets();assert.equal(reads.at(-1).binding,null);
    assert.deepEqual(env.state.personaPresets.pending.binding,binding);
    assert.deepEqual(env.state.personaPresets.pending.checkedBinding,other.binding);
    assert.equal(writes,1);assert.deepEqual(env.view.sharedEdit,metadata);
  }finally{if(before===undefined)delete globalThis.window;else globalThis.window=before;}
});
