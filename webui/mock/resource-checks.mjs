import assert from 'node:assert/strict';
import { join } from 'node:path';
import { writeFile } from 'node:fs/promises';
import { openNotifyPage } from './notify-navigation-tools.mjs';

export async function checkResourceDetails({base,context,command,evaluate,waitFor,capture,captureDir}) {
  const element=id=>`document.getElementById(${JSON.stringify(id)})`;
  const input=async(id,value)=>evaluate(`${element(id)}.value=${JSON.stringify(value)};${element(id)}.dispatchEvent(new Event('input',{bubbles:true}))`);
  const page=async name=>openNotifyPage({evaluate,waitFor},name);
  const writes=async()=>(await(await fetch(`${base}/mock/writes`)).json());
  await fetch(`${base}/mock/notify-mode?mode=bot-takeover`);
  await command('browsingContext.reload',{context,wait:'complete'});
  await waitFor("document.documentElement.classList.contains('app-ready')");
  await evaluate(`${element('tab-notify')}.click()`);
  await waitFor(`!${element('notify-llm-model')}.disabled`);
  await page('resources/knowledge');
  await waitFor("document.querySelector('#notify-llm-knowledge-list select')!==null");
  const baseline=(await writes()).length;
  await evaluate(`(()=>{const select=document.querySelector('#notify-llm-knowledge-list select');window.resourceSourceKey=select.dataset.sourceKey;select.focus();select.value='always';select.dispatchEvent(new Event('change',{bubbles:true}));})()`);
  assert.equal(await evaluate('document.activeElement.dataset.sourceKey===window.resourceSourceKey'),true);
  assert.equal(await evaluate('document.activeElement.value'),'always');
  assert.match(await evaluate("document.activeElement.getAttribute('aria-label')"),/回话用法 · /);
  await evaluate(`(()=>{const row=[...document.querySelectorAll('#notify-llm-knowledge-list .notify-llm-source-row')].find(row=>row.dataset.sourceKey===window.resourceSourceKey);const caption=row.querySelector('input');caption.focus();caption.checked=true;caption.dispatchEvent(new Event('change',{bubbles:true}));})()`);
  assert.equal(await evaluate("document.activeElement.dataset.knowledgeSourceFocus"),'1');
  assert.equal((await writes()).length,baseline);
  await input('notify-llm-knowledge-preview-text','预览时的问题');
  await evaluate(`${element('notify-llm-knowledge-preview-group')}.value='1';${element('notify-llm-knowledge-preview-group')}.dispatchEvent(new Event('change',{bubbles:true}));${element('notify-llm-knowledge-preview-run')}.click()`);
  await waitFor(`${element('notify-llm-knowledge-preview-result')}.textContent.includes('预览请求：')`);
  const originalPreview=await evaluate(`${element('notify-llm-knowledge-preview-result')}.textContent`);
  assert.match(originalPreview,/预览时的问题/);
  await input('notify-llm-knowledge-preview-text','输入已经修改');
  assert.match(await evaluate(`${element('notify-llm-knowledge-preview-result')}.textContent`),/输入已修改/);
  assert.match(await evaluate(`${element('notify-llm-knowledge-preview-result')}.textContent`),/预览时的问题/);
  await page('resources/stickers');
  await evaluate("document.querySelector('[data-sticker-tab=library]').click()");
  await waitFor("document.querySelector('.notify-sticker-image-button')!==null");
  const beforeCollection=(await writes()).length;
  assert.equal(await evaluate("document.getElementById('notify-sticker-collection').checkVisibility()"),false);
  assert.match(await evaluate("document.getElementById('notify-sticker-scope').textContent"),/按节点保存/);
  const rulesBefore=JSON.stringify((await(await fetch(`${base}/api/notify/llm/stickers`)).json()).data.rules);
  await evaluate("document.querySelector('[data-sticker-tab=collection]').click()");
  await waitFor("document.getElementById('notify-sticker-collection').checkVisibility()");
  await evaluate("document.getElementById('notify-sticker-collect-enabled').checked=true;document.getElementById('notify-sticker-collect-enabled').dispatchEvent(new Event('change',{bubbles:true}))");
  await input('notify-sticker-collect-budget','9');
  for(const width of [320,375,768,1440])for(const theme of ['dark','light']){
    await command('browsingContext.setViewport',{context,viewport:{width,height:1100},devicePixelRatio:1});
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme==='light'});document.getElementById('notify-llm-stickers').scrollIntoView({block:'start'})`);
    assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'),true);
    await capture(join(captureDir,`gallery-collection-${width}-${theme}.png`));
  }
  await evaluate("document.querySelector('[data-sticker-tab=library]').click()");
  assert.equal(await evaluate("document.getElementById('notify-sticker-library').checkVisibility()"),true);
  assert.equal(await evaluate("document.getElementById('notify-sticker-collection').checkVisibility()"),false);
  await evaluate("document.querySelector('[data-sticker-tab=collection]').click()");
  assert.equal(await evaluate("document.getElementById('notify-sticker-collect-budget').value"),'9');
  assert.equal((await writes()).length,beforeCollection);
  assert.equal(JSON.stringify((await(await fetch(`${base}/api/notify/llm/stickers`)).json()).data.rules),rulesBefore);
  await evaluate("document.querySelector('[data-sticker-tab=library]').click()");
  for(const width of [320,375,768,1440])for(const theme of ['dark','light']){
    await command('browsingContext.setViewport',{context,viewport:{width,height:1100},devicePixelRatio:1});
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme==='light'});document.getElementById('notify-llm-stickers').scrollIntoView({block:'start'})`);
    assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'),true);
    await capture(join(captureDir,`gallery-library-${width}-${theme}.png`));
  }
  const beforeGallery=(await writes()).length;
  await evaluate("document.querySelector('.notify-sticker-image-button').click()");
  assert.equal(await evaluate("document.querySelector('.notify-sticker-detail').open"),true);
  assert.equal(await evaluate("document.querySelector('.notify-sticker-tile input').checked"),false);
  assert.equal(await evaluate("document.querySelector('.notify-sticker-detail-body img').src===document.querySelector('.notify-sticker-image-button img').src"),true);
  assert.match(await evaluate("document.querySelector('.notify-sticker-detail-body').textContent"),/所属包来源/);
  for(const width of [375,1440])for(const theme of ['dark','light']) {
    await command('browsingContext.setViewport',{context,viewport:{width,height:1100},devicePixelRatio:1});
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme==='light'});document.querySelector('.notify-sticker-tile.is-expanded').scrollIntoView({block:'center'})`);
    assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'),true,`${width} ${theme} resource overflow`);
    assert.equal(await evaluate("getComputedStyle(document.querySelector('.notify-sticker-detail-body img')).objectFit"),'contain');
    await capture(join(captureDir,`resource-picture-detail-${width}-${theme}.png`));
  }
  await evaluate("document.querySelector('.notify-sticker-detail summary').focus()");
  await command('input.performActions',{context,actions:[{type:'key',id:'resource-keyboard',actions:[{type:'keyDown',value:'\uE00C'},{type:'keyUp',value:'\uE00C'}]}]});
  assert.equal(await evaluate("document.querySelector('.notify-sticker-detail').open"),false);
  assert.equal(await evaluate("document.activeElement===document.querySelector('.notify-sticker-detail summary')"),true);
  assert.equal((await writes()).length,beforeGallery);
  await page('resources/knowledge');
  assert.equal(await evaluate(`${element('notify-llm-knowledge-preview-text')}.value`),'输入已经修改');
  assert.equal(await evaluate("[...document.querySelectorAll('#notify-llm-knowledge-list select')].find(select=>select.dataset.sourceKey===window.resourceSourceKey).value"),'always');
  const evidence={passed:true,checks:['source-keyboard-focus','source-target-accessible-name','source-zero-write','preview-request-snapshot','preview-edits-retain-result','real-image-detail','detail-does-not-select','keyboard-escape-focus-return','workspace-retains-source-and-preview-drafts'],widths:[375,1440],themes:['dark','light']};
  await writeFile(join(captureDir,'resource-detail-validation.json'),JSON.stringify(evidence,null,2));
}
