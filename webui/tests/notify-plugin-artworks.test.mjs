import test from 'node:test';
import assert from 'node:assert/strict';
import { deferred } from './helpers/controller-dom.mjs';
import { binding, metadata, settle, withManager, openCatalogue } from './notify-plugin-fixture.mjs';

test('全部源目录与已选作品读操作匹配API，刷新不写插件',async()=>withManager(async env=>{
  const browser=await openCatalogue(env,{character_id:'deepseek.whale',types:['meme']});assert.equal(browser.state.total,78);assert.equal(browser.state.items.length,25);
  browser.state.select(browser.state.items[8],true);await browser.refresh(1);browser.state.select(browser.state.items[0],true);
  await browser.adopt();assert.equal(env.writes().length,2);assert.deepEqual(env.writes().map(row=>row.payload.work_id),['work-9','work-26']);
  await browser.refresh(0,true);assert.equal(env.writes().length,2);assert.equal(env.calls.at(-1).payload.action,'refresh');
  await env.element('artwork-saved').dispatch('click');await settle();assert.equal(browser.state.items.length,2);
  await browser.openDetail(browser.state.items[0]);assert.equal(env.calls.at(-1).payload.action,'artwork');
}));

test('跨页选择使用各自角色和writer图库修订，导入不改群规则',async()=>withManager(async env=>{
  const browser=await openCatalogue(env,{types:['meme']});browser.state.select(browser.state.items[0],true);browser.state.select(browser.state.items[1],true);
  await browser.importStickers();assert.equal(env.calls.at(-1).payload.action,'gallery_targets');
  env.element('artwork-target-pack').value='writer-pack';env.element('artwork-target-category').value='daily';
  await browser.importStickers();
  assert.equal(env.writes().length,2);assert.deepEqual(env.writes().map(row=>row.payload.expected_gallery_revision),[7,8]);
  assert.equal(env.writes().every(row=>row.payload.pack_id==='writer-pack'&&!Object.hasOwn(row.payload,'rules')),true);
  assert.equal(browser.state.selected.size,0);
}));

test('全局已保存作品沿每件来源导入，使用保存修订而不依赖当前插件详情',async()=>withManager(async env=>{
  const browser=await openCatalogue(env,{types:['meme']});
  browser.state.select(browser.state.items[0],true);await browser.adopt();
  await env.element('saved-works').dispatch('click');await settle();
  browser.state.select(browser.state.items[0],true);browser.availabilityChanged();
  assert.equal(env.element('artwork-import').disabled,false);
  await browser.importStickers();await browser.importStickers();
  const imported=env.writes().find(call=>call.payload.action==='sticker_import').payload;
  assert.equal(imported.plugin_id,'bluedafeiyu-characters');assert.equal(imported.source_id,'bluedafeiyu');
  assert.equal(imported.artwork_id,browser.state.items[0].id);assert.equal(imported.work_id,'work-1');
  assert.equal(imported.expected_revision,1);assert.equal(imported.catalogue_stamp,'catalogue-1');
  assert.equal(Object.hasOwn(imported,'rules'),false);
}));

test('已保存作品的来源停用或卸载显示具体导入原因，保留选择且零写入',async()=>withManager(async env=>{
  const browser=await openCatalogue(env);
  browser.state.select(browser.state.items[0],true);await browser.adopt();
  await env.element('saved-works').dispatch('click');await settle();browser.state.select(browser.state.items[0],true);
  const count=env.writes().length;
  env.manager.state.plugins.find(plugin=>plugin.id==='bluedafeiyu-characters').enabled=false;browser.availabilityChanged();
  assert.equal(env.element('artwork-import').disabled,true);assert.match(env.element('artwork-import-help').textContent,/先启用/);
  await browser.importStickers();assert.equal(env.writes().length,count);
  env.manager.state.plugins=env.manager.state.plugins.filter(plugin=>plugin.id!=='bluedafeiyu-characters');browser.availabilityChanged();
  assert.match(env.element('artwork-import-help').textContent,/已卸载/);assert.equal(browser.state.selected.size,1);
}));

