import { renderChunkError } from './analytics-loader.js';

// The router calls mount on every entry; the panel and its drafts live once.
// SSE only marks a pending activation dirty and never starts an import itself.
export function createNotifyLoader({ importer, getView, isActive, reload, renderError = renderChunkError }) {
  let modulePromise = null;
  let panel = null;
  let pending = null;
  let loaded = false;
  let dirty = false;
  let failed = false;
  let errorShown = false;

  function showError(view) {
    if (!isActive() || errorShown) return;
    errorShown = true;
    view.inert = false;
    renderError(view, { reload, prefix: 'notify', title: '通知模块加载失败' });
  }

  function mount() {
    const view = getView();
    if (!view || !isActive()) return Promise.resolve();
    if (failed) { showError(view); return Promise.resolve(); }
    if (pending) return pending;
    view.setAttribute('aria-busy', 'true');
    if (!panel) view.inert = true;
    pending = Promise.resolve().then(async () => {
      modulePromise ||= Promise.resolve().then(importer);
      let module;
      try { module = await modulePromise; }
      catch {
        failed = true;
        showError(view);
        return;
      }
      if (!isActive()) return;
      if (!panel) {
        module.initNotifyPanel();
        panel = module;
      }
      view.inert = false;
      // A first successful read includes all events before activation.
      dirty = false;
      if (!loaded) loaded = await panel.loadNotifySettings();
      else await panel.refreshNotifyStatus();
      if (dirty && isActive()) {
        dirty = false;
        await panel.refreshNotifyStatus();
      }
    }).finally(() => {
      pending = null;
      view.setAttribute('aria-busy', 'false');
    });
    return pending;
  }

  return {
    mount,
    async openModelEditor(target) {
      await mount();
      if (!isActive() || !loaded) return false;
      return panel?.openNotifyLlmModelEditor?.(target) === true;
    },
    async openMemorySettings() {
      await mount();
      if (!isActive() || !loaded) return false;
      if (panel?.revealNotifyTarget) return panel.revealNotifyTarget('notify-llm-memory-filter-group', { focus: true }) !== false;
      panel?.activateLlmTab?.('memory', { focus: true });
      return true;
    },
    async openJudgeSettings() {
      await mount();
      if (!isActive() || !loaded) return false;
      if (panel?.revealNotifyTarget) return panel.revealNotifyTarget('notify-llm-decide-title', { focus: true }) !== false;
      panel?.activateLlmTab?.('gate', { focus: true });
      const heading = getView()?.querySelector?.('#notify-llm-decide-title');
      if (heading) {
        heading.tabIndex = -1;
        heading.focus({ preventScroll: true });
        heading.scrollIntoView({ block: 'start' });
      }
      return true;
    },
    noteStatus() {
      if (!isActive()) return;
      if (pending) dirty = true;
      else panel?.refreshNotifyStatus();
    },
  };
}
