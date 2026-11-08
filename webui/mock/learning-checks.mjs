import assert from 'node:assert/strict';
import { join } from 'node:path';
import { writeFile } from 'node:fs/promises';
import { LEARNING_USAGE_FIXTURE_ID, LEARNING_USAGE_FIXTURE_AT } from './learning-fixtures.mjs';
import { openNotifyPage } from './notify-navigation-tools.mjs';
import { checkContentManagement } from './content-checks.mjs';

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
  const {base,context,command,evaluate,waitFor}=tools;
  await openNotifyPage({evaluate,waitFor},'resources/persona');
  await evaluate("document.getElementById('notify-character-panel').open=true");
  await waitFor("document.getElementById('notify-character-character').options.length===2");
  await evaluate("document.getElementById('notify-character-character').value='vspo.noah';document.getElementById('notify-character-character').dispatchEvent(new Event('change'));document.getElementById('notify-character-save').click()");
  await waitFor("document.getElementById('notify-character-message').textContent.includes('已保存')");
  await evaluate("document.getElementById('notify-character-type').value='asset';document.getElementById('notify-character-type').dispatchEvent(new Event('change'));document.getElementById('notify-character-depicted').value='deepseek.whale | 左侧 | 动作施事\\nvspo.noah | 右侧 | 被指对象';document.getElementById('notify-character-depicted').dispatchEvent(new Event('input'));document.getElementById('notify-character-reference').checked=true;document.getElementById('notify-character-reference').dispatchEvent(new Event('change'))");
  await fetch(`${base}/mock/learning-control`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({character_conflict:true})});
  await evaluate("document.getElementById('notify-character-save').click()");await waitFor("document.getElementById('notify-character-message').textContent.includes('草稿保留')");
  assert.ok(await evaluate("document.getElementById('notify-character-depicted').value.includes('vspo.noah')"));
  const calls=(await(await fetch(`${base}/mock/learning-stats`)).json()).data.filter(call=>call.method==='PUT'&&call.path.endsWith('/characters'));
  assert.equal(calls.length,2);assert.equal(calls[0].body.type,'persona');assert.equal(calls[1].body.type,'asset');assert.equal(calls[1].body.depicted.length,2);
  assert.equal(calls[0].body.operation_epoch,1);assert.equal(calls[1].body.operation_epoch,1);
  await command('browsingContext.setViewport',{context,viewport:{width:1440,height:1100},devicePixelRatio:1});
}
