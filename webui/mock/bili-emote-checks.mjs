import assert from 'node:assert/strict';
import {join} from 'node:path';

export async function checkBiliEmotes({base,context,command,evaluate,waitFor,capture,captureDir}) {
  const stats=async()=> (await (await fetch(`${base}/mock/bili-emotes/stats`)).json()).data;
  const el=id=>`document.getElementById('notify-bili-emote-${id}')`;
  assert.deepEqual(await stats(),{read:0,refresh:0,edit:0,recognize:0});
  await evaluate("document.querySelector('[data-notify-workspace=resources]').click();document.querySelector('[data-notify-page-link=\"resources/stickers\"]').click()");
  await waitFor("!document.querySelector('[data-sticker-tab=bilibili]').disabled");
  await evaluate("document.querySelector('[data-sticker-tab=bilibili]').click()");
  await waitFor(`${el('grid')}.children.length===24`);
  assert.equal((await stats()).recognize,0,'opening the tab never invokes recognition');
  await evaluate(`${el('next')}.click()`);
  assert.equal(await evaluate(`${el('grid')}.children.length`),3);
  await evaluate(`${el('prev')}.click();${el('grid')}.firstElementChild.click()`);
  await waitFor(`!${el('editor')}.hidden`);
  assert.equal(await evaluate('document.activeElement.id'),'notify-bili-emote-usage');
  await evaluate(`${el('usage')}.value='保留的房间用途';${el('usage')}.dispatchEvent(new Event('input',{bubbles:true}))`);
  await fetch(`${base}/mock/bili-emotes/conflict`);
  await evaluate(`${el('save')}.click()`);
  await waitFor(`${el('error')}.textContent.includes('草稿已保留')`);
  assert.equal(await evaluate(`${el('usage')}.value`),'保留的房间用途');
  assert.equal(await evaluate(`${el('save')}.disabled`),true);
  await evaluate(`${el('read')}.click()`);
  await waitFor(`!${el('save')}.disabled`);
  assert.equal(await evaluate(`${el('usage')}.value`),'保留的房间用途');
  await evaluate(`${el('save')}.click()`);
  await waitFor(`${el('result')}.textContent.includes('已保存')`);
  assert.equal((await (await fetch(`${base}/api/notify/llm/stickers/bilibili`)).json()).data.entries[0].usage,'保留的房间用途');
  await evaluate(`${el('filter')}.value='房间表情 02';${el('filter')}.dispatchEvent(new Event('input',{bubbles:true}));window.confirm=()=>true;${el('grid')}.firstElementChild.click()`);
  await evaluate(`${el('usage')}.value='表达惊讶';${el('usage')}.dispatchEvent(new Event('input',{bubbles:true}));${el('perspective')}.value='neutral';${el('perspective')}.dispatchEvent(new Event('change',{bubbles:true}));${el('save')}.click()`);
  await waitFor(`${el('context')}.textContent.includes('已手动填写')`);
  for(const width of [1440,375])for(const theme of ['dark','light']) {
    await command('browsingContext.setViewport',{context,viewport:{width,height:1200},devicePixelRatio:1});
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme==='light'});${el('panel')}.scrollIntoView({block:'start'})`);
    await waitFor(`${el('grid')}.querySelector('img').complete`);
    assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth'),true,`${width}/${theme} page overflow`);
    assert.equal(await evaluate(`[...${el('panel')}.querySelectorAll('input,select,textarea,button')].every(node=>{if(!node.checkVisibility())return true;const r=node.getBoundingClientRect(),p=${el('panel')}.getBoundingClientRect();return r.left>=p.left-1&&r.right<=p.right+1})`),true,`${width}/${theme} control overflow`);
    await capture(join(captureDir,`bili-emotes-${width}-${theme}.png`));
  }
  await evaluate(`${el('reanalyze')}.click()`);
  await waitFor(`${el('result')}.textContent.includes('已提交理解任务')`);
  assert.equal((await stats()).recognize,1);
  await fetch(`${base}/mock/bili-emotes/missing-vision`);
  await evaluate(`${el('read')}.click()`);
  await waitFor(`${el('recognize')}.disabled&&!${el('read')}.disabled`);
  await evaluate("document.querySelector('[data-sticker-tab=library]').click()");
  assert.equal(await evaluate(`${el('panel')}.hidden`),true);
  assert.equal(await evaluate("document.getElementById('notify-sticker-grid').children.length>0"),true,'QQ gallery still renders');
  console.log('Native room-emote compiled controls: passive read, CAS drafts, manual meaning, recognition, 375/1440 dark/light passed.');
}
