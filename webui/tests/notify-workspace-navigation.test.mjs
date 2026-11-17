import test from 'node:test';
import assert from 'node:assert/strict';
import { initNotifyNavigation, activateNotifyPage, revealNotifyTarget, notifyPageForTarget } from '../src/js/notify-navigation.js';

function fixture({ observeResize = false } = {}) {
  const nodes = new Map();
  const events = [];
  const observers = [];
  const view = { scrollY: 0, scrollTo(value) { this.scrollY = value.top; }, CustomEvent: class { constructor(type, options) { this.type = type; this.detail = options?.detail; } } };
  if (observeResize) view.ResizeObserver = class {
    constructor(callback) { this.callback = callback; this.targets = []; observers.push(this); }
    observe(target) { this.targets.push(target); }
  };
  let doc;
  function node(id, { tag = 'DIV', parent = null, dataset = {}, className = '' } = {}) {
    const result = {
      id, tagName: tag, parentElement: parent, dataset, className, hidden: false, open: false,
      isConnected: true, attributes: {}, handlers: new Map(), children: [], tabIndex: 0,
      clientWidth: 0, clientLeft: 0, scrollWidth: 0, scrollLeft: 0,
      getBoundingClientRect() { return this.bounds || { left: 0, right: 0 }; },
      setAttribute(key, value) { this.attributes[key] = value; },
      removeAttribute(key) { delete this.attributes[key]; },
      getAttribute(key) { return this.attributes[key]; },
      hasAttribute(key) { return key in this.attributes; },
      addEventListener(type, callback) { this.handlers.set(type, callback); },
      focus() { doc.activeElement = this; },
      scrollIntoView() { this.scrolled = true; },
      matches(selector) {
        if (selector === '[data-notify-pages]') return !!this.dataset.notifyPages;
        if (selector === '.notify-sticker-panel') return this.className === 'notify-sticker-panel';
        return ['INPUT', 'SELECT', 'TEXTAREA', 'BUTTON', 'SUMMARY'].includes(this.tagName) || this.hasAttribute('tabindex');
      },
      closest(selector) {
        for (let current = this; current; current = current.parentElement) {
          if (selector === '[data-notify-pages]' && current.dataset.notifyPages) return current;
          if (selector === '.notify-sticker-panel' && current.className === 'notify-sticker-panel') return current;
          if (selector === '#notify-page-back' && current.id === 'notify-page-back') return current;
          if (selector === '[data-notify-workspace]' && current.dataset.notifyWorkspace) return current;
          if (selector === '[data-notify-page-link]' && current.dataset.notifyPageLink) return current;
          if (selector === '[data-notify-menu]' && current.dataset.notifyMenu) return current;
          if (selector === '[data-notify-external]' && current.dataset.notifyExternal) return current;
        }
        return null;
      },
      querySelectorAll(selector) {
        const descendants = [...nodes.values()].filter(candidate => candidate !== this && candidate.ancestors().includes(this));
        const fields = { '[data-notify-pages]': 'notifyPages', '[data-notify-menu]': 'notifyMenu', '[data-notify-workspace]': 'notifyWorkspace', '[data-notify-page-link]': 'notifyPageLink', '[data-save-scope]': 'saveScope', '[data-sticker-tab]': 'stickerTab' };
        if (fields[selector]) return descendants.filter(candidate => candidate.dataset[fields[selector]]);
        if (selector === '.notify-llm-tabpanel') return descendants.filter(candidate => candidate.className === 'notify-llm-tabpanel');
        return [];
      },
      querySelector() { return this.children.find(child => ['SUMMARY', 'H2', 'H3'].includes(child.tagName)) || null; },
      ancestors() { const values = []; for (let current = this.parentElement; current; current = current.parentElement) values.push(current); return values; },
      click() { this.clicked = (this.clicked || 0) + 1; this.handlers.get('click')?.({ target: this }); },
    };
    parent?.children.push(result);
    nodes.set(id, result);
    return result;
  }
  const root = node('notify-settings');
  const navigation = node('notify-workspace-nav', { parent: root });
  const workspaces = ['overview', 'notifications', 'assistants', 'resources'].map(workspace => node(`workspace-${workspace}`, { tag: 'BUTTON', parent: navigation, dataset: { notifyWorkspace: workspace } }));
  for (const workspace of ['overview', 'notifications', 'assistants', 'resources']) node(`menu-${workspace}`, { parent: root, dataset: { notifyMenu: workspace } });
  for (const id of ['notify-page-title', 'notify-page-description', 'notify-page-location', 'notify-page-scope']) node(id, { tag: 'H2', parent: root });
  const back = node('notify-page-back', { tag: 'BUTTON', parent: root });
  const sections = {};
  for (const page of ['overview', 'notifications/account', 'notifications/rules', 'assistants/qq', 'assistants/common', 'assistants/learning', 'resources/models', 'resources/knowledge', 'resources/stickers']) {
    sections[page] = node(`page-${page}`, { parent: root, dataset: { notifyPages: page } });
    node(`link-${page}`, { tag: 'BUTTON', parent: nodes.get(`menu-${page.split('/')[0]}`), dataset: { notifyPageLink: page } });
  }
  const bili = node('notify-bili-panel', { tag: 'DETAILS', parent: root, dataset: { notifyPages: 'assistants/bili' } });
  const biliInput = node('notify-bili-mode', { tag: 'SELECT', parent: bili });
  const editor = node('document-editor', { parent: sections['resources/knowledge'] });
  const disclosure = node('document-details', { tag: 'DETAILS', parent: editor });
  const input = node('document-input', { tag: 'TEXTAREA', parent: disclosure });
  input.value = '尚未保存的正文';
  const review = node('notify-learning-panel', { tag: 'DETAILS', parent: sections['assistants/learning'], dataset: { notifyPages: 'assistants/learning' } });
  const source = node('source-review-button', { tag: 'BUTTON', parent: sections['resources/knowledge'] });
  const sticker = node('notify-sticker-review', { parent: sections['resources/stickers'], className: 'notify-sticker-panel' });
  sticker.hidden = true;
  const stickerInput = node('sticker-usage', { tag: 'TEXTAREA', parent: sticker });
  const collection = node('notify-sticker-collection', { parent: sections['resources/stickers'], className: 'notify-sticker-panel' });
  collection.hidden = true;
  const collectionInput = node('notify-sticker-collect-budget', { tag: 'INPUT', parent: collection });
  const collectionTab = node('sticker-collection-tab', { tag: 'BUTTON', parent: sections['resources/stickers'], dataset: { stickerTab: 'collection' } });
  collectionTab.handlers.set('click', () => { collection.hidden = false; sticker.hidden = true; });
  const stickerTab = node('sticker-review-tab', { tag: 'BUTTON', parent: sections['resources/stickers'], dataset: { stickerTab: 'review' } });
  stickerTab.handlers.set('click', () => { sticker.hidden = false; });
  const aiScope = node('notify-save-scope-ai', { parent: root, dataset: { saveScope: 'ai', state: 'pending' } });
  node('notify-llm-save-config', { tag: 'BUTTON', parent: aiScope });
  const notifyScope = node('notify-save-scope-notify', { parent: root, dataset: { saveScope: 'notify', state: 'dirty' } });
  const caption = node('notify-llm-comment-live', { tag: 'INPUT', parent: sections['notifications/rules'] });
  caption.checked = true;
  doc = {
    activeElement: null, defaultView: view,
    getElementById: id => nodes.get(id) || null,
    querySelectorAll: selector => root.querySelectorAll(selector),
    addEventListener(type, callback) { this.listeners ??= new Map(); this.listeners.set(type, callback); },
    dispatchEvent(event) { events.push(event); this.listeners?.get(event.type)?.(event); },
  };
  initNotifyNavigation(doc);
  return { doc, nodes, root, sections, bili, biliInput, input, disclosure, review, source, back, navigation, workspaces, events, view, sticker, stickerInput, stickerTab, collection, collectionInput, collectionTab, aiScope, notifyScope, caption, observers };
}

