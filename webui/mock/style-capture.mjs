import assert from 'node:assert/strict';
import { spawn, execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { fileURLToPath } from 'node:url';
import { createMockServer } from './server.mjs';
import { openNotifyPage } from './notify-navigation-tools.mjs';

const product = fileURLToPath(new URL('../../', import.meta.url));
const publicPage = process.argv.includes('--public');
const output = resolve(process.argv[2] || '/tmp/bilistream-style-current');
assert.ok(output.startsWith('/tmp/'), 'visual evidence belongs under /tmp');
await mkdir(output, { recursive: true });
const server = createMockServer({ publicPage });
await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
const base = `http://127.0.0.1:${server.address().port}`;
if (!publicPage) await fetch(`${base}/mock/notify-mode?mode=bot-takeover`);
const management = publicPage ? null : { success: true, data: await (await fetch(`${base}/api/channels`)).json() };
const profile = await mkdtemp(join(tmpdir(), 'bilistream-style-firefox-'));
const browser = spawn(process.env.FIREFOX || 'firefox', ['--headless', '--no-remote', '--profile', profile, '--remote-debugging-port', '0']);
const report = { product, publicPage, started: new Date().toISOString(), fixture: 'synthetic existing mock; external images use local icon; managed rows use mock channels', layouts: [], screenshots: [], violations: [], browserErrors: [], blockedWrites: [], assets: {} };
const pages = ['overview', 'manage', 'settings', 'logs', 'analytics', 'notify'];
const destinations = ['overview', 'notifications/account', 'notifications/rules', 'notifications/groups', 'notifications/appearance', 'notifications/advanced', 'assistants/qq', 'assistants/bili', 'assistants/common', 'assistants/memory', 'assistants/learning', 'resources/models', 'resources/persona', 'resources/knowledge', 'resources/stickers', 'resources/search'];
let socket;
let command;
let context;
let page = 'overview';
let theme = 'dark';
let width = 1440;
const persist = () => writeFile(join(output, 'style-validation.json'), JSON.stringify(report, null, 2) + '\n');
try {
  const sourceDirectory = publicPage ? 'webui/public-src' : 'webui/src';
  const originalHtml = execFileSync('git', ['show', `9c54a6e:${sourceDirectory}/index.html`], { cwd: product, encoding: 'utf8' });
  const currentHtml = await readFile(join(product, sourceDirectory, 'index.html'), 'utf8');
  const symbols = html => [...html.matchAll(/<symbol\b[\s\S]*?<\/symbol>/g)].map(match => match[0]);
  assert.deepEqual(symbols(currentHtml), symbols(originalHtml), 'original detailed SVG sprite survives unchanged');
  const ids = html => new Set([...html.matchAll(/\bid="([^"]+)"/g)].map(match => match[1]));
  const currentIds = ids(currentHtml);
  report.assets.removedIds = [...ids(originalHtml)].filter(id => !currentIds.has(id));
  assert.deepEqual(report.assets.removedIds, [], 'all original static control IDs remain');
  report.assets.originalSymbolCount = symbols(originalHtml).length;
  report.assets.originalStaticIdCount = ids(originalHtml).size;
  for (const name of ['shared.css', 'styles.css', 'responsive.css', 'index.html']) {
    report.assets[name] = createHash('sha256').update(await readFile(join(product, 'webui/dist', name))).digest('hex');
  }
  if (publicPage) for (const name of ['index.html', 'public.css']) report.assets[`public-${name}`] = createHash('sha256').update(await readFile(join(product, 'webui/public-dist', name))).digest('hex');
  const address = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error('Firefox startup timeout')), 20000);
    const read = data => { const match = data.toString().match(/WebDriver BiDi listening on (ws:\/\/[^\s]+)/); if (match) { clearTimeout(timer); resolve(match[1]); } };
    browser.stdout.on('data', read); browser.stderr.on('data', read); browser.once('error', reject);
  });
  socket = new WebSocket(`${address}/session`);
  await new Promise((resolve, reject) => { socket.onopen = resolve; socket.onerror = reject; });
  let sequence = 0;
  const pending = new Map();
  socket.onmessage = ({ data }) => {
    const message = JSON.parse(data), call = pending.get(message.id);
    if (!call) return;
    pending.delete(message.id); clearTimeout(call.timer);
    message.type === 'error' ? call.reject(new Error(message.message)) : call.resolve(message.result);
  };
  command = (method, params) => new Promise((resolve, reject) => {
    const id = ++sequence;
    const timer = setTimeout(() => { pending.delete(id); reject(new Error(`BiDi timeout: ${method}`)); }, 20000);
    pending.set(id, { resolve, reject, timer }); socket.send(JSON.stringify({ id, method, params }));
  });
  await command('session.new', { capabilities: {} });
  ({ context } = await command('browsingContext.create', { type: 'tab' }));
  const placeholder = (await readFile(join(product, 'webui/src/icon.png'))).toString('base64');
  socket.addEventListener('message', ({ data }) => {
    const event = JSON.parse(data);
    if (event.method === 'log.entryAdded' && event.params.level === 'error' && event.params.type === 'javascript') report.browserErrors.push(event.params.text);
    if (event.method !== 'network.beforeRequestSent' || !event.params.isBlocked) return;
    const request = event.params.request, url = new URL(request.url);
    const respond = (statusCode, type, value, contentType) => command('network.provideResponse', { request: request.request, statusCode,
      headers: [{ name: 'Content-Type', value: { type: 'string', value: contentType } }], body: { type, value } });
    let operation;
    if (url.origin !== base) operation = respond(200, 'base64', placeholder, 'image/png');
    else if (!['GET', 'HEAD'].includes(request.method)) {
      report.blockedWrites.push({ method: request.method, path: url.pathname });
      operation = respond(405, 'string', '{"success":false,"message":"Visual capture is read only"}', 'application/json');
    } else if (url.pathname === '/api/manage/channels') operation = respond(200, 'string', JSON.stringify(management), 'application/json');
    else operation = command('network.continueRequest', { request: request.request });
    operation.catch(error => report.browserErrors.push(error.message));
  });
  await command('session.subscribe', { events: ['network.beforeRequestSent', 'log.entryAdded'] });
  await command('network.addIntercept', { phases: ['beforeRequestSent'], contexts: [context] });
  const evaluate = async expression => {
    const result = await command('script.evaluate', { expression, target: { context }, awaitPromise: true });
    if (result.type === 'exception') throw new Error(result.exceptionDetails.text);
    return result.result?.value;
  };
  const pause = milliseconds => new Promise(resolve => setTimeout(resolve, milliseconds));
  const waitFor = async expression => {
    for (let attempt = 0; attempt < 120; attempt++) { if (await evaluate(expression)) return; await pause(100); }
    throw new Error(`UI condition timed out: ${expression}`);
  };
  const viewport = async (nextWidth, nextTheme) => {
    width = nextWidth; theme = nextTheme;
    await command('browsingContext.setViewport', { context, viewport: { width, height: 1100 }, devicePixelRatio: 1 });
    await evaluate(`if(document.documentElement.classList.contains('light-theme')!==${theme === 'light'})document.getElementById('${publicPage ? 'themeToggle' : 'theme-toggle'}').click();window.scrollTo(0,0)`);
    await pause(120);
  };
  const click = async selector => {
    assert.equal(await evaluate(`Boolean(document.querySelector(${JSON.stringify(selector)})?.checkVisibility())`), true, `visible control ${selector}`);
    await evaluate(`document.querySelector(${JSON.stringify(selector)}).click()`);
    await pause(80);
  };
  const openPage = async name => {
    page = name; await click(`#tab-${page}`);
    await waitFor(`document.getElementById('view-${page}').classList.contains('is-active')`);
    if (page === 'notify') await waitFor("document.getElementById('notify-settings').dataset.navigationBound==='true' && !document.getElementById('notify-llm-model').disabled");
    if (page === 'settings') await waitFor("document.getElementById('system-config-feedback').dataset.state==='ready'");
    if (page === 'manage') await waitFor("document.getElementById('channels-content').dataset.loaded==='true'");
    if (page === 'analytics') {
      await waitFor("document.querySelectorAll('#analytics-aud-session option').length>3");
      await waitFor("document.querySelectorAll('#analytics-calendar-body .analytics-heatmap .analytics-heat[data-fail]').length>0");
    }
  };
  const screenshot = async name => {
    await evaluate('window.scrollTo(0,0)'); await pause(100);
    const { data } = await command('browsingContext.captureScreenshot', { context, origin: 'document' });
    const filename = `${name}.png`;
    await writeFile(join(output, filename), Buffer.from(data, 'base64'));
    report.screenshots.push({ name, page, theme, width, file: filename });
  };
  const inspect = async name => {
    const result = JSON.parse(await evaluate(`JSON.stringify((() => {
      const root=${publicPage ? "document.querySelector('.public-shell')" : `document.getElementById('view-${page}')`};
      const visible=element=>element.checkVisibility({checkOpacity:true,checkVisibilityCSS:true});
      const ids=[...document.querySelectorAll('[id]')].map(element=>element.id);
      const duplicateIds=ids.filter((id,index)=>ids.indexOf(id)!==index);
      const major=[...root.querySelectorAll('button.btn-primary,button.btn-fill,.public-switch-button,#notify-workspace-nav button,#save-system-config-btn,#reload-system-config-btn,#channel-submit-btn,#area-submit-btn,#refresh-logs-btn,#notify-log-refresh-btn')].filter(visible);
      const shortTargets=major.filter(element=>element.getBoundingClientRect().height<43.9).map(element=>({id:element.id,text:element.textContent.trim().slice(0,60),height:element.getBoundingClientRect().height}));
      const overflow=[...root.querySelectorAll('*')].filter(visible).filter(element=>{const box=element.getBoundingClientRect();return box.left < -1 || box.right > innerWidth+1;}).slice(0,12).map(element=>({id:element.id,tag:element.tagName,class:String(element.className)}));
      const styles=getComputedStyle(document.documentElement);
      const tokens=Object.fromEntries(['--primary-fill','--primary-fill-hover','--primary-ink','--net-axis','--net-cache-start','--net-push-end','--net-bar-axis-mix','--net-bar-tip-mix','--net-legend-rx','--net-legend-tx'].map(name=>[name,styles.getPropertyValue(name).trim()]));
      const menu=root.querySelector('[data-notify-menu]:not([hidden])');
      const selected=menu?.querySelector('[aria-current="page"]');
      const menuBox=menu?.getBoundingClientRect();
      const selectedBox=selected?.getBoundingClientRect();
      const activeSubnavVisible=!selected || selectedBox.left>=menuBox.left-1 && selectedBox.right<=menuBox.right+1;
      const calendar=root.querySelector('#analytics-calendar-body');
      const calendarFigure=calendar?.querySelector('figure');
      const outline=element=>{
        const box=element.getBoundingClientRect();
        const after=getComputedStyle(element,'::after');
        return {title:element.title,legend:element.closest('li')?.textContent.trim(),visible:visible(element),width:box.width,height:box.height,content:after.content,
          borders:['Top','Right','Bottom','Left'].map(side=>({width:after['border'+side+'Width'],style:after['border'+side+'Style'],color:after['border'+side+'Color']}))};
      };
      const calendarAnomalies=calendar ? {
        cells:[...calendar.querySelectorAll('.analytics-heatmap .analytics-heat[data-fail]')].map(outline),
        legend:[...calendar.querySelectorAll('.analytics-legend .analytics-heat[data-fail]')].map(outline),
        figure:{role:calendarFigure?.getAttribute('role'),tabIndex:calendarFigure?.tabIndex,label:calendarFigure?.getAttribute('aria-label')}
      } : null;
      const labelledBy=root.getAttribute('aria-labelledby');
      return {documentWidth:document.documentElement.scrollWidth,viewportWidth:innerWidth,duplicateIds,shortTargets,overflow,tokens,
        activeSubnavVisible,calendarAnomalies,
        pageIntroCount:document.querySelectorAll('.view .page-heading').length,
        notificationShortcutCount:document.querySelectorAll('#view-notify [data-notify-external="logs"],#view-notify [data-notify-external="usage"]').length,
        pageAccessibility:{role:root.getAttribute('role'),tabIndex:root.tabIndex,labelledBy,label:document.getElementById(labelledBy)?.textContent.trim()},
        notificationHeadingFocusable:Boolean(root.querySelector('#notify-page-title[tabindex="-1"]')?.checkVisibility()),
        visibleControlCount:[...root.querySelectorAll('button,input,select,textarea,a[href],summary')].filter(visible).length,
        spriteSymbols:document.querySelectorAll('svg symbol').length,svgUses:[...root.querySelectorAll('svg use')].filter(element=>visible(element.ownerSVGElement)).map(element=>element.getAttribute('href')),
        images:[...root.querySelectorAll('img')].filter(visible).length,charts:root.querySelectorAll('.analytics-uplot,.usage-trend-chart').length,
        headings:[...root.querySelectorAll('h1,h2,h3,h4')].filter(visible).map(element=>element.textContent.trim()),notifyPage:document.getElementById('notify-settings')?.dataset.notifyPage};
    })())`));
    report.layouts.push({ name, page, theme, width, ...result });
    if (result.documentWidth > result.viewportWidth + 1) report.violations.push({ name, issue: 'document-overflow', documentWidth: result.documentWidth, viewportWidth: width, overflow: result.overflow });
    if (result.duplicateIds.length) report.violations.push({ name, issue: 'duplicate-ids', ids: result.duplicateIds });
    if (width <= 375 && result.shortTargets.length) report.violations.push({ name, issue: 'primary-target-height', controls: result.shortTargets });
    if (!result.activeSubnavVisible) report.violations.push({ name, issue: 'active-subnav-offscreen' });
    if (!publicPage) {
      assert.equal(result.pageIntroCount, 0, `${name} repeated main-page introductions removed`);
      assert.equal(result.notificationShortcutCount, 0, `${name} duplicate notification shortcuts removed`);
      assert.equal(result.pageAccessibility.role, 'tabpanel', `${name} original tab panel role retained`);
      assert.equal(result.pageAccessibility.tabIndex, -1, `${name} original programmatic focus retained`);
      assert.equal(result.pageAccessibility.labelledBy, `tab-${page}`, `${name} original navigation label retained`);
      assert.ok(result.pageAccessibility.label, `${name} page keeps an accessible name`);
      if (page === 'notify') assert.equal(result.notificationHeadingFocusable, true, `${name} internal notification heading remains focusable`);
      if (page === 'analytics') {
        const anomalies = result.calendarAnomalies;
        assert.ok(anomalies?.cells.length > 0, `${name} fixture renders actual anomalous calendar days`);
        assert.equal(anomalies.legend.length, 1, `${name} calendar anomaly legend retained`);
        assert.equal(anomalies.legend[0].legend, '有异常', `${name} anomaly meaning remains labelled`);
        const color = theme === 'dark' ? 'rgb(243, 139, 168)' : 'rgb(184, 63, 87)';
        for (const marker of [...anomalies.cells, ...anomalies.legend]) {
          assert.ok(marker.visible && marker.width > 0 && marker.height > 0, `${name} anomaly marker renders visibly`);
          assert.equal(marker.content, '""', `${name} anomaly outline pseudo-element renders`);
          for (const border of marker.borders) assert.deepEqual(border, { width: '2px', style: 'solid', color }, `${name} actual day and legend use a red outline`);
        }
        assert.equal(anomalies.figure.role, 'group', `${name} calendar accessible group retained`);
        assert.equal(anomalies.figure.tabIndex, 0, `${name} calendar keyboard stop retained`);
        assert.ok(anomalies.figure.label, `${name} calendar accessible summary retained`);
      }
    }
    const expected = theme === 'dark'
      ? ['#9caedc','#aebee8','#1b2234','#f962a0','#fcf3c4','#aa96f9','71%','63%','#fcf3c4','#aa96f9']
      : ['#4e5d8a','#414f78','#ffffff','#747ca9','#2d89a8','#b84a6b','100%','100%','#315e9f','#9f3758'];
    assert.deepEqual(Object.values(result.tokens), expected, `${name} primary and original network colors`);
    await persist();
  };
  await command('browsingContext.setViewport', { context, viewport: { width, height: 1100 }, devicePixelRatio: 1 });
  await command('browsingContext.navigate', { context, url: base, wait: 'complete' });
  if (publicPage) {
    page = 'public';
    await waitFor("document.querySelectorAll('.stream-card').length===2 && document.querySelectorAll('.cluster-node-network').length>0");
    if (await evaluate("document.getElementById('public-fold-trigger').getAttribute('aria-expanded')!=='true'")) await click('#public-fold-trigger');
    for (const nextTheme of ['dark', 'light']) for (const nextWidth of [1440, 375, 320, 768]) {
      await viewport(nextWidth, nextTheme);
      await inspect(`public-${theme}-${width}`);
      if ([1440, 375].includes(width)) await screenshot(`public-${theme}-${width}`);
      assert.equal(await evaluate("document.querySelectorAll('.stream-card').length===2 && document.querySelectorAll('.cluster-node-network').length>0"), true);
      assert.equal(await evaluate("[...document.styleSheets].some(sheet=>sheet.href?.endsWith('/styles.css'))"), false, 'public must not load admin stylesheet');
    }
  } else {
  await waitFor("document.documentElement.classList.contains('app-ready') && document.querySelectorAll('.stream-card').length===3");
  for (const nextTheme of ['dark', 'light']) for (const nextWidth of [1440, 375, 320, 768]) {
    await viewport(nextWidth, nextTheme);
    for (const name of pages) {
      await openPage(name);
      await inspect(`${name}-${theme}-${width}`);
      if ([1440, 375].includes(width)) await screenshot(`${name}-${theme}-${width}`);
    }
    await openPage('notify');
    for (const destination of destinations) {
      await openNotifyPage({ evaluate, waitFor }, destination);
      await pause(80);
      const name = `notify-${destination.replaceAll('/', '-')}-${theme}-${width}`;
      await inspect(name);
      if ([1440, 375].includes(width)) await screenshot(name);
    }
  }
  await viewport(1440, 'dark');
  await openPage('settings');
  await evaluate("[...document.querySelectorAll('#view-settings details')].filter(element=>element.checkVisibility()).forEach(element=>{if(!element.open)element.querySelector('summary').click()})");
  await screenshot('settings-expanded-dark-1440');
  await inspect('settings-expanded-dark-1440');
  await openPage('manage');
  await click('#channels-content button');
  await waitFor("document.getElementById('channel-name').readOnly");
  await screenshot('manage-channel-editor-dark-1440');
  await openPage('notify');
  await openNotifyPage({ evaluate, waitFor }, 'resources/models');
  await click('#notify-llm-model-choose');
  await waitFor("document.getElementById('notify-llm-provider-browser').checkVisibility()");
  await screenshot('notify-model-browser-dark-1440');
  await click('#notify-llm-provider-browser-close');
  await click('#notify-llm-provider-edit-p1');
  await screenshot('notify-provider-editor-dark-1440');
  await click('#notify-llm-provider-cancel-p1');
  await openNotifyPage({ evaluate, waitFor }, 'resources/knowledge');
  await evaluate("[...document.querySelectorAll('#notify-llm-knowledge-list button')].find(button=>button.textContent==='打开').click()");
  await waitFor("!document.getElementById('notify-llm-knowledge-editor').hidden");
  await screenshot('notify-knowledge-editor-dark-1440');
  await inspect('notify-knowledge-editor-dark-1440');
  await openPage('analytics');
  await evaluate("const select=document.getElementById('analytics-aud-session');select.selectedIndex=1;select.dispatchEvent(new Event('change',{bubbles:true}));document.getElementById('analytics-aud-detail').click()");
  await waitFor("document.getElementById('analytics-detail').checkVisibility()");
  await screenshot('analytics-session-dialog-dark-1440');
  await click('#analytics-detail-close');
  }
  report.passed = report.violations.length === 0 && report.browserErrors.length === 0 && report.blockedWrites.length === 0;
  console.log(JSON.stringify({ layouts: report.layouts.length, screenshots: report.screenshots.length, violations: report.violations, browserErrors: report.browserErrors, blockedWrites: report.blockedWrites }));
  assert.equal(report.passed, true, 'all compiled visual checks pass');
} catch (error) {
  report.failure = error.stack;
  throw error;
} finally {
  await persist();
  if (command && socket?.readyState === WebSocket.OPEN) await command('session.end', {}).catch(() => {});
  socket?.close(); browser.kill(); server.closeAllConnections();
  await new Promise(resolve => server.close(resolve));
  await rm(profile, { recursive: true, force: true });
}
