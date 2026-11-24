// 接话判定：纯函数、渲染、三态密钥、脏标记、错误映射与页面骨架。
import test from 'node:test';
import assert from 'node:assert/strict';
import { installSharedFixture } from './shared-settings-fixture.mjs';
import { readFile } from 'node:fs/promises';

// dom.js / dialog.js 在模块加载时就挂 document 监听，所以先给个空壳再动态 import。
if (!globalThis.document) globalThis.document = { addEventListener() {} };

const { createLlmPanel, decideTestErrorHint } = await import('../src/js/notify-llm-forms.js');
const {
  IDS,
  LLM_DECIDE_PATH,
  clampDecideConfidence,
  clampDecidePerHour,
  decideDirty,
  decideErrorMessage,
  decideFromResponse,
  decideFromView,
  decidePatch,
  decidePercent,
  llmElements,
  llmView,
  localTestStatus,
  normalizeDecide,
} = await import('../src/js/notify-llm-view.js');

// ---------- 够用的假 DOM（仓库测试的惯例：每个测试文件自带一份） ----------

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
    getElementById: id => nodes.get(id) || null,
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

function jsonResponse(status, payload) {
  return { status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(payload) };
}

// ---------- 数据与面板 ----------

const DECIDE = {
  enabled: true,
  endpoint: 'https://judge.example/v1',
  model: 'judge-1',
  confidence_permille: 835,
  per_hour: 42,
  hourly_limit_enabled: true,
      style: 'chat',
  key_set: true,
};

function notifyData(decide = DECIDE, options = {}) {
  const { key_set, ...snapshot } = decide;
  const data = {
    revision: 11,
    secret_revision: 4,
    // 真实 GET 的 config 快照没有 key_set，回读视图 llm.decide 才有。
    config: { llm: { enabled: true, decide: snapshot } },
    llm: { decide },
  };
  // 默认带上与回读视图一致的本机测试快照，避免把「本机可写」误当成「本机可测」。
  if (options.omitLocalProbe) return data;
  if (Object.hasOwn(options, 'localProbe')) {
    if (options.localProbe != null) data.local_probe = options.localProbe;
    return data;
  }
  data.local_probe = { providers: [], search: null, decide };
  return data;
}

function decideResponse(body, previous) {
  return {
    enabled: body.enabled,
    endpoint: body.endpoint,
    model: body.model,
    confidence_permille: body.confidence_permille,
    per_hour: body.per_hour,
    hourly_limit_enabled: body.hourly_limit_enabled,
    key_set: body.api_key === undefined ? previous.key_set : body.api_key.trim() !== '',
  };
}

async function withPanel(decide, run, options = {}) {
  const doc = makeDocument();
  const previousDocument = globalThis.document;
  const previousFetch = globalThis.fetch;
  const previousWindow = globalThis.window;
  const calls = [];
  const state = { reloads: 0, decide };
  globalThis.document = doc;
  globalThis.window = { confirm: () => true };
  globalThis.fetch = async (url, request = {}) => {
    const body = JSON.parse(request.body);
    calls.push({ url: String(url), body });
    if (options.respond) return options.respond(body, state.decide);
    state.decide = decideResponse(body, state.decide);
    return jsonResponse(200, {
      success: true,
      data: { revision: 12, secret_revision: 5, decide: state.decide },
    });
  };
  const panel = createLlmPanel({ onReload: async () => { state.reloads += 1; if (options.reloadData) panel.update(options.reloadData); } });
  installSharedFixture(panel);
  panel.wire();
  panel.status({ openid_writer: options.writer || { node_id: 'local', is_local: true } });
  panel.update(options.notifyData || notifyData(decide, options));
  try {
    await run({ doc, panel, els: llmElements(doc), calls, state });
  } finally {
    globalThis.document = previousDocument;
    globalThis.fetch = previousFetch;
    if (previousWindow === undefined) delete globalThis.window;
    else globalThis.window = previousWindow;
  }
}

// ---------- 纯函数 ----------

