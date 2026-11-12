import test from 'node:test';
import assert from 'node:assert/strict';
import { controllerDocument, deferred } from './helpers/controller-dom.mjs';

globalThis.document ??= { addEventListener() {} };
const { createLearningDebug } = await import('../src/js/notify-learning-debug.js');
const binding = { writer: 'ny', namespace: 'a'.repeat(64) };
const metadata = { version: 1, writable: true, writer: 'ny', binding };
const ok = data => ({ success: true, data: { ...data, shared_edit: metadata }, shared_edit: metadata });
const capture = () => ({ id: 'lb_debug', availability: 'available', execution_node: 'ny', server_node: 'ny', revision: 7,
  expires_at: 86500, outcome: 'zero', counts: { received: 196, retained: 40, suffix: 23, eligible: 20, prepared: 12, selected: 3, request_chars: 2397,
    raw_proposals: 1, accepted_proposals: 0, filtered_proposals: 1 }, capture_limited: false, omitted_rows: 0,
  rows: [{ label: 'm1', speaker: 'speaker1', at: 90, text: '<img src=x onerror=bad> 原定义', stage: 'fit_omitted', selected: false },
    { label: 'm2', speaker: 'speaker2', at: 95, text: '只限周末，平日不适用。', stage: 'selected', selected: true }] });
const descendants = node => node.children.flatMap(child => [child, ...descendants(child)]);

function harness({ read = async () => ok(capture()), write = async () => ok({ id: 'lb_debug', availability: 'discarded' }), writable = true, confirm = () => true } = {}) {
  const doc = controllerDocument();
  const reads = []; const writes = []; const timers = new Map();
  let current = { shared_edit: metadata }; let time = 100; let sequence = 0; let permitted = writable;
  const debug = createLearningDebug({ doc, read: async (...args) => { reads.push(args); return read(...args); },
    write: async (...args) => { writes.push(args); return write(...args); }, getView: () => current, canWrite: () => permitted, confirm,
    now: () => time, schedule: (callback, delay) => { const id = ++sequence; timers.set(id, { callback, delay }); return id; }, cancel: id => timers.delete(id) });
  const details = debug.mount('lb_debug', binding);
  const control = () => ({ summary: details.children[0], status: details.children[1], body: details.children[2], reread: details.children[3], discard: details.children[4] });
  return { debug, doc, details, reads, writes, timers, control,
    async open() { details.open = true; await details.dispatch('toggle'); },
    async close() { details.open = false; await details.dispatch('toggle'); },
    move(value) { current = value; debug.availabilityChanged(); },
    permission(value) { permitted = value; debug.availabilityChanged(); },
    advance(value) { time = value; for (const timer of [...timers.values()]) timer.callback(); },
  };
}

test('debug opening reads once, renders exact bounded text and stage facts, and never marks claims viewed', async () => {
  const env = harness();
  assert.equal(env.reads.length, 0); assert.equal(env.writes.length, 0);
  await env.open();
  assert.deepEqual(env.reads, [['learning_debug', { id: 'lb_debug' }, binding]]);
  assert.equal(env.writes.length, 0);
  const { body } = env.control();
  assert.match(body.textContent, /收到196.*保留40.*最终选中3.*请求字符2397/);
  assert.match(body.textContent, /最终请求字符预算省略/);
  assert.match(body.textContent, /只限周末，平日不适用/);
  const quote = descendants(body).find(node => node.tagName === 'BLOCKQUOTE');
  assert.equal(quote.textContent, '<img src=x onerror=bad> 原定义');
  assert.equal(quote.children.length, 0);
  assert.equal(descendants(body).some(node => node.tagName === 'IMG'), false);
  assert.equal(env.debug.mount('lb_debug', binding), env.details);
  assert.equal(env.details.open, true);
  await env.close();assert.equal(env.control().body.textContent, '');
  await env.open();assert.equal(env.reads.length, 2, 'reopening revalidates source authorization');
  assert.equal(env.writes.length, 0);
});

