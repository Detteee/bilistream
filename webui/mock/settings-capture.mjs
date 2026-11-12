import { spawn } from 'node:child_process';
import { mkdtemp, mkdir, rm, readFile, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createMockServer } from './server.mjs';
import { checkNotifyBot } from './notify-bot-checks.mjs';
import { checkSettingsEditors } from './settings-checks.mjs';
import { checkMediaSettings } from './media-settings-checks.mjs';
import { checkStickerInstall } from './sticker-install-checks.mjs';
import { checkLearning, checkLearningHistory } from './learning-checks.mjs';
import { checkResourceDetails } from './resource-checks.mjs';
import { checkNotifyScopes } from './notify-scope-checks.mjs';
import { checkQqMemoryAdministrators } from './qq-admin-checks.mjs';
import { checkContentManagement } from './content-checks.mjs';
import { checkCharacterBaseline, checkCharacterPublication, checkCharacters, checkCharacterUploads } from './character-checks.mjs';
import { checkDisclosures } from './disclosure-checks.mjs';
import { checkLearningDebug } from './learning-debug-checks.mjs';
import { checkPlugins } from './plugin-checks.mjs';

const server = createMockServer();
await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
const base = `http://127.0.0.1:${server.address().port}`;
const profile = await mkdtemp(join(tmpdir(), 'bilistream-settings-check-'));
const captureDir = process.argv[2] || '/tmp/bilistream-llm-settings-ui/controls';
await mkdir(captureDir, { recursive: true });
const browser = spawn(process.env.FIREFOX || 'firefox', ['--headless', '--no-remote', '--profile', profile, '--remote-debugging-port', '0']);
let socket;
let evaluate;
let capture;
const browserErrors = [];
try {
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
    if (message.method === 'log.entryAdded' && message.params.type === 'javascript' && message.params.level === 'error') browserErrors.push(message.params.text);
    if (call) { pending.delete(message.id); clearTimeout(call.timer); message.type === 'error' ? call.reject(new Error(message.message)) : call.resolve(message.result); }
  };
  const command = (method, params) => new Promise((resolve, reject) => {
    const id = ++sequence;
    const timer = setTimeout(() => { pending.delete(id); reject(new Error(`timeout ${method}`)); }, 20000);
    pending.set(id, { resolve, reject, timer }); socket.send(JSON.stringify({ id, method, params }));
  });
  await command('session.new', { capabilities: {} });
  const { context } = await command('browsingContext.create', { type: 'tab' });
  const placeholder = (await readFile(new URL('../src/icon.png', import.meta.url))).toString('base64');
  let pendingKnowledgeReadFailure = false;
  let injectedKnowledgeReadFailures = 0;
  let holdStickerInstall = false;
  let heldStickerRequest = null;
  socket.addEventListener('message', ({ data }) => {
    const event = JSON.parse(data);
    if (event.method !== 'network.beforeRequestSent' || !event.params.isBlocked) return;
    const request = event.params.request;
    const url = new URL(request.url);
    if (holdStickerInstall && url.origin === base && request.method === 'POST' && url.pathname === '/api/notify/llm/stickers/install') {
      holdStickerInstall = false;
      heldStickerRequest = request.request;
      return;
    }
    const failRead = pendingKnowledgeReadFailure && url.origin === base && request.method === 'GET'
      && /^\/api\/notify\/llm\/knowledge\/[^/]+$/.test(url.pathname);
    if (failRead) { pendingKnowledgeReadFailure = false; injectedKnowledgeReadFailures++; }
    const operation = failRead ? command('network.provideResponse', { request: request.request, statusCode: 503,
      headers: [{ name: 'Content-Type', value: { type: 'string', value: 'application/json' } }],
      body: { type: 'string', value: JSON.stringify({ success: false, message: '文档读取失败，请稍后重试。' }) } })
      : url.origin === base ? command('network.continueRequest', { request: request.request })
      : command('network.provideResponse', { request: request.request, statusCode: 200,
        headers: [{ name: 'Content-Type', value: { type: 'string', value: 'image/png' } }], body: { type: 'base64', value: placeholder } });
    operation.catch(error => console.error(error.message));
  });
  await command('session.subscribe', { events: ['network.beforeRequestSent', 'log.entryAdded'] });
  await command('network.addIntercept', { phases: ['beforeRequestSent'], contexts: [context] });
  evaluate = async expression => {
    const result = await command('script.evaluate', { expression, target: { context }, awaitPromise: true });
    if (result.type === 'exception') throw new Error(result.exceptionDetails.text);
    return result.result?.value;
  };
  const waitFor = async expression => {
    for (let index = 0; index < 120; index += 1) {
      if (await evaluate(expression)) return;
      await new Promise(resolve => setTimeout(resolve, 100));
    }
    throw new Error(`UI condition timed out: ${expression}`);
  };
  capture = async path => {
    await new Promise(resolve => setTimeout(resolve, 250));
    const { data } = await command('browsingContext.captureScreenshot', { context, origin: 'viewport' });
    await writeFile(path, Buffer.from(data, 'base64'));
  };
  await command('browsingContext.setViewport', { context, viewport: { width: 1440, height: 1100 }, devicePixelRatio: 1 });
  await command('browsingContext.navigate', { context, url: base, wait: 'complete' });
  await waitFor("document.documentElement.classList.contains('app-ready')");
  const tools = { base, context, command, evaluate, waitFor, capture, captureDir,
    failNextKnowledgeRead: () => { pendingKnowledgeReadFailure = true; },
    holdNextStickerInstall: () => { holdStickerInstall = true; },
    stickerInstallHeld: () => heldStickerRequest !== null,
    resumeStickerInstall: async () => {
      if (!heldStickerRequest) throw new Error('No sticker install request is held');
      const request = heldStickerRequest;
      heldStickerRequest = null;
      await command('network.continueRequest', { request });
    } };
  if (process.env.MOCK_CHECKS === 'plugins') await checkPlugins(tools);
  else if (process.env.MOCK_CHECKS === 'disclosures') await checkDisclosures(tools);
  else if (process.env.MOCK_CHECKS === 'characters-baseline') await checkCharacterBaseline(tools);
  else if (process.env.MOCK_CHECKS === 'characters') await checkCharacters(tools);
  else if (process.env.MOCK_CHECKS === 'character-uploads') await checkCharacterUploads(tools);
  else if (process.env.MOCK_CHECKS === 'characters-publication') await checkCharacterPublication(tools);
  else if (process.env.MOCK_CHECKS === 'content') await checkContentManagement(tools);
  else if (process.env.MOCK_CHECKS === 'notify-scopes') await checkNotifyScopes(tools);
  else if (process.env.MOCK_CHECKS === 'qq-admin') await checkQqMemoryAdministrators(tools);
  else if (process.env.MOCK_CHECKS === 'learning') await checkLearning(tools);
  else if (process.env.MOCK_CHECKS === 'learning-history') await checkLearningHistory(tools);
  else if (process.env.MOCK_CHECKS === 'learning-debug') await checkLearningDebug(tools);
  else if (process.env.MOCK_CHECKS === 'resources') await checkResourceDetails(tools);
  else if (process.env.MOCK_CHECKS === 'sticker-install') await checkStickerInstall(tools);
  else {
    await checkNotifyBot(tools);
    await checkSettingsEditors(tools);
    await checkMediaSettings(tools);
    await checkStickerInstall(tools);
    await checkLearning(tools);
    await checkNotifyScopes(tools);
    await checkResourceDetails(tools);
    await checkQqMemoryAdministrators(tools);
  }
  if (browserErrors.length) throw new Error(`Browser JavaScript errors: ${browserErrors.join('; ')}`);
  await writeFile(join(captureDir, 'result.json'), JSON.stringify({ passed: true, suite: process.env.MOCK_CHECKS || 'settings', themes: ['dark', 'light'], widths: [375, 1440],
    injectedKnowledgeReadFailures, browserErrors }, null, 2));
} catch (error) {
  if (capture) await capture(join(captureDir, 'failure.png')).catch(() => {});
  await writeFile(join(captureDir, 'failure-state.json'), JSON.stringify({ error: error.message, browserErrors,
    state: evaluate ? await evaluate('JSON.stringify({active:document.querySelector(".view.is-active")?.id,focus:document.activeElement?.id})').catch(() => '') : '' }, null, 2));
  throw error;
} finally {
  socket?.close(); browser.kill(); server.closeAllConnections(); await new Promise(resolve => server.close(resolve));
  await rm(profile, { recursive: true, force: true });
}
