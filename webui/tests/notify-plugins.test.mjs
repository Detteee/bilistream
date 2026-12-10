import test from 'node:test';
import assert from 'node:assert/strict';
import { deferred } from './helpers/controller-dom.mjs';
import { metadata, descendants, settle, withManager } from './notify-plugin-fixture.mjs';

test('只解码当前插件协议，来源候选与已采用成员分别保留',async()=>withManager(async env=>{
  const before=structuredClone(env.manager.state.plugins);
  await env.manager.openDetail('bluedafeiyu-characters');
  assert.equal(env.element('source-info').hidden,false);
  assert.equal(env.manager.state.detail.plugin.profiles.length,24);
  assert.equal(env.manager.state.detail.plugin.members.length,2);
  assert.equal(Object.hasOwn(env.manager.state.detail.plugin,'characters'),false);
  for(const plugins of [
    [{plugin_id:'image-generation',distribution:'bundled',plugin_type:'image',installed:true}],
    [{...env.fixture.snapshot().plugins[0],characters:[{id:'legacy-member'}]}],
    [{...env.fixture.snapshot().plugins[0],origin:'bundled'}],
  ]){
    env.onRead((action,payload,expected,next)=>payload.action==='overview'?{data:{plugins,revision:99,initialized:true,operation_epoch:1,shared_edit:metadata}}:next());
    await env.manager.refresh({keepDetail:false});
    assert.deepEqual(env.manager.state.plugins,before);
    assert.equal(env.manager.state.revision,3);
    assert.match(env.element('message').textContent,/响应不完整/);
  }
  assert.equal(env.writes().length,0);
}));

test('插件任务入口分别呈现列表、详情和添加，返回保留搜索与独立草稿',async()=>withManager(async env=>{
  assert.equal(env.element('browse').hidden,false);assert.equal(env.element('add').hidden,true);
  env.element('query').value='图片';await env.element('query').dispatch('input');
  await env.manager.openDetail('image-generation');
  assert.equal(env.element('browse').hidden,true);assert.equal(env.element('detail').hidden,false);
  env.element('image-hourly').value='9';await env.element('image-hourly').dispatch('input');
  await env.element('detail-back').dispatch('click');
  assert.equal(env.element('browse').hidden,false);assert.equal(env.element('detail').hidden,true);
  assert.equal(env.element('query').value,'图片');assert.equal(env.doc.activeElement.dataset.pluginDetail,'image-generation');
  await env.element('tab-market').dispatch('click');await settle();
  assert.equal(env.element('add').hidden,false);assert.equal(env.element('list').children.length,0);
  await env.element('tab-installed').dispatch('click');await env.manager.openDetail('image-generation');
  assert.equal(env.element('image-hourly').value,'9');assert.equal(env.manager.imageEditor.state.dirty,true);
  assert.equal(env.writes().length,0);
}));

test('角色、作品和外观按任务切换，草稿与所选作品不随显示状态重建',async()=>withManager(async env=>{
  await env.manager.openDetail('bluedafeiyu-characters');
  assert.equal(env.element('characters').hidden,false);assert.equal(env.element('content-nav').hidden,false);
  await env.element('content-artworks').dispatch('click');await settle();
  assert.equal(env.element('characters').hidden,true);assert.equal(env.element('artwork-panel').hidden,false);
  env.manager.artworks.state.select(env.manager.artworks.state.items[0],true);
  await env.element('content-characters').dispatch('click');
  assert.equal(env.element('artwork-panel').hidden,true);assert.equal(env.element('characters').hidden,false);
  await env.find('character-list','编辑外观').dispatch('click');
  assert.equal(env.element('design-panel').hidden,false);assert.equal(env.element('characters').hidden,true);
  await env.element('design-new').dispatch('click');env.element('design-name').value='保留外观';await env.element('design-name').dispatch('input');
  await env.element('content-artworks').dispatch('click');await settle();
  assert.equal(env.element('design-panel').hidden,true);assert.equal(env.manager.artworks.state.selected.size,1);
  await env.element('content-design').dispatch('click');
  assert.equal(env.element('artwork-panel').hidden,true);assert.equal(env.element('design-panel').hidden,false);
  assert.equal(env.element('design-name').value,'保留外观');assert.equal(env.writes().length,0);
}));

test('梗图入口不指定个人角色且不修改已保存资料',async()=>withManager(async env=>{
  await env.manager.openDetail('bluedafeiyu-characters');
  await env.element('browse-memes').dispatch('click');await settle();
  assert.equal(env.element('artwork-character').value,'');
  assert.equal(env.element('artwork-type').value,'meme');
  assert.equal(env.writes().length,0);
}));

