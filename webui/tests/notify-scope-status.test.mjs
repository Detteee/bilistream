import test from 'node:test';
import assert from 'node:assert/strict';
import { notifyPendingScopes, publishNotifyScope } from '../src/js/notify-scope-status.js';

test('pending scopes count real transaction ids and keep committed state separate from dirty', () => {
  const values=['unloaded','clean','dirty','saving','conflict','pending','error'].map(state=>({id:state,state}));
  assert.deepEqual(notifyPendingScopes(values).map(value=>value.id),['dirty','saving','conflict','pending','error']);
});

test('scope publishing deduplicates metadata and never emits submitted fields or credentials', () => {
  const events=[];
  const doc={dispatchEvent:event=>events.push(event)};
  const value={id:'ai',label:'共用AI设置',target:'notify-llm-pins',state:'dirty',areas:['置顶'],secret:'must-not-escape',payload:{pins:['private draft']}};
  publishNotifyScope(value,doc);publishNotifyScope({...value},doc);
  assert.equal(events.length,1);
  assert.deepEqual(events[0].detail,{id:'ai',label:'共用AI设置',target:'notify-llm-pins',state:'dirty',detail:'',areas:['置顶']});
  publishNotifyScope({...value,state:'pending'},doc);
  assert.equal(events.at(-1).detail.state,'pending');
  publishNotifyScope({...value,state:'clean'},doc);
  assert.equal(events.length,3);
});
