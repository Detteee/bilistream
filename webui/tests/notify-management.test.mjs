import test from 'node:test';
import assert from 'node:assert/strict';
import { nodeManagementUrl, settingsWriterView } from '../src/js/notify-management.js';

const config = { cluster: { node_id: 'local', public_api_url: 'https://local.example/panel/',
  peers: [{ node_id: 'writer', api_url: 'https://writer.example/' }] } };

test('management links use only configured credential-free HTTP(S) node addresses', () => {
  assert.equal(nodeManagementUrl(config, 'local'), 'https://local.example/panel/');
  assert.equal(nodeManagementUrl(config, 'writer'), 'https://writer.example/');
  assert.equal(nodeManagementUrl(config, 'unconfigured'), '');
  for (const address of ['https://user:secret@node.example', 'https://node.example/?token=secret',
    'https://node.example/#secret', 'https://node.example/?', 'javascript:alert(1)', '//node.example',
    'https://node.example/\n', 'https://node.example\\@other.example']) {
    assert.equal(nodeManagementUrl({ cluster: { node_id: 'local', public_api_url: address } }, 'local'), '');
  }
});

test('settings writer is current openid writer, independent of runtime readiness and historic publisher', () => {
  const status = { openid_writer: { node_id: 'local', is_local: true }, node_id: 'local',
    bot_profile: { writer: 'writer', resources_missing: true, text_configured: false, control_current: false },
    owner_node: 'writer', authority: 'none' };
  assert.equal(settingsWriterView(status, config).writable, true);
  const remote = settingsWriterView({ ...status, openid_writer: { node_id: 'writer', is_local: false } }, config);
  assert.equal(remote.writable, false);
  assert.equal(remote.url, 'https://writer.example/');
  assert.match(remote.text, /writer.*草稿/);
});

test('missing, absent and stopped writer states do not claim saving is available', () => {
  assert.equal(settingsWriterView(null, config).state, 'unknown');
  assert.equal(settingsWriterView({}, config).writable, false);
  assert.equal(settingsWriterView({ openid_writer: null }, config).state, 'waiting');
  assert.equal(settingsWriterView({ openid_writer: { node_id: 'local', is_local: true }, worker_running: false }, config).writable, false);
});

test('receiving a known pending shared profile holds writes without using model readiness', () => {
  const status = { openid_writer: { node_id: 'local', is_local: true }, bot_profile: { pending_revision: 4 } };
  assert.equal(settingsWriterView(status, config).state, 'pending');
  assert.equal(settingsWriterView(status, config).writable, false);
  assert.equal(settingsWriterView({ ...status, bot_profile: { pending_revision: null, text_configured: false } }, config).writable, true);
});
