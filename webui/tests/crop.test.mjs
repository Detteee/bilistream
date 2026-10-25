import assert from 'node:assert/strict';
import { test } from 'node:test';

globalThis.window = { configData: {} };
globalThis.document = {
  addEventListener() {},
  getElementById() { return null; },
  querySelector() { return null; },
  querySelectorAll() { return []; },
  createElement() { return {}; },
};

const { cropSaveFollowUps } = await import('../src/js/crop.js');

test('crop apply-and-restart still restarts after a pending 裁剪切换', () => {
  assert.deepEqual(cropSaveFollowUps(true, true), ['switch', 'restart']);
  assert.deepEqual(cropSaveFollowUps(true, false), ['switch']);
  assert.deepEqual(cropSaveFollowUps(false, true), ['restart']);
  assert.deepEqual(cropSaveFollowUps(false, false), []);
});
