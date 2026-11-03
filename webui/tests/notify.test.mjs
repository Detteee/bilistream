import test from 'node:test';
import assert from 'node:assert/strict';
import {
  bindView, cardFontApplyError, configToForm, errorCopy, formToPatch, formatCountdown, formatUtc8, saveBody, selectState, validateForm,
} from '../src/js/notify-state.js';

const full = {
  config: { enabled: true, confirm_secs: 60, recovery_hold_secs: 30, cooldown_secs: 1800, critical_cooldown_secs: 600,
    qq: { appid_set: true, app_id_hint: '7890', keep_online: true,
      api_base: 'https://api.sgroup.qq.com', token_url: 'https://bots.qq.com/app/getAppAccessToken' } },
  appsecret_set: true,
  openid_set: true, openid_bound_at: 1_790_000_000, openid_revision: 3,
};

test('state selection follows the design table', () => {
  assert.equal(selectState({ loading: true }).key, 'loading');
  assert.equal(selectState({ loadError: new Error('x') }).key, 'load-error');
  assert.equal(selectState({ settings: { config: { qq: {} }, appsecret_set: false } }).key, 'off');
  assert.equal(selectState({ settings: { ...full, config: { ...full.config, enabled: false } } }).key, 'off-configured');
  const incomplete = selectState({ settings: { ...full, appsecret_set: false } });
  assert.equal(incomplete.key, 'incomplete');
  assert.deepEqual(incomplete.missing, ['AppSecret']);
  assert.equal(selectState({ settings: full, status: { authority: 'primary', gateway: { state: 'online' } } }).key, 'sender');
  assert.equal(selectState({ settings: full, status: { authority: 'primary', gateway: { state: 'offline' } } }).key, 'gateway-down');
  assert.equal(selectState({ settings: full, status: { authority: 'none', authority_node_id: 'a' } }).key, 'standby');
  assert.equal(selectState({ settings: full, status: { authority: 'none' } }).key, 'electing');
  assert.equal(selectState({ settings: full, status: { authority: 'no_quorum_fallback' } }).key, 'fallback');
  assert.equal(selectState({ settings: full, status: { authority: 'primary', local_last_send: { ok: false, code: 100016 } } }).key, 'failed');
});

test('form maps minutes to seconds and sends only changed keys', () => {
  const form = configToForm(full.config);
  assert.equal(form.cooldown_mins, '30');
  assert.equal(form.token_url, '');
  assert.deepEqual(formToPatch(form, form), {});
  assert.ok(!('admin_openid' in form), 'the openid is never part of the form (§16)');
  const edited = { ...form, cooldown_mins: '45' };
  assert.deepEqual(formToPatch(edited, form), { cooldown_secs: 2700 });
  const cleared = { ...form, confirm_secs: '' };
  assert.deepEqual(formToPatch(cleared, { ...form, confirm_secs: '90' }), { confirm_secs: 60 });
});

test('validation blocks bad values and warns on odd openids', () => {
  const form = configToForm(full.config);
  assert.deepEqual(validateForm(form).errors, {});
  const bad = validateForm({ ...form, app_id: '12ab', confirm_secs: '601', token_url: 'http://x' });
  assert.equal(bad.errors.app_id, 'AppID 应为数字');
  assert.equal(bad.errors.confirm_secs, '需为 0–600 的整数');
  assert.ok(bad.errors.hosts);
  const odd = validateForm(form, { openidSet: true, openidText: 'ABC123' });
  assert.deepEqual(odd.errors, {});
  assert.ok(odd.warnings.admin_openid);
  const badId = validateForm(form, { openidText: 'ABC 123!' });
  assert.ok(badId.errors.admin_openid);
  assert.ok(!badId.errors.admin_openid.includes('ABC'), 'messages never quote the input');
  assert.ok(validateForm(form, { openidSet: false }).warnings.admin_openid, 'enabled without an openid warns');
  assert.ok(validateForm({ ...form, critical_cooldown_mins: '60' }).warnings.critical_cooldown_mins);
});

test('error codes map to copy', () => {
  assert.equal(errorCopy(100016)[0], '凭据无效');
  assert.equal(errorCopy(40034105)[0], '主动消息不可用');
  assert.equal(errorCopy(null, '')[0], '无法连接 QQ');
  assert.equal(errorCopy(123, '奇怪')[0], '奇怪');
});

