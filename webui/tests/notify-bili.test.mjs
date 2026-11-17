import test from 'node:test';
import assert from 'node:assert/strict';
import { createBiliDraft, accountLine, lengthLine, sourceRows, assistantLine, deliveryLine, deliveryDetails, deliveryScope, biliManagementView, liveViewLine, policyAccountError, biliMemoryRows, biliMemoryPage } from '../src/js/notify-bili-state.js';
import { createBiliState } from '../mock/bili-fixtures.mjs';

const policy = () => ({ enabled:false, live_view:false, talk:50, task_limit:null, judge_limit:60, episodic:true, members:true, knowledge_docs:{} });
const memoryDomain = { kind: 'qq_group', local_id: 1, binding: 'group-binding' };
const memoryOrigin = { kind: 'bili_room', room_id: 777, binding: 'room-binding' };
const memoryMember = (index, facts = '') => ({ key: `member-${index}`, label: `观众 ${index}`, display_name: `观众 ${index}`,
  facts, notes:facts?[{id:`note-${index}`,revision:1,text:facts,enabled:true,principal:'operator',at:1}]:[], names: { revision: 2, observed: { value: `平台昵称 ${index}` }, aliases: [{ value: `旧称呼 ${index}` }] }, origin: memoryOrigin });
const memoryData = members => ({ domain: memoryDomain, origin: memoryOrigin, room_id: 777, link_generation: 1, shared_with_qq: true,
  revision: 6, episodes: [], members, learned: [] });

test('nickname-only records are not counted or rendered as substantive notes', () => {
  const rows = biliMemoryRows(memoryData(Array.from({ length: 6 }, (_, index) => memoryMember(index))));
  assert.equal(rows.length, 6);
  assert.equal(rows.reduce((total, row) => total + row.notes.length, 0), 0);
  assert.equal(biliMemoryPage(rows).count, 0);
  assert.equal(biliMemoryPage(rows, { kind: 'names' }).count, 6);
  assert.equal(rows.some(row => row.text.includes('暂无备注')), false);
  assert.equal(biliMemoryRows(memoryData([memoryMember(3)]), '旧称呼 3').length, 1);
});

test('member notes use the explicit scoped notes array and ignore retired automatic entries',()=>{
  const member=memoryMember(1,'人工备注');const other={...memoryMember(2),facts:'旧自动生成内容'};
  const data={...memoryData([member,other]),learned:[{id:'retired',value:{kind:'member_note',text:'不能显示的自动内容'}}],episodes:[{text:'不能显示的旧事件'}]};
  const rows=biliMemoryRows(data);assert.equal(rows.length,2);assert.equal(rows[0].notes.length,1);assert.equal(rows[1].notes.length,0);assert.equal(biliMemoryRows(data,'不能显示').length,0);assert.equal(biliMemoryRows(data,'旧自动').length,0);
});

test('memory paging remains bounded with 225 identities and searches the entire loaded snapshot', () => {
  const memory = memoryData(Array.from({ length: 225 }, (_, index) => memoryMember(index, index % 2 ? '有效备注' : '')));
  const rows = biliMemoryRows(memory);
  const first = biliMemoryPage(rows, { kind: 'all' });
  assert.equal(first.rows.length, 25);
  assert.equal(first.pages, 9);
  assert.equal(biliMemoryPage(rows, { kind: 'all', page: 999 }).page, 8);
  assert.equal(biliMemoryPage(rows, { kind: 'all', page: 8 }).rows.at(-1).title, '观众 224');
  assert.equal(biliMemoryPage(rows).count, 112);
  assert.equal(biliMemoryPage(rows, { kind: 'names' }).count, 113);
  assert.equal(biliMemoryPage(biliMemoryRows(memory, '旧称呼 224'), { kind: 'all' }).rows[0].member.key, 'member-224');
});

test('new runtime status cannot overwrite a dirty Bili draft or its CAS baseline', () => {
  const state=createBiliDraft();
  state.receive({policy:policy(),policy_revision:8});
  state.edit({talk:91,enabled:true});
  state.receive({policy:{...policy(),talk:12},policy_revision:9});
  assert.deepEqual(state.payload(),{expected_revision:8,policy:{...policy(),talk:91,enabled:true}});
  assert.equal(state.dirty,true);
  state.replace({policy:{...policy(),talk:91,enabled:true},policy_revision:10});
  assert.equal(state.dirty,false);
  assert.equal(state.payload().expected_revision,10);
});

test('main fallback is shown independently from configured dedicated identity', () => {
  const line=accountLine({configured:true,identity:{uid:123,name:'bot'},health:'invalid',effective_sender:'main'});
  assert.equal(line.name,'bot · UID 123');
  assert.equal(line.state,'登录失效');
  assert.match(line.effective,/主账号.*可选择只学习.*AI 发言需专用账号/);
  assert.match(accountLine({health:'valid'}).state,/待绑定/);
});

test('main Learn account readiness stays separate from runtime learning and AI speaking', () => {
  const account = { effective_sender: 'main', ai_account_ready: false, learning_account_ready: true };
  assert.match(accountLine(account).effective, /只学习账号已就绪.*AI 发言需专用账号/);
  assert.equal(policyAccountError({ mode: 'learn' }, account), '');
  assert.match(policyAccountError({ mode: 'participate' }, account), /AI 发言需专用账号/);
  assert.equal(policyAccountError({ mode: 'off' }, account), '');
  assert.match(assistantLine({ learning_ready: false }, { mode: 'learn' }, account), /等待接收或记忆同步/);
  assert.match(assistantLine({ learning_ready: true }, { mode: 'learn' }, account), /正在接收和整理.*保持静默/);
  assert.match(assistantLine({ learning_ready: true }, { mode: 'learn' }, { ...account, learning_account_ready: false }), /等待登录账号就绪/);
  assert.equal(policyAccountError({ mode: 'participate' }, { effective_sender: 'bot', ai_account_ready: true }), '');
});

