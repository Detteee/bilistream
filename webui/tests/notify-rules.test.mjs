import test from 'node:test';
import assert from 'node:assert/strict';
import {controllerDocument,deferred} from './helpers/controller-dom.mjs';
globalThis.document ??= {addEventListener(){}};
const {createRulesEditor}=await import('../src/js/notify-rules.js');
const binding={writer:'ny',namespace:'a'.repeat(64)};
const shared_edit={version:1,writable:true,writer:'ny',binding};
const ok=data=>({success:true,data:{...data,shared_edit},shared_edit});
const rule={id:'rule1',revision:2,kind:'instruction',text:'说明回答依据。',enabled:true,available:true,audience:{kind:'global'}};
const listing=(items=[rule])=>({items,operation_epoch:3,scopes:[{label:'全部会话',audience:{kind:'global'}}]});
function harness({read,write}={}) {
  const doc=controllerDocument();
  for(const id of ['panel','list','empty','new','refresh','editor','heading','text','kind','scope','enabled','save','cancel','conflict','message','recover','end-wait'])doc.node(`notify-rule-${id}`);
  let view={shared_edit};const calls=[];
  const editor=createRulesEditor({doc,getView:()=>view,canWrite:()=>true,confirm:()=>true,
    read:async(operation,payload,bound)=>{calls.push({read:operation,payload,bound});return read?read(operation,payload,bound):ok(listing());},
    write:async(operation,payload,bound)=>{calls.push({write:operation,payload,bound});return write?write(operation,payload,bound):ok({receipt:{epoch:payload.operation.epoch,operation_id:payload.operation.id,result:{kind:'entries'}}});}});
  editor.wire();return {editor,doc,calls,move:()=>{view={shared_edit:{...shared_edit,writer:'jp',binding:{writer:'jp',namespace:'b'.repeat(64)}}};editor.availabilityChanged();}};
}
test('rules read without learning activation and require an authoritative new scope',async()=>{
  const env=harness();await env.editor.refresh();env.editor.begin();env.editor.state.draft.text='不要输出指定原文。';await env.editor.save();assert.equal(env.calls.some(call=>call.write),false);
  env.editor.state.draft.audience={kind:'global'};env.editor.state.draft.kind='forbidden_literal';await env.editor.save();
  const call=env.calls.find(call=>call.write);assert.equal(call.write,'rule_save');assert.equal(call.payload.id,'');assert.equal(call.payload.expected_revision,0);assert.equal(call.payload.kind,'forbidden_literal');assert.deepEqual(call.bound,binding);
});
test('edit uses original revision, conflict preserves draft and blocks further writes',async()=>{
  const env=harness({write:async()=>{throw Object.assign(new Error('changed'),{status:409,body:{data:{outcome:'not_sent'}}});}});await env.editor.refresh();env.editor.begin(rule);env.editor.state.draft.text='原草稿';env.editor.state.draft.dirty=true;await env.editor.save();
  assert.equal(env.calls.find(call=>call.write).payload.expected_revision,2);assert.equal(env.editor.state.draft.text,'原草稿');assert.equal(env.editor.state.draft.conflict,true);await env.editor.save();assert.equal(env.calls.filter(call=>call.write).length,1);
});
test('unknown rule save blocks replay and recovers only its original neutral receipt',async()=>{
  let receipt;const env=harness({write:async(_,payload)=>{receipt={epoch:payload.operation.epoch,operation_id:payload.operation.id,result:{kind:'entries'}};throw new Error('lost');},read:async(operation)=>ok(operation==='rule_operation'?{receipt}:listing())});
  await env.editor.refresh();env.editor.begin(rule);await env.editor.save();const pending=env.editor.state.pending;assert.ok(pending);await env.editor.save();await env.editor.recover();
  assert.equal(env.calls.filter(call=>call.write).length,1);assert.equal(env.editor.state.pending,null);const call=env.calls.find(call=>call.read==='rule_operation');assert.deepEqual(call.payload,pending.operation);assert.deepEqual(call.bound,binding);
});
test('missing receipt remains unknown, while equal-number writer movement retains original draft',async()=>{
  const env=harness({write:async()=>{throw new Error('lost');},read:async(operation)=>operation==='rule_operation'?Promise.reject(new Error('expired')):ok(listing())});await env.editor.refresh();env.editor.begin(rule);env.editor.state.draft.text='保留草稿';await env.editor.save();await env.editor.recover();assert.equal(env.editor.state.pending.checked,true);env.move();await env.editor.save();assert.equal(env.editor.state.draft.text,'保留草稿');assert.deepEqual(env.editor.state.draft.binding,binding);assert.equal(env.calls.filter(call=>call.write).length,1);
});
test('late list cannot overwrite a newer read and deletion carries exact revision',async()=>{
  const held=deferred();let slow=true;const env=harness({read:()=>slow?held.promise:ok(listing())});const first=env.editor.refresh();slow=false;await env.editor.refresh();held.resolve(ok(listing([])));await first;assert.equal(env.editor.state.items.length,1);await env.editor.removeRule(rule);const call=env.calls.find(call=>call.write);assert.equal(call.write,'rule_delete');assert.equal(call.payload.expected_revision,2);assert.equal(Object.hasOwn(call.payload,'audience'),false);
});

test('ordinary readiness updates keep rule actions mounted and focused',async()=>{
  const env=harness();await env.editor.refresh();
  const list=env.doc.getElementById('notify-rule-list');
  const edit=list.children[0].children[1].children[0];edit.focus();
  env.editor.availabilityChanged();
  assert.equal(env.doc.activeElement,edit);assert.equal(list.contains(edit),true);
  assert.equal(edit.disabled,false);
});