test('bind view shows code, countdown, success and expiry', () => {
  assert.equal(bindView({ state: 'idle' }).hidden, true);
  const waiting = bindView({ state: 'waiting', code: '482913', mode: 'code', remaining_secs: 300 }, 61);
  assert.equal(waiting.code, '482913');
  assert.equal(waiting.badge, '剩余 3:59');
  assert.equal(waiting.text, '在 QQ 向机器人发送此码');
  assert.equal(waiting.cancel, true);
  assert.equal(bindView({ state: 'waiting', code: '1', remaining_secs: 10 }, 11).state, 'expired');
  const bound = bindView({ state: 'bound', via: 'message', at: 1760166000 });
  assert.equal(bound.badge, '绑定成功');
  assert.equal(bindView({ state: 'expired', at: 1 }).badge, '已过期');
  assert.equal(formatCountdown(65), '1:05');
  assert.equal(formatUtc8(1760166000), '10-11 15:00');
});

import {
  addWatch, filterCandidates, removeWatch, watchEntryError, watchKey,
} from '../src/js/notify-state.js';

test('watch list: identity, validation, add/remove and patch', () => {
  // Account keys exist only for retained manual entries; a saved entry names a channel.
  assert.equal(watchKey({ platform: 'twitch', channel_id: 'SomeLogin' }), 'twitch:somelogin');
  assert.equal(watchKey({ kind: 'configured', name: '主频道' }), 'configured:主频道');
  let list = [];
  ({ list } = addWatch(list, { kind: 'configured', name: '主频道' }));
  assert.deepEqual(list, [{ kind: 'configured', name: '主频道' }]);
  assert.equal(addWatch(list, { kind: 'configured', name: '主频道' }).error, '已在关注列表中');
  assert.equal(watchEntryError({ kind: 'configured', name: '' }), '请选择已配置的频道');
  assert.equal(watchEntryError({ platform: 'youtube', channel_id: 'UCabc' }), '请选择已配置的频道');
  assert.match(watchEntryError({ kind: 'manual', name: 'x' }), /仅可关注/);
  const candidates = [
    { kind: 'configured', name: '主频道', platforms: ['youtube'] },
    { kind: 'configured', name: '副频道', platforms: ['twitch'] },
  ];
  assert.deepEqual(filterCandidates(candidates, '').map(c => c.name), ['主频道', '副频道']);
  assert.deepEqual(filterCandidates(candidates, '副').map(c => c.name), ['副频道']);
  list = removeWatch(list, 'configured:主频道');
  assert.equal(list.length, 0);

  const base = configToForm({ watch: { enabled: false, channels: [] } });
  assert.equal(base.commands_enabled, true);
  const next = { ...base, watch_enabled: true, watch_channels: JSON.stringify([{ kind: 'configured', name: '副频道' }]) };
  const patch = formToPatch(next, base);
  assert.deepEqual(patch.watch, { enabled: true, channels: [{ kind: 'configured', name: '副频道' }] });
  assert.equal(patch.commands_enabled, undefined);
  assert.deepEqual(formToPatch({ ...base, commands_enabled: false }, base), { commands_enabled: false });
});

test('group watch keeps its own draft, base revision and conflict code', () => {
  const base = configToForm({ watch: { enabled: false, channels: [] }, group_watch: { enabled: false, channels: [] } });
  const next = {
    ...base,
    group_watch_enabled: true,
    group_watch_channels: JSON.stringify([{ kind: 'configured', name: '副频道' }]),
  };
  const patch = formToPatch(next, base);
  assert.deepEqual(patch.group_watch, { enabled: true, channels: [{ kind: 'configured', name: '副频道' }] });
  assert.equal(patch.watch, undefined, 'the private draft is untouched');
  const body = saveBody({ revision: 7, watch_revision: 3, group_watch_revision: 11 }, patch);
  assert.equal(body.base_watch_revision, undefined);
  assert.equal(body.base_group_watch_revision, 11);
  assert.equal(notifyRefusal({ body: { data: { code: 'group_watch_conflict' } } }).kind, 'credentials_conflict');
  const unknown = notifyRefusal({ body: { data: { code: 'group_watch_unknown_channel' } } }, null, { route: 'config' });
  assert.equal(unknown.kind, 'watch');
  assert.equal(unknown.banner.action.target, 'refresh');
});
test('eligible senders share the same connection states and neutral wording', () => {
  const settings = { appsecret_set: true, openid_set: true, config: { enabled: true, qq: { appid_set: true, app_id_hint: '1' } } };
  for (const state of ['online', 'offline', 'failed']) {
    const primary = selectState({ settings, status: { authority: 'primary', gateway: { state } } });
    const delegate = selectState({ settings, status: { authority: 'delegate', gateway: { state } } });
    assert.deepEqual(delegate, primary);
    assert.doesNotMatch(delegate.badge, /代发/);
  }
  assert.equal(selectState({ settings, status: { authority: 'delegate', gateway: { state: 'online' } } }).key, 'sender');
  assert.equal(selectState({ settings, status: { authority: 'delegate', gateway: { state: 'failed' } } }).key, 'gateway-failed');
});

