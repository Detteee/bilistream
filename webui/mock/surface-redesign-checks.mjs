import assert from 'node:assert/strict';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { openNotifyPage } from './notify-navigation-tools.mjs';
import { LEARNING_USAGE_FIXTURE_ID } from './learning-fixtures.mjs';

function installSurfaceProbe() {
  const original = window.fetch;
  const probe = window.__surfaceProbe = {
    original, requests: [], historyFailure: 'sessions', delayStats: true, retentionMode: 'known', batchFixture: true,
    error: 'NetworkError when attempting to fetch resource. ' + 'synthetic-network-detail-'.repeat(14),
  };
  window.fetch = async (...args) => {
    const url = new URL(typeof args[0] === 'string' ? args[0] : args[0].url, location.href);
    const method = args[1]?.method || args[0]?.method || 'GET';
    const requestBody = typeof args[1]?.body === 'string' ? JSON.parse(args[1].body) : null;
    if (url.pathname.startsWith('/api/')) probe.requests.push({ path: url.pathname, query: url.search, method,
      operation: requestBody?.operation, cookie: url.pathname === '/api/youtube/cookies' ? requestBody : null });
    const history = url.pathname.startsWith('/api/history/');
    if (history && (probe.historyFailure === 'all' || probe.historyFailure === 'sessions' && url.pathname.endsWith('/sessions'))) {
      return new Response(JSON.stringify({ success: false, message: probe.error }), {
        status: 503, headers: { 'Content-Type': 'application/json' },
      });
    }
    const response = await original(...args);
    if (probe.delayStats && url.pathname === '/api/history/stats') await new Promise(resolve => setTimeout(resolve, 650));
    const retention = url.pathname === '/api/history/status';
    const batches = probe.batchFixture && url.pathname === '/api/notify/shared/read' && requestBody?.operation === 'learning_list';
    if ((!retention && !batches) || !response.ok || response.status === 304) return response;
    const body = await response.json();
    if (retention) Object.assign(body.data, {
      space_pressure: true, compaction_deferred: true, db_bytes: 8.5 * 1048576, wal_bytes: .3 * 1048576,
      retention: probe.retentionMode === 'known'
        ? { ...body.data.retention, raw_days: 7, rollup_days: 365, event_days: 730, max_mb: 512 }
        : { raw_days: null, rollup_days: null, event_days: null, tiers: [], max_mb: 512 },
    });
    if (batches) {
      const base = body.data.batches[0];
      body.data.batches.push({ ...base, id: 'lb_surface_incomplete', usage_complete: true, results: [],
        usage: { received: 20, retained: 20, processed: 0, lost: 0, model_attempts: 1, search_requests: 0, page_requests: 0, cache_hits: 0 } });
      while (body.data.batches.length < 20) {
        const index = body.data.batches.length;
        body.data.batches.push({ ...base, id: `lb_surface_${index}`, at: base.at - index * 90,
          results: [{ status: 'unchanged' }], usage: { ...base.usage, received: index, retained: index, processed: index } });
      }
    }
    return new Response(JSON.stringify(body), { status: response.status, headers: { 'Content-Type': 'application/json' } });
  };
}

function regionMetrics(selector) {
  const region = document.querySelector(selector);
  const style = getComputedStyle(region);
  const bounds = region.getBoundingClientRect();
  return { height: bounds.height, clientHeight: region.clientHeight, scrollHeight: region.scrollHeight,
    scrollTop: region.scrollTop, overflowY: style.overflowY, tabIndex: region.tabIndex,
    role: region.getAttribute('role'), label: region.getAttribute('aria-label') };
}

