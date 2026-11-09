import assert from 'node:assert/strict';
import { join } from 'node:path';
import { writeFile } from 'node:fs/promises';
import { LEARNING_USAGE_FIXTURE_ID, LEARNING_USAGE_FIXTURE_AT } from './learning-fixtures.mjs';
import { openNotifyPage } from './notify-navigation-tools.mjs';
import { checkContentManagement } from './content-checks.mjs';
import { checkCharacterAssociations } from './character-checks.mjs';

export async function checkLearningUsageLink({base,context,command,evaluate,waitFor,capture,captureDir}) {
  await evaluate("document.getElementById('tab-notify').click()");
  await waitFor("Boolean(document.getElementById('notify-llm-provider-edit-p1')) && !document.getElementById('view-notify').inert");
  await openNotifyPage({evaluate,waitFor},'assistants/learning');
  await waitFor("document.querySelectorAll('[data-learning-usage]').length===2 && document.querySelectorAll('.notify-learning-row').length>0");
  await evaluate("document.getElementById('notify-learning-change-lc_change').click()");
  await waitFor("Array.from(document.querySelectorAll('#notify-learning-detail button')).some(button=>button.textContent.startsWith('查看当前内容'))");
  await evaluate("Array.from(document.querySelectorAll('#notify-learning-detail button')).find(button=>button.textContent.startsWith('查看当前内容')).click()");
  await waitFor("Boolean(document.getElementById('notify-content-edit-text'))");
  await evaluate("const draft=document.getElementById('notify-content-edit-text');draft.closest('details').open=true;draft.value='批次跳转前未保存草稿';draft.dispatchEvent(new Event('input'))");
  await openNotifyPage({evaluate,waitFor},'assistants/learning');
  await evaluate("document.querySelector('.notify-learning-batch-details').open=true");
  assert.ok(await evaluate("document.getElementById('notify-learning-batches').textContent.includes('此记录未关联 Token 统计')"));
  assert.equal(await evaluate("Boolean(document.querySelector('[data-learning-batch=lb_legacy_record]'))"),false);
  const writes=async()=>((await(await fetch(`${base}/mock/shared-stats`)).json()).data.calls.filter(row=>row.kind==='write').length);
  const beforeWrites=await writes();const evidence=[];
  for(const record of ['lb_example','lb_public_review_record']){
    await evaluate(`document.querySelector('[data-learning-batch=${record}]').click()`);
    await waitFor("document.getElementById('view-analytics').classList.contains('is-active') && document.getElementById('analytics-usage').getAttribute('aria-busy')==='false' && !document.getElementById('usage-refresh').disabled");
    const response=JSON.parse(await evaluate(`(async()=>{const urls=performance.getEntriesByType('resource');const summaryUrl=urls.findLast(entry=>new URL(entry.name).pathname==='/api/history/ai-usage').name;const requestsUrl=urls.findLast(entry=>new URL(entry.name).pathname==='/api/history/ai-usage/requests').name;return JSON.stringify({summary:(await(await fetch(summaryUrl)).json()).data,requests:(await(await fetch(requestsUrl)).json()).data});})()`));
    for(const data of [response.summary,response.requests]){assert.equal(data.query.batch_id,LEARNING_USAGE_FIXTURE_ID);assert.equal(data.query.from,LEARNING_USAGE_FIXTURE_AT);assert.ok(data.query.to>LEARNING_USAGE_FIXTURE_AT+5400);assert.equal(data.query.display_group,undefined);}
    assert.equal(response.summary.totals.attempts,3);assert.equal(response.summary.totals.total_tokens,23200);assert.equal(response.summary.batch_count,1);
    assert.deepEqual(response.requests.items.map(row=>row.started.attribution.stage).sort(),['external_reconcile','image_facts','local_extract']);
    evidence.push({record,query:response.summary.query,attempts:3,total:23200,batches:1});
    await capture(join(captureDir,`learning-usage-${record}.png`));
    await evaluate("document.getElementById('tab-notify').click()");await waitFor("document.getElementById('view-notify').classList.contains('is-active') && !document.getElementById('view-notify').inert");
    assert.equal(await evaluate("document.getElementById('notify-content-edit-text').value"),'批次跳转前未保存草稿');
  }
  for(const theme of ['dark','light'])for(const width of [375,1440]){await command('browsingContext.setViewport',{context,viewport:{width,height:1100},devicePixelRatio:1});await evaluate(`document.documentElement.classList.toggle('light-theme',${theme==='light'});document.getElementById('notify-learning-batches').scrollIntoView({block:'center'})`);assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'),true);await capture(join(captureDir,`learning-usage-buttons-${width}-${theme}.png`));}
  assert.equal(await writes(),beforeWrites);
  await writeFile(join(captureDir,'learning-usage-link.json'),JSON.stringify({passed:true,canonical:LEARNING_USAGE_FIXTURE_ID,evidence,draftPreserved:true,writes:0},null,2));
}

export async function checkLearning(tools) {
  await checkContentManagement(tools);
  await checkCharacterAssociations(tools);
  const {context,command}=tools;
  await command('browsingContext.setViewport',{context,viewport:{width:1440,height:1100},devicePixelRatio:1});
}

export async function checkLearningHistory({base,context,command,evaluate,waitFor,capture,captureDir}) {
  const calls=async()=>((await(await fetch(`${base}/mock/shared-stats`)).json()).data.calls);
  await fetch(`${base}/mock/shared-control`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({reset:true,writer:'ny',management:{history_review:true}})});
  await command('browsingContext.reload',{context,wait:'complete'});
  await waitFor("document.documentElement.classList.contains('app-ready')");
  await evaluate("window.confirm=()=>true;document.getElementById('tab-notify').click()");
  await waitFor("Boolean(document.getElementById('notify-llm-provider-edit-p1')) && !document.getElementById('view-notify').inert");
  await openNotifyPage({evaluate,waitFor},'assistants/learning');
  await waitFor("document.getElementById('notify-learning-list').children.length===5");
  assert.equal(await evaluate("document.querySelectorAll('#notify-learning-list .notify-learning-row').length"),7);
  assert.equal(await evaluate("document.querySelectorAll('#notify-learning-list .notify-learning-group').length"),1);
  assert.match(await evaluate("document.getElementById('notify-learning-filter-summary').textContent"),/5 组 \/ 7 条变化/);
  assert.equal(await evaluate("document.querySelector('#notify-learning-change-lc_member_note strong').textContent"),'示例观众001');
  assert.match(await evaluate("document.getElementById('notify-learning-change-lc_member_note').textContent"),/周末看合作游戏.*成员备注.*B站弹幕/);
  const screenshots=async name=>{
    for(const theme of ['dark','light'])for(const width of [375,1440]){
      await command('browsingContext.setViewport',{context,viewport:{width,height:1100},devicePixelRatio:1});
      await evaluate(`(()=>{document.documentElement.classList.toggle('light-theme',${theme==='light'});const list=document.getElementById('notify-learning-list');list.scrollIntoView({block:'start',behavior:'instant'});list.scrollTop=list.scrollHeight})()`);
      assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'),true);
      assert.equal(await evaluate("Array.from(document.querySelectorAll('#notify-learning-list button')).filter(node=>node.getClientRects().length).every(node=>node.getBoundingClientRect().height>=44&&node.scrollWidth<=node.clientWidth+1)"),true);
      assert.equal(await evaluate("Array.from(document.querySelectorAll('#notify-learning-list .notify-learning-row')).filter(node=>node.getClientRects().length).every(node=>{const style=getComputedStyle(node);const left=node.getBoundingClientRect().left+parseFloat(style.borderLeftWidth)+parseFloat(style.paddingLeft);return Array.from(node.children).every(child=>Math.abs(child.getBoundingClientRect().left-left)<=1)})"),true,'learning card contents align with the padded left edge');
      await capture(join(captureDir,`${name}-${width}-${theme}.png`));
    }
  };
  await screenshots('learning-history-groups');
  await evaluate("document.querySelector('.notify-learning-group-summary').click();document.getElementById('notify-learning-change-lc_projection_pending').click()");
  await waitFor("document.getElementById('notify-learning-detail').textContent.includes('当前修订 2')");
  assert.match(await evaluate("document.getElementById('notify-learning-change-lc_projection_pending').textContent"),/当时：待核对 → 当前：已撤销/);
  assert.match(await evaluate("document.getElementById('notify-learning-change-lc_projection_retired').textContent"),/当次：待核对 → 已撤销/);
  assert.match(await evaluate("document.getElementById('notify-learning-detail').textContent"),/B站弹幕/);
  await evaluate("document.querySelector('[data-learning-select=lc_projection_pending]').click();document.getElementById('notify-learning-clear-selected').click()");
  await waitFor("!document.getElementById('notify-learning-clear-preview').hidden");
  assert.match(await evaluate("document.getElementById('notify-learning-clear-preview').textContent"),/包含 1 条/);
  assert.equal((await calls()).filter(call=>call.operation==='learning_history_clear').length,0);
  await evaluate("Array.from(document.querySelectorAll('#notify-learning-clear-preview button')).find(node=>node.textContent==='取消').click()");
  await screenshots('learning-history-expanded');
  await evaluate("document.getElementById('notify-learning-change-lc_projection_reviewed').click()");
  await waitFor("document.querySelector('[data-learning-mutation=review]')?.disabled===false");
  await evaluate("document.querySelector('[data-learning-mutation=review]').click()");
  await waitFor("document.getElementById('notify-learning-message').textContent.includes('已标为看过')");
  const reviewed=(await calls()).filter(call=>call.operation==='learning_change_review');
  assert.equal(reviewed.length,1);assert.equal(reviewed[0].payload.change_id,'lc_projection_reviewed');
  await evaluate("document.querySelector('[data-learning-mutation=revert]').click()");
  await waitFor("document.getElementById('notify-learning-message').textContent.includes('已保存新的修订')");
  const reverted=(await calls()).filter(call=>call.operation==='learning_change_revert');
  assert.equal(reverted.length,1);assert.equal(reverted[0].payload.request.change_id,'lc_projection_reviewed');assert.equal(reverted[0].payload.request.expected_revision,1);
  await evaluate("document.getElementById('notify-learning-change-lc_member_note').click()");
  await waitFor("document.querySelector('#notify-learning-detail h4')?.textContent==='示例观众001'");
  assert.match(await evaluate("document.getElementById('notify-learning-detail').textContent"),/历史主题：Bili观众/);
  await evaluate("Array.from(document.querySelectorAll('#notify-learning-detail button')).find(node=>node.textContent.startsWith('查看当前内容')).click()");
  await waitFor("Boolean(document.getElementById('notify-content-edit-text'))");
  assert.equal(await evaluate("document.querySelector('#notify-content-detail h3').textContent"),'示例观众001');
  await evaluate("const editor=document.getElementById('notify-content-edit-text');editor.closest('details').open=true;editor.value='保留这份未保存的成员备注';editor.dispatchEvent(new Event('input',{bubbles:true}))");
  await openNotifyPage({evaluate,waitFor},'assistants/learning');
  await evaluate("document.getElementById('notify-learning-refresh').click()");
  await waitFor("document.getElementById('notify-learning-filter-summary').textContent.includes('5 组 / 7 条变化')");
  assert.equal(await evaluate("document.getElementById('notify-content-edit-text').value"),'保留这份未保存的成员备注');
  await writeFile(join(captureDir,'learning-history.json'),JSON.stringify({passed:true,changes:7,groups:5,projectionChanges:3,memberName:true,sourceLabel:true,historicalState:true,selectedClearPreview:1,reviewedChange:reviewed[0].payload.change_id,revertedChange:reverted[0].payload.request.change_id,originalRevision:1,draftPreserved:true},null,2));
}
