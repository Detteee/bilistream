import assert from 'node:assert/strict';
import { join } from 'node:path';
import { readFile, writeFile } from 'node:fs/promises';
import { createHash } from 'node:crypto';
import { fileURLToPath } from 'node:url';
import { openNotifyPage } from './notify-navigation-tools.mjs';

export async function checkCharacterAssociations({base,evaluate,waitFor}) {
  const element = id => `document.getElementById('notify-character-${id}')`;
  const pick = async (id,asset=false) => {
    await evaluate(`${element(asset?'add-person':'character')}.click()`);
    await waitFor(`${element('list')}.children.length>0 && ${element('browser')}.getAttribute('aria-busy')==='false'`);
    await evaluate(`document.querySelector('[data-character-id="${id}"]').click()`);
    await waitFor(`!${element('choose')}.disabled`); await evaluate(`${element('choose')}.click()`);
  };
  await openNotifyPage({evaluate,waitFor},'resources/persona');
  await evaluate(`${element('panel')}.open=true`); await waitFor(`${element('persona')}.options.length>0`);
  await pick('vspo:kurumi_noah'); await evaluate(`${element('save')}.click()`); await waitFor(`${element('message')}.textContent.includes('已保存')`);
  await evaluate(`${element('type')}.value='asset';${element('type')}.dispatchEvent(new Event('change'))`);
  await pick('deepseek.whale',true); await pick('vspo:kurumi_noah',true);
  await fetch(`${base}/mock/learning-control`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({character_conflict:true})});
  await evaluate(`${element('save')}.click()`); await waitFor(`${element('message')}.textContent.includes('草稿保留')`);
  assert.equal(await evaluate(`${element('depicted')}.children.length`),2);
  const calls=(await(await fetch(`${base}/mock/learning-stats`)).json()).data.filter(call=>call.method==='PUT'&&call.path.endsWith('/characters'));
  assert.equal(calls.length,2);assert.equal(calls[0].body.character_id,'vspo:kurumi_noah');assert.equal(calls[1].body.depicted.length,2);
}

