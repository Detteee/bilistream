// 群助手页签：接话 / 人格与记忆 / 判定与搜索。
//
// 群助手字段多、保存路径多，一屏铺开会把保存按钮推到很远。这里只做
// 「显示哪一组卡片」这一件事，不碰表单值，也不产生新的保存路径。
const TAB_NAMES = ['chat', 'persona', 'judge'];

function tabButtons() {
  return [...document.querySelectorAll('#notify-llm-tabs [role="tab"]')];
}

export function activateLlmTab(name, { focus = false } = {}) {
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
  if (focus) target.focus();
}

export function initLlmTabs() {
  if (typeof document === 'undefined' || typeof document.getElementById !== 'function') return;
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
  activateLlmTab(initial.dataset.llmTab || TAB_NAMES[0]);
}
