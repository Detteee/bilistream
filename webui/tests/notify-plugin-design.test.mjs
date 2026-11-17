import test from 'node:test';
import assert from 'node:assert/strict';
import { deferred } from './helpers/controller-dom.mjs';
import { binding, metadata, settle, withManager } from './notify-plugin-fixture.mjs';

test('已保存作品直接加入外观参考会打开对应草稿并保留原编辑器状态',async()=>withManager(async env=>{
  const editor=env.manager.designEditor;
  await env.manager.open({purpose:'design',character_id:'gemini.cat'});await env.element('design-new').dispatch('click');
  env.element('design-name').value='保留中的外观';await env.element('design-name').dispatch('input');
  const designId=editor.state.draft.id;const browser=env.manager.artworks;
  await env.element('design-browse').dispatch('click');await settle();await settle();
  browser.state.select(browser.state.items[0],true);await browser.adopt();
  await env.element('saved-works').dispatch('click');await settle();
  await browser.openDetail(browser.state.items[0]);
  await env.find('artwork-detail','保存为角色参考').dispatch('click');
  await browser.openDetail(browser.state.items[0]);const work=env.fixture.snapshot().artworks[0];
  await env.find('artwork-detail','加入当前外观参考').dispatch('click');
  assert.equal(env.manager.state.screen,'design');assert.equal(env.manager.state.detailLoading,false);
  assert.equal(env.element('artwork-panel').hidden,true);assert.equal(env.element('design-panel').hidden,false);
  assert.equal(editor.state.draft.id,designId);assert.equal(editor.state.dirty,true);
  assert.equal(editor.state.draft.reference_bindings[0].source.artwork_id,work.id);
  assert.match(env.element('design-references').textContent,/已保存作品/);
  assert.equal(env.element('design-save').disabled,false);
  assert.deepEqual(env.writes().map(call=>call.payload.action),['selection_save','reference_bind'],'adding a saved artwork to a draft performs no additional write');
}));

test('外观草稿按角色保留，正文删空与默认版本分别保存',async()=>withManager(async env=>{
  const editor=env.manager.designEditor;await editor.open('gemini.cat',binding);
  await env.element('design-new').dispatch('click');env.element('design-name').value='星河';await env.element('design-name').dispatch('input');
  env.element('design-text').value='角色右眼粉红，角色左眼金色。\n三视图只用于形象。';await env.element('design-text').dispatch('input');
  const id=editor.state.draft.id;await editor.open('deepseek.whale',binding);await editor.open('gemini.cat',binding);
  assert.equal(editor.state.draft.id,id);assert.match(editor.state.draft.description,/右眼粉红/);assert.equal(editor.state.dirty,true);
  await editor.save();assert.equal(editor.state.draft.revision,1);
  await env.element('design-default').dispatch('click');assert.equal(editor.state.default.design_id,id);
  env.element('design-text').value='';await env.element('design-text').dispatch('input');await editor.save();
  assert.equal(env.fixture.snapshot().designs[0].description,'');
  await env.element('design-clear-default').dispatch('click');assert.equal(editor.state.default.design_id,null);
}));

test('迟到外观预览不能覆盖新正文，writer变更保留原草稿和修订',async()=>withManager(async env=>{
  const editor=env.manager.designEditor;await editor.open('gemini.cat',binding);await env.element('design-new').dispatch('click');
  env.element('design-name').value='自定义';await env.element('design-name').dispatch('input');
  const held=deferred();env.onRead((action,payload,expected,next)=>payload.action==='design_preview'?held.promise:next());
  const request=env.element('design-preview-button').dispatch('click');env.element('design-text').value='更新后的左右描述';await env.element('design-text').dispatch('input');
  held.resolve({data:{prompt:'旧预览'}});await request;assert.equal(env.element('design-preview').hidden,true);
  env.view.sharedEdit={...metadata,writer:'jp',binding:{writer:'jp',namespace:'b'.repeat(64)}};editor.availabilityChanged();
  assert.equal(editor.state.conflict,true);assert.equal(editor.state.draft.description,'更新后的左右描述');assert.deepEqual(editor.state.binding,binding);assert.equal(env.element('design-save').disabled,true);
}));

test('图库参考使用直接角色记录和原中立回执，不重发结果未知的关联保存',async()=>withManager(async env=>{
  const editor=env.manager.designEditor;await editor.open('gemini.cat',binding);await env.element('design-new').dispatch('click');
  let row=null,operation=null,kind='wrong_domain';const sha256='c'.repeat(64);
  env.onRead((action,payload,expected,next)=>{
    if(action==='characters')return {success:true,data:{initialized:true,publication:'current',operation_epoch:3,assets:[{file:'fixture.png',name:'示例参考',sha256}],associations:row?[row]:[],shared_edit:metadata},shared_edit:metadata};
    if(action==='character_operation')return {success:true,data:{receipt:{epoch:operation.epoch,operation_id:operation.id,operation_kind:kind,result:{kind:'entries'}}}};
    return next();
  });
  env.onWrite((action,payload,expected,next)=>{
    if(action!=='character_save')return next();operation={epoch:payload.operation_epoch,id:payload.operation_id};
    row={id:'character_reference_fixture',revision:payload.expected_revision+1,status:'user_confirmed',audience:{kind:'global'},file:payload.file,association:{...payload,sha256}};
    throw new TypeError('response lost');
  });
  await env.element('design-gallery-load').dispatch('click');env.element('design-gallery').value='fixture.png';env.element('design-reference-source').value='人工上传参考';
  await env.element('design-bind').dispatch('click');assert.ok(editor.state.referencePending);assert.equal(env.writes().length,1);assert.equal(env.writes()[0].payload.operation_epoch,3);
  await env.element('design-bind').dispatch('click');await env.element('design-recover-reference').dispatch('click');assert.ok(editor.state.referencePending);assert.equal(env.writes().length,1);
  kind='character_association';await env.element('design-recover-reference').dispatch('click');assert.equal(editor.state.referencePending,null);assert.equal(env.writes().length,1);
  const handle=editor.state.draft.reference_bindings[0].source.handle;assert.deepEqual(handle,{entry_id:row.id,revision:1,sha256,audience:{kind:'global'},characters:['gemini.cat']});
  assert.ok(env.calls.filter(call=>call.action==='character_operation').every(call=>call.payload.id===operation.id&&call.binding.namespace===binding.namespace));
}));
