import { revealNotifyTarget } from './notify-navigation.js';

const labels = { unloaded: '尚未读取', clean: '已保存', dirty: '未保存', saving: '正在保存', conflict: '版本冲突', pending: '结果待核对', error: '操作未完成' };
const scopes = new WeakMap();

export function notifyPendingScopes(values) {
  return values.filter(value => ['dirty', 'saving', 'conflict', 'pending', 'error'].includes(value.state));
}

export function publishNotifyScope(value, doc = document) {
  if (!value?.id || !Object.hasOwn(labels, value.state)) return;
  let records = scopes.get(doc);
  if (!records) { records = new Map(); scopes.set(doc, records); }
  const next = { id: value.id, label: value.label, target: value.target, state: value.state, detail: value.detail || '', areas: [...(value.areas || [])] };
  if (JSON.stringify(records.get(value.id)) === JSON.stringify(next)) return;
  records.set(value.id, next);
  const scope = doc.getElementById?.(`notify-save-scope-${value.id}`);
  if (scope) {
    scope.dataset.state = next.state;
    const status = scope.querySelector?.('.notify-save-state');
    if (status) status.textContent = labels[next.state];
  }
  const pending = notifyPendingScopes([...records.values()]);
  const summary = doc.getElementById?.('notify-pending-summary');
  const list = doc.getElementById?.('notify-pending-list');
  if (summary && list) {
    summary.hidden = !pending.length;
    const heading = summary.querySelector?.('summary');
    if (heading) heading.textContent = `待处理（${pending.length}）`;
    const focused = doc.activeElement?.dataset?.notifyScope;
    list.replaceChildren(...pending.map(item => {
      const row = doc.createElement('li');
      const button = doc.createElement('button');
      button.type = 'button';
      button.className = 'btn-ghost notify-pending-link';
      button.dataset.notifyScope = item.id;
      button.textContent = `${item.label} · ${labels[item.state]}${item.areas.length ? ` · ${item.areas.join('、')}` : ''}`;
      button.addEventListener('click', () => revealNotifyTarget(item.target, { focus: true, doc }));
      row.append(button);
      if (item.detail) {
        const detail = doc.createElement('p');
        detail.className = 'settings-help-text';
        detail.textContent = item.detail;
        row.append(detail);
      }
      return row;
    }));
    if (focused) [...(list.querySelectorAll?.('[data-notify-scope]') || [])].find(button => button.dataset.notifyScope === focused)?.focus({ preventScroll: true });
  }
  if (typeof CustomEvent === 'function') doc.dispatchEvent?.(new CustomEvent('bilistream:notify-scope-change', { detail: next }));
}
