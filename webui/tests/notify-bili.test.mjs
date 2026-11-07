import test from 'node:test';
import assert from 'node:assert/strict';
import { createBiliDraft, accountLine, lengthLine, sourceRows, assistantLine, deliveryLine, biliManagementView, liveViewLine, policyAccountError } from '../src/js/notify-bili-state.js';
import { createBiliState } from '../mock/bili-fixtures.mjs';

const policy = () => ({ enabled:false, live_view:false, talk:50, task_limit:null, judge_limit:60, episodic:true, members:true, knowledge_docs:{} });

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
  assert.match(lengthLine({units:20,confirmed:false}),/长度未确认/);
  assert.equal(lengthLine({units:40,confirmed:true}),'每条最多 40 单位');
  const docs=[{id:'a',title:'VSPO'},{id:'b',title:'QQ private'}];
  assert.deepEqual(sourceRows(docs,{a:{reply:'search',caption:false}}).map(r=>r.reply),['search','off']);
});


test('restricted QQ sources stay disabled and readiness does not infer visibility', () => {
  const rows=sourceRows([{id:'public',scope:{all_assistant_groups:true}},{id:'private',scope:{local_ids:[1]}}],{private:{reply:'always'}});
  assert.equal(rows[0].eligible,true);
  assert.equal(rows[1].eligible,false);
  assert.match(deliveryLine({state:'api_accepted'}),/回显待确认/);
  assert.match(deliveryLine({state:'room_observed'}),/已观察/);
  assert.match(assistantLine({ready:true},{enabled:false}),/已关闭/);
  assert.match(assistantLine({wait_until:123},{enabled:true}),/恢复/);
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
  removeAttribute(key) { delete this.attributes[key]; }
  focus() { if (!this.disabled) this.doc.activeElement = this; }
  querySelectorAll(selector) {
    return this.children.flatMap(node => [
      ...(selector === 'select' ? node.tagName === 'SELECT' ? [node] : [] : node.tagName === 'BUTTON' ? [node] : []),
      ...node.querySelectorAll(selector),
    ]);
  }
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
  const ids = ['panel', 'message', 'policy-error', 'management', 'management-text', 'management-link', 'sources', 'save', 'reload', 'policy-retry', 'draft', 'enabled', 'mode', 'live-view', 'view-status', 'talk', 'talk-value', 'episodic', 'members', 'task-limit-enabled', 'task-limit', 'judge-limit-enabled', 'judge-limit', 'bind', 'check', 'unbind', 'commit', 'cancel', 'memory-clear', 'memory-access', 'refresh', 'identity', 'health', 'effective', 'room', 'nodes', 'length', 'delivery', 'sync', 'assistant', 'login', 'login-state', 'qr', 'memory-panel', 'memory-refresh', 'memory-summary', 'memory-list', 'preview-input', 'preview-output', 'preview'];
  const buttons = new Set(['save', 'reload', 'policy-retry', 'bind', 'check', 'unbind', 'commit', 'cancel', 'memory-clear', 'refresh', 'memory-refresh', 'preview']);
  for (const id of ids) {
    const node = doc.createElement(buttons.has(id) ? 'button' : 'div');
    node.id = `notify-bili-${id}`; nodes.set(node.id, node);
  }
  const get = id => nodes.get(`notify-bili-${id}`);
  get('mode').options = ['off', 'learn', 'participate'].map(value => {
    const option = doc.createElement('option'); option.value = value; return option;
  });
  get('panel').append(...[...nodes.values()].filter(node => node !== get('panel')));
  get('panel').open = true;
  const requests = [];
  const call = async (method, path, body) => {
    requests.push({ method, path, body: structuredClone(body) });
    const [status, response] = await options.respond?.(method, path, body) || mock.route(method, path, body);
    if (status >= 400) throw Object.assign(new Error(response.message), { status, data: response.data });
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
  view.control({ policy: { knowledge_docs: { vspo: { reply: 'always', caption: false } } } });
  await view.controller.refresh();
  assert.equal(first.value, 'always');
  const count = view.stats().sources;
  view.control({ documents: [{ id: 'new', title: '示例来源 002', scope: { all_assistant_groups: true } }] });
  await view.get('refresh').click();
  assert.equal(view.stats().sources, count + 1);
  assert.match(view.get('sources').textContent, /示例来源 002/);
  const selected = view.get('sources').querySelectorAll('select')[0];
  selected.value = 'search';
  await selected.dispatch('change');
  await view.get('save').click();
  const payload = view.requests.findLast(row => row.method === 'PUT').body.policy;
  assert.deepEqual(payload.knowledge_docs.new, { reply: 'search', caption: false });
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

test('Bili preview labels captured input and returned room without inventing source hits', async () => {
  let release;
  let previews=0;
  const view=fixture({respond:(method,path)=>method==='POST'&&path.endsWith('/preview')
    ? ++previews===1 ? new Promise(resolve=>{release=resolve;}) : [503,{success:false,message:'预览读取失败'}] : null});
  await view.controller.refresh();
  await view.input('preview-input','之前的问题');
  const pending=view.get('preview').click();
  await new Promise(resolve=>setImmediate(resolve));
  await view.input('preview-input','更新的问题');
  release([200,{success:true,data:{room_id:777,hits:['参考正文'],sources:[{title:'目录资料',eligible:false}],memory:[]}}]);
  await pending;
  assert.equal(view.requests.find(row=>row.path.endsWith('/preview')).body.text,'之前的问题');
  const output=view.get('preview-output').textContent;
  assert.match(output,/预览请求：之前的问题/);
  assert.match(output,/返回房间：777/);
  assert.match(output,/输入已修改/);
  assert.match(output,/资料目录.*不代表本次命中/);
  assert.match(output,/目录资料 · 不适用于本房间/);
  await view.get('preview').click();
  assert.match(view.get('preview-output').textContent,/上次成功预览/);
  assert.match(view.get('preview-output').textContent,/参考正文/);
  view.controller.destroy();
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
