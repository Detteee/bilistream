import assert from 'node:assert/strict';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';

export async function checkUsageTrendMapping({ context, command, evaluate, waitFor, capture, captureDir }) {
  await evaluate("document.getElementById('tab-analytics').click()");
  await waitFor("Boolean(document.getElementById('usage-purposes'))");
  await evaluate("document.getElementById('analytics-tab-usage').click()");
  await waitFor("document.getElementById('analytics-usage').getAttribute('aria-busy')==='false' && Boolean(document.querySelector('#usage-chart canvas'))");
  const snapshot = JSON.parse(await evaluate(`(async () => {
    const resources = performance.getEntriesByType('resource');
    const path = resources.findLast(entry => new URL(entry.name).pathname === '/api/history/ai-usage').name;
    const payload = (await (await fetch(path)).json()).data;
    return JSON.stringify({path, payload, timezone: Intl.DateTimeFormat().resolvedOptions().timeZone, offset: -new Date().getTimezoneOffset()});
  })()`));
  const buckets = snapshot.payload.buckets;
  const evidence = [];
  for (const theme of ['dark', 'light']) {
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme === 'light'});document.getElementById('usage-chart').scrollIntoView({block:'center'})`);
    await waitFor("Boolean(document.querySelector('#usage-chart canvas'))");
    const canvas = JSON.parse(await evaluate(`JSON.stringify((() => {
      const host = document.getElementById('usage-chart');
      const graph = host.querySelector('canvas');
      const overlay = host.querySelector('.u-over').getBoundingClientRect();
      const bounds = graph.getBoundingClientRect();
      const scale = graph.width / bounds.width;
      const brush = graph.getContext('2d');
      const pixels = brush.getImageData(0,0,graph.width,graph.height);
      const style = getComputedStyle(host);
      const probe = document.createElement('canvas').getContext('2d');
      const colors = ['--teal','--brand','--warn'].map(name => {
        probe.clearRect(0,0,1,1);
        probe.fillStyle = style.getPropertyValue(name).trim();
        probe.fillRect(0,0,1,1);
        return [...probe.getImageData(0,0,1,1).data].slice(0,3);
      });
      const rows = [...document.querySelectorAll('#usage-trend-data tbody tr')];
      const measured = rows.map((row,index) => {
        const center = overlay.left + (index+.5) / rows.length * overlay.width;
        const column = Math.round((center-bounds.left)*scale);
        const top = Math.ceil((overlay.top-bounds.top)*scale);
        const bottom = Math.floor((overlay.bottom-bounds.top)*scale);
        const counts = [0,0,0];
        for(let height=top;height<bottom;height++) {
          const offset=(height*graph.width+column)*4;
          const color=colors.findIndex(tone=>tone.every((value,channel)=>pixels.data[offset+channel]===value));
          if(color>=0)counts[color]++;
        }
        return {index,center,counts,height:counts.reduce((sum,count)=>sum+count,0),cells:[...row.children].map(cell=>cell.textContent)};
      });
      return {plot:{left:overlay.left,top:overlay.top,width:overlay.width,height:overlay.height},scale,colors,measured};
    })())`));
    assert.equal(canvas.measured.length, buckets.length);
    const maxTotal = Math.max(...buckets.map(bucket => bucket.totals.total_tokens), 1);
    for (const row of canvas.measured) {
      const bucket = buckets[row.index];
      const totals = bucket.totals;
      const known = totals.known_total_attempts > 0;
      const expected = known ? canvas.plot.height * canvas.scale * totals.total_tokens / (maxTotal * 1.12) : 0;
      assert.ok(Math.abs(row.height - expected) <= 2, `${theme} bucket ${row.index} canvas height ${row.height}, expected ${expected}`);
      assert.equal(row.cells[1], known ? totals.allocated_input_tokens.toLocaleString('zh-CN') : '—');
      assert.equal(row.cells[2], known ? totals.allocated_output_tokens.toLocaleString('zh-CN') : '—');
      assert.equal(row.cells[3], known ? totals.unallocated_tokens.toLocaleString('zh-CN') : '—');
      await command('input.performActions', { context, actions: [{ type: 'pointer', id: 'trend-mouse', parameters: { pointerType: 'mouse' }, actions: [{ type: 'pointerMove', x: Math.round(row.center), y: Math.round(canvas.plot.top + canvas.plot.height / 2), duration: 0 }] }] });
      const mouseReadout = await evaluate("document.getElementById('usage-chart-readout').textContent");
      assert.ok(mouseReadout.startsWith(row.cells[0]), `${theme} cursor maps to bucket ${row.index}: ${mouseReadout}`);
      if (known) assert.ok(mouseReadout.includes(`已分配输入 ${row.cells[1]}`));
      else assert.ok(mouseReadout.includes(totals.attempts ? '总量未知' : '未记录请求'));
      evidence.push({ theme, index: row.index, at: bucket.at, table: row.cells, pixelHeight: row.height, expectedPixelHeight: expected, colors: row.counts, mouseReadout });
    }
    await evaluate("document.getElementById('usage-chart').focus()");
    for (const [value, index] of [['\uE011', 0], ['\uE010', buckets.length - 1]]) {
      await command('input.performActions', { context, actions: [{ type: 'key', id: 'trend-keys', actions: [{ type: 'keyDown', value }, { type: 'keyUp', value }] }] });
      const text = await evaluate("document.getElementById('usage-chart-readout').textContent");
      assert.ok(text.startsWith(canvas.measured[index].cells[0]), `keyboard first/last ${theme}`);
    }
    await capture(join(captureDir, `usage-trend-mapping-${theme}.png`));
  }
  await writeFile(join(captureDir, 'trend-mapping.json'), JSON.stringify({ passed: true, source: snapshot.path, timezone: snapshot.timezone, offset: snapshot.offset, query: snapshot.payload.query, buckets: evidence }, null, 2));
  console.log(`Usage trend mapping: ${buckets.length} buckets × 2 themes verified against canvas pixels, table, mouse cursor and keyboard first/last.`);
}
