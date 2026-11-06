import { contextQuery, cursorValue, queryMatches } from './analytics-usage-format.js';

export function createUsageData({ historyClient, isVisible, paint }) {
  let generation = 0;
  let controller = null;
  let detailController = null;
  let pageController = null;
  const state = { query: null, summary: null, requests: null, context: null, status: null, loading: false, paging: false, contextLoading: false, errors: {} };
  const valid = epoch => generation === epoch && isVisible();
  const emit = () => { if (isVisible()) paint(state); };
  const fail = (area, error) => {
    if (error?.name !== 'AbortError') state.errors[area] = error?.status === 404 ? '当前节点尚未支持 AI 用量统计。' : error?.message || '读取失败，请重试。';
  };
  function accept(data, query) {
    if (!queryMatches(data, query)) throw new Error('统计响应与当前筛选不一致，请刷新。');
    return data;
  }
  function cancel() {
    generation++;
    controller?.abort();
    pageController?.abort();
    detailController?.abort();
    state.loading = state.paging = state.contextLoading = false;
  }
  async function refresh(query, { force = false } = {}) {
    if (!isVisible()) return;
    const same = JSON.stringify(state.query) === JSON.stringify(query);
    cancel();
    if (force) historyClient.clear();
    const epoch = generation;
    controller = new AbortController();
    const { signal } = controller;
    state.query = { ...query };
    state.loading = true;
    state.errors = {};
    if (!same) state.summary = state.requests = state.context = null;
    emit();
    const load = async (name, area) => {
      const receive = data => {
        if (!valid(epoch)) return;
        state[area] = accept(data, query);
        emit();
      };
      try {
        const data = await historyClient.request(name, query, { signal, onCached: receive });
        receive(data);
      } catch (error) {
        if (valid(epoch)) { fail(area, error); emit(); }
      }
    };
    await Promise.allSettled([
      load('ai-usage', 'summary'), load('ai-usage/requests', 'requests'),
      historyClient.request('status', {}, { signal }).then(data => { if (valid(epoch)) { state.status = data; emit(); } }, () => {}),
    ]);
    if (valid(epoch)) { state.loading = false; emit(); }
  }
  async function more() {
    if (!isVisible() || state.loading || state.paging || !state.requests?.next_cursor || !state.requests.more) return;
    const epoch = generation;
    pageController?.abort();
    pageController = new AbortController();
    const query = { ...state.query, cursor: cursorValue(state.requests.next_cursor) };
    state.paging = true;
    delete state.errors.requests;
    emit();
    try {
      const data = accept(await historyClient.request('ai-usage/requests', query, { signal: pageController.signal }), query);
      if (!valid(epoch)) return;
      const rows = new Map(state.requests.items.map(request => [`${request.node}:${request.attempt_id}`, request]));
      for (const request of data.items) rows.set(`${request.node}:${request.attempt_id}`, request);
      state.requests = { ...data, items: [...rows.values()] };
    } catch (error) { if (valid(epoch)) fail('requests', error); }
    finally { if (valid(epoch)) { state.paging = false; emit(); } }
  }
  async function context(request) {
    if (!isVisible() || !request || !state.query) return;
    const epoch = generation;
    detailController?.abort();
    const current = detailController = new AbortController();
    const query = contextQuery(state.query, request);
    const active = () => valid(epoch) && current === detailController;
    state.contextLoading = true;
    delete state.errors.context;
    if (state.context?.request?.attempt_id !== request.attempt_id || state.context?.request?.node !== request.node) state.context = null;
    emit();
    try {
      const receive = data => {
        if (!active()) return;
        accept(data, query);
        if (data.request && (data.request.attempt_id !== request.attempt_id || data.request.node !== request.node)) throw new Error('请求快照来源不一致，请刷新。');
        state.context = data;
        emit();
      };
      receive(await historyClient.request('ai-usage/context', query, { signal: current.signal, onCached: receive }));
    } catch (error) { if (active()) fail('context', error); }
    finally { if (active()) { state.contextLoading = false; emit(); } }
  }
  return { state, refresh, more, context, cancel };
}
