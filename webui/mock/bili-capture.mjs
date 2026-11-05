// Focused compiled Bili control smoke; only the synthetic mock is contacted.
import {spawn} from 'node:child_process';
import {mkdtemp,mkdir,rm,writeFile,readFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import assert from 'node:assert/strict';
import {createMockServer} from './server.mjs';
import {checkBiliEmotes} from './bili-emote-checks.mjs';

const server=createMockServer();
await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
const base=`http://127.0.0.1:${server.address().port}`;
const profile=await mkdtemp(join(tmpdir(),'bilistream-bili-ui-'));
const out=process.argv[2]||'/tmp/bilistream-bili-ui';
await mkdir(out,{recursive:true});
const browser=spawn(process.env.FIREFOX||'firefox',['--headless','--no-remote','--profile',profile,'--remote-debugging-port','0']);
let ws;
try {
  const address=await new Promise((resolve,reject)=>{
    const timer=setTimeout(()=>reject(new Error('Firefox startup timeout')),20000);
    const read=data=>{const m=data.toString().match(/WebDriver BiDi listening on (ws:\/\/[^\s]+)/);if(m){clearTimeout(timer);resolve(m[1]);}};
    browser.stdout.on('data',read);browser.stderr.on('data',read);browser.once('error',reject);
  });
  ws=new WebSocket(`${address}/session`);
  await new Promise((resolve,reject)=>{ws.onopen=resolve;ws.onerror=reject;});
  let seq=0;const pending=new Map();
  ws.onmessage=({data})=>{const m=JSON.parse(data),call=pending.get(m.id);if(call){pending.delete(m.id);clearTimeout(call.timer);m.type==='error'?call.reject(new Error(m.message)):call.resolve(m.result);}};
  const command=(method,params)=>new Promise((resolve,reject)=>{const id=++seq;const timer=setTimeout(()=>{pending.delete(id);reject(new Error(`timeout ${method}`));},20000);pending.set(id,{resolve,reject,timer});ws.send(JSON.stringify({id,method,params}));});
  await command('session.new',{capabilities:{}});
  const thumbnail=(await readFile(new URL('../src/icon.png',import.meta.url))).toString('base64');
  ws.addEventListener('message',({data})=>{
    const event=JSON.parse(data);
    if(event.method==='network.beforeRequestSent'&&event.params.isBlocked)command('network.provideResponse',{
      request:event.params.request.request,statusCode:200,headers:[{name:'Content-Type',value:{type:'string',value:'image/png'}}],body:{type:'base64',value:thumbnail},
    }).catch(error=>console.error(error));
  });
  await command('session.subscribe',{events:['network.beforeRequestSent']});
  await command('network.addIntercept',{phases:['beforeRequestSent'],urlPatterns:[{type:'pattern',protocol:'https',hostname:'i0.hdslb.com'}]});
  const {context}=await command('browsingContext.create',{type:'tab'});
  const evaluate=async expression=>{const r=await command('script.evaluate',{expression,target:{context},awaitPromise:true});if(r.type==='exception')throw new Error(r.exceptionDetails.text);return r.result?.value;};
  const waitFor=async expression=>{for(let i=0;i<100;i++){if(await evaluate(expression))return;await new Promise(resolve=>setTimeout(resolve,100));}throw new Error(`UI condition timed out: ${expression}`);};
  await command('browsingContext.setViewport',{context,viewport:{width:1440,height:1200},devicePixelRatio:1});
  await command('browsingContext.navigate',{context,url:base,wait:'complete'});
  await waitFor("document.documentElement.classList.contains('app-ready')");
  assert.equal((await (await fetch(`${base}/mock/bili-stats`)).json()).data.get,0);
  await evaluate("document.getElementById('tab-notify').click()");
  await waitFor("!document.getElementById('view-notify').inert");
  await evaluate("document.getElementById('notify-bili-panel').open=true");
  await waitFor("document.getElementById('notify-bili-room').textContent.includes('777')");
  await evaluate("document.getElementById('notify-bili-talk-value').value='91';document.getElementById('notify-bili-talk-value').dispatchEvent(new Event('input',{bubbles:true}))");
  await fetch(`${base}/mock/bili-conflict`);
  await evaluate("document.getElementById('notify-bili-save').click()");
  await waitFor("document.getElementById('notify-bili-message').textContent.includes('草稿已保留')");
  assert.equal(await evaluate("document.getElementById('notify-bili-talk-value').value"),'91');
  await evaluate("document.getElementById('notify-bili-reload').click()");
  await waitFor("document.getElementById('notify-bili-talk-value').value==='50' && !document.getElementById('notify-bili-bind').disabled");
  await evaluate("document.getElementById('notify-bili-bind').click()");
  await waitFor("!document.getElementById('notify-bili-login').hidden");
  await evaluate("document.getElementById('notify-bili-cancel').click()");
  await waitFor("document.getElementById('notify-bili-login').hidden && !document.getElementById('notify-bili-bind').disabled");
  await evaluate("document.getElementById('notify-bili-bind').click()");
  await waitFor("!document.getElementById('notify-bili-commit').disabled");
  await evaluate("document.getElementById('notify-bili-commit').click()");
  await waitFor("document.getElementById('notify-bili-identity').textContent.includes('222')");
  await evaluate("document.getElementById('notify-bili-enabled').click();document.getElementById('notify-bili-save').click()");
  await waitFor("document.getElementById('notify-bili-message').textContent==='直播间设置已保存'");
  const stored=await (await fetch(`${base}/api/danmaku-bot`)).json();
  assert.equal(stored.data.policy.enabled,true);
  assert.equal(stored.data.account.broadcaster_uid,111);
  assert.equal(stored.data.account.room_id,777);
  await evaluate("document.getElementById('notify-bili-preview-input').value='OreApo';document.getElementById('notify-bili-preview').click()");
  await waitFor("document.getElementById('notify-bili-preview-output').textContent.includes('OreApo')");
  await evaluate("document.getElementById('notify-bili-memory-panel').open=true");
  await waitFor("document.getElementById('notify-bili-memory-list').textContent.includes('OreApo')");
  await evaluate("window.confirm=()=>true;document.getElementById('notify-bili-memory-clear').click()");
  await waitFor("document.getElementById('notify-bili-memory-summary').textContent.includes('还没有长期记忆')");
  for(const width of [1440,375])for(const theme of ['dark','light']) {
    await command('browsingContext.setViewport',{context,viewport:{width,height:1100},devicePixelRatio:1});
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme==='light'});document.getElementById('notify-bili-panel').scrollIntoView({block:'start'})`);
    await new Promise(resolve=>setTimeout(resolve,300));
    assert.ok(await evaluate("document.getElementById('notify-bili-panel').scrollWidth<=document.getElementById('notify-bili-panel').clientWidth+1"),`${width} ${theme} overflow`);
    const {data}=await command('browsingContext.captureScreenshot',{context,origin:'viewport'});
    await writeFile(join(out,`bili-${width}-${theme}.png`),Buffer.from(data,'base64'));
  }
  await checkBiliEmotes({base,context,command,evaluate,waitFor,captureDir:out,capture:async path=>{
    await new Promise(resolve=>setTimeout(resolve,300));
    const {data}=await command('browsingContext.captureScreenshot',{context,origin:'viewport'});
    await writeFile(path,Buffer.from(data,'base64'));
  }});
  await evaluate("document.getElementById('tab-overview').click()");
  const before=(await (await fetch(`${base}/mock/bili-stats`)).json()).data.get;
  await evaluate("new Promise(resolve=>setTimeout(resolve,16000))");
  const after=(await (await fetch(`${base}/mock/bili-stats`)).json()).data.get;
  assert.equal(after,before,'hidden panel must not poll');
  const stats=(await (await fetch(`${base}/mock/bili-stats`)).json()).data;
  assert.equal(stats.begin,2);assert.equal(stats.cancel,1);assert.equal(stats.commit,1);
  await writeFile(join(out,'result.json'),JSON.stringify({passed:true,stats,themes:['dark','light'],widths:[1440,375]},null,2));
  console.log(`Bili compiled controls passed; evidence ${out}`);
} finally {
  ws?.close();browser.kill();server.closeAllConnections();await new Promise(resolve=>server.close(resolve));await rm(profile,{recursive:true,force:true});
}
