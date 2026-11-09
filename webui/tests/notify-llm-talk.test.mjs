import test from 'node:test';
import assert from 'node:assert/strict';
import { installSharedFixture } from './shared-settings-fixture.mjs';
import { readFile } from 'node:fs/promises';
if (!globalThis.document) globalThis.document = { addEventListener() {} };
const { createLlmPanel } = await import('../src/js/notify-llm-forms.js');
const { IDS, llmElements, llmPatch, llmPatchMatches, llmView, validateLlmPatch,
  normalizeParticipation, participationPolicyLine } = await import('../src/js/notify-llm-view.js');

function descendants(root) {
  return root.children.flatMap(child => [child, ...descendants(child)]);
}
class FakeElement {
  constructor(tagName) {
    this.tagName = String(tagName).toUpperCase();
    this.children = [];
    this.listeners = new Map();
    this.dataset = {};
    this.attributes = {};
    this.className = '';
    this.id = '';
    this.value = '';
    this.hidden = false;
    this.disabled = false;
    this.selected = false;
    this.checked = false;
    this.files = null;
    this.type = '';
    this.title = '';
    this.placeholder = '';
    this._text = '';
  }

  set textContent(value) { this._text = String(value ?? ''); this.children = []; }
  get textContent() { return this._text + this.children.map(child => child.textContent).join(''); }

  get firstChild() { return this.children[0] || null; }
  get lastChild() { return this.children[this.children.length - 1] || null; }

  append(...nodes) {
    for (const node of nodes) {
      if (typeof node === 'string') { this._text += node; continue; }
      if (node) this.children.push(node);
    }
  }

  appendChild(node) { this.children.push(node); return node; }

  replaceChildren(...nodes) { this.children = []; this._text = ''; this.append(...nodes); }

  remove() {
    const parent = this.parentNode;
    if (parent) parent.children = parent.children.filter(child => child !== this);
  }

  setAttribute(name, value) { this.attributes[name] = String(value); }
  getAttribute(name) { return this.attributes[name]; }
  removeAttribute(name) { delete this.attributes[name]; }

  addEventListener(type, listener) { this.listeners.set(type, listener); }
  removeEventListener(type) { this.listeners.delete(type); }
  dispatch(type) { return this.listeners.get(type)?.(); }
  click() { return this.dispatch('click'); }
  focus() {}
  select() {}
  querySelector(selector) {
    for (const child of this.children) {
      if (child.tagName?.toLowerCase() === selector) return child;
      const found = child.querySelector?.(selector);
      if (found) return found;
    }
    return null;
  }
  closest(selector) {
    if (selector.startsWith('.') && this.className.split(/\s+/).includes(selector.slice(1))) return this;
    return this.parentNode?.closest?.(selector) || null;
  }
}

function makeDocument() {
  const nodes = new Map();
  const doc = {
    body: new FakeElement('body'),
    createElement: tag => new FakeElement(tag),
    createTextNode: text => Object.assign(new FakeElement('#text'), { _text: String(text) }),
    getElementById: id => nodes.get(id) || [...nodes.values()].flatMap(root => descendants(root)).find(el => el.id === id) || null,
    addEventListener() {},
    removeEventListener() {},
  };
  for (const id of Object.values(IDS)) {
    if (!id) continue;
    const element = new FakeElement('div');
    element.id = id;
    element.parentNode = doc.body;
    nodes.set(id, element);
  }
  doc.body.closest = () => null;
  return doc;
}


function data(config = {}, revision = 11) {
  return { revision, secret_revision: 4, config: { llm: {
    enabled: true, auto: true, talk: 50, reply_tasks_per_hour: null, post_bot_judge_secs: 120,
    decide: { enabled: true, model: 'judge', endpoint: 'https://example.invalid/v1', per_hour: 42, hourly_limit_enabled: true },
    ...config,
  } } };
}
function response(status, body) {
  return { status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body) };
}
async function withPanel(run, options = {}) {
  const previous = { document: globalThis.document, fetch: globalThis.fetch, window: globalThis.window };
  const doc = makeDocument();
  let persisted = data(options.config);
  const calls = [];
  globalThis.document = doc;
  globalThis.window = { confirm: () => true };
  globalThis.fetch = async (url, request) => {
    const body = JSON.parse(request.body);
    calls.push({ url: String(url), body });
    if (options.conflict && calls.length === 1) {
      persisted = data(options.config, 20);
      return response(409, { success: false, data: { code: 'revision_conflict', current_revision: 20 } });
    }
    persisted = data({ ...persisted.config.llm, ...body.config.llm }, persisted.revision + 1);
    return response(200, { success: true, data: persisted });
  };
  const panel = createLlmPanel({ onReload: async () => panel.update(persisted) });
  installSharedFixture(panel);
  panel.wire();
  panel.status({ openid_writer: { node_id: 'local', is_local: true } });
  panel.update(persisted);
  try { await run({ panel, doc, els: llmElements(doc), calls }); }
  finally { Object.assign(globalThis, previous); }
}

