import test from 'node:test';
import assert from 'node:assert/strict';
import { setImmediate } from 'node:timers/promises';
import { createNotifyStatusRequest } from '../src/js/notify-status-request.js';
import { createNotifyLoader } from '../src/js/notify-loader.js';

function deferred() {
  let resolve, reject;
  const promise = new Promise((a, b) => { resolve = a; reject = b; });
  return { promise, resolve, reject };
}

test('status load, timer, SSE and manual wakeups share one slot and one trailing refresh', async () => {
  const requests = [];
  let active = 0, maximum = 0;
  const refresh = createNotifyStatusRequest({
    isActive: () => true,
    onError: error => { throw error; },
    run: async () => {
      const request = deferred(); requests.push(request);
      maximum = Math.max(maximum, ++active);
      try { await request.promise; } finally { active--; }
    },
  });
  const load = refresh();
  await setImmediate();
  const wakeups = Array.from({ length: 50 }, () => refresh());
  assert.equal(requests.length, 1);
  assert.ok(wakeups.every(promise => promise === wakeups[0]));
  requests[0].resolve();
  await load;
  await setImmediate();
  assert.equal(requests.length, 2);
  requests[1].resolve();
  await Promise.all(wakeups);
  assert.equal(maximum, 1);
  assert.equal(requests.length, 2);
});

test('hidden status wakes do no work, discard queued refresh, and resume after rejection', async () => {
  let visible = true;
  const requests = [], errors = [];
  const refresh = createNotifyStatusRequest({
    isActive: () => visible,
    run: () => { const request = deferred(); requests.push(request); return request.promise; },
    onError: error => errors.push(error.message),
  });
  const first = refresh();
  await setImmediate();
  const queued = refresh();
  visible = false;
  requests[0].reject(new Error('hidden failure'));
  await Promise.all([first, queued, refresh()]);
  assert.equal(requests.length, 1);
  assert.deepEqual(errors, []);
  visible = true;
  const retry = refresh();
  await setImmediate();
  requests[1].reject(new Error('offline'));
  await retry;
  assert.deepEqual(errors, ['offline']);
  const recovered = refresh();
  await setImmediate();
  requests[2].resolve();
  await recovered;
  assert.equal(requests.length, 3);
});

test('an invalidated status can request a fresh trailing response even during the preceding trailing request', async () => {
  const requests = [];
  const refresh = createNotifyStatusRequest({
    isActive: () => true, onError: error => { throw error; },
    run: () => { const request = deferred(); requests.push(request); return request.promise; },
  });
  const first = refresh(), second = refresh();
  await setImmediate(); requests[0].resolve(); await first;
  await setImmediate();
  const afterMutation = refresh();
  requests[1].resolve(); await second;
  await setImmediate();
  assert.equal(requests.length, 3);
  requests[2].resolve(); await afterMutation;
});

function loaderFixture() {
  let active = true;
  const imported = deferred(), initial = deferred();
  const calls = { imports: 0, init: 0, load: 0, refresh: 0, errors: 0, reload: 0 };
  const view = { inert: false, attributes: {}, setAttribute(key, value) { this.attributes[key] = value; } };
  const panel = {
    initNotifyPanel() { calls.init++; },
    loadNotifySettings() { calls.load++; return initial.promise; },
    async refreshNotifyStatus() { calls.refresh++; },
  };
  let errorOptions;
  const loader = createNotifyLoader({
    importer: () => { calls.imports++; return imported.promise; },
    getView: () => view, isActive: () => active,
    reload: () => calls.reload++,
    renderError: (_, options) => { calls.errors++; errorOptions = options; },
  });
  return { loader, imported, initial, panel, calls, view,
    setActive(value) { active = value; }, reload: () => errorOptions.reload() };
}

test('Judge deep link prefers the full navigation reveal hook over an old tab', async () => {
  const fixture=loaderFixture();const calls=[];
  fixture.panel.revealNotifyTarget=(...args)=>{calls.push(args);return true;};
  fixture.panel.activateLlmTab=()=>{throw new Error('legacy gate must not override the actual destination');};
  fixture.imported.resolve(fixture.panel);fixture.initial.resolve(true);
  assert.equal(await fixture.loader.openJudgeSettings(),true);
  assert.deepEqual(calls,[['notify-llm-decide-title',{focus:true}]]);
});

