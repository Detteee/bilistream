// 接话闸门五段过程 — Owner chrome helpers (zero policy change).

export const GATE_PROCESS_STAGES = [
  { id: 'hard', title: '消息检查' },
  { id: 'wake', title: '接话条件' },
  { id: 'rate', title: '话量预算' },
  { id: 'jev', title: 'Jev判断' },
  { id: 'reply', title: '回复与发送' },
];

const ACTIVE_COPY = {
  hard: { checking: '检查中…' },
  wake: { checking: '抽样中…' },
  rate: { checking: '核对预算…' },
  jev: { judging: '正在读空气…', checking: '正在读空气…' },
  reply: {
    generating: '生成中…',
    sending: '发送中…',
    checking: '处理中…',
  },
};

const PASSED_COPY = {
  hard: '群助手已启用',
  wake: '本句已抽中',
  rate: '还有回复余量',
  jev: '决定接话',
  reply: '已发送',
};

const LIVE_TITLE = {
  checking: { title: '正在检查', detail: '消息仍在闸门前段' },
  judging: { title: '正在判断要不要接话', detail: '普通群聊 · 已通过话量检查' },
  generating: { title: '正在生成回复', detail: '已决定接话' },
  sending: { title: '正在发送回复', detail: '生成完成' },
  terminal_sent: { title: '这一句已经发出', detail: '' },
  terminal_quiet: { title: '这次保持安静', detail: '停在对应步骤' },
  terminal_failed: { title: '回复已生成，发送失败', detail: '未计入成功回复' },
  legacy: { title: '处理中', detail: '等待同步' },
};

/** Map path status + activity → Owner node state. */
export function gateNodeState(step, activity, outcome) {
  const status = String(step?.status || 'pending');
  if (status === 'skipped') return 'bypass';
  if (status === 'failed') {
    // Send failure is「失败」; other drops stop on this step (quiet).
    if (String(outcome) === 'failed' || String(outcome).includes('send')) return 'error';
    return 'stop';
  }
  if (status === 'active') return 'active';
  if (status === 'passed') return 'done';
  return 'pending';
}

export function gateNodeDetail(stageId, state, activity) {
  if (state === 'bypass') return '免判';
  if (state === 'pending') return '尚未到达';
  if (state === 'error') return '失败';
  if (state === 'stop') return '停在此';
  if (state === 'active') {
    const map = ACTIVE_COPY[stageId] || {};
    return map[activity] || map.checking || '进行中…';
  }
  if (state === 'done') return PASSED_COPY[stageId] || '已通过';
  return '尚未到达';
}

export function gateLiveCopy(decision) {
  const row = decision && typeof decision === 'object' ? decision : {};
  if (!row.stage) return LIVE_TITLE.legacy;
  const activity = String(row.activity || '');
  const outcome = String(row.outcome || '');
  if (activity === 'terminal' || activity === '') {
    if (outcome === 'sent' || row.sent) return LIVE_TITLE.terminal_sent;
    if (outcome === 'failed' || row.reason === 'send_fail') return LIVE_TITLE.terminal_failed;
    return {
      ...LIVE_TITLE.terminal_quiet,
      detail: row.reason_zh || row.why || LIVE_TITLE.terminal_quiet.detail,
    };
  }
  if (activity === 'judging') return LIVE_TITLE.judging;
  if (activity === 'generating') return LIVE_TITLE.generating;
  if (activity === 'sending') return LIVE_TITLE.sending;
  if (activity === 'checking') {
    return {
      title: LIVE_TITLE.checking.title,
      detail: GATE_PROCESS_STAGES.find(s => s.id === row.stage)?.title || LIVE_TITLE.checking.detail,
    };
  }
  return LIVE_TITLE.legacy;
}

/**
 * Elapsed seconds only after a real stage_started_at (unix seconds).
 * Returns null when missing — caller must not invent a countdown.
 */
export function gateElapsedSeconds(decision, nowSec) {
  const started = Number(decision?.stage_started_at);
  if (!Number.isFinite(started) || started <= 0) return null;
  const now = Number.isFinite(nowSec) ? nowSec : Math.floor(Date.now() / 1000);
  return Math.max(0, now - started);
}

export function formatGateElapsed(seconds) {
  if (seconds == null) return '';
  const s = Math.max(0, Math.floor(seconds));
  if (s < 60) return `${s} 秒`;
  const m = Math.floor(s / 60);
  const rem = s % 60;
  return `${m} 分 ${rem} 秒`;
}

/** Pick the live decision for a group: prefer pending, else newest. */
export function pickGateDecision(decisions, localId) {
  const rows = Array.isArray(decisions) ? decisions : [];
  const scoped = localId == null || localId === ''
    ? rows
    : rows.filter(row => String(row.local_id) === String(localId));
  if (!scoped.length) return null;
  const pending = scoped.find(row => row.pending || row.outcome === 'pending');
  if (pending) return pending;
  return [...scoped].sort((a, b) => (Number(b.at) || 0) - (Number(a.at) || 0))[0] || null;
}

export function normalizeGateProcessFields(row) {
  const base = row && typeof row === 'object' ? row : {};
  const stage = base.stage == null || base.stage === '' ? null : String(base.stage);
  const activity = base.activity == null || base.activity === '' ? null : String(base.activity);
  const path = Array.isArray(base.path)
    ? base.path.map(step => ({
      stage: String(step?.stage || ''),
      status: String(step?.status || 'pending'),
    })).filter(step => step.stage)
    : null;
  return {
    trace_id: base.trace_id == null || base.trace_id === '' ? null : String(base.trace_id),
    revision: base.revision == null ? null : Number(base.revision),
    stage,
    activity,
    path,
    stage_started_at: base.stage_started_at == null ? null : Number(base.stage_started_at),
    updated_at: base.updated_at == null ? null : Number(base.updated_at),
    finished_at: base.finished_at == null ? null : Number(base.finished_at),
  };
}