test('slider and exact number share a draft; master off preserves it and optional limits stay independent', async () => {
  await withPanel(async ({ doc, els, panel }) => {
    assert.equal(els.talkRange.value, '50');
    assert.equal(els.talkValue.value, '50');
    els.talkRange.value = '73';
    await els.talkRange.dispatch('input');
    assert.equal(els.talkValue.value, '73');
    els.talkValue.value = '0';
    await els.talkValue.dispatch('input');
    assert.equal(els.talkRange.value, '0');
    assert.match(els.talkHelp.textContent, /不主动插话.*仍由 Jev/);
    const auto = doc.getElementById('notify-llm-switch-auto');
    auto.checked = false;
    await auto.dispatch('change');
    assert.equal(els.talkRange.disabled, true);
    assert.equal(els.talkValue.value, '0');
    assert.equal(els.replyLimitEnabled.disabled, false, 'task cap also applies to explicit mentions');
    assert.match(els.talkHelp.textContent, /只回应 @ 和引用.*会保留/);
    auto.checked = true;
    await auto.dispatch('change');
    assert.equal(els.talkValue.disabled, false);
    assert.equal(els.talkValue.value, '0');
    els.decideEnabled.checked = false;
    await els.decideEnabled.dispatch('change');
    assert.equal(els.talkJudgeNote.hidden, false);
    assert.match(els.talkHelp.textContent, /启用接话判定/);
    assert.equal(panel.state.dirty, true);
  });
});

test('numeric willingness, continuation seconds and optional task starts save and read back canonically', async () => {
  await withPanel(async ({ els, calls }) => {
    els.talkValue.value = '37';
    await els.talkValue.dispatch('input');
    els.postBotSeconds.value = '180';
    await els.postBotSeconds.dispatch('input');
    assert.equal(els.replyLimit.disabled, true);
    els.replyLimitEnabled.checked = true;
    await els.replyLimitEnabled.dispatch('change');
    els.replyLimit.value = '123';
    await els.replyLimit.dispatch('input');
    els.replyLimitEnabled.checked = false;
    await els.replyLimitEnabled.dispatch('change');
    assert.equal(els.replyLimit.value, '123');
    assert.equal(els.replyLimit.disabled, true);
    els.replyLimitEnabled.checked = true;
    await els.replyLimitEnabled.dispatch('change');
    await els.saveConfig.click();
    assert.equal(calls[0].body.config.llm.talk, 37);
    assert.equal(calls[0].body.config.llm.reply_tasks_per_hour, 123);
    assert.equal(calls[0].body.config.llm.post_bot_judge_secs, 180);
    assert.equal(els.talkValue.value, '37');
    assert.equal(els.postBotSeconds.value, '180');
    assert.equal(els.replyLimit.value, '123');
    els.replyLimitEnabled.checked = false;
    await els.replyLimitEnabled.dispatch('change');
    await els.saveConfig.click();
    assert.equal(calls[1].body.config.llm.reply_tasks_per_hour, null);
  });
});

test('invalid numbers preserve the draft and never start a save', async () => {
  await withPanel(async ({ els, calls }) => {
    for (const value of ['', '-1', '101', '2.5']) {
      els.talkValue.value = value;
      await els.talkValue.dispatch('input');
      await els.saveConfig.click();
      assert.equal(els.talkValue.value, value);
      assert.match(els.configError.textContent, /0–100/);
    }
    assert.equal(calls.length, 0);
  });
});

test('revision conflicts retain all participation fields, refresh the baseline, and permit explicit retry', async () => {
  await withPanel(async ({ els, doc, calls, panel }) => {
    els.talkValue.value = '81';
    await els.talkValue.dispatch('input');
    els.postBotSeconds.value = '240';
    els.replyLimitEnabled.checked = true;
    await els.replyLimitEnabled.dispatch('change');
    els.replyLimit.value = '222';
    els.aliases.value = '新称呼';
    await els.aliases.dispatch('input');
    await els.saveConfig.click();
    assert.equal(els.talkValue.value, '81');
    assert.equal(els.talkRange.value, '81');
    assert.equal(els.postBotSeconds.value, '240');
    assert.equal(els.replyLimitEnabled.checked, true);
    assert.equal(els.replyLimit.value, '222');
    assert.equal(els.aliases.value, '新称呼');
    assert.equal(doc.getElementById('notify-llm-switch-auto').checked, true);
    assert.equal(panel.state.dirty, true);
    assert.match(els.configError.textContent, /草稿已保留/);
    await els.saveConfig.click();
    assert.equal(calls[1].body.expected_revision, 20);
    assert.equal(calls[1].body.config.llm.talk, 81);
    assert.equal(calls[1].body.config.llm.reply_tasks_per_hour, 222);
  }, { conflict: true });
});

