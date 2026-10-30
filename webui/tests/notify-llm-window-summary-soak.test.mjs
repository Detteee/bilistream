// 窗口摘要实验性 soak：copy + memory_summary_stats parse + badge render (D3 light).
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

if (!globalThis.document) globalThis.document = { addEventListener() {} };

const {
  IDS,
  LLM_MEMORY_WINDOW_SUMMARY_LABEL,
  LLM_MEMORY_WINDOW_SUMMARY_HELP,
  MEMORY_SUMMARY_REASON_KEYS,
  normalizeMemorySummaryStats,
  memorySummarySoakLine,
  memorySummaryReasonTitle,
  memoryKnobsPatch,
  llmView,
} = await import('../src/js/notify-llm-view.js');

const { renderMemoryKnobsInto } = await import('../src/js/notify-llm-cards.js');

const rootDir = join(dirname(fileURLToPath(import.meta.url)), '..');

class FakeElement {
  constructor(tagName = 'div') {
    this.tagName = String(tagName).toUpperCase();
    this.children = [];
    this.dataset = {};
    this.attributes = {};
    this.className = '';
    this.id = '';
    this.hidden = false;
    this.disabled = false;
    this.checked = false;
    this.value = '';
    this._text = '';
  }
  set textContent(value) { this._text = String(value ?? ''); this.children = []; }
  get textContent() { return this._text + this.children.map(child => child.textContent).join(''); }
  append(...nodes) {
    for (const node of nodes) {
      if (!node || typeof node === 'string') continue;
      node.parentNode = this;
      this.children.push(node);
    }
  }
  appendChild(node) { node.parentNode = this; this.children.push(node); return node; }
  replaceChildren(...nodes) { this.children = []; this._text = ''; this.append(...nodes); }
  setAttribute(name, value) { this.attributes[name] = String(value); }
  addEventListener() {}
}

function makeEls() {
  const mk = (id, tag = 'div') => {
    const el = new FakeElement(tag);
    el.id = id;
    return el;
  };
  return {
    memoryLayers: mk(IDS.memoryLayers, 'ol'),
    memoryShortTurns: mk(IDS.memoryShortTurns, 'input'),
    memoryShortChars: mk(IDS.memoryShortChars, 'input'),
    memoryIdleSecs: mk(IDS.memoryIdleSecs, 'input'),
    memoryImportance: mk(IDS.memoryImportance, 'input'),
    memoryFreshHalfDays: mk(IDS.memoryFreshHalfDays, 'input'),
    memoryEpisodesPerGroup: mk(IDS.memoryEpisodesPerGroup, 'input'),
    memoryEpisodesTotal: mk(IDS.memoryEpisodesTotal, 'input'),
    memoryWindowSummary: mk(IDS.memoryWindowSummary, 'input'),
    memoryWindowSummaryLabel: mk(IDS.memoryWindowSummaryLabel, 'span'),
    memoryWindowSummaryHelp: mk(IDS.memoryWindowSummaryHelp, 'small'),
    memorySummaryProvider: mk(IDS.memorySummaryProvider, 'input'),
    memorySummarySoak: mk(IDS.memorySummarySoak, 'div'),
    memorySummaryOk: mk(IDS.memorySummaryOk, 'span'),
    memorySummaryFail: mk(IDS.memorySummaryFail, 'span'),
    memorySummarySkipped: mk(IDS.memorySummarySkipped, 'span'),
    memorySummarySoakSince: mk(IDS.memorySummarySoakSince, 'small'),
    memoryExtract: mk(IDS.memoryExtract, 'input'),
    memoryExtractEveryK: mk(IDS.memoryExtractEveryK, 'input'),
    memoryExtractMaxFacts: mk(IDS.memoryExtractMaxFacts, 'input'),
    memoryKnobsHelp: mk(IDS.memoryKnobsHelp, 'p'),
  };
}

test('experimental window-summary copy keeps 实验性·默认关 and Memory≠RoomLog', () => {
  assert.match(LLM_MEMORY_WINDOW_SUMMARY_LABEL, /实验性/);
  assert.match(LLM_MEMORY_WINDOW_SUMMARY_LABEL, /默认关/);
  assert.match(LLM_MEMORY_WINDOW_SUMMARY_LABEL, /Memory ring/);
  assert.match(LLM_MEMORY_WINDOW_SUMMARY_HELP, /显式打开/);
  assert.match(LLM_MEMORY_WINDOW_SUMMARY_HELP, /RoomLog/);
  assert.match(LLM_MEMORY_WINDOW_SUMMARY_HELP, /不挡接话|不挡/);
  assert.match(LLM_MEMORY_WINDOW_SUMMARY_HELP, /soak|计数/);
  assert.doesNotMatch(LLM_MEMORY_WINDOW_SUMMARY_LABEL, /RoomLog 是短/);
});

