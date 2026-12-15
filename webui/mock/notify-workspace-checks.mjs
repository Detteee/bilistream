import assert from 'node:assert/strict';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { openNotifyPage } from './notify-navigation-tools.mjs';

const destinations = [
  'overview',
  'notifications/account', 'notifications/rules', 'notifications/groups', 'notifications/appearance', 'notifications/advanced',
  'assistants/qq', 'assistants/bili', 'assistants/common', 'assistants/memory', 'assistants/learning',
  'resources/knowledge', 'resources/persona', 'resources/stickers', 'resources/plugins', 'resources/models', 'resources/search',
];
const resourcePages = [
  { page: 'resources/knowledge', anchor: 'notify-llm-knowledge-title', actions: ['#notify-llm-knowledge-new-glossary', '#notify-llm-knowledge-new', '#notify-llm-knowledge-editor-save'] },
  { page: 'resources/persona', anchor: 'notify-llm-persona-title', actions: ['#notify-llm-persona-new', '#notify-llm-persona-save', '#notify-llm-persona-save-default'] },
  { page: 'resources/stickers', anchor: 'notify-llm-sticker-title', actions: ['#notify-sticker-pack-new', '#notify-sticker-pack-list button', '#notify-sticker-category-list button'] },
  { page: 'resources/plugins', anchor: 'notify-plugin-browse', actions: ['#notify-plugin-tab-installed', '#notify-plugin-tab-market', '#notify-plugin-list [data-plugin-detail]'] },
];

