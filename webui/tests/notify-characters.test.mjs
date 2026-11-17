import test from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { controllerDocument, deferred } from './helpers/controller-dom.mjs';
import { createCharacterAssociationFixture } from '../mock/character-association-fixtures.mjs';
import { createCharacterFixture } from '../mock/character-fixtures.mjs';

globalThis.document ??= {addEventListener(){}};
const {createCharacterEditor,characterSaveMatches} = await import('../src/js/notify-llm-characters.js');
const {validateCharacterProfile,characterUrl} = await import('../src/js/notify-character-profile.js');
const { CHARACTER_REFERENCE_MAX_BYTES, characterReferenceFileProblem } = await import('../src/js/notify-character-upload.js');
const binding = {writer:'ny',namespace:'a'.repeat(64)};
const metadata = {version:1,writable:true,writer:'ny',binding};
const changedMetadata = {version:1,writable:true,writer:'jp',binding:{writer:'jp',namespace:'b'.repeat(64)}};
const descendants = node => node.children.flatMap(child => [child,...descendants(child)]);

function characterDocument() {
  const doc = controllerDocument(); const create = doc.createElement;
  const matches = (node,selector) => {
    if (selector === 'input:not([readonly])') return node.tagName === 'INPUT' && !node.readOnly;
    const attribute = selector.match(/^\[data-([\w-]+)(?:="([^"]*)")?\]$/);
    if (attribute) {
      const key = attribute[1].replace(/-([a-z])/g,(_,letter) => letter.toUpperCase());
      return Object.hasOwn(node.dataset,key) && (attribute[2] == null || node.dataset[key] === attribute[2]);
    }
    return node.tagName.toLowerCase() === selector;
  };
  doc.createElement = tag => {
    const node = create(tag);
    node.prepend = (...children) => { for (const child of [...children].reverse()) node.insertBefore(child,node.firstElementChild); };
    node.querySelectorAll = selector => descendants(node).filter(child => selector.split(',').some(part => matches(child,part.trim())));
    node.querySelector = selector => node.querySelectorAll(selector)[0] || null;
    node.showModal = () => {node.open=true;}; node.close = () => {node.open=false;};
    return node;
  };
  for (const id of ['panel','type','persona','asset','character','depicted','variant','source','reference','enabled','save','refresh','message','access','persona-fields','asset-fields','preview',
    'upload-file','upload-submit','upload-recover','upload-message','upload-end-wait',
    'saved','draft-state','add-person','browse','browse-count','browser','browser-title','browser-close','query','status','list','directory-summary','empty','prev','next','new','directory-refresh',
    'detail','detail-body','detail-actions','profile-editor','profile-form','profile-baseline','profile-save','profile-discard','choose','back','confirmation','browser-message','recover','profile-end-wait','publication']) doc.node(`notify-character-${id}`);
  return doc;
}

function harness() {
  const doc = characterDocument(); const element = id => doc.getElementById(`notify-character-${id}`);
  const learning = createCharacterAssociationFixture(); const fixture = createCharacterFixture(learning.characters); const calls = [];
  const view = {sharedEdit:metadata};
  let writable = true; let readHook = null; let writeHook = null;
  const response = answer => {
    if (!answer) throw new Error('missing fixture');
    if (answer[0] >= 400) throw Object.assign(new Error(answer[1].message),{status:answer[0],body:answer[1]});
    return {success:true,data:{...structuredClone(answer[1].data),shared_edit:view.sharedEdit},shared_edit:view.sharedEdit};
  };
  const readDefault = (action,payload) => {
    if (action === 'characters') return response([200,{data:fixture.overlay(learning.characters())}]);
    if (action === 'settings') return response([200,{data:{llm:{personas:view.personas}}}]);
    if (action === 'character_asset') return response([200,{data:{content_type:'image/png',base64:'AA=='}}]);
    return response(fixture.route(action,payload)|| (action==='character_operation'?learning.operation(payload.id):null));
  };
  const read = async (action,payload={},expected=null) => { calls.push({kind:'read',action,payload:structuredClone(payload),binding:expected}); return readHook ? readHook(action,payload,expected,() => readDefault(action,payload)) : readDefault(action,payload); };
  const writeDefault = (action,payload) => response(action === 'character_save' ? learning.route('PUT','/api/notify/llm/characters',payload) : fixture.route(action,payload));
  const write = async (action,payload,expected) => { calls.push({kind:'write',action,payload:structuredClone(payload),binding:expected}); return writeHook ? writeHook(action,payload,expected,() => writeDefault(action,payload)) : writeDefault(action,payload); };
  element('status').value='usable'; element('enabled').checked=true;
  const editor = createCharacterEditor({doc,getView:()=>view,canWrite:()=>writable,writeHint:()=> '只读浏览',read,write}); editor.wire();
  return {doc,element,editor,fixture,learning,view,calls,browser:editor.browser,
    readonly:()=>{writable=false;editor.availabilityChanged();},onRead:hook=>{readHook=hook;},onWrite:hook=>{writeHook=hook;},
    writes:()=>calls.filter(call=>call.kind==='write'),find:(host,text)=>descendants(element(host)).find(node=>node.tagName==='BUTTON'&&node.textContent===text)};
}

async function withEditor(run) {
  const original = globalThis.window; globalThis.window = {confirm:()=>true}; const env = harness();
  try { await env.editor.refresh(); await run(env); }
  finally {env.browser.close(); if (original === undefined) delete globalThis.window; else globalThis.window=original;}
}
const settle = () => new Promise(resolve => setImmediate(resolve));
async function selectRole(env,id,asset=false) {
  await env.element('add-person').dispatch('click'); await settle();
  await env.browser.openDetail(id); await env.element('choose').dispatch('click');
}

test('角色外观对比卡保留版本、来源和参考链接，展开不下载额外图片',async()=>{
  await withEditor(async env=>{
    env.onRead((action,payload,expected,next)=>{
      const response=next();
      if(action==='character_detail') {
        response.data.profile.sources=[{id:'source-one',url:'https://example.org/design',version:'设计版本甲'}];
        response.data.profile.variants=[
          {id:'appearance-one',name:'外观甲',description:'短发蓝色外套',source_ids:['source-one'],reference:{url:'https://example.org/reference.png',sha256:'a'.repeat(64)}},
          {id:'appearance-two',name:'外观乙',description:'长发白色服装',source_ids:[],reference:null},
        ];
      }
      return response;
    });
    await env.browser.open();await env.browser.openDetail('gemini.cat');
    const host=env.element('detail-body');
    const disclosures=host.children.filter(node=>node.tagName==='DETAILS');
    assert.equal(disclosures.length,2);
    const cards=disclosures[1].children[1].children;
    assert.deepEqual(cards.map(node=>node.children[0].textContent),['外观甲','外观乙']);
    assert.deepEqual(cards.map(node=>node.children[1].textContent),['含参考图链接','文字资料']);
    assert.match(cards[0].textContent,/短发蓝色外套.*source-one.*SHA256/);
    assert.equal(descendants(cards[0]).find(node=>node.tagName==='A').href,'https://example.org/reference.png');
    assert.equal(descendants(host).filter(node=>node.tagName==='IMG').length,0);
    assert.match(disclosures[0].textContent,/设计版本甲/);
    const before=env.calls.length;disclosures.forEach(node=>{node.open=true;});
    assert.equal(env.calls.length,before);assert.equal(env.writes().length,0);
  });
});

const referenceFile = () => new File([new Uint8Array([137,80,78,71,13,10,26,10])], '三视图.png', { type: 'image/png' });
async function prepareUpload(env, file = referenceFile()) {
  env.element('asset').value = env.element('asset').value; await env.element('asset').dispatch('change');
  env.element('upload-file').files = [file]; await env.element('upload-file').dispatch('change');
  return file;
}

test('参考图校验小于共享封装上限，非法文件不发送上传',async()=>{
  assert.ok(characterReferenceFileProblem({ size: CHARACTER_REFERENCE_MAX_BYTES + 1, type: 'image/png' }));
  assert.equal(characterReferenceFileProblem({ size: CHARACTER_REFERENCE_MAX_BYTES, type: 'image/png' }), '');
  await withEditor(async env=>{
    await prepareUpload(env, new File(['text'], 'not-image.txt', { type: 'text/plain' }));
    await env.element('upload-submit').dispatch('click');
    assert.equal(env.writes().length,0);
    assert.match(env.element('upload-message').textContent,/PNG/);
  });
});

test('上传发送实际字节与SHA到原writer，选择新参考图仍需显式保存人物关联',async()=>{
  await withEditor(async env=>{
    const file=await prepareUpload(env);
    await env.element('upload-submit').dispatch('click');
    const uploaded=env.writes()[0];
    assert.equal(uploaded.action,'character_reference_upload');
    assert.deepEqual(uploaded.binding,binding);
    const bytes=Buffer.from(uploaded.payload.base64,'base64');
    assert.deepEqual(bytes,Buffer.from(await file.arrayBuffer()));
    const sha=createHash('sha256').update(bytes).digest('hex');
    assert.equal(uploaded.payload.sha256,sha);assert.equal(uploaded.payload.operation_id,`r${sha}`);
    assert.equal(env.element('asset').value,`${sha.slice(0,32)}.png`);
    assert.equal(env.element('reference').checked,true);
    assert.match(env.element('asset').textContent,/三视图 · 仅作参考/);
    assert.match(env.element('upload-message').textContent,/尚未保存人物关联/);
    assert.equal(env.writes().length,1);
    await selectRole(env,'gemini.cat',true);
    env.element('variant').value='管理员选择的三视图';await env.element('variant').dispatch('input');
    env.element('source').value='我上传的设计参考';await env.element('source').dispatch('input');
    await env.editor.save();
    const association=env.writes()[1];assert.equal(association.action,'character_save');
    assert.equal(association.payload.reference,true);assert.equal(association.payload.file,`${sha.slice(0,32)}.png`);
    assert.equal(association.payload.depicted[0].character_id,'gemini.cat');
    assert.equal(association.payload.source,'我上传的设计参考');
    assert.equal(association.payload.variant,'管理员选择的三视图');
    assert.equal(Object.hasOwn(association.payload,'url'),false);
  });
});

test('未知上传只核对原operation，404和失效回执不允许重复上传',async()=>{
  await withEditor(async env=>{
    await prepareUpload(env);
    env.onWrite((action,payload,expected,next)=>{next();throw new TypeError('response lost');});
    await env.element('upload-submit').dispatch('click');
    assert.equal(env.element('upload-recover').hidden,false);assert.equal(env.element('upload-submit').disabled,true);
    await env.element('upload-submit').dispatch('click');assert.equal(env.writes().length,1);
    const operation=env.writes()[0].payload.operation_id;
    env.onRead((action,payload,expected,next)=>{
      if(action==='character_reference_upload_status')throw Object.assign(new Error('missing'),{status:404,body:{data:{code:'reference_upload_missing'}}});
      return next();
    });
    await env.element('upload-recover').dispatch('click');assert.equal(env.element('upload-submit').disabled,true);
    assert.match(env.element('upload-message').textContent,/仍无法确认/);
    env.onRead(null);await env.element('upload-recover').dispatch('click');
    assert.equal(env.element('upload-recover').hidden,true);assert.match(env.element('upload-message').textContent,/尚未保存人物关联/);
    assert.equal(env.writes().length,1);
    const reads=env.calls.filter(call=>call.action==='character_reference_upload_status');
    assert.ok(reads.every(call=>call.payload.operation_id===operation&&call.binding.namespace===binding.namespace));
  });
});

test('上传期间的关联修改与writer变化不会被晚到结果替换',async()=>{
  for (const moved of [false,true]) await withEditor(async env=>{
    await prepareUpload(env);const oldFile=env.element('asset').value;
    const held=deferred();const sent=deferred();
    env.onWrite((action,payload,expected,next)=>{const result=next();sent.resolve();return held.promise.then(()=>result);});
    const upload=env.element('upload-submit').dispatch('click');await sent.promise;
    if(moved){env.view.sharedEdit=changedMetadata;env.editor.availabilityChanged();}
    else{env.element('source').value='上传期间新写的来源';await env.element('source').dispatch('input');}
    held.resolve();await upload;
    assert.equal(env.element('asset').value,oldFile);
    if(!moved)assert.equal(env.element('source').value,'上传期间新写的来源');
    assert.equal(env.writes().length,1);assert.match(env.element('upload-message').textContent,/草稿已保留/);
  });
});

test('已有角色关联草稿跨参考图上传保留，readonly拒绝新上传',async()=>{
  await withEditor(async env=>{
    await prepareUpload(env);await selectRole(env,'deepseek.whale',true);
    const selected=env.element('asset').value;
    await env.element('upload-submit').dispatch('click');
    assert.equal(env.element('asset').value,selected);assert.equal(env.element('depicted').children.length,1);
    assert.match(env.element('upload-message').textContent,/草稿已保留/);
    env.readonly();await env.element('upload-submit').dispatch('click');
    assert.equal(env.writes().length,1);assert.equal(env.element('upload-file').disabled,true);
  });
});

test('原writer失联后显式结束上传核对需当前权威读取，保留草稿且不会重传',async()=>{
  await withEditor(async env=>{
    await prepareUpload(env);env.element('source').value='保留原关联来源';await env.element('source').dispatch('input');
    env.onWrite(()=>{throw new TypeError('lost response');});
    await env.element('upload-submit').dispatch('click');
    assert.equal(env.element('upload-end-wait').hidden,true);
    await env.element('upload-end-wait').dispatch('click');assert.equal(env.element('upload-recover').hidden,false);
    env.view.sharedEdit=changedMetadata;env.editor.availabilityChanged();
    env.onRead((action,payload,expected,next)=>{
      if(action==='character_reference_upload_status')throw Object.assign(new Error('old writer missing'),{status:409,body:{data:{code:'shared_binding_changed'}}});
      return next();
    });
    await env.element('upload-recover').dispatch('click');
    assert.equal(env.element('upload-end-wait').hidden,false);assert.equal(env.element('upload-end-wait').disabled,false);
    assert.deepEqual(env.calls.findLast(call=>call.action==='character_reference_upload_status').binding,binding);
    assert.equal(env.calls.findLast(call=>call.action==='characters').binding,null);
    assert.match(env.element('upload-message').textContent,/当前保存节点 jp.*原节点 ny/);
    env.view.sharedEdit=metadata;env.editor.availabilityChanged();
    await env.element('upload-end-wait').dispatch('click');assert.equal(env.element('upload-recover').hidden,false);
    env.view.sharedEdit=changedMetadata;env.editor.availabilityChanged();
    globalThis.window.confirm=()=>false;await env.element('upload-end-wait').dispatch('click');
    assert.equal(env.element('upload-recover').hidden,false);
    globalThis.window.confirm=()=>true;await env.element('upload-end-wait').dispatch('click');
    assert.equal(env.element('upload-recover').hidden,true);assert.equal(env.element('upload-end-wait').hidden,true);
    assert.equal(env.element('source').value,'保留原关联来源');
    assert.match(env.element('upload-message').textContent,/原结果仍未知，未重新提交/);
    assert.equal(env.writes().length,1);
  });
});

test('unbound asset remains unbound; directory reads cannot rebase or save its draft',async()=>{
  await withEditor(async env=>{
    assert.match(env.element('saved').textContent,/当前保存：尚未标注人物/);
    await selectRole(env,'gemini.cat');assert.match(env.element('depicted').textContent,/Gemini/);
    env.learning.characters().associations=[{file:env.element('asset').value,association:{type:'asset',file:env.element('asset').value,depicted:[{character_id:'gpt.dragon',region:'',role:''}],variant:'',source:'',reference:false},id:'character_fixture',revision:3,status:'user_confirmed'}];
    env.browser.open();await settle();await env.browser.refresh();assert.match(env.element('depicted').textContent,/Gemini/);assert.equal(env.writes().length,0);
    env.browser.close();await env.editor.save();assert.equal(env.writes()[0].payload.expected_revision,0);assert.match(env.element('message').textContent,/草稿保留/);
  });
});

test('structured people keep stable targets, exact IDs, positions and a four-person cap',async()=>{
  await withEditor(async env=>{
    await env.element('asset').dispatch('change');
    for (const id of ['deepseek.whale','vspo:kurumi_noah','gpt.dragon','gemini.cat']) await selectRole(env,id,true);
    assert.equal(env.element('depicted').children.length,4); assert.equal(env.element('add-person').disabled,true);
    const first = env.element('depicted').children[0]; const position = first.querySelector('[data-character-part="region"]'); position.value='左侧'; await position.dispatch('input');
    const action = first.querySelector('[data-character-part="role"]'); action.value='递零食的人'; await action.dispatch('input');
    await env.editor.save(); const body = env.writes()[0].payload; assert.equal(body.depicted.length,4);
    assert.deepEqual(body.depicted[0],{character_id:'deepseek.whale',region:'左侧',role:'递零食的人'}); assert.equal(body.depicted[1].character_id,'vspo:kurumi_noah'); assert.equal(env.writes().length,1);
  });
});

test('association target and draft version invalidate an older picker intent',async()=>{
  await withEditor(async env=>{
    await env.element('add-person').dispatch('click'); await settle(); await env.browser.openDetail('gpt.dragon');
    env.element('enabled').checked=false; await env.element('enabled').dispatch('change'); await env.element('choose').dispatch('click');
    assert.equal(env.element('depicted').children.length,0); assert.match(env.element('browser-message').textContent,/目标或草稿已变化/);
    env.browser.close(); await env.element('asset').dispatch('change'); await selectRole(env,'deepseek.whale',true);
    const row = env.element('depicted').children[0]; await row.querySelector('[data-character-pick]').dispatch('click'); await settle(); await env.browser.openDetail('gpt.dragon');
    await row.querySelector('[data-character-remove]').dispatch('click'); await env.element('choose').dispatch('click');
    assert.equal(env.element('depicted').children.length,0); assert.equal(env.writes().length,0);
  });
});

test('all-directory search and page25 leave a referenced role173 visible independently of the current page',async()=>{
  await withEditor(async env=>{
    env.fixture.control({count:200,selected:'fixture.role.173'}); await env.editor.refresh(); assert.match(env.element('saved').textContent,/示例角色 173/);
    env.browser.open(); await settle(); assert.equal(env.browser.state.items.length,25); assert.equal(env.browser.state.total,200);
    await env.browser.refresh(1); assert.match(env.calls.at(-1).payload.cursor,/:25$/);
    env.browser.state.query='远页别名173'; await env.browser.refresh(); assert.deepEqual(env.browser.state.items.map(row=>row.id),['fixture.role.173']);
    assert.match(env.element('saved').textContent,/示例角色 173/); assert.equal(env.writes().length,0);
  });
});

test('read-only and empty directories remain browseable without mutations',async()=>{
  await withEditor(async env=>{
    env.fixture.control({count:0}); env.readonly(); env.browser.open(); await settle();
    assert.equal(env.browser.state.total,0); assert.equal(env.element('new').disabled,true); assert.match(env.element('empty').textContent,/没有匹配/);
    env.fixture.control({count:9}); await env.browser.refresh(); await env.browser.openDetail('deepseek.whale');
    assert.match(env.element('detail-body').textContent,/普通鲸鱼/); assert.equal(env.element('browse').disabled,false); assert.equal(env.writes().length,0);
  });
});

test('known publication from the association snapshot blocks writes without extra reads or changing association CAS',async()=>{
  await withEditor(async env=>{
    env.fixture.control({count:200,selected:'fixture.role.173',publication:'pending'});await env.editor.refresh();
    const before=env.calls.length;await env.browser.open();
    assert.deepEqual(env.calls.slice(before).map(call=>call.action),['character_catalogue']);
    assert.equal(env.element('new').disabled,true);assert.equal(env.element('publication').hidden,false);
    await env.browser.refresh(1);assert.equal(env.browser.state.page,1);
    await env.browser.openDetail('fixture.role.173');assert.equal(env.find('detail-actions','编辑此资料').disabled,true);
    await env.find('detail-actions','编辑此资料').dispatch('click');await env.element('new').dispatch('click');await env.element('profile-save').dispatch('click');
    assert.equal(env.writes().length,0);assert.equal(env.browser.state.drafts.size,0);
    await env.element('back').dispatch('click');await env.browser.refresh();assert.equal(env.element('new').disabled,true);
    env.fixture.control({publication:'current'});await env.browser.openDetail('fixture.role.173');assert.equal(env.element('new').disabled,false);
    env.browser.close();await env.element('add-person').dispatch('click');await settle();await env.browser.openDetail('fixture.role.174');
    assert.equal(env.element('save').disabled,true);assert.match(env.element('saved').textContent,/示例角色 173/);
    await env.editor.refresh();env.element('enabled').checked=false;await env.element('enabled').dispatch('change');await env.editor.save();
    assert.equal(env.writes().length,1);assert.equal(env.writes()[0].payload.expected_revision,7);assert.equal(env.writes()[0].payload.depicted[0].character_id,'fixture.role.173');
  });
});

test('pending detail remains blocked after return and reopens its original draft only after current readback',async()=>{
  await withEditor(async env=>{
    await env.browser.open();await env.browser.openDetail('gpt.dragon');await env.find('detail-actions','编辑此资料').dispatch('click');
    const input=env.element('profile-form').querySelector('[data-character-field="description"]');input.value='等待发布时保留的资料草稿';await input.dispatch('input');
    const original=env.browser.state.drafts.get('gpt.dragon');
    env.fixture.control({publication:'pending'});await env.browser.openDetail('gemini.cat');
    assert.equal(env.element('new').disabled,true);await env.element('back').dispatch('click');await env.element('profile-save').dispatch('click');
    assert.equal(env.writes().length,0);assert.equal(env.element('new').disabled,true);
    env.browser.close();await env.browser.open();assert.equal(env.element('new').disabled,true,'old association current snapshot cannot clear a newer pending detail');
    env.fixture.control({publication:'current'});await env.browser.openDetail('gpt.dragon');await env.find('detail-actions','编辑此资料').dispatch('click');
    assert.equal(env.browser.state.drafts.get('gpt.dragon'),original);assert.equal(original.revision,1);assert.equal(input.value,'等待发布时保留的资料草稿');
    assert.equal(env.element('profile-save').disabled,false);assert.equal(env.element('publication').hidden,true);
    await env.element('profile-save').dispatch('click');assert.equal(env.writes().length,1);assert.equal(env.writes()[0].payload.expected_revision,1);
  });
});

test('late detail, closed reads and writer changes cannot replace newer directory or select a role',async()=>{
  await withEditor(async env=>{
    env.browser.open(); await settle(); const held=deferred(); env.onRead((action,payload,expected,next)=>action==='character_detail'&&payload.id==='gpt.dragon'?held.promise:next());
    const older=env.browser.openDetail('gpt.dragon'); await env.browser.openDetail('gemini.cat'); held.resolve({success:true,data:{profile:{id:'gpt.dragon'},shared_edit:metadata}}); await older;
    assert.equal(env.browser.state.detail.profile.id,'gemini.cat');
    const late=deferred(); env.onRead((action,payload,expected,next)=>action==='character_catalogue'?late.promise:next()); const loading=env.browser.refresh(); env.browser.close();
    late.resolve({data:{items:[],total:0,shared_edit:metadata}}); await loading; assert.equal(env.browser.state.total,9);
    env.onRead(null); await env.element('add-person').dispatch('click'); await settle(); await env.browser.openDetail('gemini.cat');
    env.view.sharedEdit=changedMetadata; env.editor.availabilityChanged(); await env.element('choose').dispatch('click');
    assert.equal(env.element('depicted').children.length,0); assert.equal(env.element('save').disabled,true); assert.equal(env.writes().length,0);
  });
});

test('association unknown and committed-pending results retain original operation and require exact readback',async()=>{
  for (const outcome of ['unknown','committed']) await withEditor(async env=>{
    await selectRole(env,'gpt.dragon'); env.onWrite((action,payload,expected,next)=>{next();throw Object.assign(new Error('response lost'),{status:503,body:{data:{outcome}}});});
    await env.editor.save(); assert.equal(env.element('save').disabled,true); await env.editor.save(); assert.equal(env.writes().length,1);
    env.fixture.control({publication:'pending'}); await env.editor.refresh(); assert.equal(env.element('save').disabled,true);
    env.fixture.control({publication:'current'}); await env.editor.refresh(); assert.equal(env.element('save').disabled,false); assert.equal(env.writes().length,1); assert.match(env.element('saved').textContent,/GPT/);
  });
});

test('profile unknown outcome keeps its CAS, original receipt and sibling association draft',async()=>{
  await withEditor(async env=>{
    await selectRole(env,'gpt.dragon'); env.browser.open(); await settle(); await env.browser.openDetail('gemini.cat'); await env.find('detail-actions','编辑此资料').dispatch('click');
    const input=env.element('profile-form').querySelector('[data-character-field="description"]'); input.value+=' 人工补充'; await input.dispatch('input');
    env.onWrite((action,payload,expected,next)=>{next();throw new TypeError('response lost');}); await env.element('profile-save').dispatch('click');
    const pending=env.browser.state.pending; assert.ok(pending); assert.equal(pending.payload.expected_revision,1);
    assert.equal(env.browser.state.drafts.get('gemini.cat').profile.description.endsWith('人工补充'),true);
    await env.element('profile-save').dispatch('click'); assert.equal(env.writes().length,1);
    env.fixture.control({publication:'pending'}); await env.browser.recover(); assert.equal(env.browser.state.pending,pending);
    env.fixture.control({publication:'current'}); await env.browser.recover(); assert.equal(env.browser.state.pending,null);
    assert.equal(env.browser.state.detail.revision,2); assert.equal(env.writes().length,1); assert.match(env.element('depicted').textContent,/GPT/); assert.match(env.element('saved').textContent,/尚未标注人物/);
    const recovered=env.calls.filter(call=>call.action==='character_operation'); assert.ok(recovered.every(call=>call.payload.id===pending.operation.id&&call.binding.namespace===binding.namespace));
  });
});

test('profile conflict preserves fields and cannot rebase on another writer detail read',async()=>{
  await withEditor(async env=>{
    env.browser.open(); await settle(); await env.browser.openDetail('gpt.dragon'); await env.find('detail-actions','编辑此资料').dispatch('click');
    const name=env.element('profile-form').querySelector('[data-character-field="name"]'); name.value='自己的名字'; await name.dispatch('input');
    env.fixture.control({conflict:true}); await env.element('profile-save').dispatch('click'); assert.equal(env.browser.state.drafts.get('gpt.dragon').profile.name,'自己的名字');
    assert.equal(env.element('profile-save').disabled,true); assert.match(env.element('browser-message').textContent,/草稿保留/);
    env.view.sharedEdit=changedMetadata; env.editor.availabilityChanged(); await env.browser.refresh(); await env.browser.openDetail('gpt.dragon'); await env.find('detail-actions','编辑此资料').dispatch('click');
    assert.equal(env.browser.state.drafts.get('gpt.dragon').binding.namespace,binding.namespace); assert.equal(env.element('profile-save').disabled,true); assert.equal(env.writes().length,1);
  });
});

test('acknowledged profile commit followed by writer read refusal remains pending without replay',async()=>{
  await withEditor(async env=>{
    await env.browser.open();await env.browser.openDetail('gpt.dragon');await env.find('detail-actions','编辑此资料').dispatch('click');
    env.onRead((action,payload,expected,next)=>{if(action==='characters')throw Object.assign(new Error('writer moved'),{status:409,body:{data:{outcome:'not_sent'}}});return next();});
    await env.element('profile-save').dispatch('click');assert.ok(env.browser.state.pending);assert.equal(env.browser.state.pending.payload.expected_revision,1);
    await env.element('profile-save').dispatch('click');assert.equal(env.writes().length,1);assert.equal(env.element('recover').hidden,false);
  });
});

test('disable and delete show current impact; invalid association can be disabled without a replacement',async()=>{
  await withEditor(async env=>{
    env.fixture.control({selected:'gpt.dragon'}); await env.editor.refresh(); env.browser.open(); await settle(); await env.browser.openDetail('gpt.dragon');
    await env.find('detail-actions','停用此资料').dispatch('click'); assert.match(env.element('confirmation').textContent,/影响 1 条/);
    await env.find('confirmation','确认停用此资料').dispatch('click'); assert.equal(env.writes()[0].payload.enabled,false); assert.equal(env.writes()[0].payload.impact_hash.length,64);
    assert.match(env.element('saved').textContent,/已停用/); env.browser.close(); env.element('enabled').checked=false; await env.element('enabled').dispatch('change'); await env.editor.save();
    assert.equal(env.writes()[1].payload.depicted[0].character_id,'gpt.dragon'); assert.equal(env.writes()[1].payload.expected_revision,7);
    env.browser.open(); await settle(); await env.browser.openDetail('gpt.dragon'); await env.find('detail-actions','删除此资料').dispatch('click'); await env.find('confirmation','确认删除此资料').dispatch('click');
    assert.equal(env.writes()[2].action,'character_profile_delete'); assert.equal(env.browser.state.detail.status,'retracted');
  });
});

test('current character records are immediately editable without an initialization operation',async()=>{
  await withEditor(async env=>{
    await env.browser.open(); await env.browser.openDetail('gemini.cat');
    assert.equal(env.browser.state.catalogueReady,true);
    assert.equal(env.element('new').disabled,false);
    assert.equal(env.element('initialize'),null);
    assert.match(env.element('detail-body').textContent,/修订 1/);
    assert.equal(env.find('detail-actions','编辑此资料').disabled,false);
    assert.equal(env.writes().length,0);
    assert.ok(env.calls.every(call=>!call.action.startsWith('character_initialize')));
  });
});

test('unmaterialized character responses retain existing content and block changes until a valid read',async()=>{
  await withEditor(async env=>{
    await env.browser.open(); await env.browser.openDetail('gemini.cat');
    await env.find('detail-actions','编辑此资料').dispatch('click');
    const draft=env.browser.state.drafts.get('gemini.cat');
    draft.profile.description='保留角色草稿'; draft.dirty=true;
    const items=env.browser.state.items;
    env.onRead((action,payload,expected,next)=>{
      const result=next();
      if(['character_catalogue','character_detail'].includes(action))result.data.initialized=false;
      return result;
    });
    await env.browser.refresh();
    assert.equal(env.browser.state.items,items);
    assert.equal(env.browser.state.catalogueReady,false);
    assert.equal(env.element('new').disabled,true);
    assert.equal(env.element('profile-save').disabled,true);
    assert.match(env.element('browser-message').textContent,/响应不完整/);
    await env.browser.openDetail('gemini.cat');
    assert.equal(env.browser.state.detail,null);
    assert.match(env.element('browser-message').textContent,/详情不完整/);
    assert.equal(draft.profile.description,'保留角色草稿');
    assert.equal(env.writes().length,0);
    env.onRead(null);await env.browser.refresh();await env.browser.openDetail('gemini.cat');
    await env.find('detail-actions','编辑此资料').dispatch('click');
    assert.equal(env.element('profile-save').disabled,false);
    assert.equal(env.browser.state.drafts.get('gemini.cat'),draft);
  });
});

test('new profile saves typed sources and version fields without modifying the association',async()=>{
  await withEditor(async env=>{
    await env.browser.open();await env.element('new').dispatch('click');
    for(const [field,value] of [['id','custom.role'],['name','新角色'],['description','普通外观并不自动证明身份。']]){
      const input=env.element('profile-form').querySelector(`[data-character-field="${field}"]`);input.value=value;await input.dispatch('input');
    }
    await env.find('profile-form','添加来源').dispatch('click');
    const source=env.element('profile-form').querySelector('fieldset');
    for(const [field,value] of [['id','source_one'],['url','https://example.com/source'],['version','确认于 2026-11-09']]){
      const input=source.querySelector(`[data-character-field="${field}"]`);input.value=value;await input.dispatch('input');
    }
    await env.element('profile-save').dispatch('click');
    assert.equal(env.writes().length,1);assert.equal(env.writes()[0].action,'character_profile_save');assert.equal(env.writes()[0].payload.expected_revision,0);
    assert.deepEqual(env.writes()[0].payload.profile.sources,[{id:'source_one',url:'https://example.com/source',version:'确认于 2026-11-09'}]);
    assert.equal(env.browser.state.detail.profile.id,'custom.role');assert.match(env.element('saved').textContent,/尚未标注人物/);
  });
});

test('asset preview releases old URLs on leave and reloads the writer image on resources/persona return',async()=>{
  await withEditor(async env=>{
    await env.element('asset').dispatch('change'); assert.equal(env.element('preview').hidden,false); const original=env.element('preview').src;
    env.doc.dispatch('bilistream:notify-page-change',{detail:{page:'resources/knowledge'}}); assert.equal(env.element('preview').hidden,true);
    env.doc.dispatch('bilistream:notify-page-change',{detail:{page:'resources/persona'}}); await settle(); assert.equal(env.element('preview').hidden,false);
    assert.notEqual(env.element('preview').src,original); assert.equal(env.calls.filter(call=>call.action==='character_asset').length,3);
  });
});

test('plugins and persona share the character preview without redundant reads or lost association drafts',async()=>{
  await withEditor(async env=>{
    env.element('source').value='保留图片来源草稿';await env.element('source').dispatch('input');
    env.doc.dispatch('bilistream:notify-page-change',{detail:{page:'resources/knowledge'}});
    assert.equal(env.element('preview').hidden,true);
    const before=env.calls.filter(call=>call.action==='character_asset').length;
    env.doc.dispatch('bilistream:notify-page-change',{detail:{page:'resources/plugins'}});await settle();
    assert.equal(env.element('preview').hidden,false);
    const preview=env.element('preview').src;
    assert.equal(env.calls.filter(call=>call.action==='character_asset').length,before+1);
    for(const page of ['resources/persona','resources/plugins']){
      env.doc.dispatch('bilistream:notify-page-change',{detail:{page}});await settle();
      assert.equal(env.element('preview').hidden,false);assert.equal(env.element('preview').src,preview);
      assert.equal(env.element('source').value,'保留图片来源草稿');
    }
    assert.equal(env.calls.filter(call=>call.action==='character_asset').length,before+1);
    assert.equal(env.writes().length,0);
  });
});

test('profile validation preserves oversized drafts and source links admit only HTTP(S)',()=>{
  const profile={id:'valid',name:'name',aliases:[],context_aliases:[],description:'x'.repeat(8192),sources:[],variants:[]};
  assert.throws(()=>validateCharacterProfile(profile),/8 KiB/); assert.equal(profile.description.length,8192);
  assert.equal(characterUrl('javascript:alert(1)'),null); assert.equal(characterUrl('data:image/png;base64,AA=='),null); assert.equal(characterUrl('https://example.com/source'),'https://example.com/source');
});

test('association verification requires exact namespace, publication, revision and every typed field',()=>{
  const body={type:'asset',file:'sample.png',expected_revision:0,enabled:true,depicted:[],variant:'blue',source:'source',reference:false};
  const data={shared_edit:metadata,publication:'current',associations:[{file:body.file,association:{...body},id:'character_fixture',revision:1,status:'user_confirmed'}]};
  assert.equal(characterSaveMatches(data,{body,binding}),true); assert.equal(characterSaveMatches({...data,shared_edit:changedMetadata},{body,binding}),false);
  assert.equal(characterSaveMatches({...data,publication:'pending'},{body,binding}),false);
  assert.equal(characterSaveMatches({...data,associations:[{...data.associations[0],association:{...body,variant:'other'}}]},{body,binding}),false);
});
