import assert from 'node:assert/strict';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';

export async function checkBiliMemoryBrowser({ context, command, evaluate, waitFor, control, statsNow, refresh, input, out }) {
  const element = id => `document.getElementById('notify-bili-${id}')`;
  const chooseKind = kind => evaluate(`${element('memory-kind')}.value=${JSON.stringify(kind)};${element('memory-kind')}.dispatchEvent(new Event('change'))`);
  const reread = async () => {
    const before = (await statsNow()).memory_read;
    await evaluate(`${element('memory-refresh')}.click()`);
    await waitFor(`(async()=>{const stats=(await (await fetch('/mock/bili-stats')).json()).data;return stats.memory_read>${before}&&!${element('memory-refresh')}.disabled})()`);
  };
  const domain = { kind: 'qq_group', local_id: 1, binding: 'a'.repeat(64) };
  const origin = { kind: 'bili_room', room_id: 777, binding: 'bili-source' };
  const members = Array.from({ length: 225 }, (_, index) => {
    const number = String(index + 1).padStart(3, '0');
    return { key: `audience-${number}`, label: `示例观众 ${number}`, display_name: `示例观众 ${number}`, notes: [], origin,
      names: { revision: 2, observed: { value: `示例平台昵称 ${number}` }, aliases: [{ value: `示例旧称呼 ${number}` }] } };
  });
  const snapshot = { domain, origin, room_id: 777, link_generation: 1, shared_with_qq: true, memory_ready: true,
    revision: 9, names_limited: true, members };
  await control({ memories: snapshot });
  await chooseKind('notes');
  await input('memory-query', '');
  await reread();
  assert.match(await evaluate(`${element('memory-summary')}.textContent`), /称呼记录 225 份 · 成员备注 0 条/);
  assert.equal(await evaluate(`${element('memory-list')}.children.length`), 0);
  assert.match(await evaluate(`${element('memory-hint')}.textContent`), /并非完整观众名单/);
  assert.equal(await evaluate(`${element('memory-show-all')}.hidden`), false);
  const localReads = (await statsNow()).memory_read;
  await evaluate(`${element('memory-show-all')}.click()`);
  assert.equal(await evaluate(`${element('memory-list')}.children.length`), 25);
  assert.match(await evaluate(`${element('memory-page')}.textContent`), /第 1 \/ 9 页/);
  await evaluate(`${element('memory-next')}.click();${element('memory-list')}.querySelector('button').focus()`);
  await command('input.performActions', { context, actions: [{ type: 'key', id: 'memory-keyboard', actions: [
    { type: 'keyDown', value: '\uE007' }, { type: 'keyUp', value: '\uE007' },
  ] }] });
  await waitFor(`${element('memory-detail')}.textContent.includes('示例观众 026')&&!${element('memory-detail')}.hidden`);
  assert.equal(await evaluate('document.activeElement.id'), 'notify-bili-memory-detail');
  await evaluate(`${element('memory-detail')}.querySelector('summary').click()`);
  assert.equal(await evaluate(`${element('memory-list')}.querySelectorAll('input').length`), 0);
  assert.equal(await evaluate(`${element('memory-detail')}.querySelectorAll('input').length`), 1);
  await evaluate(`(()=>{const name=${element('memory-detail')}.querySelector('input');name.focus();name.value='示例偏好称呼 026';name.dispatchEvent(new Event('input'))})()`);
  await input('memory-query', '示例旧称呼 225');
  assert.equal(await evaluate(`${element('memory-list')}.children.length`), 1);
  assert.match(await evaluate(`${element('memory-list')}.textContent`), /示例观众 225/);
  assert.equal(await evaluate(`${element('memory-detail')}.hidden`), true);
  await input('memory-query', '');
  await evaluate(`${element('memory-next')}.click()`);
  assert.equal(await evaluate(`${element('memory-detail')}.querySelector('input').value`), '示例偏好称呼 026');
  assert.equal((await statsNow()).memory_read, localReads, 'search, filtering and pagination use the loaded snapshot');
  await reread();
  assert.equal(await evaluate(`${element('memory-detail')}.querySelector('input').value`), '示例偏好称呼 026');
  await control({ assistant: { holder_ready: false } });
  await refresh();
  assert.equal(await evaluate(`${element('memory-detail')}.querySelector('input').readOnly&&${element('memory-detail')}.querySelector('[data-bili-name-save]').disabled`), true);
  assert.equal(await evaluate(`${element('memory-detail')}.querySelector('input').value`), '示例偏好称呼 026');
  await control({ assistant: { holder_ready: true } });
  await refresh();
  const saves = (await statsNow()).name_saves.length;
  await evaluate(`${element('memory-detail')}.querySelector('[data-bili-name-save]').click()`);
  await waitFor(`${element('message')}.textContent==='称呼已保存'&&!${element('memory-refresh')}.disabled`);
  const written = await statsNow();
  assert.equal(written.name_saves.length, saves + 1);
  assert.deepEqual(written.name_saves.at(-1), { key: 'audience-026', expected_revision: 2, expected_domain: domain, expected_link_generation: 1, name: '示例偏好称呼 026' });
  members[25].display_name = '示例偏好称呼 026';
  members[25].names = { ...members[25].names, revision: 3, preferred: { value: '示例偏好称呼 026' } };
  const fullNote = '示例观众偏好先了解完整背景，再讨论直播中的具体片段。此段完整备注用于检查详情换行与阅读，不应在详情中截断。';
  const note={id:'note_confirmed',revision:1,text:fullNote,enabled:true,principal:'operator',at:1700000000,valid_from:null,expires_at:null};
  members[25].notes=[note];
  const noteOnly={key:'audience-026',name_editable:false,display_name:'未关联称呼的观众',names:{},
    origin:{...origin,binding:'other-source'},notes:[{...note,id:'note_separate_origin',text:'另一来源的人工备注，未关联称呼。',enabled:false,expires_at:1700100000}]};
  await control({ memories: { ...snapshot, members:[...members,noteOnly] } });
  await reread();
  assert.match(await evaluate(`${element('memory-summary')}.textContent`), /称呼记录 225 份 · 成员备注 2 条/);
  await chooseKind('notes');
  assert.equal(await evaluate(`${element('memory-list')}.children.length`), 2);
  await evaluate(`${element('memory-list')}.querySelectorAll('button')[1].click()`);
  assert.match(await evaluate(`${element('memory-detail')}.textContent`), /人工备注 · 已停用.*11-16 10:00 到期.*另一来源的人工备注/);
  assert.equal(await evaluate(`${element('memory-detail')}.querySelectorAll('input').length`), 0, 'note-only records cannot borrow a name editor');
  await chooseKind('all');
  await evaluate(`${element('memory-next')}.click();${element('memory-list')}.querySelector('button').click();${element('memory-detail')}.querySelector('summary').click()`);
  assert.ok(await evaluate(`${element('memory-detail')}.textContent.includes(${JSON.stringify(fullNote)})`));
  const measurements = [];
  for (const width of [1440, 768, 375, 320]) for (const theme of ['dark', 'light']) {
    await command('browsingContext.setViewport', { context, viewport: { width, height: 1100 }, devicePixelRatio: 1 });
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme === 'light'});${element('panel')}.scrollIntoView({block:'start'})`);
    await new Promise(resolve => setTimeout(resolve, 150));
    const layout = JSON.parse(await evaluate(`JSON.stringify((()=>{
      const panel=${element('panel')},memory=${element('memory-panel')},list=${element('memory-list')},detail=${element('memory-detail')};
      const grid=panel.querySelector('.notify-bili-grid').getBoundingClientRect(),memoryRect=memory.getBoundingClientRect();
      const listRect=list.getBoundingClientRect(),detailRect=detail.getBoundingClientRect();
      return {panelFits:panel.scrollWidth<=panel.clientWidth+1,pageFits:document.documentElement.scrollWidth<=document.documentElement.clientWidth+1,
        memoryWidth:memoryRect.width,gridWidth:grid.width,listRows:list.children.length,listInputs:list.querySelectorAll('input').length,
        detailInputs:detail.querySelectorAll('input').length,sideBySide:Math.abs(listRect.top-detailRect.top)<3,stacked:detailRect.top>=listRect.bottom,
        activeTabIndicator:getComputedStyle(document.getElementById('tab-notify'),'::after').backgroundColor,
        alignedRows:[...list.querySelectorAll('button')].every(button=>button.querySelector('strong').getBoundingClientRect().left-button.getBoundingClientRect().left<20),
        minRowHeight:Math.min(...[...list.querySelectorAll('button')].map(button=>button.getBoundingClientRect().height))};
    })())`));
    assert.equal(layout.panelFits, true, `${width} ${theme}: panel overflow`);
    assert.equal(layout.pageFits, true, `${width} ${theme}: page overflow`);
    assert.ok(Math.abs(layout.memoryWidth - layout.gridWidth) < 3, `${width} ${theme}: memory uses full panel width`);
    assert.ok(layout.listRows <= 25);
    assert.equal(layout.listInputs, 0);
    assert.equal(layout.detailInputs, 1);
    assert.equal(layout.activeTabIndicator, 'rgb(245, 165, 184)');
    assert.equal(layout.alignedRows, true, `${width} ${theme}: row titles align to the leading edge`);
    assert.equal(width > 900 ? layout.sideBySide : layout.stacked, true, `${width} ${theme}: responsive list/detail placement`);
    assert.ok(layout.minRowHeight >= 44);
    measurements.push({ width, theme, ...layout });
    await evaluate('window.scrollTo(0,0)');
    await new Promise(resolve => setTimeout(resolve, 100));
    const full = await command('browsingContext.captureScreenshot', { context, origin: 'document' });
    await writeFile(join(out, `bili-${width}-${theme}.png`), Buffer.from(full.data, 'base64'));
    await evaluate(`${element('memory-panel')}.scrollIntoView({block:'start'})`);
    const detail = await command('browsingContext.captureScreenshot', { context, origin: 'viewport' });
    await writeFile(join(out, `bili-memory-${width}-${theme}.png`), Buffer.from(detail.data, 'base64'));
  }
  await control({next_clear_unknown:true});
  await evaluate(`window.confirm=()=>true;${element('memory-clear')}.click()`);
  await waitFor(`${element('memory-hint')}.textContent.includes('清理结果待核对')&&!${element('memory-refresh')}.disabled`);
  const beforeRead=await statsNow();
  assert.deepEqual(Object.keys(beforeRead.clear_requests.at(-1)).sort(),['expected_domain','expected_link_generation','expected_revision']);
  await reread();
  assert.equal(await evaluate(`${element('memory-clear')}.disabled`),true);
  assert.equal((await statsNow()).memory_clear,beforeRead.memory_clear,'reread does not replay unknown clear');
  await evaluate(`${element('memory-recovery')}.click()`);
  assert.equal(await evaluate(`${element('memory-clear')}.disabled`),false);
  assert.equal((await statsNow()).memory_clear,beforeRead.memory_clear,'acceptance does not replay unknown clear');
  return { records: members.length, noteOnlyRecords:1, maxRows: 25, localSearchRequests: 0, explicitNameWrites: 1, unknownClearNoReplay:true, measurements };
}