export async function checkCharacterUploads({base,context,command,evaluate,waitFor,capture,captureDir}) {
  const element = id => `document.getElementById('notify-character-${id}')`;
  const control = body => fetch(`${base}/mock/shared-control`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});
  const calls = async () => (await(await fetch(`${base}/mock/shared-stats`)).json()).data.calls;
  const writes = async () => (await calls()).filter(row=>row.kind==='write');
  await control({reset:true,writer:'ny',characters:{count:9,publication:'current'}});
  await command('browsingContext.reload',{context,wait:'complete'});
  await waitFor("document.documentElement.classList.contains('app-ready')");
  await openNotifyPage({evaluate,waitFor},'resources/persona');
  await evaluate(`window.confirm=()=>true;${element('panel')}.open=true`);
  await waitFor(`${element('persona')}.options.length>0`);
  await evaluate(`${element('type')}.value='asset';${element('type')}.dispatchEvent(new Event('change',{bubbles:true}))`);
  await waitFor(`!${element('upload-file')}.disabled`);
  await evaluate("(()=>{document.querySelector('.notify-llm-persona-edit').click();const field=document.getElementById('notify-llm-persona-content');field.value='P'.repeat(65536);field.dispatchEvent(new Event('input',{bubbles:true}))})()");
  const handle = await command('script.evaluate',{expression:element('upload-file'),target:{context},awaitPromise:false});
  for (const [index, fixture] of ['uniform1.webp','uniform2.webp'].entries()) {
    const file = fileURLToPath(new URL(`../../src/notify/llm/picture/fixtures/${fixture}`,import.meta.url));
    const bytes = await readFile(file);
    const sha256 = createHash('sha256').update(bytes).digest('hex');
    const before = (await writes()).length;
    await command('input.setFiles',{context,element:{sharedId:handle.result.sharedId},files:[file]});
    await waitFor(`!${element('upload-submit')}.disabled`);
    if(index)await control({unknown_next:'character_reference_upload'});
    await evaluate(`${element('upload-submit')}.focus();${element('upload-submit')}.click()`);
    if(index){
      await waitFor(`!${element('upload-recover')}.hidden`);
      assert.equal(await evaluate(`${element('upload-submit')}.disabled`),true);
      await evaluate(`${element('upload-submit')}.click();${element('upload-recover')}.click()`);
    }
    await waitFor(`${element('upload-message')}.textContent.includes('尚未保存人物关联') && ${element('upload-recover')}.hidden`);
    const submitted=(await writes()).slice(before);
    assert.equal(submitted.length,1);
    assert.equal(submitted[0].operation,'character_reference_upload');
    assert.deepEqual(submitted[0].payload,{operation_id:`r${sha256}`,sha256,name:fixture.replace(/\.webp$/,''),base64:bytes.toString('base64')});
    assert.equal(submitted[0].binding.writer,'ny');
    assert.equal(await evaluate(`${element('asset')}.value`),`${sha256.slice(0,32)}.webp`);
    assert.equal(await evaluate(`${element('reference')}.checked`),true);
    await waitFor(`!${element('preview')}.hidden && ${element('preview')}.naturalWidth>0`);
    await evaluate(`${element('add-person')}.click()`);
    await waitFor(`${element('list')}.children.length===9`);
    await evaluate("document.querySelector('[data-character-id=\"gemini.cat\"]').click()");
    await waitFor(`!${element('choose')}.disabled`);
    await evaluate(`${element('choose')}.click()`);
    await evaluate(`${element('variant')}.value='三视图示例';${element('variant')}.dispatchEvent(new Event('input',{bubbles:true}));${element('source')}.value='管理员上传的参考';${element('source')}.dispatchEvent(new Event('input',{bubbles:true}));${element('save')}.click()`);
    await waitFor(`${element('message')}.textContent.includes('已保存') && !${element('save')}.disabled`);
    const saved=(await writes()).at(-1);
    assert.equal(saved.operation,'character_save');assert.equal(saved.payload.file,`${sha256.slice(0,32)}.webp`);
    assert.equal(saved.payload.reference,true);assert.equal(saved.payload.depicted[0].character_id,'gemini.cat');
  }
  assert.equal(await evaluate("document.getElementById('notify-llm-persona-content').value.length"),65536);
  for(const width of [375,1440])for(const theme of ['dark','light']){
    await command('browsingContext.setViewport',{context,viewport:{width,height:1100},devicePixelRatio:1});
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme==='light'});${element('upload-file')}.scrollIntoView({block:'center'})`);
    assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'),true);
    await capture(join(captureDir,`character-upload-${width}-${theme}.png`));
  }
  const beforeUnavailable=(await writes()).length;
  await command('input.setFiles',{context,element:{sharedId:handle.result.sharedId},files:[fileURLToPath(new URL('../../src/notify/llm/picture/fixtures/uniform6.webp',import.meta.url))]});
  await evaluate(`${element('source')}.value='原上传等待期间保留的关联草稿';${element('source')}.dispatchEvent(new Event('input',{bubbles:true}))`);
  await control({absent_next:'character_reference_upload'});
  await evaluate(`${element('upload-submit')}.click()`);await waitFor(`!${element('upload-recover')}.hidden`);
  assert.equal(await evaluate(`${element('upload-end-wait')}.hidden`),true);
  await control({writer:'jp'});await evaluate("document.getElementById('notify-refresh-btn').click()");
  await waitFor("!document.getElementById('notify-refresh-btn').disabled && document.getElementById('notify-character-access').textContent.includes('保存节点已变化')");
  await evaluate(`${element('upload-recover')}.click()`);
  await waitFor(`!${element('upload-end-wait')}.hidden && !${element('upload-end-wait')}.disabled`);
  assert.match(await evaluate(`${element('upload-message')}.textContent`),/当前保存节点 jp.*原节点 ny/);
  await evaluate(`${element('upload-end-wait')}.click()`);
  await waitFor(`${element('upload-recover')}.hidden && ${element('upload-end-wait')}.hidden`);
  assert.match(await evaluate(`${element('upload-message')}.textContent`),/原结果仍未知，未重新提交/);
  assert.equal(await evaluate(`${element('source')}.value`),'原上传等待期间保留的关联草稿');
  assert.equal((await writes()).length,beforeUnavailable+1,'ending an unavailable upload never replays it');
  console.log('Compiled character upload: native files/SHA/writer/preview, separate association save, unknown recovery and explicit end-wait without replay, sibling draft and 375/1440 dark/light passed.');
}

export async function checkCharacterPublication({base,context,command,evaluate,waitFor,capture,captureDir}) {
  const element = id => `document.getElementById('notify-character-${id}')`;
  const click = id => evaluate(`${element(id)}.click()`);
  const control = body => fetch(`${base}/mock/shared-control`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});
  const calls = async () => (await(await fetch(`${base}/mock/shared-stats`)).json()).data.calls;
  const writes = async () => (await calls()).filter(row=>row.kind==='write');
  const detail = async id => {
    await evaluate(`document.querySelector('[data-character-id="${id}"]').click()`);
    await waitFor(`${element('detail-body')}.textContent.includes(${JSON.stringify(id)})`);
  };
  await control({reset:true,writer:'ny',characters:{count:9,publication:'pending'}});
  await command('browsingContext.reload',{context,wait:'complete'});await waitFor("document.documentElement.classList.contains('app-ready')");
  await openNotifyPage({evaluate,waitFor},'resources/persona');await evaluate(`window.confirm=()=>true;${element('panel')}.open=true`);
  await waitFor(`${element('persona')}.options.length>0`);
  const before=(await calls()).length;await click('browse');await waitFor(`${element('list')}.children.length===9 && !${element('publication')}.hidden`);
  assert.deepEqual((await calls()).slice(before).map(row=>row.operation),['character_catalogue']);
  assert.equal(await evaluate(`${element('new')}.disabled`),true);
  await detail('gemini.cat');assert.equal(await evaluate(`${element('detail-actions')}.querySelector('button').disabled`),true);
  await click('new');await click('profile-save');assert.equal((await writes()).length,0);
  await click('back');assert.equal(await evaluate(`${element('new')}.disabled`),true);
  await evaluate(`${element('query')}.value='Claude娘';${element('query')}.dispatchEvent(new Event('input',{bubbles:true}))`);
  await waitFor(`${element('list')}.children.length===1`);await detail('claude.book');
  await command('browsingContext.setViewport',{context,viewport:{width:375,height:1100},devicePixelRatio:1});
  await capture(join(captureDir,'characters-publication-pending-375.png'));
  await control({characters:{publication:'current'}});await click('back');await detail('claude.book');
  await waitFor(`${element('publication')}.hidden && !${element('new')}.disabled`);
  assert.equal(await evaluate(`${element('save')}.disabled`),true,'directory detail does not rebase the association snapshot');
  await evaluate(`Array.from(${element('detail-actions')}.children).find(node=>node.textContent==='编辑此资料').click()`);
  await evaluate(`(()=>{const field=${element('profile-form')}.querySelector('[data-character-field="description"]');field.value='发布等待期间保留的人工草稿';field.dispatchEvent(new Event('input',{bubbles:true}))})()`);
  await click('browser-close');await control({characters:{publication:'pending'}});await click('refresh');
  await waitFor(`${element('message')}.textContent.includes('仍待发布')`);await click('browse');
  await waitFor(`!${element('publication')}.hidden && ${element('list')}.children.length===1`);
  assert.equal(await evaluate(`${element('new')}.disabled`),true);assert.equal(await evaluate(`${element('profile-save')}.disabled`),true);
  await click('profile-save');assert.equal((await writes()).length,0);
  await control({characters:{publication:'current'}});await detail('claude.book');
  await waitFor(`${element('publication')}.hidden`);
  await evaluate(`Array.from(${element('detail-actions')}.children).find(node=>node.textContent==='编辑此资料').click()`);
  assert.equal(await evaluate(`${element('profile-form')}.querySelector('[data-character-field="description"]').value`),'发布等待期间保留的人工草稿');
  await click('profile-save');await waitFor(`${element('detail-body')}.textContent.includes('修订 2') && ${element('profile-editor')}.hidden`);
  const saved=await writes();assert.equal(saved.length,1);assert.equal(saved[0].operation,'character_profile_save');assert.equal(saved[0].payload.expected_revision,1);
  assert.equal(await evaluate(`${element('save')}.disabled`),true,'profile commit does not replace the pending association baseline');
  await writeFile(join(captureDir,'character-publication.json'),JSON.stringify({passed:true,knownPendingBlocks:['new','edit','save'],browse:true,search:true,backAndReopen:true,noAdditionalRead:true,draftPreserved:true,associationBaselinePreserved:true,explicitCurrentReadRecovers:true,writes:1,expectedRevision:1},null,2));
}

export async function checkCharacters({base,context,command,evaluate,waitFor,capture,captureDir}) {
  const element = id => `document.getElementById('notify-character-${id}')`;
  const click = id => evaluate(`${element(id)}.click()`);
  const input = (id,value,event='input') => evaluate(`${element(id)}.value=${JSON.stringify(value)};${element(id)}.dispatchEvent(new Event(${JSON.stringify(event)},{bubbles:true}))`);
  const control = body => fetch(`${base}/mock/shared-control`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});
  const calls = async () => (await(await fetch(`${base}/mock/shared-stats`)).json()).data.calls;
  const writes = async () => (await calls()).filter(row=>row.kind==='write');
  const open = async () => {await click('browse');await waitFor(`${element('browser')}.open && ${element('directory-summary')}.textContent.includes('条匹配') && ${element('browser')}.getAttribute('aria-busy')==='false'`);};
  const detail = async id => {await evaluate(`document.querySelector('[data-character-id="${id}"]').click()`);await waitFor(`${element('detail-body')}.textContent.includes(${JSON.stringify(id)})`);};
  const action = text => evaluate(`Array.from(${element('detail-actions')}.children).find(node=>node.textContent===${JSON.stringify(text)}).click()`);
  const profileField = (field,value) => evaluate(`(()=>{const input=${element('profile-form')}.querySelector('[data-character-field="${field}"]');input.value=${JSON.stringify(value)};input.dispatchEvent(new Event('input',{bubbles:true}))})()`);
  const refreshSettings = async () => {
    const count=(await calls()).filter(row=>row.operation==='settings').length;
    await evaluate("document.getElementById('notify-refresh-btn').click()");
    await waitFor(`(async()=>{const value=await(await fetch('/mock/shared-stats')).json();return value.data.calls.filter(row=>row.operation==='settings').length>${count}&&!document.getElementById('notify-refresh-btn').disabled})()`);
  };
  await control({reset:true,writer:'ny',characters:{count:9}});
  await command('browsingContext.reload',{context,wait:'complete'}); await waitFor("document.documentElement.classList.contains('app-ready')");
  await openNotifyPage({evaluate,waitFor},'resources/persona'); await evaluate(`window.confirm=()=>true;${element('panel')}.open=true`);
  await waitFor(`${element('persona')}.options.length>0 && ${element('saved')}.textContent.includes('未关联')`);
  await evaluate("(()=>{document.querySelector('.notify-llm-persona-edit').click();const field=document.getElementById('notify-llm-persona-content');field.value='P'.repeat(65536);field.dispatchEvent(new Event('input',{bubbles:true}))})()");
  await openNotifyPage({evaluate,waitFor},'resources/models');
  await evaluate("(()=>{document.getElementById('notify-llm-provider-edit-p1').click();const field=document.getElementById('notify-llm-provider-key-p1');field.value='synthetic-character-unsaved-key';field.dispatchEvent(new Event('input',{bubbles:true}))})()");
  await openNotifyPage({evaluate,waitFor},'resources/knowledge');
  await evaluate("(()=>{document.getElementById('notify-llm-knowledge-new').click();const field=document.getElementById('notify-llm-knowledge-editor-body');field.value='K'.repeat(65536);field.dispatchEvent(new Event('input',{bubbles:true}))})()");
  await openNotifyPage({evaluate,waitFor},'resources/persona');
  await open(); assert.equal((await writes()).length,0); assert.equal(await evaluate(`${element('list')}.children.length`),9);
  await detail('gemini.cat');
  assert.match(await evaluate(`${element('detail-body')}.textContent`),/普通宠物和食物语境不替换/);
  assert.equal(await evaluate(`${element('detail-body')}.querySelectorAll('a:not([href^="http"])').length`),0);
  assert.equal(await evaluate(`${element('detail-body')}.querySelectorAll('details[open]').length`),0);
  for (const theme of ['dark','light']) for (const width of [320,375,768,1440]) {
    await command('browsingContext.setViewport',{context,viewport:{width,height:1100},devicePixelRatio:1});
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme==='light'});${element('browser')}.scrollTop=0`);
    assert.equal(await evaluate(`${element('browser')}.scrollWidth<=${element('browser')}.clientWidth+1`),true,`dialog ${width}/${theme} does not overflow`);
    assert.equal(await evaluate(`Array.from(${element('browser')}.querySelectorAll('button')).filter(node=>node.checkVisibility()).every(node=>node.getBoundingClientRect().height>=44)`),true,`44px controls ${width}/${theme}`);
    await capture(join(captureDir,`characters-detail-${width}-${theme}.png`));
  }
  await evaluate(`${element('detail-body')}.querySelectorAll('details').forEach(node=>node.open=true)`);
  await capture(join(captureDir,'characters-sources-expanded-1440-light.png'));
  await click('back');
  await command('browsingContext.setViewport',{context,viewport:{width:375,height:1100},devicePixelRatio:1});
  await capture(join(captureDir,'characters-directory-375-light.png'));
  await evaluate(`${element('query')}.focus()`);
  await command('input.performActions',{context,actions:[{type:'key',id:'keyboard',actions:[{type:'keyDown',value:'\uE004'},{type:'keyUp',value:'\uE004'}]}]});
  assert.equal(await evaluate(`${element('browser')}.contains(document.activeElement)`),true);
  await command('input.performActions',{context,actions:[{type:'key',id:'keyboard',actions:[{type:'keyDown',value:'\uE00C'},{type:'keyUp',value:'\uE00C'}]}]});
  await waitFor(`!${element('browser')}.open`); assert.equal(await evaluate(`document.activeElement===${element('browse')}`),true);
  const touch=JSON.parse(await evaluate(`(()=>{${element('browse')}.scrollIntoView({block:'center',behavior:'instant'});const box=${element('browse')}.getBoundingClientRect();return JSON.stringify({x:Math.round(box.left+box.width/2),y:Math.round(box.top+box.height/2)})})()`));
  await command('input.performActions',{context,actions:[{type:'pointer',id:'touch',parameters:{pointerType:'touch'},actions:[{type:'pointerMove',x:touch.x,y:touch.y,origin:'viewport'},{type:'pointerDown',button:0},{type:'pointerUp',button:0}]}]});
  await waitFor(`${element('browser')}.open`);await click('browser-close');
  await control({characters:{count:200,selected:'fixture.role.173'}}); await click('refresh'); await waitFor(`${element('saved')}.textContent.includes('示例角色 173')`);
  await open(); assert.equal(await evaluate(`${element('list')}.children.length`),25); await click('next'); await waitFor(`${element('directory-summary')}.textContent.includes('第 2 页')`);
  await input('query','远页别名173'); await waitFor(`${element('list')}.children.length===1 && ${element('list')}.textContent.includes('173')`);
  assert.match(await evaluate(`${element('saved')}.textContent`),/示例角色 173/); await detail('fixture.role.173');
  await action('编辑此资料'); await profileField('description','保留明确身份边界；此人物动作不代表机器人经历。');
  await control({characters:{conflict:true}}); await click('profile-save'); await waitFor(`${element('browser-message')}.textContent.includes('草稿保留')`);
  assert.match(await evaluate(`${element('profile-form')}.querySelector('[data-character-field="description"]').value`),/明确身份边界/);
  await click('browser-close'); await click('refresh'); await open(); await detail('fixture.role.173'); await action('编辑此资料');
  await control({unknown_next:'character_profile_save'}); await click('profile-save'); await waitFor(`!${element('recover')}.hidden`);
  const beforeRecover=(await writes()).length; await click('profile-save'); assert.equal((await writes()).length,beforeRecover);
  await control({characters:{publication:'pending'}}); await click('recover'); await waitFor(`${element('browser-message')}.textContent.includes('仍待发布')`);
  await control({characters:{publication:'current'}}); await click('recover'); await waitFor(`${element('recover')}.hidden && ${element('detail-body')}.textContent.includes('修订 2')`);
  assert.equal((await writes()).length,beforeRecover);
  await action('停用此资料'); await waitFor(`${element('confirmation')}.textContent.includes('影响 1 条')`);
  await evaluate(`${element('confirmation')}.querySelector('[data-character-confirm]').click()`); await waitFor(`${element('detail-body')}.textContent.includes('已停用') && ${element('confirmation')}.hidden`);
  await click('browser-close'); assert.match(await evaluate(`${element('saved')}.textContent`),/已停用/);
  await evaluate(`${element('enabled')}.checked=false;${element('enabled')}.dispatchEvent(new Event('change'))`); await click('save'); await waitFor(`${element('message')}.textContent.includes('已保存')`);
  const repaired=(await writes()).findLast(row=>row.operation==='character_save'); assert.equal(repaired.payload.character_id,'fixture.role.173'); assert.equal(repaired.payload.expected_revision,7);
  await input('type','asset','change'); await waitFor(`!${element('preview')}.hidden`);
  const preview=await evaluate(`${element('preview')}.src`); await openNotifyPage({evaluate,waitFor},'resources/knowledge'); await openNotifyPage({evaluate,waitFor},'resources/persona');
  await waitFor(`!${element('preview')}.hidden`); assert.notEqual(await evaluate(`${element('preview')}.src`),preview);
  await control({characters:{count:9}}); await click('refresh'); await waitFor(`!${element('add-person')}.disabled`);
  for (const id of ['deepseek.whale','vspo:kurumi_noah','gpt.dragon','gemini.cat']) {
    await click('add-person'); await waitFor(`${element('browser')}.open`); if (await evaluate(`${element('query')}.value!==''`)) await input('query','');
    try { await waitFor(`${element('list')}.children.length===9`); }
    catch (error) {
      await writeFile(join(captureDir,'people-failure.json'),await evaluate(`JSON.stringify({disabled:${element('add-person')}.disabled,open:${element('browser')}.open,type:${element('type')}.value,query:${element('query')}.value,summary:${element('directory-summary')}.textContent,message:${element('browser-message')}.textContent,association:${element('message')}.textContent,access:${element('access')}.textContent})`)); throw error;
    }
    await detail(id); await waitFor(`!${element('choose')}.disabled`); await click('choose'); await waitFor(`!${element('browser')}.open`);
  }
  assert.equal(await evaluate(`${element('depicted')}.children.length`),4); assert.equal(await evaluate(`${element('add-person')}.disabled`),true);
  await evaluate(`const field=${element('depicted')}.querySelector('[data-character-part="region"]');field.value='左侧';field.dispatchEvent(new Event('input',{bubbles:true}))`);
  await click('save'); await waitFor(`${element('message')}.textContent.includes('已保存')`);
  const asset=(await writes()).findLast(row=>row.operation==='character_save'); assert.equal(asset.payload.depicted.length,4); assert.equal(asset.payload.depicted[0].region,'左侧');
  await capture(join(captureDir,'characters-people-375-light.png'));
  await control({characters:{count:0}}); await open();
  await waitFor(`${element('directory-summary')}.textContent.includes('0 条匹配')`); assert.match(await evaluate(`${element('empty')}.textContent`),/没有匹配/);
  await click('browser-close'); await control({characters:{count:9,initialized:false}}); await open(); await click('initialize');
  await waitFor(`${element('confirmation')}.textContent.includes('原有 9 条')`); const beforeInit=(await writes()).length;
  await evaluate(`${element('confirmation')}.querySelector('[data-character-confirm]').click()`); await waitFor(`${element('initialize')}.hidden`); assert.equal((await writes()).length,beforeInit+1);
  await click('browser-close'); await control({read_only:true}); await refreshSettings(); await open(); await detail('gemini.cat');
  assert.equal(await evaluate(`${element('new')}.disabled`),true); assert.equal(await evaluate(`${element('detail-actions')}.querySelector('button').disabled`),true);
  await click('browser-close'); await control({read_only:false}); await refreshSettings();
  await open(); await evaluate("window.characterFetch=window.fetch;window.characterHold=true;window.fetch=async(path,options)=>{const response=await window.characterFetch(path,options);const request=options?.body?JSON.parse(options.body):{};if(request.operation==='character_detail'&&request.payload.id==='gpt.dragon'&&window.characterHold){window.characterHold=false;await new Promise(resolve=>window.characterRelease=resolve);}return response}");
  await evaluate("document.querySelector('[data-character-id=\"gpt.dragon\"]').click()"); await waitFor('Boolean(window.characterRelease)'); await detail('gemini.cat');
  await evaluate('window.characterRelease();window.fetch=window.characterFetch'); await evaluate('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))');
  assert.match(await evaluate(`${element('detail-body')}.textContent`),/gemini.cat/);
  await action('编辑此资料'); await profileField('name','保存节点变化前的草稿'); await control({writer:'jp'}); await refreshSettings();
  assert.equal(await evaluate(`${element('profile-save')}.disabled`),true); assert.equal(await evaluate(`${element('profile-form')}.querySelector('[data-character-field="name"]').value`),'保存节点变化前的草稿');
  assert.equal(await evaluate("document.getElementById('notify-llm-persona-content').value.length"),65536);
  assert.equal(await evaluate("document.getElementById('notify-llm-knowledge-editor-body').value.length"),65536);
  assert.match(await evaluate("document.getElementById('notify-llm-provider-key-hint-p1').textContent"),/已输入新 Key/);
  await click('browser-close'); await open(); await click('back');
  await command('browsingContext.setViewport',{context,viewport:{width:720,height:550},devicePixelRatio:2});
  await evaluate(`${element('browser')}.scrollTop=0`);
  const zoom=JSON.parse(await evaluate("JSON.stringify({method:'200% viewport and DPR emulation',scale:devicePixelRatio,width:innerWidth})"));
  assert.equal(Number(zoom.scale),2,'200% equivalent pixel scale');assert.equal(zoom.width,720);
  assert.equal(await evaluate(`${element('browser')}.scrollWidth<=${element('browser')}.clientWidth+1 && ${element('browser')}.getBoundingClientRect().right<=innerWidth+1`),true);
  await capture(join(captureDir,'characters-200-percent.png'));
  await writeFile(join(captureDir,'characters.json'),JSON.stringify({passed:true,widths:[320,375,768,1440],themes:['dark','light'],counts:[0,9,200],selected:173,page:25,zoom,keyboard:true,touch:true,previewRestored:true,readonly:true,unknownNoReplay:true,conflictDraft:true,writerDraft:true,siblingDrafts:[65536,65536],stagedSecret:true,writes:(await writes()).map(row=>row.operation)},null,2));
}

export async function checkCharacterBaseline({evaluate,waitFor,capture,captureDir}) {
  await openNotifyPage({evaluate,waitFor},'resources/persona');
  await evaluate("document.getElementById('notify-character-panel').open=true");
  await waitFor("document.getElementById('notify-character-character').options.length>0");
  const unboundFallback=await evaluate("document.getElementById('notify-character-character').value");
  await evaluate("document.getElementById('notify-character-type').value='asset';document.getElementById('notify-character-type').dispatchEvent(new Event('change'))");
  await waitFor("!document.getElementById('notify-character-preview').hidden");
  await capture(join(captureDir,'character-before-leave.png'));
  await openNotifyPage({evaluate,waitFor},'resources/knowledge');
  await openNotifyPage({evaluate,waitFor},'resources/persona');
  const previewHidden=await evaluate("document.getElementById('notify-character-preview').hidden");
  assert.equal(previewHidden,true,'existing preview disappears after leave/return');
  assert.equal(unboundFallback,'deepseek.whale','existing unbound persona silently presents first identity');
  await capture(join(captureDir,'character-before-return.png'));
  await writeFile(join(captureDir,'character-baseline.json'),JSON.stringify({unboundFallback,previewHidden},null,2));
}