test('workspace navigation keeps exact controls, dirty values, native hidden state and pending scope', () => {
  const state = fixture();
  activateNotifyPage('resources/knowledge', { doc: state.doc });
  state.input.focus();
  const original = state.doc.getElementById('document-input');
  activateNotifyPage('assistants/bili', { doc: state.doc });
  assert.equal(state.bili.open, true);
  assert.equal(state.sections['resources/knowledge'].dataset.notifyHidden, 'true');
  activateNotifyPage('resources/knowledge', { doc: state.doc });
  assert.equal(state.doc.getElementById('document-input'), original);
  assert.equal(original.value, '尚未保存的正文');
  assert.equal(state.sticker.hidden, true);
  assert.equal(state.aiScope.dataset.state, 'pending');
  assert.equal(state.aiScope.dataset.notifyScopeCurrent, 'true');
  assert.equal(state.events.at(-1).type, 'bilistream:notify-page-change');
});

test('leaving the Bili page publishes the hiding boundary without closing its detail state', () => {
  const state = fixture();
  activateNotifyPage('assistants/bili', { doc: state.doc });
  activateNotifyPage('overview', { doc: state.doc });
  assert.equal(state.bili.dataset.notifyHidden, 'true');
  assert.equal(state.bili.open, true);
  assert.deepEqual(state.events.at(-1).detail, { page: 'overview', workspace: 'overview' });
});