export async function checkSurfaceRedesign({ context, command, evaluate, waitFor, capture, captureDir }) {
  const select = value => `document.querySelector(${JSON.stringify(value)})`;
  const click = id => evaluate(`document.getElementById(${JSON.stringify(id)}).click()`);
  const choose = (id, value) => evaluate(`document.getElementById(${JSON.stringify(id)}).value=${JSON.stringify(value)};document.getElementById(${JSON.stringify(id)}).dispatchEvent(new Event('change',{bubbles:true}))`);
  const idle = () => evaluate('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))');
  const json = async expression => JSON.parse(await evaluate(`JSON.stringify(${expression})`));
  const key = value => command('input.performActions', { context, actions: [{ type: 'key', id: 'surface-keyboard',
    actions: [{ type: 'keyDown', value }, { type: 'keyUp', value }] }] });
  const relayIdle = () => waitFor("!document.getElementById('analytics-refresh-btn').disabled && document.querySelector('#analytics-calendar-body button[data-day]') && document.getElementById('analytics-audience-chart')");
  const evidence = { screenshots: [], geometry: [], keyboard: [], requests: [] };
  const setViewport = async (width, theme) => {
    await command('browsingContext.setViewport', { context, viewport: { width, height: 1100 }, devicePixelRatio: 1 });
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme === 'light'})`);
    await idle();
  };
  const screenshot = async (name, target) => {
    await evaluate(`${select(target)}.scrollIntoView({block:'start',behavior:'instant'})`);
    await evaluate("window.scrollBy({top:-(Math.max(...[...document.querySelectorAll('.appbar,.tabbar')].map(node=>node.getBoundingClientRect().bottom))+20),behavior:'instant'})");
    await capture(join(captureDir, `${name}.png`));
    evidence.screenshots.push(`${name}.png`);
  };
  const matrix = async (name, target, check = async () => {}) => {
    for (const theme of ['dark', 'light']) for (const width of [320, 375, 768, 1440]) {
      await setViewport(width, theme);
      const overflow = await json('({page:document.documentElement.scrollWidth,viewport:innerWidth})');
      assert.ok(overflow.page <= overflow.viewport + 1, `${name} ${width}/${theme} page overflow: ${JSON.stringify(overflow)}`);
      await check(width, theme);
      if (width === 375 || width === 1440) await screenshot(`${name}-${width}-${theme}`, target);
    }
  };
  const disclosure = async (selector, open, keyboard = false) => {
    if (await evaluate(`${select(selector)}.open`) === open) return;
    const before = await evaluate('window.__surfaceProbe.requests.length');
    if (keyboard) {
      await evaluate(`${select(selector)}.querySelector(':scope > summary').focus()`);
      await key('\uE007');
    } else await evaluate(`${select(selector)}.querySelector(':scope > summary').click()`);
    await waitFor(`${select(selector)}.open===${open}`);
    await idle();
    const requests = await json(`window.__surfaceProbe.requests.slice(${before})`);
    const unrelatedUpdateChecks = requests.filter(request => request.method === 'GET' && request.path === '/api/update/check');
    assert.deepEqual(requests.filter(request => !unrelatedUpdateChecks.includes(request)), [], `${selector} toggles without an API request`);
    if (unrelatedUpdateChecks.length) evidence.requests.push({ name: 'existing background update check', count: unrelatedUpdateChecks.length });
    if (keyboard) {
      assert.equal(await evaluate(`${select(selector)}.querySelector(':scope > summary')===document.activeElement`), true);
      evidence.keyboard.push(selector);
    }
  };
  const calendarGeometry = async label => {
    const details = '#analytics-calendar-body > details';
    await disclosure(details, false);
    const closed = await evaluate("document.querySelector('[data-module=audience]').getBoundingClientRect().height");
    await disclosure(details, true, true);
    const opened = await evaluate("document.querySelector('[data-module=audience]').getBoundingClientRect().height");
    assert.ok(Math.abs(opened - closed) < 1, `${label}: expanding calendar must not stretch the audience card (${closed} → ${opened})`);
    const region = await json(`(${regionMetrics})('.analytics-calendar-table-scroll')`);
    assert.ok(region.height <= 440 && region.scrollHeight > region.clientHeight, `${label}: bounded table scroll region ${JSON.stringify(region)}`);
    assert.equal(region.tabIndex, 0);
    assert.equal(region.role, 'region');
    assert.ok(region.label);
    assert.match(region.overflowY, /auto|scroll/);
    assert.equal(await evaluate("getComputedStyle(document.querySelector('.analytics-calendar-table-scroll thead')).position==='sticky'||getComputedStyle(document.querySelector('.analytics-calendar-table-scroll th')).position==='sticky'"), true);
    await evaluate("document.querySelector('.analytics-calendar-table-scroll').focus()");
    await key('\uE00F');
    await waitFor("document.querySelector('.analytics-calendar-table-scroll').scrollTop>0");
    const last = await evaluate("document.querySelector('.analytics-calendar-table-scroll tbody tr:last-child button').id");
    await evaluate(`document.getElementById(${JSON.stringify(last)}).focus()`);
    assert.equal(await evaluate(`document.activeElement.id===${JSON.stringify(last)}`), true);
    assert.equal(await evaluate("(()=>{const region=document.querySelector('.analytics-calendar-table-scroll').getBoundingClientRect(),last=document.activeElement.getBoundingClientRect();return last.top>=region.top&&last.bottom<=region.bottom+1;})()"), true, 'last date remains reachable by keyboard');
    evidence.geometry.push({ label, audienceClosed: closed, audienceOpened: opened, region, last });
    await evaluate("document.querySelector('.analytics-calendar-table-scroll').scrollTop=0");
    return last;
  };

  await evaluate(`(${installSurfaceProbe})()`);
  try {
    await evaluate("localStorage.setItem('analyticsQuality',JSON.stringify('range'))");
    await click('tab-analytics');
    await waitFor("!document.getElementById('analytics-refresh-btn').disabled && /失败|不可用/.test(document.getElementById('analytics-session-page-note').textContent)");
    await waitFor("document.querySelector('#analytics-audience-body .analytics-error') && document.getElementById('analytics-audience-body').getAttribute('aria-busy')==='false'");
    assert.equal(await evaluate("Boolean(document.querySelector('#analytics-calendar-body button[data-day]'))"), true, 'a session failure does not hide independent calendar data');
    await evaluate("window.__surfaceProbe.delayStats=false;window.__surfaceProbe.historyFailure='all';document.querySelector('input[name=analytics-range][value=\"30d\"]').click()");
    await waitFor("document.querySelector('#analytics-audience-body .analytics-error') && document.querySelector('#analytics-calendar-body .analytics-error') && !document.getElementById('analytics-refresh-btn').disabled");
    assert.doesNotMatch(await evaluate("document.getElementById('analytics-session-page-note').textContent"), /正在读取/);
    const errorDetails = '#analytics-audience-body .analytics-error-details';
    assert.equal(await evaluate(`${select(errorDetails)}.open`), false);
    assert.equal(await evaluate(`${select(errorDetails)}.textContent.includes(window.__surfaceProbe.error)`), true);
    assert.equal(await evaluate("document.querySelector('#analytics-audience-body .analytics-module-retry').disabled"), false);
    await matrix('errors', '[data-module=audience]', async () => {
      const action = await json("(()=>{const button=document.querySelector('#analytics-audience-body .analytics-module-retry'),bounds=button.getBoundingClientRect();return {height:bounds.height,visible:button.checkVisibility()};})()");
      assert.ok(action.height >= 44 && action.visible);
    });
    await disclosure(errorDetails, true, true);
    await setViewport(375, 'dark');
    assert.equal(await evaluate(`${select(errorDetails)}.scrollWidth<=${select(errorDetails)}.clientWidth+1`), true, 'long technical error wraps within the panel');
    await screenshot('error-details-375-dark', '[data-module=audience]');
    await disclosure(errorDetails, false);
    await evaluate("window.__surfaceProbe.historyFailure=''");
    await evaluate("document.querySelector('#analytics-audience-body .analytics-module-retry').click()");
    await relayIdle();
    assert.equal(await evaluate("document.querySelector('#analytics-audience-body .analytics-error')===null"), true);
    assert.doesNotMatch(await evaluate("document.getElementById('analytics-session-page-note').textContent"), /正在读取|失败/);

    await evaluate("document.querySelector('input[name=analytics-range][value=\"30d\"]').click()");
    await relayIdle();
    await setViewport(1440, 'dark');
    await calendarGeometry('30-day table');
    await matrix('audience-calendar', '[data-module=audience]', async () => {
      const region = await json(`(${regionMetrics})('.analytics-calendar-table-scroll')`);
      assert.ok(region.height <= 440 && region.scrollHeight > region.clientHeight);
      assert.ok(await evaluate("Math.min(...[...document.querySelectorAll('.analytics-calendar-table-scroll tbody button')].map(button=>button.getBoundingClientRect().height))>=44"));
    });
    await matrix('calendar-details', '[data-module=calendar]');
    await matrix('retention', '[data-module=overview]', async () => {
      await disclosure('.analytics-retention', true);
      const facts = await json("[...document.querySelectorAll('#analytics-retention-facts > div')].map(row=>({label:row.querySelector('dt').textContent,value:row.querySelector('dd').textContent}))");
      assert.equal(facts.length, 3);
      assert.match(facts.find(fact => fact.label.includes('原始')).value, /7/);
      assert.match(facts.find(fact => fact.label.includes('指标')).value, /365/);
      assert.match(facts.find(fact => fact.label.includes('明细')).value, /730/);
      assert.equal(await evaluate("document.querySelectorAll('#analytics-retention-tiers tbody tr').length"), 4);
      const recorder = await evaluate("document.getElementById('analytics-recorder-status').textContent");
      assert.match(recorder, /8\.5 MiB.*512 MiB/);
      assert.match(recorder, /WAL 0\.3 MiB/);
      assert.match(recorder, /汇总暂缓，保留较细数据/);
      await disclosure('.analytics-retention', false);
      assert.equal(await evaluate("document.getElementById('analytics-recorder-status').checkVisibility()"), true);
      assert.match(await evaluate("document.getElementById('analytics-recorder-status').textContent"), /本节点历史空间不足/);
      await disclosure('.analytics-retention', true);
    });
    await evaluate("window.__surfaceProbe.retentionMode='unknown'");
    await click('analytics-refresh-btn');
    await relayIdle();
    assert.equal(await evaluate("[...document.querySelectorAll('#analytics-retention-facts dd')].every(node=>/--|未知|未提供/.test(node.textContent))"), true);
    assert.match(await evaluate("document.getElementById('analytics-retention-tiers').textContent"), /暂无|未知|未提供|未返回/);
    await evaluate("window.__surfaceProbe.retentionMode='known'");
    await choose('analytics-long-range', '2y');
    await relayIdle();
    const year = String(new Date().getFullYear() - 1);
    await choose('analytics-calendar-year', year);
    await choose('analytics-calendar-month', '');
    await setViewport(1440, 'dark');
    assert.ok(await evaluate("document.querySelectorAll('.analytics-calendar-table-scroll tbody tr').length>300"));
    const returnId = await calendarGeometry('year table');
    await evaluate(`document.getElementById(${JSON.stringify(returnId)}).focus()`);
    const tableScrollBefore = await evaluate("document.querySelector('.analytics-calendar-table-scroll').scrollTop");
    const previous = await json("({scope:document.getElementById('analytics-scope').value,year:document.getElementById('analytics-calendar-year').value,month:document.getElementById('analytics-calendar-month').value,range:document.getElementById('analytics-range-label').textContent})");
    await click(returnId);
    await relayIdle();
    await click('analytics-range-back');
    await relayIdle();
    await waitFor(`document.activeElement.id===${JSON.stringify(returnId)}`);
    assert.equal(await evaluate("document.querySelector('#analytics-calendar-body > details').open"), true);
    assert.ok(Math.abs(await evaluate("document.querySelector('.analytics-calendar-table-scroll').scrollTop") - tableScrollBefore) < 2, 'calendar return preserves the bounded table position');
    assert.deepEqual(await json("({scope:document.getElementById('analytics-scope').value,year:document.getElementById('analytics-calendar-year').value,month:document.getElementById('analytics-calendar-month').value,range:document.getElementById('analytics-range-label').textContent})"), previous);

    await evaluate("window.__surfaceAudienceChart=document.getElementById('analytics-audience-chart');window.__surfaceProbe.historyFailure='all'");
    await click('analytics-refresh-btn');
    await waitFor("!document.getElementById('analytics-refresh-btn').disabled && document.querySelector('#analytics-audience-body [data-pending-note]')");
    assert.equal(await evaluate("document.getElementById('analytics-audience-chart')===window.__surfaceAudienceChart"), true, 'failed refresh retains the actual chart instance');
    assert.match(await evaluate("document.querySelector('#analytics-audience-body [data-pending-note]').textContent"), /刷新失败.*缓存/);
    assert.equal(await evaluate("document.querySelector('#analytics-audience-body [data-pending-note]').checkVisibility()"), true);
    await screenshot('cached-refresh-error-1440-dark', '[data-module=audience]');
    await evaluate("window.__surfaceProbe.historyFailure='sessions'");
    await click('analytics-refresh-btn');
    await waitFor("!document.getElementById('analytics-refresh-btn').disabled && /失败|不可用/.test(document.getElementById('analytics-session-page-note').textContent)");
    assert.doesNotMatch(await evaluate("document.getElementById('analytics-session-page-note').textContent"), /正在读取/);
    assert.equal(await evaluate("document.getElementById('analytics-audience-chart')===window.__surfaceAudienceChart"), true, 'session-only refresh failure retains the chart');
    assert.equal(await evaluate("document.querySelector('#analytics-audience-body [data-pending-note]').checkVisibility()"), true, 'dependent audience failure stays visible after other modules finish');
    await evaluate("window.__surfaceProbe.historyFailure=''");
    await click('analytics-refresh-btn');
    await relayIdle();
    assert.equal(await evaluate("document.querySelector('#analytics-audience-body [data-pending-note]')===null"), true);
    assert.doesNotMatch(await evaluate("document.getElementById('analytics-session-page-note').textContent"), /正在读取|失败/);

    await click('tab-settings');
    await waitFor("!document.getElementById('yt-cookie-status').textContent.includes('正在读取') && document.getElementById('config-interval').value!==''");
    const cookieContent = '# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t2147483647\tMOCK_SESSION\tsynthetic-ui-test';
    await evaluate(`document.getElementById('config-interval').value='47';document.getElementById('config-interval').dispatchEvent(new Event('input',{bubbles:true}));document.getElementById('yt-cookie-paste').value=${JSON.stringify(cookieContent)};document.getElementById('yt-cookie-paste').closest('details').open=true`);
    await matrix('cookie-actions', '#yt-cookie-upload', async (width, theme) => {
      const buttons = await json("(()=>{const save=document.getElementById('yt-cookie-save').getBoundingClientRect(),clear=document.getElementById('yt-cookie-clear').getBoundingClientRect();return {saveHeight:save.height,clearHeight:clear.height,gap:clear.top>=save.bottom?clear.top-save.bottom:clear.left-save.right};})()");
      assert.ok(buttons.gap >= 8 && buttons.saveHeight >= 44 && buttons.clearHeight >= 44, `${width}/${theme} Cookie action geometry ${JSON.stringify(buttons)}`);
      assert.ok(Math.abs(buttons.saveHeight - buttons.clearHeight) < 1);
      evidence.geometry.push({ label: `Cookie ${width}/${theme}`, ...buttons });
      assert.equal(await evaluate("document.getElementById('config-interval').value"), '47');
      assert.match(await evaluate("document.getElementById('yt-cookie-paste').value"), /synthetic-ui-test/);
    });
    await evaluate("document.getElementById('yt-cookie-save').focus()");
    await key('\uE004');
    assert.equal(await evaluate('document.activeElement.id'), 'yt-cookie-clear');
    await click('yt-cookie-save');
    await waitFor("document.getElementById('yt-cookie-status').textContent.includes('已加密保存 1 条') && !document.getElementById('yt-cookie-save').disabled");
    assert.equal(await evaluate("document.getElementById('yt-cookie-paste').value"), '');
    assert.equal(await evaluate("document.getElementById('config-interval').value"), '47');
    await click('yt-cookie-clear');
    await waitFor("document.getElementById('yt-cookie-status').textContent==='尚未保存 Cookie' && !document.getElementById('yt-cookie-clear').disabled");
    const cookieWrites = await json("window.__surfaceProbe.requests.filter(request=>request.path==='/api/youtube/cookies'&&request.method!=='GET')");
    assert.deepEqual(cookieWrites.map(request => request.method), ['POST', 'DELETE']);
    assert.equal(cookieWrites[1].cookie.expected_revision, cookieWrites[0].cookie.expected_revision + 1);
    assert.equal(await evaluate("document.getElementById('config-interval').value"), '47');
    await waitFor("!document.querySelector('#toast-region .notification')");

    await openNotifyPage({ evaluate, waitFor }, 'assistants/learning');
    await waitFor("document.querySelectorAll('.notify-learning-batch-row').length===20 && !document.getElementById('notify-learning-refresh').disabled");
    await disclosure('.notify-learning-batch-details', true, true);
    const batchTexts = await json("[...document.querySelectorAll('.notify-learning-batch-row')].map(row=>row.textContent)");
    assert.match(batchTexts[0], /已完成\s*1/);
    assert.match(batchTexts[0], /丢失\s*0/);
    assert.match(batchTexts[2], /未知/);
    assert.match(batchTexts[2], /用量尚未完成核对/);
    assert.match(batchTexts[2], /此记录未关联 Token 统计/);
    assert.match(batchTexts[3], /本次无新增/);
    assert.match(batchTexts[4], /资料或授权已变化，剩余步骤已结束/);
    assert.match(batchTexts[5], /整理未完成，没有有效结果/);
    assert.equal(await evaluate("document.querySelectorAll('.notify-learning-batch-row')[2].querySelector('[data-learning-usage]')===null"), true);
    await matrix('execution-history', '.notify-learning-batch-details', async (width, theme) => {
      const region = await json(`(${regionMetrics})('.notify-learning-batch-list')`);
      assert.ok(region.height < 800 && region.scrollHeight > region.clientHeight, `${width}/${theme} bounded batch list`);
      assert.equal(region.tabIndex, 0);
      assert.equal(region.role, 'region');
      assert.ok(region.label);
      const actions = await json("[...document.querySelectorAll('.notify-learning-batch-list [data-learning-usage]')].map(button=>({height:button.getBoundingClientRect().height,within:button.getBoundingClientRect().right<=innerWidth+1}))");
      assert.ok(actions.every(action => action.height >= 44 && action.within));
      const quietAction = await json("(()=>{const button=document.querySelector('.notify-learning-batch-list [data-learning-usage]'),style=getComputedStyle(button);return {background:style.backgroundColor,border:style.borderTopColor,shadow:style.boxShadow,color:style.color,surroundingColor:getComputedStyle(button.parentElement).color,label:button.textContent};})()");
      assert.ok(['transparent', 'rgba(0, 0, 0, 0)'].includes(quietAction.background), 'Token action has no filled button background');
      assert.ok(['transparent', 'rgba(0, 0, 0, 0)'].includes(quietAction.border), 'Token action has no visible box border');
      assert.equal(quietAction.shadow, 'none');
      assert.notEqual(quietAction.color, quietAction.surroundingColor, 'Token text keeps a visible action cue');
      assert.match(quietAction.label, /查看.*Token.*用量/);
    });
    await evaluate("document.querySelector('.notify-learning-batch-list').focus()");
    await key('\uE00F');
    await waitFor("document.querySelector('.notify-learning-batch-list').scrollTop>0");
    await evaluate("document.querySelector('.notify-learning-batch-row:last-child [data-learning-usage]').focus()");
    const lastBatch = await evaluate('document.activeElement.dataset.learningBatch');
    assert.equal(lastBatch, 'lb_surface_19');
    const scrollBefore = await evaluate("document.querySelector('.notify-learning-batch-list').scrollTop");
    await click('notify-learning-refresh');
    await waitFor("!document.getElementById('notify-learning-refresh').disabled && document.querySelectorAll('.notify-learning-batch-row').length===20");
    assert.ok(Math.abs(await evaluate("document.querySelector('.notify-learning-batch-list').scrollTop") - scrollBefore) < 2, 'batch refresh preserves scroll');
    assert.equal(await evaluate('document.activeElement.dataset.learningBatch'), lastBatch, 'batch refresh preserves the focused action');
    await evaluate("document.querySelector('[data-learning-batch=lb_surface_19]').click()");
    await waitFor("document.getElementById('view-analytics').classList.contains('is-active') && document.getElementById('analytics-usage').getAttribute('aria-busy')==='false' && !document.getElementById('usage-refresh').disabled");
    const usage = await json("window.__surfaceProbe.requests.filter(request=>request.path==='/api/history/ai-usage').at(-1)");
    const query = new URLSearchParams(usage.query);
    assert.equal(query.get('batch_id'), LEARNING_USAGE_FIXTURE_ID);
    assert.ok(Number(query.get('to')) - Number(query.get('from')) <= 730 * 86400);
    evidence.requests.push({ name: 'canonical batch navigation', batchId: query.get('batch_id'), from: query.get('from'), to: query.get('to') });
    assert.equal(await evaluate("document.getElementById('config-interval').value"), '47');
    evidence.requests.push({ name: 'Cookie writes', methods: cookieWrites.map(request => request.method), revisionAdvanced: true });
    await writeFile(join(captureDir, 'surface-redesign.json'), JSON.stringify({ passed: true, ...evidence,
      initialFailureRecovery: true, cachedChartRetained: true, failedPaginationTruthful: true, retentionUnknown: true,
      initialSessionsFailureVisible: true, batchFactsPreserved: true, batchScrollPreserved: true, calendarReturnPreserved: true, cookieDraftPreserved: true }, null, 2));
  } finally {
    await evaluate('window.fetch=window.__surfaceProbe.original');
  }
}
