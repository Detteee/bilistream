import test from 'node:test';
import assert from 'node:assert/strict';

globalThis.document ??= { addEventListener() {} };
const { sharedBinding, sharedEdit, sameSharedBinding, sharedRead, sharedWrite, sharedOutcomeUnknown, mergeSharedSettings, sharedQuery } = await import('../src/js/notify-shared.js');
const { settingsWriterView } = await import('../src/js/notify-management.js');
const binding = { writer: 'ny', namespace: 'a'.repeat(64) };
const metadata = { version: 1, writable: true, writer: 'ny', binding };
const reply = (status, body) => ({ status, ok: status < 300, text: async () => JSON.stringify(body) });

test('bindings are immutable snapshots and absent or malformed metadata never authorizes a write', async () => {
  const mutable = { ...binding };
  const captured = sharedBinding(mutable);
  mutable.writer = 'jp';
  assert.equal(captured.writer, 'ny');
  assert.equal(Object.isFrozen(captured), true);
  for (const invalid of [null, {}, { version: 1 }, { version: 1, writer: 'ny' }, { ...metadata, binding: { ...binding, namespace: 'other' } }]) {
    assert.equal(sharedEdit({ shared_edit: invalid }), null);
  }
  assert.equal(sameSharedBinding(null, null), false);
  assert.equal(sameSharedBinding(binding, { ...binding, writer: 'jp' }), false);
  assert.equal(sameSharedBinding(binding, { ...binding, namespace: 'b'.repeat(64) }), false);
  const original = globalThis.fetch;
  let calls = 0;
  globalThis.fetch = async () => { calls++; throw new Error('unexpected network'); };
  try {
    await assert.rejects(sharedWrite('providers', {}, null), error => error.status === 409 && !sharedOutcomeUnknown(error));
    await assert.rejects(sharedWrite('arbitrary-route', {}, binding), error => error.status === 400);
    assert.equal(calls, 0);
  } finally { globalThis.fetch = original; }
});

test('any-node read and write use one same-origin typed request and original writer CAS', async () => {
  const original = globalThis.fetch;
  const calls = [];
  globalThis.fetch = async (url, options) => {
    calls.push({ url, method: options.method, body: JSON.parse(options.body) });
    return reply(200, { success: true, data: { revision: calls.length === 1 ? 95 : 96 }, shared_edit: metadata });
  };
  try {
    const read = await sharedRead('settings');
    assert.equal(read.data.revision, 95);
    assert.deepEqual(read.data.shared_edit.binding, binding);
    await sharedWrite('config', { config: { llm: { pins: ['草稿'] } }, expected_revision: 95 }, read.data);
    assert.deepEqual(calls, [
      { url: '/api/notify/shared/read', method: 'POST', body: { operation: 'settings', payload: {}, binding: null } },
      { url: '/api/notify/shared/write', method: 'POST', body: { operation: 'config', payload: { config: { llm: { pins: ['草稿'] } }, expected_revision: 95 }, binding } },
    ]);
  } finally { globalThis.fetch = original; }
});

test('401, response loss and malformed success never replay a shared write', async () => {
  const original = globalThis.fetch;
  try {
    for (const [response, uncertain] of [
      [() => reply(401, { success: false }), false],
      [() => { throw new TypeError('connection lost'); }, true],
      [() => reply(503, { success: false, data: { outcome: 'unknown' } }), true],
      [() => reply(503, { success: false, data: { outcome: 'not_sent' } }), false],
      [() => reply(200, { success: true, data: { revision: 96 }, shared_edit: { version: 1 } }), true],
      [() => reply(200, { success: true, data: { revision: 96 }, shared_edit: { ...metadata, binding: { ...binding, namespace: 'b'.repeat(64) } } }), true],
    ]) {
      let calls = 0;
      globalThis.fetch = async () => { calls++; return response(); };
      await assert.rejects(sharedWrite('providers', { expected_revision: 95 }, binding), error => sharedOutcomeUnknown(error) === uncertain);
      assert.equal(calls, 1);
    }
  } finally { globalThis.fetch = original; }
});

