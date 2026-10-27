// notify-node.js — QQ 运行位置：跟随转播节点，还是由操作者指定的某个成员节点。
//
// The choice lives in cluster settings (`cluster.notify_node`) so every node
// reads the same answer; this module only turns the notify status into a
// select and posts the change. Pure helpers first, DOM at the bottom.

import { postJsonApi } from './api.js';
import { showNotification, setButtonLoading } from './dom.js';

const FOLLOW = '跟随转播节点';

/** Select options: follow-the-stream first, then one entry per member. */
export function notifyNodeChoices(status) {
  const choices = [{ value: '', label: FOLLOW }];
  const seen = new Set(['']);
  const nodes = Array.isArray(status?.nodes) ? status.nodes : [];
  for (const node of nodes) {
    const id = typeof node?.node_id === 'string' ? node.node_id.trim() : '';
    if (!id || seen.has(id)) continue;
    seen.add(id);
    choices.push({ value: id, label: node.is_local ? `${id}（本节点）` : id });
  }
  return choices;
}

/** One line under the select. */
export function notifyNodeHint(status) {
  if (!status?.cluster_enabled) return '未启用集群：QQ 固定在本节点运行。';
  const pin = typeof status?.notify_node === 'string' ? status.notify_node.trim() : '';
  if (!pin) return '跟随转播节点：哪台在转播，QQ 就在哪台。';
  if (pin === status?.node_id) return `已指定本节点（${pin}）运行。`;
  return `已指定 ${pin} 运行；本节点待命，网关与发送都交给它。`;
}

/** Changes whenever the select's options or its committed value change. */
export function notifyNodeSignature(status) {
  const ids = (Array.isArray(status?.nodes) ? status.nodes : [])
    .map(node => (typeof node?.node_id === 'string' ? node.node_id.trim() : ''))
    .filter(Boolean)
    .join(',');
  return `${status?.cluster_enabled === true}|${committedNotifyNode(status)}|${ids}`;
}

/** The committed pin, as the select should start out. */
export function committedNotifyNode(status) {
  return typeof status?.notify_node === 'string' ? status.notify_node.trim() : '';
}

/** Whether the button should be clickable for `value`. */
export function notifyNodeDirty(status, value) {
  return status?.cluster_enabled === true && (value || '') !== committedNotifyNode(status);
}

function renderChoices(select, choices, current) {
  const seen = new Set();
  for (const choice of choices) {
    if (seen.has(choice.value)) continue;
    seen.add(choice.value);
    const option = document.createElement('option');
    option.value = choice.value;
    option.textContent = choice.label;
    select.append(option);
  }
  select.value = seen.has(current) ? current : '';
}

/** Fill the select from a notify status payload. Returns the chosen value. */
export function renderNotifyNode(status) {
  const select = document.getElementById('notify-node-select');
  const button = document.getElementById('notify-node-btn');
  const help = document.getElementById('notify-node-help');
  if (!select || !button) return '';
  const current = committedNotifyNode(status);
  select.replaceChildren();
  renderChoices(select, notifyNodeChoices(status), current);
  select.disabled = status?.cluster_enabled !== true;
  if (help) help.textContent = notifyNodeHint(status);
  button.disabled = !notifyNodeDirty(status, select.value);
  button.dataset.committed = current;
  button.dataset.cluster = String(status?.cluster_enabled === true);
  return select.value;
}

export function initNotifyNode({ reload } = {}) {
  const select = document.getElementById('notify-node-select');
  const button = document.getElementById('notify-node-btn');
  if (!select || !button) return;
  const dirty = () =>
    notifyNodeDirty(
      { cluster_enabled: button.dataset.cluster === 'true', notify_node: button.dataset.committed || '' },
      select.value,
    );
  const error = document.getElementById('notify-node-error');
  const showError = message => {
    if (!error) return;
    error.hidden = !message;
    error.textContent = message || '';
  };
  select.addEventListener('change', () => {
    button.disabled = !dirty();
    showError('');
  });
  button.addEventListener('click', async () => {
    if (!dirty()) return;
    button.disabled = true;
    showError('');
    setButtonLoading(button, null, true);
    try {
      const saved = await postJsonApi('/api/cluster/notify-node', { node_id: select.value || '' });
      if (saved?.success === false) {
        showError(saved.message || '更改运行位置失败');
        showNotification(saved.message || '更改运行位置失败', 'error');
        return;
      }
      showNotification(saved?.message || '运行位置已更新', 'success');
      await reload?.();
    } catch (failure) {
      const message = failure?.message || '更改运行位置失败';
      showError(message);
      showNotification(message, 'error');
    } finally {
      setButtonLoading(button, null, false);
      button.disabled = !dirty();
    }
  });
}
