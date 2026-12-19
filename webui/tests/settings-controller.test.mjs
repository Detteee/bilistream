import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { controllerDocument, deferred, jsonResponse } from './helpers/controller-dom.mjs';

const doc = controllerDocument();
const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
for (const match of html.matchAll(/<([a-z]+)\b[^>]*\bid="([^"]+)"[^>]*>/g)) {
  const node = doc.node(match[2], match[1]);
  node.type = match[0].match(/\btype="([^"]+)"/)?.[1] || '';
}
doc.node('system-config-feedback');
doc.querySelectorAll = selector => selector.startsWith('#view-settings input')
  ? [...doc.nodes.values()].filter(node => ['INPUT', 'SELECT', 'TEXTAREA'].includes(node.tagName)
    && (node.id.startsWith('config-') || ['streaming-banned-keywords', 'danmaku-banned-keywords'].includes(node.id))) : [];
globalThis.document = doc;
globalThis.window = {};
globalThis.Node = { ELEMENT_NODE: 1 };
const realTimeout = globalThis.setTimeout;
globalThis.setTimeout = (callback, delay) => { const timer = realTimeout(callback, delay); timer.unref(); return timer; };
const settings = await import('../src/js/settings.js');
const baseline = {
  interval: 30, secret_revision: 1,
  cluster: { enabled: false, node_id: 'test', node_name: 'test', public_api_url: '', priority: 0, peers: [], public_status: { node_id: '', bind: '127.0.0.1', port: 23234, public_url: '' } },
  youtube: { ip_family: 'default' }, twitch: {}, niconico: {},
};
let config;
let keywords;
let requests;
let responder;
globalThis.fetch = async (path, options = {}) => {
  requests.push({ path, ...options });
  return responder(path, options);
};
function defaultResponse(path, options = {}) {
  if (path === '/api/config') {
    if (options.method === 'POST') {
      const patch = JSON.parse(options.body);
      for (const [field, value] of Object.entries(patch)) if (!field.startsWith('expected')) config[field] = value;
      return jsonResponse({ success: true });
    }
    return jsonResponse(config);
  }
  if (path === '/api/banned-keywords') {
    if (options.method === 'POST') {
      const { expected, ...patch } = JSON.parse(options.body);
      keywords = { ...keywords, ...patch };
      return jsonResponse({ success: true });
    }
    return jsonResponse(keywords);
  }
  return jsonResponse({ success: false, ready: true });
}
async function reset() {
  config = structuredClone(baseline);
  keywords = { streaming_banned_keywords: ['old-stream'], danmaku_banned_keywords: ['old-chat'] };
  requests = [];
  responder = defaultResponse;
  globalThis.confirm = () => true;
  assert.equal(await settings.loadSystemConfig(), true);
  await new Promise(resolve => setImmediate(resolve));
  requests = [];
  doc.getElementById('toast-region').replaceChildren();
}

test('YouTube IP family loads, saves and includes its original value in the edit precondition', async () => {
  await reset();
  assert.equal(doc.getElementById('config-yt-ip-family-default').checked, true);
  config.youtube.ip_family = 'ipv6';
  assert.equal(await settings.reloadSystemConfig(), true);
  assert.equal(doc.getElementById('config-yt-ip-family-ipv6').checked, true);
  doc.getElementById('config-yt-ip-family-ipv4').checked = true;
  await settings.saveSystemConfig();

  const write = requests.find(request => request.path === '/api/config' && request.method === 'POST');
  const patch = JSON.parse(write.body);
  assert.equal(patch.youtube_ip_family, 'ipv4');
  assert.equal(patch.expected.youtube_ip_family, 'ipv6');
});

test('explicit reload cancellation issues no reads and retains main, keyword and independent drafts', async () => {
  await reset();
  doc.getElementById('config-interval').value = '75';
  doc.getElementById('streaming-banned-keywords').value = 'new-keyword';
  doc.getElementById('yt-cookie-paste').value = 'independent-cookie-draft';
  globalThis.confirm = () => false;
  assert.equal(settings.hasSettingsDraft(), true);
  assert.equal(await settings.reloadSystemConfig(), false);
  assert.equal(requests.length, 0);
  assert.equal(doc.getElementById('config-interval').value, '75');
  assert.equal(doc.getElementById('streaming-banned-keywords').value, 'new-keyword');
  assert.equal(doc.getElementById('yt-cookie-paste').value, 'independent-cookie-draft');
});

test('confirmed reload replaces its scope and preserves unrelated Cookie text', async () => {
  await reset();
  doc.getElementById('config-interval').value = '75';
  doc.getElementById('config-public-status-url').value = 'draft.invalid';
  doc.getElementById('yt-cookie-paste').value = 'cookie draft';
  assert.equal(await settings.reloadSystemConfig(), true);
  assert.equal(doc.getElementById('config-interval').value, '30');
  assert.equal(doc.getElementById('config-public-status-url').value, '');
  assert.equal(doc.getElementById('yt-cookie-paste').value, 'cookie draft');
  assert.equal(settings.hasSettingsDraft(), false);
});