test('unknown length stays unconfirmed and grants never expand to every QQ source', () => {
  assert.match(lengthLine(), /暂按 80 单位尝试.*80 → 60 → 40/);
  assert.match(lengthLine({units:40,confirmed:false}), /暂按 40 单位尝试/);
  assert.equal(lengthLine({units:80,confirmed:true}), '每条最多 80 单位');
  assert.equal(lengthLine({units:40,confirmed:true}),'每条最多 40 单位');
  const docs=[{id:'a',title:'VSPO'},{id:'b',title:'QQ private'}];
  assert.deepEqual(sourceRows(docs,{a:{reply:'on_demand',caption:false}}).map(r=>r.reply),['on_demand','off']);
});


test('restricted QQ sources stay disabled and readiness does not infer visibility', () => {
  const rows=sourceRows([{id:'public',scope:{all_assistant_groups:true}},{id:'private',scope:{local_ids:[1]}}],{private:{reply:'priority_excerpt'}});
  assert.equal(rows[0].eligible,true);
  assert.equal(rows[1].eligible,false);
  assert.match(deliveryLine({state:'api_accepted'}),/回显待确认/);
  assert.match(deliveryLine({state:'room_observed'}),/已观察/);
  assert.match(assistantLine({ready:true},{enabled:false}),/已关闭/);
  assert.match(assistantLine({wait_until:123},{enabled:true}),/恢复/);
});

test('delivery explains only typed evidence and preserves known refusal after cancellation', () => {
  const cases = { rate_limited:'限制发送频率', too_long:'弹幕长度', account_not_logged_in:'未登录', csrf_rejected:'发送校验失败',
    invalid_request:'拒绝了发送请求', content_filtered:'提示内容被过滤', duplicate:'提示重复弹幕', other_refusal:'具体原因未识别',
    http_error:'未确认', transport_error:'未确认', timeout:'未确认', invalid_response:'未确认', local_payload:'未发送',
    busy:'未发送', context_changed:'条件已变化', deadline_expired:'时限已过', cancelled_in_flight:'在途请求结果未确认', echo_unconfirmed:'回显未确认' };
  for (const [cause, text] of Object.entries(cases)) {
    assert.ok(deliveryLine({ state:'rejected', diagnostic:{ cause } }).includes(text), cause);
  }
  const partial = { state:'rejected', accepted:1, observed:1, http_attempts:2, cancelled:true,
    diagnostic:{ cause:'rate_limited', basis:'api_code', api_code:10031 } };
  assert.match(deliveryLine(partial), /已接受 1 条.*限制发送频率.*后续发送已取消/);
  assert.doesNotMatch(deliveryLine(partial), /结果未确认|重试后|过滤/);
  assert.match(deliveryDetails(partial), /实际请求 2 次.*接口接受 1 条.*房间回显 1 条.*API 10031/);
  assert.doesNotMatch(deliveryLine({ state:'unconfirmed' }), /过滤|屏蔽|未发送/);
  assert.match(deliveryLine({ state:'rejected', diagnostic:{ cause:'new_unknown_value', message:'SENSITIVE_BODY' } }), /原因未识别/);
  assert.doesNotMatch(deliveryLine({ state:'rejected', diagnostic:{ cause:'new_unknown_value', message:'SENSITIVE_BODY' } }), /SENSITIVE_BODY/);
  assert.equal(deliveryDetails({ http_attempts:'2', accepted:-1, diagnostic:{ api_code:'bad', http_status:999 } }), '');
});

test('delivery belongs to the original node room and binding without implying a current send', () => {
  assert.match(deliveryScope({node_id:'jp'}), /本节点 jp.*其他节点/);
  assert.match(deliveryLine({state:'api_accepted',room_id:777,current_binding:'previous_room'}), /此前房间 777/);
  assert.match(deliveryLine({state:'room_observed',current_binding:'previous_account'}), /此前账号/);
  assert.match(deliveryLine({state:'retired',current_binding:'unavailable'}), /原发送账号当前不可用/);
  assert.match(deliveryLine(null), /本节点暂无/);
});

test('raw numeric drafts stay invalid through polling and disabled caps retain their local value', () => {
  const state = createBiliDraft();
  state.receive({ policy: policy(), policy_revision: 1 });
  state.editNumber('talk', '');
  state.receive({ policy: { ...policy(), talk: 70 }, policy_revision: 2 });
  assert.equal(state.inputs.talk, '');
  assert.equal(state.dirty, true);
  assert.throws(() => state.payload(), /0–100/);
  for (const raw of ['-1', '101', '2.5', '1e2']) {
    state.editNumber('talk', raw);
    assert.throws(() => state.payload(), /0–100/);
    assert.equal(state.inputs.talk, raw);
  }
  state.editNumber('talk', '73');
  state.setLimit('task_limit', true);
  state.editNumber('task_limit', '241');
  state.setLimit('task_limit', false);
  assert.equal(state.payload().policy.task_limit, null);
  state.replace({ policy: state.payload().policy, policy_revision: 3 });
  state.receive({ policy: state.payload().policy, policy_revision: 4 });
  assert.equal(state.inputs.task_limit, '241');
  state.setLimit('task_limit', true);
  assert.equal(state.payload().policy.task_limit, 241);
  state.editNumber('judge_limit', '0');
  assert.throws(() => state.payload(), /1–1200/);
});

test('conflict waits for explicit reviewed rebase without losing draft or silently advancing CAS', () => {
  const state = createBiliDraft();
  state.receive({ policy: policy(), policy_revision: 1 });
  state.editNumber('talk', '91');
  state.markConflict();
  state.receive({ policy: { ...policy(), talk: 12 }, policy_revision: 2 });
  assert.equal(state.inputs.talk, '91');
  assert.throws(() => state.payload(), /最新版本/);
  state.rebase({ policy: { ...policy(), talk: 12 }, policy_revision: 2 });
  assert.equal(state.payload().expected_revision, 2);
  assert.equal(state.payload().policy.talk, 91);
  assert.equal(state.dirty, true);
});

