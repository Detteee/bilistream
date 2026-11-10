import assert from 'node:assert/strict';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';

function installHourlyDialogProbe() {
  const original = window.fetch;
  const probe = window.__hourlyDialogProbe = {
    original, requests: [], pages: [], detailReplies: [], hourly: [], nextPageMode: '',
    holdPage: false, holdDetail: false, releasePage: null, releaseDetail: null, marker: 100, originalNow: Date.now,
  };
  const frozenNow = Date.now();
  Date.now = () => frozenNow;
  const currentUtc = new Date().getUTCHours();
  probe.hourly = Array.from({ length: 24 }, (_, utc) => ({
    golive_share: utc === (currentUtc + 1) % 24 ? 0 : (utc + 1) / 300,
    interval_secs: utc === (currentUtc + 2) % 24 ? null : 90 + utc * 31,
  }));
  const response = body => new Response(JSON.stringify(body), { status: 200, headers: { 'Content-Type': 'application/json' } });
  window.fetch = async (...args) => {
    const url = new URL(typeof args[0] === 'string' ? args[0] : args[0].url, location.href);
    const method = args[1]?.method || args[0]?.method || 'GET';
    if (url.pathname.startsWith('/api/')) probe.requests.push({ path: url.pathname, query: url.search, method });
    const cursorPage = url.pathname === '/api/history/sessions' && url.searchParams.has('cursor');
    const pageMode = cursorPage ? probe.nextPageMode : '';
    if (cursorPage) probe.nextPageMode = '';
    if (cursorPage && probe.holdPage) {
      probe.holdPage = false;
      await new Promise(resolve => { probe.releasePage = resolve; });
    }
    if (pageMode === 'error') return new Response(JSON.stringify({ success: false, message: '示例记录页读取失败' }), { status: 503, headers: { 'Content-Type': 'application/json' } });
    const source = await original(...args);
    const hourly = url.pathname === '/api/youtube/keys';
    const page = url.pathname === '/api/history/sessions' && !url.searchParams.has('id');
    const detail = url.pathname === '/api/history/stats' && url.searchParams.has('session');
    const events = url.pathname === '/api/history/events';
    if (!source.ok || source.status === 304 || !(hourly || page || detail || events)) return source;
    const body = await source.json();
    if (hourly) body.data.playlist = { ...body.data.playlist, by_hour: true, hours: probe.hourly, golives: 120, golives_needed: 50 };
    if (page) {
      if (pageMode === 'empty') body.data = { ...body.data, items: [], next_cursor: null };
      if (pageMode === 'missing') body.data.missing_nodes = [{ node_id: 'sg-3', reason: 'timeout' }];
      if (pageMode === 'last') body.data.next_cursor = null;
      probe.pages.push({ query: url.search, items: body.data.items, next: body.data.next_cursor, mode: pageMode });
    }
    if (events && body.data.items?.length && probe.pages[0]?.items?.length) {
      const loaded = new Set(probe.pages[0].items.map(row => row.id));
      const oldest = probe.pages[0].items.at(-1);
      const desired = { ...oldest, id: 'local:3f9a1c2b:1', eid: 'local-1', started_at: oldest.started_at - 200 * 86400 };
      probe.detached = desired;
      body.data.items.unshift({ id: 'local:3f9a1c2b:99999', at: Number(url.searchParams.get('to')) - 3,
        node: 'local', session_id: desired.id, kind: 'stream.ended', severity: 'info',
        title: '示例历史场次详情', detail: '超出本页的单条记录' });
      probe.detachedOutsidePage = !loaded.has(desired.id);
    }
    if (detail) {
      const marker = ++probe.marker;
      if (probe.holdDetail) {
        probe.holdDetail = false;
        await new Promise(resolve => { probe.releaseDetail = resolve; });
      }
      const start = body.data.ts?.[0] || Math.floor(Date.now() / 1000) - 180;
      body.data = { ...body.data, ts: [start, start + 60, start + 120], resolution: '1m', step: 60,
        series: Object.fromEntries(['online', 'watched', 'bitrate', 'fps', 'speed'].map(name => [name, {
          mean: [marker, marker + 1, marker + 2], min: [marker - 1, marker, marker + 1], max: [marker + 1, marker + 2, marker + 3],
        }])) };
      probe.detailReplies.push({ session: url.searchParams.get('session'), marker });
    }
    return response(body);
  };
}