// Batch 2: the badge follows the sender node's last send (sender.last_send).
import {
  localOutcome as b2localOutcome, middleTruncate as b2middleTruncate, selectState as b2selectState,
  senderOutcome as b2senderOutcome, staleLocalFailure as b2staleLocalFailure,
} from '../src/js/notify-state.js';

const b2settings = { config: { enabled: true, qq: { appid_set: true, app_id_hint: '1' } }, appsecret_set: true, openid_set: true };

test('senderOutcome prefers sender.last_send and maps via to mode', () => {
  const status = { sender: { node: 'tokyo-1', last_send: { at: 200, ok: true, code: null, via: 'passive' } }, local_last_send: { ok: false, at: 100, code: 22009, node_id: 'osaka-2' } };
  assert.deepEqual(b2senderOutcome(status), { ok: true, at: 200, mode: 'passive', code: null, reason: null, trace_id: null, node_id: 'tokyo-1' });
  assert.equal(b2senderOutcome({ sender: { node: 'tokyo-1', last_send: null } }), null);
  assert.equal(b2senderOutcome({ local_last_send: { ok: true, at: 1 } }).at, 1, 'no sender block falls back to the local outcome');
  assert.equal(b2localOutcome({ local_last_send: { at: 5 }, last_outcome: { at: 1 } }).at, 5);
  assert.equal(b2localOutcome({ last_outcome: { at: 1 } }), null, 'the deprecated last_outcome key is not read');
});

test('a stale local failure on a standby is a detail row, not a red badge', () => {
  const status = {
    authority: 'none', authority_node_id: 'tokyo-1', node_id: 'osaka-2',
    sender: { node: 'tokyo-1', last_send: { at: 200, ok: true, via: 'active' } },
    local_last_send: { ok: false, at: 100, code: 22009, node_id: 'osaka-2', trace_id: 't' },
  };
  assert.equal(b2selectState({ settings: b2settings, status }).key, 'standby');
  assert.equal(b2staleLocalFailure(status).code, 22009);
  const failing = { ...status, sender: { node: 'tokyo-1', last_send: { at: 300, ok: false, code: 40034105 } } };
  assert.equal(b2selectState({ settings: b2settings, status: failing }).key, 'failed');
  assert.equal(b2staleLocalFailure({ local_last_send: { ok: false, at: 1 } }), null, 'no duplicate row when the local outcome is the one shown');
});

test('middleTruncate keeps both ends of long ids', () => {
  assert.equal(b2middleTruncate('short'), 'short');
  const out = b2middleTruncate('0123456789abcdefghijklmnopqrstuvwxyz', 16);
  assert.equal(out.length, 16);
  assert.ok(out.startsWith('01234567') && out.endsWith('tuvwxyz') && out.includes('…'));
});

// §16: openid write-only, per-node credentials (1b) and the 1a fallback.
import { credentialRows, hasNodeCredentials } from '../src/js/notify-state.js';

test('missing openid comes from openid_set, never a value', () => {
  const st = selectState({ settings: { ...full, openid_set: false } });
  assert.equal(st.key, 'incomplete');
  assert.deepEqual(st.missing, ['管理员 openid']);
});

test('hasNodeCredentials needs the 1b boolean fields, not just a nodes array', () => {
  assert.equal(hasNodeCredentials({}), false);
  assert.equal(hasNodeCredentials({ nodes: [] }), false);
  assert.equal(hasNodeCredentials({ nodes: [{ node_id: 'a', notify_capable: true }] }), false, "today's nodes[] is 1a");
  assert.equal(hasNodeCredentials({ nodes: [{ node_id: 'a', appsecret_set: true, openid_set: false }] }), true);
});

const n = (node_id, appsecret_set, openid_set, extra = {}) => ({ node_id, appsecret_set, openid_set, notify_capable: true, fresh: true, ...extra });