test('参考上传与原operation状态读取走已注册的共享通道和固定binding', async () => {
  const original = globalThis.fetch;
  const calls = [];
  globalThis.fetch = async (url, options) => {
    calls.push({ url, body: JSON.parse(options.body) });
    return reply(200, { success: true, data: {}, shared_edit: metadata });
  };
  try {
    const payload = { operation_id: `r${'b'.repeat(64)}`, sha256: 'b'.repeat(64), name: '角色图', base64: 'AA==' };
    await sharedWrite('character_reference_upload', payload, binding);
    await sharedRead('character_reference_upload_status', { operation_id: payload.operation_id }, binding);
    assert.deepEqual(calls, [
      { url: '/api/notify/shared/write', body: { operation: 'character_reference_upload', payload, binding } },
      { url: '/api/notify/shared/read', body: { operation: 'character_reference_upload_status', payload: { operation_id: payload.operation_id }, binding } },
    ]);
  } finally { globalThis.fetch = original; }
});

test('writer projection supplies shared revisions while local runtime/gallery stay local', () => {
  const local = { revision: 8, config: { qq: { token_url: 'local' } }, llm: { stickers: { items: ['ca'] }, participation: { local: 'ca' }, kb_stats: { count: 1 }, meme_stats: { count: 2 }, packs: { packs: ['local-only'] } }, quota: 3 };
  const remote = { revision: 95, secret_revision: 61, config: { llm: { pins: ['ny'] } }, llm: { stickers: { items: ['ny'] }, participation: { local: 'ny' }, packs: { packs: ['writer-pack'] }, providers: [] } };
  const combined = mergeSharedSettings(local, { success: true, data: remote, shared_edit: metadata });
  assert.equal(local.revision, 8);
  assert.equal(local.config.qq.token_url, 'local');
  assert.equal(combined.revision, 95);
  assert.deepEqual(combined.llm.stickers, local.llm.stickers);
  assert.deepEqual(combined.llm.participation, local.llm.participation);
  assert.deepEqual(combined.llm.packs, remote.llm.packs);
  assert.deepEqual(combined.local_packs, local.llm.packs);
  assert.equal(combined.quota, undefined);
  const writable = settingsWriterView({ openid_writer: { node_id: 'ny', is_local: false } }, {}, metadata);
  assert.equal(writable.writable, true);
  assert.equal(writable.url, '');
  assert.match(writable.text, /本页编辑.*自动同步/);
  assert.equal(settingsWriterView({ openid_writer: { node_id: 'jp', is_local: false } }, {}, metadata).writable, false);
  assert.deepEqual(sharedQuery('/api/notify/llm/memory?all=true&local_id=2&expected_revision=71&expected_generation=4&selection=%7B%7D'), { all: true, local_id: 2, expected_revision: 71, expected_generation: 4, selection: '{}' });
});

test('learning debug reads and explicit disposal use separate typed operations with the captured binding', async () => {
  const original = globalThis.fetch;const calls = [];
  globalThis.fetch = async (url, options) => { calls.push({ url, body: JSON.parse(options.body) }); return reply(200, { success: true, data: {}, shared_edit: metadata }); };
  try {
    await sharedRead('learning_debug', { id: 'lb_debug' }, binding);
    await sharedWrite('learning_debug_discard', { id: 'lb_debug', execution_node: 'ny', revision: 7 }, binding);
    assert.deepEqual(calls, [
      { url: '/api/notify/shared/read', body: { operation: 'learning_debug', payload: { id: 'lb_debug' }, binding } },
      { url: '/api/notify/shared/write', body: { operation: 'learning_debug_discard', payload: { id: 'lb_debug', execution_node: 'ny', revision: 7 }, binding } },
    ]);
  } finally { globalThis.fetch = original; }
});
