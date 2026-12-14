// 群助手（QQ 群 LLM）面板的装配面。刻意从 notify.js 拆出来：它有三条保存路径
// （配置走 PUT /api/notify，提供商与密钥走 PUT /api/notify/llm/providers，
// 人格卡走 PUT /api/notify/llm/personas），而且 API 密钥是 write-only ——
// 前端永不回填、永不显示、永不记录。
//
// 三层分工：`notify-llm-view.js` 纯函数（视图与校验）、`notify-llm-cards.js`
// 只画 DOM、`notify-llm-forms.js` 读写接口。这里只负责把面板实例接上页面。
import { createLlmPanel } from './notify-llm-forms.js';
import { IDS } from './notify-llm-view.js';
import { mergeSharedSettings } from './notify-shared.js';

export * from './notify-llm-view.js';
export * from './notify-llm-cards.js';
export * from './notify-llm-forms.js';

// 面板只有一份实例；`pending` 只接住「面板还没初始化就到了数据」这一种情况。
let panel = null;
let pending = null;
let pendingStatus = null;
let pendingModelEditor = null;

export function initNotifyLlm(onReload) {
  if (panel) return;
  if (!document.getElementById(IDS.panel)) return;
  panel = createLlmPanel({ onReload });
  panel.wire();
  if (pendingStatus !== null) panel.status(pendingStatus);
  if (pending !== null) {
    const data = pending;
    pending = null;
    panel.update(data);
  } else {
    panel.update({});
  }
  applyPendingModelEditor();
}

export function notifyLlmStatus(data) {
  pendingStatus = data;
  panel?.status(data);
}

export function refreshLearningOverview() {
  return panel?.refreshLearningOverview();
}

// 由 notify.js 在每次 GET /api/notify 成功后调用（它已经拿到整份 view）。
export function notifyLlmUpdate(local, shared) {
  const data = mergeSharedSettings(local, shared?.response);
  if (!data) {
    const error = shared?.error || new Error('共用设置读取未完成，请重新读取。');
    if (panel) panel.unavailable(error, local);
    else pending = { ...local, shared_edit: null, shared_error: error.message };
    return;
  }
  if (!panel) {
    if (!document.getElementById(IDS.panel)) return;
    pending = data;
    return;
  }
  panel.update(data);
  applyPendingModelEditor();
}

function applyPendingModelEditor() {
  if (!pendingModelEditor || !panel?.state.view?.ready) return;
  const target = pendingModelEditor;
  pendingModelEditor = null;
  panel.openModelEditor(target);
}

export function openNotifyLlmModelEditor(target) {
  if (!panel || !panel.state.view?.ready) {
    pendingModelEditor = target;
    return false;
  }
  return panel.openModelEditor(target);
}