test('2n and 2z only with 1b data; 2z wins; a QQ failure still wins', () => {
  const standby = { authority: 'none', authority_node_id: 'a' };
  const unready = { ...standby, nodes: [n('a', true, true), n('b', true, false, { is_local: true })] };
  const st = selectState({ settings: full, status: unready });
  assert.equal(st.key, 'node-unready');
  assert.deepEqual(st.lacks, ['管理员 openid']);
  assert.equal(selectState({ settings: full, status: { ...standby, nodes: [{ node_id: 'b', is_local: true, notify_capable: false }] } }).key, 'standby', '1a: no 2n');
  const none = { ...standby, nodes: [n('a', false, true), n('b', true, false, { is_local: true })] };
  assert.equal(selectState({ settings: full, status: none }).key, 'no-sender');
  assert.equal(selectState({ settings: full, status: { ...none, local_last_send: { ok: false, code: 100016 } } }).key, 'failed');
});

test('credentialRows shows booleans only and the unbind progress', () => {
  assert.deepEqual(credentialRows({ nodes: [{ node_id: 'a' }] }), [], '1a: row hidden');
  const status = { nodes: [n('a', true, true, { is_local: true }), n('b', false, false), n('c', true, true, { fresh: false })] };
  const rows = credentialRows(status);
  assert.deepEqual(rows.map(r => [r.secret.text, r.openid.text]), [
    ['AppSecret 已同步', 'openid 已同步'], ['AppSecret 未设置', 'openid 未同步'], ['AppSecret 已同步', 'openid 已同步'],
  ]);
  const unbinding = { nodes: [n('a', true, false, { is_local: true }), n('b', true, true), n('c', true, true, { fresh: false })] };
  const pend = credentialRows(unbinding, { pending: new Set(['b', 'c']), localUnbound: true });
  assert.deepEqual(pend.map(r => r.openid?.text ?? null), [null, '解绑中…', '等待节点上线后清除']);
  const done = credentialRows({ nodes: [n('a', true, false, { is_local: true }), n('b', true, false)] }, { localUnbound: true, cleared: new Map([['b', 1000]]), now: 5000 });
  assert.deepEqual(done.map(r => r.openid?.text ?? null), [null, '已清除']);
  assert.doesNotMatch(JSON.stringify(rows), /[0-9A-F]{16,}/, 'no id-like values');
});

import { appSecretSet, isHandoff, notifyRefusal, openidGate, senderBlockView } from '../src/js/notify-state.js';

test('openidGate: local, remote, null with reasons, and absent', () => {
  assert.deepEqual(openidGate({ openid_writer: { node_id: 'a', is_local: true } }), { enabled: true, hint: '' });
  const remote = openidGate({ openid_writer: { node_id: 'tokyo-1', is_local: false } });
  assert.equal(remote.enabled, false);
  assert.match(remote.hint, /^请在 tokyo-1 上绑定或解绑。/);
  assert.equal(openidGate({ openid_writer: null, authority: 'none', nodes: [{}, {}] }).hint, '暂无可写节点。发送节点尚未就绪，请稍后重试。');
  assert.match(openidGate({ openid_writer: null, authority: 'no_quorum_fallback' }).hint, /无法连接多数节点/);
  assert.match(openidGate({ openid_writer: null, enabled: false }).hint, /请先启用通知/);
  assert.match(openidGate({ openid_writer: null }).hint, /^暂无可写节点。请稍后重试。$/);
  assert.deepEqual(openidGate({ authority: 'none' }), { enabled: true, hint: '' }, 'absent key = unknown, enabled');
  assert.deepEqual(openidGate(null), { enabled: true, hint: '' });
  const handoff = { openid_writer: { node_id: 'b', is_local: true }, gateway_owner: { node_id: 'a', is_local: false } };
  assert.ok(isHandoff(handoff));
  assert.deepEqual(openidGate(handoff), { enabled: true, hint: '发送节点切换中，绑定可能暂时失败。' }, 'handoff hints, never disables');
  assert.equal(isHandoff({ openid_writer: { node_id: 'b', is_local: true }, gateway_owner: null }), false);
  assert.deepEqual(openidGate({ openid_writer: { node_id: 'solo', is_local: true }, gateway_owner: null }), { enabled: true, hint: '' }, 'single node, cluster off');
});

