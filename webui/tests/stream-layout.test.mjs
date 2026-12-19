import assert from 'node:assert/strict';
import { test } from 'node:test';
import { initStreamLayoutControls } from '../src/js/stream-layout.js';

class LayoutButton {
  constructor(layout) {
    this.dataset = { streamLayoutOption: layout };
    this.attributes = new Map();
    this.listeners = new Map();
  }

  setAttribute(name, value) {
    this.attributes.set(name, value);
  }

  getAttribute(name) {
    return this.attributes.get(name) ?? null;
  }

  addEventListener(name, listener) {
    this.listeners.set(name, listener);
  }

  click() {
    this.listeners.get('click')?.();
  }
}

function withLayoutPage(savedLayout, run, { storageUnavailable = false } = {}) {
  const previousDocument = globalThis.document;
  const previousWindow = globalThis.window;
  const saved = new Map(savedLayout ? [['stream-layout', savedLayout]] : []);
  const container = { dataset: {} };
  const buttons = ['grid', 'rows', 'compact'].map((layout) => new LayoutButton(layout));
  const storage = {
    getItem(key) {
      if (storageUnavailable) throw new Error('storage unavailable');
      return saved.get(key) ?? null;
    },
    setItem(key, value) {
      if (storageUnavailable) throw new Error('storage unavailable');
      saved.set(key, value);
    },
  };
  globalThis.document = {
    getElementById: (id) => id === 'streams-list' ? container : null,
    querySelectorAll: () => buttons,
  };
  globalThis.window = { localStorage: storage };

  try {
    run({ container, buttons, saved });
  } finally {
    if (previousDocument === undefined) delete globalThis.document;
    else globalThis.document = previousDocument;
    if (previousWindow === undefined) delete globalThis.window;
    else globalThis.window = previousWindow;
  }
}

test('stream layout restores the stored choice and updates the active control', () => {
  withLayoutPage('rows', ({ container, buttons }) => {
    initStreamLayoutControls();
    assert.equal(container.dataset.streamLayout, 'rows');
    assert.deepEqual(buttons.map((button) => button.getAttribute('aria-pressed')), ['false', 'true', 'false']);

    buttons[2].click();
    assert.equal(container.dataset.streamLayout, 'compact');
    assert.deepEqual(buttons.map((button) => button.getAttribute('aria-pressed')), ['false', 'false', 'true']);
  });
});

test('stream layout persists a click and falls back to cards for an invalid saved value', () => {
  withLayoutPage('unexpected', ({ container, buttons, saved }) => {
    initStreamLayoutControls();
    assert.equal(container.dataset.streamLayout, 'grid');
    buttons[1].click();
    assert.equal(saved.get('stream-layout'), 'rows');
  });
});

test('stream layout remains usable when local storage is unavailable', () => {
  withLayoutPage('compact', ({ container, buttons }) => {
    initStreamLayoutControls();
    assert.equal(container.dataset.streamLayout, 'grid');
    buttons[1].click();
    assert.equal(container.dataset.streamLayout, 'rows');
  }, { storageUnavailable: true });
});
