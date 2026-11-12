import { readFile } from 'node:fs/promises';
import { controllerDocument } from './helpers/controller-dom.mjs';
import { createPluginFixture } from '../mock/plugin-fixtures.mjs';

let runtime;

export const binding = { writer: 'ny', namespace: 'a'.repeat(64) };
export const metadata = { version: 1, writable: true, writer: 'ny', binding };
export const descendants = node => node.children.flatMap(child => [child, ...descendants(child)]);
export const settle = () => new Promise(resolve => setImmediate(resolve));

function pluginDocument(html) {
  const doc = controllerDocument();
  const create = doc.createElement;
  const matches = (node, selector) => {
    const attribute = selector.match(/^\[data-([\w-]+)(?:="([^"]*)")?\]$/);
    if (attribute) {
      const key = attribute[1].replace(/-([a-z])/g, (_, letter) => letter.toUpperCase());
      return Object.hasOwn(node.dataset, key) && (attribute[2] == null || node.dataset[key] === attribute[2]);
    }
    return node.tagName.toLowerCase() === selector;
  };
  doc.createElement = tag => {
    const node = create(tag);
    node.querySelectorAll = selector => descendants(node).filter(child => selector.split(',').some(part => matches(child, part.trim())));
    node.querySelector = selector => node.querySelectorAll(selector)[0] || null;
    return node;
  };
  for (const [, tag, id] of html.matchAll(/<([a-z]+)[^>]*\bid="(notify-plugin-[^"]+)"[^>]*>/g)) doc.node(id, tag);
  for (const key of ['detail', 'image-config', 'artwork-import-fields', 'design-panel', 'design-editor', 'confirmation']) {
    doc.getElementById(`notify-plugin-${key}`).hidden = true;
  }
  return doc;
}

async function harness() {
  globalThis.document ??= { addEventListener() {} };
  const [{ createPluginManager }, html] = await (runtime ??= Promise.all([
    import('../src/js/notify-plugin-manager.js'),
    readFile(new URL('../src/index.html', import.meta.url), 'utf8'),
  ]));
  const doc = pluginDocument(html);
  const fixture = createPluginFixture();
  const calls = [];
  const view = { sharedEdit: metadata, providers: [{
    id: 'p1', name: '提供商一', set: true, base_url: 'https://example.org/v1', models: [{ id: 'text', name: '文字模型' }],
  }] };
  const config = { cluster: { node_id: 'jp', public_api_url: 'https://jp.example/', peers: [{ node_id: 'ny', api_url: 'https://ny.example/' }] } };
  let writable = true;
  let readHook = null;
  let writeHook = null;

  const response = answer => {
    if (answer[0] >= 400) throw Object.assign(new Error(answer[1].message), { status: answer[0], body: answer[1] });
    return { ...answer[1], data: { ...answer[1].data, shared_edit: view.sharedEdit }, shared_edit: view.sharedEdit };
  };
  const request = (kind, hook, action, payload, expected) => {
    calls.push({ kind, action, payload: structuredClone(payload), binding: expected });
    const next = () => response(fixture.route(action, payload));
    return hook ? hook(action, payload, expected, next) : next();
  };
  const read = async (action, payload = {}, expected = null) => request('read', readHook, action, payload, expected);
  const write = async (action, payload, expected) => request('write', writeHook, action, payload, expected);
  const manager = createPluginManager({ doc, getView: () => view, getConfig: () => config, canWrite: () => writable, read, write });
  manager.wire();
  const element = key => doc.getElementById(`notify-plugin-${key}`);
  return {
    doc, element, fixture, calls, view, config, manager,
    writes: () => calls.filter(call => call.kind === 'write'),
    onRead: hook => { readHook = hook; },
    onWrite: hook => { writeHook = hook; },
    readonly: () => { writable = false; manager.availabilityChanged(); },
    find: (key, text) => descendants(element(key)).find(node => node.tagName === 'BUTTON' && node.textContent === text),
  };
}

export async function withManager(run) {
  const previous = globalThis.confirm;
  let env;
  try {
    globalThis.confirm = () => true;
    env = await harness();
    await env.manager.refresh();
    await run(env);
  } finally {
    env?.manager.artworks.close();
    if (previous === undefined) delete globalThis.confirm;
    else globalThis.confirm = previous;
  }
}

export async function openCatalogue(env, options = {}) {
  await env.manager.openDetail('bluedafeiyu-characters');
  const browser = env.manager.artworks;
  browser.open(env.manager.state.detail.plugin, binding, options);
  await settle();
  return browser;
}