test('account policy and memory management gates remain independent and missing room does not prevent repair', () => {
  const status = { mechanical_node: 'ca', account: { writer_local: true, sync_ready: true, takeover_ready: true, room_id: 0 }, assistant: { holder_ready: false } };
  assert.equal(biliManagementView(status).writable, true);
  assert.equal(biliManagementView(status).bind, true);
  assert.equal(biliManagementView(status).memoryWritable, false);
  assert.equal(biliManagementView(null).writable, false);
  assert.equal(biliManagementView({ account: {} }).kind, 'pending');
  status.account.writer_local = false;
  status.assistant.holder_ready = true;
  assert.equal(biliManagementView(status, { cluster: { node_id: 'ny' } }).kind, 'remote');
  assert.equal(biliManagementView(status).memoryWritable, true);
  status.mechanical_node = null;
  assert.equal(biliManagementView(status).kind, 'no_active');
  Object.assign(status.account, { writer_local: true, sync_ready: false });
  assert.equal(biliManagementView(status).kind, 'sync');
});

globalThis.window ||= {};
globalThis.document ||= { addEventListener() {} };
const { createBiliController } = await import('../src/js/notify-bili.js');

class Element {
  constructor(tag, doc) {
    this.tagName = tag.toUpperCase(); this.doc = doc; this.children = []; this.listeners = new Map();
    this.dataset = {}; this.attributes = {}; this.value = ''; this.disabled = false; this.hidden = false;
    this.checked = false; this.open = false; this._text = ''; this.className = '';
    this.classList = { toggle() {} };
  }
  set textContent(value) { this._text = String(value ?? ''); this.children = []; }
  get textContent() { return this._text + this.children.map(node => node.textContent).join(''); }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; this._text = ''; }
  addEventListener(type, listener) { this.listeners.set(type, listener); }
  removeEventListener(type) { this.listeners.delete(type); }
  setAttribute(key, value) { this.attributes[key] = String(value); }
  getAttribute(key) { return this.attributes[key] ?? null; }
  removeAttribute(key) { delete this.attributes[key]; }
  focus() { if (!this.disabled) this.doc.activeElement = this; }
  querySelectorAll(selector) {
    const matches = node => selector.startsWith('[data-') ? Object.hasOwn(node.dataset, selector.slice(6, -1).replace(/-([a-z])/g, (_, letter) => letter.toUpperCase()))
      : node.tagName === selector.toUpperCase();
    return this.children.flatMap(node => [
      ...(matches(node) ? [node] : []),
      ...node.querySelectorAll(selector),
    ]);
  }
  querySelector(selector) { return this.querySelectorAll(selector)[0] || null; }
  dispatch(type) { return this.listeners.get(type)?.({ target: this }); }
  click() { if (!this.disabled) return this.dispatch('click'); }
}

function fixture(options = {}) {
  const mock = createBiliState();
  const nodes = new Map();
  const doc = {
    hidden: false, activeElement: null, addEventListener() {}, removeEventListener() {},
    createElement: tag => new Element(tag, doc), getElementById: id => nodes.get(id),
  };
  const ids = ['panel', 'message', 'policy-error', 'management', 'management-text', 'management-link', 'sources', 'save', 'reload', 'policy-retry', 'draft', 'enabled', 'mode', 'live-view', 'view-status', 'talk', 'talk-value', 'episodic', 'members', 'task-limit-enabled', 'task-limit', 'judge-limit-enabled', 'judge-limit', 'bind', 'check', 'unbind', 'commit', 'cancel', 'memory-clear', 'memory-access', 'refresh', 'identity', 'health', 'effective', 'room', 'nodes', 'length', 'delivery', 'sync', 'assistant', 'login', 'login-state', 'qr', 'memory-panel', 'memory-refresh', 'memory-summary', 'memory-list', 'memory-query', 'memory-kind', 'memory-detail', 'memory-empty', 'memory-hint', 'memory-show-all', 'memory-prev', 'memory-next', 'memory-page', 'preview-input', 'preview-output', 'preview'];
  ids.push('delivery-scope', 'delivery-details', 'delivery-detail');
  const buttons = new Set(['save', 'reload', 'policy-retry', 'bind', 'check', 'unbind', 'commit', 'cancel', 'memory-clear', 'refresh', 'memory-refresh', 'memory-show-all', 'memory-prev', 'memory-next', 'preview']);
  for (const id of ids) {
    const node = doc.createElement(buttons.has(id) ? 'button' : 'div');
    node.id = `notify-bili-${id}`; nodes.set(node.id, node);
  }
  const get = id => nodes.get(`notify-bili-${id}`);
  get('memory-kind').value = 'notes';
  get('mode').options = ['off', 'learn', 'participate'].map(value => {
    const option = doc.createElement('option'); option.value = value; return option;
  });
  get('panel').append(...[...nodes.values()].filter(node => node !== get('panel')));
  get('panel').open = true;
  const requests = [];
  const call = async (method, path, body) => {
    requests.push({ method, path, body: structuredClone(body) });
    const [status, response] = await options.respond?.(method, path, body) || mock.route(method, path, body);
    if (status >= 400) throw Object.assign(new Error(response.message), { status, data: response.data, body: response });
    return response;
  };
  let confirmed = false;
  const confirmations = [];
  const callbacks = new Map(); let nextTimer = 1;
  const timers = {
    setTimeout(fn) { const id = nextTimer++; callbacks.set(id, fn); return id; }, clearTimeout(id) { callbacks.delete(id); },
    setInterval(fn) { const id = nextTimer++; callbacks.set(id, fn); return id; }, clearInterval(id) { callbacks.delete(id); },
  };
  const controller = createBiliController({ doc, timers, active: () => true,
    config: () => ({ cluster: { node_id: 'ny', peers: [{ node_id: 'ca', api_url: 'https://ca.example.test/' }] } }),
    confirm(value) { confirmations.push(value); return confirmed; },
    read: path => call('GET', path), write: call,
  });
  controller.init();
  return { controller, get, doc, mock, requests, confirmations, callbacks,
    confirm(value) { confirmed = value; },
    control(body) { return mock.route('POST', '/mock/bili-control', body); },
    stats() { return mock.route('GET', '/mock/bili-stats')[1].data; },
    async input(id, value, type = 'input') { get(id).value = value; await get(id).dispatch(type); },
    async toggle(id, value) { get(id).checked = value; await get(id).dispatch('change'); },
  };
}

