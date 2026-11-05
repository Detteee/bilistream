import test from 'node:test';
import assert from 'node:assert/strict';
import { restartOutcome, updateCompleted, updateRestartFailed } from '../src/js/restart-state.js';

test('accepted request and unchanged process are not restart completion', () => {
  for (const state of ['idle', 'preparing', 'accepted', 'resumed']) {
    assert.equal(restartOutcome('before', { boot_id: 'before', state, stream_preserved: true }), 'pending');
  }
  assert.equal(restartOutcome('before', { boot_id: 'after', state: 'accepted' }), 'pending');
  assert.equal(restartOutcome('before', undefined), 'pending');
});

test('only a fresh replacement image reporting completed adoption is preserved', () => {
  const resumed = { boot_id: 'after', state: 'resumed', stream_preserved: true };
  assert.equal(restartOutcome('before', resumed), 'preserved');
  assert.equal(restartOutcome('before', resumed, true), 'pending');
  assert.equal(restartOutcome('before', { ...resumed, stream_preserved: false }), 'restarted');
  assert.equal(restartOutcome('before', { ...resumed, state: 'failed' }), 'failed');
  assert.equal(restartOutcome('before', { ...resumed, boot_id: 'before', state: 'failed' }), 'failed');
});

test('same-version updates require a new completed process when protocol is available', () => {
  const version = { version: '0.8.0', restart: { boot_id: 'before', state: 'resumed', stream_preserved: true } };
  assert.equal(updateCompleted('before', version, { phase: 'idle' }, '0.8.0'), false);
  assert.equal(updateCompleted('before', { ...version, restart: { ...version.restart, boot_id: 'after' } }, { phase: 'idle' }, '0.8.0'), true);
  assert.equal(updateCompleted('before', { ...version, version: '0.7.0' }, { phase: 'idle' }, '0.8.0'), false);
  assert.equal(updateCompleted(null, { version: '0.8.0' }, { phase: 'restarting' }, '0.8.0'), false);
  assert.equal(updateCompleted(null, { version: '0.8.0' }, { phase: 'idle' }, '0.8.0'), true);
});

test('retry download ignores a previous restart failure but reports this attempt failure', () => {
  const version = { restart: { boot_id: 'before', state: 'failed' } };
  assert.equal(updateRestartFailed('before', version, { phase: 'downloading' }), false);
  assert.equal(updateRestartFailed('before', version, { phase: 'installing' }), false);
  assert.equal(updateRestartFailed('before', version, { phase: 'restarting' }), true);
  assert.equal(updateRestartFailed('before', { restart: { ...version.restart, boot_id: 'after' } }, { phase: 'idle' }), true);
  assert.equal(updateRestartFailed('before', {}, { phase: 'idle' }), false);
});