test('normalizeDecide：缺字段用默认值，越界值先夹再取整', () => {
  assert.deepEqual(normalizeDecide(null), {
    enabled: false,
    endpoint: '',
    model: 'jev-latest',
    confidence_permille: 700,
    per_hour: 60,
    hourly_limit_enabled: true,
      style: 'chat',
    key_set: false,
  });
  assert.deepEqual(normalizeDecide({
    enabled: 'yes',
    endpoint: '  ',
    model: '  ',
    confidence_permille: 1234,
    per_hour: 0,
      style: 'chat',
    key_set: 1,
  }), {
    enabled: false,
    endpoint: '',
    model: '',
    confidence_permille: 1000,
    per_hour: 60,
    hourly_limit_enabled: true,
      style: 'chat',
    key_set: false,
  });
  assert.equal(clampDecideConfidence(''), 700);
  assert.equal(clampDecideConfidence(Number.NaN), 700);
  assert.equal(clampDecideConfidence(-10), 0);
  assert.equal(clampDecideConfidence(900.4), 900);
  assert.equal(clampDecidePerHour(''), 60);
  assert.equal(clampDecidePerHour(999), 600);
  assert.equal(clampDecidePerHour(-1), 1);
});

test('decideFromView：回读视图优先，config 快照只作回落', () => {
  const fromView = decideFromView({
    config: { llm: { decide: { ...DECIDE, key_set: false } } },
    llm: { decide: DECIDE },
  });
  assert.equal(fromView.key_set, true, 'llm.decide 带 key_set，不能被 config 快照盖掉');
  assert.equal(fromView.confidence_permille, 835);

  const fromSnapshot = decideFromView({ config: { llm: { decide: DECIDE } } });
  assert.equal(fromSnapshot.model, 'judge-1');
  assert.equal(llmView(notifyData()).decide.key_set, true);
});

test('decideFromResponse：取 data.decide 与 revision，没有回读就返回 null', () => {
  const saved = decideFromResponse({
    success: true,
    data: { revision: 12, secret_revision: 5, decide: DECIDE },
  });
  assert.equal(saved.decide.model, 'judge-1');
  assert.equal(saved.decide.key_set, true);
  assert.equal(saved.revision, 12);
  assert.equal(saved.secretRevision, 5);
  assert.equal(decideFromResponse({ data: { decide: null } }), null);
  assert.equal(decideFromResponse(null), null);
});

test('decidePercent：0–1000 千分数映射到 0–100 百分比并夹紧', () => {
  assert.equal(decidePercent(0), 0);
  assert.equal(decidePercent(700), 70);
  assert.equal(decidePercent(835), 84);
  assert.equal(decidePercent(1000), 100);
  assert.equal(decidePercent(1234), 100);
  assert.equal(decidePercent(-1), 0);
});

test('decidePatch：revision、阈值边界与密钥三态', () => {
  const view = { revision: 7, secretRevision: 2, decide: normalizeDecide({}) };
  assert.deepEqual(decidePatch(view, {
    enabled: true,
    endpoint: ' https://judge.example/v1 ',
    model: ' judge-1 ',
    threshold: '0',
    perHour: '999',
  }), {
    expected_revision: 7,
    expected_secret_revision: 2,
    enabled: true,
    endpoint: 'https://judge.example/v1',
    model: 'judge-1',
    confidence_permille: 0,
    per_hour: 600,
    hourly_limit_enabled: true,
      style: 'chat',
  }, '阈值 0 与频率上限都要夹住');

  assert.equal(decidePatch(view, { threshold: '100' }).confidence_permille, 1000);
  assert.equal(decidePatch(view, { confidencePermille: 1234 }).confidence_permille, 1000);
  assert.equal(decidePatch(view, { confidencePermille: -1 }).confidence_permille, 0);

  assert.equal('api_key' in decidePatch(view, {}), false, '没碰密钥就不发字段');
  assert.equal(decidePatch(view, { apiKey: '  ' }).api_key, '', '碰过但留空 = 清除');
  assert.equal(decidePatch(view, { apiKey: ' sk-1 ' }).api_key, 'sk-1');
  assert.equal(decidePatch(view, { clearKey: true }).api_key, '');

  const legacy = decidePatch({ revision: 7, secretRevision: null }, {});
  assert.equal('expected_secret_revision' in legacy, false, '旧视图没有 secret_revision 时不发');
});