test('delivery status refresh retains drafts and a failed read keeps the last result', async () => {
  let fail = false;
  const view = fixture({ respond(method, path) {
    if (fail && method === 'GET' && path === '/api/danmaku-bot') return [503, { message:'状态读取失败' }];
  } });
  await view.controller.refresh();
  await view.input('talk-value', '91');
  view.control({transport:{node_id:'jp',last_send:{state:'rejected',accepted:1,observed:0,http_attempts:2,current_binding:'previous_account',
    diagnostic:{cause:'content_filtered',basis:'api_msg',api_code:0}}}});
  await view.controller.refresh();
  assert.match(view.get('delivery').textContent, /此前账号.*已接受 1 条.*平台提示内容被过滤/);
  assert.match(view.get('delivery-detail').textContent, /实际请求 2 次.*依据：接口 msg.*API 0/);
  assert.match(view.get('delivery-scope').textContent, /本节点 jp/);
  assert.equal(view.get('delivery-details').hidden, false);
  assert.equal(view.get('talk-value').value, '91');
  const previous = view.get('delivery').textContent;
  fail = true;
  await view.controller.refresh();
  assert.equal(view.get('delivery').textContent, previous);
  assert.match(view.get('message').textContent, /状态读取失败/);
  assert.equal(view.requests.filter(row => row.method !== 'GET').length, 0);
  assert.equal(view.get('talk-value').value, '91');
  view.controller.destroy();
});

test('controller starts readonly, preserves invalid numeric input and submits original limit after off/on', async () => {
  const view = fixture();
  assert.equal(view.get('talk-value').disabled, true);
  await view.controller.refresh();
  await view.input('talk-value', '');
  await view.controller.refresh();
  assert.equal(view.get('talk-value').value, '');
  await view.get('save').click();
  assert.equal(view.stats().save, 0);
  assert.match(view.get('policy-error').textContent, /0–100/);
  assert.equal(view.doc.activeElement, view.get('talk-value'));
  await view.input('talk-value', '73');
  await view.toggle('task-limit-enabled', true);
  await view.input('task-limit', '241');
  await view.toggle('task-limit-enabled', false);
  assert.equal(view.get('task-limit').disabled, true);
  await view.controller.refresh();
  await view.toggle('task-limit-enabled', true);
  assert.equal(view.get('task-limit').value, '241');
  await view.get('save').click();
  const request = view.requests.find(row => row.method === 'PUT');
  assert.equal(request.body.policy.talk, 73);
  assert.equal(request.body.policy.task_limit, 241);
  assert.equal(request.body.expected_revision, 1);
  view.controller.destroy();
});

test('memory directory keeps a single editor and drafts through query, paging and explicit refresh', async () => {
  const view = fixture();
  view.control({ memories: { ...memoryData(Array.from({ length: 225 }, (_, index) => memoryMember(index))), names_limited: true } });
  await view.controller.refresh();
  await view.get('memory-refresh').click();
  assert.match(view.get('memory-summary').textContent, /称呼记录 225 份.*成员备注 0 条/);
  assert.equal(view.get('memory-clear').textContent, '清空关联群成员资料');
  assert.equal(view.get('memory-list').children.length, 0);
  assert.match(view.get('memory-hint').textContent, /并非完整观众名单/);
  assert.equal(view.get('memory-show-all').hidden, false);
  await view.get('memory-show-all').click();
  assert.equal(view.get('memory-list').children.length, 25);
  await view.get('memory-next').click();
  await view.get('memory-list').children[0].children[0].click();
  assert.match(view.get('memory-detail').textContent, /观众 25/);
  assert.equal(view.get('memory-list').querySelectorAll('input').length, 0);
  let input = view.get('memory-detail').querySelector('input');
  input.value = '称呼草稿'; await input.dispatch('input');
  const reads = view.stats().memory_read;
  await view.input('memory-query', '旧称呼 224');
  assert.equal(view.get('memory-list').children.length, 1);
  assert.equal(view.get('memory-detail').hidden, true);
  await view.input('memory-query', '');
  await view.get('memory-next').click();
  input = view.get('memory-detail').querySelector('input');
  assert.equal(input.value, '称呼草稿');
  assert.equal(view.stats().memory_read, reads, 'local query and paging do not read again');
  await view.get('memory-refresh').click();
  input = view.get('memory-detail').querySelector('input');
  assert.equal(input.value, '称呼草稿');
  await view.get('memory-detail').querySelector('[data-bili-name-save]').click();
  const saved = view.stats().name_saves.at(-1);
  assert.deepEqual(saved, { key: 'member-25', expected_revision: 2, expected_domain: memoryDomain, expected_link_generation: 1, name: '称呼草稿' });
  assert.equal(view.get('memory-detail').querySelectorAll('input').length, 1);
  view.controller.destroy();
});

