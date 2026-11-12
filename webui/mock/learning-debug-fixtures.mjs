export const DEBUG_BATCH = 'lb_debug_window';
export const EXTRACT_BATCH = 'lb_debug_extracting';
export const CONFLICT_BATCH = 'lb_debug_conflict';
export const PENDING_BATCH = 'lb_debug_pending';
export const UNAVAILABLE_BATCH = 'lb_debug_unavailable';
export const MISMATCH_BATCH = 'lb_debug_mismatch';
export const MISMATCH_USAGE = 'lb_debug_canonical_other';

const AT = 1794330000;
const usage = (processed) => ({
  received: 20, retained: 20, ...(processed == null ? {} : { processed }),
  lost: 0, model_attempts: 1, search_requests: 0, page_requests: 0, cache_hits: 0,
});
const completed = (id, usage_batch_id, finished_at, processed = 18) => ({
  id, usage_batch_id, at: AT, finished_at, usage: usage(processed), usage_complete: true, results: [],
});

export function createLearningDebugFixture() {
  let active = false;
  let discarded = false;
  const zeroWindow = writer => ({
    id: DEBUG_BATCH, availability: discarded ? 'discarded' : 'available', execution_node: writer,
    server_node: writer, revision: 1, expires_at: Math.floor(Date.now() / 1000) + 86400,
    outcome: 'zero', capture_limited: false, omitted_rows: 0,
    counts: { received: 6, retained: 6, suffix: 6, eligible: 6, prepared: 6, selected: 3,
      request_chars: 2371, raw_proposals: 0, accepted_proposals: 0, filtered_proposals: 0 },
    rows: discarded ? [] : ['蓝火糖是本次活动周末集合的代号。', '这个代号只用于本次活动。', '平日也适用吗？',
      '纠正：只限本次周末，平日不适用。', '明白，是本次活动。', '谢谢说明。'].map((text, index) => ({
      label: `m${index + 1}`, speaker: `speaker${index % 2 + 1}`, at: AT + index,
      text, stage: index < 3 ? 'fit_omitted' : 'selected', selected: index >= 3,
    })),
  });
  const extracting = (id, writer) => ({
    id, availability: 'available', execution_node: writer, server_node: writer, revision: 1,
    expires_at: Math.floor(Date.now() / 1000) + 86400,
    outcome: 'extracting', capture_limited: false, omitted_rows: 0,
    counts: { received: 20, retained: 20, selected: 18, request_chars: 3983 },
    rows: [],
  });
  const debugIdFor = data => {
    const change = data?.change?.id;
    const entry = data?.entry?.id;
    if (change === 'lc_alias_local' || entry === 'le_alias_local') return EXTRACT_BATCH;
    if (change === 'lc_episode' || entry === 'le_episode') return CONFLICT_BATCH;
    if (change === 'lc_member_note' || entry === 'le_member_note') return MISMATCH_BATCH;
    return DEBUG_BATCH;
  };
  return {
    control(enabled) { active = enabled; discarded = false; },
    route(operation, payload, writer) {
      if (!active || !['learning_debug', 'learning_debug_discard'].includes(operation)) return null;
      if (operation === 'learning_debug_discard') {
        if (payload.id !== DEBUG_BATCH) return [200, { success: true, data: { id: payload.id, availability: 'not_recorded', server_node: writer, rows: [] } }];
        if (payload.execution_node !== writer || payload.revision !== 1) return [409, { success: false, message: '临时输入版本已变化' }];
        discarded = true;
        return [200, { success: true, data: zeroWindow(writer) }];
      }
      if (payload.id === DEBUG_BATCH) return [200, { success: true, data: zeroWindow(writer) }];
      if ([EXTRACT_BATCH, CONFLICT_BATCH, PENDING_BATCH, MISMATCH_BATCH].includes(payload.id)) {
        return [200, { success: true, data: extracting(payload.id, writer) }];
      }
      return [200, { success: true, data: { id: payload.id, availability: 'not_recorded', server_node: writer, rows: [] } }];
    },
    overlay(operation, response) {
      if (!active || !response?.[1]?.success) return response;
      const data = response[1].data;
      if (operation === 'learning_list') {
        data.batches.unshift(
          { id: DEBUG_BATCH, usage_batch_id: DEBUG_BATCH, at: AT, finished_at: AT + 20,
            usage: { received: 6, retained: 6, processed: 3, lost: 0, model_attempts: 1, search_requests: 0, page_requests: 0, cache_hits: 0 },
            usage_complete: true, results: [] },
          completed('lb_extract_local', EXTRACT_BATCH, AT + 100),
          completed('lb_extract_review', EXTRACT_BATCH, AT + 100),
          completed('lb_conflict_local', CONFLICT_BATCH, AT + 200),
          completed('lb_conflict_review', CONFLICT_BATCH, AT + 201),
          { id: 'lb_pending_row', usage_batch_id: PENDING_BATCH, at: AT, finished_at: null, usage: usage(null), usage_complete: false, results: [] },
          completed('lb_unavailable_row', UNAVAILABLE_BATCH, AT + 300),
          completed(MISMATCH_BATCH, MISMATCH_USAGE, AT + 400),
        );
      }
      if (['learning_detail', 'learning_entry'].includes(operation)) data.debug_batch_id = debugIdFor(data);
      return response;
    },
  };
}