test('decideDirty：只认真改过的字段，密钥碰过才算脏', () => {
  const saved = { ...DECIDE, confidence_permille: 835 };
  const same = {
    enabled: true,
    endpoint: ' https://judge.example/v1 ',
    model: 'judge-1',
    threshold: '84',
    perHour: '42',
  };
  assert.equal(decideDirty(saved, same), false, '空白和百分比取整不应误报');
  assert.equal(decideDirty(saved, { ...same, threshold: '85' }), true);
  assert.equal(decideDirty(saved, { ...same, enabled: false }), true);
  assert.equal(decideDirty(saved, { ...same, endpoint: 'https://other.example' }), true);
  assert.equal(decideDirty(saved, { ...same, model: 'other' }), true);
  assert.equal(decideDirty(saved, { ...same, perHour: '43' }), true);
  assert.equal(decideDirty(saved, {}), false, '全空表单回落到已保存值');
  assert.equal(decideDirty(saved, {}, true), true, '密钥输入框碰过就标脏');
  assert.equal(decideDirty(saved, { apiKey: '' }), true);
  assert.equal(decideDirty(saved, { clearKey: true }), true);
});

test('decideErrorMessage：409 建议刷新，400 带 data.field', () => {
  assert.equal(
    decideErrorMessage({ status: 409, body: { data: { code: 'revision_conflict', current_revision: 99 } } }),
    '判定设置已被其他页面改过（服务器版本 99），草稿已保留，请核对后重试。',
  );
  assert.equal(
    decideErrorMessage({ status: 400, body: { message: '判定地址不合法', data: { code: 'invalid_field', field: 'llm.decide' } } }),
    '判定地址不合法（llm.decide）',
  );
  assert.equal(decideErrorMessage({ body: { message: '服务器说不行' } }), '服务器说不行');
  assert.equal(decideErrorMessage({ message: '网络断了' }), '网络断了');
  assert.equal(decideErrorMessage({}), '保存失败，稍后再试。');
});

// ---------- 渲染与保存 ----------

test('渲染：百分比、密钥状态与控件值都来自回读视图', async () => {
  await withPanel(DECIDE, async ({ els }) => {
    assert.equal(els.decideEnabled.checked, true);
    assert.equal(els.decideEndpoint.value, 'https://judge.example/v1');
    assert.equal(els.decideModel.value, 'judge-1');
    assert.equal(els.decideThreshold.value, '84', '835‰ 显示为 84%');
    assert.equal(els.decideThresholdValue.textContent, '84%');
    assert.equal(els.decidePerHour.value, '42');
    assert.equal(els.decideKey.value, '', '密钥从不回显');
    assert.equal(els.decideKeyState.textContent, '已配置');
    assert.match(els.decideKeyState.className, /is-active/);
    assert.equal(els.decideSave.disabled, false);
    assert.equal(els.decideResult.textContent, '');
    assert.equal(els.decideError.hidden, true);
  });
});

test('渲染：config 快照没有 key_set 时显示未配置，阈值 0/1000 显示 0%/100%', async () => {
  const doc = makeDocument();
  const previous = globalThis.document;
  globalThis.document = doc;
  try {
    const panel = createLlmPanel({ onReload: async () => {} });
    panel.wire();
    panel.status({ openid_writer: { node_id: 'local', is_local: true } });
    panel.update({
      revision: 3,
      config: { llm: { enabled: true, decide: { ...DECIDE, confidence_permille: 1000, key_set: false } } },
    });
    const els = llmElements(doc);
    assert.equal(els.decideThreshold.value, '100');
    assert.equal(els.decideThresholdValue.textContent, '100%');
    assert.equal(els.decideKeyState.textContent, '未配置');
    assert.equal(els.decideKeyState.className, 'cluster-badge');

    panel.update({
      revision: 4,
      config: { llm: { enabled: true, decide: { ...DECIDE, confidence_permille: 0 } } },
    });
    assert.equal(els.decideThreshold.value, '0');
    assert.equal(els.decideThresholdValue.textContent, '0%');
  } finally {
    globalThis.document = previous;
  }
});