test('note-only Bili records keep explicit note content and dates without a name editor or name count', async () => {
  const view=fixture();
  const noteOnly={...memoryMember(2,'无称呼的人工备注'),name_editable:false,names:{},notes:[{id:'note-only',revision:1,text:'无称呼的人工备注',enabled:false,at:1700000000,valid_from:1700000000,expires_at:1700100000}]};
  view.control({memories:memoryData([memoryMember(1),noteOnly])});
  await view.controller.refresh();await view.get('memory-refresh').click();
  assert.match(view.get('memory-summary').textContent,/称呼记录 1 份.*成员备注 1 条/);
  await view.get('memory-list').children[0].children[0].click();
  assert.match(view.get('memory-detail').textContent,/人工备注 · 已停用.*11-15 06:13.*11-16 10:00 到期/);
  assert.doesNotMatch(view.get('memory-detail').textContent,/1700000000|1700100000/);
  assert.match(view.get('memory-detail').textContent,/尚无可确认关联的称呼记录/);
  assert.equal(view.get('memory-detail').querySelectorAll('input').length,0);
  assert.equal(view.stats().name_saves.length,0);
  view.controller.destroy();
});

test('unknown Bili clear uses current fields and cannot replay after a read until explicitly accepted', async () => {
  const view=fixture();
  view.control({memories:memoryData([memoryMember(1,'保留备注')]),next_clear_unknown:true});
  await view.controller.refresh();await view.get('memory-refresh').click();view.confirm(true);
  await view.get('memory-clear').click();
  assert.deepEqual(view.stats().clear_requests[0],{expected_revision:6,expected_domain:memoryDomain,expected_link_generation:1});
  assert.equal(view.get('memory-clear').disabled,true);
  await view.get('memory-clear').dispatch('click');
  assert.equal(view.stats().memory_clear,1);
  const recovery=()=>view.get('memory-panel').querySelectorAll('button').find(button=>button.id==='notify-bili-memory-recovery');
  assert.equal(recovery().disabled,true);
  await view.get('memory-refresh').click();
  assert.equal(view.get('memory-clear').disabled,true);
  assert.equal(recovery().disabled,false);
  await recovery().click();
  assert.equal(view.get('memory-clear').disabled,false);
  assert.equal(view.stats().memory_clear,1);
  view.controller.destroy();
});

test('read failure and an unknown name write retain the draft without repeat submission', async () => {
  let readFailure = false;
  let unknown = false;
  const view = fixture({ respond(method, path) {
    if (readFailure && method === 'GET' && path.endsWith('/memory')) return [503, { success: false, message: '读取暂时失败' }];
    if (unknown && method === 'POST' && path.endsWith('/memory/member-name')) throw new Error('连接中断');
  } });
  view.control({ memories: memoryData([memoryMember(1, '有效备注')]) });
  await view.controller.refresh(); await view.get('memory-refresh').click();
  await view.get('memory-list').children[0].children[0].click();
  let input = view.get('memory-detail').querySelector('input');
  input.value = '保留的称呼'; await input.dispatch('input');
  readFailure = true; await view.get('memory-refresh').click();
  assert.match(view.get('memory-hint').textContent, /保留上次读取内容/);
  assert.equal(view.get('memory-detail').querySelector('input').value, '保留的称呼');
  assert.equal(view.get('memory-detail').querySelector('[data-bili-name-save]').disabled, true);
  readFailure = false; await view.get('memory-refresh').click();
  unknown = true; await view.get('memory-detail').querySelector('[data-bili-name-save]').click();
  assert.match(view.get('memory-detail').textContent, /保存结果待确认/);
  const writes = view.requests.filter(request => request.path.endsWith('/memory/member-name')).length;
  await view.get('memory-detail').querySelector('[data-bili-name-save]').click();
  await view.get('memory-refresh').click();
  assert.equal(view.requests.filter(request => request.path.endsWith('/memory/member-name')).length, writes);
  view.control({ memories: memoryData([{ ...memoryMember(1, '有效备注'), names: { revision: 3, preferred: { value: '保留的称呼' } } }]) });
  await view.get('memory-refresh').click();
  assert.equal(view.get('memory-detail').querySelector('[data-bili-name-save]').disabled, false);
  view.controller.destroy();
});

test('an initial failed memory read is not shown as a confirmed empty directory', async () => {
  const view = fixture({ respond(method, path) {
    if (method === 'GET' && path.endsWith('/memory')) return [503, { success: false, message: '读取暂时失败' }];
  } });
  await view.controller.refresh(); await view.get('memory-refresh').click();
  assert.equal(view.get('memory-summary').textContent, '尚未读取记忆。');
  assert.equal(view.get('memory-empty').hidden, true);
  assert.match(view.get('memory-hint').textContent, /读取暂时失败.*重试/);
  assert.doesNotMatch(view.get('memory-hint').textContent, /保留上次/);
  assert.equal(view.get('memory-clear').disabled, true);
  view.controller.destroy();
});

test('a memory domain change clears selection and cannot submit an old detached name editor', async () => {
  const view = fixture();
  view.control({ memories: memoryData([memoryMember(1, '有效备注')]) });
  await view.controller.refresh(); await view.get('memory-refresh').click();
  await view.get('memory-list').children[0].children[0].click();
  const staleSave = view.get('memory-detail').querySelector('[data-bili-name-save]');
  const input = view.get('memory-detail').querySelector('input'); input.value = '旧域草稿'; await input.dispatch('input');
  view.control({ memories: { ...memoryData([memoryMember(1, '另一域备注')]), domain: { kind: 'bili_room', room_id: 777 }, link_generation: 2 } });
  await view.get('memory-refresh').click();
  assert.equal(view.get('memory-detail').hidden, true);
  await staleSave.click();
  assert.equal(view.stats().name_saves.length, 0);
  await view.get('memory-list').children[0].children[0].click();
  assert.equal(view.get('memory-detail').querySelector('input').value, '');
  view.control({ assistant: { holder_ready: false } }); await view.controller.refresh();
  assert.equal(view.get('memory-detail').querySelector('input').readOnly, true);
  view.controller.destroy();
});