test('卡片直接启停沿原CAS提交，未知结果禁用所有同类写入口',async()=>withManager(async env=>{
  const card=env.element('list').children.find(card=>card.dataset.pluginId==='bluedafeiyu-characters');
  const toggle=descendants(card).find(node=>node.tagName==='BUTTON'&&node.textContent==='停用插件');
  env.onWrite((action,payload,expected,next)=>{next();throw Object.assign(new Error('响应丢失'),{status:503});});
  await toggle.dispatch('click');
  assert.equal(env.writes().length,1);assert.equal(env.writes()[0].payload.expected_revision,1);
  assert.equal(toggle.disabled,true);assert.equal(env.element('sync-state').textContent,'原操作待核对');
  await env.manager.recover();assert.equal(env.writes().length,1);
  assert.equal(env.manager.state.plugins.find(plugin=>plugin.id==='bluedafeiyu-characters').enabled,false);
}));

test('同步区来自真实成员状态，读失败和writer变更保留原内容并禁写',async()=>withManager(async env=>{
  assert.match(env.element('access').textContent,/ny 保存/);
  assert.equal(env.element('sync-members').children.length,3);
  assert.equal(env.element('sync-state').textContent,'各节点已就绪');
  env.fixture.control({members:[{node:'ny',ready:true},{node:'jp',ready:false}]});await env.manager.refresh();
  assert.equal(env.element('sync-state').textContent,'节点就绪待核对');
  assert.match(env.element('sync-members').textContent,/jp待同步/);
  await env.manager.openDetail('image-generation');env.element('image-hourly').value='7';await env.element('image-hourly').dispatch('input');
  env.onRead((action,payload,expected,next)=>{if(payload.action==='overview')throw new Error('读取失败');return next();});
  await env.manager.refresh();
  assert.equal(env.manager.state.stale,true);assert.equal(env.element('image-save').disabled,true);
  assert.equal(env.element('image-hourly').value,'7');assert.match(env.element('access').textContent,/上次内容/);
  await env.manager.imageEditor.save();assert.equal(env.writes().length,0);
  env.onRead(null);await env.manager.refresh();assert.equal(env.element('image-save').disabled,false);
  env.view.sharedEdit={...metadata,writer:'ca',binding:{writer:'ca',namespace:'b'.repeat(64)}};env.manager.availabilityChanged();
  assert.match(env.element('access').textContent,/保存节点已变化/);assert.equal(env.element('image-save').disabled,true);
  assert.equal(env.manager.imageEditor.state.draft.per_group_hourly,'7');
}));

test('已保存作品空态说明用途并返回来源，晚到详情不覆盖新任务',async()=>withManager(async env=>{
  await env.element('saved-works').dispatch('click');await settle();
  assert.equal(env.manager.state.screen,'saved');assert.equal(env.element('browse').hidden,true);
  assert.match(env.element('artwork-empty').textContent,/先浏览来源/);
  assert.match(env.element('artwork-guide').textContent,/导入表情图库/);
  assert.equal(env.element('artwork-browse-source').hidden,false);
  assert.equal(env.element('artwork-scope').hidden,true);assert.equal(env.element('artwork-adopt').hidden,true);
  await env.element('artwork-browse-source').dispatch('click');await settle();
  assert.equal(env.manager.artworks.state.mode,'catalogue');assert.equal(env.manager.artworks.state.items.length,25);
  const held=deferred();env.onRead((action,payload,expected,next)=>payload.action==='detail'?held.promise:next());
  const opening=env.manager.openDetail('image-generation');await env.element('saved-works').dispatch('click');await settle();
  held.resolve({data:{plugin:env.fixture.snapshot().plugins[0],characters:[],shared_edit:metadata}});await opening;
  assert.equal(env.manager.state.screen,'saved');assert.equal(env.element('detail-title').textContent,'已保存作品');
  assert.equal(env.element('image-config').hidden,true);
}));

test('切换详情立即清除旧插件操作，读取完成前不能沿旧列表写入',async()=>withManager(async env=>{
  await env.manager.openDetail('bluedafeiyu-characters');
  const held=deferred();env.onRead((action,payload,expected,next)=>payload.action==='detail'?held.promise:next());
  const opening=env.manager.openDetail('image-generation');
  assert.equal(env.manager.state.detail,null);assert.equal(env.manager.state.detailLoading,true);
  assert.equal(env.element('source-info').hidden,true);
  assert.equal(env.element('characters').hidden,true);assert.equal(env.element('character-list').children.length,0);
  assert.equal(env.element('detail-actions').children.length,0);
  assert.equal(env.element('detail-title').textContent,'正在读取插件…');
  await env.element('browse-memes').dispatch('click');assert.equal(env.writes().length,0);
  held.resolve({data:{plugin:env.fixture.snapshot().plugins[0],characters:[],shared_edit:metadata}});await opening;
  assert.equal(env.manager.state.detailLoading,false);assert.equal(env.element('image-config').hidden,false);
}));

