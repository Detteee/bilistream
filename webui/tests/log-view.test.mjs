import test from 'node:test';
import assert from 'node:assert/strict';
import { controllerDocument, deferred, jsonResponse } from './helpers/controller-dom.mjs';

const doc = controllerDocument();
globalThis.document = doc;
globalThis.window = {};
globalThis.Node = { ELEMENT_NODE: 1 };
const copies = [];
Object.defineProperty(globalThis, 'navigator', { configurable: true, value: { clipboard: { writeText: async text => copies.push(text) } } });
const realTimeout = globalThis.setTimeout;
globalThis.setTimeout = (callback, delay) => { const timer = realTimeout(callback, delay); timer.unref(); return timer; };
const { createLogView } = await import('../src/js/log-view.js');
let responder = () => jsonResponse({ success: true, logs: '' });
globalThis.fetch = async path => responder(path);
function fixture(scope = 'system') {
  const ids = Object.fromEntries(['output', 'scroll', 'filter', 'copy', 'clear', 'refresh', 'autoScroll', 'status'].map(name => [name, `${scope}-${name}`]));
  for (const id of Object.values(ids)) doc.node(id);
  const view = createLogView({ scope, view: 'logs', ids });
  view.bind();
  return { view, element: name => doc.getElementById(ids[name]) };
}

test('full snapshots stay bounded, row identities survive filtering, and scopes stay independent', async () => {
  const system = fixture();
  const notify = fixture('notify');
  let lines = Array.from({ length: 600 }, (_, index) => `INFO [runtime] record ${index}`);
  responder = path => jsonResponse({ success: true, logs: path.endsWith('notify') ? 'INFO [notify] own record' : lines.join('\n') });
  await system.view.refresh();
  await notify.view.refresh();
  assert.equal(system.view.lines().length, 500);
  assert.equal(system.view.lines()[0], 'INFO [runtime] record 100');
  const first = system.element('output').firstElementChild;
  await system.element('filter').dispatch('input', { target: { value: 'record 599' } });
  assert.equal(system.element('output').children.length, 1);
  await system.element('filter').dispatch('input', { target: { value: '' } });
  assert.equal(system.element('output').firstElementChild, first);
  await system.view.refresh();
  assert.equal(system.element('output').firstElementChild, first);
  lines = [...lines, 'ERROR [runtime] new record'];
  await system.view.refresh();
  assert.equal(system.view.lines().length, 500);
  assert.equal(system.view.lines()[0], 'INFO [runtime] record 101');
  system.view.clear();
  assert.equal(notify.view.lines().length, 1);
});

test('first failure, empty response and stale previous records have different feedback', async () => {
  const { view, element } = fixture();
  const originalDebug = console.debug;
  console.debug = () => {};
  try {
    responder = () => jsonResponse({ success: false, message: 'offline' });
    await view.refresh();
    assert.match(element('output').textContent, /读取失败/);
    responder = () => jsonResponse({ success: true, logs: '' });
    await view.refresh();
    assert.match(element('output').textContent, /暂无日志记录/);
    responder = () => jsonResponse({ success: true, logs: 'INFO [runtime] retained' });
    await view.refresh();
    const previous = element('output').firstElementChild;
    responder = () => { throw new Error('offline'); };
    await view.refresh();
    assert.equal(element('output').firstElementChild, previous);
    assert.equal(element('status').dataset.state, 'error');
    assert.match(element('status').textContent, /保留.*读取的记录/);
  } finally { console.debug = originalDebug; }
});

test('local clear invalidates an in-flight success or failure without restoring stale rows', async () => {
  const { view, element } = fixture();
  for (const success of [true, false]) {
    const pending = deferred();
    responder = () => pending.promise;
    const refresh = view.refresh();
    view.clear();
    pending.resolve(jsonResponse({ success, logs: 'INFO [runtime] stale', message: 'old error' }));
    await refresh;
    assert.deepEqual(view.lines(), []);
    assert.equal(element('output').textContent, '日志已清空');
    assert.equal(element('status').dataset.state, 'cleared');
  }
});

test('reading away from the tail and selection prevent refresh from forcing scroll', async () => {
  const { view, element } = fixture();
  responder = () => jsonResponse({ success: true, logs: 'INFO [runtime] retained' });
  element('autoScroll').checked = true;
  const scroll = element('scroll');
  scroll.scrollHeight = 1000;
  scroll.clientHeight = 100;
  scroll.scrollTop = 300;
  await view.refresh();
  assert.equal(scroll.scrollTop, 300);
  scroll.scrollTop = 900;
  doc.selection = { isCollapsed: false, toString: () => 'retained' };
  await view.refresh();
  assert.equal(scroll.scrollTop, 900);
  doc.selection = { isCollapsed: true, toString: () => '' };
  await scroll.dispatch('pointerdown');
  await view.refresh();
  assert.equal(scroll.scrollTop, 900);
  doc.dispatch('pointerup');
  await view.refresh();
  assert.equal(scroll.scrollTop, 1000);
  element('autoScroll').checked = false;
  scroll.scrollTop = 900;
  await view.refresh();
  assert.equal(scroll.scrollTop, 900);
});

test('row selection and a drag do not copy, ordinary row and visible-copy preserve raw text', async () => {
  const { view, element } = fixture();
  const raw = '2026-11-07 12:00:00+0800 INFO [notify] [jp] 输入：原文 <>&';
  responder = () => jsonResponse({ success: true, logs: raw });
  await view.refresh();
  copies.length = 0;
  const row = element('output').firstElementChild;
  await row.dispatch('pointerdown', { clientX: 10, clientY: 10 });
  await row.dispatch('click', { clientX: 40, clientY: 10 });
  assert.deepEqual(copies, []);
  doc.selection = { isCollapsed: false, toString: () => '原文' };
  await row.dispatch('click', { clientX: 10, clientY: 10 });
  assert.deepEqual(copies, []);
  doc.selection = { isCollapsed: true, toString: () => '' };
  await row.dispatch('click', { clientX: 10, clientY: 10 });
  await view.copy();
  assert.deepEqual(copies, [raw, raw]);
  assert.equal(element('status').textContent, '日志已复制到剪贴板');
  assert.equal(element('status').dataset.state, 'copied');
});