test('new edits during config or keyword reads keep the entire old expected baseline', async () => {
  await reset();
  const pending = deferred();
  responder = path => path === '/api/banned-keywords' ? pending.promise : defaultResponse(path);
  const reload = settings.reloadSystemConfig();
  doc.getElementById('config-interval').value = '61';
  doc.getElementById('danmaku-banned-keywords').value = 'while waiting';
  pending.resolve(jsonResponse({ streaming_banned_keywords: ['remote'], danmaku_banned_keywords: ['remote'] }));
  assert.equal(await reload, false);
  assert.equal(doc.getElementById('config-interval').value, '61');
  assert.equal(doc.getElementById('danmaku-banned-keywords').value, 'while waiting');
  assert.equal(doc.getElementById('system-config-feedback').dataset.state, 'retained');
  responder = defaultResponse;
  await settings.saveSystemConfig();
  const writes = requests.filter(request => request.method === 'POST');
  assert.equal(JSON.parse(writes[0].body).expected.interval, 30);
  assert.deepEqual(JSON.parse(writes[1].body).expected.danmaku_banned_keywords, ['old-chat']);
});

test('load failure keeps values and the usable prior baseline', async () => {
  await reset();
  doc.getElementById('config-interval').value = '70';
  responder = path => path === '/api/config' ? jsonResponse({ message: 'offline' }, 503) : defaultResponse(path);
  const originalError = console.error;
  console.error = () => {};
  try { assert.equal(await settings.reloadSystemConfig(), false); } finally { console.error = originalError; }
  assert.equal(doc.getElementById('config-interval').value, '70');
  assert.equal(doc.getElementById('system-config-feedback').dataset.state, 'error');
  responder = defaultResponse;
  await settings.saveSystemConfig();
  const write = requests.find(request => request.method === 'POST' && request.path === '/api/config');
  assert.equal(JSON.parse(write.body).expected.interval, 30);
});

test('config success and keyword failure advance only config and retain a recoverable keyword draft', async () => {
  await reset();
  doc.getElementById('config-interval').value = '80';
  doc.getElementById('streaming-banned-keywords').value = 'new-stream';
  responder = (path, options) => path === '/api/banned-keywords' && options.method === 'POST'
    ? jsonResponse({ success: false, message: 'keyword conflict' }) : defaultResponse(path, options);
  await settings.saveSystemConfig();
  assert.equal(config.interval, 80);
  assert.equal(doc.getElementById('streaming-banned-keywords').value, 'new-stream');
  assert.equal(doc.getElementById('system-config-feedback').dataset.state, 'partial');
  assert.match(doc.getElementById('system-config-feedback').textContent, /系统配置已保存.*关键词保存失败/);
  requests = [];
  responder = defaultResponse;
  await settings.saveSystemConfig();
  const writes = requests.filter(request => request.method === 'POST');
  assert.deepEqual(writes.map(request => request.path), ['/api/banned-keywords']);
  assert.deepEqual(JSON.parse(writes[0].body).expected.streaming_banned_keywords, ['old-stream']);
});

test('config failure never submits keywords and new edits during a successful save are not included', async () => {
  await reset();
  doc.getElementById('config-interval').value = '81';
  doc.getElementById('streaming-banned-keywords').value = 'submitted';
  responder = (path, options) => path === '/api/config' && options.method === 'POST'
    ? jsonResponse({ success: false, message: 'config conflict' }) : defaultResponse(path, options);
  const originalError = console.error;
  console.error = () => {};
  try { await settings.saveSystemConfig(); } finally { console.error = originalError; }
  assert.equal(requests.some(request => request.path === '/api/banned-keywords' && request.method === 'POST'), false);
  const pending = deferred();
  responder = (path, options) => path === '/api/config' && options.method === 'POST' ? pending.promise : defaultResponse(path, options);
  const save = settings.saveSystemConfig();
  doc.getElementById('config-interval').value = '82';
  doc.getElementById('streaming-banned-keywords').value = 'newer';
  pending.resolve(jsonResponse({ success: true }));
  await save;
  assert.equal(doc.getElementById('config-interval').value, '82');
  assert.equal(doc.getElementById('streaming-banned-keywords').value, 'newer');
  assert.deepEqual(keywords.streaming_banned_keywords, ['submitted']);
  assert.equal(settings.hasSettingsDraft(), true);
});

test('a keyword load failure is not reported as a completed keyword save', async () => {
  await reset();
  responder = path => path === '/api/banned-keywords' ? jsonResponse({ success: false, message: 'offline' }) : defaultResponse(path);
  assert.equal(await settings.loadSystemConfig(), true);
  requests = [];
  responder = defaultResponse;
  doc.getElementById('config-interval').value = '90';
  await settings.saveSystemConfig();
  assert.equal(requests.some(request => request.path === '/api/banned-keywords' && request.method === 'POST'), false);
  assert.match(doc.getElementById('system-config-feedback').textContent, /关键词未加载，未保存关键词/);
});

test('known invalid settings reveal their details and focus before any write', async () => {
  await reset();
  const input = doc.getElementById('config-websub-port');
  const details = doc.createElement('details');
  details.append(input);
  details.open = false;
  input.validity = { valid: false };
  const originalError = console.error;
  console.error = () => {};
  try { await settings.saveSystemConfig(); } finally { console.error = originalError; input.validity = undefined; }
  assert.equal(doc.activeElement, input);
  assert.equal(details.open, true);
  assert.equal(requests.some(request => request.method === 'POST'), false);
});