test('a saved binding generation change blocks the loaded name editor until memory is reread', async () => {
  const view = fixture();
  view.control({ memories: memoryData([memoryMember(1, '有效备注')]), memory_link: { generation: 1 } });
  await view.controller.refresh(); await view.get('memory-refresh').click();
  await view.get('memory-list').children[0].children[0].click();
  const input = view.get('memory-detail').querySelector('input'); input.value = '原绑定草稿'; await input.dispatch('input');
  const save = view.get('memory-detail').querySelector('[data-bili-name-save]');
  view.control({ memory_link: { generation: 2 } }); await view.controller.refresh();
  assert.equal(save.disabled, true);
  assert.equal(input.readOnly, true);
  assert.equal(input.value, '原绑定草稿');
  assert.match(view.get('memory-access').textContent, /来源已变化.*刷新/);
  await save.dispatch('click');
  assert.equal(view.stats().name_saves.length, 0);
  view.control({ memories: { ...memoryData([memoryMember(1, '有效备注')]), link_generation: 2 } });
  await view.get('memory-refresh').click();
  assert.equal(view.get('memory-detail').hidden, true);
  await view.get('memory-list').children[0].children[0].click();
  assert.equal(view.get('memory-detail').querySelector('input').value, '');
  view.controller.destroy();
});

test('late memory reads respect current filters and cannot paint after the controller is destroyed', async () => {
  let hold = false;
  let finish;
  let started;
  const waiting = new Promise(resolve => { started = resolve; });
  const snapshot = memoryData([memoryMember(1, '第一条备注'), memoryMember(2, '第二条备注')]);
  const view = fixture({ respond(method, path) {
    if (hold && method === 'GET' && path.endsWith('/memory')) return new Promise(resolve => { finish = resolve; started(); });
  } });
  view.control({ memories: snapshot });
  await view.controller.refresh(); await view.get('memory-refresh').click();
  await view.get('memory-list').children[0].children[0].click();
  hold = true;
  const loading = view.get('memory-refresh').click();
  await waiting;
  await view.input('memory-query', '第二条备注');
  finish([200, { success: true, data: snapshot }]); await loading;
  assert.equal(view.get('memory-detail').hidden, true);
  assert.equal(view.get('memory-list').children.length, 1);
  assert.match(view.get('memory-list').textContent, /第二条备注/);
  const before = view.get('memory-summary').textContent;
  const closing = view.get('memory-refresh').click();
  view.controller.destroy();
  finish([200, { success: true, data: memoryData([]) }]); await closing;
  assert.equal(view.get('memory-summary').textContent, before);
});

test('a name conflict retains its original draft and waits for explicit discard after reread', async () => {
  const view = fixture();
  view.control({ memories: memoryData([memoryMember(1, '有效备注')]) });
  await view.controller.refresh(); await view.get('memory-refresh').click();
  await view.get('memory-list').children[0].children[0].click();
  const input = view.get('memory-detail').querySelector('input'); input.value = '我的称呼草稿'; await input.dispatch('input');
  view.control({ memories: memoryData([{ ...memoryMember(1, '有效备注'), names: { revision: 3, preferred: { value: '服务器称呼' } } }]) });
  await view.get('memory-detail').querySelector('[data-bili-name-save]').click();
  assert.match(view.get('memory-detail').textContent, /称呼版本已变化/);
  assert.equal(view.get('memory-detail').querySelector('[data-bili-name-save]').disabled, true);
  await view.get('memory-refresh').click();
  assert.equal(view.get('memory-detail').querySelector('input').value, '我的称呼草稿');
  assert.equal(view.get('memory-detail').querySelector('[data-bili-name-save]').disabled, true);
  assert.equal(view.stats().name_saves.length, 1);
  view.confirm(true);
  const discard = view.get('memory-detail').querySelectorAll('button').find(button => button.textContent === '载入已保存称呼');
  await discard.click();
  assert.equal(view.get('memory-detail').querySelector('input').value, '服务器称呼');
  view.controller.destroy();
});

test('a committed name edit retains its pending state when immediate readback fails', async () => {
  let failRead = false;
  const view = fixture({ respond(method, path) {
    if (method === 'POST' && path.endsWith('/memory/member-name')) failRead = true;
    if (failRead && method === 'GET' && path.endsWith('/memory')) return [503, { success: false, message: '读取暂时失败' }];
  } });
  view.control({ memories: memoryData([memoryMember(1, '有效备注')]) });
  await view.controller.refresh(); await view.get('memory-refresh').click();
  await view.get('memory-list').children[0].children[0].click();
  const input = view.get('memory-detail').querySelector('input'); input.value = '已提交称呼'; await input.dispatch('input');
  await view.get('memory-detail').querySelector('[data-bili-name-save]').click();
  assert.equal(view.get('memory-detail').querySelector('input').value, '已提交称呼');
  assert.match(view.get('memory-detail').textContent, /保存结果待确认/);
  assert.equal(view.get('memory-detail').querySelector('[data-bili-name-save]').disabled, true);
  await view.get('memory-detail').querySelector('[data-bili-name-save]').dispatch('click');
  assert.equal(view.stats().name_saves.length, 1);
  failRead = false;
  await view.get('memory-refresh').click();
  assert.equal(view.get('memory-detail').querySelector('[data-bili-name-save]').disabled, false);
  assert.equal(view.get('memory-detail').querySelector('input').value, '已提交称呼');
  view.controller.destroy();
});

