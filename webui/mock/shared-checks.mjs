import assert from 'node:assert/strict';
import { join } from 'node:path';
import { writeFile } from 'node:fs/promises';
import { openNotifyPage } from './notify-navigation-tools.mjs';

export async function checkSharedSettings({base,context,command,evaluate,waitFor,capture,captureDir}) {
  const element=id=>`document.getElementById(${JSON.stringify(id)})`;
  const input=async(id,value)=>evaluate(`${element(id)}.value=${JSON.stringify(value)};${element(id)}.dispatchEvent(new Event('input',{bubbles:true}))`);
  const select=async(id,value)=>evaluate(`${element(id)}.value=${JSON.stringify(value)};${element(id)}.dispatchEvent(new Event('change',{bubbles:true}))`);
  const control=async body=>(await(await fetch(`${base}/mock/shared-control`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)})).json()).data;
  const snapshot=async()=>(await(await fetch(`${base}/mock/shared-stats`)).json()).data;
  const writes=state=>state.calls.filter(call=>call.kind==='write');
  const refresh=async()=>{
    const count=(await snapshot()).calls.filter(call=>call.operation==='settings').length;
    await evaluate(`${element('notify-refresh-btn')}.click()`);
    await waitFor(`(async()=>{const value=await(await fetch('/mock/shared-stats')).json();return value.data.calls.filter(call=>call.operation==='settings').length>${count}&&!document.getElementById('notify-refresh-btn').disabled})()`);
    await evaluate('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))');
  };
  const page=async name=>openNotifyPage({evaluate,waitFor},name);
  await fetch(`${base}/mock/notify-mode?mode=bot-takeover`);
  const initial=await control({reset:true,writer:'ny'});
  assert.equal(initial.local_revision,1);assert.equal(initial.writer_revision,51);
  await command('browsingContext.reload',{context,wait:'complete'});
  await waitFor("document.documentElement.classList.contains('app-ready')");
  await page('resources/persona');
  await waitFor(`${element('notify-llm-management-text')}.textContent.includes('本页')&&!${element('notify-llm-pins')}.readOnly`);
  assert.equal(await evaluate(`${element('notify-llm-management-link')}.hidden`),true);
  await input('notify-llm-pins','CA 页面保存的共用规则');
  await evaluate(`${element('notify-llm-save-config')}.click()`);
  await waitFor(`${element('notify-llm-save-config')}.disabled&&${element('notify-llm-save-reason')}.textContent.includes('没有未保存')`);
  let state=await snapshot();
  assert.equal(state.writer.revision,52);assert.equal(state.local.revision,1);
  assert.deepEqual(state.writer.config.llm.pins,['CA 页面保存的共用规则']);
  assert.deepEqual(writes(state).at(-1).binding,initial.binding);
  assert.equal(writes(state).at(-1).payload.expected_revision,51);

  await input('notify-llm-pins','响应丢失但已保存的规则');
  await control({loss_next:'config'});
  const beforeLoss=writes(await snapshot()).length;
  await evaluate(`${element('notify-llm-save-config')}.click()`);
  await waitFor(`${element('notify-llm-save-reason')}.textContent.includes('待核对')`);
  await evaluate(`${element('notify-llm-save-config')}.click()`);
  assert.equal(writes(await snapshot()).length,beforeLoss+1);
  await refresh();
  await waitFor(`${element('notify-llm-save-reason')}.textContent.includes('没有未保存')`);
  assert.equal(writes(await snapshot()).length,beforeLoss+1);
  assert.equal(await evaluate(`${element('notify-llm-pins')}.value`),'响应丢失但已保存的规则');

  await input('notify-llm-pins','跨保存节点保留的草稿');
  const previous=await snapshot();
  const switched=await control({writer:'jp'});
  assert.equal(switched.writer_revision,previous.writer.revision);
  await refresh();
  assert.equal(await evaluate(`${element('notify-llm-pins')}.value`),'跨保存节点保留的草稿');
  await waitFor(`${element('notify-llm-save-reason')}.textContent.includes('保存前需确认')`);
  await evaluate(`window.confirm=()=>false;${element('notify-llm-save-config')}.click()`);
  assert.equal(writes(await snapshot()).length,writes(previous).length);
  await evaluate(`window.confirm=()=>true;${element('notify-llm-save-config')}.click()`);
  await waitFor(`${element('notify-llm-save-reason')}.textContent.includes('没有未保存')`);
  state=await snapshot();
  assert.deepEqual(writes(state).at(-1).binding,switched.binding);
  assert.deepEqual(state.writer.config.llm.pins,['跨保存节点保留的草稿']);

  await page('resources/models');
  await evaluate(`${element('notify-llm-provider-edit-p1')}.click()`);
  await input('notify-llm-provider-name-p1','远端保存的模型服务');
  await evaluate(`${element('notify-llm-provider-save-p1')}.click()`);
  await waitFor(`${element('notify-llm-provider-result')}.textContent.includes('已保存')`);
  state=await snapshot();
  assert.equal(state.writer.llm.providers[0].name,'远端保存的模型服务');
  assert.equal(state.local.llm.providers[0].name,'DeepSeek 官方');

  await page('resources/persona');
  await evaluate(`${element('notify-learning-admin-panel')}.open=true`);
  await waitFor(`!${element('notify-learning-admin-reload')}.disabled&&${element('notify-learning-admin-scope')}.options.length>1`);
  await select('notify-learning-admin-scope',`qq:1:${'a'.repeat(64)}`);
  await waitFor(`${element('notify-learning-admin-candidate')}.options.length===3`);
  await select('notify-learning-admin-candidate',`ac_${'4'.repeat(64)}`);
  await input('notify-learning-admin-label','跨节点管理员');
  await evaluate(`${element('notify-learning-admin-save')}.click()`);
  await waitFor(`${element('notify-learning-admin-list')}.textContent.includes('跨节点管理员')`);
  const adminWrite=writes(await snapshot()).findLast(call=>call.operation==='administrator_save');
  assert.deepEqual(adminWrite.binding,switched.binding);
  assert.equal(adminWrite.payload.expected_binding,'a'.repeat(64));
  assert.equal(adminWrite.payload.candidate_id,`ac_${'4'.repeat(64)}`);
  assert.equal(Object.hasOwn(adminWrite.payload,'actor'),false);

  await page('resources/knowledge');
  await evaluate(`${element('notify-llm-knowledge-new')}.click()`);
  await input('notify-llm-knowledge-editor-filename','任意节点.md');
  await input('notify-llm-knowledge-editor-body','这是从 CA 管理页提交到共用保存节点的文档。');
  await evaluate(`${element('notify-llm-knowledge-editor-save')}.click()`);
  await waitFor(`${element('notify-llm-knowledge-editor-result')}.textContent.includes('已保存')`);
  state=await snapshot();
  assert.ok(state.writer.llm.knowledge.some(item=>item.filename==='任意节点.md'));
  assert.ok(!state.local.llm.knowledge.some(item=>item.filename==='任意节点.md'));
  await input('notify-llm-knowledge-editor-body','K'.repeat(65536));
  const knowledgeBefore=writes(state).length;
  await control({loss_next:'knowledge_save'});
  await evaluate(`${element('notify-llm-knowledge-editor-save')}.click()`);
  await waitFor(`${element('notify-llm-knowledge-editor-body')}.readOnly`);
  const moved=await control({writer:'ny'});await refresh();
  await evaluate(`${element('notify-llm-knowledge-editor-reload')}.click()`);
  await waitFor(`!${element('notify-llm-knowledge-editor-end-wait')}.hidden`);
  assert.equal(await evaluate(`${element('notify-llm-knowledge-editor-body')}.value.length`),65536);
  assert.equal(writes(await snapshot()).length,knowledgeBefore+1);
  await evaluate(`${element('notify-llm-knowledge-editor-end-wait')}.click()`);
  assert.equal(await evaluate(`${element('notify-llm-knowledge-editor-body')}.value.length`),65536);
  await evaluate(`${element('notify-llm-knowledge-editor-reload')}.click()`);
  await waitFor(`${element('notify-llm-knowledge-editor-result')}.textContent.includes('已重新读取')`);
  assert.equal(writes(await snapshot()).length,knowledgeBefore+1);

  await evaluate(`${element('notify-llm-knowledge-new')}.click()`);
  await input('notify-llm-knowledge-editor-filename','未确认的新建.md');
  await input('notify-llm-knowledge-editor-body','未确认创建保留的内容');
  await control({absent_next:'knowledge_create'});
  const beforeAmbiguous=writes(await snapshot()).length;
  await evaluate(`${element('notify-llm-knowledge-editor-save')}.click()`);
  await waitFor(`${element('notify-llm-knowledge-editor-body')}.readOnly`);
  await evaluate(`${element('notify-llm-knowledge-editor-reload')}.click()`);
  await waitFor(`!${element('notify-llm-knowledge-editor-end-wait')}.hidden`);
  await evaluate(`${element('notify-llm-knowledge-editor-end-wait')}.click()`);
  assert.equal(await evaluate(`${element('notify-llm-knowledge-editor-save')}.disabled`),true);
  await evaluate(`${element('notify-llm-knowledge-editor-save')}.click()`);
  assert.equal(writes(await snapshot()).length,beforeAmbiguous+1);
  await evaluate(`window.confirm=()=>false;${element('notify-llm-knowledge-editor-create-new')}.click()`);
  assert.equal(await evaluate(`${element('notify-llm-knowledge-editor-save')}.disabled`),true);
  await evaluate(`window.confirm=()=>true;${element('notify-llm-knowledge-editor-create-new')}.click()`);
  assert.equal(writes(await snapshot()).length,beforeAmbiguous+1);
  await evaluate(`${element('notify-llm-knowledge-editor-save')}.click()`);
  await waitFor(`${element('notify-llm-knowledge-editor-result')}.textContent.includes('已保存')`);
  assert.equal(writes(await snapshot()).length,beforeAmbiguous+2);
  const afterCreation=writes(await snapshot()).length;

  await page('resources/models');
  await evaluate(`${element('notify-llm-provider-edit-p1')}.click()`);
  await input('notify-llm-provider-key-p1','synthetic-unsaved-key');
  await input('notify-llm-provider-name-p1','尚未保存的提供商草稿');
  await page('resources/persona');
  await evaluate("document.querySelector('.notify-llm-persona-edit').click()");
  await input('notify-llm-persona-content','P'.repeat(65536));
  await control({writer:'jp'});await refresh();
  assert.equal(await evaluate(`${element('notify-llm-persona-content')}.value.length`),65536);
  await page('resources/models');
  assert.match(await evaluate(`${element('notify-llm-provider-key-hint-p1')}.textContent`),/已输入新 Key/);
  assert.equal(await evaluate(`${element('notify-llm-provider-name-p1')}.value`),'尚未保存的提供商草稿');
  assert.equal(writes(await snapshot()).length,afterCreation);
  await evaluate(`${element('notify-llm-provider-save-p1')}.click()`);
  await waitFor(`${element('notify-llm-provider-result')}.textContent.includes('已保存')`);
  const preservedSecret=writes(await snapshot()).at(-1);
  assert.equal(preservedSecret.operation,'providers');
  assert.equal(preservedSecret.payload.providers[0].api_key,'synthetic-unsaved-key');
  assert.equal(await evaluate(`${element('notify-llm-persona-content')}.value.length`),65536);

  await page('resources/knowledge');
  await evaluate(`${element('notify-llm-packs-install-panel')}.open=true`);
  await input('notify-llm-packs-install-url','https://example.com/local-only.zip');
  await evaluate(`${element('notify-llm-packs-install-submit')}.click()`);
  await waitFor(`${element('notify-llm-packs-install-result')}.textContent.includes('已安装到本机')`);
  const resources=await snapshot();
  assert.ok(resources.local.llm.packs.packs.some(pack=>pack.id==='demo-pack-2'));
  assert.ok(!resources.writer.llm.packs.packs.some(pack=>pack.id==='demo-pack-2'));
  assert.equal(await evaluate(`[...${element('notify-llm-knowledge-import-pack')}.options].some(option=>option.value==='demo-pack-2')`),false);
  assert.equal(await evaluate(`${element('notify-llm-persona-content')}.value.length`),65536);
  await page('resources/models');

  await waitFor("document.querySelectorAll('#toast-region .notification').length===0");
  for(const width of [375,1440])for(const theme of ['dark','light']){
    await command('browsingContext.setViewport',{context,viewport:{width,height:1100},devicePixelRatio:1});
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme==='light'});window.scrollTo({top:0,behavior:'instant'})`);
    assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'),true);
    await capture(join(captureDir,`shared-models-${width}-${theme}.png`));
  }
  const final=await snapshot();
  assert.equal(final.local.revision,1);
  await writeFile(join(captureDir,'shared-settings.json'),JSON.stringify({passed:true,localRevision:1,initialWriterRevision:51,finalWriterRevision:final.writer.revision,
    operations:writes(final).map(call=>call.operation),lossReplayWrites:0,equalRevisionWriterMove:true,explicitRebase:true,knowledgePendingMovedRecovery:true,
    secretDraftPreserved:true,personaDraftChars:65536,knowledgeDraftChars:65536,unknownNewCreationRequiresDistinctIntent:true,localPackInstallSeparated:true,writerPackImportCatalog:true,originalBinding:initial.binding,newBinding:moved.binding,
    widths:[375,1440],themes:['dark','light']},null,2));
  console.log('Any-node shared settings: writer CAS, remote configuration/provider/admin/knowledge writes, truncated response recovery, equal revision owner change and retained drafts passed.');
}
