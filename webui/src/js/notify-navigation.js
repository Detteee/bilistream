export const NOTIFY_PAGES = Object.freeze({
  overview: { workspace: 'overview', title: '通知与助手', description: '查看已有运行状态，再进入对应设置或最近学习。', scope: '运行概况 · 只读', saveScope: 'overview' },
  'notifications/account': { workspace: 'notifications', title: 'QQ 连接与发送', description: '配置机器人凭据、管理员绑定与发送位置。', scope: 'QQ 通知设置 · 优先节点独立保存', saveScope: 'notify' },
  'notifications/rules': { workspace: 'notifications', title: '通知规则与关注', description: '选择需要发送的事件，以及私聊和群通知关注的频道。', scope: '通知设置 · AI 开播附句归共用 AI 保存', saveScope: 'notify ai' },
  'notifications/groups': { workspace: 'notifications', title: 'QQ 群名单', description: '群通知和群助手分别启用；群名单的勾选与改名立即提交。', scope: '群名单 · 独立即时保存', saveScope: 'independent' },
  'notifications/appearance': { workspace: 'notifications', title: '查询图与字体', description: '管理当前节点的字体与查询图样式。', scope: '当前节点资源 · 应用选择后生效', saveScope: 'independent' },
  'notifications/advanced': { workspace: 'notifications', title: '指令与高级设置', description: '管理员只读指令，以及通常不需要修改的服务地址。', scope: 'QQ 通知设置', saveScope: 'notify' },
  'assistants/qq': { workspace: 'assistants', title: 'QQ 群与私聊', description: '逐群参与模式与 QQ 共用参与策略分开设置。', scope: '群模式按群设置 · 插话与调用上限为 QQ 共用值', saveScope: 'ai' },
  'assistants/bili': { workspace: 'assistants', title: 'B站直播间', description: '管理本直播间的模式、账号、资料授权和记忆关联。', scope: '本直播间策略 · 独立保存', saveScope: 'independent' },
  'assistants/common': { workspace: 'assistants', title: '学习与上下文', description: '调整共同学习目标、调用限额和会话参考窗口。', scope: '共用 AI 设置 · 群聊、直播间及私聊参数分别说明', saveScope: 'ai' },
  'assistants/memory': { workspace: 'assistants', title: '内容与记忆', description: '查找当前内容，核对来源、适用范围与实际用途。', scope: '当前内容逐项保存 · 称呼与设置独立提交', saveScope: 'ai' },
  'assistants/learning': { workspace: 'assistants', title: '学习与审查', description: '当前待核对内容、变更记录与执行批次分别查看。', scope: '历史记录可清理 · 当前内容和来源保留', saveScope: 'independent' },
  'resources/models': { workspace: 'resources', title: '模型与判定', description: '配置回话、Image View 与 Jev；保留各自的测试和保存入口。', scope: 'QQ 与 B站共用能力 · 提供商和 Jev 独立保存', saveScope: 'ai' },
  'resources/persona': { workspace: 'resources', title: '人格与表达', description: '管理基础人格、名字线索、置顶内容与学习约束。', scope: 'QQ 与 B站共用 · 人格与角色关联独立保存', saveScope: 'ai' },
  'resources/knowledge': { workspace: 'resources', title: '文档与知识包', description: '维护人工资料，审阅学习草稿，再明确保存或生成知识包。', scope: '正文与资料草稿独立保存 · 使用规则归共用 AI', saveScope: 'ai' },
  'resources/stickers': { workspace: 'resources', title: '图库与素材', description: '按包和分类管理图片、待审内容、使用规则与房间表情。', scope: '本机图库 · 群内收录与 B站原生表情保留各自范围', saveScope: 'ai' },
  'resources/search': { workspace: 'resources', title: '联网搜索', description: '管理搜索源、选择顺序、调用次数与显式测试。', scope: '共用搜索配置 · 独立保存', saveScope: 'independent' },
});

const workspaceDefaults = { overview: 'overview', notifications: 'notifications/account', assistants: 'assistants/qq', resources: 'resources/models' };
const workspaceNames = { overview: '概览', notifications: '通知', assistants: '助手', resources: '共用资源' };
const states = new WeakMap();
const documentValue = () => typeof document === 'undefined' ? null : document;
const pagesFor = element => String(element?.dataset?.notifyPages || '').split(/\s+/).filter(Boolean);

function stateFor(doc) {
  if (!doc?.getElementById?.('notify-workspace-nav')) return null;
  if (!states.has(doc)) states.set(doc, { page: 'overview', returnTo: null, locations: new Map(), workspacePages: { ...workspaceDefaults } });
  return states.get(doc);
}

