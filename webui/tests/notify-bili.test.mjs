import test from 'node:test';
import assert from 'node:assert/strict';
import { createBiliDraft, accountLine, lengthLine, sourceRows, assistantLine, deliveryLine } from '../src/js/notify-bili-state.js';

const policy = () => ({ enabled:false, talk:50, task_limit:null, judge_limit:60, episodic:true, members:true, knowledge_docs:{} });

test('new runtime status cannot overwrite a dirty Bili draft or its CAS baseline', () => {
  const state=createBiliDraft();
  state.receive({policy:policy(),policy_revision:8});
  state.edit({talk:91,enabled:true});
  state.receive({policy:{...policy(),talk:12},policy_revision:9});
  assert.deepEqual(state.payload(),{expected_revision:8,policy:{...policy(),talk:91,enabled:true}});
  assert.equal(state.dirty,true);
  state.replace({policy:{...policy(),talk:91,enabled:true},policy_revision:10});
  assert.equal(state.dirty,false);
  assert.equal(state.payload().expected_revision,10);
});

test('main fallback is shown independently from configured dedicated identity', () => {
  const line=accountLine({configured:true,identity:{uid:123,name:'bot'},health:'invalid',effective_sender:'main'});
  assert.equal(line.name,'bot · UID 123');
  assert.equal(line.state,'登录失效');
  assert.match(line.effective,/主账号.*聊天回复暂停/);
  assert.match(accountLine({health:'valid'}).state,/待绑定/);
});

test('unknown length stays unconfirmed and grants never expand to every QQ source', () => {
  assert.match(lengthLine({units:20,confirmed:false}),/长度未确认/);
  assert.equal(lengthLine({units:40,confirmed:true}),'每条最多 40 单位');
  const docs=[{id:'a',title:'VSPO'},{id:'b',title:'QQ private'}];
  assert.deepEqual(sourceRows(docs,{a:{reply:'search',caption:false}}).map(r=>r.reply),['search','off']);
});


test('restricted QQ sources stay disabled and readiness does not infer visibility', () => {
  const rows=sourceRows([{id:'public',scope:{all_assistant_groups:true}},{id:'private',scope:{local_ids:[1]}}],{private:{reply:'always'}});
  assert.equal(rows[0].eligible,true);
  assert.equal(rows[1].eligible,false);
  assert.match(deliveryLine({state:'api_accepted'}),/回显待确认/);
  assert.match(deliveryLine({state:'room_observed'}),/已观察/);
  assert.match(assistantLine({ready:true},{enabled:false}),/已关闭/);
  assert.match(assistantLine({wait_until:123},{enabled:true}),/恢复/);
});
