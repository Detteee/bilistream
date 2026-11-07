import assert from 'node:assert/strict';
import { join } from 'node:path';
import { writeFile } from 'node:fs/promises';
import { openNotifyPage } from './notify-navigation-tools.mjs';

export async function checkNotifyScopes({ base, context, command, evaluate, waitFor, capture, captureDir }) {
  await fetch(`${base}/mock/notify-mode?mode=bot-takeover`);
  await command('browsingContext.reload', { context, wait: 'complete' });
  await waitFor("document.documentElement.classList.contains('app-ready')");
  const open = page => openNotifyPage({evaluate,waitFor},page);
  const input = (id,value) => evaluate(`(() => {const input=document.getElementById(${JSON.stringify(id)});input.value=${JSON.stringify(value)};input.dispatchEvent(new Event('input',{bubbles:true}));})()`);
  const click = id => evaluate(`document.getElementById(${JSON.stringify(id)}).click()`);
  await open('resources/persona');
  await waitFor("Boolean(document.getElementById('notify-llm-provider-edit-p1')) && !document.getElementById('view-notify').inert");
  await evaluate(`(() => {
    const originalFetch=window.fetch;
    const originalConfirm=window.confirm;
    const probe=window.__notifyScopeProbe={originalFetch,originalConfirm,calls:[],providerRevision:null,readRevision:null,hold:false,failed:false,release:null};
    window.fetch=async(...args)=>{
      const url=new URL(typeof args[0]==='string'?args[0]:args[0].url,location.href);
      const method=args[1]?.method || args[0]?.method || 'GET';
      if(url.pathname.startsWith('/api/notify'))probe.calls.push({path:url.pathname,method});
      const response=await originalFetch(...args);
      if(probe.hold&&url.pathname.startsWith('/api/notify/llm/learning/changes/')){
        probe.hold=false;await new Promise(resolve=>{probe.release=resolve;});
      }
      if(probe.failed&&url.pathname==='/api/notify/llm/learning')return new Response(JSON.stringify({success:false,message:'controlled learning read failure'}),{status:500,headers:{'Content-Type':'application/json'}});
      if(!response.ok||response.status===304)return response;
      if(url.pathname==='/api/notify/llm/providers'&&method==='PUT'){
        const body=await response.clone().json();probe.providerRevision=body.data.revision;
      }
      if(url.pathname==='/api/notify'&&method==='GET'&&probe.providerRevision!==null){
        const body=await response.json();body.data.revision=probe.providerRevision+7;body.data.config.llm.pins=['服务器的后续修改'];probe.readRevision=body.data.revision;
        return new Response(JSON.stringify(body),{status:200,headers:{'Content-Type':'application/json'}});
      }
      return response;
    };
  })()`);
  try {
    await input('notify-llm-pins','跨工作区保留的置顶草稿');
    await input('notify-llm-aliases','草稿昵称');
    await open('assistants/common');
    await input('notify-llm-learning-topics','待保存学习主题');
    const memoryId=await evaluate("[...document.querySelectorAll('#notify-llm input')].find(input=>input.id.includes('room-lines'))?.id || ''");
    assert.ok(memoryId,'actual common memory control exists');
    if(memoryId)await input(memoryId,'37');
    await open('resources/models');
    await click('notify-llm-provider-edit-p1');
    await input('notify-llm-provider-name-p1','示例提供商 · 保存范围验证');
    await click('notify-llm-provider-save-p1');
    await waitFor("window.__notifyScopeProbe.readRevision!==null && document.getElementById('notify-llm-save-reason').textContent.includes('服务器版本')");
    const retained=JSON.parse(await evaluate(`JSON.stringify({
      pins:document.getElementById('notify-llm-pins').value,
      aliases:document.getElementById('notify-llm-aliases').value,
      topics:document.getElementById('notify-llm-learning-topics').value,
      memory:${memoryId?`document.getElementById(${JSON.stringify(memoryId)}).value`:'null'},
      scope:document.getElementById('notify-save-scope-ai').dataset.state,
      reason:document.getElementById('notify-llm-save-reason').textContent,
      acknowledged:window.__notifyScopeProbe.providerRevision,
      observed:window.__notifyScopeProbe.readRevision,
    })`));
    assert.equal(retained.pins,'跨工作区保留的置顶草稿');
    assert.equal(retained.aliases,'草稿昵称');
    assert.equal(retained.topics,'待保存学习主题');
    if(memoryId)assert.equal(retained.memory,'37');
    assert.equal(retained.scope,'conflict');
    assert.ok(retained.reason.includes(String(retained.acknowledged))&&retained.reason.includes(String(retained.observed)));
    const configWrites=()=>evaluate("window.__notifyScopeProbe.calls.filter(call=>call.path==='/api/notify'&&call.method==='PUT').length");
    const before=await configWrites();
    await evaluate('window.confirm=()=>false');
    await click('notify-llm-save-config');
    assert.equal(await configWrites(),before,'later GET cannot silently rebase the shared draft');
    await open('resources/persona');
    await input('notify-llm-aliases','字'.repeat(13));
    await open('resources/models');
    await evaluate('window.confirm=()=>true');
    await click('notify-llm-save-config');
    await waitFor("document.getElementById('notify-settings').dataset.notifyPage==='resources/persona' && document.activeElement.id==='notify-llm-aliases'");
    assert.equal(await evaluate("document.activeElement.checkVisibility()"),true);
    assert.equal(await configWrites(),before,'invalid hidden input sends zero common save requests');
    assert.equal(await evaluate("document.getElementById('notify-llm-pins').value"),retained.pins);
    await capture(join(captureDir,'notify-shared-invalid-revealed.png'));
    await open('assistants/learning');
    await waitFor("document.querySelectorAll('.notify-learning-row').length>0 && document.getElementById('notify-learning-summary').textContent.includes('项变更')");
    await evaluate("window.__notifyScopeProbe.hold=true;document.querySelector('.notify-learning-row').click()");
    await waitFor("typeof window.__notifyScopeProbe.release==='function'");
    await evaluate("const filter=document.getElementById('notify-learning-kind');filter.value='admin_rule';filter.dispatchEvent(new Event('change',{bubbles:true}));window.__notifyScopeProbe.release()");
    await waitFor("document.getElementById('notify-learning-detail').hidden");
    assert.equal(await evaluate("document.querySelectorAll('#notify-learning-detail [data-learning-mutation]').length"),0,'late detail does not reopen after filter');
    await click('notify-learning-filter-clear');
    await waitFor("document.querySelectorAll('.notify-learning-row').length>0");
    await evaluate("document.querySelector('.notify-learning-row').click()");
    await waitFor("Boolean(document.querySelector('[data-learning-mutation=review]'))");
    const learningCount=await evaluate("document.querySelectorAll('.notify-learning-row').length");
    await evaluate("window.__notifyScopeProbe.failed=true");
    await click('notify-learning-refresh');
    await waitFor("document.getElementById('notify-learning-summary').textContent.includes('内容陈旧')");
    assert.equal(await evaluate("document.querySelectorAll('.notify-learning-row').length"),learningCount);
    assert.equal(await evaluate("[...document.querySelectorAll('#notify-learning-detail [data-learning-mutation]')].every(button=>button.disabled)"),true);
    await capture(join(captureDir,'notify-learning-stale-retained.png'));
    const requests=JSON.parse(await evaluate('JSON.stringify(window.__notifyScopeProbe.calls)'));
    assert.equal(requests.filter(call=>call.path==='/api/notify/llm/providers'&&call.method==='PUT').length,1);
    assert.equal(requests.filter(call=>call.path.startsWith('/api/notify/llm/learning')&&call.method!=='GET').length,0);
    await evaluate('window.fetch=window.__notifyScopeProbe.originalFetch;window.confirm=window.__notifyScopeProbe.originalConfirm');
    await command('browsingContext.reload',{context,wait:'complete'});
    await waitFor("document.documentElement.classList.contains('app-ready')");
    await open('notifications/rules');
    await waitFor("!document.getElementById('view-notify').inert && !document.getElementById('notify-llm-comment-live').disabled");
    await evaluate(`(() => {
      const originalFetch=window.fetch;
      window.__notifyScopeProbe={originalFetch,originalConfirm:window.confirm,calls:[]};
      window.fetch=(...args)=>{
        const url=new URL(typeof args[0]==='string'?args[0]:args[0].url,location.href);
        const method=args[1]?.method || 'GET';
        if(method!=='GET'){
          const body=JSON.parse(args[1]?.body || '{}');
          window.__notifyScopeProbe.calls.push({path:url.pathname,method,configKeys:Object.keys(body.config || {}),caption:body.config?.llm?.comment_live});
        }
        return originalFetch(...args);
      };
    })()`);
    const cooldown=await evaluate("String(Number(document.getElementById('notify-cooldown-mins').value)+3)");
    await input('notify-cooldown-mins',cooldown);
    const caption=await evaluate("(() => {const input=document.getElementById('notify-llm-comment-live');input.checked=!input.checked;input.dispatchEvent(new Event('change',{bubbles:true}));return input.checked;})()");
    assert.equal(await evaluate("document.getElementById('notify-llm-save-config').checkVisibility()"),true,'caption exposes its actual common-AI save on rules');
    assert.equal(await evaluate("document.getElementById('notify-save-btn').checkVisibility()"),true,'notification scope remains reachable on mixed rules page');
    await click('notify-llm-save-config');
    await waitFor("document.getElementById('notify-llm-config-result').textContent.includes('已保存') && document.getElementById('notify-llm-save-config').disabled");
    assert.equal(await evaluate("document.getElementById('notify-cooldown-mins').value"),cooldown,'saving caption retains notification draft');
    const captionRequests=JSON.parse(await evaluate('JSON.stringify(window.__notifyScopeProbe.calls)'));
    assert.deepEqual(captionRequests,[{path:'/api/notify',method:'PUT',configKeys:['llm'],caption}]);
    await capture(join(captureDir,'notify-rules-mixed-save-scopes.png'));
    await writeFile(join(captureDir,'notify-scope-validation.json'),JSON.stringify({passed:true,retained,requests,captionRequests,invalidHiddenFieldRevealed:true,lateDetailBlocked:true,staleReadOnly:true,captionSavedIndependently:true},null,2));
    console.log('Notification scopes: provider save/common drafts, explicit revision reconciliation, hidden validation and guarded learning reads passed.');
  } finally {
    await evaluate("if(window.__notifyScopeProbe){window.fetch=window.__notifyScopeProbe.originalFetch;window.confirm=window.__notifyScopeProbe.originalConfirm;window.__notifyScopeProbe.release?.();delete window.__notifyScopeProbe}");
  }
}
