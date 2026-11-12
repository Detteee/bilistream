import assert from 'node:assert/strict';
import { join } from 'node:path';
import { writeFile } from 'node:fs/promises';
import { openNotifyPage } from './notify-navigation-tools.mjs';
import {
  DEBUG_BATCH, EXTRACT_BATCH, CONFLICT_BATCH, PENDING_BATCH, UNAVAILABLE_BATCH, MISMATCH_BATCH,
} from './learning-debug-fixtures.mjs';

const diagnostic = '批次已完成，但诊断记录不完整';
const extractingCounts = /收到\s*20.*保留\s*20.*最终选中\s*18.*请求字符\s*3983/;

export async function checkLearningDebug({base,context,command,evaluate,waitFor,capture,captureDir}) {
  const calls = async () => ((await (await fetch(`${base}/mock/shared-stats`)).json()).data.calls);
  const textOf = selector => evaluate(`document.querySelector(${JSON.stringify(selector)})?.textContent || ''`);
  const openListDebug = async id => {
    await evaluate("document.querySelector('.notify-learning-batch-details').open=true");
    await evaluate(`document.querySelector('[data-learning-debug=${id}]').open=true`);
    await waitFor(`Boolean(document.querySelector('[data-learning-debug=${id}]')) && !document.querySelector('[data-learning-debug=${id}]').textContent.includes('正在读取临时输入')`);
  };
  await fetch(`${base}/mock/shared-control`, {method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({reset:true,writer:'ny',learning_debug:true,management:{history_review:true}})});
  await command('browsingContext.reload', {context,wait:'complete'});
  await waitFor("document.documentElement.classList.contains('app-ready')");
  await evaluate("window.confirm=()=>true;document.getElementById('tab-notify').click()");
  await waitFor("Boolean(document.getElementById('notify-llm-provider-edit-p1')) && !document.getElementById('view-notify').inert");
  await openNotifyPage({evaluate,waitFor}, 'assistants/learning');
  await waitFor(`Boolean(document.querySelector('[data-learning-debug=${DEBUG_BATCH}]'))`);
  assert.equal((await calls()).filter(row => row.operation === 'learning_debug').length, 0);
  assert.equal(await evaluate(`document.querySelectorAll('[data-learning-debug=${EXTRACT_BATCH}]').length`), 2);

  await openListDebug(DEBUG_BATCH);
  await waitFor(`document.querySelector('[data-learning-debug=${DEBUG_BATCH}]').textContent.includes('蓝火糖')`);
  const zeroText = await textOf(`[data-learning-debug=${DEBUG_BATCH}]`);
  assert.match(zeroText, /本次无新增提案/);
  assert.match(zeroText, /原提案\s*0/);
  assert.doesNotMatch(zeroText, /原提案\s*未知/);
  assert.doesNotMatch(zeroText, new RegExp(diagnostic));
  assert.equal((await calls()).filter(row => row.kind === 'write').length, 0);

  await openListDebug(EXTRACT_BATCH);
  await waitFor(`document.querySelector('[data-learning-debug=${EXTRACT_BATCH}]').textContent.includes(${JSON.stringify(diagnostic)})`);
  const extractText = await textOf(`[data-learning-debug=${EXTRACT_BATCH}]`);
  assert.match(extractText, new RegExp(diagnostic));
  assert.match(extractText, extractingCounts);
  assert.match(extractText, /处理\s*18/);
  assert.match(extractText, /原提案\s*未知/);
  assert.doesNotMatch(extractText, /原提案\s*0/);
  assert.doesNotMatch(extractText, /提取中/);
  assert.doesNotMatch(extractText, /本次无新增提案/);

  await openListDebug(CONFLICT_BATCH);
  const conflictList = await textOf(`[data-learning-debug=${CONFLICT_BATCH}]`);
  assert.match(conflictList, new RegExp(diagnostic), 'list row keeps its explicit completed snapshot');
  assert.match(conflictList, /处理\s*18/);

  await openListDebug(PENDING_BATCH);
  const pendingText = await textOf(`[data-learning-debug=${PENDING_BATCH}]`);
  assert.match(pendingText, /提取中/);
  assert.doesNotMatch(pendingText, new RegExp(diagnostic));
  assert.match(pendingText, /原提案\s*未知/);
  assert.doesNotMatch(pendingText, /原提案\s*0/);
  assert.doesNotMatch(pendingText, /处理\s*18/);
  assert.match(await evaluate("document.querySelector('[data-learning-debug=lb_debug_pending]').closest('.notify-learning-batch-row').textContent"), /用量尚未完成核对/);

  await openListDebug(UNAVAILABLE_BATCH);
  const unavailableText = await textOf(`[data-learning-debug=${UNAVAILABLE_BATCH}]`);
  assert.match(unavailableText, /没有保留这次输入副本|当时未记录/);
  assert.doesNotMatch(unavailableText, new RegExp(diagnostic));
  assert.doesNotMatch(unavailableText, /蓝火糖/);
  assert.doesNotMatch(unavailableText, /提取中/);

  for (const theme of ['dark', 'light']) for (const width of [375, 1440]) {
    await command('browsingContext.setViewport', {context,viewport:{width,height:1100},devicePixelRatio:1});
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme==='light'});document.querySelector('[data-learning-debug=${EXTRACT_BATCH}]').scrollIntoView({block:'start'})`);
    assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'), true);
    await capture(join(captureDir, `learning-debug-extracting-${width}-${theme}.png`));
    await evaluate(`document.querySelector('[data-learning-debug=${DEBUG_BATCH}]').scrollIntoView({block:'start'})`);
    await capture(join(captureDir, `learning-debug-${width}-${theme}.png`));
  }

  await evaluate("document.getElementById('notify-learning-change-lc_alias_local').click()");
  await waitFor("Boolean(document.querySelector('#notify-learning-detail [data-learning-debug]'))");
  await evaluate("document.querySelector('#notify-learning-detail [data-learning-debug]').open=true");
  await waitFor(`document.querySelector('#notify-learning-detail [data-learning-debug]').textContent.includes(${JSON.stringify(diagnostic)})`);
  const agreedDetail = await textOf('#notify-learning-detail [data-learning-debug]');
  assert.equal(await evaluate("document.querySelector('#notify-learning-detail [data-learning-debug]').dataset.learningDebug"), EXTRACT_BATCH);
  assert.match(agreedDetail, new RegExp(diagnostic));
  assert.match(agreedDetail, extractingCounts);
  assert.match(agreedDetail, /处理\s*18/);
  assert.match(agreedDetail, /原提案\s*未知/);

  await evaluate("Array.from(document.querySelectorAll('#notify-learning-detail button')).find(button=>button.textContent.startsWith('查看当前内容')).click()");
  await waitFor("Boolean(document.querySelector('#notify-content-detail [data-learning-debug]'))");
  await evaluate("document.querySelector('#notify-content-detail [data-learning-debug]').open=true");
  await waitFor("document.querySelector('#notify-content-detail [data-learning-debug]').textContent.includes('提取中')");
  const conservative = await textOf('#notify-content-detail [data-learning-debug]');
  assert.equal(await evaluate("document.querySelector('#notify-content-detail [data-learning-debug]').dataset.learningDebug"), EXTRACT_BATCH);
  assert.match(conservative, /提取中/);
  assert.doesNotMatch(conservative, new RegExp(diagnostic));
  assert.match(conservative, extractingCounts);
  assert.match(conservative, /原提案\s*未知/);
  assert.doesNotMatch(conservative, /处理\s*18/);
  await evaluate("document.getElementById('notify-content-back')?.click()");
  await openNotifyPage({evaluate,waitFor}, 'assistants/learning');
  await waitFor("Boolean(document.getElementById('notify-learning-change-lc_episode'))");
  await evaluate("document.getElementById('notify-learning-change-lc_episode').click()");
  await waitFor("Boolean(document.querySelector('#notify-learning-detail [data-learning-debug]'))");
  await evaluate("document.querySelector('#notify-learning-detail [data-learning-debug]').open=true");
  await waitFor("document.querySelector('#notify-learning-detail [data-learning-debug]').textContent.includes('提取中')");
  const conflictDetail = await textOf('#notify-learning-detail [data-learning-debug]');
  assert.equal(await evaluate("document.querySelector('#notify-learning-detail [data-learning-debug]').dataset.learningDebug"), CONFLICT_BATCH);
  assert.match(conflictDetail, /提取中/);
  assert.doesNotMatch(conflictDetail, new RegExp(diagnostic));

  await evaluate("document.getElementById('notify-learning-change-lc_member_note').click()");
  await waitFor("Boolean(document.querySelector('#notify-learning-detail [data-learning-debug]'))");
  await evaluate("document.querySelector('#notify-learning-detail [data-learning-debug]').open=true");
  await waitFor("document.querySelector('#notify-learning-detail [data-learning-debug]').textContent.includes('提取中')");
  const mismatchDetail = await textOf('#notify-learning-detail [data-learning-debug]');
  assert.equal(await evaluate("document.querySelector('#notify-learning-detail [data-learning-debug]').dataset.learningDebug"), MISMATCH_BATCH);
  assert.match(mismatchDetail, /提取中/);
  assert.doesNotMatch(mismatchDetail, new RegExp(diagnostic));
  assert.doesNotMatch(mismatchDetail, /处理\s*18/);

  await evaluate("document.getElementById('notify-learning-change-lc_alias_unproven').click()");
  await waitFor("document.querySelector('#notify-learning-detail [data-learning-debug]')?.dataset.learningDebug==='lb_debug_window'");
  await evaluate("Array.from(document.querySelectorAll('#notify-learning-detail button')).find(button=>button.textContent.startsWith('查看当前内容')).click()");
  await waitFor("document.querySelector('#notify-content-detail [data-learning-debug]')?.dataset.learningDebug==='lb_debug_window'");
  await evaluate("const editor=document.getElementById('notify-content-edit-text');editor.closest('details').open=true;editor.value='待审内容的未保存草稿';editor.dispatchEvent(new Event('input',{bubbles:true}));document.querySelector('#notify-content-detail [data-learning-debug]').open=true");
  await waitFor("document.querySelector('#notify-content-detail [data-learning-debug]').textContent.includes('蓝火糖')");
  const retainedZero = await textOf('#notify-content-detail [data-learning-debug]');
  assert.match(retainedZero, /原提案\s*0/);
  assert.match(retainedZero, /本次无新增提案/);
  await evaluate("Array.from(document.querySelectorAll('#notify-content-detail [data-learning-debug] button')).find(button=>button.textContent==='排查完成并丢弃').click()");
  await waitFor("document.querySelector('#notify-content-detail [data-learning-debug]').textContent.includes('已丢弃临时输入')");
  assert.equal(await evaluate("document.getElementById('notify-content-edit-text').value"), '待审内容的未保存草稿');
  assert.equal(await evaluate("document.querySelector('#notify-content-detail [data-learning-debug]').textContent.includes('蓝火糖')"), false);
  const writes = (await calls()).filter(row => row.kind === 'write');
  assert.deepEqual(writes.map(row => row.operation), ['learning_debug_discard']);
  assert.deepEqual(writes[0].payload, {id:DEBUG_BATCH,execution_node:'ny',revision:1});
  await writeFile(join(captureDir, 'learning-debug.json'), JSON.stringify({
    passed: true, lazyRead: true, zeroResultBatch: true, observedRawZero: true,
    extractingCompletedDiagnostic: true, rawProposalsUnknown: true,
    received: 20, retained: 20, selected: 18, processed: 18, request_chars: 3983, results: [],
    agreeingDuplicates: true, conflictingDetail: true, pendingExtracting: true,
    unavailable: true, mismatchId: true, contentConservative: true,
    pendingEntry: true, wholeWindowRows: 6, selectedLegacy: 3, discardOnly: true, draftPreserved: true,
    widths: [375, 1440], themes: ['dark', 'light'],
  }, null, 2));
}
