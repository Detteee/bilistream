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

const { cropSaveFollowUps, cropTargetChannelId, createCropUpdatePayload } = await import('../src/js/crop.js');

test('crop apply-and-restart still restarts after a pending 裁剪切换', () => {
  assert.deepEqual(cropSaveFollowUps(true, true), ['switch', 'restart']);
  assert.deepEqual(cropSaveFollowUps(true, false), ['switch']);
  assert.deepEqual(cropSaveFollowUps(false, true), ['restart']);
  assert.deepEqual(cropSaveFollowUps(false, false), []);
});

test('crop save binds the pending or configured channel', () => {
  assert.equal(
    cropTargetChannelId('twitch', { twitchChannelId: 'example_channel_103', channelId: 'UCother' }),
    'example_channel_103'
  );
  assert.equal(
    cropTargetChannelId('youtube', { channelId: 'UCpending' }, { youtube: { channel_id: 'UCconfig' } }),
    'UCpending'
  );
  assert.equal(
    cropTargetChannelId('youtube', null, { youtube: { channel_id: 'UCconfig' } }),
    'UCconfig'
  );
  assert.deepEqual(
    createCropUpdatePayload('twitch', true, { x: 16, y: 8, width: 320, height: 180 }, 'example_channel_103'),
    { platform: 'twitch', enabled: true, x: 16, y: 8, width: 320, height: 180, channel_id: 'example_channel_103' }
  );
  assert.deepEqual(
    createCropUpdatePayload('twitch', false),
    { platform: 'twitch', enabled: false }
  );
});
