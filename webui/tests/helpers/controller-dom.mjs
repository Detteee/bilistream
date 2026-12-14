export class ControllerElement {
  constructor(tag = 'div', owner) {
    this.tagName = tag.toUpperCase();
    this.ownerDocument = owner;
    this.nodeType = 1;
    this.children = [];
    this.childNodes = this.children;
    this.dataset = {};
    this.attributes = new Map();
    this.listeners = new Map();
    this.value = '';
    this.checked = false;
    this.disabled = false;
    this.hidden = false;
    this.readOnly = false;
    this.type = '';
    this.scrollTop = 0;
    this.scrollHeight = 100;
    this.clientHeight = 100;
    this.style = { setProperty(name, value) { this[name] = value; } };
    this.classes = new Set();
    this.classList = {
      add: name => this.classes.add(name),
      remove: name => this.classes.delete(name),
      contains: name => this.classes.has(name) || this.className?.split(' ').includes(name),
      toggle: (name, force = !this.classes.has(name)) => force ? this.classes.add(name) : this.classes.delete(name),
    };
  }
  set textContent(value) { this.text = String(value); this.replaceChildren(); }
  get textContent() { return (this.text || '') + this.children.map(child => child.textContent).join(''); }
  set value(value) { this.inputValue = String(value); }
  get value() { return this.inputValue; }
  set innerHTML(value) { this.textContent = value; }
  get parentElement() { return this.parentNode; }
  get firstElementChild() { return this.children[0] || null; }
  get lastElementChild() { return this.children.at(-1) || null; }
  get firstChild() { return this.children[0] || null; }
  get lastChild() { return this.children.at(-1) || null; }
  get isConnected() { return Boolean(this.parentNode || this.id); }
  append(...children) { children.forEach(child => this.appendChild(child)); }
  appendChild(child) {
    if (typeof child === 'string') child = this.ownerDocument.createTextNode(child);
    child.remove();
    child.parentNode = this;
    this.children.push(child);
    return child;
  }
  insertBefore(child, reference) {
    child.remove();
    child.parentNode = this;
    const index = reference ? this.children.indexOf(reference) : -1;
    if (index < 0) this.children.push(child);
    else this.children.splice(index, 0, child);
  }
  replaceChildren(...children) {
    for (const child of this.children) child.parentNode = null;
    this.children.length = 0;
    this.append(...children);
  }
  remove() {
    const siblings = this.parentNode?.children;
    const index = siblings?.indexOf(this) ?? -1;
    if (index >= 0) siblings.splice(index, 1);
    this.parentNode = null;
  }
  contains(child) { return child === this || this.children.some(candidate => candidate.contains(child)); }
  setAttribute(name, value) { this.attributes.set(name, String(value)); }
  getAttribute(name) { return this.attributes.get(name) ?? null; }
  hasAttribute(name) { return this.attributes.has(name); }
  removeAttribute(name) { this.attributes.delete(name); }
  addEventListener(type, handler) {
    const handlers = this.listeners.get(type) || [];
    handlers.push(handler);
    this.listeners.set(type, handlers);
  }
  dispatch(type, values = {}) {
    return Promise.all((this.listeners.get(type) || []).map(handler => handler({ target: this, currentTarget: this, preventDefault() {}, ...values })));
  }
  click() { return this.dispatch('click'); }
  focus() { this.ownerDocument.activeElement = this; }
  scrollIntoView() {}
  querySelector() { return null; }
  querySelectorAll() { return []; }
  closest() { return null; }
  insertAdjacentHTML(position, html) { this.text = (this.text || '') + html; }
}

export function controllerDocument() {
  const nodes = new Map();
  const listeners = new Map();
  const doc = {
    nodes,
    activeElement: null,
    selection: { isCollapsed: true, toString: () => '' },
    getSelection() { return this.selection; },
    getElementById: id => nodes.get(id) || null,
    querySelector: () => null,
    querySelectorAll: () => [],
    createElement: tag => new ControllerElement(tag, doc),
    createElementNS: (namespace, tag) => new ControllerElement(tag, doc),
    createTextNode(text) { const node = new ControllerElement('text', doc); node.nodeType = 3; node.textContent = text; return node; },
    addEventListener(type, handler) {
      const handlers = listeners.get(type) || [];
      handlers.push(handler);
      listeners.set(type, handlers);
    },
    dispatch(type, values = {}) { for (const handler of listeners.get(type) || []) handler(values); },
    node(id, tag = 'div') { const node = this.createElement(tag); node.id = id; nodes.set(id, node); return node; },
  };
  doc.body = doc.createElement('body');
  doc.documentElement = doc.createElement('html');
  return doc;
}

export function jsonResponse(value, status = 200) {
  return new Response(JSON.stringify(value), { status, headers: { 'Content-Type': 'application/json' } });
}

export function panelDocument(ids) {
  const doc = controllerDocument();
  for (const id of Object.values(ids)) {
    if (id) doc.body.append(doc.node(id));
  }
  function findById(root, id) {
    for (const child of root.children) {
      if (child.id === id) return child;
      const found = findById(child, id);
      if (found) return found;
    }
    return null;
  }
  doc.getElementById = id => doc.nodes.get(id) || findById(doc.body, id);
  return doc;
}

export function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((complete, fail) => { resolve = complete; reject = fail; });
  return { promise, resolve, reject };
}