test('only explicit confirmed disposal sends the exact execution-node revision and binding', async () => {
  let allowed = false;
  const env = harness({ confirm: () => allowed });
  await env.open();
  await env.control().discard.dispatch('click');assert.equal(env.writes.length, 0);
  allowed = true;await env.control().discard.dispatch('click');
  assert.deepEqual(env.writes, [['learning_debug_discard', { id: 'lb_debug', execution_node: 'ny', revision: 7 }, binding]]);
  assert.equal(env.control().body.textContent, '');
  assert.match(env.control().status.textContent, /已丢弃.*正式学习内容与来源证据保留/);
  await env.control().discard.dispatch('click');assert.equal(env.writes.length, 1);
});

test('lost discard responses require explicit readback and cannot silently replay', async () => {
  let discarded = false;
  const env = harness({ read: async () => ok(discarded ? { id: 'lb_debug', availability: 'discarded', server_node: 'ny' } : capture()),
    write: async () => { discarded = true; throw new TypeError('lost response'); } });
  await env.open();await env.control().discard.dispatch('click');
  assert.match(env.control().status.textContent, /结果待核对/);assert.equal(env.control().body.textContent, '');
  await env.control().discard.dispatch('click');assert.equal(env.writes.length, 1);
  assert.equal(env.reads.length, 1, 'no automatic read or mutation retry');
  await env.control().reread.dispatch('click');assert.equal(env.reads.length, 2);
  assert.match(env.control().status.textContent, /已丢弃/);assert.equal(env.writes.length, 1);
});

test('closed, detached and old-writer responses cannot restore cached private quotes', async () => {
  for (const action of ['close', 'detach', 'writer']) {
    const held = deferred();
    const env = harness({ read: () => held.promise });
    const opening = env.open();
    if (action === 'close') await env.close();
    if (action === 'detach') env.debug.detach('detail');
    if (action === 'writer') env.move({ shared_edit: { ...metadata, writer: 'jp', binding: { writer: 'jp', namespace: 'b'.repeat(64) } } });
    held.resolve(ok(capture()));await opening;
    assert.equal(env.control().body.textContent, '', action);
    assert.equal(env.writes.length, 0);
  }
});

test('hard expiry clears an open body without polling or extending the server deadline', async () => {
  const env = harness();await env.open();
  assert.equal(env.timers.size, 1);
  assert.equal([...env.timers.values()][0].delay, 86400000);
  env.advance(86500);
  assert.equal(env.control().body.textContent, '');assert.match(env.control().status.textContent, /超过 24 小时/);
  assert.equal(env.control().discard.hidden, true);assert.equal(env.reads.length, 1);assert.equal(env.writes.length, 0);
});

test('read failures and revoked or wrong-node replies clear prior text and never look like an empty window', async () => {
  let value = capture(); let fail = false;
  const env = harness({ read: async () => { if (fail) throw new Error('unavailable'); return ok(value); } });
  await env.open();fail = true;await env.control().reread.dispatch('click');
  assert.equal(env.control().body.textContent, '');assert.match(env.control().status.textContent, /unavailable/);
  fail = false;
  for (const availability of ['not_recorded', 'source_revoked', 'wrong_execution_node']) {
    value = { ...capture(), availability };await env.control().reread.dispatch('click');
    assert.equal(env.control().body.textContent, '');assert.equal(env.control().discard.hidden, true);
    assert.doesNotMatch(env.control().status.textContent, /已超过|没有可展示的弹幕行/);
  }
});

test('limited capture shows incomplete status, bounds forty rows and missing counts remain unknown', async () => {
  const value = capture();value.rows = Array.from({ length: 45 }, (_, index) => ({ ...value.rows[0], label: `m${index + 1}` }));
  value.omitted_rows = 5;value.capture_limited = true;delete value.counts.eligible;
  const env = harness({ read: async () => ok(value) });await env.open();
  assert.match(env.control().body.textContent, /合格未知/);assert.match(env.control().body.textContent, /副本不完整.*省略 5 行/);
  assert.equal(descendants(env.control().body).filter(node => node.tagName === 'BLOCKQUOTE').length, 40);
});