export function notifyPageForTarget(id, doc = documentValue()) {
  const target = typeof id === 'string' ? doc?.getElementById?.(id) : id;
  const scopePage = { 'notify-llm-save-config': 'resources/models', 'notify-llm-config-reread': 'resources/models', 'notify-save-btn': 'notifications/account', 'notify-dirty': 'notifications/account', 'notify-llm': 'assistants/qq' }[target?.id];
  if (scopePage) return scopePage;
  const pages = pagesFor(target?.closest?.('[data-notify-pages]'));
  return pages.find(page => NOTIFY_PAGES[page]) || null;
}

function focusTarget(target, { scroll = true } = {}) {
  if (!target) return;
  for (let ancestor = target; ancestor; ancestor = ancestor.parentElement) {
    if (ancestor.tagName === 'DETAILS') ancestor.open = true;
  }
  const focusable = target.matches?.('input, select, textarea, button, a[href], summary, [tabindex]')
    ? target : target.querySelector?.('summary, h2, h3, h4') || target;
  if (!focusable.hasAttribute?.('tabindex') && !focusable.matches?.('input, select, textarea, button, a[href], summary')) focusable.setAttribute?.('tabindex', '-1');
  focusable.focus?.({ preventScroll: true });
  if (scroll) {
    const reduced = typeof window !== 'undefined' && window.matchMedia?.('(prefers-reduced-motion: reduce)').matches;
    target.scrollIntoView?.({ block: 'start', behavior: reduced ? 'auto' : 'smooth' });
  }
}

function revealPageLink(button) {
  const menu = button.closest?.('[data-notify-menu]');
  if (!menu || menu.hidden || menu.clientWidth <= 0 || menu.scrollWidth <= menu.clientWidth || !menu.getBoundingClientRect) return;
  const viewport = menu.getBoundingClientRect();
  const bounds = button.getBoundingClientRect();
  const left = viewport.left + menu.clientLeft;
  const right = left + menu.clientWidth;
  const delta = bounds.left < left ? bounds.left - left : bounds.right > right ? bounds.right - right : 0;
  if (delta) menu.scrollLeft = Math.max(0, Math.min(menu.scrollWidth - menu.clientWidth, menu.scrollLeft + delta));
}

export function activateNotifyPage(page, { focus = false, target = null, returnTo = false, restore = false, doc = documentValue() } = {}) {
  const state = stateFor(doc);
  const definition = NOTIFY_PAGES[page];
  if (!state || !definition) return false;
  const root = doc.getElementById('notify-settings');
  if (page !== state.page) {
    const location = { page: state.page, focus: doc.activeElement, scroll: doc.defaultView?.scrollY || 0 };
    state.locations.set(state.page, location);
    if (returnTo || page === 'assistants/learning') state.returnTo = location;
  }
  state.page = page;
  state.workspacePages[definition.workspace] = page;
  root.dataset.notifyPage = page;
  root.dataset.notifyWorkspace = definition.workspace;
  root.dataset.notifyCurrentScope = definition.saveScope;
  const saveScopes = definition.saveScope.split(' ');
  for (const element of root.querySelectorAll('[data-save-scope]')) element.dataset.notifyScopeCurrent = String(saveScopes.includes(element.dataset.saveScope));
  for (const element of root.querySelectorAll('[data-notify-pages]')) element.dataset.notifyHidden = String(!pagesFor(element).includes(page));
  for (const element of root.querySelectorAll('[data-notify-menu]')) element.hidden = element.dataset.notifyMenu !== definition.workspace;
  for (const button of root.querySelectorAll('[data-notify-workspace]')) {
    const selected = button.dataset.notifyWorkspace === definition.workspace;
    button.setAttribute('aria-pressed', String(selected));
    button.tabIndex = selected ? 0 : -1;
  }
  for (const button of root.querySelectorAll('[data-notify-page-link]')) {
    if (button.dataset.notifyPageLink === page) {
      button.setAttribute('aria-current', 'page');
      revealPageLink(button);
    }
    else button.removeAttribute('aria-current');
  }
  for (const [id, text] of Object.entries({ 'notify-page-title': definition.title, 'notify-page-description': definition.description, 'notify-page-scope': definition.scope, 'notify-page-location': workspaceNames[definition.workspace] })) {
    const element = doc.getElementById(id);
    if (element) element.textContent = text;
  }
  const back = doc.getElementById('notify-page-back');
  if (back) back.hidden = page !== 'assistants/learning' || !state.returnTo;
  if (page === 'assistants/bili') {
    const panel = doc.getElementById('notify-bili-panel');
    if (panel) panel.open = true;
  }
  const eventType = doc.defaultView?.CustomEvent || globalThis.CustomEvent;
  if (eventType) doc.dispatchEvent?.(new eventType('bilistream:notify-page-change', { detail: { page, workspace: definition.workspace } }));
  if (target) focusTarget(typeof target === 'string' ? doc.getElementById(target) : target);
  else if (restore && state.locations.has(page)) {
    const location = state.locations.get(page);
    if (location.focus?.isConnected !== false) location.focus?.focus?.({ preventScroll: true });
    doc.defaultView?.scrollTo?.({ top: location.scroll, behavior: 'instant' });
  } else if (focus) focusTarget(doc.getElementById('notify-page-title'));
  return true;
}

