import test from 'node:test';
import assert from 'node:assert/strict';
import { controllerDocument } from './helpers/controller-dom.mjs';
import { createStickerFixture } from '../mock/sticker-fixtures.mjs';
import { STICKER_IDS, normalizeStickerGallery, stickerCategoryLabel } from '../src/js/notify-llm-sticker-view.js';

if (!globalThis.document) globalThis.document = { addEventListener() {} };
const { bindStickerManager } = await import('../src/js/notify-llm-sticker-forms.js');
const { renderStickerManager } = await import('../src/js/notify-llm-sticker-cards.js');

async function harness(run, respond) {
  const previous = { document: globalThis.document, window: globalThis.window, fetch: globalThis.fetch };
  const doc = controllerDocument();
  const root = doc.node('notify-llm-stickers');
  for (const [key, id] of Object.entries(STICKER_IDS)) {
    const node = doc.node(id, key.includes('file') ? 'input' : 'div');
    root.append(node);
    node.files = [];
  }
  root.querySelectorAll = () => [];
  const fixture = createStickerFixture(() => 1804300000);
  const current = { ready: true, stickerGallery: normalizeStickerGallery(fixture.view()) };
  const state = { busy: false };
  const calls = [];
  globalThis.document = doc;
  globalThis.window = { confirm: () => true, prompt: () => '新标签' };
  globalThis.fetch = async (path, options = {}) => {
    const url = new URL(path, 'http://localhost');
    const body = options.body instanceof File ? Buffer.from(await options.body.arrayBuffer()) : JSON.parse(options.body || '{}');
    const request = { path: url.pathname, query: url.searchParams, method: options.method || 'GET', body };
    calls.push(request);
    const [status, result] = respond?.(request) || fixture.route(request.method, request.path, request.body, request.query);
    return Response.json(result, { status });
  };
  let manager;
  const render = () => renderStickerManager(doc, state, current, manager.handlers, state.busy);
  manager = bindStickerManager({ doc, state, getView: () => current, render,
    setBusy: busy => { state.busy = busy; }, reload: async () => { current.stickerGallery = normalizeStickerGallery(fixture.view()); } });
  manager.wire();
  render();
  const element = key => doc.getElementById(STICKER_IDS[key]);
  const settled = async () => {
    for (let index = 0; index < 100 && state.busy; index++) await new Promise(resolve => setImmediate(resolve));
    assert.equal(state.busy, false);
  };
  try { await run({ doc, element, state, current, calls, manager, render, settled }); }
  finally { Object.assign(globalThis, previous); }
}

test('current categories render readable labels and incomplete memberships stay absent', () => {
  assert.equal(stickerCategoryLabel('general'), '常用');
  assert.equal(stickerCategoryLabel('问候'), '问候');
  assert.deepEqual(normalizeStickerGallery({ items: [{ file: 'a.png' }] }).items, []);
});

test('selection toolbar appears only for selected images and cancelling preserves usage rules', async () => {
  await harness(async ({ element, state, current, calls, render }) => {
    const rules = structuredClone(current.stickerGallery.rules);
    assert.equal(element('bulk').hidden, true);
    state.stickersUI.selected.add(current.stickerGallery.items[0].id);
    render();
    assert.equal(element('bulk').hidden, false);
    assert.equal(element('selected-count').textContent, '已选 1 张');
    await element('clear-selection').dispatch('click');
    assert.equal(element('bulk').hidden, true);
    assert.equal(state.stickersUI.selected.size, 0);
    assert.deepEqual(current.stickerGallery.rules, rules);
    assert.equal(calls.length, 0);
  });
});

test('upload opens from the main action and sends original bytes to the displayed destination', async () => {
  await harness(async ({ element, calls, current, settled }) => {
    await element('upload-open').dispatch('click');
    assert.equal(element('upload-panel').open, true);
    assert.match(element('upload-destination').textContent, /本地收藏.*常用/);
    const bytes = new Uint8Array([1, 2, 3]);
    const file = new File([bytes], '新图片.png', { type: 'image/png' });
    element('upload-file').files = [file];
    await element('upload-file').dispatch('change');
    assert.match(element('upload-selection').textContent, /已选择 1 张/);
    assert.equal(element('upload').disabled, false);
    await element('upload').dispatch('click');
    await settled();
    assert.equal(calls.length, 1);
    assert.equal(calls[0].query.get('pack_id'), 'local');
    assert.equal(calls[0].query.get('category'), 'general');
    assert.deepEqual(calls[0].body, Buffer.from(bytes));
    assert.ok(current.stickerGallery.items.some(item => item.name === '新图片'));
  });
});

test('failed upload preserves selected files and does not report success', async () => {
  await harness(async ({ element, calls, settled }) => {
    const file = new File(['image'], '保留.png', { type: 'image/png' });
    element('upload-file').files = [file];
    await element('upload-file').dispatch('change');
    await element('upload').dispatch('click');
    await settled();
    assert.equal(calls.length, 1);
    assert.equal(element('upload-file').files[0], file);
    assert.equal(element('result').textContent, '');
    assert.match(element('error').textContent, /操作冲突/);
  }, () => [409, { success: false, message: '操作冲突' }]);
});