test('readonly or mismatched execution nodes preserve reads while refusing disposal', async () => {
  for (const writable of [false, true]) {
    const value = capture();if (writable) value.execution_node = 'jp';
    const env = harness({ writable, read: async () => ok(value) });await env.open();
    assert.equal(env.control().discard.disabled, true);await env.control().discard.dispatch('click');assert.equal(env.writes.length, 0);
    if (writable) assert.equal(env.control().body.textContent, '');
    assert.equal(env.reads.length, 1);
  }
});

test('unconfirmed disposal responses stay pending and an available readback never authorizes a replay', async () => {
  const env = harness({ write: async () => ok({ id: 'another', availability: 'discarded' }) });
  await env.open();await env.control().discard.dispatch('click');
  assert.match(env.control().status.textContent, /结果待核对/);
  await env.control().reread.dispatch('click');
  assert.match(env.control().status.textContent, /仍可读取.*不会再次提交/);
  assert.equal(env.control().discard.disabled, true);
  await env.control().discard.dispatch('click');assert.equal(env.writes.length, 1);
});

test('explicit refresh invalidates text before revalidation without replacing the open disclosure', async () => {
  let revoked = false;
  const env = harness({ read: async () => ok(revoked ? { id: 'lb_debug', availability: 'source_revoked' } : capture()) });
  await env.open();const original = env.details;
  revoked = true;env.debug.invalidate();
  assert.equal(env.control().body.textContent, '');assert.equal(env.details.open, true);
  assert.equal(env.debug.mount('lb_debug', binding), original);
  await env.debug.refreshOpened();
  assert.equal(env.control().body.textContent, '');assert.match(env.control().status.textContent, /来源或授权已变化/);
  assert.equal(env.writes.length, 0);assert.equal(env.reads.length, 2);
});

test('a response with a different writer binding cannot display its retained rows', async () => {
  const moved = { version: 1, writable: true, writer: 'jp', binding: { writer: 'jp', namespace: 'b'.repeat(64) } };
  const env = harness({ read: async () => ({ success: true, data: { ...capture(), shared_edit: moved }, shared_edit: moved }) });
  await env.open();assert.equal(env.control().body.textContent, '');assert.match(env.control().status.textContent, /回读不一致/);
});

test('writer permission loss clears cached text before a replacement binding arrives', async () => {
  const env = harness();await env.open();env.permission(false);
  assert.equal(env.control().body.textContent, '');assert.match(env.control().status.textContent, /权限已变化/);
  await env.control().discard.dispatch('click');assert.equal(env.writes.length, 0);
});

test('selected rows preserve stored text and show a distinct exact model excerpt only when it differs', async () => {
  const value = capture();
  value.rows = [
    { label: 'm1', speaker: 'speaker1', at: 90, text: '原文\u0001保留尾部…', model_text: '<入模>原文保留尾部', stage: 'selected', selected: true },
    { label: 'm2', speaker: 'speaker2', at: 95, text: '相同原文', model_text: '相同原文', stage: 'selected', selected: true },
    { label: 'm3', speaker: 'speaker3', at: 96, text: '未选中原文', model_text: '不应显示的值', stage: 'fit_omitted', selected: false },
  ];
  const env = harness({ read: async () => ok(value) });await env.open();
  const nodes = descendants(env.control().body);
  const quotes = nodes.filter(node => node.tagName === 'BLOCKQUOTE');
  assert.deepEqual(quotes.map(node => node.textContent), ['原文\u0001保留尾部…', '<入模>原文保留尾部', '相同原文', '未选中原文']);
  assert.equal(nodes.filter(node => node.tagName === 'STRONG' && node.textContent === '实际入模原文').length, 1);
  assert.ok(quotes.every(node => node.children.length === 0));
  assert.equal(env.writes.length, 0);
});


function completedContext(overrides = {}) {
  return {
    usage_batch_id: 'lb_debug', finished_at: 200, usage_complete: true,
    usage: { received: 20, retained: 18, processed: 0 },
    results: { total: 0, applied: 0, unchanged: 0, conflict: 0, rejected: 0 },
    ...overrides,
  };
}

