import assert from 'node:assert/strict';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';

export async function checkUsageHeatmap({ context, command, evaluate, waitFor, capture, captureDir }) {
  const click = id => evaluate(`document.getElementById(${JSON.stringify(id)}).click()`);
  const idle = () => waitFor("document.getElementById('analytics-usage')?.getAttribute('aria-busy')==='false' && !document.getElementById('usage-refresh').disabled");
  const key = value => command('input.performActions', { context, actions: [{ type: 'key', id: 'heatmap-keyboard', actions: [{ type: 'keyDown', value }, { type: 'keyUp', value }] }] });
  const snapshot = async () => JSON.parse(await evaluate(`JSON.stringify({
    info: document.getElementById('usage-heatmap-info').textContent,
    status: document.getElementById('usage-heatmap-status').textContent,
    cells: [...document.querySelectorAll('.usage-heatmap-day')].map(cell => ({date:cell.dataset.day,state:cell.dataset.state,level:cell.dataset.level,title:cell.title})),
    rows: [...document.querySelectorAll('#usage-heatmap-table tbody tr')].map(row=>[...row.cells].map(cell=>cell.textContent)),
    queries: window.__heatmapProbe.reads,
  })`));
  await evaluate(`(() => {
    const originalFetch = window.fetch;
    const originalOffset = Date.prototype.getTimezoneOffset;
    const originalNow = Date.now;
    const fixedNow = Date.now();
    const probe = window.__heatmapProbe = {mode:'states',reads:[],payload:null,originalFetch,originalOffset,originalNow};
    Date.prototype.getTimezoneOffset = () => -345;
    Date.now = () => fixedNow;
    window.fetch = async (...args) => {
      const url = new URL(typeof args[0] === 'string' ? args[0] : args[0].url, location.href);
      if (url.pathname.startsWith('/api/history/')) probe.reads.push(url.pathname);
      const response = await originalFetch(...args);
      if (url.pathname !== '/api/history/ai-usage') return response;
      if (probe.mode === 'error') return new Response(JSON.stringify({success:false,message:'heatmap controlled read failure'}), {status:500,headers:{'Content-Type':'application/json'}});
      if (!response.ok || response.status === 304) return response;
      const body = await response.json();
      const payload = body.data;
      const blank = () => Object.fromEntries(Object.keys(payload.totals).map(name => [name,name==='overflow'?false:0]));
      const values = [null,null,0,100,400,200,0,50];
      payload.totals = blank();
      payload.buckets.forEach((bucket,index) => {
        bucket.totals = blank();
        const totals = bucket.totals;
        if (index > 0 && index < values.length) {
          totals.attempts = index === 3 ? 2 : 1;
          totals.known_total_attempts = index === 1 ? 0 : 1;
          totals.unknown_total_attempts = index === 1 || index === 3 ? 1 : 0;
          totals.pending_attempts = index === 1 ? 1 : 0;
          totals.failed_attempts = index === 3 ? 1 : 0;
          totals.total_tokens = values[index] || 0;
          totals.unallocated_tokens = totals.total_tokens;
        }
        for (const field of Object.keys(totals)) if (field !== 'overflow') payload.totals[field] += totals[field];
      });
      payload.partial = true;
      payload.missing_nodes = [{node_id:'heatmap-unavailable-node',reason:'timeout'}];
      if (probe.mode === 'overflow') payload.totals.overflow = payload.buckets[3].totals.overflow = true;
      if (probe.mode === 'unsupported') payload.step = 7200;
      probe.payload = payload;
      return new Response(JSON.stringify(body), {status:200,headers:{'Content-Type':'application/json'}});
    };
  })()`);
  const evidence = [];
  try {
    await click('tab-analytics');
    await waitFor("Boolean(document.getElementById('usage-heatmap'))");
    await click('analytics-tab-usage');
    await idle();
    const initial = await snapshot();
    assert.match(initial.info, /UTC\+05:45/);
    assert.deepEqual(initial.cells.slice(0, 5).map(cell => cell.state), ['empty', 'unknown', 'zero', 'known', 'known']);
    assert.deepEqual(initial.cells.slice(0, 5).map(cell => cell.level), ['', '', '', '1', '4']);
    assert.deepEqual(initial.rows.slice(0, 5).map(row => row[2]), ['未记录请求', '总量未知', '已知 0 Token', '已知 100 Token', '已知 400 Token']);
    assert.match(initial.cells[1].title, /1 次进行中/);
    assert.match(initial.cells[3].title, /1 次总量未知 · 1 次未成功/);
    assert.equal(await evaluate("Boolean(document.querySelector('#usage-chart canvas')) && document.querySelectorAll('#usage-request-rows tbody tr').length===25"), true);
    assert.match(await evaluate("document.getElementById('usage-coverage').textContent"), /heatmap-unavailable-node/);
    assert.match(await evaluate("document.querySelector('.usage-heatmap-scale').textContent"), /当前范围内相对量级，单日最高 400 Token/);
    assert.equal(await evaluate("document.querySelectorAll('.usage-heatmap-padding[data-state]').length"), 0);
    const accepted = JSON.parse(await evaluate('JSON.stringify(window.__heatmapProbe.payload)'));
    assert.equal(initial.cells[0].date, new Date((accepted.buckets[0].at + 345 * 60) * 1000).toISOString().slice(0, 10));
    assert.equal(initial.rows.reduce((total, row) => total + Number(row[3]), 0), accepted.totals.attempts);
    assert.equal(initial.rows.reduce((total, row) => total + Number(row[4]), 0), accepted.totals.unknown_total_attempts);
    await evaluate("document.querySelector('#usage-heatmap-data > summary').focus()");
    await key('\uE007');
    assert.equal(await evaluate("document.getElementById('usage-heatmap-data').open"), true);
    await key('\uE004');
    assert.equal(await evaluate('document.activeElement.id'), 'usage-heatmap-table');
    const beforeLocal = await evaluate('window.__heatmapProbe.reads.length');
    await evaluate("document.querySelector('.usage-heatmap-day').click(); Date.prototype.getTimezoneOffset=window.__heatmapProbe.originalOffset");
    for (const width of [320, 375, 768, 1440]) for (const theme of ['dark', 'light']) {
      await command('browsingContext.setViewport', { context, viewport: { width, height: 1100 }, devicePixelRatio: 1 });
      await evaluate(`document.documentElement.classList.toggle('light-theme',${theme === 'light'});document.getElementById('usage-heatmap').scrollIntoView({block:'start'});window.scrollBy(0,-100)`);
      await waitFor("Boolean(document.querySelector('#usage-chart canvas'))");
      const view = JSON.parse(await evaluate(`JSON.stringify({
        overflow:document.documentElement.scrollWidth>innerWidth+1,
        focus:document.activeElement.id,open:document.getElementById('usage-heatmap-data').open,
        summaryHeight:document.querySelector('#usage-heatmap-data > summary').getBoundingClientRect().height,
        colors:[...document.querySelectorAll('.usage-heatmap-day')].slice(0,5).map(cell=>({background:getComputedStyle(cell).backgroundColor,border:getComputedStyle(cell).borderStyle})),
      })`));
      assert.equal(view.overflow, false, `${width}/${theme} page width`);
      assert.equal(view.open, true);
      assert.equal(view.focus, 'usage-heatmap-table');
      assert.ok(view.summaryHeight >= 44, `${width}/${theme} daily table target`);
      assert.notEqual(view.colors[2].background, view.colors[4].background, `${width}/${theme} zero/positive tones`);
      assert.deepEqual((await snapshot()).cells, initial.cells, 'theme and machine offset changes preserve accepted values');
      await capture(join(captureDir, `usage-heatmap-${width}-${theme}.png`));
      evidence.push({ width, theme, ...view });
    }
    assert.equal(await evaluate('window.__heatmapProbe.reads.length'), beforeLocal, 'cell/table/theme/viewport actions have no history reads');
    await evaluate(`Date.prototype.getTimezoneOffset=()=>-345;
      window.__heatmapProbe.firstCell=document.querySelector('.usage-heatmap-day');
      window.__heatmapProbe.table=document.getElementById('usage-heatmap-table').firstElementChild;
      document.getElementById('usage-heatmap-table').focus();`);
    await click('usage-refresh');
    await idle();
    assert.equal(await evaluate("window.__heatmapProbe.firstCell===document.querySelector('.usage-heatmap-day') && window.__heatmapProbe.table===document.getElementById('usage-heatmap-table').firstElementChild"), true, 'identical summary preserves day cells and table');
    assert.equal(await evaluate("document.getElementById('usage-heatmap-data').open && document.activeElement.id==='usage-heatmap-table'"), true);
    await evaluate("window.__heatmapProbe.mode='error'");
    await click('usage-refresh');
    await idle();
    assert.match((await snapshot()).status, /刷新失败，保留上次/);
    assert.deepEqual((await snapshot()).cells, initial.cells);
    await evaluate("document.getElementById('usage-purpose').value='vision';document.getElementById('usage-purpose').dispatchEvent(new Event('change',{bubbles:true}))");
    await idle();
    assert.match((await snapshot()).status, /读取失败，请刷新/);
    assert.equal(await evaluate("document.querySelector('.usage-heatmap-figure').hidden && document.getElementById('usage-heatmap-data').hidden"), true, 'new-query failure does not show a zero grid');
    for (const mode of ['overflow', 'unsupported']) {
      await evaluate(`window.__heatmapProbe.mode=${JSON.stringify(mode)}`);
      await click('usage-refresh');
      await idle();
      if (mode === 'overflow') {
        assert.equal((await snapshot()).cells[3].state, 'overflow');
        assert.ok((await snapshot()).cells.every(cell => cell.level === ''));
        assert.match(await evaluate("document.querySelector('.usage-heatmap-scale').textContent"), /计数超出可靠/);
      } else {
        assert.match((await snapshot()).status, /当前分桶不能按日展示/);
        assert.equal(await evaluate("document.querySelector('.usage-heatmap-figure').hidden"), true);
      }
      assert.equal(await evaluate("Boolean(document.querySelector('#usage-chart canvas')) && Boolean(document.querySelector('#usage-request-rows tbody tr'))"), true, `${mode} keeps original trend/details`);
    }
    await writeFile(join(captureDir, 'heatmap-validation.json'), JSON.stringify({ passed: true, query: accepted.query, states: initial, layouts: evidence, noExtraReads: true, retainedSamePayload: true, staleAndError: true, overflow: true, unsupported: true }, null, 2));
    console.log('Daily usage heatmap: accepted offset, receipt states, query bounds, accessible table, retained DOM/focus, zero local-action reads and 320/375/768/1440 themes passed.');
  } finally {
    await evaluate("window.fetch=window.__heatmapProbe.originalFetch;Date.prototype.getTimezoneOffset=window.__heatmapProbe.originalOffset;Date.now=window.__heatmapProbe.originalNow;delete window.__heatmapProbe");
  }
}