export function revealNotifyTarget(id, { focus = true, doc = documentValue() } = {}) {
  const target = typeof id === 'string' ? doc?.getElementById?.(id) : id;
  const page = notifyPageForTarget(target, doc);
  if (!page) return false;
  if (!activateNotifyPage(page, { doc })) return false;
  const stickerPanel = target.closest?.('.notify-sticker-panel');
  const stickerPages = { 'notify-sticker-library': 'library', 'notify-sticker-review': 'review', 'notify-sticker-rules': 'rules', 'notify-sticker-market': 'market', 'notify-bili-emote-panel': 'bilibili' };
  const stickerPage = stickerPages[stickerPanel?.id];
  if (stickerPage) [...doc.querySelectorAll('[data-sticker-tab]')].find(button => button.dataset.stickerTab === stickerPage)?.click();
  if (focus) focusTarget(target);
  return true;
}

export function initNotifyNavigation(doc = documentValue()) {
  const state = stateFor(doc);
  const root = doc?.getElementById?.('notify-settings');
  if (!state || !root || root.dataset.navigationBound === 'true') return;
  root.dataset.navigationBound = 'true';
  for (const button of root.querySelectorAll('[data-notify-page-link]')) {
    if (['assistants/memory','assistants/learning','resources/knowledge'].includes(button.dataset.notifyPageLink)) button.textContent = NOTIFY_PAGES[button.dataset.notifyPageLink].title;
  }
  const oldTabs = doc.getElementById('notify-llm-tabs');
  if (oldTabs) oldTabs.hidden = true;
  for (const panel of root.querySelectorAll('.notify-llm-tabpanel')) {
    panel.hidden = false;
    panel.removeAttribute('role');
    panel.removeAttribute('aria-labelledby');
    panel.removeAttribute('tabindex');
  }
  root.addEventListener('click', event => {
    const workspace = event.target?.closest?.('[data-notify-workspace]');
    if (workspace?.tagName === 'BUTTON') {
      activateNotifyPage(state.workspacePages[workspace.dataset.notifyWorkspace], { focus: true, doc });
      return;
    }
    const link = event.target?.closest?.('[data-notify-page-link]');
    if (link) {
      activateNotifyPage(link.dataset.notifyPageLink, { focus: true, doc });
      return;
    }
    if (event.target?.closest?.('#notify-page-back') && state.returnTo) {
      const destination = state.returnTo;
      state.returnTo = null;
      activateNotifyPage(destination.page, { restore: true, doc });
      return;
    }
    const external = event.target?.closest?.('[data-notify-external]');
    if (external?.dataset.notifyExternal === 'logs') {
      doc.getElementById('tab-logs')?.click();
      focusTarget(doc.getElementById('notify-log-title'));
    }
    if (external?.dataset.notifyExternal === 'usage') {
      const eventType = doc.defaultView?.CustomEvent || globalThis.CustomEvent;
      if (eventType) doc.dispatchEvent?.(new eventType('bilistream:show-ai-usage'));
    }
  });
  doc.getElementById('notify-workspace-nav').addEventListener('keydown', event => {
    const buttons = [...root.querySelectorAll('[data-notify-workspace]')];
    const index = buttons.indexOf(event.target);
    if (index < 0) return;
    const direction = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[event.key];
    const next = event.key === 'Home' ? 0 : event.key === 'End' ? buttons.length - 1 : direction ? (index + direction + buttons.length) % buttons.length : -1;
    if (next < 0) return;
    event.preventDefault();
    activateNotifyPage(state.workspacePages[buttons[next].dataset.notifyWorkspace], { doc });
    buttons[next].focus();
  });
  doc.addEventListener('bilistream:reveal-notify-target', event => {
    if (typeof event.detail?.id === 'string') revealNotifyTarget(event.detail.id, { doc });
  });
  const ResizeObserverType = doc.defaultView?.ResizeObserver || globalThis.ResizeObserver;
  if (typeof ResizeObserverType === 'function') {
    const menus = [...root.querySelectorAll('[data-notify-menu]')];
    state.menuResizeObserver = new ResizeObserverType(() => {
      const menu = menus.find(element => element.dataset.notifyMenu === NOTIFY_PAGES[state.page].workspace);
      const active = [...(menu?.querySelectorAll('[data-notify-page-link]') || [])].find(button => button.dataset.notifyPageLink === state.page);
      if (active) revealPageLink(active);
    });
    for (const menu of menus) state.menuResizeObserver.observe(menu);
  }
  activateNotifyPage(state.page, { doc });
}
