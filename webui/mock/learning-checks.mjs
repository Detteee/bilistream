import assert from 'node:assert/strict';
import { join } from 'node:path';
import { writeFile } from 'node:fs/promises';
import { LEARNING_USAGE_FIXTURE_ID, LEARNING_USAGE_FIXTURE_AT } from './learning-fixtures.mjs';

export async function checkLearningUsageLink({base,context,command,evaluate,waitFor,capture,captureDir}) {
  await evaluate("document.getElementById('tab-notify').click()");
  await waitFor("Boolean(document.getElementById('notify-llm-provider-edit-p1')) && !document.getElementById('view-notify').inert");
  await evaluate("document.getElementById('notify-llm-tab-memory').click();document.getElementById('notify-learning-panel').open=true;document.getElementById('notify-learning-refresh').click()");
  await waitFor("document.querySelectorAll('[data-learning-usage]').length===2 && document.querySelectorAll('.notify-learning-row').length===1");
  await evaluate("document.querySelector('.notify-learning-row').click()");
  await waitFor("Boolean(document.querySelector('[aria-label=当前学习内容]'))");
  await evaluate("const draft=document.querySelector('[aria-label=当前学习内容]');draft.value='批次跳转前未保存草稿';draft.dispatchEvent(new Event('input'))");
  assert.ok(await evaluate("document.getElementById('notify-learning-batches').textContent.includes('此记录未关联 Token 统计')"));
  assert.equal(await evaluate("Boolean(document.querySelector('[data-learning-batch=lb_legacy_record]'))"),false);
  assert.equal(await evaluate("document.querySelector('[data-learning-batch=lb_example]').disabled"),false);
  const beforeWrites=(await(await fetch(`${base}/mock/learning-stats`)).json()).data.filter(row=>row.method!=='GET').length;
  const evidence=[];
  for(const record of ['lb_example','lb_public_review_record']){
    await evaluate(`document.querySelector('[data-learning-batch=${record}]').click()`);
    await waitFor("document.getElementById('view-analytics').classList.contains('is-active') && document.getElementById('analytics-usage').getAttribute('aria-busy')==='false' && !document.getElementById('usage-refresh').disabled");
    const response=JSON.parse(await evaluate(`(async()=>{
      const urls=performance.getEntriesByType('resource');
      const summaryUrl=urls.findLast(entry=>new URL(entry.name).pathname==='/api/history/ai-usage').name;
      const requestsUrl=urls.findLast(entry=>new URL(entry.name).pathname==='/api/history/ai-usage/requests').name;
      return JSON.stringify({summary:(await(await fetch(summaryUrl)).json()).data,requests:(await(await fetch(requestsUrl)).json()).data});
    })()`));
    for(const data of [response.summary,response.requests]){
      assert.equal(data.query.batch_id,LEARNING_USAGE_FIXTURE_ID);
      assert.equal(data.query.from,LEARNING_USAGE_FIXTURE_AT);
      assert.ok(data.query.to>LEARNING_USAGE_FIXTURE_AT+5400);
      assert.equal(data.query.display_group,undefined);
    }
    assert.equal(response.summary.totals.attempts,3);
    assert.equal(response.summary.totals.total_tokens,23200);
    assert.equal(response.summary.batch_count,1);
    assert.deepEqual(response.requests.items.map(row=>row.started.attribution.stage).sort(),['external_reconcile','image_facts','local_extract']);
    assert.equal(await evaluate("document.querySelectorAll('#usage-request-rows tbody tr').length"),3);
    evidence.push({record,query:response.summary.query,attempts:response.summary.totals.attempts,total:response.summary.totals.total_tokens,batches:response.summary.batch_count,stages:response.requests.items.map(row=>row.started.attribution.stage)});
    await capture(join(captureDir,`learning-usage-${record}.png`));
    await evaluate("document.getElementById('tab-notify').click()");
    await waitFor("document.getElementById('view-notify').classList.contains('is-active') && !document.getElementById('view-notify').inert");
    assert.equal(await evaluate("document.querySelector('[aria-label=当前学习内容]').value"),'批次跳转前未保存草稿');
  }
  for(const theme of ['dark','light'])for(const width of [375,1440]){
    await command('browsingContext.setViewport',{context,viewport:{width,height:1100},devicePixelRatio:1});
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme==='light'});document.getElementById('notify-learning-batches').scrollIntoView({block:'center'})`);
    assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'),true);
    await capture(join(captureDir,`learning-usage-buttons-${width}-${theme}.png`));
  }
  const afterWrites=(await(await fetch(`${base}/mock/learning-stats`)).json()).data.filter(row=>row.method!=='GET').length;
  assert.equal(afterWrites,beforeWrites,'reading usage cannot save a learning draft');
  await writeFile(join(captureDir,'learning-usage-link.json'),JSON.stringify({passed:true,canonical:LEARNING_USAGE_FIXTURE_ID,evidence,draftPreserved:true,writes:afterWrites-beforeWrites},null,2));
  console.log('Learning batch buttons: persisted canonical ID, local+vision+review stages, one shared batch count, legacy no-link and draft retention passed.');
}

export async function checkLearning({base,context,command,evaluate,waitFor,capture,captureDir}) {
  await fetch(`${base}/mock/notify-mode?mode=bot-takeover`);
  await command('browsingContext.reload',{context,wait:'complete'});
  await waitFor("document.documentElement.classList.contains('app-ready')");
  await evaluate("document.getElementById('tab-notify').click()");
  await waitFor("!document.getElementById('view-notify').inert");
  await evaluate("document.getElementById('notify-llm-tab-memory').click();document.getElementById('notify-learning-refresh').click()");
  await waitFor("document.querySelectorAll('.notify-learning-row').length===1");
  await evaluate("document.querySelector('.notify-learning-row').click()");
  await waitFor("Array.from(document.querySelectorAll('.notify-learning-diff-removed')).some(row=>row.textContent.includes('旧解释'))");
  assert.ok(await evaluate("document.getElementById('notify-learning-batches').textContent.includes('模型 2 次')"));
  assert.ok(await evaluate("document.getElementById('notify-learning-batches').textContent.includes('冲突 1')"));
  assert.equal(await evaluate("Array.from(document.querySelector('[aria-label=内容状态]').options).map(option=>option.value).sort().join(',')"),'candidate,disabled,observed,retracted,user_confirmed');
  assert.equal(await evaluate("document.querySelectorAll('[role=tab][data-llm-tab]').length"),6);
  assert.ok(await evaluate("document.querySelector('.notify-learning-diff-added').textContent.startsWith('+ 新增')"));
  await waitFor("!document.querySelector('[data-learning-mutation=review]').disabled");
  await evaluate("document.querySelector('[data-learning-mutation=review]').click()");
  await waitFor("document.querySelector('[data-learning-mutation=review]').textContent==='已看过'");
  const calls=()=>fetch(`${base}/mock/learning-stats`).then(response=>response.json()).then(response=>response.data);
  assert.equal((await calls()).filter(call=>call.path.endsWith('/review')).length,1);
  for(const theme of ['dark','light'])for(const width of [375,1440]){
    await command('browsingContext.setViewport',{context,viewport:{width,height:1000},devicePixelRatio:1});
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme==='light'});document.getElementById('notify-learning-panel').scrollIntoView({block:'start'})`);
    assert.ok(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'));
    await capture(join(captureDir,`learning-${theme}-${width}.png`));
  }
  await fetch(`${base}/mock/learning-control`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({pending:true})});
  await evaluate("window.confirm=()=>true;document.querySelector('[data-learning-mutation=revert]').click()");
  await waitFor("document.getElementById('notify-learning-message').textContent.includes('待核对')");
  assert.equal(await evaluate("document.querySelector('[data-learning-mutation=revert]').disabled"),true);
  await evaluate("document.getElementById('notify-learning-refresh').click()");
  await waitFor("document.getElementById('notify-learning-message').textContent.includes('操作已保存')");
  assert.equal(await evaluate("document.querySelector('[data-learning-resume]')===null"),true,'committed publication waiting has GET-only recovery');
  assert.equal((await calls()).filter(call=>call.path.endsWith('/revert')).length,1);
  await fetch(`${base}/mock/learning-control`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({publication:'current'})});
  await evaluate("document.getElementById('notify-learning-refresh').click()");
  await waitFor("document.getElementById('notify-learning-message').textContent.includes('已完成')");
  assert.equal((await calls()).filter(call=>call.path.endsWith('/revert')).length,1,'committed pending does not repeat mutation');
  await evaluate("document.getElementById('notify-llm-tab-persona').click();document.getElementById('notify-character-panel').open=true");
  await waitFor("document.getElementById('notify-character-character').options.length===2");
  await evaluate("document.getElementById('notify-character-character').value='vspo.noah';document.getElementById('notify-character-character').dispatchEvent(new Event('change'));document.getElementById('notify-character-save').click()");
  await waitFor("document.getElementById('notify-character-message').textContent.includes('已保存')");
  const characterCalls=() => calls().then(rows=>rows.filter(row=>row.method==='PUT'&&row.path.endsWith('/characters')));
  const persona=(await characterCalls())[0].body;
  assert.equal(persona.type,'persona');assert.equal(persona.character_id,'vspo.noah');assert.equal(persona.expected_revision,0);assert.ok(persona.operation_id);
  await evaluate("document.getElementById('notify-character-type').value='asset';document.getElementById('notify-character-type').dispatchEvent(new Event('change'));document.getElementById('notify-character-depicted').value='deepseek.whale | 左侧 | 动作施事\\nvspo.noah | 右侧 | 被指对象';document.getElementById('notify-character-depicted').dispatchEvent(new Event('input'));document.getElementById('notify-character-reference').checked=true;document.getElementById('notify-character-reference').dispatchEvent(new Event('change'))");
  await evaluate("window.confirm=()=>false;document.getElementById('notify-character-type').value='persona';document.getElementById('notify-character-type').dispatchEvent(new Event('change'))");
  assert.equal(await evaluate("document.getElementById('notify-character-type').value"),'asset','cancelled switch retains the edited target');
  await fetch(`${base}/mock/learning-control`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({character_conflict:true})});
  await evaluate("document.getElementById('notify-character-save').click()");
  await waitFor("document.getElementById('notify-character-message').textContent.includes('草稿保留')");
  assert.ok(await evaluate("document.getElementById('notify-character-depicted').value.includes('vspo.noah')"));
  const asset=(await characterCalls())[1].body;
  assert.equal(asset.type,'asset');assert.match(asset.file,/^[a-f0-9]{32}\.png$/);assert.equal(asset.depicted.length,2);assert.equal(asset.reference,true);assert.equal(asset.expected_revision,0);
  await evaluate("window.confirm=()=>true;document.getElementById('notify-character-refresh').click()");
  await waitFor("document.getElementById('notify-character-message').textContent.includes('已读取')");
  assert.equal((await characterCalls()).length,2,'explicit read does not retry conflicted character mutation');
  await evaluate("document.getElementById('notify-character-depicted').value='deepseek.whale | 左侧 | 动作施事\\nvspo.noah | 右侧 | 被指对象';document.getElementById('notify-character-depicted').dispatchEvent(new Event('input'));document.getElementById('notify-character-save').click()");
  await waitFor("document.getElementById('notify-character-message').textContent.includes('已保存')");
  await waitFor("document.getElementById('notify-character-preview').naturalWidth>0");
  for(const theme of ['dark','light'])for(const width of [375,1440]){
    await command('browsingContext.setViewport',{context,viewport:{width,height:1000},devicePixelRatio:1});
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme==='light'});document.getElementById('notify-character-panel').scrollIntoView({block:'start'})`);
    assert.ok(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'));
    await capture(join(captureDir,`characters-${theme}-${width}.png`));
  }
  await evaluate("document.getElementById('notify-llm-tab-memory').click();document.querySelector('.notify-learning-row').click()");
  await waitFor("document.querySelector('[data-learning-mutation=edit]')&&!document.querySelector('[data-learning-mutation=edit]').disabled");
  await evaluate("const input=document.querySelector('[aria-label=当前学习内容]');input.value='仍需保存的本地草稿';input.dispatchEvent(new Event('input'))");
  await evaluate("window.learningFocusedInput=document.querySelector('[aria-label=当前学习内容]');window.learningFocusedInput.focus()");
  await fetch(`${base}/mock/notify-mode?mode=bot-not-owner`);
  await evaluate("document.getElementById('notify-refresh-btn').click()");
  await waitFor("document.querySelector('[data-learning-mutation=edit]').disabled");
  assert.equal(await evaluate("document.querySelector('[aria-label=当前学习内容]')===window.learningFocusedInput"),true,'writer status preserves the existing draft control');
  assert.equal(await evaluate("document.querySelector('[aria-label=当前学习内容]').value"),'仍需保存的本地草稿');
  await fetch(`${base}/mock/notify-mode?mode=bot-takeover`);
  await evaluate("document.getElementById('notify-refresh-btn').click()");
  await waitFor("!document.querySelector('[data-learning-mutation=edit]').disabled");
  await fetch(`${base}/mock/learning-control`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({conflict:true})});
  await evaluate("document.querySelector('[data-learning-mutation=edit]').click()");
  await waitFor("document.getElementById('notify-learning-message').textContent.includes('后续修改')");
  assert.equal(await evaluate("document.querySelector('[aria-label=当前学习内容]').value"),'仍需保存的本地草稿');
  await evaluate("document.getElementById('notify-learning-refresh').click()");
  await waitFor("document.querySelector('[data-learning-mutation=edit]').disabled");
  assert.equal(await evaluate("document.querySelector('[aria-label=当前学习内容]').value"),'仍需保存的本地草稿','explicit reread preserves original draft and CAS');
  assert.ok(await evaluate("document.getElementById('notify-learning-detail').textContent.includes('服务器已有修订')"));
  await evaluate("Array.from(document.querySelectorAll('#notify-learning-detail button')).find(button=>button.textContent==='放弃草稿并载入当前内容').click()");
  assert.equal(await evaluate("document.querySelector('[aria-label=当前学习内容]').value"),'后续人工编辑保留');
  assert.equal((await calls()).filter(call=>call.method==='PUT'&&call.path.includes('/entries/')).length,1,'conflict and reread never retry the write');
  assert.ok(await evaluate("document.querySelector('[data-learning-mutation=partial]')&&!document.querySelector('[data-learning-mutation=partial]').disabled"));
  await evaluate("document.querySelector('[data-learning-mutation=partial]').click()");
  await waitFor("document.getElementById('notify-learning-message').textContent.includes('已保存新的修订')");
  const partialCalls=(await calls()).filter(call=>call.path.endsWith('/revert')&&call.body.fields);
  assert.equal(partialCalls.length,1);
  assert.deepEqual(partialCalls[0].body.fields,['context']);
  assert.equal(partialCalls[0].body.expected_revision,4,'partial revert checks current revision after the later edit');
  assert.equal(await evaluate("document.querySelector('[aria-label=当前学习内容]').value"),'后续人工编辑保留','selective revert preserves later text');
  assert.equal(await evaluate("document.querySelector('[aria-label=适用语境]').value"),'示例游戏术语讨论');
  await fetch(`${base}/mock/learning-control`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({deleted:true})});
  await evaluate("document.getElementById('notify-learning-refresh').click()");
  await waitFor("document.getElementById('notify-learning-detail').textContent.includes('当前对象已不存在')");
  assert.equal(await evaluate("document.querySelector('[data-learning-mutation=revert]').disabled"),true);
  assert.equal(await evaluate("document.querySelector('[data-learning-mutation=edit]')===null"),true,'deleted targets cannot be recreated by the old editor');
  await fetch(`${base}/mock/learning-control`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({expression:true})});
  await evaluate("document.getElementById('notify-learning-refresh').click()");
  await waitFor("document.querySelector('.notify-learning-row').textContent.includes('表达样本')");
  await evaluate("document.querySelector('.notify-learning-row').click()");
  await waitFor("Boolean(document.querySelector('[data-learning-mutation=approve]'))");
  assert.equal(await evaluate("document.querySelector('[aria-label=当前学习内容]')===null"),true,'sample approval does not require raw JSON editing');
  assert.ok(await evaluate("document.querySelector('.notify-learning-expression').textContent.includes('今天有点累')&&document.querySelector('.notify-learning-expression').textContent.includes('先歇一会儿吧')&&document.querySelector('.notify-learning-expression').textContent.includes('仅 QQ 群 1')"));
  for(const theme of ['dark','light'])for(const width of [375,1440]){
    await command('browsingContext.setViewport',{context,viewport:{width,height:1000},devicePixelRatio:1});
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme==='light'});document.querySelector('.notify-learning-expression').scrollIntoView({block:'center'})`);
    assert.ok(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'));
    await capture(join(captureDir,`expression-${theme}-${width}.png`));
  }
  const sampleCalls=()=>calls().then(rows=>rows.filter(row=>row.method==='PUT'&&row.path.endsWith('/entries/le_expression')));
  await fetch(`${base}/mock/learning-control`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({pending:true})});
  await evaluate("document.querySelector('[data-learning-mutation=approve]').click()");
  await waitFor("document.getElementById('notify-learning-message').textContent.includes('待核对')");
  let submitted=await sampleCalls();
  assert.equal(submitted.length,1);assert.equal(submitted[0].body.status,'user_confirmed');assert.equal(submitted[0].body.expected_revision,1);
  assert.deepEqual(JSON.parse(submitted[0].body.text),{cue:'今天有点累',response:'先歇一会儿吧'});assert.equal(submitted[0].body.context,'当人说累时');
  await evaluate("document.getElementById('notify-learning-refresh').click()");
  await waitFor("document.getElementById('notify-learning-message').textContent.includes('操作已保存')");
  assert.equal((await sampleCalls()).length,1);assert.equal(await evaluate("document.querySelector('[data-learning-mutation=reject]').disabled"),true);
  await fetch(`${base}/mock/learning-control`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({publication:'current'})});
  await evaluate("document.getElementById('notify-learning-refresh').click()");
  await waitFor("!document.querySelector('[data-learning-mutation=reject]').disabled");
  assert.equal(await evaluate("document.querySelector('[data-learning-mutation=approve]').disabled"),true);
  await fetch(`${base}/mock/learning-control`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({conflict:true})});
  await evaluate("document.querySelector('[data-learning-mutation=reject]').click()");
  await waitFor("document.getElementById('notify-learning-message').textContent.includes('后续修改')");
  assert.equal((await sampleCalls()).length,2);
  await evaluate("document.getElementById('notify-learning-refresh').click()");
  await waitFor("document.getElementById('notify-learning-detail').textContent.includes('当前修订 3')");
  await evaluate("document.querySelector('[data-learning-mutation=reject]').click()");
  await waitFor("document.getElementById('notify-learning-message').textContent.includes('已保存新的修订')");
  submitted=await sampleCalls();assert.equal(submitted.length,3);assert.equal(submitted[2].body.expected_revision,3);assert.equal(submitted[2].body.status,'disabled');assert.equal(submitted[2].body.text,submitted[0].body.text);
  assert.equal(await evaluate("document.querySelector('[data-learning-mutation=reject]').disabled"),true);
}
