import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  cancelNumberAnimation,
  markDone,
  resetFeedback,
  setBusy,
  smoothNumber,
  withBusy,
} from '../src/js/ui-feedback.js';

class FakeIcon {
  constructor(href = '#i-refresh') {
    this.attributes = new Map([['href', href]]);
  }

  getAttribute(name) {
    return this.attributes.get(name) ?? null;
  }

  setAttribute(name, value) {
    this.attributes.set(name, String(value));
  }
}

class FakeElement {
  constructor(text = '') {
    this.textContent = text;
    this.dataset = {};
    this.disabled = false;
    this.attributes = new Map();
    this.icon = null;
    this.ownerDocument = null;
    this.isConnected = true;
  }

  getAttribute(name) {
    return this.attributes.get(name) ?? null;
  }

  setAttribute(name, value) {
    this.attributes.set(name, String(value));
  }

  removeAttribute(name) {
    this.attributes.delete(name);
  }

  focus(options) {
    this.focusOptions = options;
    if (this.ownerDocument) this.ownerDocument.activeElement = this;
  }

  querySelector(selector) {
    return selector.startsWith('svg use') ? this.icon : null;
  }
}

function makeDocument({ reduced = false, hidden = false } = {}) {
  let nextFrame = 1;
  const frames = new Map();
  const cancelled = [];
  const document = {
    hidden,
    defaultView: {
      performance: { now: () => 0 },
      matchMedia: () => ({ matches: reduced }),
      requestAnimationFrame(callback) {
        const id = nextFrame++;
        frames.set(id, callback);
        return id;
      },
      cancelAnimationFrame(id) {
        cancelled.push(id);
        frames.delete(id);
      },
    },
  };
  return {
    document,
    frames,
    cancelled,
    nextFrame(timestamp, id = frames.keys().next().value) {
      const callback = frames.get(id);
      if (!callback) return false;
      frames.delete(id);
      callback(timestamp);
      return true;
    },
  };
}

function control({ disabled = false, busy = null, icon = '#i-refresh' } = {}) {
  const element = new FakeElement();
  element.disabled = disabled;
  if (busy !== null) element.setAttribute('aria-busy', busy);
  element.icon = new FakeIcon(icon);
  return element;
}

test('setBusy restores disabled and aria-busy state without changing content', () => {
  const original = control({ disabled: true, busy: 'false' });
  original.textContent = '保存';
  setBusy(original, true);
  assert.equal(original.disabled, true);
  assert.equal(original.getAttribute('aria-busy'), 'true');
  assert.equal(original.dataset.busy, 'true');
  assert.equal(original.textContent, '保存');

  setBusy(original, false);
  assert.equal(original.disabled, true);
  assert.equal(original.getAttribute('aria-busy'), 'false');
  assert.equal('busy' in original.dataset, false);
  assert.equal(original.textContent, '保存');

  const plain = control();
  setBusy(plain, true);
  setBusy(plain, false);
  assert.equal(plain.disabled, false);
  assert.equal(plain.getAttribute('aria-busy'), null);
});

test('setBusy restores focus only when disabling the action sent focus to the body', () => {
  const env = makeDocument();
  env.document.body = new FakeElement();
  const button = control();
  button.ownerDocument = env.document;
  env.document.activeElement = button;

  setBusy(button, true);
  env.document.activeElement = env.document.body;
  setBusy(button, false);
  assert.equal(env.document.activeElement, button);
  assert.deepEqual(button.focusOptions, { preventScroll: true });

  const elsewhere = new FakeElement();
  elsewhere.ownerDocument = env.document;
  env.document.activeElement = button;
  setBusy(button, true);
  env.document.activeElement = elsewhere;
  setBusy(button, false);
  assert.equal(env.document.activeElement, elsewhere);
});

test('busy→done→reset preserves text and restores icon and accessibility state', () => {
  const button = control({ busy: 'false', icon: '#i-refresh' });
  button.textContent = '刷新';
  setBusy(button, true);
  assert.equal(button.disabled, true);
  assert.equal(button.getAttribute('aria-busy'), 'true');
  setBusy(button, false);
  assert.equal(button.disabled, false);
  assert.equal(button.getAttribute('aria-busy'), 'false');

  markDone(button, { duration: 60_000 });
  assert.equal(button.icon.getAttribute('href'), '#i-check');
  assert.equal(button.dataset.feedback, 'done');
  assert.equal(button.dataset.feedbackOriginalIcon, '#i-refresh');
  assert.equal(button.textContent, '刷新');

  // A repeated success keeps the first icon as the restore target.
  markDone(button, { duration: 60_000 });
  assert.equal(button.dataset.feedbackOriginalIcon, '#i-refresh');
  resetFeedback(button);
  assert.equal(button.icon.getAttribute('href'), '#i-refresh');
  assert.equal(button.disabled, false);
  assert.equal(button.getAttribute('aria-busy'), 'false');
  assert.equal('feedback' in button.dataset, false);
  assert.equal('feedbackOriginalIcon' in button.dataset, false);
});

test('a new busy action clears a previous success cue', () => {
  const button = control({ icon: '#i-refresh' });
  markDone(button, { duration: 60_000 });
  assert.equal(button.icon.getAttribute('href'), '#i-check');

  setBusy(button, true);
  assert.equal(button.icon.getAttribute('href'), '#i-refresh');
  assert.equal('feedback' in button.dataset, false);
  assert.equal(button.disabled, true);
  assert.equal(button.getAttribute('aria-busy'), 'true');
  setBusy(button, false);
});