test('normalizeMemorySummaryStats always fills ok/fail/skipped + by_reason whitelist', () => {
  const empty = normalizeMemorySummaryStats(null);
  assert.equal(empty.ok, 0);
  assert.equal(empty.fail, 0);
  assert.equal(empty.skipped, 0);
  assert.equal(empty.since_boot_unix, 0);
  assert.deepEqual(Object.keys(empty.by_reason), [...MEMORY_SUMMARY_REASON_KEYS]);
  for (const key of MEMORY_SUMMARY_REASON_KEYS) assert.equal(empty.by_reason[key], 0);

  const full = normalizeMemorySummaryStats({
    ok: 12,
    fail: 3,
    skipped: 7,
    by_reason: { no_route: 1, empty_or_rejected: 2, store: 0, relay: 'x', timeout: 4, extra: 99 },
    since_boot_unix: 1730000000.9,
  });
  assert.equal(full.ok, 12);
  assert.equal(full.fail, 3);
  assert.equal(full.skipped, 7);
  assert.equal(full.since_boot_unix, 1730000000);
  assert.equal(full.by_reason.no_route, 1);
  assert.equal(full.by_reason.empty_or_rejected, 2);
  assert.equal(full.by_reason.store, 0);
  assert.equal(full.by_reason.relay, 0); // non-int → fallback 0
  assert.equal(full.by_reason.timeout, 4);
  assert.equal(full.by_reason.extra, undefined);

  assert.equal(memorySummarySoakLine(full), '摘要 soak：成功 12 · 失败 3 · 跳过 7');
  assert.match(memorySummaryReasonTitle(full), /失败明细/);
  assert.match(memorySummaryReasonTitle(full), /无路由 1/);
  assert.match(memorySummaryReasonTitle(full), /超时 4/);
  assert.equal(memorySummaryReasonTitle(empty), '');
});

test('llmView reads llm.memory_summary_stats (always present shape)', () => {
  const missing = llmView({
    revision: 1,
    config: { llm: { enabled: true, providers: [] } },
    llm: { enabled: true },
  });
  assert.equal(missing.ready, true);
  assert.equal(missing.memorySummaryStats.ok, 0);
  assert.equal(missing.memorySummaryStats.skipped, 0);
  assert.deepEqual(Object.keys(missing.memorySummaryStats.by_reason), [...MEMORY_SUMMARY_REASON_KEYS]);

  const view = llmView({
    revision: 2,
    config: { llm: { enabled: true, providers: [] } },
    llm: {
      enabled: true,
      memory_summary_stats: {
        ok: 4,
        fail: 1,
        skipped: 2,
        by_reason: { no_route: 0, empty_or_rejected: 1, store: 0, relay: 0, timeout: 0 },
        since_boot_unix: 1700000000,
      },
    },
  });
  assert.equal(view.memorySummaryStats.ok, 4);
  assert.equal(view.memorySummaryStats.fail, 1);
  assert.equal(view.memorySummaryStats.skipped, 2);
  assert.equal(view.memorySummaryStats.by_reason.empty_or_rejected, 1);
  assert.equal(view.memorySummaryStats.since_boot_unix, 1700000000);
});

test('renderMemoryKnobsInto paints label/help and soak badges', () => {
  const doc = {
    createElement: (tag) => new FakeElement(tag),
  };
  const els = makeEls();
  renderMemoryKnobsInto(doc, els, {
    ready: true,
    memoryKnobs: { window_summary: { enabled: true, summary_provider_id: 'cheap' } },
    memorySummaryStats: {
      ok: 9,
      fail: 2,
      skipped: 5,
      by_reason: { timeout: 2 },
      since_boot_unix: 1700000001,
    },
  });
  assert.equal(els.memoryWindowSummaryLabel.textContent, LLM_MEMORY_WINDOW_SUMMARY_LABEL);
  assert.equal(els.memoryWindowSummaryHelp.textContent, LLM_MEMORY_WINDOW_SUMMARY_HELP);
  assert.equal(els.memorySummaryOk.textContent, '成功 9');
  assert.equal(els.memorySummaryFail.textContent, '失败 2');
  assert.equal(els.memorySummarySkipped.textContent, '跳过 5');
  assert.equal(els.memorySummarySoak.dataset.ok, '9');
  assert.equal(els.memorySummarySoak.dataset.fail, '2');
  assert.equal(els.memorySummarySoak.dataset.skipped, '5');
  assert.match(els.memorySummarySoak.attributes.title || '', /超时 2|失败明细/);
  assert.match(els.memorySummarySoakSince.textContent, /重启清零/);
  assert.equal(els.memoryWindowSummary.checked, true);
});

test('记忆层 HTML: experimental label, help, soak ids; no timeout_secs control', () => {
  const html = readFileSync(join(rootDir, 'src/index.html'), 'utf8');
  assert.match(html, /id="notify-llm-memory-window-summary"/);
  assert.match(html, /id="notify-llm-memory-window-summary-label"/);
  assert.match(html, /id="notify-llm-memory-window-summary-help"/);
  assert.match(html, /id="notify-llm-memory-summary-soak"/);
  assert.match(html, /id="notify-llm-memory-summary-ok"/);
  assert.match(html, /id="notify-llm-memory-summary-fail"/);
  assert.match(html, /id="notify-llm-memory-summary-skipped"/);
  assert.match(html, /实验性\s*·\s*默认关/);
  assert.match(html, /社交 RoomLog 不做摘要/);
  assert.match(html, /摘要 soak/);
  assert.doesNotMatch(html, /id="notify-llm-memory-summary-timeout"/);
  assert.doesNotMatch(html, /timeout_secs/);
});

test('memory knobs form patch still omits forcing a blank timeout onto save path', () => {
  // Form-shaped input (as readMemoryKnobsForm): no timeout_secs field.
  const form = {
    short_turns: '6',
    short_chars: '4096',
    idle_secs: '1800',
    importance_default: '3',
    fresh_half_days: '14',
    episodes_per_group: '40',
    episodes_total: '200',
    window_summary: { enabled: true, summary_provider_id: 'cheap' },
    extract: { enabled: false, every_k: '10', max_facts: '3' },
  };
  const fallback = {
    window_summary: { enabled: false, summary_provider_id: '', timeout_secs: 15 },
  };
  const patch = memoryKnobsPatch(form, fallback);
  // Preserves stored timeout from fallback rather than inventing a new knob default blindly.
  assert.equal(patch.window_summary.timeout_secs, 15);
  assert.equal(patch.window_summary.enabled, true);
  assert.equal(patch.window_summary.summary_provider_id, 'cheap');
});