test('保存：改动标脏，滑杆实时更新，PUT body 带齐字段并回读', async () => {
  await withPanel(DECIDE, async ({ panel, els, calls }) => {
    els.decideThreshold.value = '90';
    els.decideThreshold.dispatch('input');
    assert.equal(els.decideThresholdValue.textContent, '90%');
    assert.equal(els.decideResult.textContent, '有未保存的改动');

    els.decideEndpoint.value = 'https://judge.example/v2';
    els.decideEndpoint.dispatch('input');
    els.decideKey.value = ' sk-1 ';
    els.decideKey.dispatch('input');

    await els.decideSave.click();
    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, LLM_DECIDE_PATH);
    assert.deepEqual(calls[0].body, {
      expected_revision: 11,
      expected_secret_revision: 4,
      enabled: true,
      endpoint: 'https://judge.example/v2',
      model: 'judge-1',
      confidence_permille: 900,
      per_hour: 42,
      hourly_limit_enabled: true,
      style: 'chat',
      api_key: 'sk-1',
    });

    assert.equal(els.decideResult.textContent, '已保存');
    assert.equal(els.decideError.hidden, true);
    assert.equal(panel.state.view.revision, 12);
    assert.equal(panel.state.view.secretRevision, 5);
    assert.equal(panel.state.view.decide.endpoint, 'https://judge.example/v2');
    assert.equal(panel.state.view.decide.key_set, true);
    assert.equal(els.decideKey.value, '', '保存后输入框清空');
  });
});

test('保存：没碰密钥不带 api_key，碰过再清空就送空串', async () => {
  await withPanel(DECIDE, async ({ els, calls }) => {
    els.decideEndpoint.value = 'https://judge.example/v2';
    els.decideEndpoint.dispatch('input');
    await els.decideSave.click();
    assert.equal('api_key' in calls[0].body, false);
  });

  await withPanel(DECIDE, async ({ els, calls }) => {
    els.decideKey.value = 'x';
    els.decideKey.dispatch('input');
    els.decideKey.value = '';
    els.decideKey.dispatch('input');
    await els.decideSave.click();
    assert.equal(calls[0].body.api_key, '');
  });
});

test('保存：400 显示后端中文提示，409 显示冲突并触发重新读取', async () => {
  await withPanel(DECIDE, async ({ els, state }) => {
    await els.decideSave.click();
    assert.equal(els.decideError.textContent, '判定地址不合法（llm.decide）');
    assert.equal(els.decideError.hidden, false);
    assert.equal(els.decideResult.textContent, '');
    assert.equal(state.reloads, 0);
  }, {
    respond: () => jsonResponse(400, {
      success: false,
      message: '判定地址不合法',
      data: { code: 'invalid_field', field: 'llm.decide' },
    }),
  });

  await withPanel(DECIDE, async ({ els, state }) => {
    await els.decideSave.click();
    assert.match(els.decideError.textContent, /判定设置已被其他页面改过（服务器版本 99）/);
    assert.match(els.decideError.textContent, /草稿已保留/);
    assert.equal(state.reloads, 1, '409 后应重新读取');
  }, {
    respond: () => jsonResponse(409, {
      success: false,
      data: { code: 'revision_conflict', current_revision: 99 },
    }),
  });
});

test('联网搜索区有测试按钮和结果行', async () => {
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  for (const id of ['notify-llm-search-save', 'notify-llm-search-test', 'notify-llm-search-test-result']) {
    assert.match(html, new RegExp(`id="${id}"`), `页面里必须有 #${id}`);
  }
});

test('Jev 保存遇到节点切换时保留阈值与密钥，不当作版本冲突重载', async () => {
  await withPanel(DECIDE, async ({ els, state, panel }) => {
    els.decideThreshold.value = '61';
    els.decideThreshold.dispatch('input');
    els.decideKey.value = 'fixture-only-judge-key';
    els.decideKey.dispatch('input');
    await els.decideSave.click();
    assert.equal(state.reloads, 0);
    assert.equal(els.decideThreshold.value, '61');
    assert.equal(els.decideKey.value, 'fixture-only-judge-key');
    assert.equal(panel.state.decideKeyTouched, true);
    assert.match(els.decideError.textContent, /可写节点 example-backup.*草稿已保留/);
    assert.doesNotMatch(els.decideError.textContent, /fixture-only-judge-key/);
  }, {
    respond: () => jsonResponse(409, { success: false, data: { code: 'not_owner', owner: 'example-backup' } }),
  });
});

// ---------- 页面骨架 ----------

