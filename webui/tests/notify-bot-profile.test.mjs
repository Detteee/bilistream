import test from 'node:test';
import assert from 'node:assert/strict';
import { botProfileRows, botProfileSummary, botProfileWriteError, notifyRefusal } from '../src/js/notify-state.js';

const profile = (extra = {}) => ({
  revision: 14, writer: 'example-primary', profile_current: true,
  assistant_enabled: true, text_configured: true, text_data_current: true,
  resources_missing: false, control_current: true, ...extra,
});
const status = (extra = {}) => ({
  node_id: 'example-backup', cluster_enabled: true, notify_node: 'example-primary',
  authority_node_id: 'example-backup',
  openid_writer: { node_id: 'example-backup', is_local: true },
  bot_profile: profile(), nodes: [], ...extra,
});
const row = (rows, label) => rows.find(item => item.label === label);
const failure = (code, extra = {}) => ({ status: 409, body: { data: { code, ...extra } } });

test('bot status distinguishes current writer from the profile publisher and selected preference', () => {
  const rows = botProfileRows(status());
  assert.equal(row(rows, '设置保存节点').text, 'example-backup（本节点）');
  assert.equal(row(rows, '本机机器人配置').text, '版本 14 · 已同步');
  assert.equal(row(rows, '本机文字助手').text, '模型、知识与记忆已就绪');
  assert.equal(row(rows, '接管后的回复').text, '限制状态已恢复');
  assert.equal(botProfileSummary(status()), '已就绪');
  assert.deepEqual(botProfileRows({}), [], 'old status cannot claim profile or control readiness');
});

test('partial profile and per-path control waits are visible without exposing raw reasons', () => {
  const rows = botProfileRows(status({ bot_profile: profile({
    profile_current: false, pending_revision: 15, reason: 'profile_pending',
    text_data_current: false, control_current: false, resources_missing: true,
    control_waits: [{ path: 'passive', until: 1793782800, reason: 'canary-secret' },
      { path: 'active_day', until: 1793836800, reason: 'canary-openid' }],
  }) }));
  assert.match(row(rows, '本机机器人配置').text, /版本 14.*正在同步.*等待版本 15/);
  assert.equal(row(rows, '本机文字助手').text, '知识与记忆正在同步');
  assert.match(row(rows, '接管后的回复').text, /@ 与引用回复暂缓.*主动发送暂缓/);
  assert.equal(row(rows, '接管后的回复').warn, true);
  assert.match(row(rows, '本机图片与字体').text, /资源尚未补齐/);
  assert.doesNotMatch(JSON.stringify(rows), /canary/);
});

test('unknown control state and older peer stay unconfirmed even when text is synchronized', () => {
  const rows = botProfileRows(status({
    bot_profile: profile({ control_current: undefined }),
    nodes: [
      { node_id: 'example-current', is_local: true, fresh: true },
      { node_id: 'example-old', fresh: true },
      { node_id: 'example-down', fresh: false, bot_profile: profile() },
      { node_id: 'example-text', fresh: true, bot_profile: profile({ control_current: undefined }) },
      { node_id: 'example-ready', fresh: true, bot_profile: profile({ resources_missing: true }) },
    ],
  }));
  assert.equal(row(rows, '接管后的回复').text, '等待确认限制状态');
  assert.equal(botProfileSummary(status({ bot_profile: profile({ control_current: undefined }) })), '回复限制状态待恢复');
  const peers = row(rows, '备用节点').text;
  assert.match(peers, /example-old：尚未确认助手同步能力/);
  assert.match(peers, /example-down：离线/);
  assert.match(peers, /example-text：文字已同步，回复限制待确认/);
  assert.match(peers, /example-ready：文字已就绪，图片或字体缺失/);
  assert.doesNotMatch(peers, /example-current/);
});

test('shared-write failures distinguish owner, pending publication and ordinary revisions', () => {
  const moved = failure('not_owner', { owner: 'example-new' });
  assert.match(botProfileWriteError(moved), /可写节点 example-new.*草稿已保留/);
  assert.match(notifyRefusal(moved, null, { route: 'config' }).banner.lead, /可写节点 example-new/);
  assert.doesNotMatch(notifyRefusal(moved, null, { route: 'config' }).banner.lead, /绑定|解绑/);
  assert.equal(botProfileWriteError(failure('revision_conflict')), null);
  assert.match(botProfileWriteError(failure('text_publication_pending', { outcome: 'committed' })), /知识内容已保存.*避免重复提交/);
  assert.match(botProfileWriteError(failure('text_publication_pending')), /本次设置未保存.*草稿已保留/);
  assert.match(botProfileWriteError(failure('profile_pending')), /正在同步.*草稿已保留/);
});

test('checkpoint persistence failure is visible instead of claiming takeover readiness', () => {
  const state = status({ bot_profile: profile({ control_current: false, reason: 'control_checkpoint_failed' }) });
  assert.equal(botProfileSummary(state), '限制状态同步失败');
  assert.equal(row(botProfileRows(state), '接管后的回复').text, '限制状态同步失败');
  assert.equal(row(botProfileRows(state), '接管后的回复').warn, true);
});
