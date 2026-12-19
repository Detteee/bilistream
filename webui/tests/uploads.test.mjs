import assert from 'node:assert/strict';
import test from 'node:test';

class FakeClassList {
  constructor() { this.values = new Set(); }
  add(...names) { names.forEach(name => this.values.add(name)); }
  remove(...names) { names.forEach(name => this.values.delete(name)); }
  contains(name) { return this.values.has(name); }
  toggle(name, force) { const next = force === undefined ? !this.values.has(name) : force; if (next) this.add(name); else this.remove(name); return next; }
}

class FakeNode {
  constructor(tag, ownerDocument) {
    this.tagName = tag.toUpperCase();
    this.ownerDocument = ownerDocument;
    this.children = [];
    this.parentNode = null;
    this.dataset = {};
    this.attributes = new Map();
    this.classList = new FakeClassList();
    this.className = "";
    this.textContent = "";
    this.value = '';
    this.max = 0;
  }
  get className() { return [...this.classList.values].join(" "); }
  set className(value) { this.classList.values = new Set(String(value).split(/\s+/).filter(Boolean)); }
  get lastElementChild() { return this.children.at(-1) || null; }
  append(...children) { children.forEach(child => { if (typeof child === 'string') return; child.parentNode = this; this.children.push(child); }); }
  appendChild(child) { this.append(child); return child; }
  replaceChildren(...children) { this.children.forEach(child => { child.parentNode = null; }); this.children = []; this.append(...children); }
  remove() { const index = this.parentNode?.children.indexOf(this) ?? -1; if (index >= 0) this.parentNode.children.splice(index, 1); this.parentNode = null; }
  setAttribute(name, value) { this.attributes.set(name, String(value)); }
  getAttribute(name) { return this.attributes.get(name) ?? null; }
  removeAttribute(name) { this.attributes.delete(name); }
  querySelector(selector) {
    if (selector === '.upload-progress' || selector === '.upload-part-percent') return this.walk(node => node.classList.contains(selector.slice(1)));
    return null;
  }
  querySelectorAll(selector) {
    if (selector === ':scope > span') return this.children.filter(child => child.tagName === 'SPAN');
    if (selector === '.upload-live-number') return this.walkAll(node => node.classList.contains('upload-live-number'));
    return [];
  }
  walk(match) { for (const child of this.children) { if (match(child)) return child; const nested = child.walk(match); if (nested) return nested; } return null; }
  walkAll(match) { return this.children.flatMap(child => [ ...(match(child) ? [child] : []), ...child.walkAll(match) ]); }
}

function createDocument() {
  const document = {
    hidden: false,
    defaultView: { matchMedia: () => ({ matches: true }) },
    createElement(tag) { return new FakeNode(tag, document); },
    addEventListener() {},
  };
  return document;
}

const previousDocument = globalThis.document;
const previousWindow = globalThis.window;
globalThis.document = createDocument();
globalThis.window = { document: globalThis.document };
const { patchUploadParts, renderHistory, downloadProgress } = await import('../src/js/uploads.js');
globalThis.document = previousDocument;
globalThis.window = previousWindow;

function job(parts, phase = 'uploading') {
  return { phase, current: 2, parts };
}

test('download progress reports real bytes and stays indeterminate until yt-dlp has a total', () => {
  assert.deepEqual(downloadProgress({ downloaded_bytes: 1_048_576, download_total_bytes: 4_194_304 }), {
    percent: 25,
    label: '已下载 1.0 MiB / 4.0 MiB',
  });
  assert.deepEqual(downloadProgress({ downloaded_bytes: 1_048_576, download_total_bytes: null }), {
    percent: null,
    label: '已下载 1.0 MiB',
  });
});

test('upload part revisions patch stable nodes, progress ARIA, and focus without rebuilding equal counts', () => {
  const previousDocument = globalThis.document;
  const document = createDocument();
  globalThis.document = document;
  try {
    const parts = document.createElement('div');
    patchUploadParts(parts, job([{ size: 100, sent: 10 }, { size: 200, sent: 100 }]));
    const first = parts.children[0];
    const secondProgress = parts.children[1].querySelector('.upload-progress');
    const focused = parts.children[0];
    document.activeElement = focused;

    patchUploadParts(parts, job([{ size: 100, sent: 80 }, { size: 200, sent: 160 }]));
    assert.equal(parts.children[0], first);
    assert.equal(parts.children[1].querySelector('.upload-progress'), secondProgress);
    assert.equal(secondProgress.value, 80);
    assert.equal(secondProgress.getAttribute('aria-valuenow'), '80');
    assert.equal(document.activeElement, focused);
    assert.equal(parts.children[1].querySelector('.upload-part-percent').textContent, '80%');
  } finally {
    globalThis.document = previousDocument;
  }
});

test('upload part count changes retain common nodes and remove only excess rows', () => {
  const previousDocument = globalThis.document;
  const document = createDocument();
  globalThis.document = document;
  try {
    const parts = document.createElement('div');
    patchUploadParts(parts, job([{ size: 1, sent: 1 }, { size: 1, sent: 1 }]));
    const first = parts.children[0];
    patchUploadParts(parts, job([{ size: 1, sent: 1 }, { size: 1, sent: 1 }, { size: 1, sent: 0 }]));
    assert.equal(parts.children.length, 3);
    assert.equal(parts.children[0], first);
    patchUploadParts(parts, job([{ size: 1, sent: 1 }]));
    assert.equal(parts.children.length, 1);
    assert.equal(parts.children[0], first);
  } finally {
    globalThis.document = previousDocument;
  }
});

test('submitted phase removes progress controls while retaining part rows', () => {
  const previousDocument = globalThis.document;
  const document = createDocument();
  globalThis.document = document;
  try {
    const parts = document.createElement('div');
    patchUploadParts(parts, job([{ size: 1, sent: 1 }], 'uploading'));
    const row = parts.children[0];
    patchUploadParts(parts, job([{ size: 1, sent: 1 }], 'submitted'), 'submitted');
    assert.equal(parts.children[0], row);
    assert.equal(parts.children[0].querySelector('.upload-progress'), null);
    assert.equal(parts.children[0].querySelector('.upload-part-percent'), null);
  } finally {
    globalThis.document = previousDocument;
  }
});

test('recent submission history is separate, bounded by the API, and links to the source video', () => {
  const previousDocument = globalThis.document;
  const document = createDocument();
  globalThis.document = document;
  try {
    const list = document.createElement('div');
    const count = document.createElement('span');
    renderHistory(list, count, [{
      platform: 'YouTube', video: 'abcdefghijk', title: 'Finished stream', submitted_at: 1797667200,
    }]);
    assert.equal(count.textContent, '近 7 天 · 1 条');
    assert.equal(list.children.length, 1);
    const [link, submitted] = list.children[0].children;
    assert.equal(link.textContent, 'Finished stream');
    assert.equal(link.href, 'https://www.youtube.com/watch?v=abcdefghijk');
    assert.equal(link.target, '_blank');
    assert.equal(link.rel, 'noopener noreferrer');
    assert.equal(submitted.dateTime, new Date(1797667200 * 1000).toISOString());

    renderHistory(list, count, []);
    assert.equal(count.textContent, '近 7 天 · 0 条');
    assert.equal(list.children.length, 0);
    assert.equal(list.textContent, '近 7 天没有投稿记录');
  } finally {
    globalThis.document = previousDocument;
  }
});