test('接话判定在判定页签内，id、默认值与关键文案齐全', async () => {
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  for (const id of [
    'notify-llm-decide-title', 'notify-llm-decide-enabled', 'notify-llm-decide-endpoint',
    'notify-llm-decide-model', 'notify-llm-decide-threshold', 'notify-llm-decide-threshold-value',
    'notify-llm-decide-per-hour', 'notify-llm-decide-key', 'notify-llm-decide-key-state',
    'notify-llm-decide-save', 'notify-llm-decide-result', 'notify-llm-decide-error',
    'notify-llm-decide-test', 'notify-llm-decide-test-result', 'notify-llm-decide-local-status',
    'notify-llm-decide-style',
  ]) {
    assert.match(html, new RegExp(`id="${id}"`), `页面里必须有 #${id}`);
  }

  assert.match(html, /<span>接话判定<\/span>/);
  assert.match(html, /用 Jev 判断要不要接话/);
  assert.match(html, /先判断这句话在对谁说/);
  assert.match(html, /判定把握达到阈值后才能回应，默认 70%/);
  assert.match(html, /包含点名和续话判定/);
  assert.match(html, /placeholder="https:\/\/api\.example\.com\/v1"/);
  assert.match(html, /id="notify-llm-decide-style"/);
  assert.match(html, /placeholder="留空使用已保存凭据"/);
  assert.match(html, /id="notify-llm-decide-threshold"[^>]*min="0"[^>]*max="100"[^>]*step="1"/);
  assert.match(html, /id="notify-llm-decide-per-hour"[^>]*min="1"[^>]*max="600"/);
  assert.match(html, /id="notify-llm-decide-threshold"[^>]*value="70"/);
  assert.match(html, /id="notify-llm-decide-per-hour"[^>]*value="60"/);
  assert.match(html, /id="notify-llm-decide-model"[^>]*value="jev-latest"/);

  const gate = html.indexOf('id="notify-llm-panel-gate"');
  const decide = html.indexOf('id="notify-llm-decide-title"');
  const next = html.indexOf('id="notify-llm-panel-persona"');
  assert.ok(gate > 0 && gate < decide && decide < next, '接话判定在「何时说话」页签内');
});


test('Jev hourly limit disables explicitly, preserves the number, and round-trips independently', async () => {
  assert.equal(normalizeDecide({ per_hour: 0 }).per_hour, 60);
  await withPanel(DECIDE, async ({ els, calls }) => {
    assert.equal(els.decideHourlyEnabled.checked, true);
    els.decideHourlyEnabled.checked = false;
    await els.decideHourlyEnabled.dispatch('change');
    assert.equal(els.decidePerHour.disabled, true);
    assert.equal(els.decidePerHour.value, '42');
    await els.decideSave.click();
    assert.equal(calls[0].body.hourly_limit_enabled, false);
    assert.equal(calls[0].body.per_hour, 42);
    assert.equal(els.decideHourlyEnabled.checked, false);
    els.decideHourlyEnabled.checked = true;
    await els.decideHourlyEnabled.dispatch('change');
    assert.equal(els.decidePerHour.disabled, false);
    assert.equal(els.decidePerHour.value, '42');
  });
});


test('Jev revision refresh retains limit toggle, threshold and write-only key until explicit retry', async () => {
  const reloadData = notifyData({ ...DECIDE, per_hour: 60 });
  reloadData.revision = 99;
  await withPanel(DECIDE, async ({ els, state, calls, panel }) => {
    els.decideHourlyEnabled.checked = false;
    await els.decideHourlyEnabled.dispatch('change');
    els.decidePerHour.value = '133';
    await els.decidePerHour.dispatch('input');
    els.decideThreshold.value = '61';
    await els.decideThreshold.dispatch('input');
    els.decideKey.value = 'synthetic-draft-key';
    await els.decideKey.dispatch('input');
    await els.decideSave.click();
    assert.equal(state.reloads, 1);
    assert.equal(panel.state.view.revision, 99);
    assert.equal(els.decideHourlyEnabled.checked, false);
    assert.equal(els.decidePerHour.value, '133');
    assert.equal(els.decidePerHour.disabled, true);
    assert.equal(els.decideThreshold.value, '61');
    assert.equal(els.decideKey.value, 'synthetic-draft-key');
    assert.equal(panel.state.decideKeyTouched, true);
    await els.decideSave.click();
    assert.equal(calls[1].body.expected_revision, 99);
    assert.equal(calls[1].body.api_key, 'synthetic-draft-key');
    assert.equal(calls[1].body.hourly_limit_enabled, false);
    assert.equal(calls[1].body.per_hour, 133);
  }, {
    reloadData,
    respond: () => jsonResponse(409, { success: false, data: { code: 'revision_conflict', current_revision: 99 } }),
  });
});