test('hidden-field reveal selects the owning page and opens only containing disclosures', () => {
  const state = fixture();
  assert.equal(revealNotifyTarget('document-input', { doc: state.doc }), true);
  assert.equal(state.root.dataset.notifyPage, 'resources/knowledge');
  assert.equal(state.disclosure.open, true);
  assert.equal(state.doc.activeElement, state.input);
  assert.equal(state.input.value, '尚未保存的正文');
  assert.equal(state.review.open, false);
  assert.equal(revealNotifyTarget('missing-field', { doc: state.doc }), false);
});

test('learning back returns to the original page, input focus and scroll position', () => {
  const state = fixture();
  activateNotifyPage('resources/knowledge', { doc: state.doc });
  state.source.focus();
  state.view.scrollY = 420;
  revealNotifyTarget('notify-learning-panel', { doc: state.doc });
  assert.equal(state.root.dataset.notifyPage, 'assistants/learning');
  assert.equal(state.back.hidden, false);
  state.root.handlers.get('click')({ target: state.back });
  assert.equal(state.root.dataset.notifyPage, 'resources/knowledge');
  assert.equal(state.doc.activeElement, state.source);
  assert.equal(state.view.scrollY, 420);
});

test('workspace keyboard navigation wraps and preserves one roving tab stop', () => {
  const state = fixture();
  let prevented = false;
  state.navigation.handlers.get('keydown')({ target: state.workspaces[0], key: 'ArrowLeft', preventDefault() { prevented = true; } });
  assert.equal(prevented, true);
  assert.equal(state.root.dataset.notifyPage, 'resources/knowledge');
  assert.equal(state.doc.activeElement, state.workspaces[3]);
  assert.equal(state.workspaces.filter(button => button.tabIndex === 0).length, 1);
});

test('pending gallery and shared-settings targets reuse their real controller navigation', () => {
  const state = fixture();
  revealNotifyTarget('sticker-usage', { doc: state.doc });
  assert.equal(state.root.dataset.notifyPage, 'resources/stickers');
  assert.equal(state.stickerTab.clicked, 1);
  assert.equal(state.sticker.hidden, false);
  assert.equal(state.doc.activeElement, state.stickerInput);
  assert.equal(notifyPageForTarget('notify-llm-save-config', state.doc), 'resources/models');
  revealNotifyTarget('notify-llm-save-config', { doc: state.doc });
  assert.equal(state.aiScope.dataset.state, 'pending');
  assert.equal(state.root.dataset.notifyPage, 'resources/models');
});

test('room and collection shortcuts reveal their exact panel through the workspace owner', () => {
  const state = fixture();
  const shortcut=state.nodes.get('link-resources/models');
  shortcut.dataset.notifyTarget='notify-bili-mode';
  state.root.handlers.get('click')({target:shortcut});
  assert.equal(state.root.dataset.notifyPage,'assistants/bili');
  assert.equal(state.doc.activeElement,state.biliInput);
  state.collectionInput.value='9';
  revealNotifyTarget('notify-sticker-collect-budget',{doc:state.doc});
  assert.equal(state.root.dataset.notifyPage,'resources/stickers');
  assert.equal(state.collection.hidden,false);
  assert.equal(state.collectionTab.clicked,1);
  assert.equal(state.doc.activeElement,state.collectionInput);
  assert.equal(state.collectionInput.value,'9');
  assert.equal(state.aiScope.dataset.notifyScopeCurrent,'true');
});

