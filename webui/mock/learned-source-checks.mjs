import assert from 'node:assert/strict';
import {join} from 'node:path';
import {openNotifyPage} from './notify-navigation-tools.mjs';

export async function checkLearnedSources(tools) {
  const {base,context,command,evaluate,waitFor,capture,captureDir}=tools;
  await openNotifyPage(tools,'resources/knowledge');
  await waitFor("document.getElementById('notify-learned-item-fact_demo')!==null");
  await evaluate("document.getElementById('notify-learned-item-fact_demo').click()");
  await waitFor("document.querySelector('.notify-learned-source-message')!==null");
  assert.match(await evaluate("document.querySelector('.notify-learned-source-record').textContent"),/好像.*尚未确认/);
  assert.match(await evaluate("document.getElementById('notify-learned-detail').textContent"),/模型建议仅用于审核和搜索/);
  assert.match(await evaluate("document.getElementById('notify-learned-detail').textContent"),/尺寸满足单独引用要求/);
  assert.match(await evaluate("document.querySelector('.notify-learned-source-record').textContent"),/回复第 1 条消息/);
  assert.equal(await evaluate("document.querySelector('[data-learned-disclosure=source]').open"),false);
  assert.equal(await evaluate("document.querySelector('#notify-learned-detail .notify-content-actions button').textContent"),'允许引用原文');
  await evaluate("document.querySelector('[data-learned-disclosure=source] > summary').click()");
  assert.equal(await evaluate("document.querySelector('[data-learned-disclosure=source]').open"),true);
  assert.match(await evaluate("document.querySelector('[data-learned-disclosure=source]').textContent"),/群友#002/);
  assert.match(await evaluate("document.querySelector('[data-learned-disclosure=source]').textContent"),/示例频道 001/);
  await evaluate("document.querySelector('[data-learned-disclosure=source] > summary').click()");
  assert.equal(await evaluate("document.querySelector('.notify-learned-source-record').textContent.includes('本周活动安排在周六晚间。')"),false);
  assert.equal(await evaluate("[...document.querySelectorAll('.notify-learned-source-message blockquote')].some(quote=>quote.textContent.includes('示例频道 001'))"),false);
  for(const theme of ['light','dark']) {
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme==='light'})`);
    for(const width of [320,375,768,1440]) {
      await command('browsingContext.setViewport',{context,viewport:{width,height:1000},devicePixelRatio:1});
      await evaluate("document.getElementById('notify-learned-detail').scrollIntoView({block:'start'})");
      assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'),true);
      await capture(join(captureDir,`learned-source-${theme}-${width}.png`));
    }
  }
  await evaluate("document.documentElement.classList.add('light-theme')");
  await evaluate("[...document.querySelectorAll('#notify-learned-detail button')].find(button=>button.textContent==='编辑').click()");
  assert.equal(await evaluate("document.activeElement.id"),'notify-learned-field-subject');
  await evaluate("[...document.querySelectorAll('#notify-learned-detail button')].find(button=>button.textContent==='放弃编辑').click()");
  await evaluate("document.getElementById('notify-learned-item-fact_demo').click()");
  await waitFor("[...document.querySelectorAll('#notify-learned-detail button')].some(button=>button.textContent==='允许引用原文'&&!button.disabled)");
  await evaluate("[...document.querySelectorAll('#notify-learned-detail button')].find(button=>button.textContent==='允许引用原文').click()");
  await waitFor("document.getElementById('notify-learned-detail').textContent.includes('使用中')");
  await evaluate("document.getElementById('notify-learned-item-fact_oversized').click()");
  await waitFor("document.getElementById('notify-learned-detail').textContent.includes('当前过长')");
  assert.match(await evaluate("document.getElementById('notify-learned-detail').textContent"),/但乙没有参加，不能删掉末尾纠正/);
  for(const width of [375,1440]) {
    await command('browsingContext.setViewport',{context,viewport:{width,height:1000},devicePixelRatio:1});
    await evaluate("document.getElementById('notify-learned-detail').scrollIntoView({block:'start'})");
    assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'),true);
    await capture(join(captureDir,`learned-capacity-${width}.png`));
  }
  await evaluate("document.getElementById('notify-learned-item-fact_historical').click()");
  await waitFor("document.getElementById('notify-learned-detail').textContent.includes('历史提案')");
  assert.match(await evaluate("document.getElementById('notify-learned-detail').textContent"),/历史聊天提案未保存完整原文/);
  assert.equal(await evaluate("[...document.querySelectorAll('#notify-learned-detail button')].find(button=>button.textContent==='允许引用原文').disabled"),true);
  assert.equal(await evaluate("[...document.querySelectorAll('#notify-learned-detail button')].find(button=>button.textContent==='编辑').disabled"),true);
  await capture(join(captureDir,'learned-historical.png'));
  const calls=(await(await fetch(`${base}/mock/shared-stats`)).json()).data.calls;
  assert.equal(calls.filter(call=>call.operation==='learned_command'&&call.payload.action==='accept').length,1);
  assert.ok(calls.some(call=>call.operation==='learned_item'&&call.payload.id==='fact_demo'));
  console.log('learned-sources: original text, reply/context separation, acceptance, historical guards and 8 theme/viewport combinations passed');
}
