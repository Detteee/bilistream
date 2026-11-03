// QQ 运行位置：下拉选项、提示文案与「更改运行位置」的接线。
// 纯函数 + 假 DOM，不连网。
import test from 'node:test';
import assert from 'node:assert/strict';

// dom.js -> dialog.js 在模块顶层就会登记 document 监听，必须先给一个桩。
if (!globalThis.document) globalThis.document = { addEventListener() {} };

const {
  committedNotifyNode,
  initNotifyNode,
  notifyNodeChoices,
  notifyNodeDirty,
  notifyNodeHint,
  notifyNodeSignature,
  renderNotifyNode,
} = await import('../src/js/notify-node.js');

class FakeElement {
  constructor(tagName) {
    this.tagName = String(tagName).toUpperCase();
    this.children = [];
    this.dataset = {};
    this.listeners = {};
    this.hidden = false;
    this.disabled = false;
    this.textContent = '';
    this.value = '';
    this.classList = { toggle() {}, add() {}, remove() {}, contains: () => false };
  }
  appendChild(child) {
    this.children.push(child);
    return child;
  }
  remove() {}
  append(child) {
    this.children.push(child);
    if (this.value === '' && child.value === '') this.value = '';
    return child;
  }
  replaceChildren() {
    this.children = [];
    this.value = '';
  }
  addEventListener(type, listener) {
    (this.listeners[type] ||= []).push(listener);
  }
  fire(type, event = {}) {
    for (const listener of this.listeners[type] || []) listener({ target: this, ...event });
  }
  closest() {
    return null;
  }
}

function statusWith(overrides = {}) {
  return {
    node_id: 'jp',
    cluster_enabled: true,
    notify_node: '',
    nodes: [
      { node_id: 'jp', is_local: true },
      { node_id: 'ca', is_local: false },
    ],
    ...overrides,
  };
}

function mount() {
  const ids = ['notify-node-select', 'notify-node-btn', 'notify-node-help', 'notify-node-error'];
  const elements = {};
  for (const id of ids) elements[id] = new FakeElement(id === 'notify-node-select' ? 'select' : 'div');
  const body = new FakeElement('body');
  globalThis.document = {
    addEventListener() {},
    body,
    createElement: tagName => new FakeElement(tagName),
    getElementById: id => elements[id] || null,
  };
  return elements;
}

test('下拉的第一项永远是跟随转播节点', () => {
  const choices = notifyNodeChoices(statusWith());
  assert.deepEqual(choices[0], { value: '', label: '跟随转播节点' });
});

test('成员按状态顺序列出，本节点带标记且不重复', () => {
  const choices = notifyNodeChoices(
    statusWith({
      nodes: [
        { node_id: 'jp', is_local: true },
        { node_id: 'ca', is_local: false },
        { node_id: 'ca', is_local: false },
        { node_id: '  ' },
      ],
    }),
  );
  assert.deepEqual(choices, [
    { value: '', label: '跟随转播节点' },
    { value: 'jp', label: 'jp（本节点）' },
    { value: 'ca', label: 'ca' },
  ]);
});

test('没启用集群时只有跟随一项，并说明原因', () => {
  const status = statusWith({ cluster_enabled: false, nodes: [] });
  assert.deepEqual(notifyNodeChoices(status), [{ value: '', label: '跟随转播节点' }]);
  assert.equal(notifyNodeHint(status), '未启用集群：QQ 固定在本节点运行。');
});

test('优先节点文案说明自动接管与有序切回，不将选择当作当前发送节点', () => {
  assert.equal(
    notifyNodeHint(statusWith({ notify_node: '' })),
    '优先跟随转播节点；不可用时由已同步的可用节点接管。',
  );
  assert.equal(notifyNodeHint(statusWith({ notify_node: 'jp' })), '优先在 本节点（jp） 运行；离线后由已同步的可用节点接管，稳定恢复后有序切回。');
  assert.equal(
    notifyNodeHint(statusWith({ notify_node: 'ca' })),
    '优先在 ca 运行；离线后由已同步的可用节点接管，稳定恢复后有序切回。',
  );
});

test('只有真的换了节点、且集群在跑，按钮才算可点', () => {
  assert.equal(notifyNodeDirty(statusWith(), ''), false);
  assert.equal(notifyNodeDirty(statusWith(), 'ca'), true);
  assert.equal(notifyNodeDirty(statusWith({ notify_node: 'ca' }), 'ca'), false);
  assert.equal(notifyNodeDirty(statusWith({ cluster_enabled: false }), 'ca'), false);
});

test('签名只在选项或已保存的值变化时变', () => {
  const a = notifyNodeSignature(statusWith());
  assert.equal(a, notifyNodeSignature(statusWith()));
  assert.notEqual(a, notifyNodeSignature(statusWith({ notify_node: 'ca' })));
  assert.notEqual(a, notifyNodeSignature(statusWith({ nodes: [{ node_id: 'jp', is_local: true }] })));
  assert.equal(committedNotifyNode({ notify_node: '  ca  ' }), 'ca');
  assert.equal(committedNotifyNode({}), '');
});

test('渲染把已保存的值选中，按钮保持不可点', () => {
  const elements = mount();
  const value = renderNotifyNode(statusWith({ notify_node: 'ca' }));
  const select = elements['notify-node-select'];
  assert.equal(value, 'ca');
  assert.equal(select.value, 'ca');
  assert.equal(select.disabled, false);
  assert.deepEqual(
    select.children.map(option => [option.value, option.textContent]),
    [
      ['', '跟随转播节点'],
      ['jp', 'jp（本节点）'],
      ['ca', 'ca'],
    ],
  );
  assert.equal(elements['notify-node-btn'].disabled, true);
  assert.equal(
    elements['notify-node-help'].textContent,
    '优先在 ca 运行；离线后由已同步的可用节点接管，稳定恢复后有序切回。',
  );
});

test('改了选择按钮才亮，提交后回读并重新加载面板', async () => {
  const elements = mount();
  const posted = [];
  globalThis.fetch = async (path, init) => {
    posted.push([path, JSON.parse(init.body)]);
    return new Response(JSON.stringify({ success: true, message: 'QQ 由 ca 运行' }), {
      status: 200,
      headers: { 'Content-Type': 'application/json' },
    });
  };
  let reloads = 0;
  renderNotifyNode(statusWith());
  initNotifyNode({ reload: async () => { reloads += 1; } });
  const select = elements['notify-node-select'];
  const button = elements['notify-node-btn'];
  select.value = 'ca';
  select.fire('change');
  assert.equal(button.disabled, false);
  button.fire('click');
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.deepEqual(posted, [['/api/cluster/notify-node', { node_id: 'ca' }]]);
  assert.equal(reloads, 1);
});

test('服务端拒绝时把原因写到行内错误上，不刷新面板', async () => {
  const elements = mount();
  globalThis.fetch = async () =>
    new Response(JSON.stringify({ success: false, message: '所选节点不在集群成员列表中' }), {
      status: 200,
      headers: { 'Content-Type': 'application/json' },
    });
  let reloads = 0;
  renderNotifyNode(statusWith());
  initNotifyNode({ reload: async () => { reloads += 1; } });
  const select = elements['notify-node-select'];
  select.value = 'nope';
  select.fire('change');
  elements['notify-node-btn'].fire('click');
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.equal(elements['notify-node-error'].textContent, '所选节点不在集群成员列表中');
  assert.equal(elements['notify-node-error'].hidden, false);
  assert.equal(reloads, 0);
});
