// 群助手页签：概览 / 何时说话 / 人格 / 记忆 / 知识与梗 / 模型与通道。
//
// 群助手字段多、保存路径多，一屏铺开会把保存按钮推到很远。这里只做
// 「显示哪一组卡片」这一件事，不碰表单值，也不产生新的保存路径。
import { LLM_TABS } from './notify-llm-view.js';
import { activateNotifyPage, initNotifyNavigation, revealNotifyTarget } from './notify-navigation.js';

const TAB_NAMES = LLM_TABS.map(tab => tab.name);

function tabButtons() {
  return [...document.querySelectorAll('#notify-llm-tabs [role="tab"]')];
}

export function activateLlmTab(name, { focus = false } = {}) {
  const pages = { overview: 'overview', gate: 'assistants/qq', persona: 'resources/persona', memory: 'assistants/common', knowledge: 'resources/knowledge', channels: 'resources/models' };
  if (activateNotifyPage(pages[name] || 'overview', { focus })) return;
  if (typeof document === 'undefined' || typeof document.getElementById !== 'function'
    || typeof document.querySelectorAll !== 'function') return;
  const list = document.getElementById('notify-llm-tabs');
  if (!list) return;
  const buttons = tabButtons();
  const target = buttons.find(button => button.dataset.llmTab === name) || buttons[0];
  if (!target) return;
  for (const button of buttons) {
    const active = button === target;
    button.setAttribute('aria-selected', active ? 'true' : 'false');
    button.tabIndex = active ? 0 : -1;
    const panel = document.getElementById(button.getAttribute('aria-controls'));
    if (panel) panel.hidden = !active;
  }
  if (focus) target.focus({ preventScroll: true });
}

function revealSection(target) {
  if (!target) return;
  if (revealNotifyTarget(target)) return;
  if (target.tagName === 'DETAILS') target.open = true;
  const heading = target.querySelector?.('[role="tab"][aria-selected="true"], summary, h2, h3') || target;
  if (!heading.hasAttribute?.('tabindex')) heading.setAttribute('tabindex', '-1');
  heading.focus?.({ preventScroll: true });
  const reduced = typeof window !== 'undefined' && window.matchMedia?.('(prefers-reduced-motion: reduce)').matches;
  target.scrollIntoView?.({ block: 'start', behavior: reduced ? 'auto' : 'smooth' });
}

export function initLlmTabs() {
  if (typeof document === 'undefined' || typeof document.getElementById !== 'function') return;
  initNotifyNavigation();
  const list = document.getElementById('notify-llm-tabs');
  if (!list || list.dataset.bound === 'true') return;
  list.dataset.bound = 'true';
  const buttons = tabButtons();
  if (!buttons.length) return;

  list.addEventListener('click', event => {
    const button = event.target?.closest?.('#notify-llm-tabs [role="tab"]');
    if (!button) return;
    activateLlmTab(button.dataset.llmTab);
  });

  document.getElementById('view-notify')?.addEventListener('click', event => {
    const section = event.target?.closest?.('[data-notify-section]');
    if (section) {
      revealSection(document.getElementById(section.dataset.notifySection));
      return;
    }
    const goto = event.target?.closest?.('[data-llm-goto]');
    if (!goto) return;
    if (!goto.dataset.llmTarget || !revealNotifyTarget(goto.dataset.llmTarget)) activateLlmTab(goto.dataset.llmGoto, { focus: true });
    if (goto.dataset.stickerGoto) {
      const stickerTab = [...document.querySelectorAll('[data-sticker-tab]')]
        .find(button => button.dataset.stickerTab === goto.dataset.stickerGoto);
      stickerTab?.click();
    }
    if (document.getElementById('notify-workspace-nav')) return;
    if (!goto.closest?.('#notify-llm')) {
      revealSection(document.getElementById(goto.dataset.llmTarget || 'notify-llm-tabs'));
    }
  });

  list.addEventListener('keydown', event => {
    const index = TAB_NAMES.indexOf(event.target?.dataset?.llmTab);
    if (index < 0) return;
    let next = index;
    if (event.key === 'ArrowRight' || event.key === 'ArrowDown') next = (index + 1) % TAB_NAMES.length;
    else if (event.key === 'ArrowLeft' || event.key === 'ArrowUp') next = (index - 1 + TAB_NAMES.length) % TAB_NAMES.length;
    else if (event.key === 'Home') next = 0;
    else if (event.key === 'End') next = TAB_NAMES.length - 1;
    else return;
    event.preventDefault();
    activateLlmTab(TAB_NAMES[next], { focus: true });
  });

  const initial = buttons.find(button => button.getAttribute('aria-selected') === 'true') || buttons[0];
  if (!document.getElementById('notify-workspace-nav')) activateLlmTab(initial.dataset.llmTab || TAB_NAMES[0]);
}