test('optional limits and follow-up windows validate and compare on readback', () => {
  assert.equal(llmView(data()).replyTasksPerHour, null);
  const patch = llmPatch({ talk: 0, replyTasksPerHour: null, postBotJudgeSecs: 120 });
  assert.equal(llmPatchMatches(patch, patch), true);
  assert.equal(llmPatchMatches(patch, { ...patch, post_bot_judge_secs: 180 }), false);
  assert.equal(llmPatchMatches(patch, { ...patch, reply_tasks_per_hour: 60 }), false);
  for (const value of ['', 0, 601, 1.5]) assert.match(validateLlmPatch(llmPatch({ replyTasksPerHour: value }))[0], /1–600/);
  for (const value of ['', 0, 301, 60.5]) assert.match(validateLlmPatch(llmPatch({ postBotJudgeSecs: value }))[0], /60–300/);
});

test('decision diagnostics retain only typed purpose and explain density and original recovery time', () => {
  const view = normalizeParticipation({ now: 100, decisions: [{ local_id: 1, purpose: 'interjection', willingness: 47,
    density_suppressed: true, next_at: 820, reason: 'judge_hourly', reason_zh: '判定次数已用完', outcome: 'judge_hourly' }] });
  assert.equal(view.decisions[0].purpose, 'interjection');
  assert.match(participationPolicyLine(view.decisions[0], view.now), /插话意愿 47.*群消息或近期回复较密.*12 分钟后恢复/);
  const invalid = normalizeParticipation({ decisions: [{ local_id: 1, purpose: 'raw-id-canary', willingness: 101,
    next_at: 'bad', reason: 'unknown' }] }).decisions[0];
  assert.equal(participationPolicyLine(invalid, 100), '');
  assert.equal(invalid.purpose, null);
  const conversation = participationPolicyLine({ purpose: 'conversation', judged: true, willingness: 0, density_suppressed: true }, 100);
  assert.equal(conversation, '对机器人说话');
  const busyRoom = normalizeParticipation({ decisions: [{ local_id: 1, willingness: 0,
    density_suppressed: true, outcome: 'sampled_out', reason: 'sampled_out' }] }).decisions[0];
  assert.equal(busyRoom.purpose, null);
  assert.equal(participationPolicyLine(busyRoom), '插话意愿 0 · 群消息或近期回复较密，插话机会降低');
});

test('conversation purpose never claims judgement or delivery passed after a no-answer or later refusal', () => {
  for (const [reason, reasonZh, judged] of [
    ['judge_no', '判定不接', true],
    ['budget_hourly', '回话任务启动次数已用完', true],
    ['send_failed', '发送失败', true],
    ['budget_soon', '回话任务启动过于频繁', false],
  ]) {
    const [row] = normalizeParticipation({ decisions: [{
      local_id: 1, purpose: 'conversation', intent: 'asking_the_bot', judged,
      probability: 300, outcome: reason, reason, reason_zh: reasonZh,
    }] }).decisions;
    assert.equal(participationPolicyLine(row), '对机器人说话');
    assert.equal(row.why, reasonZh, 'preserve the actual refusal separately from recipient purpose');
    assert.equal(row.sent, false);
    assert.equal(row.send_label, '未发');
  }
});

test('continuous controls use native range/number semantics and advanced limits are initially collapsed', async () => {
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  assert.match(html, /type="range" id="notify-llm-talk-range" min="0" max="100" step="1"/);
  assert.match(html, /type="number" id="notify-llm-talk-value" min="0" max="100" step="1"/);
  assert.doesNotMatch(html, /name="notify-llm-talk"|notify-llm-talk-(quiet|normal|chatty)/);
  const advanced = html.match(/<details\b[^>]*\bid="notify-llm-talk-advanced"[^>]*>/)?.[0];
  assert.ok(advanced, 'advanced limits remain a native disclosure');
  assert.doesNotMatch(advanced, /\sopen(?:\s|=|>)/, 'advanced limits start collapsed');
  assert.match(html, /一次任务可能调用多次模型或工具/);
});