function judgeProbeError(code, message, upstream_status, status = 502) {
  return {
    status,
    body: {
      success: false,
      message,
      data: { code, upstream_status },
    },
  };
}

const OLD_DECIDE_TEST_HINTS = [
  '判定服务说密钥这一分钟用满了',
  '连不上判定服务：地址写错、证书问题或被墙',
  '判定服务有回应，但不是我们约定的 JSON 形状（检查接口类型选对没有）',
];

test('decideTestErrorHint：已映射与未映射的 judge_* 都保留后端文案，并分开管理/判定 HTTP', () => {
  const cases = [
    ['judge_busy', '判定服务返回 HTTP 429；请核对接口地址、模型和服务状态', 429],
    ['judge_unreachable', '连不上判定服务：检查地址、证书与出网', null],
    ['judge_rejected', '判定服务返回 HTTP 404；请核对接口地址、模型和服务状态', 404],
    ['judge_blocked', '判定服务返回 HTTP 401；请核对接口地址、模型和服务状态', 401],
    ['judge_upstream', '判定服务返回 HTTP 503；请核对接口地址、模型和服务状态', 503],
  ];
  for (const [code, message, upstream] of cases) {
    const hint = decideTestErrorHint(judgeProbeError(code, message, upstream));
    assert.match(hint, new RegExp(message.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')));
    assert.match(hint, /管理接口 HTTP 502/);
    if (upstream === null) {
      assert.match(hint, /判定服务 HTTP 未知/);
      assert.doesNotMatch(hint, /判定服务 HTTP null/);
      assert.doesNotMatch(hint, /已拒绝/);
    } else {
      assert.match(hint, new RegExp(`判定服务 HTTP ${upstream}`));
    }
    for (const old of OLD_DECIDE_TEST_HINTS) {
      assert.doesNotMatch(hint, new RegExp(old.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')));
    }
  }
});

test('decideTestErrorHint：404/401/403/429/5xx 用真实状态，null 为未知，缺 message 用安全提示', () => {
  for (const status of [404, 401, 403, 429, 500, 502, 503]) {
    const hint = decideTestErrorHint(judgeProbeError(
      'judge_upstream',
      `判定服务返回 HTTP ${status}；请核对接口地址、模型和服务状态`,
      status,
    ));
    assert.match(hint, new RegExp(`判定服务 HTTP ${status}`));
    assert.match(hint, /管理接口 HTTP 502/);
    assert.doesNotMatch(hint, /判定服务 HTTP 未知/);
  }
  const unknown = decideTestErrorHint(judgeProbeError('judge_unreachable', '连不上判定服务：检查地址、证书与出网', null));
  assert.match(unknown, /判定服务 HTTP 未知/);
  assert.doesNotMatch(unknown, /已拒绝/);
  const missing = decideTestErrorHint({ status: 502, body: { data: { code: 'judge_rejected', upstream_status: null } } });
  assert.match(missing, /判定未完成/);
  assert.match(missing, /判定服务 HTTP 未知/);
  assert.doesNotMatch(missing, /已拒绝/);
  const invalidStatus = decideTestErrorHint(judgeProbeError('judge_upstream', '判定未完成', 0));
  assert.match(invalidStatus, /判定服务 HTTP 未知/);
});

test('decideTestErrorHint：非 JSON invalidResponse 保持通用提示，不编造判定服务状态', () => {
  const message = '服务或代理返回了非 JSON 错误响应（HTTP 502），请检查服务与代理状态；操作结果尚未确认，请刷新确认后再重试';
  const hint = decideTestErrorHint({
    status: 502,
    invalidResponse: true,
    message,
    body: { data: { code: 'judge_rejected', upstream_status: 502 } },
  });
  assert.equal(hint, message);
  assert.doesNotMatch(hint, /判定服务 HTTP/);
  assert.doesNotMatch(hint, /管理接口 HTTP/);
});

test('测试按钮：成功文案不变；JSON 502 展示后端文案与状态；非 JSON 502 不误报成功', async () => {
  await withPanel(DECIDE, async ({ els, calls }) => {
    await els.decideTest.click();
    assert.match(calls[0].url, /\/api\/notify\/llm\/decide\/test$/);
    assert.equal(els.decideTestResult.textContent, '判定服务可用：接（概率 84%，addressed，42ms）');
    assert.equal(els.decideError.hidden, true);
    assert.equal(els.decideError.textContent, '');
  }, {
    respond: () => jsonResponse(200, {
      success: true,
      data: { spoke: true, probability: 835, intent: 'addressed', elapsed_ms: 42, line: 'kept', brief: 'kept' },
    }),
  });

  await withPanel(DECIDE, async ({ els }) => {
    await els.decideTest.click();
    assert.equal(els.decideTestResult.textContent, '');
    assert.equal(els.decideError.hidden, false);
    assert.equal(
      els.decideError.textContent,
      '判定不可用：判定服务返回 HTTP 404；请核对接口地址、模型和服务状态；管理接口 HTTP 502；判定服务 HTTP 404',
    );
    assert.doesNotMatch(els.decideError.textContent, /判定服务可用/);
  }, {
    respond: () => jsonResponse(502, {
      success: false,
      message: '判定服务返回 HTTP 404；请核对接口地址、模型和服务状态',
      data: { code: 'judge_rejected', upstream_status: 404 },
    }),
  });

  await withPanel(DECIDE, async ({ els }) => {
    await els.decideTest.click();
    assert.equal(els.decideTestResult.textContent, '');
    assert.equal(els.decideError.hidden, false);
    assert.match(els.decideError.textContent, /判定不可用：服务或代理返回了非 JSON 错误响应（HTTP 502）/);
    assert.match(els.decideError.textContent, /操作结果尚未确认/);
    assert.doesNotMatch(els.decideError.textContent, /判定服务可用/);
    assert.doesNotMatch(els.decideError.textContent, /判定服务 HTTP/);
    assert.doesNotMatch(els.decideError.textContent, /<html|Bad Gateway/);
  }, {
    respond: () => ({ status: 502, ok: false, text: async () => '<html>Bad Gateway</html>' }),
  });
});

test('接话判定地址说明同时写出 /v1/decisions、旧 /v1/systemone 与 /v1 回退', async () => {
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  assert.match(html, /TypeSafe 可填完整 <code>\/v1\/decisions<\/code>/);
  assert.match(html, /或旧的 <code>\/v1\/systemone<\/code>（按原路径使用）/);
  assert.match(html, /只填到 <code>\/v1<\/code> 时仍会补 <code>\/systemone<\/code>/);
  assert.match(html, /会自动补 <code>\/chat\/completions<\/code>/);
  assert.doesNotMatch(html, /TypeSafe 填到 <code>\/v1\/systemone<\/code>。必须是 https。/);
});

test('localTestStatus：未知快照、本机缺项、快照不一致与本机可测分开，不把保存成功当成可测', () => {
  const shared = { ...DECIDE };
  const unknown = localTestStatus('decide', { shared, localProbe: null, suppliedKey: '' });
  assert.equal(unknown.state, 'unknown');
  assert.equal(unknown.testable, false);
  assert.match(unknown.text, /尚未读取本机测试快照/);
  assert.match(unknown.text, /保存成功不代表本机可测试/);
  assert.doesNotMatch(unknown.text, /同步已完成|密钥已丢失|等待同步/);

  const missingKey = localTestStatus('decide', {
    shared,
    localProbe: { decide: { ...DECIDE, key_set: false } },
    suppliedKey: '',
  });
  assert.equal(missingKey.state, 'local_missing');
  assert.equal(missingKey.testable, false);
  assert.deepEqual(missingKey.missing, ['密钥']);
  assert.match(missingKey.text, /本机测试快照缺密钥/);
  assert.match(missingKey.text, /保存成功不代表本机可测试/);
  assert.doesNotMatch(missingKey.text, /等待同步|密钥已丢失/);

  const mismatch = localTestStatus('decide', {
    shared,
    localProbe: { decide: { ...DECIDE, endpoint: 'https://other.example/v1' } },
    suppliedKey: '',
  });
  assert.equal(mismatch.state, 'snapshot_mismatch');
  assert.equal(mismatch.testable, false);
  assert.match(mismatch.text, /与当前已保存的共用配置不一致/);
  assert.match(mismatch.text, /不能据此认定同步已完成/);
  assert.doesNotMatch(mismatch.text, /等待同步|密钥已丢失/);

  const ok = localTestStatus('decide', { shared, localProbe: { decide: DECIDE }, suppliedKey: '' });
  assert.equal(ok.state, 'locally_testable');
  assert.equal(ok.testable, true);
  assert.match(ok.text, /本机可测试/);
  assert.match(ok.text, /本机已有密钥/);

  for (const supplied of [false, true, null, undefined, 1]) {
    const ignored = localTestStatus('decide', { shared, localProbe: null, suppliedKey: supplied });
    assert.equal(ignored.state, 'unknown', String(supplied));
    assert.equal(ignored.testable, false, String(supplied));
  }

  const typed = localTestStatus('decide', {
    shared,
    localProbe: { decide: { ...DECIDE, key_set: false } },
    suppliedKey: ' draft-key ',
  });
  assert.equal(typed.state, 'testable_with_input');
  assert.equal(typed.testable, true);
  assert.match(typed.text, /使用本次输入的密钥/);
});

test('本机状态：已保存共用配置后仍显示未知或本机缺项，不把保存成功写成可测', async () => {
  await withPanel(DECIDE, async ({ els, calls }) => {
    assert.match(els.decideLocalStatus.textContent, /尚未读取本机测试快照/);
    assert.equal(els.decideLocalStatus.dataset.state, 'unknown');
    els.decideEndpoint.value = 'https://judge.example/v1/decisions';
    els.decideEndpoint.dispatch('input');
    await els.decideSave.click();
    assert.equal(els.decideResult.textContent, '已保存');
    assert.match(els.decideLocalStatus.textContent, /尚未读取本机测试快照/);
    assert.match(els.decideLocalStatus.textContent, /保存成功不代表本机可测试/);
    assert.doesNotMatch(els.decideLocalStatus.textContent, /^本机可测试/);
    const testsBefore = calls.filter(call => /decide\/test$/.test(call.url)).length;
    await els.decideTest.click();
    const testsAfter = calls.filter(call => /decide\/test$/.test(call.url)).length;
    assert.equal(testsAfter, testsBefore, '未知快照且未提供密钥时不能发送测试');
    assert.match(els.decideError.textContent, /尚未读取本机测试快照/);
  }, { omitLocalProbe: true, writer: { node_id: 'local', is_local: true } });

  await withPanel(DECIDE, async ({ els, calls }) => {
    assert.equal(els.decideLocalStatus.dataset.state, 'local_missing');
    assert.match(els.decideLocalStatus.textContent, /本机测试快照缺密钥/);
    assert.match(els.decideKeyState.textContent, /已配置/, '共用回读仍可显示已配置，不能把它当成本机可测');
    await els.decideTest.click();
    assert.equal(calls.filter(call => /decide\/test$/.test(call.url)).length, 0);
  }, {
    localProbe: { providers: [], search: null, decide: { ...DECIDE, key_set: false } },
    writer: { node_id: 'remote', is_local: false },
  });
});

test('本机状态：切到其他节点时保留已输入密钥，并按输入视为可测', async () => {
  await withPanel(DECIDE, async ({ els, panel }) => {
    els.decideKey.value = 'fixture-only-judge-key';
    els.decideKey.dispatch('input');
    assert.match(els.decideLocalStatus.textContent, /使用本次输入的密钥/);
    assert.equal(els.decideLocalStatus.dataset.state, 'testable_with_input');
    panel.status({ openid_writer: { node_id: 'example-backup', is_local: false, public_url: 'https://backup.example' } });
    assert.equal(els.decideKey.value, 'fixture-only-judge-key');
    assert.equal(panel.state.decideKeyTouched, true);
    assert.match(els.decideLocalStatus.textContent, /使用本次输入的密钥/);
  }, { omitLocalProbe: true, writer: { node_id: 'local', is_local: true } });
});

test('本机快照齐全能测试；成功与失败展示及脱敏语义保持不变', async () => {
  await withPanel(DECIDE, async ({ els, calls }) => {
    assert.equal(els.decideLocalStatus.dataset.state, 'locally_testable');
    assert.match(els.decideLocalStatus.textContent, /本机可测试：本机测试快照与已保存的共用配置一致/);
    await els.decideTest.click();
    assert.match(calls[0].url, /\/api\/notify\/llm\/decide\/test$/);
    assert.equal(els.decideTestResult.textContent, '判定服务可用：接（概率 84%，addressed，42ms）');
    assert.equal(els.decideError.hidden, true);
  }, {
    respond: () => jsonResponse(200, {
      success: true,
      data: { spoke: true, probability: 835, intent: 'addressed', elapsed_ms: 42, line: 'kept', brief: 'kept' },
    }),
  });
});

