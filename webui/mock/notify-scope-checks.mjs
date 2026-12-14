import assert from 'node:assert/strict';
import { join } from 'node:path';
import { writeFile } from 'node:fs/promises';
import { openNotifyPage } from './notify-navigation-tools.mjs';

export async function checkNotifyScopes(tools) {
  const { base, context, command, evaluate, waitFor, capture, captureDir } = tools;
  const open = page => openNotifyPage(tools, page);
  const input = (id, value) => evaluate(`(() => {const input=document.getElementById(${JSON.stringify(id)});input.value=${JSON.stringify(value)};input.dispatchEvent(new Event('input',{bubbles:true}));})()`);
  const click = id => evaluate(`document.getElementById(${JSON.stringify(id)}).click()`);
  const control = body => fetch(`${base}/mock/shared-control`, { method: 'POST', headers: {'Content-Type':'application/json'}, body: JSON.stringify(body) });
  const installProbe = async () => evaluate(`(() => {
    const originalFetch=window.fetch, originalConfirm=window.confirm;
    const probe=window.__notifyScopeProbe={originalFetch,originalConfirm,calls:[],providerRevision:null,readRevision:null,advanceRead:false,hold:null,failed:null,release:null};
    window.fetch=async(...args)=>{
      const url=new URL(typeof args[0]==='string'?args[0]:args[0].url,location.href);
      const method=args[1]?.method || args[0]?.method || 'GET';
      const body=JSON.parse(args[1]?.body || '{}');
      const operation=url.pathname.startsWith('/api/notify/shared/')?body.operation:null;
      if(url.pathname.startsWith('/api/notify'))probe.calls.push({path:url.pathname,method,operation,payload:body.payload||body});
      const response=await originalFetch(...args);
      if(probe.hold&&operation===probe.hold){probe.hold=null;await new Promise(resolve=>{probe.release=resolve;});}
      if(probe.failed&&operation===probe.failed)return new Response(JSON.stringify({success:false,message:'受控的内容读取失败'}),{status:503,headers:{'Content-Type':'application/json'}});
      if(!response.ok||response.status===304)return response;
      if(operation==='providers')probe.providerRevision=(await response.clone().json()).data.revision;
      if(operation==='settings'&&probe.advanceRead&&probe.providerRevision!==null){
        const result=await response.json();result.data.revision=probe.providerRevision+7;result.data.config.llm.pins=['服务器后续修改'];probe.readRevision=result.data.revision;
        return new Response(JSON.stringify(result),{status:200,headers:{'Content-Type':'application/json'}});
      }
      return response;
    };
  })()`);
  const restoreProbe = () => evaluate(`if(window.__notifyScopeProbe){window.fetch=window.__notifyScopeProbe.originalFetch;window.confirm=window.__notifyScopeProbe.originalConfirm;window.__notifyScopeProbe.release?.();delete window.__notifyScopeProbe;}`);
  const requests = () => evaluate('JSON.stringify(window.__notifyScopeProbe.calls)').then(JSON.parse);
  const writes = operation => requests().then(calls => calls.filter(call => call.path==='/api/notify/shared/write'&&call.operation===operation));
  await fetch(`${base}/mock/notify-mode?mode=bot-takeover`);
  await command('browsingContext.reload', {context,wait:'complete'});
  await waitFor("document.documentElement.classList.contains('app-ready')");
  await open('resources/persona');
  await waitFor("document.querySelectorAll('.notify-llm-persona-edit').length===2");
  await installProbe();
  try {
    await evaluate("window.__notifyScopeProbe.advanceRead=true;document.querySelector('.notify-llm-persona-edit').click()");
    await input('notify-llm-persona-content','独立人格草稿');
    await input('notify-llm-persona-aliases','草稿称呼');
    await input('notify-llm-pins','跨工作区保留的置顶草稿');
    await open('assistants/common');
    await input('notify-llm-learning-topics','待保存学习主题');
    const memoryId=await evaluate("[...document.querySelectorAll('#notify-llm input')].find(input=>input.id.includes('room-lines'))?.id || ''");
    assert.ok(memoryId);
    await input(memoryId,'37');
    await open('resources/models');
    await click('notify-llm-provider-edit-p1');
    await input('notify-llm-provider-name-p1','示例提供商 · 独立保存');
    await click('notify-llm-provider-save-p1');
    await waitFor("window.__notifyScopeProbe.readRevision!==null && document.getElementById('notify-llm-save-reason').textContent.includes('服务器版本')");
    const retained=JSON.parse(await evaluate(`JSON.stringify({
      pins:document.getElementById('notify-llm-pins').value,
      persona:document.getElementById('notify-llm-persona-content').value,
      aliases:document.getElementById('notify-llm-persona-aliases').value,
      topics:document.getElementById('notify-llm-learning-topics').value,
      memory:document.getElementById(${JSON.stringify(memoryId)}).value,
      scope:document.getElementById('notify-save-scope-ai').dataset.state,
      reason:document.getElementById('notify-llm-save-reason').textContent,
      acknowledged:window.__notifyScopeProbe.providerRevision, observed:window.__notifyScopeProbe.readRevision})`));
    assert.equal(retained.pins,'跨工作区保留的置顶草稿');
    assert.equal(retained.persona,'独立人格草稿');
    assert.equal(retained.aliases,'草稿称呼');
    assert.equal(retained.topics,'待保存学习主题');
    assert.equal(retained.memory,'37');
    assert.equal(retained.scope,'conflict');
    assert.ok(retained.reason.includes(String(retained.acknowledged))&&retained.reason.includes(String(retained.observed)));
    await evaluate('window.confirm=()=>false');
    await click('notify-llm-save-config');
    assert.equal((await writes('config')).length,0,'later settings reads cannot silently rebase a common draft');
    await open('assistants/common');
    await input('notify-llm-learning-batches','0');
    await open('resources/models');
    await evaluate('window.confirm=()=>true');
    await click('notify-llm-save-config');
    await waitFor("document.getElementById('notify-settings').dataset.notifyPage==='assistants/common' && document.activeElement.id==='notify-llm-learning-batches'");
    assert.equal(await evaluate('document.activeElement.checkVisibility()'),true);
    assert.equal((await writes('config')).length,0,'invalid hidden field prevents a common save');
    assert.equal((await writes('personas')).length,0,'a provider save never saves the independent persona draft');
    await capture(join(captureDir,'notify-shared-invalid-revealed.png'));

    await open('resources/knowledge');
    await waitFor("document.querySelectorAll('#notify-learned-list .notify-learned-row').length===1");
    await click('notify-learned-item-fact_demo');
    await waitFor("document.querySelector('#notify-learned-detail .notify-learned-source-message') && !document.querySelector('#notify-learned-detail .btn-primary').disabled");
    const contentBefore=await evaluate("document.getElementById('notify-learned-detail').textContent");
    await evaluate("window.__notifyScopeProbe.failed='learned_catalogue'");
    await click('notify-learned-refresh');
    await waitFor("document.getElementById('notify-learned-summary').textContent.includes('上次读取')");
    assert.equal(await evaluate("document.getElementById('notify-learned-detail').textContent"),contentBefore);
    assert.equal(await evaluate("[...document.querySelectorAll('#notify-learned-detail button')].filter(button=>!['复制 Markdown','关闭详情'].includes(button.textContent)).every(button=>button.disabled)"),true);
    await capture(join(captureDir,'notify-content-stale-retained.png'));
    await evaluate('window.__notifyScopeProbe.failed=null');
    await click('notify-learned-refresh');
    await waitFor("!document.querySelector('#notify-learned-detail .btn-primary').disabled");
    await control({unknown_next:'learned_command'});
    await evaluate("[...document.querySelectorAll('#notify-learned-detail button')].find(button=>button.textContent==='允许引用原文').click()");
    await waitFor("!document.getElementById('notify-learned-recover').hidden");
    const original=(await writes('learned_command'))[0].payload;
    assert.equal(original.id,'fact_demo');assert.equal(original.expected_revision,1);
    await evaluate("document.querySelector('#notify-learned-detail .btn-primary').click()");
    await click('notify-learned-recover');
    await waitFor("document.getElementById('notify-learned-message').textContent.includes('已通过原回执')");
    assert.equal((await writes('learned_command')).length,1);
    const recovery=(await requests()).findLast(call=>call.operation==='learned_operation');
    assert.deepEqual(recovery.payload,original.operation,'recovery reads the original operation key');

    await open('assistants/learning');
    await waitFor("document.querySelector('[data-learned-id=expression_demo]')!==null");
    await evaluate("window.__notifyScopeProbe.hold='learned_item';document.querySelector('[data-learned-id=expression_demo]').click()");
    await waitFor("typeof window.__notifyScopeProbe.release==='function'");
    await open('resources/models');
    await evaluate('window.__notifyScopeProbe.release()');
    await evaluate('new Promise(resolve=>setTimeout(resolve,200))');
    assert.equal(await evaluate("document.getElementById('notify-settings').dataset.notifyPage"),'resources/models','a late activity link read cannot navigate away from the chosen page');
    const guardedRequests=await requests();
    assert.equal((await writes('providers')).length,1);

    await restoreProbe();
    await command('browsingContext.reload',{context,wait:'complete'});
    await waitFor("document.documentElement.classList.contains('app-ready')");
    await open('notifications/rules');
    await waitFor("!document.getElementById('notify-llm-comment-live').disabled");
    await installProbe();
    const cooldown=await evaluate("String(Number(document.getElementById('notify-cooldown-mins').value)+3)");
    await input('notify-cooldown-mins',cooldown);
    const caption=await evaluate("(()=>{const input=document.getElementById('notify-llm-comment-live');input.checked=!input.checked;input.dispatchEvent(new Event('change',{bubbles:true}));return input.checked;})()");
    assert.equal(await evaluate("document.getElementById('notify-llm-save-config').checkVisibility()"),true);
    assert.equal(await evaluate("document.getElementById('notify-save-btn').checkVisibility()"),true);
    await click('notify-llm-save-config');
    await waitFor("document.getElementById('notify-llm-config-result').textContent.includes('已保存') && document.getElementById('notify-llm-save-config').disabled");
    assert.equal(await evaluate("document.getElementById('notify-cooldown-mins').value"),cooldown);
    const captionWrites=await writes('config');assert.equal(captionWrites.length,1);
    assert.deepEqual(Object.keys(captionWrites[0].payload.config),['llm']);
    assert.equal(captionWrites[0].payload.config.llm.comment_live,caption);
    assert.equal((await requests()).filter(call=>call.path==='/api/notify'&&call.method==='PUT').length,0,'caption save does not submit notification configuration');
    await capture(join(captureDir,'notify-rules-mixed-save-scopes.png'));
    await writeFile(join(captureDir,'notify-scope-validation.json'),JSON.stringify({passed:true,retained,guardedRequests,captionWrites,invalidHiddenFieldRevealed:true,lateReferenceBlocked:true,staleReadOnly:true,unknownNoReplay:true,captionSavedIndependently:true},null,2));
    console.log('Notification scopes: shared provider/CAS drafts, hidden validation, typed content read/recovery and independent caption save passed.');
  } finally {
    await restoreProbe();
  }
}