export async function checkNotifyWorkspace(tools) {
  const { base, context, command, evaluate, waitFor, capture, captureDir } = tools;
  const open = page => openNotifyPage(tools, page);
  const element = id => `document.getElementById(${JSON.stringify(id)})`;
  const click = id => evaluate(`${element(id)}.click()`);
  const input = (id, value, event = 'input') => evaluate(`(() => {
    const field = ${element(id)};
    field.value = ${JSON.stringify(value)};
    field.dispatchEvent(new Event(${JSON.stringify(event)}, { bubbles: true }));
  })()`);
  const control = body => fetch(`${base}/mock/shared-control`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
  const mutations = async () => {
    const shared = (await (await fetch(`${base}/mock/shared-stats`)).json()).data;
    const local = await (await fetch(`${base}/mock/writes`)).json();
    return { shared: shared.calls.filter(call => call.kind === 'write').length, local: local.length };
  };
  const viewport = width => command('browsingContext.setViewport', { context, viewport: { width, height: 1100 }, devicePixelRatio: 1 });

  await fetch(`${base}/mock/notify-mode?mode=bot-takeover`);
  await control({ reset: true, writer: 'ny', plugins: { reset: true, asset_base: base }, characters: { count: 9, publication: 'current' } });
  await command('browsingContext.reload', { context, wait: 'complete' });
  await waitFor("document.documentElement.classList.contains('app-ready')");
  await open('resources/persona');
  await waitFor("document.querySelectorAll('.notify-llm-persona-edit').length === 2");
  const baseline = await mutations();
  await open('overview');
  await waitFor("document.getElementById('notify-overview-review').checkVisibility()");
  assert.match(await evaluate("document.getElementById('notify-overview-learning-badge').textContent"), /2 项待确认/);
  await click('notify-overview-review');
  await waitFor("document.getElementById('notify-learned-state').value === 'review' && document.querySelector('#notify-learned-list button')?.checkVisibility()");
  assert.equal(await evaluate("document.getElementById('notify-settings').dataset.notifyPage"), 'resources/knowledge');
  await open('assistants/learning');
  await waitFor("document.getElementById('notify-learning-expressions').checkVisibility() && !document.getElementById('notify-learning-expressions').disabled");
  await click('notify-learning-expressions');
  await waitFor("document.getElementById('notify-expression-state').value === 'pending' && document.querySelector('#notify-expression-list button')?.checkVisibility()");
  assert.equal(await evaluate("document.querySelectorAll('#notify-workspace-nav button[data-notify-workspace]').length"), 4);
  const actualDestinations = JSON.parse(await evaluate("JSON.stringify([...new Set([...document.querySelectorAll('.notify-workspace-sidebar [data-notify-page-link]')].map(node => node.dataset.notifyPageLink))].sort())"));
  assert.deepEqual(actualDestinations, [...destinations].sort(), 'the unified navigation exposes every existing destination once');

  for (const width of [320, 1440]) {
    await viewport(width);
    for (const page of destinations) {
      await open(page);
      const state = JSON.parse(await evaluate(`JSON.stringify((() => {
        const root = document.getElementById('notify-settings');
        const menus = [...root.querySelectorAll('[data-notify-menu]')].filter(menu => !menu.hidden);
        const link = menus[0]?.querySelector('[aria-current="page"]');
        return { page: root.dataset.notifyPage, workspace: root.dataset.notifyWorkspace,
          menus: menus.length, current: link?.dataset.notifyPageLink,
          pressed: root.querySelectorAll('#notify-workspace-nav [aria-pressed="true"]').length,
          title: document.getElementById('notify-page-title').textContent.trim() };
      })())`));
      assert.equal(state.page, page, `${width}px page selection`);
      assert.equal(state.workspace, page.includes('/') ? page.split('/')[0] : 'overview');
      assert.equal(state.menus, 1, `${page} has one workspace submenu`);
      assert.equal(state.current, page, `${page} has a current-page affordance`);
      assert.equal(state.pressed, 1);
      assert.ok(state.title.length > 0);
    }
  }

  await open('resources/persona');
  await evaluate("document.querySelector('.notify-llm-persona-edit').click()");
  await waitFor("document.querySelector('.notify-llm-persona-row[data-selected=true]') !== null");
  const personaName = await evaluate("document.querySelector('.notify-llm-persona-row[data-selected=true] .notify-llm-persona-edit').textContent");
  await input('notify-llm-persona-content', '保留这份未保存的人格草稿；导航和筛选不能改写。');
  await evaluate("window.workspacePersonaField = document.getElementById('notify-llm-persona-content')");
  await input('notify-llm-persona-search', '不存在的工作区筛选词Q89');
  assert.equal(await evaluate("document.querySelectorAll('.notify-llm-persona-row').length"), 0);
  assert.equal(await evaluate("document.getElementById('notify-llm-persona-empty').checkVisibility()"), true);
  assert.equal(await evaluate("document.getElementById('notify-llm-persona-editor').hidden"), false, 'filtering out a row does not close its draft');
  await input('notify-llm-persona-search', personaName);
  assert.equal(await evaluate("document.querySelector('.notify-llm-persona-row[data-selected=true]') !== null"), true);
  await input('notify-llm-persona-search', '');

  await open('resources/knowledge');
  await evaluate("document.querySelector('[data-knowledge-view=documents]').click()");
  await waitFor("[...document.querySelectorAll('#notify-llm-knowledge-list button')].some(button => button.textContent === '打开' && !button.disabled)");
  await evaluate("[...document.querySelectorAll('#notify-llm-knowledge-list button')].find(button => button.textContent === '打开').click()");
  await waitFor("document.querySelector('.notify-llm-source-row[data-selected=true]') !== null && !document.getElementById('notify-llm-knowledge-editor').hidden");
  const documentTitle = await evaluate("document.getElementById('notify-llm-knowledge-editor-title').value");
  await input('notify-llm-knowledge-editor-body', '这里是未保存的文档草稿。范围和限定继续保留。');
  await evaluate("window.workspaceKnowledgeField = document.getElementById('notify-llm-knowledge-editor-body')");
  await input('notify-llm-knowledge-query', '不存在的文档筛选词Q89');
  assert.equal(await evaluate("document.querySelectorAll('#notify-llm-knowledge-list .notify-llm-source-row').length"), 0);
  assert.equal(await evaluate("document.getElementById('notify-llm-knowledge-empty').checkVisibility()"), true);
  assert.equal(await evaluate("document.getElementById('notify-llm-knowledge-editor').hidden"), false);
  await input('notify-llm-knowledge-query', documentTitle);
  assert.equal(await evaluate("document.querySelector('.notify-llm-source-row[data-selected=true]') !== null"), true);
  await input('notify-llm-knowledge-query', '');

  await open('resources/stickers');
  await evaluate("document.querySelector('[data-sticker-tab=library]').click()");
  await waitFor("document.querySelector('#notify-sticker-pack-list [data-pack-id=reactions]') !== null");
  const rulesBefore = JSON.stringify((await (await fetch(`${base}/api/notify/llm/stickers`)).json()).data.rules);
  await evaluate("document.querySelector('#notify-sticker-pack-list [data-pack-id=reactions]').click()");
  assert.equal(await evaluate("document.querySelector('#notify-sticker-pack-list [aria-pressed=true]').dataset.packId"), 'reactions');
  assert.match(await evaluate("document.getElementById('notify-sticker-pack-title').textContent"), /日常反应/);
  await evaluate("document.querySelector('#notify-sticker-category-list [data-category=happy]').click()");
  assert.equal(await evaluate("document.querySelector('#notify-sticker-category-list [aria-pressed=true]').dataset.category"), 'happy');
  assert.equal(await evaluate("document.querySelectorAll('.notify-sticker-tile').length"), 1);
  await evaluate("document.querySelector('#notify-sticker-category-list [data-category=\"*\"]').click()");
  assert.equal(await evaluate("document.querySelectorAll('.notify-sticker-tile').length"), 2);
  assert.equal(JSON.stringify((await (await fetch(`${base}/api/notify/llm/stickers`)).json()).data.rules), rulesBefore, 'browsing packs does not change chat selection rules');

  await open('resources/plugins');
  await waitFor("document.querySelectorAll('#notify-plugin-list [data-plugin-id]').length === 2");
  await input('notify-plugin-kind', 'image', 'change');
  assert.equal(await evaluate("document.querySelectorAll('#notify-plugin-list [data-plugin-id]').length"), 1);
  assert.equal(await evaluate("document.querySelector('#notify-plugin-list [data-plugin-id]').dataset.kind"), 'image');
  await input('notify-plugin-query', '不存在的插件筛选词Q89');
  assert.equal(await evaluate("document.querySelectorAll('#notify-plugin-list [data-plugin-id]').length"), 0);
  assert.equal(await evaluate("document.getElementById('notify-plugin-empty').checkVisibility()"), true);
  await input('notify-plugin-query', '');
  await input('notify-plugin-kind', '', 'change');
  await evaluate("document.querySelector('#notify-plugin-list [data-plugin-detail=\"image-generation\"]').click()");
  await waitFor("document.getElementById('notify-plugin-image-config').checkVisibility()");
  await click('notify-plugin-detail-back');
  await waitFor("document.getElementById('notify-plugin-browse').checkVisibility()");
  assert.equal(await evaluate('document.activeElement.dataset.pluginDetail'), 'image-generation', 'return from plugin detail restores its directory action');

  await open('resources/persona');
  assert.equal(await evaluate("document.getElementById('notify-llm-persona-content') === window.workspacePersonaField"), true);
  assert.equal(await evaluate("document.getElementById('notify-llm-persona-content').value"), '保留这份未保存的人格草稿；导航和筛选不能改写。');
  assert.equal(await evaluate("document.querySelector('.notify-llm-persona-row[data-selected=true]') !== null"), true);
  await open('resources/knowledge');
  assert.equal(await evaluate("document.getElementById('notify-llm-knowledge-editor-body') === window.workspaceKnowledgeField"), true);
  assert.equal(await evaluate("document.getElementById('notify-llm-knowledge-editor-body').value"), '这里是未保存的文档草稿。范围和限定继续保留。');
  assert.equal(await evaluate("document.querySelector('.notify-llm-source-row[data-selected=true]') !== null"), true);

  const geometry = [];
  for (const theme of ['dark', 'light']) {
    await evaluate(`document.documentElement.classList.toggle('light-theme', ${theme === 'light'})`);
    for (const width of [320, 375, 768, 1440]) {
      await viewport(width);
      for (const page of ['overview', 'notifications/account', 'notifications/rules', 'assistants/learning']) {
        await open(page);
        await evaluate("window.scrollTo({top:0, behavior:'instant'})");
        const fits = await evaluate(`(() => {
          const menu = document.querySelector('#notify-settings [data-notify-menu]:not([hidden])');
          const active = menu?.querySelector('[aria-current="page"]');
          const activeBounds = active?.getBoundingClientRect();
          const menuBounds = menu?.getBoundingClientRect();
          const mobileMenuScrolls = innerWidth <= 900 && getComputedStyle(menu).overflowX === 'auto';
          const activeFitsMenu = activeBounds && menuBounds
            && activeBounds.left >= menuBounds.left + menu.clientLeft - 1
            && activeBounds.right <= menuBounds.left + menu.clientLeft + menu.clientWidth + 1;
          const buttons = [...document.querySelectorAll('#notify-workspace-nav button, #notify-overview button, [data-notify-menu] button, .notify-queue-actions button')];
          const menuFits = menu.scrollWidth <= menu.clientWidth + 1;
          return document.documentElement.scrollWidth <= innerWidth + 1
            && (innerWidth <= 900 ? mobileMenuScrolls && activeFitsMenu : menuFits)
            && buttons.filter(button => button.checkVisibility()).every(button => button.getBoundingClientRect().height >= 43.5);
        })()`);
        assert.ok(fits, `${page} menu and actions fit at ${width}/${theme}`);
        await capture(join(captureDir, `workspace-${page.split('/').at(-1)}-${width}-${theme}.png`));
      }
      for (const resource of resourcePages) {
        await open(resource.page);
        await evaluate("window.scrollTo({top: 0, behavior: 'instant'})");
        await evaluate('new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))');
        const measurement = JSON.parse(await evaluate(`JSON.stringify((() => {
          const buttons = ${JSON.stringify(resource.actions)}.flatMap(selector => [...document.querySelectorAll(selector)]).filter(button => button.checkVisibility());
          return { width: innerWidth, scrollWidth: document.documentElement.scrollWidth,
            anchorVisible: document.getElementById(${JSON.stringify(resource.anchor)}).checkVisibility(),
            buttons: buttons.map(button => { const rect = button.getBoundingClientRect(); return { id: button.id || button.dataset.packId || button.dataset.category || button.dataset.pluginDetail, height: rect.height, width: rect.width }; }) };
        })())`));
        assert.equal(measurement.anchorVisible, true, `${resource.page} content is visible`);
        assert.ok(measurement.scrollWidth <= measurement.width + 1, `${resource.page} overflows at ${width}/${theme}: ${measurement.scrollWidth}`);
        assert.ok(measurement.buttons.length >= 2, `${resource.page} exposes primary actions`);
        for (const button of measurement.buttons) {
          assert.ok(button.height >= 43.5 && button.width >= 43.5, `${resource.page} ${button.id} target is ${button.width}×${button.height} at ${width}/${theme}`);
        }
        const image = `workspace-${resource.page.split('/')[1]}-${width}-${theme}.png`;
        await capture(join(captureDir, image));
        if (width === 1440 || width === 375) {
          await evaluate(`(() => { const anchor = document.getElementById(${JSON.stringify(resource.anchor)}); const style = getComputedStyle(document.documentElement); const offset = parseFloat(style.getPropertyValue('--appbar-h')) + parseFloat(style.getPropertyValue('--tabbar-h')) + 16; window.scrollTo({top: Math.max(0, anchor.getBoundingClientRect().top + scrollY - offset), behavior: 'instant'}); })()`);
          await capture(join(captureDir, image.replace('.png', '-content.png')));
        }
        geometry.push({ page: resource.page, theme, width, image, ...measurement });
      }
    }
  }
  assert.deepEqual(await mutations(), baseline, 'navigation, directory search, selection and unsaved drafts do not issue writes');
  await evaluate('delete window.workspacePersonaField; delete window.workspaceKnowledgeField');
  await writeFile(join(captureDir, 'notify-workspace-validation.json'), JSON.stringify({ passed: true,
    widths: [320, 375, 768, 1440], themes: ['dark', 'light'], destinations,
    checks: ['four-workspaces', 'seventeen-destinations', 'persona-search-selection', 'knowledge-search-selection',
      'retained-editor-nodes-and-drafts', 'gallery-pack-category-directory', 'plugin-filter-detail-focus',
      'no-browse-mutations', 'no-horizontal-overflow', 'primary-actions-44px'], screenshots: geometry }, null, 2));
}
