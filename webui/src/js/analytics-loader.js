// analytics-loader.js — loads the lazy 统计 chunk (W14 P1) and owns its
// failure state. Lives in main.js on purpose: when the chunk can't load, none
// of its code is available, so the error panel must be built here.
//
// The import is relative ('./analytics.js'): the page is served under
// /_assets/<snapshot version>/, so the chunk always comes from the same
// version as main.js. A failed import() is cached by the browser for that URL,
// so recovery is a full page reload (which also picks up a new version).

export const CHUNK_ERROR_TITLE = '统计模块加载失败';
export const CHUNK_ERROR_BODY = '页面可能已更新，请重新加载后再试。';
export const CHUNK_ERROR_BUTTON = '重新加载页面';

export function usageNavigationTarget(detail, now = Math.floor(Date.now() / 1000)) {
  if (!detail || typeof detail !== 'object' || Array.isArray(detail)) return null;
  const { batchId, from, to, scope = 'cluster' } = detail;
  if (typeof batchId !== 'string' || !/^[A-Za-z0-9_-]{1,128}$/.test(batchId) || scope !== 'cluster') return null;
  if (!Number.isSafeInteger(from) || !Number.isSafeInteger(to) || from < 0 || from >= to || to > now + 60 || to - from > 730 * 86400) return null;
  return { batch_id: batchId, from, to, scope: 'cluster' };
}

// Replaces the view's content with the error panel and focuses the button.
export function renderChunkError(view, { doc = view.ownerDocument, reload, prefix = 'analytics', title: heading = CHUNK_ERROR_TITLE } = {}) {
  const el = (tag, className, text) => {
    const node = doc.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  };
  const panel = el('section', `panel ${prefix}-chunk-error`);
  panel.setAttribute('role', 'alert');
  panel.setAttribute('aria-labelledby', `${prefix}-chunk-error-title`);
  const head = el('div', 'panel__head');
  const title = el('h2', 'panel__title', heading);
  title.id = `${prefix}-chunk-error-title`;
  head.append(title);
  const body = el('div', 'panel__body');
  const text = el('p', 'hint', CHUNK_ERROR_BODY);
  text.dataset.tone = 'danger';
  const button = el('button', `btn-primary ${prefix}-reload-btn`, CHUNK_ERROR_BUTTON);
  button.type = 'button';
  button.id = `${prefix}-reload-btn`;
  button.addEventListener('click', () => reload());
  body.append(text, button);
  panel.append(head, body);
  for (const child of [...view.children]) child.hidden = true;
  view.append(panel);
  view.setAttribute('aria-busy', 'false');
  button.focus();
  return panel;
}

// importer: () => import('./analytics.js'); getView: () => the #view-analytics
// element; deps: injected app functions (keeps the chunk free of app modules).
export function createAnalyticsLoader({ importer, getView, deps, reload, isActive = () => true }) {
  let pending = null;
  let mounted = null;
  let failed = false;
  let mounting = null;
  let queuedUsage = null;
  let queuedWorkspace = null;

  function load() {
    if (!pending) {
      pending = Promise.resolve().then(importer);
      // Swallow here so a prefetch failure never surfaces as unhandled; mount()
      // reports it.
      pending.catch(() => {});
    }
    return pending;
  }

  function mount() {
    const view = getView();
    if (!view || failed) return Promise.resolve(null);
    if (mounting) return mounting;
    mounting = load().then(module => {
      // The user may have left 统计 while the chunk was loading.
      if (!isActive()) return null;
      mounted = module;
      const target = queuedUsage;
      const workspace = queuedWorkspace;
      queuedUsage = null;
      queuedWorkspace = null;
      module.mountAnalytics(view, deps, target, workspace);
      return module;
    }).catch(() => {
      failed = true;
      renderChunkError(view, { reload });
      return null;
    }).finally(() => { mounting = null; });
    return mounting;
  }

  return {
    load,
    prefetch: () => { load(); },
    queueUsageTarget(detail) {
      const target = usageNavigationTarget(detail);
      if (!target || failed) return false;
      queuedUsage = target;
      queuedWorkspace = 'usage';
      return true;
    },
    queueWorkspace(workspace) {
      if (workspace !== 'usage' || failed) return false;
      queuedUsage = null;
      queuedWorkspace = workspace;
      return true;
    },
    mount,
    unmount() { queuedUsage = null; queuedWorkspace = null; mounted?.unmountAnalytics(); },
    refreshIfVisible: () => mounted?.refreshIfVisible(),
    // A history push marks the view stale instead of refetching it: the
    // 自动刷新 setting owns the cadence (see noteHistory in analytics.js).
    noteHistory: () => mounted?.noteHistory?.(),
    get failed() { return failed; },
  };
}