test('markDone restores an originally empty icon on repeated feedback', () => {
  const button = control({ icon: '' });
  markDone(button, { duration: 60_000 });
  markDone(button, { duration: 60_000 });
  assert.equal(button.dataset.feedbackOriginalIcon, '');
  resetFeedback(button);
  assert.equal(button.icon.getAttribute('href'), '');
});

test('repeated markDone calls replace the previous reset timer', t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const button = control();

  markDone(button, { duration: 100 });
  t.mock.timers.tick(90);
  markDone(button, { duration: 100 });
  t.mock.timers.tick(99);
  assert.equal(button.dataset.feedback, 'done');
  t.mock.timers.tick(1);
  assert.equal('feedback' in button.dataset, false);
  assert.equal(button.icon.getAttribute('href'), '#i-refresh');
});

test('withBusy restores the control and marks successful work done', async () => {
  const button = control({ disabled: true, busy: 'false' });
  const value = await withBusy(button, async () => {
    assert.equal(button.disabled, true);
    assert.equal(button.getAttribute('aria-busy'), 'true');
    return 42;
  }, { duration: 60_000 });

  assert.equal(value, 42);
  assert.equal(button.disabled, true);
  assert.equal(button.getAttribute('aria-busy'), 'false');
  assert.equal(button.dataset.feedback, 'done');
  resetFeedback(button);
});

test('withBusy clears busy and feedback state when work fails', async () => {
  const button = control();
  const failure = new Error('network down');
  await assert.rejects(
    withBusy(button, async () => { throw failure; }, { duration: 60_000 }),
    error => error === failure,
  );
  assert.equal(button.disabled, false);
  assert.equal(button.getAttribute('aria-busy'), null);
  assert.equal('busy' in button.dataset, false);
  assert.equal('feedback' in button.dataset, false);
  assert.equal(button.icon.getAttribute('href'), '#i-refresh');
});

test('smoothNumber animates one label in place and completes at the target', () => {
  const env = makeDocument();
  const label = new FakeElement('10%');
  label.ownerDocument = env.document;

  smoothNumber(label, 20, { duration: 100, formatter: value => `${Math.round(value)}%`, now: () => 0 });
  assert.equal(env.frames.size, 1);
  env.nextFrame(50);
  assert.equal(label.textContent, '19%');
  assert.equal(env.frames.size, 1);
  env.nextFrame(100);
  assert.equal(label.textContent, '20%');
  assert.equal(label.dataset.feedbackNumber, '20');
  assert.equal(env.frames.size, 0);
});

test('smoothNumber cancels a superseded frame per element while other labels continue', () => {
  const env = makeDocument();
  const first = new FakeElement('10%');
  const second = new FakeElement('20%');
  first.ownerDocument = env.document;
  second.ownerDocument = env.document;

  const formatter = value => `${Math.round(value)}%`;
  smoothNumber(first, 30, { duration: 100, formatter, now: () => 0 });
  const firstFrame = env.frames.keys().next().value;
  smoothNumber(second, 40, { duration: 100, formatter, now: () => 0 });
  const secondFrame = [...env.frames.keys()].find(id => id !== firstFrame);
  smoothNumber(first, 50, { duration: 100, formatter, now: () => 0 });
  assert.ok(env.cancelled.includes(firstFrame));
  assert.ok(env.frames.has(secondFrame));

  env.nextFrame(100, secondFrame);
  assert.equal(second.textContent, '40%');
  env.nextFrame(100);
  assert.equal(first.textContent, '50%');
});

test('smoothNumber snaps without scheduling when motion is reduced or document is hidden', () => {
  for (const options of [{ reduced: true }, { hidden: true }]) {
    const env = makeDocument(options);
    const label = new FakeElement('10%');
    label.ownerDocument = env.document;
    smoothNumber(label, 25, { now: () => 0 });
    assert.equal(label.textContent, '25');
    assert.equal(label.dataset.feedbackNumber, '25');
    assert.equal(env.frames.size, 0);
  }
});

test('smoothNumber snaps and cancels its chain when the tab becomes hidden mid-flight', () => {
  const env = makeDocument();
  const label = new FakeElement('10%');
  label.ownerDocument = env.document;

  smoothNumber(label, 90, { duration: 100, formatter: value => `${Math.round(value)}%`, now: () => 0 });
  assert.equal(env.frames.size, 1);
  env.document.hidden = true;
  env.nextFrame(40);
  assert.equal(label.textContent, '90%');
  assert.equal(label.dataset.feedbackNumber, '90');
  assert.equal(env.frames.size, 0);
});

test('cancelNumberAnimation cancels the current frame and is harmless after completion', () => {
  const env = makeDocument();
  const label = new FakeElement('10%');
  label.ownerDocument = env.document;

  smoothNumber(label, 30, { duration: 100, now: () => 0 });
  const frame = env.frames.keys().next().value;
  cancelNumberAnimation(label);
  assert.ok(env.cancelled.includes(frame));
  assert.equal(env.frames.size, 0);
  cancelNumberAnimation(label);
});