test('no writer: only explicit diagnostics explain quorum, handoff and membership waits', () => {
  const legacy = { openid_writer: null, authority: 'none', nodes: [{ fresh: true }, { fresh: true }, { fresh: true }] };
  assert.equal(senderBlockView(legacy), null);
  assert.doesNotMatch(openidGate(legacy).hint, /多数派/);
  for (const [data, badge, hint] of [
    [{ cluster_quorum: false }, '无多数派', '集群暂无多数派'],
    [{ sender_block_reason: 'no_quorum' }, '无多数派', '集群暂无多数派'],
    [{ cluster_quorum: true, sender_block_reason: 'handoff' }, '切换中', '发送节点切换中'],
    [{ cluster_quorum: true, sender_block_reason: 'membership_change' }, '成员变更中', '集群成员变更尚未完成'],
    [{ cluster_quorum: true, sender_block_reason: 'owner_unavailable' }, '等待活跃节点', '活跃节点尚未就绪'],
    [{ cluster_quorum: true, sender_block_reason: 'execution_blocked' }, '等待发送节点', '发送条件尚未满足'],
  ]) {
    const status = { ...legacy, ...data };
    assert.equal(selectState({ settings: full, status }).badge, badge);
    assert.equal(openidGate(status).hint, `暂无可写节点。${hint}，暂不能修改绑定。`);
    assert.equal(openidGate(status).enabled, false, 'diagnostics never relax the writer gate');
  }
  assert.equal(senderBlockView({ cluster_quorum: true, sender_block_reason: 'future_code' }), null);
  assert.equal(selectState({ settings: full, status: { ...legacy, cluster_quorum: true, sender_block_reason: null } }).badge, '等待选举');
});

test('notifyRefusal branches on data.code for every refusal', () => {
  const err = data => ({ status: 409, body: { success: false, message: 'x', data } });
  assert.equal(notifyRefusal(err({ code: 'not_owner', owner: 'tokyo-1' })).banner.text, '请在 tokyo-1 上绑定或解绑。');
  assert.equal(notifyRefusal(err({ code: 'not_owner' })).banner.text, '请在当前发送节点上绑定或解绑。');
  assert.equal(notifyRefusal(err({ code: 'revision_conflict', current_revision: 4 })).kind, 'revision');
  const handoff = { openid_writer: { node_id: 'b', is_local: true }, gateway_owner: { node_id: 'a', is_local: false } };
  assert.equal(notifyRefusal(err({ code: 'no_writer' }), handoff).banner.text, '发送节点切换中，请稍后重试。');
  assert.equal(notifyRefusal(err({ code: 'revision_conflict' }), null, { route: 'config' }).banner.lead, '设置已在其他地方更新，已刷新，请检查后重新保存。');
  assert.deepEqual(notifyRefusal(err({ code: 'already_bound' })).banner.action, { label: '去解除绑定', target: 'notify-clear-openid' });
  assert.equal(notifyRefusal(err({ code: 'already_bound' })).banner.lead, '已绑定，请先解除绑定再重新绑定。');
  assert.deepEqual(notifyRefusal(err({ code: 'credentials_missing' })).banner.action, { label: '去填写', target: 'credentials' });
  assert.equal(notifyRefusal(err({ code: 'bad_credentials' })).banner.action.label, '重新填写');
  assert.equal(notifyRefusal(err({ code: 'mystery' })), null);
  assert.equal(notifyRefusal(err(null)), null);
  assert.equal(notifyRefusal({ status: 409, body: { success: false, message: 'x' } }), null, 'missing data');
  assert.equal(notifyRefusal(new Error('network')), null);
});

test('appsecret_set is the only AppSecret flag', () => {
  assert.equal(appSecretSet({ appsecret_set: true }), true);
  assert.equal(appSecretSet({ appsecret_set: false }), false);
  assert.equal(appSecretSet(null), false);
});

import { noCapableNode } from '../src/js/notify-state.js';

test('status.warning wins over the per-node fallback', () => {
  const ready = [{ node_id: 'a', is_local: true, appsecret_set: true, openid_set: true }];
  const empty = [{ node_id: 'a', is_local: true, appsecret_set: false, openid_set: false }];
  assert.equal(noCapableNode({ warning: 'no_capable_node', nodes: ready }), true);
  assert.equal(noCapableNode({ warning: null, nodes: empty }), false);
  assert.equal(noCapableNode({ nodes: empty }), true, 'absent field falls back to nodes');
  assert.equal(noCapableNode({ nodes: ready }), false);
  assert.equal(noCapableNode({}), false);
  assert.equal(selectState({ settings: full, status: { warning: 'no_capable_node' } }).key, 'no-sender');
});

