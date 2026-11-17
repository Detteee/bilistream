import assert from 'node:assert/strict';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { openNotifyPage, refreshNotifyFromEvent } from './notify-navigation-tools.mjs';

export async function checkQqMemoryAdministrators({base,context,command,evaluate,waitFor,capture,captureDir}) {
  const element=id=>`document.getElementById(${JSON.stringify(id)})`;
  const input=async(id,value)=>evaluate(`${element(id)}.value=${JSON.stringify(value)};${element(id)}.dispatchEvent(new Event('input',{bubbles:true}))`);
  const select=async(id,value)=>evaluate(`${element(id)}.value=${JSON.stringify(value)};${element(id)}.dispatchEvent(new Event('change',{bubbles:true}))`);
  const control=async(path,body)=>assert.ok((await fetch(`${base}${path}`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)})).ok);
  const writes=async()=>(await(await fetch(`${base}/mock/writes`)).json());
  const adminWrites=async()=>(await writes()).filter(call=>call.path==='/api/notify/llm/administrators');
  const reload=async()=>{
    await command('browsingContext.reload',{context,wait:'complete'});
    await waitFor("document.documentElement.classList.contains('app-ready')");
    await openNotifyPage({evaluate,waitFor},'assistants/memory');
    await waitFor(`${element('notify-llm-management-text')}.textContent.includes('可在本页编辑')`);
    await waitFor("document.querySelector('.notify-member-directory').checkVisibility()");
  };
  const screenshots=async(prefix,target)=>{
    for(const width of [320,375,768,1440])for(const theme of ['dark','light']){
      await command('browsingContext.setViewport',{context,viewport:{width,height:1100},devicePixelRatio:1});
      await evaluate(`document.documentElement.classList.toggle('light-theme',${theme==='light'});
        {
          const target=${element(target)};
          const heading=target.id==='notify-learning-admin-panel'?target.closest('section').querySelector('h3'):target;
          const stickyHeight=[...document.querySelectorAll('.appbar,.tabbar')].reduce((height,node)=>height+node.getBoundingClientRect().height,0);
          window.scrollTo({top:Math.max(0,window.scrollY+heading.getBoundingClientRect().top-stickyHeight-16),behavior:'instant'});
        }`);
      assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'),true,`${prefix} ${width} ${theme} has no outer overflow`);
      assert.equal(await evaluate(`(()=>{
        const target=${element(target)};
        const heading=target.id==='notify-learning-admin-panel'?target.closest('section').querySelector('h3'):target;
        const stickyHeight=[...document.querySelectorAll('.appbar,.tabbar')].reduce((height,node)=>height+node.getBoundingClientRect().height,0);
        return heading.getBoundingClientRect().top>=stickyHeight-1;
      })()`),true,`${prefix} heading clears the actual sticky header and tabs`);
      await capture(join(captureDir,`${prefix}-${width}-${theme}.png`));
      if(prefix==='trusted-administrators'&&[375,1440].includes(width)){
        await evaluate("window.scrollTo({top:0,behavior:'instant'})");
        const full=await command('browsingContext.captureScreenshot',{context,origin:'document'});
        await writeFile(join(captureDir,`${prefix}-page-${width}-${theme}.png`),Buffer.from(full.data,'base64'));
      }
    }
  };
  await fetch(`${base}/mock/notify-mode?mode=bot-takeover`);
  await control('/mock/qq-memory',{names_only:true});await reload();
  assert.equal(await evaluate(`${element('notify-llm-memory-summary')}.textContent`),'称呼记录 6 份 · 人工备注 0 条');
  assert.equal(await evaluate("document.querySelectorAll('.notify-llm-memory-list-item').length"),0);
  assert.equal(await evaluate(`${element('notify-llm-memory-show-all')}.checkVisibility()`),true);
  await evaluate(`${element('notify-llm-memory-show-all')}.click()`);
  assert.equal(await evaluate("document.querySelectorAll('.notify-llm-memory-list-item').length"),6);
  assert.equal(await evaluate(`${element('notify-llm-memory-groups')}.textContent.includes('暂无备注')`),false);

  await control('/mock/qq-memory',{});await reload();
  await waitFor("document.querySelectorAll('.notify-llm-memory-list-item').length===25");
  assert.match(await evaluate(`${element('notify-llm-memory-page-label')}.textContent`),/200 条匹配.*1 \/ 8 页/);
  assert.equal(await evaluate("document.querySelectorAll('#notify-llm-memory-detail .notify-llm-memory-row').length"),1);
  await evaluate("document.querySelector('#notify-llm-memory-detail details').open=true");
  await input('notify-llm-member-name-1%3Amember-1','待保存的称呼示例');
  const beforeBrowse=(await writes()).length;
  await evaluate(`${element('notify-llm-memory-page-next')}.click()`);
  assert.match(await evaluate(`${element('notify-llm-memory-page-label')}.textContent`),/2 \/ 8 页/);
  await evaluate(`${element('notify-llm-memory-page-prev')}.click()`);
  assert.equal(await evaluate(`${element('notify-llm-member-name-1%3Amember-1')}.value`),'待保存的称呼示例');
  await input('notify-llm-memory-search','示例成员 200');
  assert.equal(await evaluate("document.querySelectorAll('.notify-llm-memory-list-item').length"),1);
  assert.match(await evaluate(`${element('notify-llm-memory-groups')}.textContent`),/示例成员 200/);
  await input('notify-llm-memory-search','');
  assert.equal(await evaluate(`${element('notify-llm-member-name-1%3Amember-1')}.value`),'待保存的称呼示例');
  assert.equal((await writes()).length,beforeBrowse,'local QQ filters and pages make no writes');
  await screenshots('qq-memory','notify-llm-memory-summary');
  await evaluate("document.querySelector('#notify-llm-memory-detail .notify-llm-member-name-save').click()");
  await waitFor("document.querySelector('#notify-llm-memory-detail .notify-llm-member-name-save').disabled===false");
  const nameWrites=(await writes()).filter(call=>call.path==='/api/notify/llm/members/name');
  assert.deepEqual(nameWrites.at(-1).patch,{local_id:1,key:'member-1',name:'待保存的称呼示例',expected_revision:1});
  assert.equal(await evaluate(`${element('notify-llm-member-name-1%3Amember-1')}.value`),'待保存的称呼示例');

  await openNotifyPage({evaluate,waitFor},'resources/persona');
  await evaluate(`${element('notify-learning-admin-panel')}.open=true`);
  await waitFor("document.querySelectorAll('#notify-learning-admin-list > li').length===3");
  const list=await evaluate(`JSON.stringify([...${element('notify-learning-admin-list')}.children].map(row=>row.textContent))`);
  assert.match(JSON.parse(list)[0],/QQ群 1/);assert.match(JSON.parse(list)[1],/QQ群 2/);assert.match(JSON.parse(list)[2],/原授权范围已不可识别/);
  await select('notify-learning-admin-scope',`qq:1:${'a'.repeat(64)}`);
  await waitFor(`${element('notify-learning-admin-candidate')}.options.length===3`);
  await select('notify-learning-admin-candidate',`ac_${'4'.repeat(64)}`);
  await input('notify-learning-admin-label','');
  const beforeInvalidLabel=(await adminWrites()).length;
  await evaluate(`${element('notify-learning-admin-save')}.click()`);
  await waitFor(`${element('notify-learning-admin-message')}.textContent.includes('请填写备注名')`);
  assert.equal(await evaluate(`document.activeElement===${element('notify-learning-admin-label')}`),true);
  assert.equal((await adminWrites()).length,beforeInvalidLabel);
  await input('notify-learning-admin-label','示例值班管理员');
  await screenshots('trusted-administrators','notify-learning-admin-panel');
  const beforeReadonly=(await adminWrites()).length;
  await fetch(`${base}/mock/notify-mode?mode=bot-not-owner`);await refreshNotifyFromEvent({base,evaluate,waitFor});
  await waitFor("document.querySelector('#notify-learning-admin-list button').disabled");
  await evaluate("document.querySelector('#notify-learning-admin-list button').click()");
  assert.equal((await adminWrites()).length,beforeReadonly);
  await fetch(`${base}/mock/notify-mode?mode=bot-takeover`);await refreshNotifyFromEvent({base,evaluate,waitFor});
  await waitFor("!document.querySelector('#notify-learning-admin-list button').disabled");
  await input('notify-llm-pins','管理员操作期间保留的共用草稿');
  await evaluate("window.confirm=()=>true;document.querySelectorAll('#notify-learning-admin-list button')[2].click()");
  await waitFor("document.querySelectorAll('#notify-learning-admin-list > li').length===2&&!document.getElementById('notify-learning-admin-reload').disabled");
  const revoked=(await adminWrites()).at(-1);
  assert.equal(revoked.method,'DELETE');assert.equal(revoked.patch.id,`ag_${'3'.repeat(64)}`);
  assert.equal(Object.hasOwn(revoked.patch,'actor'),false);
  assert.equal(await evaluate(`${element('notify-llm-pins')}.value`),'管理员操作期间保留的共用草稿');

  await evaluate(`${element('notify-learning-admin-manual')}.open=true;${element('notify-learning-admin-manual')}.dispatchEvent(new Event('toggle'))`);
  assert.match(await evaluate(`${element('notify-learning-admin-help')}.textContent`),/member_openid/);
  await input('notify-learning-admin-actor','GroupMemberOpenid123');
  await control('/mock/qq-admin-control',{binding:'d'.repeat(64)});
  await evaluate(`${element('notify-learning-admin-save')}.click()`);
  await waitFor(`${element('notify-learning-admin-message')}.textContent.includes('范围已变化')`);
  await evaluate(`${element('notify-learning-admin-reload')}.click()`);
  await waitFor(`${element('notify-learning-admin-message')}.textContent.includes('已重新读取')`);
  assert.equal(await evaluate(`${element('notify-learning-admin-save')}.disabled`),true);
  assert.equal(await evaluate(`${element('notify-learning-admin-actor')}.value`),'GroupMemberOpenid123');
  assert.equal(await evaluate(`${element('notify-learning-admin-scope')}.value`),`qq:1:${'a'.repeat(64)}`);
  await select('notify-learning-admin-scope',`qq:1:${'d'.repeat(64)}`);
  await waitFor(`${element('notify-learning-admin-candidate')}.options.length===3`);
  await select('notify-learning-admin-candidate',`ac_${'4'.repeat(64)}`);
  await input('notify-learning-admin-label','示例值班管理员');
  await control('/mock/qq-admin-control',{unknown:true});
  await evaluate(`${element('notify-learning-admin-save')}.click()`);
  await waitFor(`${element('notify-learning-admin-message')}.textContent.includes('结果待确认')`);
  const beforeReadback=(await adminWrites()).length;
  await evaluate(`${element('notify-learning-admin-save')}.click();document.querySelector('#notify-learning-admin-list button').click()`);
  assert.equal((await adminWrites()).length,beforeReadback);
  await evaluate(`${element('notify-learning-admin-reload')}.click()`);
  await waitFor(`${element('notify-learning-admin-message')}.textContent.includes('核对本次操作结果')`);
  assert.equal((await adminWrites()).length,beforeReadback);
  assert.equal(await evaluate(`${element('notify-llm-pins')}.value`),'管理员操作期间保留的共用草稿');
  const added=(await adminWrites()).at(-1);
  assert.equal(added.patch.expected_binding,'d'.repeat(64));
  await writeFile(join(captureDir,'qq-admin.json'),JSON.stringify({passed:true,nicknameOnly:6,boundedMembers:200,pageLimit:25,nameCas:nameWrites.at(-1).patch.expected_revision,revokedId:revoked.patch.id,unknownReplayWrites:0,commonDraftPreserved:true,widths:[320,375,768,1440],themes:['dark','light']},null,2));
  console.log('Compiled QQ memory and trusted administrators: bounded browsing, name CAS, scope labels, historical exact-grant revocation, stale binding and unknown-result readback passed.');
}
