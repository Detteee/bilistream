import test from 'node:test';
import assert from 'node:assert/strict';
import { controllerDocument, deferred, jsonResponse } from './helpers/controller-dom.mjs';

if (!globalThis.document) globalThis.document = { addEventListener() {} };
const { createFontLibraryController } = await import('../src/js/notify-font-library.js');

function fontCard() {
  return { version: 2, revision: 1, available: true, active: ['font_1'], installing: [], templates: [],
    entries: [{ id: 'font_1', label: '示例字体 001', active: true, install_state: 'installed',
      source: { kind: 'download', urls: ['https://example.com/font.ttf'] } }],
    emoji: { id: 'openmoji', label: 'OpenMoji', active: false, installed: true } };
}

function descendant(root, predicate) {
  if (predicate(root)) return root;
  for (const child of root.children) {
    const found = descendant(child, predicate);
    if (found) return found;
  }
  return null;
}

async function harness(run, respond) {
  const previous = { document: globalThis.document, fetch: globalThis.fetch };
  const doc = controllerDocument(), scopes = new Map(), calls = [];
  const settings = { card_font: fontCard() };
  let busy = false;
  const control = name => doc.getElementById(`notify-card-font-${name}`);
  for (const [name, tag] of [
    ['list', 'ul'], ['apply', 'button'], ['add', 'button'], ['disclosure', 'button'], ['panel', 'div'],
    ['add-label', 'input'], ['add-url', 'input'], ['add-file', 'input'], ['error', 'p'],
    ['source-download', 'button'], ['source-upload', 'button'],
  ]) doc.node(`notify-card-font-${name}`, tag);
  doc.node('notify-card-emoji-font', 'ul');
  doc.dispatchEvent = event => {
    if (event.type === 'bilistream:notify-scope-change') scopes.set(event.detail.id, event.detail);
  };
  globalThis.document = doc;
  globalThis.fetch = async (path, options = {}) => {
    const request = { method: options.method || 'GET', path: String(path), body: JSON.parse(options.body || '{}') };
    calls.push(request);
    return respond?.(request, settings) ?? jsonResponse({ success: true, data: { fonts: settings.card_font } });
  };
  const controller = createFontLibraryController({ getSettings: () => settings, isBusy: () => busy, onBusy: value => { busy = value; } });
  controller.wire();controller.render();
  try { await run({ doc, control, controller, scopes, calls, settings }); }
  finally { Object.assign(globalThis, previous); }
}

test('font scopes stay clean when reading or choosing a source and track actual independent drafts', async () => {
  await harness(async ({ doc, control, controller, scopes, calls }) => {
    assert.equal(scopes.get('fonts-selection').state, 'clean');
    assert.equal(scopes.get('fonts-add').state, 'clean');
    await control('disclosure').dispatch('click');
    await control('source-upload').dispatch('click');
    assert.equal(scopes.get('fonts-add').state, 'clean');
    control('add-label').value = '本地未提交字体名称';
    await control('add-label').dispatch('input');
    assert.equal(scopes.get('fonts-add').state, 'dirty');
    assert.equal(scopes.get('fonts-add').target, 'notify-card-font');
    assert.equal(JSON.stringify([...scopes.values()]).includes('本地未提交字体名称'), false);
    const check = descendant(control('list'), element => element.tagName === 'INPUT');
    check.checked = false;await check.dispatch('change');
    assert.equal(scopes.get('fonts-selection').state, 'dirty');
    controller.render();
    assert.equal(scopes.get('fonts-add').state, 'dirty');
    control('add-label').value = '';await control('add-label').dispatch('input');
    assert.equal(scopes.get('fonts-add').state, 'clean');
    const emoji = descendant(doc.getElementById('notify-card-emoji-font'), element => element.tagName === 'INPUT');
    emoji.checked = true;await emoji.dispatch('change');
    assert.equal(scopes.get('fonts-selection').state, 'dirty');
    assert.equal(calls.length, 0);
  });
});

test('applying font selection publishes saving then clean while a separate add draft survives', async () => {
  const pending = deferred(), started = deferred();
  await harness(async ({ control, scopes, calls }) => {
    control('add-label').value = '待添加字体';await control('add-label').dispatch('input');
    const check = descendant(control('list'), element => element.tagName === 'INPUT');
    check.checked = false;await check.dispatch('change');
    const saving = control('apply').dispatch('click');await started.promise;
    assert.equal(scopes.get('fonts-selection').state, 'saving');
    assert.equal(scopes.get('fonts-add').state, 'dirty');
    pending.resolve(jsonResponse({ success: true, data: { fonts: { ...fontCard(), revision: 2, active: [], entries: fontCard().entries.map(entry => ({ ...entry, active: false })) } } }));
    await saving;
    assert.equal(scopes.get('fonts-selection').state, 'clean');
    assert.equal(scopes.get('fonts-add').state, 'dirty');
    assert.equal(control('add-label').value, '待添加字体');
    assert.deepEqual(calls, [{ method: 'PUT', path: '/api/notify/fonts/selection', body: { expected_revision: 1, active: [], emoji: false } }]);
  }, () => { started.resolve();return pending.promise; });
});

test('font add publishes its own saving state and returns to the retained draft after rejection', async () => {
  const pending = deferred(), started = deferred();
  await harness(async ({ control, scopes, calls }) => {
    control('add-label').value = '示例字体 002';await control('add-label').dispatch('input');
    control('add-url').value = 'https://example.com/second.ttf';await control('add-url').dispatch('input');
    const adding = control('add').dispatch('click');await started.promise;
    assert.equal(scopes.get('fonts-add').state, 'saving');
    assert.equal(scopes.get('fonts-selection').state, 'clean');
    pending.resolve(jsonResponse({ success: false, message: '示例字体无效' }, 400));await adding;
    assert.equal(scopes.get('fonts-add').state, 'dirty');
    assert.equal(control('add-label').value, '示例字体 002');
    assert.equal(calls.length, 1);
    assert.equal(calls[0].body.expected_revision, 1);
    assert.equal(calls[0].path, '/api/notify/fonts');
  }, () => { started.resolve();return pending.promise; });
});
