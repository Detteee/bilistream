import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';

globalThis.document ??= { addEventListener() {} };
const { activateLlmTab, initLlmTabs } = await import('../src/js/notify-llm-tabs.js');

function fixture() {
  const nodes = new Map();
  const focus = [];
  const scroll = [];
  const names = ['overview', 'gate', 'persona', 'memory', 'knowledge', 'channels'];
  const element = (id, tagName = 'DIV') => {
    const node = {
      id, tagName, dataset: {}, hidden: false, open: false, tabIndex: -1,
      attributes: new Map(), events: new Map(),
      setAttribute(name, value) { this.attributes.set(name, value); },
      getAttribute(name) { return this.attributes.get(name) ?? null; },
      hasAttribute(name) { return this.attributes.has(name); },
      addEventListener(name, handler) { this.events.set(name, handler); },
      focus(options) { focus.push({ id, options }); },
      scrollIntoView(options) { scroll.push({ id, options }); },
      querySelector() { return this.heading ?? null; },
      click() { this.clicked = (this.clicked ?? 0) + 1; },
    };
    nodes.set(id, node);
    return node;
  };
  const root = element('view-notify');
  const list = element('notify-llm-tabs');
  const tabs = names.map(name => {
    const tab = element(`notify-llm-tab-${name}`, 'BUTTON');
    tab.dataset.llmTab = name;
    tab.setAttribute('aria-controls', `notify-llm-panel-${name}`);
    tab.setAttribute('aria-selected', name === 'overview' ? 'true' : 'false');
    const panel = element(`notify-llm-panel-${name}`);
    panel.hidden = name !== 'overview';
    return tab;
  });
  list.querySelector = () => tabs.find(tab => tab.getAttribute('aria-selected') === 'true');
  for (const id of ['notify-llm', 'notify-channel', 'notify-rules', 'notify-llm-stickers']) {
    const section = element(id);
    section.heading = element(`${id}-heading`, 'H2');
  }
  const bili = element('notify-bili-panel', 'DETAILS');
  bili.heading = element('notify-bili-summary', 'SUMMARY');
  const sticker = element('bili-sticker-tab', 'BUTTON');
  sticker.dataset.stickerTab = 'bilibili';
  const draft = element('notify-llm-knowledge-editor-body', 'TEXTAREA');
  draft.value = '尚未保存的文档';
  const doc = {
    getElementById: id => nodes.get(id) ?? null,
    querySelectorAll: selector => selector === '[data-sticker-tab]' ? [sticker] : tabs,
  };
  const control = (dataset, inside = false) => ({
    dataset,
    closest(selector) {
      if (selector === '[data-notify-section]') return dataset.notifySection ? this : null;
      if (selector === '[data-llm-goto]') return dataset.llmGoto ? this : null;
      if (selector === '#notify-llm') return inside ? nodes.get('notify-llm') : null;
      return null;
    },
  });
  return { doc, nodes, root, list, tabs, sticker, draft, focus, scroll, control };
}

function withFixture(run) {
  const previous = globalThis.document;
  const state = fixture();
  globalThis.document = state.doc;
  try { initLlmTabs(); run(state); }
  finally { globalThis.document = previous; }
}

test('external shared-editor shortcuts reveal the existing tab and retain drafts', () => {
  withFixture(state => {
    state.root.events.get('click')({ target: state.control({ llmGoto: 'knowledge' }) });
    assert.equal(state.nodes.get('notify-llm-panel-knowledge').hidden, false);
    assert.equal(state.nodes.get('notify-llm-panel-overview').hidden, true);
    assert.equal(state.draft.value, '尚未保存的文档');
    assert.equal(state.scroll.at(-1).id, 'notify-llm-tabs');
    assert.equal(state.focus.at(-1).id, 'notify-llm-tab-knowledge');
    assert.deepEqual(state.focus.at(-1).options, { preventScroll: true });
  });
});

test('room-emote shortcut uses the existing sticker selector and visible heading', () => {
  withFixture(state => {
    state.root.events.get('click')({ target: state.control({ llmGoto: 'persona', llmTarget: 'notify-llm-stickers', stickerGoto: 'bilibili' }) });
    assert.equal(state.nodes.get('notify-llm-panel-persona').hidden, false);
    assert.equal(state.sticker.clicked, 1);
    assert.equal(state.scroll.at(-1).id, 'notify-llm-stickers');
    assert.equal(state.focus.at(-1).id, 'notify-llm-stickers-heading');
    assert.equal(state.draft.value, '尚未保存的文档');
  });
});

test('section navigation opens the room disclosure and does not reset the selected tab', () => {
  withFixture(state => {
    activateLlmTab('memory');
    state.root.events.get('click')({ target: state.control({ notifySection: 'notify-bili-panel' }) });
    assert.equal(state.nodes.get('notify-bili-panel').open, true);
    assert.equal(state.nodes.get('notify-llm-panel-memory').hidden, false);
    assert.equal(state.focus.at(-1).id, 'notify-bili-summary');
    assert.equal(state.scroll.at(-1).id, 'notify-bili-panel');
  });
});

test('in-panel readiness shortcuts preserve scrolling and keyboard tabs still wrap', () => {
  withFixture(state => {
    state.root.events.get('click')({ target: state.control({ llmGoto: 'channels' }, true) });
    assert.equal(state.scroll.length, 0);
    let prevented = false;
    state.list.events.get('keydown')({ target: state.tabs.at(-1), key: 'ArrowRight', preventDefault() { prevented = true; } });
    assert.equal(prevented, true);
    assert.equal(state.tabs[0].getAttribute('aria-selected'), 'true');
    assert.equal(state.tabs.filter(tab => tab.tabIndex === 0).length, 1);
    assert.equal(state.scroll.length, 0);
  });
});

test('settings markup exposes independent management, recovery and save scopes once', async () => {
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  for (const id of ['notify-bili-management', 'notify-bili-management-text', 'notify-bili-management-link',
    'notify-bili-policy-error', 'notify-bili-policy-retry', 'notify-bili-memory-access', 'notify-llm-management',
    'notify-llm-management-text', 'notify-llm-management-link', 'notify-llm-knowledge-access',
    'notify-llm-knowledge-editor-error', 'notify-llm-knowledge-operation-error', 'notify-llm-knowledge-editor-reload']) {
    assert.equal(html.split(`id="${id}"`).length - 1, 1, `static controller target ${id}`);
  }
  assert.match(html, /data-sticker-goto="bilibili"/);
  assert.match(html, /开关 · 使用规则 · 上下文/);
  assert.doesNotMatch(html, /接话 · 人格 · 判定/);
  assert.equal((html.match(/data-mode="dock"[^>]*>保存后生效/g) || []).length, 2, 'main settings markers describe their save action');
  assert.match(html, /data-mode="apply"[^>]*>应用后生效/, 'font selection retains its separate apply action');
  const editor = html.indexOf('id="notify-llm-knowledge-editor"');
  const editorEnd = html.indexOf('</section>', editor);
  assert.ok(html.indexOf('id="notify-llm-knowledge-editor-error"', editor) < editorEnd, 'editor error belongs to the editor region');
});