test('controller saves main-account Learn from Off while blocking Participate and retaining the draft', async () => {
  const view = fixture();
  view.control({ account: { learning_account_ready: false } });
  await view.controller.refresh();
  const options = view.get('mode').options;
  assert.equal(options.find(option => option.value === 'learn').disabled, false);
  assert.equal(options.find(option => option.value === 'participate').disabled, true);
  await view.input('mode', 'learn', 'change');
  assert.equal(view.get('save').disabled, false, 'saved Off account readiness cannot block selecting Learn');
  await view.get('save').click();
  const saved = view.requests.find(row => row.method === 'PUT');
  assert.equal(saved.body.policy.mode, 'learn');
  assert.equal(saved.body.policy.enabled, false);
  assert.equal(saved.body.expected_revision, 1);
  view.control({ account: { learning_account_ready: true }, assistant: { learning_ready: true } });
  await view.controller.refresh();
  assert.match(view.get('effective').textContent, /只学习账号已就绪/);
  assert.match(view.get('assistant').textContent, /正在接收和整理.*保持静默/);
  await view.input('talk-value', '87');
  await view.input('mode', 'participate', 'change');
  assert.equal(view.get('save').disabled, true);
  assert.match(view.get('policy-error').textContent, /AI 发言需专用账号/);
  await view.get('save').dispatch('click');
  assert.equal(view.stats().save, 1, 'even a dispatched disabled action cannot submit main Participate');
  await view.controller.refresh();
  assert.equal(view.get('mode').value, 'participate');
  assert.equal(view.get('talk-value').value, '87');
  await view.input('mode', 'learn', 'change');
  assert.equal(view.get('save').disabled, false);
  view.control({ account: { takeover_ready: false } });
  await view.controller.refresh();
  assert.equal(view.get('save').disabled, true, 'Learn still requires compatible takeover candidates');
  await view.input('mode', 'off', 'change');
  assert.equal(view.get('save').disabled, false, 'Off remains available for repair');
  view.controller.destroy();
});

test('controller preserves drafts on writer movement while read preview and memory remain available', async () => {
  const view = fixture();
  await view.controller.refresh();
  await view.input('talk-value', '91');
  view.control({ account: { writer_local: false }, mechanical_node: 'ca', assistant: { holder_ready: false } });
  await view.controller.refresh();
  assert.equal(view.get('talk-value').value, '91');
  assert.equal(view.get('talk-value').disabled, true);
  assert.equal(view.get('save').disabled, true);
  assert.equal(view.get('management-link').href, 'https://ca.example.test/');
  assert.match(view.get('policy-error').textContent, /草稿已保留/);
  assert.equal(view.get('sources').querySelectorAll('select')[0].disabled, true);
  await view.get('preview').click();
  await view.get('memory-refresh').click();
  assert.equal(view.stats().preview, 1);
  assert.equal(view.stats().memory_read, 1);
  assert.equal(view.get('memory-clear').disabled, true);
  view.control({ account: { writer_local: true, sync_ready: true, room_id: 0 }, mechanical_node: 'ny' });
  await view.controller.refresh();
  assert.equal(view.get('save').disabled, false, 'missing room does not block policy repair');
  assert.equal(view.get('talk-value').value, '91');
  view.controller.destroy();
});

test('controller conflict requires explicit baseline review and discard cancellation retains the draft', async () => {
  const view = fixture();
  await view.controller.refresh();
  await view.input('talk-value', '91');
  view.mock.route('GET', '/mock/bili-conflict');
  await view.get('save').click();
  assert.equal(view.get('save').disabled, true);
  assert.equal(view.get('policy-retry').hidden, false);
  const reads = view.stats().get;
  await view.get('reload').click();
  assert.equal(view.stats().get, reads, 'cancelled discard does not fetch/replace baseline');
  assert.equal(view.get('talk-value').value, '91');
  await view.get('policy-retry').click();
  assert.equal(view.get('save').disabled, true, 'cancelled baseline review cannot permit retry');
  view.confirm(true);
  await view.get('policy-retry').click();
  assert.equal(view.get('talk-value').value, '91');
  assert.equal(view.get('save').disabled, false);
  assert.equal(view.stats().save, 1, 'baseline read never automatically submits');
  await view.get('save').click();
  assert.deepEqual(view.requests.filter(row => row.method === 'PUT').map(row => row.body.expected_revision), [1, 2]);
  assert.equal(view.mock.route('GET', '/api/danmaku-bot')[1].data.policy.talk, 91);
  view.controller.destroy();
});

test('controller refreshes sources explicitly, updates pristine grants and keeps focused select identity on status polls', async () => {
  const view = fixture();
  view.control({ source_failure: true });
  await view.controller.refresh();
  assert.match(view.get('sources').textContent, /读取失败.*刷新状态/);
  view.control({ source_failure: false });
  await view.get('refresh').click();
  const first = view.get('sources').querySelectorAll('select')[0];
  first.focus();
  await view.controller.refresh();
  assert.equal(view.get('sources').querySelectorAll('select')[0], first);
  assert.equal(view.doc.activeElement, first);
  view.control({ policy: { knowledge_docs: { vspo: { reply: 'priority_excerpt', caption: false } } } });
  await view.controller.refresh();
  assert.equal(first.value, 'priority_excerpt');
  const count = view.stats().sources;
  view.control({ documents: [{ id: 'new', title: '示例来源 002', scope: { all_assistant_groups: true } }] });
  await view.get('refresh').click();
  assert.equal(view.stats().sources, count + 1);
  assert.match(view.get('sources').textContent, /示例来源 002/);
  const selected = view.get('sources').querySelectorAll('select')[0];
  selected.value = 'on_demand';
  await selected.dispatch('change');
  await view.get('save').click();
  const payload = view.requests.findLast(row => row.method === 'PUT').body.policy;
  assert.deepEqual(payload.knowledge_docs.new, { reply: 'on_demand', caption: false });
  view.controller.destroy();
});

