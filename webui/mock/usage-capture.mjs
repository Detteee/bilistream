import { spawn } from 'node:child_process';
import { mkdtemp, mkdir, rm, readFile, writeFile, readdir } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createMockServer } from './server.mjs';
import { checkUsageDashboard } from './usage-checks.mjs';
import { checkProviderSettings } from './provider-settings-checks.mjs';
import { checkUsageTrendMapping } from './usage-trend-checks.mjs';
import { checkUsageNavigation } from './usage-navigation-checks.mjs';
import { checkLearningUsageLink } from './learning-checks.mjs';
import { checkUsageHeatmap } from './usage-heatmap-checks.mjs';
import { checkSharedSettings } from './shared-checks.mjs';
import { checkAnalyticsRanges } from './analytics-range-checks.mjs';
import { checkSurfaceRedesign } from './surface-redesign-checks.mjs';
import { checkHourlyDialog } from './hourly-dialog-checks.mjs';

const headerOnly = process.argv.includes('--history-header');
const rangesOnly = process.argv.includes('--history-range') || headerOnly;
const surfacesOnly = process.env.MOCK_CHECKS === 'surface-redesign';
const hourlyDialogOnly = process.env.MOCK_CHECKS === 'hourly-dialog';
if (rangesOnly || surfacesOnly || hourlyDialogOnly) process.env.MOCK_HISTORY_DAYS = '730';
const server = createMockServer();
await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
const base = `http://127.0.0.1:${server.address().port}`;
const profile = await mkdtemp(join(tmpdir(), 'bilistream-usage-check-'));
const captureDir = process.argv.slice(2).find(value => !value.startsWith('--')) || '/tmp/bilistream-ai-usage-product';
await mkdir(captureDir, { recursive: true });
await writeFile(join(profile, 'user.js'), 'user_pref("ui.prefersReducedMotion", 1);\n');
const browser = spawn(process.env.FIREFOX || 'firefox', ['--headless', '--no-remote', '--profile', profile, '--remote-debugging-port', '0']);
let socket;
let evaluate;
let capture;
const browserErrors = [];
let externalRequestsStubbed = 0;
try {
  const address = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error('Firefox startup timeout')), 20000);
    const read = bytes => {
      const match = bytes.toString().match(/WebDriver BiDi listening on (ws:\/\/[^\s]+)/);
      if (match) { clearTimeout(timer); resolve(match[1]); }
    };
    browser.stdout.on('data', read);
    browser.stderr.on('data', read);
    browser.once('error', reject);
  });
  socket = new WebSocket(`${address}/session`);
  await new Promise((resolve, reject) => { socket.onopen = resolve; socket.onerror = reject; });
  let sequence = 0;
  const pending = new Map();
  socket.onmessage = ({ data }) => {
    const message = JSON.parse(data);
    if (message.method === 'log.entryAdded' && message.params.level === 'error' && message.params.type === 'javascript') browserErrors.push(message.params.text);
    const call = pending.get(message.id);
    if (!call) return;
    pending.delete(message.id);
    clearTimeout(call.timer);
    if (message.type === 'error') call.reject(new Error(message.message));
    else call.resolve(message.result);
  };
  const command = (method, params) => new Promise((resolve, reject) => {
    const id = ++sequence;
    const timer = setTimeout(() => { pending.delete(id); reject(new Error(`BiDi timeout: ${method}`)); }, 20000);
    pending.set(id, { resolve, reject, timer });
    socket.send(JSON.stringify({ id, method, params }));
  });
  await command('session.new', { capabilities: {} });
  const { context } = await command('browsingContext.create', { type: 'tab' });
  const placeholder = (await readFile(new URL('../src/icon.png', import.meta.url))).toString('base64');
  socket.addEventListener('message', ({ data }) => {
    const event = JSON.parse(data);
    if (event.method !== 'network.beforeRequestSent' || !event.params.isBlocked) return;
    const request = event.params.request;
    const url = new URL(request.url);
    let operation;
    if (url.origin === base) operation = command('network.continueRequest', { request: request.request });
    else {
      externalRequestsStubbed++;
      operation = command('network.provideResponse', {
        request: request.request, statusCode: 200,
        headers: [{ name: 'Content-Type', value: { type: 'string', value: 'image/png' } }],
        body: { type: 'base64', value: placeholder },
      });
    }
    operation.catch(error => browserErrors.push(error.message));
  });
  await command('session.subscribe', { events: ['network.beforeRequestSent', 'log.entryAdded'] });
  await command('network.addIntercept', { phases: ['beforeRequestSent'], contexts: [context] });
  evaluate = async expression => {
    const result = await command('script.evaluate', { expression, target: { context }, awaitPromise: true });
    if (result.type === 'exception') throw new Error(result.exceptionDetails.text);
    return result.result?.value;
  };
  const waitFor = async expression => {
    for (let index = 0; index < 120; index++) {
      if (await evaluate(expression)) return;
      await new Promise(resolve => setTimeout(resolve, 100));
    }
    throw new Error(`UI condition timed out: ${expression}`);
  };
  capture = async path => {
    await new Promise(resolve => setTimeout(resolve, 300));
    const { data } = await command('browsingContext.captureScreenshot', { context, origin: 'viewport' });
    await writeFile(path, Buffer.from(data, 'base64'));
  };
  await command('browsingContext.setViewport', { context, viewport: { width: 1440, height: 1100 }, devicePixelRatio: 1 });
  await command('browsingContext.navigate', { context, url: base, wait: 'complete' });
  await waitFor("document.documentElement.classList.contains('app-ready')");
  const reducedMotion = await evaluate('matchMedia("(prefers-reduced-motion: reduce)").matches');
  if (!reducedMotion) throw new Error('Firefox reduced-motion preference did not take effect');
  const tools = { base, context, command, evaluate, waitFor, capture, captureDir };
  const trendOnly = process.env.MOCK_CHECKS === 'usage-trend';
  const providersOnly = process.env.MOCK_CHECKS === 'providers';
  const navigationOnly = process.env.MOCK_CHECKS === 'usage-navigation';
  const learningUsageOnly = process.env.MOCK_CHECKS === 'learning-usage';
  const heatmapOnly = process.argv.includes('--heatmap') || process.env.MOCK_CHECKS === 'usage-heatmap';
  const sharedOnly = process.argv.includes('--shared') || process.env.MOCK_CHECKS === 'shared-settings';
  if (hourlyDialogOnly) await checkHourlyDialog(tools);
  else if (surfacesOnly) await checkSurfaceRedesign(tools);
  else if (rangesOnly) await checkAnalyticsRanges({ ...tools, headerOnly });
  else if (sharedOnly) await checkSharedSettings(tools);
  else if (heatmapOnly) await checkUsageHeatmap(tools);
  else if (trendOnly) await checkUsageTrendMapping(tools);
  else if (navigationOnly) await checkUsageNavigation(tools);
  else if (learningUsageOnly) await checkLearningUsageLink(tools);
  else if (providersOnly) await checkProviderSettings(tools);
  else {
    await checkUsageDashboard(tools);
    await checkProviderSettings(tools);
  }
  await writeFile(join(captureDir, 'result.json'), JSON.stringify({ passed: true, suites: hourlyDialogOnly ? ['hourly-dialog'] : surfacesOnly ? ['surface-redesign'] : headerOnly ? ['history-header'] : rangesOnly ? ['history-range'] : sharedOnly ? ['shared-settings'] : heatmapOnly ? ['usage-heatmap'] : trendOnly ? ['usage-trend'] : navigationOnly ? ['usage-navigation'] : learningUsageOnly ? ['learning-usage'] : providersOnly ? ['providers'] : ['usage', 'providers'], widths: headerOnly ? [320, 1440] : hourlyDialogOnly || surfacesOnly || rangesOnly || heatmapOnly ? [320, 375, 768, 1440] : [375, 1440], themes: headerOnly ? ['dark'] : ['dark', 'light'], reducedMotion, browserErrors, externalRequestsStubbed, screenshots: (await readdir(captureDir)).filter(name => name.endsWith('.png') && name !== 'failure.png') }, null, 2));
  if (browserErrors.length) throw new Error(`Browser JavaScript errors: ${browserErrors.join('; ')}`);
  console.log(`Compiled browser validation passed: ${captureDir}`);
} catch (error) {
  if (capture) await capture(join(captureDir, 'failure.png')).catch(() => {});
  if (evaluate) await writeFile(join(captureDir, 'failure-state.json'), JSON.stringify({ error: error.message, browserErrors, state: await evaluate('JSON.stringify({active:document.querySelector(".view.is-active")?.id,text:document.querySelector(".view.is-active")?.textContent,focus:document.activeElement?.id})').catch(() => '') }, null, 2));
  throw error;
} finally {
  socket?.close();
  browser.kill();
  server.closeAllConnections();
  await new Promise(resolve => server.close(resolve));
  await rm(profile, { recursive: true, force: true });
}