test('保存节点空图库显示建包入口，重新读取后保留作品和输入并可实际导入',async()=>withManager(async env=>{
  env.fixture.control({gallery_packs:[]});
  env.view.stickerGallery={packs:[{id:'viewing-node-pack',name:'本机已有包'}]};
  const browser=await openCatalogue(env,{types:['meme']});
  browser.state.select(browser.state.items[0],true);
  await browser.importStickers();
  assert.match(env.element('artwork-target-status').textContent,/ny 还没有表情包/);
  assert.equal(env.element('artwork-target-pack').children[0].textContent,'尚无表情包');
  assert.equal(env.element('artwork-target-pack').disabled,true);
  assert.equal(env.element('artwork-target-category').disabled,true);
  assert.equal(env.element('artwork-import').disabled,true);
  assert.equal(env.element('artwork-target-management').href,'https://ny.example/');
  assert.equal(env.element('artwork-target-management').hidden,false);
  assert.equal(env.element('artwork-target-gallery').hidden,true);
  await browser.importStickers();assert.equal(env.writes().length,0);
  env.element('artwork-import-name').value='生气鲸鱼';env.element('artwork-import-tags').value='生气';
  env.fixture.control({gallery_packs:[{id:'deepseek',name:'大肥鱼',categories:{angry:{description:'生气'}}}],gallery_revision:9});
  await env.element('artwork-target-refresh').dispatch('click');
  assert.equal(env.element('artwork-target-pack').value,'deepseek');
  assert.equal(env.element('artwork-target-category').value,'angry');
  assert.equal(env.element('artwork-target-status').textContent,'');
  assert.equal(env.element('artwork-import').disabled,false);
  assert.equal(env.element('artwork-import-name').value,'生气鲸鱼');
  assert.equal(browser.state.selected.size,1);
  await browser.importStickers();
  assert.equal(env.writes().length,1);
  assert.equal(env.writes()[0].payload.pack_id,'deepseek');
  assert.equal(env.writes()[0].payload.category,'angry');
  assert.equal(env.writes()[0].payload.expected_gallery_revision,9);
  assert.equal(env.writes()[0].payload.name,'生气鲸鱼');
  assert.deepEqual(env.writes()[0].payload.tags,['生气']);
  assert.equal(browser.state.selected.size,0);
}));

test('目标换包更新分类，刷新保留有效选择和最新图库修订',async()=>withManager(async env=>{
  const packs=[{id:'first',name:'第一个包',categories:{general:{description:'日常'}}},{id:'second',name:'第二个包',categories:{angry:{description:'生气'},happy:{description:'开心'}}}];
  env.fixture.control({gallery_packs:packs});env.config.cluster.node_id='ny';
  const browser=await openCatalogue(env);browser.state.select(browser.state.items[0],true);
  await browser.importStickers();
  assert.equal(env.element('artwork-target-pack').value,'first');
  assert.equal(env.element('artwork-target-category').value,'general');
  assert.equal(env.element('artwork-target-gallery').hidden,false);assert.equal(env.element('artwork-target-management').hidden,true);
  env.element('artwork-target-pack').value='second';await env.element('artwork-target-pack').dispatch('change');
  assert.equal(env.element('artwork-target-category').value,'angry');
  env.element('artwork-target-category').value='happy';
  env.fixture.control({gallery_packs:packs,gallery_revision:12});await env.element('artwork-target-refresh').dispatch('click');
  assert.equal(env.element('artwork-target-pack').value,'second');assert.equal(env.element('artwork-target-category').value,'happy');
  await browser.importStickers();assert.equal(env.writes()[0].payload.expected_gallery_revision,12);
  assert.equal(env.writes()[0].payload.category,'happy');
}));

test('目标读取失败或writer改变后不使用旧目标提交，迟到响应不覆盖当前页面',async()=>withManager(async env=>{
  const browser=await openCatalogue(env);browser.state.select(browser.state.items[0],true);
  await browser.importStickers();
  env.onRead((action,payload,expected,next)=>{if(payload.action==='gallery_targets')throw new Error('目标暂不可读');return next();});
  await env.element('artwork-target-refresh').dispatch('click');
  assert.match(env.element('artwork-message').textContent,/目标暂不可读/);
  assert.equal(env.element('artwork-target-pack').disabled,true);
  await browser.importStickers();assert.equal(env.writes().length,0);assert.equal(browser.state.selected.size,1);
  const held=deferred();env.onRead((action,payload,expected,next)=>payload.action==='gallery_targets'?held.promise:next());
  const reading=env.element('artwork-target-refresh').dispatch('click');
  env.view.sharedEdit={...metadata,writer:'ca',binding:{writer:'ca',namespace:'b'.repeat(64)}};
  held.resolve({data:{packs:[{id:'late',name:'迟到目标',categories:{general:{description:'日常'}}}],revision:100,saving_node:'ny',shared_edit:metadata}});await reading;
  assert.equal(env.element('artwork-target-pack').disabled,true);assert.equal(env.writes().length,0);
  assert.equal(env.element('artwork-target-pack').children.some(option=>option.value==='late'),false);
}));

test('未知作品采用读回后移除确切选择，保留其他跨页选择',async()=>withManager(async env=>{
  const browser=await openCatalogue(env,{types:['meme']});browser.state.select(browser.state.items[0],true);browser.state.select(browser.state.items[1],true);
  env.onWrite((action,payload,expected,next)=>{next();throw Object.assign(new Error('已发送响应丢失'),{status:503,body:{data:{outcome:'unknown'}}});});
  await browser.adopt();assert.equal(browser.state.selected.size,2);assert.equal(env.writes().length,1);
  await env.manager.recover();assert.equal(browser.state.selected.size,1);assert.equal([...browser.state.selected.values()][0].work.id,'work-2');assert.equal(env.writes().length,1);
  env.fixture.control({installed:false});await env.manager.refresh({keepDetail:false});await env.element('saved-works').dispatch('click');await settle();
  assert.equal(browser.state.mode,'selected');assert.equal(browser.state.items.length,1);assert.equal(env.element('artwork-all').disabled,true);assert.equal(env.element('artwork-import').disabled,true);
}));

