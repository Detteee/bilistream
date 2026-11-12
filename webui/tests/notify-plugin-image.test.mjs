import test from 'node:test';
import assert from 'node:assert/strict';
import { binding, metadata, withManager } from './notify-plugin-fixture.mjs';

test('系统插件只有配置、启停和重置，保存设置不含共用AI字段',async()=>withManager(async env=>{
  await env.manager.openDetail('image-generation');
  assert.equal(env.find('detail-actions','下载并安装'),undefined);assert.equal(env.find('detail-actions','卸载…'),undefined);
  const editor=env.manager.imageEditor;
  env.element('image-provider').value='p1';await env.element('image-provider').dispatch('change');
  env.element('image-model').value='image-one';await env.element('image-model').dispatch('input');
  env.element('image-route-choice').value='["p1","text"]';await env.element('image-route-add').dispatch('click');
  await editor.save();
  assert.equal(env.writes().length,1);assert.equal(env.writes()[0].action,'plugin_write');
  assert.equal(env.writes()[0].payload.action,'image_settings');assert.equal(env.writes()[0].payload.settings.model_id,'image-one');
  assert.equal(Object.hasOwn(env.writes()[0].payload.settings,'reply_routes'),false);assert.equal(editor.state.dirty,false);
  assert.equal(env.fixture.snapshot().plugins.find(plugin=>plugin.id==='image-generation').enabled,false);
}));

test('图片额度保留原始输入，409与提供商更新不重绑草稿',async()=>withManager(async env=>{
  await env.manager.openDetail('image-generation');const editor=env.manager.imageEditor;
  env.element('image-provider').value='removed';await env.element('image-provider').dispatch('change');env.element('image-model').value='image-only';await env.element('image-model').dispatch('input');
  env.element('image-hourly').value='1.5';await env.element('image-hourly').dispatch('input');await editor.save();assert.equal(env.writes().length,0);assert.equal(editor.state.draft.per_group_hourly,'1.5');
  env.view.providers=[];await env.manager.openDetail('image-generation');assert.equal(editor.state.draft.provider_id,'removed');assert.equal(editor.state.draft.model_id,'image-only');
  env.element('image-hourly').value='7';await env.element('image-hourly').dispatch('input');
  env.onWrite(()=>{throw Object.assign(new Error('版本冲突'),{status:409,body:{data:{outcome:'not_sent'}}});});await editor.save();
  assert.equal(editor.state.dirty,true);assert.equal(editor.state.plugin.revision,1);assert.equal(editor.state.draft.per_group_hourly,'7');
  editor.show({...editor.state.plugin,revision:2},binding);assert.equal(editor.state.conflict,true);assert.equal(editor.state.draft.model_id,'image-only');
  await env.element('image-rebase').dispatch('click');assert.equal(editor.state.conflict,false);assert.equal(editor.state.plugin.revision,2);
}));

test('缺少图片设置回执保留原操作，旧writer回执不能自动推进草稿',async()=>withManager(async env=>{
  await env.manager.openDetail('image-generation');env.element('image-hourly').value='5';await env.element('image-hourly').dispatch('input');
  env.onWrite((action,payload,expected,next)=>{const result=next();delete result.data.receipt;return result;});await env.manager.imageEditor.save();
  assert.ok(env.manager.state.pending);assert.equal(env.manager.imageEditor.state.dirty,true);assert.equal(env.writes().length,1);
  await env.manager.imageEditor.save();assert.equal(env.writes().length,1);
  env.view.sharedEdit={...metadata,writer:'jp',binding:{writer:'jp',namespace:'b'.repeat(64)}};env.manager.availabilityChanged();
  assert.deepEqual(env.manager.imageEditor.state.binding,binding);assert.equal(env.manager.imageEditor.state.draft.per_group_hourly,'5');assert.equal(env.manager.imageEditor.state.conflict,true);
}));