test('initialization is idempotent and invalid destinations cannot hide the active page', () => {
  const state = fixture();
  activateNotifyPage('assistants/common', { doc: state.doc });
  const count = state.events.length;
  initNotifyNavigation(state.doc);
  assert.equal(state.events.length, count);
  assert.equal(activateNotifyPage('resources/fake', { doc: state.doc }), false);
  assert.equal(state.root.dataset.notifyPage, 'assistants/common');
});

test('caption edits on notification rules expose both independent save scopes and remain reachable from pending', () => {
  const state = fixture();
  activateNotifyPage('notifications/rules', { doc: state.doc });
  assert.equal(state.aiScope.dataset.notifyScopeCurrent, 'true');
  assert.equal(state.notifyScope.dataset.notifyScopeCurrent, 'true');
  assert.equal(state.aiScope.dataset.state, 'pending');
  assert.equal(state.notifyScope.dataset.state, 'dirty');
  activateNotifyPage('overview', { doc: state.doc });
  assert.equal(state.aiScope.dataset.notifyScopeCurrent, 'false');
  assert.equal(revealNotifyTarget('notify-llm-comment-live', { doc: state.doc }), true);
  assert.equal(state.root.dataset.notifyPage, 'notifications/rules');
  assert.equal(state.doc.activeElement, state.caption);
  assert.equal(state.caption.checked, true);
  assert.equal(state.aiScope.dataset.notifyScopeCurrent, 'true');
  assert.equal(state.notifyScope.dataset.notifyScopeCurrent, 'true');
  activateNotifyPage('notifications/account', { doc: state.doc });
  assert.equal(state.aiScope.dataset.notifyScopeCurrent, 'false');
  assert.equal(state.notifyScope.dataset.notifyScopeCurrent, 'true');
});

test('offscreen active page links scroll only their horizontal menu and preserve document position', () => {
  const state = fixture();
  const menu = state.nodes.get('menu-assistants');
  menu.clientWidth = 240;
  menu.scrollWidth = 520;
  menu.bounds = { left: 10, right: 250 };
  state.nodes.get('link-assistants/learning').bounds = { left: 420, right: 500 };
  state.input.focus();
  state.view.scrollY = 630;
  activateNotifyPage('assistants/learning', { doc: state.doc });
  assert.equal(menu.scrollLeft, 250);
  assert.equal(state.view.scrollY, 630);
  assert.equal(state.doc.activeElement, state.input);
  assert.equal(state.input.value, '尚未保存的正文');
  state.nodes.get('link-assistants/common').bounds = { left: -110, right: -10 };
  activateNotifyPage('assistants/common', { doc: state.doc });
  assert.equal(menu.scrollLeft, 130);
  assert.equal(state.view.scrollY, 630);
  assert.equal(state.nodes.get('menu-resources').scrollLeft, 0);
});

test('one menu resize observer keeps the retained page visible after hidden return and width changes', () => {
  const state = fixture({ observeResize: true });
  assert.equal(state.observers.length, 1);
  const observer = state.observers[0];
  assert.equal(observer.targets.length, 4);
  initNotifyNavigation(state.doc);
  assert.equal(state.observers.length, 1);
  const menu = state.nodes.get('menu-resources');
  const selected = state.nodes.get('link-resources/stickers');
  menu.clientWidth = 520;
  menu.scrollWidth = 520;
  menu.bounds = { left: 10, right: 530 };
  selected.bounds = { left: 420, right: 500 };
  activateNotifyPage('resources/stickers', { doc: state.doc });
  state.input.focus();
  state.view.scrollY = 580;
  const eventCount = state.events.length;
  menu.clientWidth = 0;
  menu.scrollWidth = 0;
  observer.callback();
  assert.equal(menu.scrollLeft, 0);
  menu.clientWidth = 240;
  menu.scrollWidth = 520;
  menu.bounds = { left: 10, right: 250 };
  observer.callback();
  assert.equal(menu.scrollLeft, 250);
  assert.equal(state.root.dataset.notifyPage, 'resources/stickers');
  assert.equal(state.view.scrollY, 580);
  assert.equal(state.doc.activeElement, state.input);
  assert.equal(state.events.length, eventCount);
  selected.bounds = { left: 170, right: 250 };
  menu.clientWidth = 200;
  menu.bounds = { left: 10, right: 210 };
  observer.callback();
  assert.equal(menu.scrollLeft, 290);
  assert.equal(state.view.scrollY, 580);
  assert.equal(state.nodes.get('menu-assistants').scrollLeft, 0);
  assert.equal(state.input.value, '尚未保存的正文');
});
