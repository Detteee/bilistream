import assert from 'node:assert/strict';
import { join } from 'node:path';

export async function checkUsageDashboard({ base, context, command, evaluate, waitFor, capture, captureDir }) {
  const element = id => `document.getElementById(${JSON.stringify(id)})`;
  const click = id => evaluate(`${element(id)}.click()`);
  const choose = (id, value) => evaluate(`${element(id)}.value=${JSON.stringify(value)};${element(id)}.dispatchEvent(new Event('change',{bubbles:true}))`);
  const settled = () => waitFor(`${element('analytics-usage')}.getAttribute('aria-busy')==='false' && !${element('usage-refresh')}.disabled`);
  const mode = async value => {
    assert.ok((await fetch(`${base}/mock/history-mode?mode=${value}`)).ok);
    await click('usage-refresh');
    await settled();
  };
  const key = value => command('input.performActions', { context, actions: [{ type: 'key', id: 'usage-keyboard', actions: [{ type: 'keyDown', value }, { type: 'keyUp', value }] }] });
  const selectRequest = async id => {
    await click('usage-tab-context');
    await choose('usage-context-select', `local:local:1:${id}`);
    await waitFor(`${element('usage-context-select')}.value===${JSON.stringify(`local:local:1:${id}`)} && ${element('usage-context-status')}.textContent==='' && Boolean(${element('usage-context-ratio')})`);
  };
  try {
    assert.ok((await fetch(`${base}/mock/history-mode?mode=populated`)).ok);
    await click('tab-analytics');
    await waitFor(`Boolean(${element('usage-purposes')}) && ${element('view-analytics')}.classList.contains('is-active')`);
    await click('analytics-tab-usage');
    await settled();
    assert.equal(await evaluate(`${element('usage-error')}.textContent`), '');
    assert.equal(await evaluate(`${element('usage-activity-basis')}.textContent`), '按节点分别去重');
    assert.equal(await evaluate(`${element('usage-batch-count')}.textContent`), '3');
    const purposeKeys = JSON.parse(await evaluate(`JSON.stringify([...${element('usage-purposes')}.querySelectorAll('[id^="usage-purpose-"]')].map(item=>item.id))`));
    assert.deepEqual(purposeKeys, ['chat', 'danmaku', 'vision', 'memory', 'image_plan', 'image_generation', 'learning', 'judge', 'caption', 'probe', 'other'].map(key=>`usage-purpose-${key}`));
    assert.match(await evaluate(`${element('usage-purpose-image_plan')}.textContent`), /生图规划/);
    assert.match(await evaluate(`${element('usage-purpose-image_generation')}.textContent`), /图片生成/);
    assert.equal(await evaluate(`${element('usage-request-rows')}.querySelectorAll('tbody tr').length`), 25);
    assert.equal(await evaluate(`getComputedStyle(document.querySelector('#view-analytics > [data-module="overview"]')).display`), 'none');
    assert.equal(await evaluate(`Boolean(${element('usage-chart')}.querySelector('canvas'))`), true);

    const queriesBefore = await evaluate('performance.getEntriesByType("resource").filter(entry=>entry.name.includes("/api/history/")).length');
    await evaluate(`${element('usage-chart')}.focus()`);
    const initialReadout = await evaluate(`${element('usage-chart-readout')}.textContent`);
    await key('\uE014');
    assert.notEqual(await evaluate(`${element('usage-chart-readout')}.textContent`), initialReadout);
    assert.equal(await evaluate('document.activeElement.id'), 'usage-chart');
    await click('usage-more');
    await waitFor(`${element('usage-request-rows')}.querySelectorAll('tbody tr').length>25`);
    await choose('usage-scene', 'bili_room');
    await settled();
    assert.ok(await evaluate(`[...${element('usage-request-rows')}.querySelectorAll('tbody tr')].every(row=>row.children[2].textContent==='B 站弹幕')`));
    await choose('usage-purpose', 'vision');
    await settled();
    assert.ok(await evaluate(`[...${element('usage-request-rows')}.querySelectorAll('tbody tr')].every(row=>row.children[1].textContent==='识图')`));
    assert.equal(await evaluate(`${element('usage-scene')}.value`), 'bili_room');
    const providerPair = await evaluate(`[...${element('usage-model')}.options].find(option=>option.value.includes('p2')).value`);
    await choose('usage-model', providerPair);
    await settled();
    assert.ok(await evaluate(`[...${element('usage-request-rows')}.querySelectorAll('tbody tr')].every(row=>row.children[3].textContent.includes('p2'))`));
    await choose('usage-scope', 'tokyo-1');
    await settled();
    assert.equal(await evaluate(`${element('usage-scope')}.value`), 'tokyo-1');
    await click('usage-reset');
    await settled();
    assert.equal(await evaluate(`${element('usage-scene')}.value`), '');
    assert.equal(await evaluate(`${element('usage-purpose')}.value`), '');

    for (const [purpose,label] of [['image_plan','生图规划'], ['image_generation','图片生成']]) {
      await choose('usage-purpose',purpose); await settled();
      assert.equal(await evaluate(`${element('usage-request-rows')}.querySelectorAll('tbody tr').length`),1);
      assert.equal(await evaluate(`${element('usage-request-rows')}.querySelector('tbody tr').children[1].textContent`),label);
    }
    await evaluate(`${element('usage-request-rows')}.querySelector('[data-attempt="local:1:10031"]').click()`);
    await waitFor(`${element('usage-detail')}.open`);
    assert.match(await evaluate(`${element('usage-detail-body')}.textContent`),/Images API/);
    assert.match(await evaluate(`${element('usage-detail-body')}.textContent`),/未返回用量/);
    await key('\uE00C'); await waitFor(`!${element('usage-detail')}.open`);
    await click('usage-reset'); await settled();

    await evaluate(`${element('usage-request-rows')}.querySelector('[data-attempt="local:1:10001"]').click()`);
    await waitFor(`${element('usage-detail')}.open`);
    assert.match(await evaluate(`${element('usage-detail-body')}.textContent`), /2,345/);
    assert.match(await evaluate(`${element('usage-detail-body')}.textContent`), /部分回执/);
    await key('\uE00C');
    await waitFor(`!${element('usage-detail')}.open`);
    await selectRequest('10012');
    assert.equal(await evaluate(`${element('usage-context-ratio')}.textContent`), '46.9%');
    assert.match(await evaluate(`${element('usage-context-operation-summary')}.textContent`), /35K/);
    assert.equal(await evaluate(`${element('usage-context-body')}.querySelectorAll('.usage-operation-row').length`), 3);
    await selectRequest('10004');
    assert.equal(await evaluate(`${element('usage-context-ratio')}.textContent`), '—');
    assert.match(await evaluate(`${element('usage-context-body')}.textContent`), /未配置上下文窗口/);
    assert.equal(await evaluate(`${element('usage-context-body')}.querySelector('.usage-health').dataset.tone`), 'unknown');
    await selectRequest('10005');
    assert.match(await evaluate(`${element('usage-context-body')}.textContent`), /回执模型与配置模型不同/);
    await selectRequest('10006');
    assert.match(await evaluate(`${element('usage-context-body')}.textContent`), /此协议没有可用的容量合同/);
    assert.equal(await evaluate(`${element('usage-context-model')}.textContent`), '查看接话判定设置');
    await click('usage-context-model');
    await waitFor(`${element('view-notify')}.classList.contains('is-active') && !${element('notify-llm-panel-gate')}.hidden`);
    assert.equal(await evaluate('document.activeElement.id'), 'notify-llm-decide-title');
    await click('tab-analytics');
    await settled();
    await selectRequest('10008');
    assert.match(await evaluate(`${element('usage-context-body')}.textContent`), /4,600 字符/);
    assert.match(await evaluate(`${element('usage-context-body')}.textContent`), /数量未记录/);
    await selectRequest('10007');
    assert.match(await evaluate(`${element('usage-context-body')}.textContent`), /−7,192 Token/);
    assert.equal(await evaluate(`${element('usage-context-body')}.querySelector('.usage-health').dataset.tone`), 'danger');

    const writesBeforeImageNavigation = (await(await fetch(`${base}/mock/writes`)).json()).length;
    for (const [id,label,target] of [['10030','查看生图规划线路','notify-llm-planner-choose'], ['10031','查看图片生成设置','notify-llm-image-model']]) {
      await selectRequest(id);
      if(id==='10031') {
        assert.equal(await evaluate(`${element('usage-context-ratio')}.textContent`),'—');
        assert.match(await evaluate(`${element('usage-context-body')}.textContent`),/图片生成不使用文字上下文窗口/);
      }
      assert.equal(await evaluate(`${element('usage-context-model')}.textContent`),label);
      await click('usage-context-model');
      await waitFor(`${element('view-notify')}.classList.contains('is-active') && document.activeElement.id===${JSON.stringify(target)}`);
      assert.equal(await evaluate(`${element('notify-settings')}.dataset.notifyPage`),'resources/models');
      await click('notify-llm-model-return'); await settled();
    }
    assert.equal((await(await fetch(`${base}/mock/writes`)).json()).length,writesBeforeImageNavigation,'opening planner/image settings is read-only');

    await selectRequest('10012');
    await click('usage-context-model');
    await waitFor(`${element('view-notify')}.classList.contains('is-active') && Boolean(${element('notify-llm-model-ctx-p1-0')})`);
    await evaluate(`${element('notify-llm-model-ctx-p1-0')}.value='64k';${element('notify-llm-model-ctx-p1-0')}.dispatchEvent(new Event('input',{bubbles:true}))`);
    await click('tab-analytics');
    await settled();
    await waitFor(`${element('usage-context-ratio')}?.textContent==='46.9%'`);
    await click('usage-context-model');
    await waitFor(`${element('view-notify')}.classList.contains('is-active') && Boolean(${element('notify-llm-model-ctx-p1-0')})`);
    assert.equal(await evaluate(`${element('notify-llm-model-ctx-p1-0')}.value`), '64k');
    await evaluate('window.confirm=()=>true');
    await click('notify-llm-provider-cancel-p1');
    await click('tab-analytics');
    await settled();

    for (const width of [1440, 375]) for (const theme of ['dark', 'light']) {
      await command('browsingContext.setViewport', { context, viewport: { width, height: 1100 }, devicePixelRatio: 1 });
      await evaluate(`document.documentElement.classList.toggle('light-theme',${theme === 'light'});${element('usage-title')}.scrollIntoView({block:'start'});window.scrollBy(0,-110)`);
      await selectRequest('10012');
      assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'), true, `context ${width}/${theme}`);
      await capture(join(captureDir, `usage-context-${width}-${theme}.png`));
      await evaluate(`${element('usage-context-sources')}.scrollIntoView({block:'start'});window.scrollBy(0,-110)`);
      await capture(join(captureDir, `usage-context-sources-${width}-${theme}.png`));
      await click('usage-tab-overview');
      await evaluate(`${element('usage-title')}.scrollIntoView({block:'start'});window.scrollBy(0,-110)`);
      await waitFor(`Boolean(${element('usage-chart')}.querySelector('canvas'))`);
      assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'), true, `usage ${width}/${theme}`);
      await capture(join(captureDir, `usage-overview-${width}-${theme}.png`));
      await evaluate(`${element('usage-purposes')}.scrollIntoView({block:'start'});window.scrollBy(0,-110)`);
      await capture(join(captureDir, `usage-breakdown-${width}-${theme}.png`));
    }

    await mode('partial');
    assert.match(await evaluate(`${element('usage-coverage')}.textContent`), /sg-3/);
    assert.match(await evaluate(`${element('usage-request-error')}.textContent`), /部分节点/);
    assert.equal(await evaluate(`${element('usage-more')}.disabled`), true);
    await mode('empty');
    assert.equal(await evaluate(`${element('usage-kpi-total')}.textContent`), '—');
    assert.equal(await evaluate(`${element('usage-kpi-attempts')}.textContent`), '0');
    assert.match(await evaluate(`${element('usage-purpose-learning')}.textContent`), /无调用/);
    assert.match(await evaluate(`${element('usage-purpose-image_plan')}.textContent`), /无调用/);
    assert.match(await evaluate(`${element('usage-purpose-image_generation')}.textContent`), /无调用/);
    await mode('error');
    assert.match(await evaluate(`${element('usage-error')}.textContent`), /history.sqlite/);
    assert.match(await evaluate(`${element('usage-request-error')}.textContent`), /history.sqlite/);
    await mode('missing');
    assert.match(await evaluate(`${element('usage-error')}.textContent`), /尚未支持 AI 用量统计/);
    await mode('populated');
    await choose('usage-purpose', 'vision');
    await settled();
    await evaluate('new Promise(resolve=>setTimeout(resolve,1200))');
    const relayReadCount = 'performance.getEntriesByType("resource").filter(entry=>["summary","sessions","stats","events"].some(name=>new URL(entry.name).pathname==="/api/history/"+name)).length';
    const relayReads = await evaluate(relayReadCount);
    await evaluate('new Promise(resolve=>setTimeout(resolve,1200))');
    assert.equal(await evaluate(relayReadCount), relayReads);
    await click('analytics-tab-relay');
    await waitFor(`${element('analytics-usage')}.hidden`);
    await click('analytics-tab-usage');
    await settled();
    assert.equal(await evaluate(`${element('usage-purpose')}.value`), 'vision');
    assert.ok((await evaluate('performance.getEntriesByType("resource").filter(entry=>entry.name.includes("/api/history/")).length')) > queriesBefore);
    await click('usage-reset');
    await settled();
    console.log('Compiled AI usage: purpose/scene filtering, pagination, total-only detail, context snapshots/35K growth/unknowns/omissions, partial/error/empty states, keyboard and 375/1440 light/dark passed.');
  } finally {
    assert.ok((await fetch(`${base}/mock/history-mode?mode=populated`)).ok);
  }
}