test('SSE never imports notification settings; saved-view activation initializes and loads once', async () => {
  const f = loaderFixture();
  f.setActive(false);
  for (let i = 0; i < 20; i++) f.loader.noteStatus();
  await f.loader.mount();
  assert.equal(f.calls.imports, 0);
  f.setActive(true);
  const opening = f.loader.mount();
  assert.equal(f.view.inert, true);
  assert.equal(f.loader.mount(), opening);
  await setImmediate();
  f.imported.resolve(f.panel); f.initial.resolve(true);
  await opening;
  assert.equal(f.view.inert, false);
  assert.equal(f.view.attributes['aria-busy'], 'false');
  assert.deepEqual(f.calls, { imports: 1, init: 1, load: 1, refresh: 0, errors: 0, reload: 0 });
  await f.loader.mount(); await f.loader.mount();
  assert.equal(f.calls.init, 1);
  assert.equal(f.calls.load, 1, 're-entry preserves the panel and its drafts');
  assert.equal(f.calls.refresh, 2);
});

test('leaving during import postpones initialization until re-entry and preserves one instance', async () => {
  const f = loaderFixture();
  const opening = f.loader.mount();
  f.setActive(false); f.imported.resolve(f.panel);
  await opening;
  assert.equal(f.calls.init, 0);
  f.setActive(true); f.initial.resolve(true);
  await f.loader.mount();
  assert.equal(f.calls.imports, 1);
  assert.equal(f.calls.init, 1);
  assert.equal(f.calls.load, 1);
});

test('events during initial load collapse to one follow-up refresh, hidden events never repaint', async () => {
  const f = loaderFixture();
  const opening = f.loader.mount(); f.imported.resolve(f.panel);
  await setImmediate();
  for (let i = 0; i < 20; i++) f.loader.noteStatus();
  f.initial.resolve(true); await opening;
  assert.equal(f.calls.refresh, 1);
  f.setActive(false); f.loader.noteStatus();
  assert.equal(f.calls.refresh, 1);
  f.setActive(true); f.loader.noteStatus();
  assert.equal(f.calls.refresh, 2);
});

test('a failed first settings read retries on re-entry without wiring the panel again', async () => {
  const f = loaderFixture();
  f.initial.resolve(false); f.imported.resolve(f.panel);
  await f.loader.mount();
  f.panel.loadNotifySettings = async () => { f.calls.load++; return true; };
  await f.loader.mount(); await f.loader.mount();
  assert.equal(f.calls.init, 1);
  assert.equal(f.calls.load, 2);
  assert.equal(f.calls.refresh, 1);
});

test('failed import waits for active view before showing one reload action and taking focus', async () => {
  const f = loaderFixture();
  const opening = f.loader.mount(); f.setActive(false);
  f.imported.reject(new Error('old asset version'));
  await opening;
  assert.equal(f.calls.errors, 0);
  f.setActive(true); await f.loader.mount(); await f.loader.mount();
  assert.equal(f.calls.errors, 1);
  assert.equal(f.calls.imports, 1);
  assert.equal(f.calls.init, 0);
  assert.equal(f.view.inert, false);
  f.reload(); assert.equal(f.calls.reload, 1);
});

test('model, memory and judge shortcuts await one lazy load and retain drafts', async () => {
  const fixture = loaderFixture();
  const opened = [];
  fixture.panel.openNotifyLlmModelEditor = target => { opened.push(target); return true; };
  fixture.panel.activateLlmTab = (tab, options) => opened.push({ tab, options });
  const target = { providerId: 'provider-two', modelId: 'same-model', returnTo: 'analytics' };
  const opening = fixture.loader.openModelEditor(target);
  assert.deepEqual(opened, []);
  fixture.imported.resolve(fixture.panel);
  fixture.initial.resolve(true);
  assert.equal(await opening, true);
  assert.deepEqual(opened, [target]);
  assert.equal(await fixture.loader.openMemorySettings(), true);
  assert.deepEqual(opened[1], { tab: 'memory', options: { focus: true } });
  assert.equal(await fixture.loader.openJudgeSettings(), true);
  assert.deepEqual(opened[2], { tab: 'gate', options: { focus: true } });
  assert.equal(fixture.calls.imports, 1);
  assert.equal(fixture.calls.init, 1);
  fixture.setActive(false);
  assert.equal(await fixture.loader.openModelEditor(target), false);
  assert.equal(await fixture.loader.openJudgeSettings(), false);
  assert.equal(opened.length, 3);
});