test('same-id completed batch with extracting debug shows incomplete diagnostic without inventing proposal zeros', async () => {
  const value = capture();
  value.outcome = 'extracting';
  delete value.counts.raw_proposals;
  delete value.counts.accepted_proposals;
  delete value.counts.filtered_proposals;
  const env = harness({ read: async () => ok(value) });
  env.debug.mount('lb_debug', binding, 'detail', completedContext());
  await env.open();
  const body = env.control().body.textContent;
  assert.match(body, /批次已完成，但诊断记录不完整/);
  assert.doesNotMatch(body, /提取中|本次无新增提案/);
  assert.match(body, /处理0/);
  assert.match(body, /原提案未知/);
  assert.doesNotMatch(body, /原提案0/);
  assert.match(body, /收到196.*保留40.*最终选中3/);
});

test('unfinished or mismatched context leaves extracting unchanged', async () => {
  const value = { ...capture(), outcome: 'extracting' };
  const cases = [
    undefined,
    completedContext({ usage_complete: false }),
    completedContext({ usage_complete: true, finished_at: null }),
    completedContext({ usage_batch_id: 'other_batch' }),
  ];
  for (const context of cases) {
    const env = harness({ read: async () => ok(value) });
    env.debug.mount('lb_debug', binding, 'detail', context);
    await env.open();
    assert.match(env.control().body.textContent, /提取中/);
    assert.doesNotMatch(env.control().body.textContent, /批次已完成，但诊断记录不完整/);
  }
});

test('missing processed stays 未知 and observed zero stays 0 once a valid context is attached', async () => {
  const value = { ...capture(), outcome: 'extracting' };
  const unknown = harness({ read: async () => ok(value) });
  unknown.debug.mount('lb_debug', binding, 'detail', completedContext({ usage: { received: 20, retained: 18 } }));
  await unknown.open();
  assert.match(unknown.control().body.textContent, /批次已完成，但诊断记录不完整/);
  assert.match(unknown.control().body.textContent, /处理未知/);
  assert.doesNotMatch(unknown.control().body.textContent, /处理0/);
  const zero = harness({ read: async () => ok(value) });
  zero.debug.mount('lb_debug', binding, 'detail', completedContext({ usage: { processed: 0 } }));
  await zero.open();
  assert.match(zero.control().body.textContent, /处理0/);
});

test('expired discarded unavailable and wrong-node states keep existing guards over completion context', async () => {
  const completed = completedContext();
  const expired = harness();
  expired.debug.mount('lb_debug', binding, 'detail', completed);
  await expired.open();
  expired.advance(86500);
  assert.equal(expired.control().body.textContent, '');
  assert.match(expired.control().status.textContent, /超过 24 小时/);
  assert.doesNotMatch(expired.control().status.textContent, /批次已完成，但诊断记录不完整|提取中/);

  let value = { ...capture(), outcome: 'extracting' };
  const env = harness({ read: async () => ok(value) });
  env.debug.mount('lb_debug', binding, 'detail', completed);
  await env.open();
  for (const availability of ['not_recorded', 'discarded', 'source_revoked', 'wrong_execution_node']) {
    value = { ...capture(), outcome: 'extracting', availability };
    await env.control().reread.dispatch('click');
    assert.equal(env.control().body.textContent, '');
    assert.doesNotMatch(env.control().status.textContent, /批次已完成，但诊断记录不完整|提取中/);
  }
});

test('elapsed time alone never completes an extracting snapshot', async () => {
  const value = { ...capture(), outcome: 'extracting', expires_at: 86500 };
  const env = harness({ read: async () => ok(value) });
  env.debug.mount('lb_debug', binding, 'detail', completedContext({ finished_at: null, usage_complete: false }));
  await env.open();
  assert.match(env.control().body.textContent, /提取中/);
  env.advance(500);
  assert.match(env.control().body.textContent, /提取中/);
  assert.doesNotMatch(env.control().body.textContent, /批次已完成，但诊断记录不完整/);
});

test('remounting the same disclosure with a later same-id completion updates the extracting label', async () => {
  const value = { ...capture(), outcome: 'extracting' };
  const env = harness({ read: async () => ok(value) });
  await env.open();
  assert.match(env.control().body.textContent, /提取中/);
  env.debug.mount('lb_debug', binding, 'detail', completedContext());
  assert.match(env.control().body.textContent, /批次已完成，但诊断记录不完整/);
  assert.doesNotMatch(env.control().body.textContent, /提取中/);
});
