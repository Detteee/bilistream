import assert from 'node:assert/strict';
import { test } from 'node:test';
import { streamCardNote } from '../public-src/js/streams.js';

test('switchable stream has no card note', () => {
  assert.equal(streamCardNote({ switchable: true, reason: null }), '');
});

test('global gate reasons do not repeat as card notes', () => {
  assert.equal(streamCardNote({ switchable: false, reason: 'restreaming' }), '');
  assert.equal(streamCardNote({ switchable: false, reason: 'danmaku_disabled' }), '');
});

test('stream-specific blocks stay visible as card notes', () => {
  assert.equal(
    streamCardNote({ switchable: false, reason: 'banned_keyword', reason_keywords: ['歌回'] }),
    '不可点播：标题/分区包含 歌回',
  );
  assert.equal(
    streamCardNote({ switchable: false, reason: 'earlier_banned_keyword', reason_keywords: ['杂谈', '限定'] }),
    '不可点播：标题/分区包含 杂谈/限定',
  );
  assert.equal(
    streamCardNote({ switchable: false, reason: 'unsupported_platform' }),
    '该平台不支持弹幕点播',
  );
  assert.equal(
    streamCardNote({ switchable: false, reason: 'unknown_channel' }),
    '该频道不在点播列表中',
  );
  assert.equal(
    streamCardNote({ switchable: false, reason: 'no_command_name' }),
    '该频道没有可用的点播名称',
  );
});