export async function checkHourlyDialog({ context, command, evaluate, waitFor, capture, captureDir }) {
  const element = id => `document.getElementById(${JSON.stringify(id)})`;
  const json = async expression => JSON.parse(await evaluate(`JSON.stringify(${expression})`));
  const idle = () => evaluate('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))');
  const click = async id => {
    assert.equal(await evaluate(`${element(id)}?.checkVisibility()`), true, `visible control ${id}`);
    assert.equal(await evaluate(`${element(id)}.disabled`), false, `enabled control ${id}`);
    await evaluate(`${element(id)}.click()`);
  };
  const choose = async (id, value) => {
    assert.equal(await evaluate(`${element(id)}?.checkVisibility()`), true, `visible select ${id}`);
    await evaluate(`${element(id)}.value=${JSON.stringify(value)};${element(id)}.dispatchEvent(new Event('change',{bubbles:true}))`);
  };
  const key = value => command('input.performActions', { context, actions: [{ type: 'key', id: 'hourly-dialog-key', actions: [{ type: 'keyDown', value }, { type: 'keyUp', value }] }] });
  const viewport = async (width, theme) => {
    await command('browsingContext.setViewport', { context, viewport: { width, height: 1100 }, devicePixelRatio: 1 });
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme === 'light'})`);
    await idle();
  };
  const relayIdle = () => waitFor("!document.getElementById('analytics-refresh-btn').disabled && document.querySelector('#analytics-audience-chart') && !document.getElementById('analytics-aud-detail').hidden");
  const detailIdle = () => waitFor("document.getElementById('analytics-detail').open && document.getElementById('analytics-detail-records').options.length>0 && document.querySelector('#analytics-detail-body #analytics-detail-aud-chart') && document.getElementById('analytics-detail-pagination').getAttribute('aria-busy')!=='true'");
  const screenshot = async (name, selector, dialog = false) => {
    if (!dialog) await evaluate(`document.querySelector(${JSON.stringify(selector)}).scrollIntoView({block:'start',behavior:'instant'});window.scrollBy({top:-(Math.max(...[...document.querySelectorAll('.appbar,.tabbar')].map(node=>node.getBoundingClientRect().bottom))+20),behavior:'instant'})`);
    await capture(join(captureDir, `${name}.png`));
    evidence.screenshots.push(`${name}.png`);
  };
  const pageNumber = expected => waitFor(`${element('analytics-session-page-note')}.textContent.startsWith(${JSON.stringify(`第 ${expected} 页`)}) && !${element('analytics-detail-records')}.disabled`);
  const selected = () => evaluate(`${element('analytics-detail-records')}.value`);
  const detailSignature = () => evaluate(`${element('analytics-detail-body')}.textContent`);
  const assertStatsMatch = async () => {
    const matchExpression = "(()=>{const selection=document.getElementById('analytics-detail-records').value,marker=document.getElementById('analytics-detail-aud-chart')?._spec?.stats?.series?.online?.mean?.[0],reply=window.__hourlyDialogProbe.detailReplies.find(item=>item.marker===marker),page=window.__hourlyDialogProbe.pages.findLast(item=>item.items.some(row=>(row.broadcast_id||`session:${row.id}`)===selection)),members=page?.items.filter(row=>(row.broadcast_id||`session:${row.id}`)===selection).map(row=>String(row.id)).sort()||[];return {selection,session:reply?.session,marker,withinSelection:!!reply&&JSON.stringify(reply.session.split(',').sort())===JSON.stringify(members)};})()";
    await waitFor(`(${matchExpression}).withinSelection`);
    const match = await json(matchExpression);
    assert.equal(match.withinSelection, true, 'detail samples belong to the selected broadcast on its accepted page');
    evidence.details.push(match);
  };
  const evidence = { screenshots: [], geometry: [], details: [], checks: [] };
  await evaluate(`(${installHourlyDialogProbe})()`);
  try {
    await click('tab-settings');
    await waitFor("!document.getElementById('youtube-hours-chart').hidden && document.querySelectorAll('#youtube-hours-chart .hours-chart-col').length===48 && document.getElementById('system-config-feedback').dataset.state==='ready'");
    await evaluate("document.getElementById('config-interval').value='47';document.getElementById('config-interval').dispatchEvent(new Event('input',{bubbles:true}))");
    assert.equal(await evaluate("document.querySelector('#youtube-hours-chart table,#youtube-hours-chart details,.hours-chart-table')===null"), true);
    const labels = await json("[...document.querySelectorAll('#youtube-hours-chart .hours-chart-col')].map(node=>node.getAttribute('aria-label'))");
    const expected = await json("(()=>{const offset=Math.round(-new Date().getTimezoneOffset()/60),hours=window.__hourlyDialogProbe.hourly;return Array.from({length:24},(_,hour)=>{const row=hours[((hour-offset)%24+24)%24];return `${hour}:00，开播 ${Math.round(row.golive_share*100)}%，轮询 ${row.interval_secs?`每 ${row.interval_secs}s`:'暂停'}`;});})()");
    assert.deepEqual(labels.slice(0, 24), expected);
    assert.deepEqual(labels.slice(24), expected);
    assert.equal(await evaluate("document.querySelectorAll('#youtube-hours-chart .hours-chart-col.is-current').length"), 2);
    for (const theme of ['dark', 'light']) for (const width of [320, 375, 768, 1440]) {
      await viewport(width, theme);
      await evaluate("document.getElementById('youtube-hours-chart').scrollIntoView({block:'center',behavior:'instant'})");
      const countBefore = await evaluate('window.__hourlyDialogProbe.requests.length');
      for (const hour of [0, 12, 23]) {
        await evaluate('document.activeElement.blur()');
        await evaluate(`document.querySelectorAll('#youtube-hours-chart .hours-chart-col')[${hour}].focus()`);
        await waitFor("!document.querySelector('#youtube-hours-chart .hours-chart-tip').hidden");
        await idle();
        assert.equal(await evaluate("document.querySelector('#youtube-hours-chart .hours-chart-tip').textContent"), labels[hour].replaceAll('，', ' · '));
        const bounds = await json("(()=>{const figure=document.getElementById('youtube-hours-chart').getBoundingClientRect(),tip=document.querySelector('#youtube-hours-chart .hours-chart-tip').getBoundingClientRect();return {left:tip.left,right:tip.right,width:tip.width,figureLeft:figure.left,figureRight:figure.right,text:document.querySelector('#youtube-hours-chart .hours-chart-tip').textContent,focused:document.activeElement.getAttribute('aria-label')};})()");
        assert.ok(bounds.left >= Math.max(0,bounds.figureLeft)-1 && bounds.right <= Math.min(width,bounds.figureRight)+1, `${width}/${theme} focus tooltip wraps inside figure ${JSON.stringify(bounds)}`);
      }
      const hoverIndex = width === 320 ? 1 : 22;
      const point = await json(`(()=>{const bounds=document.querySelectorAll('#youtube-hours-chart .hours-chart-col')[${hoverIndex}].getBoundingClientRect();return {x:Math.round(bounds.x+bounds.width/2),y:Math.round(bounds.y+bounds.height/2)};})()`);
      await command('input.performActions', { context, actions: [{ type: 'pointer', id: 'hourly-pointer', parameters: { pointerType: 'mouse' }, actions: [{ type: 'pointerMove', origin: 'viewport', ...point }] }] });
      await waitFor(`document.querySelector('#youtube-hours-chart .hours-chart-tip').textContent===${JSON.stringify(labels[hoverIndex].replaceAll('，', ' · '))}`);
      await evaluate('document.activeElement.blur()');
      const metrics = await json("(()=>{const figure=document.getElementById('youtube-hours-chart'),bounds=figure.getBoundingClientRect();return {height:bounds.height,width:bounds.width,bars:figure.querySelectorAll('.hours-chart-col').length,pageWidth:document.documentElement.scrollWidth,viewport:innerWidth};})()");
      assert.ok(metrics.height < 350 && metrics.pageWidth <= width + 1, `${width}/${theme} compact histogram ${JSON.stringify(metrics)}`);
      assert.equal(await evaluate("document.getElementById('config-interval').value"), '47');
      const requests = await json(`window.__hourlyDialogProbe.requests.slice(${countBefore})`);
      assert.deepEqual(requests.filter(row => row.path !== '/api/update/check'), [], 'bar hover/focus is presentation only');
      evidence.geometry.push({ name: 'hourly', width, theme, ...metrics });
      if ([375, 1440].includes(width)) {
        await screenshot(`hourly-histograms-${width}-${theme}`, '#youtube-hours-chart');
        await command('input.performActions', { context, actions: [{ type: 'pointer', id: 'hourly-pointer', parameters: { pointerType: 'mouse' }, actions: [{ type: 'pointerMove', origin: 'viewport', x: 1, y: 1 }] }] });
        await evaluate('document.activeElement.blur()');
        await evaluate("document.querySelector('#youtube-hours-chart .hours-chart-col').focus()");
        await idle();
        await capture(join(captureDir, `hourly-details-${width}-${theme}.png`));
        assert.equal(await evaluate("document.querySelector('#youtube-hours-chart .hours-chart-tip').hidden"), false, 'focused hourly tooltip remains visible in screenshot');
        evidence.screenshots.push(`hourly-details-${width}-${theme}.png`);
        await evaluate('document.activeElement.blur()');
      }
    }
    await viewport(1440, 'dark');
    await evaluate("document.querySelectorAll('#youtube-hours-chart .hours-chart-col')[23].focus()");
    await viewport(320, 'light');
    await idle();
    assert.equal(await evaluate("(()=>{const tip=document.querySelector('#youtube-hours-chart .hours-chart-tip').getBoundingClientRect(),figure=document.getElementById('youtube-hours-chart').getBoundingClientRect();return tip.left>=figure.left-1&&tip.right<=figure.right+1;})()"), true, 'open tooltip follows responsive figure resize');
    await click('tab-analytics');
    await relayIdle();
    await choose('analytics-long-range', '2y');
    await relayIdle();
    const rangeTotals = await evaluate("document.getElementById('analytics-kpis').textContent");
    const rankTotals = await evaluate("document.querySelector('[data-module=duration-rank]').textContent");
    const rangeLabel = await evaluate("document.getElementById('analytics-range-label').textContent");
    assert.equal(await evaluate("document.querySelector('[data-module=audience] .analytics-session-pagination')===null"), true);
    assert.equal(await evaluate("document.getElementById('analytics-aud-session').value"), '');
    await viewport(1440, 'dark');
    await screenshot('audience-without-pagination-1440-dark', '[data-module=audience]');
    await click('analytics-aud-detail');
    await detailIdle();
    assert.equal(await evaluate("document.getElementById('analytics-detail-records').closest('dialog').id"), 'analytics-detail');
    assert.equal(await evaluate("document.getElementById('analytics-detail-pagination').closest('dialog').id"), 'analytics-detail');
    assert.equal(await evaluate("document.getElementById('analytics-detail-body').contains(document.getElementById('analytics-detail-records'))"), false);
    await assertStatsMatch();
    const firstSelection = await selected();
    const firstDetail = await detailSignature();
    for (const theme of ['dark', 'light']) for (const width of [320, 375, 768, 1440]) {
      await viewport(width, theme);
      const metrics = await json("(()=>{const dialog=document.getElementById('analytics-detail'),footer=document.getElementById('analytics-detail-pagination'),bounds=dialog.getBoundingClientRect(),foot=footer.getBoundingClientRect(),select=document.getElementById('analytics-detail-records').getBoundingClientRect();return {left:bounds.left,right:bounds.right,top:bounds.top,bottom:bounds.bottom,footerTop:foot.top,footerBottom:foot.bottom,footerHeight:foot.height,selectLeft:select.left,selectRight:select.right,pagerVisible:footer.checkVisibility(),buttonHeights:[...footer.querySelectorAll('button')].map(button=>button.getBoundingClientRect().height)};})()");
      assert.ok(metrics.left >= 0 && metrics.right <= width + 1 && metrics.top >= 0 && metrics.bottom <= 1101, `${width}/${theme} bounded dialog ${JSON.stringify(metrics)}`);
      assert.ok(metrics.pagerVisible && metrics.footerTop >= metrics.top && metrics.footerBottom <= 1101, `${width}/${theme} footer visible`);
      assert.ok(metrics.selectLeft >= metrics.left && metrics.selectRight <= metrics.right + 1);
      assert.ok(metrics.buttonHeights.every(height => height >= 44));
      evidence.geometry.push({ name: 'dialog', width, theme, ...metrics });
      if ([375, 1440].includes(width)) await screenshot(`records-dialog-${width}-${theme}`, '#analytics-detail', true);
    }
    await viewport(1440, 'dark');
    assert.equal(await evaluate("document.getElementById('analytics-session-prev').disabled"), true);
    await click('analytics-session-next');
    await pageNumber(2);
    await detailIdle();
    assert.notEqual(await selected(), firstSelection);
    assert.notEqual(await detailSignature(), firstDetail);
    await assertStatsMatch();
    assert.equal(await evaluate("document.getElementById('analytics-kpis').textContent"), rangeTotals);
    assert.equal(await evaluate("document.querySelector('[data-module=duration-rank]').textContent"), rankTotals);
    const secondSelection = await selected();
    const secondDetail = await detailSignature();
    await evaluate("document.getElementById('analytics-refresh-btn').click()");
    await pageNumber(2);
    await detailIdle();
    assert.equal(await selected(), secondSelection, 'same-range refresh retains the open dialog record page');
    await evaluate("window.__hourlyDialogProbe.nextPageMode='error'");
    await click('analytics-session-next');
    await waitFor("/失败/.test(document.getElementById('analytics-session-page-note').textContent) && !document.getElementById('analytics-session-next').disabled");
    assert.equal(await selected(), secondSelection);
    assert.equal(await detailSignature(), secondDetail);
    await click('analytics-session-next');
    await pageNumber(3);
    await detailIdle();
    await assertStatsMatch();
    await evaluate("window.__hourlyDialogProbe.nextPageMode='missing'");
    await click('analytics-session-next');
    await pageNumber(4);
    await detailIdle();
    assert.equal(await evaluate("document.getElementById('analytics-session-next').disabled"), true);
    assert.match(await evaluate("document.getElementById('analytics-session-page-note').textContent"), /缺失|部分/);
    await click('analytics-session-prev');
    await pageNumber(3);
    await detailIdle();
    await click('analytics-session-prev');
    await pageNumber(2);
    await detailIdle();
    await click('analytics-detail-close');
    await waitFor("!document.getElementById('analytics-detail').open");
    await evaluate("document.querySelector('input[name=analytics-range][value=\"30d\"]').click()");
    await relayIdle();
    await click('analytics-aud-detail');
    await detailIdle();
    await evaluate("window.__hourlyDialogProbe.nextPageMode='empty'");
    await click('analytics-session-next');
    await waitFor("document.getElementById('analytics-session-page-note').textContent.startsWith('第 2 页') && document.getElementById('analytics-detail-pagination').getAttribute('aria-busy')!=='true'");
    await waitFor("/没有|无.*记录|未找到/.test(document.getElementById('analytics-detail-body').textContent)");
    assert.equal(await evaluate("document.getElementById('analytics-detail-records').options.length"), 0);
    assert.equal(await evaluate("document.getElementById('analytics-session-prev').disabled"), false);
    assert.equal(await evaluate("document.getElementById('analytics-session-next').disabled"), true);
    await click('analytics-detail-close');
    await waitFor("!document.getElementById('analytics-detail').open");
    await click('analytics-aud-detail');
    await waitFor("document.getElementById('analytics-detail').open && /没有|无.*记录|未找到/.test(document.getElementById('analytics-detail-body').textContent)");
    assert.equal(await evaluate("document.getElementById('analytics-session-prev').disabled"), false, 'empty page can close/reopen and navigate back');
    await click('analytics-session-prev');
    await pageNumber(1);
    await detailIdle();
    await click('analytics-detail-close');
    await waitFor("!document.getElementById('analytics-detail').open");
    await choose('analytics-long-range', '90d');
    await relayIdle();
    await click('analytics-aud-detail');
    await detailIdle();
    await evaluate("window.__hourlyDialogProbe.holdPage=true");
    await click('analytics-session-next');
    await waitFor('!!window.__hourlyDialogProbe.releasePage');
    await click('analytics-detail-close');
    await waitFor("!document.getElementById('analytics-detail').open");
    await evaluate('window.__hourlyDialogProbe.releasePage();window.__hourlyDialogProbe.releasePage=null');
    await idle();
    assert.equal(await evaluate("document.getElementById('analytics-detail').open"), false, 'late page cannot reopen closed dialog');
    await click('analytics-aud-detail');
    await detailIdle();
    await evaluate("(()=>{window.__hourlyDialogProbe.holdDetail=true;const select=document.getElementById('analytics-detail-records');select.selectedIndex=Math.min(2,select.options.length-1);select.dispatchEvent(new Event('change',{bubbles:true}));})()");
    await waitFor('!!window.__hourlyDialogProbe.releaseDetail');
    await evaluate("(()=>{const select=document.getElementById('analytics-detail-records');select.selectedIndex=Math.min(3,select.options.length-1);select.dispatchEvent(new Event('change',{bubbles:true}));})()");
    await detailIdle();
    const rapidSelection = await selected();
    await evaluate('window.__hourlyDialogProbe.releaseDetail();window.__hourlyDialogProbe.releaseDetail=null');
    await idle();
    assert.equal(await selected(), rapidSelection);
    await assertStatsMatch();
    await click('analytics-detail-close');
    await waitFor("!document.getElementById('analytics-detail').open");
    await evaluate("(()=>{const select=document.getElementById('analytics-aud-session');select.selectedIndex=2;select.dispatchEvent(new Event('change',{bubbles:true}));})()");
    const chartSelection = await evaluate("document.getElementById('analytics-aud-session').value");
    await click('analytics-aud-detail');
    await detailIdle();
    assert.equal(await selected(), chartSelection);
    await evaluate("document.getElementById('analytics-detail-close').focus()");
    await key('\uE00C');
    await waitFor("!document.getElementById('analytics-detail').open");
    await click('analytics-aud-detail');
    await detailIdle();
    await evaluate("window.__hourlyDialogProbe.holdPage=true");
    await click('analytics-session-next');
    await waitFor('!!window.__hourlyDialogProbe.releasePage');
    await evaluate("document.querySelector('input[name=analytics-range][value=\"7d\"]').click()");
    await waitFor("!document.getElementById('analytics-detail').open");
    await evaluate('window.__hourlyDialogProbe.releasePage();window.__hourlyDialogProbe.releasePage=null');
    await relayIdle();
    assert.equal(await evaluate("document.getElementById('analytics-detail').open"), false);
    assert.notEqual(await evaluate("document.getElementById('analytics-range-label').textContent"), rangeLabel);
    await click('analytics-aud-detail');
    await detailIdle();
    assert.equal(await evaluate("document.getElementById('analytics-session-prev').disabled && document.getElementById('analytics-session-next').disabled"), true, 'single-page record range has no adjacent pages');
    await click('analytics-detail-close');
    await choose('analytics-long-range', '2y');
    await relayIdle();
    await choose('analytics-event-window', 'range');
    await waitFor("[...document.querySelectorAll('#analytics-event-list .analytics-event')].some(node=>node.textContent.includes('示例历史场次详情'))");
    assert.equal(await evaluate('window.__hourlyDialogProbe.detachedOutsidePage'), true);
    await evaluate("[...document.querySelectorAll('#analytics-event-list .analytics-event')].find(node=>node.textContent.includes('示例历史场次详情')).click()");
    await waitFor("document.getElementById('analytics-detail').open && !document.getElementById('analytics-detail-body').textContent.includes('正在加载')");
    assert.equal(await evaluate("document.getElementById('analytics-detail-pagination').hidden"), true);
    assert.equal(await evaluate("document.getElementById('analytics-detail-navigation').hidden"), true);
    await click('analytics-detail-close');
    assert.equal(await evaluate("document.getElementById('config-interval').value"), '47');
    evidence.checks.push('24 exact hourly values in both histograms', 'hover and keyboard details without requests', 'compact hourly footprint without table',
      'dialog ownership and responsive visible paging', 'aggregate and selected entry', 'page-to-record samples match',
      'failed page retains accepted record and retries', 'partial and empty pages honest', 'close and range changes reject late replies',
      'rapid record selection rejects old samples', 'detached event lookup hides range paging', 'range totals and rankings unchanged');
    await writeFile(join(captureDir, 'hourly-dialog.json'), JSON.stringify({ passed: true, ...evidence }, null, 2));
  } finally {
    await evaluate('if(window.__hourlyDialogProbe){window.__hourlyDialogProbe.releasePage?.();window.__hourlyDialogProbe.releaseDetail?.();window.fetch=window.__hourlyDialogProbe.original;Date.now=window.__hourlyDialogProbe.originalNow;}');
  }
}