test('keep_online off: gateway_owner null between bind windows is not a handoff', () => {
  const st = { openid_writer: { node_id: 'a', is_local: true }, gateway_owner: null };
  assert.equal(isHandoff(st), false);
  assert.deepEqual(openidGate(st), { enabled: true, hint: '' });
  const remote = { openid_writer: { node_id: 'a', is_local: false }, gateway_owner: null };
  assert.equal(isHandoff(remote), false);
  assert.doesNotMatch(openidGate(remote).hint, /切换中/);
  assert.equal(isHandoff({ openid_writer: { node_id: 'a', is_local: true }, gateway_owner: { node_id: 'a', is_local: true } }), false);
});

import { liveRefusal, mergeOpenidFields } from '../src/js/notify-state.js';

test('B1: unbind keeps AppID and 启用', () => {
  const before = { config: { enabled: true, qq: { app_id: '1029384' } }, appsecret_set: true, openid_set: true, openid_bound_at: 1, openid_revision: 4, revision: 9 };
  const after = mergeOpenidFields(before, { openid_set: false, openid_bound_at: null, openid_revision: 5 });
  assert.equal(after.config.qq.app_id, '1029384');
  assert.equal(after.config.enabled, true);
  assert.equal(after.appsecret_set, true);
  assert.equal(after.revision, 9);
  assert.deepEqual([after.openid_set, after.openid_bound_at, after.openid_revision], [false, null, 5]);
  assert.equal(mergeOpenidFields(before, undefined).openid_set, false, 'empty body still marks unbound');
  assert.equal(mergeOpenidFields(before, { config: {} }).config.qq.app_id, '1029384', 'ignores non-openid keys');
});

test('B2: writer refusals follow fresh status and drop when controls re-enable', () => {
  const err = data => ({ status: 409, body: { success: false, message: 'x', data } });
  const remote = { openid_writer: { node_id: 'b', is_local: false } };
  const local = { openid_writer: { node_id: 'a', is_local: true } };
  assert.equal(liveRefusal(err({ code: 'not_owner', owner: 'b' }), 'openid', remote).kind, 'not_owner');
  assert.equal(liveRefusal(err({ code: 'not_owner', owner: 'b' }), 'openid', local), null);
  assert.equal(liveRefusal(err({ code: 'no_writer' }), 'openid', local), null);
  const noAuthority = { openid_writer: null, authority: 'none', nodes: [{}, {}] };
  assert.equal(liveRefusal(err({ code: 'no_writer' }), 'openid', noAuthority).banner.text, '发送节点尚未就绪，请稍后重试。');
  assert.equal(liveRefusal(err({ code: 'no_writer' }), 'openid', {}).kind, 'no_writer', 'unknown writer keeps the banner');
  assert.equal(liveRefusal(err({ code: 'bad_credentials' }), 'openid', local).kind, 'bad_credentials');
});

import { createSeq, mergeDraft, refusalSurvivesEdit, unbindFlow } from '../src/js/notify-state.js';

test('L1: a stale settings load landing last is ignored', async () => {
  const seq = createSeq();
  let applied = null;
  const load = async (data, delay) => {
    const token = seq.next();
    await new Promise(r => setTimeout(r, delay));
    if (seq.isCurrent(token)) applied = data;
  };
  const stale = load({ openid_set: true }, 20);   // older request, lands last
  const fresh = load({ openid_set: false }, 1);   // newer request, lands first
  await Promise.all([stale, fresh]);
  assert.equal(applied.openid_set, false, 'old response must not re-show 已绑定');
});