test('原图字节存在但尚未发布不冒充导入完成，显式恢复沿用原操作',async()=>withManager(async env=>{
  const browser=await openCatalogue(env,{types:['meme']});browser.state.select(browser.state.items[0],true);await browser.importStickers();env.element('artwork-target-pack').value='writer-pack';env.element('artwork-target-category').value='daily';
  let saved;
  env.onWrite((action,payload,expected,next)=>{
    if(payload.action==='import_recover')return {data:{...saved,shared_edit:metadata},shared_edit:metadata};
    const result=next();saved=structuredClone(result.data);result.data.local_import.phase='pending';return result;
  });
  await browser.importStickers();assert.equal(browser.state.selected.size,1);assert.ok(env.manager.state.pending?.repair);assert.equal(env.element('repair-import').hidden,false);
  const original=env.writes()[0].payload.operation;await env.element('repair-import').dispatch('click');
  assert.equal(env.writes().length,2);assert.equal(env.writes()[1].payload.action,'import_recover');assert.deepEqual(env.writes()[1].payload.operation,original);assert.equal(browser.state.selected.size,0);assert.equal(env.manager.state.pending,null);
}));

test('只有图片暂存而未提交作品记录时只能显式取消，不恢复或重放原导入',async()=>withManager(async env=>{
  const browser=await openCatalogue(env,{types:['meme']});browser.state.select(browser.state.items[0],true);await browser.importStickers();env.element('artwork-target-pack').value='writer-pack';env.element('artwork-target-category').value='daily';
  env.onWrite((action,payload)=>{
    if(payload.action==='import_cancel')return {data:{outcome:'cancelled',operation:payload.operation,gallery_revision:9,shared_edit:metadata},shared_edit:metadata};
    throw Object.assign(new Error('共享资料修订冲突'),{status:409,body:{data:{outcome:'not_committed',local_import:{phase:'staged_uncommitted'}}}});
  });
  await browser.importStickers();const original=env.writes()[0].payload.operation;
  env.onRead((action,payload,expected,next)=>payload.action==='operation'?{data:{receipt:null,local_import:{item:{id:'staged-one'},available:true,phase:'staged_uncommitted'},outcome:'not_committed',gallery_revision:8,shared_edit:metadata},shared_edit:metadata}:next());
  await env.manager.recover();
  assert.ok(env.manager.state.pending);assert.equal(env.element('repair-import').hidden,true);assert.equal(env.element('cancel-import').hidden,false);assert.match(env.element('message').textContent,/作品资料尚未保存/);
  assert.equal(env.writes().length,1);assert.equal(browser.state.selected.size,1);
  await env.element('repair-import').dispatch('click');assert.equal(env.writes().length,1);
  await env.element('cancel-import').dispatch('click');
  assert.deepEqual(env.writes()[1].payload,{action:'import_cancel',operation:original,expected_revision:8,plugin_id:'bluedafeiyu-characters'});
  assert.equal(env.manager.state.pending,null);assert.equal(browser.state.selected.size,1);assert.match(env.element('message').textContent,/已取消.*作品资料未保存/);
  await browser.importStickers();assert.equal(env.calls.at(-1).payload.action,'gallery_targets');assert.equal(env.writes().length,2);
}));

test('暂存取消响应丢失仍保留原操作，过期回执不能确认取消或重试导入',async()=>withManager(async env=>{
  await env.manager.openDetail('bluedafeiyu-characters');
  const operation={epoch:1,id:'original-import'};env.manager.state.pending={body:{action:'sticker_import',operation,plugin_id:'bluedafeiyu-characters'},binding,checked:true,staged:{gallery_revision:8}};env.manager.availabilityChanged();
  env.onWrite(()=>{throw Object.assign(new Error('取消响应丢失'),{status:503,body:{data:{outcome:'unknown'}}});});
  await env.element('cancel-import').dispatch('click');assert.deepEqual(env.manager.state.pending.body.operation,operation);assert.equal(env.element('cancel-import').hidden,true);assert.equal(env.writes().length,1);
  env.onRead(()=>{throw Object.assign(new Error('原操作回执过期'),{status:410,body:{data:{outcome:'unknown'}}});});await env.manager.recover();
  assert.ok(env.manager.state.pending);assert.equal(env.element('repair-import').hidden,true);assert.equal(env.element('cancel-import').hidden,true);assert.equal(env.writes().length,1);assert.doesNotMatch(env.element('message').textContent,/已取消|已确认/);
  env.onRead((action,payload,expected,next)=>payload.action==='operation'?{data:{receipt:null,local_import:{item:null,available:false,phase:'absent'},outcome:'not_committed',gallery_revision:9,shared_edit:metadata},shared_edit:metadata}:next());await env.manager.recover();
  assert.equal(env.manager.state.pending,null);assert.equal(env.writes().length,1);assert.match(env.element('message').textContent,/原暂存素材已不存在，未发现共享提交/);assert.equal(env.manager.state.abandoned.length,1);
}));
