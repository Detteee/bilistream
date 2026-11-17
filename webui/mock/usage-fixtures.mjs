export const LEARNING_USAGE_FIXTURE_ID='lr_usage_fixture_001';
export const LEARNING_USAGE_FIXTURE_AT=Math.floor(Date.now()/60000)*60-7200;

const DAY = 86400;
const ANCHOR = Math.floor(Date.now() / 60000) * 60;
const TOTAL_FIELDS = ['attempts', 'known_total_attempts', 'unknown_total_attempts', 'complete_split_attempts', 'input_known_attempts', 'output_known_attempts', 'cache_known_attempts', 'cache_write_known_attempts', 'reasoning_known_attempts', 'failed_attempts', 'pending_attempts', 'total_tokens', 'input_tokens', 'output_tokens', 'allocated_input_tokens', 'allocated_output_tokens', 'unallocated_tokens', 'cache_read_tokens', 'cache_write_tokens', 'reasoning_tokens', 'cache_input_tokens', 'cache_read_matched_tokens'];
const blank = () => ({ ...Object.fromEntries(TOTAL_FIELDS.map(key => [key, 0])), overflow: false });
const groupOf = request => request.started.attribution.purpose === 'reply' ? request.started.attribution.scene === 'bili_room' ? 'danmaku' : 'chat' : request.started.attribution.purpose;
export function usageFixtures(now = ANCHOR) {
  const rows = [];
  const add = ({ at, purpose = 'reply', scene = 'qq_group', input = 2400, output = 350, total, state = 'complete', window = 32000, reported = null, protocol = 'chat_completions', operation, id, node = 'local', outcome = 'success', omissions = [], provider = 'p1', model = 'deepseek-flash', stage = 'tool_continuation', batch = purpose === 'learning' ? 'example-learning-batch' : null }) => {
    const sequence = rows.length + 1;
    const source = `${node}:1:${id || sequence}`;
    const row = {
      attempt_id: source, node,
      started: {
        meter_boot: 1, sequence, started_at: at,
        attribution: { purpose, scene, scope_ref: scene === 'bili_room' ? 'example-room' : 'example-group', operation_id: operation || `example-operation-${sequence}`, origin_purpose: purpose, batch_id: batch, memory_domain_ref: ['bili_room', 'qq_group'].includes(scene) ? 'example-community' : null, binding_generation: 1, knowledge_scope: purpose === 'learning' ? 'global_topics' : 'community', stage },
        model: { provider_id: provider, model_id: model, protocol, context_window_tokens: window },
        context: {
          requested_output_tokens: 8192,
          request: { messages: 8, tool_definitions: 3, tool_results: 2, images: purpose === 'vision' ? 2 : 0, text_chars: 6200, complete: true },
          sources: [{ kind: 'persona_rules', chars: 1400, items: 1 }, { kind: 'history', chars: 2600, items: 4 }, { kind: 'current_input', chars: 700, items: 1 }, { kind: 'knowledge', chars: 900, items: 2 }, { kind: 'tool_definitions', chars: 600, items: 3 }],
          omissions, capture_state: protocol === 'typesafe' ? 'unsupported' : 'complete',
        },
      },
      finished_at: outcome ? at + 2 : null, elapsed_ms: outcome ? 1830 : null, outcome, http_status: outcome === 'success' ? 200 : null, reported_model: reported,
      usage: { input_tokens: input, output_tokens: output, total_tokens: total !== undefined ? total : input === null || output === null ? null : input + output, cache_read_tokens: input === null ? null : Math.floor(input * .4), cache_write_tokens: null, reasoning_tokens: output === null ? null : Math.floor(output * .2), state, total_source: input === null ? 'reported' : 'derived_from_reported', issues: [] },
    };
    rows.push(row);
    return row;
  };
  const categories = ['reply', 'reply', 'vision', 'memory', 'learning', 'judge', 'caption', 'probe', 'other'];
  for (let day = 0; day < 30; day++) {
    for (let category = 0; category < categories.length; category++) {
      for (let turn = 0; turn < 4; turn++) {
        const purpose = categories[category];
        const scene = category === 1 ? 'bili_room' : purpose === 'probe' ? 'admin' : purpose === 'learning' ? 'cross_channel' : turn === 1 ? 'bili_room' : turn === 2 ? 'qq_direct' : 'qq_group';
        add({ at: now - day * DAY - 1800 - category * 900 - turn * 70, purpose, scene, input: 600 + ((day * 63 + category * 570 + turn * 88) % 12000), output: purpose === 'judge' ? 32 : 200 + day * 19 + turn * 30, node: turn % 2 ? 'tokyo-1' : 'local', provider: turn % 2 ? 'p2' : 'p1', model: turn % 2 ? '示例模型-002-用于检验较长模型名称' : 'deepseek-flash', omissions: purpose === 'memory' ? [{ kind: 'transcript_lines', items: 12, chars: null }] : [] });
      }
    }
  }
  add({ at: now - 60, input: null, output: null, total: 2345, state: 'partial', id: '10001' });
  add({ at: now - 120, input: null, output: null, state: 'missing', outcome: 'timeout', id: '10002' });
  add({ at: now - 180, input: 0, output: 0, purpose: 'probe', scene: 'admin', id: '10003' });
  add({ at: now - 240, window: null, id: '10004' });
  add({ at: now - 300, reported: 'example-different-model', id: '10005' });
  add({ at: now - 360, input: null, output: null, protocol: 'typesafe', state: 'unsupported', purpose: 'judge', provider: '__judge__', model: 'example-judge-model', id: '10006' });
  add({ at: now - 420, input: 31000, id: '10007', omissions: [{ kind: 'knowledge_excerpt', chars: null, items: null }] });
  add({ at: now - 480, input: 6000, id: '10008', omissions: [{ kind: 'transcript_lines', items: 32, chars: 4600 }, { kind: 'knowledge_skipped', items: null, chars: null }] });
  add({ at: now - 510, purpose: 'image_plan', input: 1800, output: 260, operation: 'example-image-generation', id: '10030', stage: 'initial' });
  const generated = add({ at: now - 500, purpose: 'image_generation', input: null, output: null, window: 0,
    state: 'missing', protocol: 'images', model: 'fixture-image-model', operation: 'example-image-generation', id: '10031', stage: 'initial' });
  generated.started.context = { requested_output_tokens: null, request: { messages: 0, tool_definitions: 0, tool_results: 0, images: 0, text_chars: 0, complete: false },
    sources: [], omissions: [], capture_state: 'unsupported' };
  for (const [index, input] of [8000, 12000, 15000].entries()) add({ at: now - 900 + index * 60, input, operation: 'example-growth', id: `${10010 + index}`, omissions: [{ kind: 'alias_limit', items: 3, chars: null }] });
  add({at:LEARNING_USAGE_FIXTURE_AT+10,purpose:'learning',stage:'local_extract',input:8000,output:400,operation:'learning-local',batch:LEARNING_USAGE_FIXTURE_ID,id:'10020'});
  add({at:LEARNING_USAGE_FIXTURE_AT+3700,purpose:'vision',stage:'image_facts',input:2000,output:200,operation:'learning-review',batch:LEARNING_USAGE_FIXTURE_ID,id:'10021'});
  add({at:LEARNING_USAGE_FIXTURE_AT+5300,purpose:'learning',stage:'external_reconcile',input:12000,output:600,operation:'learning-review',batch:LEARNING_USAGE_FIXTURE_ID,id:'10022'});
  return rows.sort((first, second) => second.started.started_at - first.started.started_at || second.attempt_id.localeCompare(first.attempt_id));
}
export function usageTotals(rows) {
  const totals = blank();
  for (const row of rows) {
    const usage = row.usage;
    totals.attempts++;
    if (row.outcome === null) totals.pending_attempts++;
    else if (row.outcome !== 'success') totals.failed_attempts++;
    if (usage.total_tokens === null) totals.unknown_total_attempts++;
    else {
      totals.known_total_attempts++;
      totals.total_tokens += usage.total_tokens;
      totals.allocated_input_tokens += usage.input_tokens ?? 0;
      totals.allocated_output_tokens += usage.output_tokens ?? 0;
      totals.unallocated_tokens += usage.total_tokens - (usage.input_tokens ?? 0) - (usage.output_tokens ?? 0);
      if (usage.input_tokens !== null && usage.output_tokens !== null) totals.complete_split_attempts++;
    }
    for (const [field, known] of [['input_tokens', 'input_known_attempts'], ['output_tokens', 'output_known_attempts'], ['cache_write_tokens', 'cache_write_known_attempts'], ['reasoning_tokens', 'reasoning_known_attempts']]) {
      if (usage[field] !== null) { totals[field] += usage[field]; totals[known]++; }
    }
    if (usage.cache_read_tokens !== null) totals.cache_read_tokens += usage.cache_read_tokens;
    if (usage.input_tokens !== null && usage.cache_read_tokens !== null) {
      totals.cache_known_attempts++;
      totals.cache_input_tokens += usage.input_tokens;
      totals.cache_read_matched_tokens += usage.cache_read_tokens;
    }
  }
  return totals;
}
function groups(rows, dimension) {
  const grouped = new Map();
  for (const request of rows) {
    const key = dimension === 'purpose' ? groupOf(request) : dimension === 'scene' ? request.started.attribution.scene : JSON.stringify([request.started.model.provider_id, request.started.model.model_id]);
    if (!grouped.has(key)) grouped.set(key, []);
    grouped.get(key).push(request);
  }
  return [...grouped].map(([key, members]) => ({ key, provider_id: dimension === 'model' ? members[0].started.model.provider_id : null, model_id: dimension === 'model' ? members[0].started.model.model_id : null, totals: usageTotals(members) })).sort((first, second) => second.totals.total_tokens - first.totals.total_tokens);
}
export function usageRoute(path, params, mode, ok, now = ANCHOR) {
  if (!path.startsWith('/api/history/ai-usage')) return null;
  const query = { from: Number(params.get('from')) || now - 7 * DAY, to: Number(params.get('to')) || now, tz_offset_min: Number(params.get('tz_offset_min')) || 0, limit: Number(params.get('limit')) || 25 };
  for (const key of ['display_group', 'scene', 'provider_id', 'model_id', 'scope_ref', 'memory_domain_ref', 'operation_id', 'batch_id', 'id']) if (params.get(key)) query[key] = params.get(key);
  if (params.get('cursor')) {
    const [at, ...id] = params.get('cursor').split('~');
    query.cursor = [Number(at), id.join('~')];
  }
  const partial = mode === 'partial' || mode === 'clamped-partial';
  const scope = params.get('scope') || '';
  let rows = mode === 'empty' ? [] : usageFixtures(now).filter(row => row.started.started_at >= query.from && row.started.started_at < query.to && (!scope || scope === 'cluster' || row.node === scope));
  rows = rows.filter(row => (!query.display_group || groupOf(row) === query.display_group)
    && ['scene', 'scope_ref', 'memory_domain_ref', 'operation_id', 'batch_id'].every(key => !query[key] || query[key] === row.started.attribution[key])
    && ['provider_id', 'model_id'].every(key => !query[key] || query[key] === row.started.model[key]));
  const coverage = { recording_since: now - 30 * DAY, retained_from: now - 29 * DAY, pruned_before: now - 30 * DAY, loss_count: partial ? 3 : 0, loss_from: null, loss_to: null, interrupted_at: null, partial };
  const nodes = scope && scope !== 'cluster' ? [scope] : ['local', 'tokyo-1'];
  const common = { version: 1, node: scope || 'local', query, coverage, per_node: nodes.map(node => ({ node, coverage })), included_nodes: nodes, missing_nodes: partial && !scope ? [{ node_id: 'sg-3', reason: 'timeout' }] : [], partial };
  if (path.endsWith('/context')) {
    const request = rows.find(row => row.attempt_id === query.id) || null;
    const operation = request ? rows.filter(row => row.started.attribution.operation_id === request.started.attribution.operation_id).sort((first, second) => first.started.started_at - second.started.started_at || first.started.sequence - second.started.sequence || first.attempt_id.localeCompare(second.attempt_id)) : [];
    return [200, ok({ ...common, request, operation, more: false })];
  }
  if (path.endsWith('/requests')) {
    if (query.cursor) rows = rows.filter(row => row.started.started_at < query.cursor[0] || row.started.started_at === query.cursor[0] && row.attempt_id < query.cursor[1]);
    const items = rows.slice(0, query.limit);
    const more = rows.length > items.length;
    const last = items.at(-1);
    const blocked = partial && !scope;
    return [200, ok({ ...common, items, more, next_cursor: more && !blocked ? [last.started.started_at, last.attempt_id] : null, pagination_blocked: blocked })];
  }
  const step = query.to - query.from <= 2 * DAY ? 3600 : DAY;
  const offset = query.tz_offset_min * 60;
  const start = Math.floor((query.from + offset) / step) * step - offset;
  const buckets = [];
  for (let at = start; at < query.to; at += step) buckets.push({ at, totals: usageTotals(rows.filter(row => row.started.started_at >= at && row.started.started_at < at + step)) });
  const activityCount = field => new Set(rows.filter(row => row.started.attribution[field]).map(row => JSON.stringify([row.node, row.started.attribution[field]]))).size;
  return [200, ok({ ...common, step, totals: usageTotals(rows), buckets, purposes: groups(rows, 'purpose'), models: groups(rows, 'model'), scenes: groups(rows, 'scene'), groups_truncated: false, operation_count: activityCount('operation_id'), batch_count: activityCount('batch_id'), activity_count_basis: 'per_node', instrumented_purposes: ['reply', 'judge', 'memory', 'learning', 'vision', 'image_plan', 'image_generation', 'caption', 'probe', 'other'] })];
}