test('L2: unbind flow — DELETE then reload GET keeps AppID, 启用 and unsaved edits', async () => {
  const calls = [];
  const server = { config: { enabled: true, confirm_secs: 60, recovery_hold_secs: 30, cooldown_secs: 1800, critical_cooldown_secs: 600,
    qq: { app_id: '1020304050' } }, appsecret_set: true, openid_set: true, openid_bound_at: 1, openid_revision: 4, revision: 9 };
  const api = {
    async del(path, body) {
      calls.push(['DELETE', path, body]);
      server.openid_set = false; server.openid_bound_at = null; server.openid_revision = 5;
      return { data: { openid_set: false, openid_bound_at: null, openid_revision: 5 } };
    },
    async get(path) { calls.push(['GET', path]); return { data: structuredClone(server) }; },
  };
  const before = structuredClone(server);
  const baseline = configToForm(before.config);
  const draft = { ...baseline, confirm_secs: '75' };   // unsaved edit
  let reloaded = null;
  const { merged, reloaded: done } = await unbindFlow({
    settings: before,
    remove: body => api.del('/api/notify/openid', body),
    reload: async () => { reloaded = (await api.get('/api/notify')).data; },
  });
  assert.equal(merged.openid_set, false);
  assert.equal(merged.config.qq.app_id, '1020304050', 'AppID kept before the reload lands');
  await done;
  assert.deepEqual(calls.map(c => c.slice(0, 2)), [['DELETE', '/api/notify/openid'], ['GET', '/api/notify']]);
  assert.deepEqual(calls[0][2], { expected_openid_revision: 4 });
  assert.equal(reloaded.openid_set, false);
  assert.equal(reloaded.config.qq.app_id, '1020304050');
  assert.equal(reloaded.config.enabled, true);
  assert.equal(reloaded.appsecret_set, true);
  const next = configToForm(reloaded.config);
  const kept = mergeDraft(baseline, next, draft, Object.keys(draft));
  assert.equal(kept.confirm_secs, '75', 'unsaved edit survives the reload');
  assert.equal(kept.app_id, '1020304050');
  assert.equal(kept.enabled, true);
});

test('L3: credential hints survive unrelated edits until AppID or AppSecret changes', () => {
  const at = { app_id: '1020304050', app_secret: '' };
  for (const kind of ['bad_credentials', 'credentials_missing']) {
    assert.equal(refusalSurvivesEdit(kind, at, { app_id: '1020304050', app_secret: '' }), true, `${kind} kept`);
    assert.equal(refusalSurvivesEdit(kind, at, { app_id: '1020304051', app_secret: '' }), false, `${kind} AppID changed`);
    assert.equal(refusalSurvivesEdit(kind, at, { app_id: '1020304050', app_secret: 'x' }), false, `${kind} AppSecret changed`);
  }
  assert.equal(refusalSurvivesEdit('already_bound', at, at), false, 'other refusals clear on any edit');
  assert.equal(refusalSurvivesEdit('revision', at, at), false);
});

test('R1: writer refusals are only dropped against status fetched after the refusal', () => {
  const err = data => ({ status: 409, body: { success: false, message: 'x', data } });
  const local = { openid_writer: { node_id: 'a', is_local: true } };
  assert.equal(liveRefusal(err({ code: 'not_owner', owner: 'osaka-2' }), 'openid', local, false).kind, 'not_owner', 'stale local status keeps the banner');
  assert.equal(liveRefusal(err({ code: 'no_writer' }), 'openid', local, false).kind, 'no_writer');
  assert.equal(liveRefusal(err({ code: 'not_owner', owner: 'osaka-2' }), 'openid', local, true), null, 'fresh local status drops it');
});