test('插件停用提交真实影响摘要，未知结果只核对原操作不重复提交',async()=>withManager(async env=>{
  await env.manager.openDetail('bluedafeiyu-characters');
  env.onWrite((action,payload,expected,next)=>{next();throw Object.assign(new Error('响应丢失'),{status:503,body:{data:{outcome:'unknown'}}});});
  await env.find('detail-actions','停用插件').dispatch('click');
  assert.equal(env.writes().length,1);assert.ok(env.writes()[0].payload.impact_hash);
  const original=env.manager.state.pending.body.operation;
  await env.find('detail-actions','停用插件').dispatch('click');assert.equal(env.writes().length,1);
  await env.manager.recover();
  assert.equal(env.manager.state.pending,null);assert.equal(env.writes().length,1);
  assert.deepEqual(env.calls.find(call=>call.payload.action==='operation').payload.operation,original);
  assert.equal(env.manager.state.detail.plugin.enabled,false);
}));

test('卸载明确保留/删除及逐项处理，不把系统代码卸载',async()=>withManager(async env=>{
  await env.manager.openDetail('bluedafeiyu-characters');await env.find('detail-actions','卸载…').dispatch('click');
  assert.equal(env.element('confirmation').hidden,false);
  env.element('confirmation').querySelector('[data-disposition-mode]').value='delete';
  env.element('confirmation').querySelector('[data-disposition-id]').value='keep';
  await env.find('confirmation','确认卸载').dispatch('click');
  assert.equal(env.element('confirmation').hidden,true);
  const body=env.writes()[0].payload;assert.equal(body.mode,'delete');assert.equal(Object.values(body.dispositions)[0],'keep');assert.match(Object.keys(body.dispositions)[0],/^character:/);
  assert.equal(env.manager.state.plugins.some(plugin=>plugin.id==='bluedafeiyu-characters'),false);
}));

test('插件目录直接可用，市场未配置和只读权限保持真实状态',async()=>withManager(async env=>{
  assert.equal(env.manager.state.loaded,true);
  assert.equal(env.element('initialize'),null);
  assert.equal(env.writes().length,0);
  assert.ok(env.calls.every(call=>!['initialize_preview','activate','initialize'].includes(call.payload.action)));
  await env.element('tab-market').dispatch('click');await settle();assert.match(env.element('market-health').textContent,/尚未配置外部市场/);
  env.readonly();await env.manager.openDetail('image-generation');assert.equal(env.element('image-save').disabled,true);assert.equal(env.find('detail-actions','启用插件').disabled,true);
}));

test('未物化的插件目录被拒绝，保留上次内容且禁止写入',async()=>withManager(async env=>{
  const plugins=structuredClone(env.manager.state.plugins);
  env.onRead((action,payload,expected,next)=>payload.action==='overview'?{data:{plugins:[],revision:99,initialized:false,operation_epoch:1,shared_edit:metadata}}:next());
  await env.manager.refresh();
  assert.equal(env.manager.state.stale,true);
  assert.deepEqual(env.manager.state.plugins,plugins);
  assert.equal(env.manager.state.revision,3);
  assert.match(env.element('message').textContent,/响应不完整/);
  assert.equal(env.element('install-submit').disabled,true);
  assert.equal(env.writes().length,0);
}));

test('外部市场的版本更新保留真实安装状态并提交原索引摘要',async()=>withManager(async env=>{
  env.onRead((action,payload,expected,next)=>payload.action==='market'?{data:{shared_edit:metadata,market:[{id:'bluedafeiyu-characters',name:'资料库',kind:'characters',origin:'external',installed:false,version:'1.1.0',download_url:'https://example.org/characters.zip',sha256:'b'.repeat(64)}],source_health:{configured:true,ok:true}}}:next());
  await env.element('tab-market').dispatch('click');await settle();await env.manager.openDetail('bluedafeiyu-characters');
  assert.equal(env.manager.state.detail.plugin.installed,true);assert.equal(env.manager.state.detail.plugin.version,'1.0.0');assert.equal(env.manager.state.detail.plugin.available_version,'1.1.0');
  await env.find('detail-actions','审阅来源版本 1.1.0').dispatch('click');await settle();
  assert.equal(env.writes()[0].payload.expected_sha256,'b'.repeat(64));assert.equal(env.writes()[0].payload.url,'https://example.org/characters.zip');
}));
