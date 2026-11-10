import assert from 'node:assert/strict';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';

export async function checkAnalyticsRanges({ context, command, evaluate, waitFor, capture, captureDir, headerOnly = false }) {
  const click = async id => {
    assert.equal(await evaluate(`document.getElementById(${JSON.stringify(id)})?.checkVisibility()`), true, `visible control ${id}`);
    await evaluate(`document.getElementById(${JSON.stringify(id)}).click()`);
  };
  const choose = (id, value) => evaluate(`document.getElementById(${JSON.stringify(id)}).value=${JSON.stringify(value)};document.getElementById(${JSON.stringify(id)}).dispatchEvent(new Event('change',{bubbles:true}))`);
  const relayIdle = () => waitFor("!document.getElementById('analytics-refresh-btn').disabled && !document.getElementById('analytics-aud-session').disabled && document.querySelector('#analytics-calendar-body button[data-day]')");
  const usageIdle = () => waitFor("document.getElementById('analytics-usage').getAttribute('aria-busy')==='false' && !document.getElementById('usage-refresh').disabled");
  const installProbe = () => evaluate(`(() => {
    const original = window.fetch;
    const originalFillText = CanvasRenderingContext2D.prototype.fillText;
    const probe = window.__rangeProbe = {original, originalFillText, axisLabels:[], reads:[], active:0, peak:0, precision:false, summaries:[], sessionPages:[]};
    CanvasRenderingContext2D.prototype.fillText = function(text, horizontal, vertical, ...args) {
      if(this.canvas.closest('#analytics-audience-chart') && /^\\d{4}-\\d{2}$/.test(text)) probe.axisLabels.push({text,horizontal,vertical,width:this.measureText(text).width,canvas:this.canvas});
      return originalFillText.call(this,text,horizontal,vertical,...args);
    };
    window.fetch = async (...args) => {
      const url = new URL(typeof args[0]==='string'?args[0]:args[0].url, location.href);
      const history = url.pathname.startsWith('/api/history/');
      if (history) {probe.reads.push(url.pathname+url.search); probe.peak=Math.max(probe.peak,++probe.active);}
      try {
        const response = await original(...args);
        if (!history || !response.ok || response.status===304) return response;
        if (!['/api/history/status','/api/history/stats','/api/history/sessions','/api/history/summary'].includes(url.pathname)) return response;
        const body = await response.json();
        if (url.pathname.endsWith('/status')) Object.assign(body.data,{compaction_deferred:true,retention_upgrade_pending:true,space_pressure:true});
        if (url.pathname.endsWith('/summary')) probe.summaries.push(body.data);
        if (url.pathname.endsWith('/sessions')) probe.sessionPages.push(body.data);
        if (url.pathname.endsWith('/stats') && probe.precision && !url.searchParams.has('session')) {
          const from=Number(url.searchParams.get('from')),to=Number(url.searchParams.get('to'));
          const start=Math.floor(from/3600)*3600,end=Math.ceil(to/3600)*3600;
          body.data={version:2,resolution:'1h',step:3600,requested_range:{from,to},effective_range:{from:start,to:end},ts:[start,start+3600],series:{online:{mean:[12,18],min:[3,6],max:[24,36]},watched:{mean:[25,48],min:[20,40],max:[30,50]},bitrate:{mean:[5000,6000],min:[4000,5000],max:[6500,7000]}},missing_nodes:[]};
        }
        return new Response(JSON.stringify(body),{status:200,headers:{'Content-Type':'application/json'}});
      } finally {if (history) probe.active--;}
    };
  })()`);
  await installProbe();
  const latest = async part => new URL(await evaluate(`window.__rangeProbe.reads.findLast(path=>path.startsWith('/api/history/${part}?'))`), 'http://local');
  const evidence = [];
  try {
    await click('tab-analytics');
    await relayIdle();
    assert.match(await evaluate("document.getElementById('analytics-recorder-status').textContent"), /汇总暂缓，保留较细数据/);
    assert.match(await evaluate("document.getElementById('analytics-recorder-status').textContent"), /本节点历史空间不足/);
    for (const [preset, days] of [['90d', 90], ['1y', 365], ['2y', 730]]) {
      await choose('analytics-long-range', preset);
      await relayIdle();
      const query = (await latest('summary')).searchParams;
      assert.equal(Number(query.get('to')) - Number(query.get('from')), days * 86400);
      const labels = JSON.parse(await evaluate(`JSON.stringify((()=>{
        const summary=window.__rangeProbe.summaries.at(-1),from=${Number(query.get('from'))},to=${Number(query.get('to'))};
        const stamp=seconds=>new Date(seconds*1000).toLocaleString('sv-SE',{year:'numeric',month:'2-digit',day:'2-digit',hour:'2-digit',minute:'2-digit'});
        return {coverage:document.getElementById('analytics-coverage').textContent,selected:document.getElementById('analytics-range-label').textContent,coveredFrom:summary.coverage.from,expectedCoverage:stamp(Math.max(from,summary.coverage.from))+' ～ '+stamp(to),expectedSelected:stamp(from)+' ～ '+stamp(to)};
      })())`));
      assert.ok(labels.coverage.startsWith(`现存覆盖：${labels.expectedCoverage}`));
      assert.equal(labels.selected, `所选范围：${labels.expectedSelected}`);
      if (preset === '2y') assert.ok(Number(query.get('to')) - labels.coveredFrom > 728 * 86400, 'two-year fixture coverage must not retain its old 21-day metadata');
      evidence.push({ preset, query: Object.fromEntries(query), ...labels });
    }
    if (headerOnly) {
      for (const width of [320, 1440]) {
        await command('browsingContext.setViewport', { context, viewport: { width, height: 1100 }, devicePixelRatio: 1 });
        await evaluate("document.documentElement.classList.remove('light-theme');window.scrollTo(0,0)");
        assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'), true, `${width} coverage header width`);
      }
      await capture(join(captureDir, 'relay-coverage-1440-dark.png'));
      await writeFile(join(captureDir, 'history-range-validation.json'), JSON.stringify({ passed: true, ranges: evidence, explicitCoverage: true, selectedRangePreserved: true, requestPeak: await evaluate('window.__rangeProbe.peak') }, null, 2));
      assert.ok(await evaluate('window.__rangeProbe.peak<=2'));
      return;
    }
    const rankText = await evaluate("document.querySelector('[data-module=duration-rank]').textContent");
    await evaluate("document.getElementById('analytics-audience-chart').dispatchEvent(new KeyboardEvent('keydown',{key:'ArrowRight',bubbles:true}))");
    await waitFor("/\\d{4}-\\d{2}-\\d{2} \\d{2}:\\d{2}/.test(document.querySelector('#analytics-audience-body .analytics-chart-readout').textContent)");
    assert.match(rankText, /转播时长排行/);
    assert.equal(await evaluate('window.__rangeProbe.summaries.at(-1).kpis.sessions>500'), true);
    assert.equal(await evaluate('window.__rangeProbe.sessionPages.at(-1).items.length'), 50);
    assert.equal(await evaluate("document.querySelector('[data-module=audience] .analytics-session-pagination')===null"), true, 'record paging belongs to the dialog');
    await click('analytics-aud-detail');
    await waitFor("document.getElementById('analytics-detail').open && document.getElementById('analytics-detail-records').options.length>0");
    assert.equal(await evaluate("document.getElementById('analytics-session-next').disabled"), false);
    assert.equal(await evaluate("document.getElementById('analytics-session-next').closest('dialog').id"), 'analytics-detail');
    await click('analytics-session-next');
    await waitFor("document.getElementById('analytics-session-page-note').textContent.startsWith('第 2 页') && !document.getElementById('analytics-session-prev').disabled");
    assert.equal((await latest('sessions')).searchParams.has('cursor'), true);
    assert.equal(await evaluate("document.querySelector('[data-module=duration-rank]').textContent"), rankText, 'rankings do not depend on the visible session page');
    await click('analytics-session-prev');
    await waitFor("document.getElementById('analytics-session-page-note').textContent.startsWith('第 1 页')");
    await click('analytics-detail-close');
    await evaluate("const select=document.getElementById('analytics-aud-session');select.selectedIndex=1;select.dispatchEvent(new Event('change',{bubbles:true}))");
    await click('analytics-aud-detail');
    await waitFor("document.getElementById('analytics-detail').open && document.getElementById('analytics-detail-title').textContent==='已加载转播记录'");
    assert.match(await evaluate("document.getElementById('analytics-detail-body').textContent"), /本场其他分段可能在相邻页/);
    await click('analytics-detail-close');
    await choose('analytics-event-window', 'range');
    await waitFor("document.getElementById('analytics-events-title').textContent==='所选范围事件' && document.getElementById('analytics-event-next') && !document.getElementById('analytics-event-next').disabled");
    const eventQuery = (await latest('events')).searchParams;
    assert.equal(Number(eventQuery.get('to')) - Number(eventQuery.get('from')), 730 * 86400);
    assert.equal(eventQuery.get('limit'), '20');
    const firstEvents = await evaluate("document.getElementById('analytics-event-list').textContent");
    await click('analytics-event-next');
    await waitFor("document.querySelector('.analytics-event-pages').textContent.includes('第 2 页') && !document.getElementById('analytics-event-prev').disabled");
    assert.equal((await latest('events')).searchParams.has('cursor'), true);
    assert.ok(await evaluate("document.querySelectorAll('#analytics-event-list>li').length<=20"));
    await click('analytics-event-prev');
    await waitFor("document.querySelector('.analytics-event-pages').textContent.includes('第 1 页')");
    assert.equal(await evaluate("document.getElementById('analytics-event-list').textContent"), firstEvents);
    const year = String(new Date().getFullYear() - 1);
    await choose('analytics-calendar-year', year);
    await choose('analytics-calendar-month', `${year}-02`);
    const dayId = `analytics-calendar-day-${year}-02-01`;
    await click(dayId);
    await relayIdle();
    const dayQuery = (await latest('summary')).searchParams;
    assert.equal(Number(dayQuery.get('to')) - Number(dayQuery.get('from')), 86400);
    assert.equal(await evaluate("document.getElementById('analytics-range-back').hidden"), false);
    await click('analytics-range-back');
    await relayIdle();
    await waitFor(`document.activeElement.id===${JSON.stringify(dayId)}`);
    assert.equal(await evaluate("document.getElementById('analytics-calendar-month').value"), `${year}-02`);
    for (const width of [320, 375, 768, 1440]) for (const theme of ['dark', 'light']) {
      await evaluate('window.__rangeProbe.axisLabels=[]');
      await command('browsingContext.setViewport', { context, viewport: { width, height: 1100 }, devicePixelRatio: 1 });
      await evaluate(`document.documentElement.classList.toggle('light-theme',${theme === 'light'});window.scrollTo(0,0)`);
      await evaluate('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))');
      const overflow = await evaluate("JSON.stringify([...document.querySelectorAll('#view-analytics *')].filter(node=>node.getBoundingClientRect().right>innerWidth+1 && node.getBoundingClientRect().width>0).map(node=>({id:node.id,class:typeof node.className==='string'?node.className:node.tagName,right:node.getBoundingClientRect().right,width:node.getBoundingClientRect().width})).slice(0,12))");
      assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'), true, `${width}/${theme} relay page width ${overflow}`);
      const labels = JSON.parse(await evaluate("JSON.stringify([...new Map(window.__rangeProbe.axisLabels.filter(label=>label.canvas.isConnected).map(({text,horizontal,width})=>[horizontal,{text,horizontal,width}])).values()].sort((first,second)=>first.horizontal-second.horizontal))"));
      assert.ok(labels.length > 0, `${width}/${theme} long axis labels are painted`);
      for (let index = 1; index < labels.length; index++) assert.ok(labels[index].horizontal - labels[index - 1].horizontal >= (labels[index].width + labels[index - 1].width) / 2 + 8, `${width}/${theme} axis labels do not collide`);
      await capture(join(captureDir, `relay-range-${width}-${theme}.png`));
      if (width === 320) {
        await evaluate("document.getElementById('analytics-audience-body').scrollIntoView({block:'start'})");
        await capture(join(captureDir, `relay-axis-${width}-${theme}.png`));
      }
    }
    assert.ok(await evaluate('window.__rangeProbe.peak<=2'), 'all history paths share two request slots');
    await evaluate(`localStorage.setItem('analyticsRange',JSON.stringify({preset:'custom',from:${Number(dayQuery.get('from')) + 12801},to:${Number(dayQuery.get('from')) + 13800}}))`);
    await command('browsingContext.reload', { context, wait: 'complete' });
    await waitFor("document.documentElement.classList.contains('app-ready')");
    await installProbe();
    await evaluate('window.__rangeProbe.precision=true');
    await click('tab-analytics');
    await relayIdle();
    await click('analytics-refresh-btn');
    await relayIdle();
    assert.equal(await evaluate("document.getElementById('analytics-from').value"), `${year}-02-01`);
    assert.match(await evaluate("document.getElementById('analytics-audience-body').textContent"), /显示步长：每 1 小时 · 数据精度：每小时汇总/);
    assert.match(await evaluate("document.getElementById('analytics-audience-body').textContent"), /图表汇总覆盖/);
    const narrow = (await latest('stats')).searchParams;
    assert.equal(Number(narrow.get('to')) - Number(narrow.get('from')), 999);
    await capture(join(captureDir, 'history-coarse-edge-1440.png'));
    const rectangle = JSON.parse(await evaluate("JSON.stringify((()=>{const bounds=document.querySelector('#analytics-audience-chart .u-over').getBoundingClientRect();return {x:bounds.x,y:bounds.y,width:bounds.width,height:bounds.height};})())"));
    const pointer = (horizontal, vertical, duration = 0) => ({ type: 'pointerMove', origin: 'viewport', x: Math.round(horizontal), y: Math.round(vertical), duration });
    await command('input.performActions', { context, actions: [{ type: 'pointer', id: 'history-chart-pointer', parameters: { pointerType: 'mouse' }, actions: [pointer(rectangle.x + rectangle.width * .25, rectangle.y + rectangle.height / 2), { type: 'pointerDown', button: 0 }, pointer(rectangle.x + rectangle.width * .7, rectangle.y + rectangle.height / 2, 150), { type: 'pointerUp', button: 0 }] }] });
    await waitFor("document.getElementById('analytics-audience-interval') && !document.getElementById('analytics-audience-interval').hidden");
    const beforeZoom = await evaluate('window.__rangeProbe.reads.length');
    await click('analytics-audience-interval');
    await relayIdle();
    assert.ok(await evaluate('window.__rangeProbe.reads.length') > beforeZoom);
    const zoomed = (await latest('stats')).searchParams;
    assert.ok(Number(zoomed.get('from')) >= Number(narrow.get('from')) && Number(zoomed.get('to')) <= Number(narrow.get('to')));
    assert.ok(Number(zoomed.get('to')) - Number(zoomed.get('from')) < 999);
    await click('analytics-tab-usage');
    await usageIdle();
    await choose('usage-range', '730');
    await usageIdle();
    assert.equal(await evaluate("document.querySelectorAll('.usage-heatmap-day').length<=31"), true);
    await choose('usage-calendar-year', year);
    await choose('usage-calendar-month', `${year}-02`);
    await evaluate("document.getElementById('usage-heatmap-data').open=true");
    const usageDay = `usage-calendar-table-${year}-02-01`;
    await evaluate(`document.getElementById(${JSON.stringify(usageDay)}).focus()`);
    await command('input.performActions', { context, actions: [{ type: 'key', id: 'date-keyboard', actions: [{ type: 'keyDown', value: '\uE007' }, { type: 'keyUp', value: '\uE007' }] }] });
    await usageIdle();
    assert.equal(await evaluate("document.getElementById('usage-range').value"), 'custom');
    await click('usage-range-back');
    await usageIdle();
    await waitFor(`document.activeElement.id===${JSON.stringify(usageDay)}`);
    assert.equal(await evaluate("document.getElementById('usage-calendar-month').value"), `${year}-02`);
    for (const width of [320, 375, 768, 1440]) for (const theme of ['dark', 'light']) {
      await command('browsingContext.setViewport', { context, viewport: { width, height: 1100 }, devicePixelRatio: 1 });
      await evaluate(`document.documentElement.classList.toggle('light-theme',${theme === 'light'});document.getElementById('usage-heatmap').scrollIntoView({block:'start'})`);
      assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'), true, `${width}/${theme} page width`);
      assert.ok(await evaluate("document.querySelector('.usage-heatmap-day').getBoundingClientRect().height>=24"));
      await capture(join(captureDir, `history-range-${width}-${theme}.png`));
    }
    await command('browsingContext.setViewport', { context, viewport: { width: 375, height: 1100 }, devicePixelRatio: 1 });
    const touchId = `usage-calendar-day-${year}-02-01`;
    await evaluate(`document.getElementById(${JSON.stringify(touchId)}).scrollIntoView({block:'center'})`);
    const touchPoint = JSON.parse(await evaluate(`JSON.stringify((()=>{const bounds=document.getElementById(${JSON.stringify(touchId)}).getBoundingClientRect();return {x:Math.round(bounds.x+bounds.width/2),y:Math.round(bounds.y+bounds.height/2)};})())`));
    await command('input.performActions', { context, actions: [{ type: 'pointer', id: 'history-day-touch', parameters: { pointerType: 'touch' }, actions: [{ type: 'pointerMove', origin: 'viewport', ...touchPoint }, { type: 'pointerDown', button: 0 }, { type: 'pointerUp', button: 0 }] }] });
    await usageIdle();
    assert.equal(await evaluate("document.getElementById('usage-range').value"), 'custom');
    await click('usage-range-back');
    await usageIdle();
    await writeFile(join(captureDir, 'history-range-validation.json'), JSON.stringify({ passed: true, ranges: evidence, historicalDate: `${year}-02-01`, sessionsOver500: true, sessionPages: true, eventPages: true, stableRankings: true, customRestored: true, keyboardDayAndReturn: true, touchDayAndReturn: true, selectedIntervalRequery: Object.fromEntries(zoomed), coarseEdgeRange: Object.fromEntries(narrow), requestPeak: await evaluate('window.__rangeProbe.peak') }, null, 2));
  } finally {
    await evaluate('if(window.__rangeProbe){window.fetch=window.__rangeProbe.original;CanvasRenderingContext2D.prototype.fillText=window.__rangeProbe.originalFillText;delete window.__rangeProbe;}');
  }
}