test('font library controller wires FontLibrary v2 routes', async () => {
  const { readFileSync } = await import('node:fs');
  const src = readFileSync(new URL('../src/js/notify-font-library.js', import.meta.url), 'utf8');
  assert.match(src, /putJson\('\/api\/notify\/fonts\/selection'/, 'apply selection uses selection route');
  assert.match(src, /postJson\('\/api\/notify\/fonts'/, 'create uses POST /fonts');
  assert.match(src, /\/install/, 'install path present');
  assert.match(src, /setButtonLoading\(button, null, true\)/, 'loading uses (button, icon, on)');
  assert.match(src, /emoji: emojiChecked\(lib\)/, 'selection sends independent emoji flag');
  assert.match(src, /expected_revision/, 'CAS revision on mutations');
  assert.match(src, /preview\.className = 'btn-secondary compact-btn'/,
    '预览 is a secondary button, not ghost text');
  assert.match(src, /rename\.className = 'btn-secondary compact-btn'/,
    '改名 is a secondary button, not ghost text');
  assert.match(src, /btn-danger compact-btn/,
    '删除 uses danger chrome so it does not look like a label');
});

test('watch and font lists fill columns from the panel width, not the viewport', async () => {
  const { readFile } = await import('node:fs/promises');
  const css = await readFile(new URL('../src/styles.css', import.meta.url), 'utf8');
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  assert.match(css, /notify-watch-results,\s*\n\.notify-settings \.notify-font-list \{[\s\S]*?grid-template-columns: repeat\(auto-fill, minmax\(min\(12\.5rem, 100%\), 1fr\)\)/,
    'roster and fonts share a dense auto-fill grid so a wide panel packs more names');
  assert.match(css, /\.notify-settings \.notify-watch-results \{[\s\S]*?max-height: 20rem/,
    'watch roster stays a bounded scroll, not a page-length wall');
  assert.doesNotMatch(css, /@media \(max-width: 900px\) \{[\s\S]*?\.notify-watch-list/,
    '900px viewport no longer collapses the watch list to one stretched column');
  assert.match(html, /id="notify-watch-select-all"/, 'private watch list has select-all');
  assert.match(html, /id="notify-groups"[\s\S]*id="notify-group-watch"/,
    'QQ groups come first so the watch list can stay hidden until a group is ticked');
  assert.match(html, /<section class="notify-section notify-watch" id="notify-group-watch"[^>]*\bhidden\b/,
    'group watch list is hidden until JS finds a ticked group');
  assert.match(html, /id="notify-group-watch-select-all"/, 'group watch list has select-all');
  assert.match(html, /id="notify-card-font-mine-title"/, 'my-fonts section title present');
  assert.match(html, /id="notify-card-emoji-font"/, 'emoji fallback is a separate roster');
  assert.match(html, /从示例填入/, 'LXGW templates live under 从示例填入');
  assert.match(html, /<div class="notify-font-panel" id="notify-card-font-panel" hidden>/,
    'font library starts collapsed behind the summary row');
  assert.match(html, /id="notify-card-font-disclosure"[^>]*aria-controls="notify-card-font-panel"/,
    'font library opens from an explicit disclosure button');
  assert.match(html, /id="notify-card-font-template-list"/, 'templates have their own list');
  assert.match(html, /id="notify-card-font-add"/, 'add-and-install primary action');
  assert.match(html, /管理字体/, 'collapsed disclosure says 管理字体');
  assert.match(html, /标题 emoji 用这项，不参与随机/, 'emoji help stays off the CJK random pool');
  assert.match(html, /id="notify-llm-gate-pipeline"/, 'gate five-step pipeline present');
  assert.match(html, /id="notify-llm-gate-live"/, 'gate live strip present');
  assert.match(html, /id="notify-watch-disclosure"[^>]*aria-controls="notify-watch-body"/,
    'private watch roster opens from a disclosure button');
  assert.match(html, /<div class="notify-watch-body" id="notify-watch-body" hidden>/,
    'private watch roster starts collapsed');
  assert.match(html, /id="notify-group-watch-disclosure"[^>]*aria-controls="notify-group-watch-body"/,
    'group watch roster has its own disclosure button');
  assert.match(html, /class="settings-help-text notify-font-status"/,
    'apply-row status is a flex item, not the default block help text');
});

test('installed font cards stack actions under the title inside the dense grid', async () => {
  const { readFile } = await import('node:fs/promises');
  const css = await readFile(new URL('../src/styles.css', import.meta.url), 'utf8');
  assert.match(css, /#view-notify \.notify-font-entry \{[^}]*flex-direction:\s*column/s,
    'entry is a column so 预览/改名/删除 cannot sit beside the title in a 12.5rem cell');
  assert.match(css, /#view-notify \.notify-font-mine-list \{[^}]*minmax\(min\(18rem, 100%\), 1fr\)/s,
    'my-fonts cards are wider than watch-style name tiles');
  assert.match(css, /#view-notify \.notify-font-entry-head \{[^}]*grid-template-columns:\s*auto minmax\(0, 1fr\) auto/s,
    'title column minmax(0,1fr) so long names wrap instead of overflowing the card');
  assert.match(css, /#view-notify \.notify-font-entry-actions \{[^}]*margin-top:\s*auto/s,
    'actions pin to the bottom of equal-height cards');
});

test('empty font apply is refused when the server has no CJK font', () => {
  assert.equal(cardFontApplyError([], false), '服务器没有CJK字体，请勾选至少一个字体并下载');
  assert.equal(cardFontApplyError([], true), '');
  assert.equal(cardFontApplyError(['marker_gothic'], false), '');
});

test('R2: a successful 自动获取 POST clears an earlier refusal', async () => {
  const { readFileSync } = await import('node:fs');
  const src = readFileSync(new URL('../src/js/notify.js', import.meta.url), 'utf8');
  const body = src.slice(src.indexOf('async function startBind'), src.indexOf('async function cancelBind'));
  const post = body.indexOf("postJson('/api/notify/bind'");
  const clear = body.indexOf('clearRefusal()');
  const katch = body.indexOf('catch (error)');
  assert.ok(post > 0 && clear > post && clear < katch, 'clearRefusal() runs after the bind POST succeeds');
});
