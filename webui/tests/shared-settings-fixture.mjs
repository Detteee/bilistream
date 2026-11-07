import assert from 'node:assert/strict';

export const SHARED_METADATA = { version: 1, writable: true, writer: 'local', binding: { writer: 'local', namespace: 'a'.repeat(64) } };

export function sharedFixtureView(data, metadata = SHARED_METADATA) {
  return { revision: 0, ...data, shared_edit: Object.hasOwn(data || {}, 'shared_edit') ? data.shared_edit : metadata };
}

const ROUTES = {
  settings: ['GET', '/api/notify'],
  administrators: ['GET', '/api/notify/llm/learning/administrators'],
  config: ['PUT', '/api/notify'],
  providers: ['PUT', '/api/notify/llm/providers'],
  search: ['PUT', '/api/notify/llm/search'],
  decide: ['PUT', '/api/notify/llm/decide'],
  personas: ['PUT', '/api/notify/llm/personas'],
  member_name: ['POST', '/api/notify/llm/members/name'],
  meme_create: ['POST', '/api/notify/llm/meme'],
  meme_bulk: ['POST', '/api/notify/llm/meme/bulk'],
  pack_import: ['POST', '/api/notify/llm/packs/import'],
  administrator_save: ['PUT', '/api/notify/llm/learning/administrators'],
  administrator_delete: ['DELETE', '/api/notify/llm/learning/administrators'],
};

export function installSharedFixture(panel, metadata = SHARED_METADATA) {
  const update = panel.update;
  panel.update = data => update(sharedFixtureView(data, metadata));
  const fetch = globalThis.fetch;
  globalThis.fetch = async (url, options = {}) => {
    if (!String(url).startsWith('/api/notify/shared/')) return fetch(url, options);
    const request = JSON.parse(options.body);
    assert.equal(options.method, 'POST');
    if (String(url).endsWith('/write')) assert.deepEqual(request.binding, metadata.binding);
    let payload = request.payload;
    let route = ROUTES[request.operation];
    if (request.operation === 'member_delete' || request.operation === 'memory_delete') {
      const query = new URLSearchParams(Object.entries(payload).map(([key, value]) => [key, String(value)]));
      route = ['DELETE', `/api/notify/llm/${request.operation === 'member_delete' ? 'members' : 'memory'}?${query}`];
      payload = undefined;
    }
    if (request.operation === 'meme_save' || request.operation === 'meme_delete') {
      route = [request.operation === 'meme_save' ? 'PUT' : 'DELETE', `/api/notify/llm/meme/${encodeURIComponent(payload.id)}`];
      payload = payload.body;
    }
    assert.ok(route, `fixture does not implement shared operation ${request.operation}`);
    const response = await fetch(route[1], { ...options, method: route[0], body: payload === undefined ? undefined : JSON.stringify(payload) });
    return { ...response, text: async () => {
      const body = JSON.parse(await response.text());
      return JSON.stringify({ ...body, shared_edit: metadata });
    } };
  };
  return panel;
}
