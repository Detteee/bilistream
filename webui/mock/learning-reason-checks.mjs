import assert from 'node:assert/strict';
import {join} from 'node:path';
import {openNotifyPage} from './notify-navigation-tools.mjs';

export async function checkLearningReasons(tools) {
  const {base,context,command,evaluate,waitFor,capture,captureDir}=tools;
  await openNotifyPage(tools,'assistants/learning');
  await waitFor("document.querySelectorAll('.notify-learning-run').length===5");
  await evaluate("document.querySelectorAll('.notify-learning-run details').forEach(detail=>detail.open=true)");
  const text=await evaluate("document.getElementById('notify-learning-list').textContent");
  for(const label of ['失败原因：整理超时。','失败原因：模型响应不是有效 JSON。','失败原因：未知（未记录）。','终止原因：范围或授权已变化。','与授权文档冲突','原文来源绑定不一致'])assert.ok(text.includes(label),label);
  assert.doesNotMatch(text,/失败原因：(timeout|response_json)|doc_authority|source_window_binding/);
  await evaluate("document.getElementById('notify-learning-refresh').click()");
  await waitFor("!document.getElementById('notify-learning-refresh').disabled");
  assert.equal(await evaluate("[...document.querySelectorAll('.notify-learning-run details')].every(detail=>detail.open)"),true);
  for(const theme of ['light','dark']){
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme==='light'})`);
    for(const width of [375,1440]){
      await command('browsingContext.setViewport',{context,viewport:{width,height:1000},devicePixelRatio:1});
      await evaluate("document.querySelector('.notify-learning-run').scrollIntoView({block:'start'})");
      assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'),true);
      await capture(join(captureDir,`learning-reasons-${theme}-${width}.png`));
    }
  }
  const calls=(await(await fetch(`${base}/mock/shared-stats`)).json()).data.calls;
  assert.equal(calls.some(call=>call.operation==='learned_command'),false);
  console.log('learning-reasons: Chinese causes, unknown history, rejection diagnostics, disclosure retention and four theme/viewport combinations passed');
}
