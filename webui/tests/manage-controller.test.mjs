import test from 'node:test';
import assert from 'node:assert/strict';
import { controllerDocument, deferred, jsonResponse } from './helpers/controller-dom.mjs';

const doc = controllerDocument();
globalThis.document = doc;
globalThis.window = {};
globalThis.Node = { ELEMENT_NODE: 1 };
const realTimeout = globalThis.setTimeout;
globalThis.setTimeout = (callback, delay) => { const timer = realTimeout(callback, delay); timer.unref(); return timer; };
const manage = await import('../src/js/manage.js');
const fields = ['area-id', 'area-name', 'area-keywords', 'area-aliases', 'channel-name', 'channel-aliases', 'channel-youtube', 'channel-twitch', 'channel-niconico', 'channel-niconico-name', 'channel-riot'];
for (const id of fields) doc.node(id, 'input');
for (const id of ['area-form-title', 'channel-form-title', 'area-submit-btn', 'channel-submit-btn', 'areas-content', 'channels-content', 'areas-status', 'channels-status', 'refreshAreasBtn', 'refreshChannelsBtn', 'toast-region']) doc.node(id);
const channels = { success: true, data: { channels: [
  { name: 'Alpha', aliases: ['A'], platforms: { youtube: 'UCAlpha' } },
  { name: 'Beta', aliases: ['B'], platforms: { twitch: 'beta' } },
] } };
const areas = { success: true, data: { areas: [{ id: 235, name: '其他单机', aliases: ['单机'], title_keywords: [] }] } };
let requests = [];
let responder;
globalThis.fetch = async (path, options) => {
  requests.push({ path, ...options });
  return responder(path, options);
};
globalThis.confirm = () => true;
function reset() {
  requests = [];
  responder = path => jsonResponse(path.endsWith('/areas') ? areas : channels);
  manage.clearAreaForm(true);
  manage.clearChannelForm(true);
  doc.getElementById('toast-region').replaceChildren();
  globalThis.confirm = () => true;
}

test('dirty editor switching and clearing can cancel without a request or value change', async () => {
  reset();
  await manage.editChannel('Alpha');
  assert.equal(doc.getElementById('channel-name').readOnly, true);
  doc.getElementById('channel-aliases').value = 'unsaved';
  globalThis.confirm = () => false;
  const count = requests.length;
  assert.equal(await manage.editChannel('Beta'), false);
  assert.equal(manage.clearChannelForm(), false);
  assert.equal(requests.length, count);
  assert.equal(manage.editingChannelName, 'Alpha');
  assert.equal(doc.getElementById('channel-aliases').value, 'unsaved');
  globalThis.confirm = () => true;
  assert.equal(await manage.editChannel('Beta'), true);
  assert.equal(manage.editingChannelName, 'Beta');
});

test('an earlier edit response and a response after new typing cannot refill the editor', async () => {
  reset();
  const first = deferred();
  responder = () => first.promise;
  const earlier = manage.editChannel('Alpha');
  responder = () => jsonResponse(channels);
  await manage.editChannel('Beta');
  first.resolve(jsonResponse(channels));
  await earlier;
  assert.equal(doc.getElementById('channel-name').value, 'Beta');
  const later = deferred();
  responder = () => later.promise;
  const pending = manage.editChannel('Alpha');
  doc.getElementById('channel-aliases').value = 'typing while waiting';
  later.resolve(jsonResponse(channels));
  await pending;
  assert.equal(doc.getElementById('channel-name').value, 'Beta');
  assert.equal(doc.getElementById('channel-aliases').value, 'typing while waiting');
});

test('area editor applies the same dirty and pending-response protection', async () => {
  reset();
  await manage.editArea(235);
  doc.getElementById('area-name').value = 'draft';
  globalThis.confirm = () => false;
  const count = requests.length;
  assert.equal(await manage.editArea(235), false);
  assert.equal(manage.clearAreaForm(), false);
  assert.equal(requests.length, count);
  globalThis.confirm = () => true;
  const pending = deferred();
  responder = () => pending.promise;
  const read = manage.editArea(235);
  manage.clearAreaForm(true);
  pending.resolve(jsonResponse(areas));
  await read;
  assert.equal(doc.getElementById('area-id').value, '');
  assert.equal(doc.getElementById('area-id').readOnly, false);
});

test('failed management refresh keeps the previous list and reports failure without a success toast', async () => {
  reset();
  await manage.loadChannels();
  const previous = doc.getElementById('channels-content').firstElementChild;
  responder = () => jsonResponse({ success: false, message: 'offline' });
  const originalError = console.error;
  console.error = () => {};
  try { await manage.refreshChannels(); } finally { console.error = originalError; }
  assert.equal(doc.getElementById('channels-content').firstElementChild, previous);
  assert.match(doc.getElementById('channels-status').textContent, /保留上次/);
  const messages = doc.getElementById('toast-region').textContent;
  assert.match(messages, /失败/);
  assert.doesNotMatch(messages, /已刷新/);
});

test('a successful save does not clear subsequent edits and keeps the immutable identity', async () => {
  reset();
  await manage.editChannel('Alpha');
  doc.getElementById('channel-aliases').value = 'submitted';
  const pending = deferred();
  responder = (path, options) => options?.method === 'PUT' ? pending.promise : jsonResponse(channels);
  const save = manage.updateChannel();
  doc.getElementById('channel-aliases').value = 'newer draft';
  pending.resolve(jsonResponse({ success: true }));
  await save;
  assert.equal(doc.getElementById('channel-aliases').value, 'newer draft');
  assert.equal(doc.getElementById('channel-name').readOnly, true);
  const write = requests.find(request => request.method === 'PUT');
  assert.equal(JSON.parse(write.body).name, 'Alpha');
  assert.deepEqual(JSON.parse(write.body).aliases, ['submitted']);
});

test('delete cancellation performs no write and list actions identify their targets', async () => {
  reset();
  await manage.loadChannels();
  const grid = doc.getElementById('channels-content').firstElementChild;
  const actions = grid.firstElementChild.firstElementChild.children[1];
  assert.equal(actions.firstElementChild.getAttribute('aria-label'), '编辑频道 Alpha');
  globalThis.confirm = () => false;
  const count = requests.length;
  await manage.deleteChannel('Alpha');
  await manage.deleteArea(235);
  assert.equal(requests.length, count);
});