test('QR role loss disables commit and retires the attempt while cancellation stays available', async () => {
  const view = fixture();
  await view.controller.refresh();
  await view.get('bind').click();
  const poll = [...view.callbacks.values()].at(-1);
  await poll();
  assert.equal(view.get('commit').disabled, false);
  view.control({ account: { writer_local: false }, mechanical_node: 'ca' });
  await view.controller.refresh();
  assert.equal(view.get('commit').disabled, true);
  assert.equal(view.get('cancel').disabled, false);
  view.control({ account: { writer_local: true } });
  await view.controller.refresh();
  assert.equal(view.get('commit').disabled, true, 'an observed retired attempt cannot regain admission');
  await view.get('cancel').click();
  assert.equal(view.get('login').hidden, true);
  assert.equal(view.stats().cancel, 1);
  assert.equal(view.stats().commit, 0);
  view.controller.destroy();
});

test('dedicated account unbind requires named confirmation and uses one original account revision', async () => {
  const view=fixture();
  view.control({account:{configured:true,revision:7,identity:{name:'专用测试账号',uid:222},effective_sender:'bot',ai_account_ready:true}});
  await view.controller.refresh();
  await view.get('unbind').click();
  assert.match(view.confirmations[0],/专用测试账号.*主账号继续.*只学习.*回复将暂停/);
  assert.equal(view.requests.filter(row=>row.method==='DELETE').length,0);
  view.confirm(true);
  await view.get('unbind').click();
  const writes=view.requests.filter(row=>row.method==='DELETE');
  assert.equal(writes.length,1);
  assert.deepEqual(writes[0].body,{expected_revision:7});
  assert.equal(view.get('unbind').disabled,true);
  view.controller.destroy();
});

test('an expanded Bili panel in a hidden workspace does not read or poll', async () => {
  const view=fixture();
  await view.controller.refresh();
  const before=view.requests.length;
  view.get('panel').closest=()=>view.get('panel');
  await view.controller.refresh();
  for(const callback of view.callbacks.values())await callback();
  assert.equal(view.requests.length,before);
  view.get('panel').closest=()=>null;
  await view.controller.refresh();
  assert.ok(view.requests.length>before);
  view.controller.destroy();
});

test('Bili preview discards changed input and shows current attribution and omission reasons',async()=>{
  let release;let previews=0;const data={room_id:777,preview:{selected:[{source_key:'doc',revision:2,attribution:'参考文档',text:'完整参考正文'}],omitted:[{source_key:'other',reason:'budget'}],query_limited:false},sources:[{id:'other',title:'其他文档'}]};
  const view=fixture({respond:(method,path)=>method==='POST'&&path.endsWith('/preview')?++previews===1?new Promise(resolve=>{release=resolve;}):previews===2?[200,{success:true,data}]:[503,{success:false,message:'预览读取失败'}]:null});
  await view.controller.refresh();await view.input('preview-input','之前的问题');const pending=view.get('preview').click();await new Promise(resolve=>setImmediate(resolve));await view.input('preview-input','更新的问题');release([200,{success:true,data}]);await pending;assert.equal(view.get('preview-output').textContent,'');
  await view.get('preview').click();assert.match(view.get('preview-output').textContent,/参考文档.*修订 2/);assert.match(view.get('preview-output').textContent,/完整参考正文/);assert.match(view.get('preview-output').textContent,/其他文档：超出本轮参考容量/);
  await view.get('preview').click();assert.match(view.get('preview-output').textContent,/上次成功预览/);view.controller.destroy();
});

test('live view uses current controller draft, conflict rebase and ownership gates', async () => {
  const view=fixture();
  assert.equal(view.get('live-view').disabled,true);
  await view.controller.refresh();
  await view.toggle('live-view',true);
  view.control({assistant:{view:{ready:false,reason:'vision_unconfigured'}},account:{writer_local:false}});
  await view.controller.refresh();
  assert.equal(view.get('live-view').checked,true);
  assert.equal(view.get('live-view').disabled,true);
  assert.equal(view.get('save').disabled,true);
  view.control({account:{writer_local:true}});
  await view.controller.refresh();
  view.mock.route('GET','/mock/bili-conflict');
  await view.get('save').click();
  assert.equal(view.get('live-view').checked,true);
  assert.equal(view.get('save').disabled,true);
  view.confirm(true);
  await view.get('policy-retry').click();
  await view.get('save').click();
  const saves=view.requests.filter(row=>row.method==='PUT');
  assert.deepEqual(saves.map(row=>row.body.expected_revision),[1,2]);
  assert.equal(saves[1].body.policy.live_view,true);
  assert.match(view.get('view-status').textContent,/看图.*Image View/);
  view.control({assistant:{view:{ready:true,last_sample_age_secs:7,frames:2}}});
  await view.controller.refresh();
  assert.match(view.get('view-status').textContent,/7 秒前/);
  view.control({account:{takeover_ready:false}});
  await view.controller.refresh();
  await view.toggle('live-view',false);
  assert.equal(view.get('save').disabled,false,'disabling remains available for repair');
  await view.get('save').click();
  assert.equal(view.mock.route('GET','/api/danmaku-bot')[1].data.policy.live_view,false);
  view.controller.destroy();
});

test('view readiness never infers current frames from ordinary assistant readiness', () => {
  const enabled={...policy(),live_view:true};
  assert.match(liveViewLine({ready:true,last_sample_age_secs:3},policy()),/已关闭/);
  assert.match(liveViewLine({ready:true,last_sample_age_secs:3},enabled),/3 秒前/);
  assert.match(liveViewLine({ready:false,reason:'remote_holder'},enabled),/当前聊天节点/);
  assert.match(liveViewLine({ready:false,reason:'warming'},enabled),/等待新的完整画面/);
  assert.doesNotMatch(liveViewLine({ready:false,reason:'ready'},enabled),/可用 ·/);
});
