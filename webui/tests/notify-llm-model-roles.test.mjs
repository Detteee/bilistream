import test from 'node:test';
import assert from 'node:assert/strict';

if (!globalThis.document) globalThis.document = { addEventListener() {} };
const { createLlmPanel } = await import('../src/js/notify-llm-forms.js');
const {
  IDS, LLM_PRESETS, LLM_VISION_TEST_PATH, LLM_VISION_MAX_BYTES, llmElements, llmPatch,
  llmPatchMatches, llmReadiness, llmView, modelPair, modelPairValue, modelRoleValues,
  modelRoleOptions, modelRolePlan, modelRolesHelp, providerThinkingFormat,
  reasoningChoices, validateLlmPatch, visionFileProblem,
} = await import('../src/js/notify-llm-view.js');

class Element {
  constructor(tag) {
    this.tagName = tag.toUpperCase(); this.children = []; this.listeners = new Map();
    this.dataset = {}; this.attributes = {}; this.id = ''; this.className = ''; this.value = '';
    this.hidden = false; this.disabled = false; this.checked = false; this.files = null; this._text = '';
  }
  set textContent(value) { this._text = String(value ?? ''); this.children = []; }
  get textContent() { return this._text + this.children.map(child => child.textContent).join(''); }
  get firstChild() { return this.children[0] || null; }
  get lastChild() { return this.children.at(-1) || null; }
  append(...nodes) {
    for (const node of nodes) {
      if (typeof node === 'string') this._text += node;
      else if (node) { node.parentNode = this; this.children.push(node); }
    }
  }
  appendChild(node) { this.append(node); return node; }
  replaceChildren(...nodes) { this.children = []; this._text = ''; this.append(...nodes); }
  remove() { if (this.parentNode) this.parentNode.children = this.parentNode.children.filter(child => child !== this); }
  setAttribute(key, value) { this.attributes[key] = String(value); }
  getAttribute(key) { return this.attributes[key]; }
  removeAttribute(key) { delete this.attributes[key]; }
  addEventListener(type, listener) { this.listeners.set(type, listener); }
  removeEventListener(type) { this.listeners.delete(type); }
  dispatch(type) { return this.listeners.get(type)?.({ target: this }); }
  click() { return this.dispatch('click'); }
  focus() {}
  select() {}
  querySelector(selector) {
    for (const child of this.children) {
      if (child.tagName.toLowerCase() === selector) return child;
      const found = child.querySelector(selector);
      if (found) return found;
    }
    return null;
  }
  closest(selector) {
    return selector.startsWith('.') && this.className.split(/\s+/).includes(selector.slice(1))
      ? this : this.parentNode?.closest?.(selector) || null;
  }
}

function makeDocument() {
  const nodes = new Map(); const created = [];
  const doc = {
    body: new Element('body'), createElement(tag) { const el = new Element(tag); created.push(el); return el; },
    createTextNode: text => Object.assign(new Element('#text'), { _text: String(text) }),
    getElementById: id => created.findLast(el => el.id === id) || nodes.get(id) || null,
    querySelectorAll: () => [], addEventListener() {}, removeEventListener() {},
  };
  for (const id of Object.values(IDS)) {
    const el = new Element([IDS.model, IDS.visionModel].includes(id) ? 'select' : 'div');
    el.id = id; el.parentNode = doc.body; nodes.set(id, el);
  }
  return doc;
}

const providers = () => [
  { id: 'p1', name: '示例回话提供商 001', base_url: 'https://text.example/v1', api_key_set: true,
    models: [{ id: 'same', name: '同名型号', vision: false }] },
  { id: 'p2', name: '示例图片提供商 002', base_url: 'https://vision.example/v1', api_key_set: true,
    models: [{ id: 'same', name: '同名型号', vision: true }] },
];
const pair = modelPairValue;
const roleConfig = { model_provider: 'p1', model: 'same', vision_provider: 'p2', vision_model: 'same' };
const data = (llm = roleConfig, catalog = providers(), revision = 11) => ({
  revision, secret_revision: 3, config: { llm: { enabled: true, ...llm } }, llm: { providers: catalog },
});
const response = (status, body) => ({ status, ok: status < 300, text: async () => JSON.stringify(body) });
const image = () => new File([new Uint8Array([137, 80, 78, 71])], 'example.png', { type: 'image/png' });
const choose = (el, value) => { el.value = value; el.dispatch('change'); };

async function withPanel(run, options = {}) {
  const original = { document: globalThis.document, window: globalThis.window, fetch: globalThis.fetch };
  const doc = makeDocument(); const calls = [];
  let saved = data(options.llm ?? roleConfig, options.providers ?? providers());
  globalThis.document = doc;
  globalThis.window = { confirm: () => true };
  globalThis.fetch = async (url, init = {}) => {
    const request = { path: String(url), method: init.method, body: JSON.parse(init.body || '{}') };
    calls.push(request);
    if (options.respond) return options.respond(request);
    if (request.path === LLM_VISION_TEST_PATH) return response(200, { success: true, data: { description: '图片中有一只猫。', elapsed_ms: 12 } });
    saved = { ...saved, revision: saved.revision + 1, config: { llm: { ...saved.config.llm, ...request.body.config?.llm } } };
    return response(200, { success: true, data: saved });
  };
  const panel = createLlmPanel({ onReload: async () => panel.update(options.reloadData?.() || saved) });
  panel.wire(); panel.update(saved);
  try { await run({ doc, els: llmElements(doc), panel, calls, saved: () => saved }); }
  finally {
    globalThis.document = original.document; globalThis.fetch = original.fetch;
    if (original.window === undefined) delete globalThis.window; else globalThis.window = original.window;
  }
}

test('pair 编解码保留身份与旧 bare id，配置字段按显式输入保存', () => {
  assert.deepEqual(modelPair(pair('p,2', 'm["id"]')), { providerId: 'p,2', modelId: 'm["id"]' });
  assert.deepEqual(modelPair('legacy'), { providerId: '', modelId: 'legacy' });
  assert.deepEqual(modelRoleValues(llmView(data())), { reply: pair('p1', 'same'), vision: pair('p2', 'same') });
  const patch = llmPatch({ modelProvider: 'p1', model: 'same', visionProvider: 'p2', visionModel: 'same' });
  assert.equal(llmPatchMatches(patch, { ...patch }), true);
  assert.equal(llmPatchMatches(patch, { ...patch, model_provider: 'p2' }), false);
  assert.equal(Object.hasOwn(llmPatch({ model: 'legacy' }), 'model_provider'), false);
  assert.match(validateLlmPatch({ vision_provider: 'p2', vision_model: '' })[0], /同时选择/);
});

test('两个提供商的同名型号有不同选择值，Image View 排除文本和未保存卡', () => {
  const catalog = [...providers(), { id: '', models: [{ id: 'unsaved', vision: true }] }];
  const reply = modelRoleOptions(catalog, pair('p2', 'same'));
  assert.deepEqual(reply.map(row => row.value), ['', pair('p1', 'same'), pair('p2', 'same')]);
  assert.match(reply[1].label, /001/); assert.match(reply[2].label, /002/);
  assert.deepEqual(modelRoleOptions(catalog, '', true).map(row => row.value), ['', pair('p2', 'same')]);
  const missing = modelRoleOptions(catalog, pair('removed', 'same'), true).at(-1);
  assert.equal(missing.value, pair('removed', 'same')); assert.match(missing.label, /选择已失效/);
  assert.match(modelRoleOptions(catalog, pair('', 'removed')).at(-1).label, /removed.*原型号已失效/);
});

test('失效精确回话选择不重绑同名型号，专用 Image View 不作为文字备用', () => {
  const plan = modelRolePlan(providers(), pair('removed', 'same'), pair('p2', 'same'));
  assert.equal(plan.chosen, null); assert.equal(plan.reply.provider.id, 'p1');
  assert.equal(plan.vision.provider.id, 'p2');
  assert.match(modelRolesHelp(providers(), pair('removed', 'same'), pair('p2', 'same')), /暂不可用，会尝试备用/);
});

test('自动或失效 bare id 不把唯一 Image View 当回话，能力移除仍隔离；明确同 pair 可回话', () => {
  const onlyVision = [providers()[1]];
  for (const reply of ['', pair('', 'removed')]) {
    assert.equal(modelRolePlan(onlyVision, reply, pair('p2', 'same')).reply, null);
    assert.equal(llmReadiness({ providers: onlyVision, visionProvider: 'p2', visionModel: 'same', model: modelPair(reply).modelId })[0].state, 'warn');
  }
  onlyVision[0].models[0].vision = false;
  const lost = modelRolePlan(onlyVision, '', pair('p2', 'same'));
  assert.equal(lost.reply, null); assert.equal(lost.vision, null);
  onlyVision[0].models[0].vision = true;
  for (const reply of [pair('p2', 'same'), pair('', 'same')]) {
    assert.equal(modelRolePlan(onlyVision, reply, pair('p2', 'same')).reply.provider.id, 'p2');
    assert.match(modelRolesHelp(onlyVision, reply, pair('p2', 'same')), /图片会直接交给它/);
  }
});

test('同卡其它型号可作文字备用，失效 Image View 不会换成另一家', () => {
  const catalog = providers(); catalog[0].api_key_set = false;
  catalog[1].models.push({ id: 'text', vision: false });
  assert.equal(modelRolePlan(catalog, pair('p1', 'same'), pair('p2', 'same')).reply.model.id, 'text');
  assert.equal(modelRolePlan(catalog, pair('p1', 'same'), pair('missing', 'same')).vision, null);
});

test('Google 官方兼容预设只有模型声明的档位；off 文案与实际方言一致', () => {
  const preset = LLM_PRESETS.find(row => row.key === 'google-gemini');
  assert.equal(preset.base_url, 'https://generativelanguage.googleapis.com/v1beta/openai');
  assert.equal(preset.protocol, 'chat_completions'); assert.equal(preset.auth, 'bearer');
  assert.equal(preset.models[0].id, 'gemini-3.8-flash'); assert.equal(preset.models[0].vision, true);
  assert.deepEqual(reasoningChoices(preset.models[0]).map(row => row.value), ['', 'low', 'medium', 'high']);
  assert.equal(providerThinkingFormat({ thinking_format: 'auto', base_url: 'https://api.deepseek.com' }), 'deepseek');
  assert.equal(providerThinkingFormat({ thinking_format: 'auto', protocol: 'anthropic_messages', base_url: 'https://api.deepseek.com' }), 'anthropic');
  assert.equal(providerThinkingFormat({ thinking_format: 'deepseek', protocol: 'responses' }), 'openai');
});

test('实际选择保存发送四字段，回读仍指向各自提供商，未夹带凭据', async () => {
  await withPanel(async ({ els, panel, calls, saved }) => {
    assert.match(els.modelSelected.textContent, /001/); assert.match(els.visionSelected.textContent, /002/);
    assert.equal(els.modelRolesHelp.textContent, '图片先由 Image View 模型理解，再交给回话模型。');
    choose(els.model, pair('p2', 'same')); choose(els.visionModel, pair('p2', 'same'));
    await els.saveConfig.click();
    assert.equal(calls.length, 1);
    assert.equal(calls[0].body.expected_revision, 11);
    for (const [field, value] of Object.entries({ ...roleConfig, model_provider: 'p2' })) assert.equal(calls[0].body.config.llm[field], value);
    assert.equal(JSON.stringify(calls).includes('api_key'), false);
    assert.equal(saved().config.llm.model_provider, 'p2');
    assert.equal(els.model.value, pair('p2', 'same')); assert.equal(panel.state.dirty, false);
    assert.equal(els.saveConfig.disabled, true);
  });
});

test('Google 预设按钮只填新卡草稿，完整能力可见且不发送请求或改变角色选择', async () => {
  await withPanel(async ({ els, panel, doc, calls }) => {
    els.providerAdd.click();
    doc.getElementById('notify-llm-provider-google-preset').click();
    const draft = panel.state.providerDraft.find(provider => !provider.id);
    assert.equal(draft.name, 'Google Gemini（OpenAI 兼容）');
    assert.equal(draft.base_url, 'https://generativelanguage.googleapis.com/v1beta/openai');
    assert.equal(draft.protocol, 'chat_completions'); assert.equal(draft.auth, 'bearer');
    assert.equal(draft.thinking_format, 'openai'); assert.equal(draft.models[0].vision, true);
    assert.deepEqual(draft.models[0].efforts.map(effort => effort.id), ['low', 'medium', 'high']);
    assert.deepEqual(doc.getElementById('notify-llm-model-reasoning-__new__-0').children.map(option => option.value), ['', 'low', 'medium', 'high']);
    assert.equal(els.model.value, pair('p1', 'same')); assert.equal(els.visionModel.value, pair('p2', 'same'));
    assert.equal(els.model.children.some(option => option.value.includes('gemini')), false);
    assert.equal(panel.state.dirty, false); assert.equal(calls.length, 0);
    doc.getElementById('notify-llm-provider-cancel-__new__').click();
    assert.equal(panel.state.providerDraft, null);
  });
});

test('409 重新读取后保留 pair 草稿，用新 revision 重试', async () => {
  let count = 0; let persisted = data();
  await withPanel(async ({ els, panel, calls }) => {
    choose(els.model, pair('p2', 'same')); choose(els.visionModel, pair('p2', 'same'));
    await els.saveConfig.click();
    assert.equal(els.model.value, pair('p2', 'same')); assert.equal(els.visionModel.value, pair('p2', 'same'));
    assert.equal(panel.state.dirty, true); assert.equal(els.saveConfig.disabled, false);
    assert.match(els.configError.textContent, /草稿已保留/);
    await els.saveConfig.click();
    assert.equal(calls[1].body.expected_revision, 19);
    assert.equal(panel.state.dirty, false); assert.equal(els.model.value, pair('p2', 'same'));
  }, {
    reloadData: () => persisted,
    respond: request => {
      if (count++ === 0) { persisted = data(roleConfig, providers(), 19); return response(409, { success: false, data: { code: 'revision_conflict', current_revision: 19 } }); }
      persisted = data(request.body.config.llm, providers(), 20);
      return response(200, { success: true, data: persisted });
    },
  });
});

test('可写节点切换时保留模型与普通设置草稿，提示实际可写节点', async () => {
  let reloads = 0;
  await withPanel(async ({ els, panel, calls }) => {
    choose(els.model, pair('p2', 'same'));
    els.commentGrace.value = '37'; els.commentGrace.dispatch('input');
    await els.saveConfig.click();
    assert.equal(calls.length, 1);
    assert.equal(reloads, 0, 'ownership refusal must not reload and discard form drafts');
    assert.equal(els.model.value, pair('p2', 'same'));
    assert.equal(els.commentGrace.value, '37');
    assert.equal(panel.state.dirty, true);
    assert.equal(els.saveConfig.disabled, false);
    assert.match(els.configError.textContent, /可写节点 example-backup.*草稿已保留/);
    assert.doesNotMatch(els.configError.textContent, /其他窗口|另一个页签/);
  }, {
    reloadData: () => { reloads += 1; return data(); },
    respond: () => response(409, { success: false, data: { code: 'not_owner', owner: 'example-backup' } }),
  });
});

test('同步暂未完成时保留提供商编辑及密钥草稿', async () => {
  let reloads = 0;
  await withPanel(async ({ doc, els, panel }) => {
    doc.getElementById('notify-llm-provider-edit-p1').click();
    const name = doc.getElementById('notify-llm-provider-name-p1');
    name.value = '尚未保存的提供商';
    panel.state.providerKeys.set('p1', 'fixture-only-secret');
    await doc.getElementById('notify-llm-provider-save-p1').click();
    assert.equal(reloads, 0);
    assert.equal(name.value, '尚未保存的提供商');
    assert.equal(panel.state.editingProvider, 'p1');
    assert.equal(panel.state.providerKeys.get('p1'), 'fixture-only-secret');
    assert.match(els.providerError.textContent, /正在同步.*草稿已保留/);
    assert.doesNotMatch(els.providerError.textContent, /fixture-only-secret/);
  }, {
    reloadData: () => { reloads += 1; return data(); },
    respond: () => response(409, { success: false, data: { code: 'profile_pending' } }),
  });
});

test('目录删除保留选择草稿并显示失效；provider 编辑时禁止选择与图片测试', async () => {
  await withPanel(async ({ els, panel, doc }) => {
    choose(els.model, pair('p2', 'same'));
    panel.update(data(roleConfig, [providers()[0]], 12));
    assert.equal(els.model.value, pair('p2', 'same')); assert.match(els.modelSelected.textContent, /已失效/);
    assert.match(els.visionSelected.textContent, /已失效/); assert.equal(panel.state.dirty, true);
    doc.getElementById('notify-llm-provider-edit-p1').click();
    assert.equal(els.model.disabled, true); assert.equal(els.visionModel.disabled, true);
    assert.equal(els.visionFile.disabled, true); assert.equal(els.visionTest.disabled, true);
    doc.getElementById('notify-llm-provider-cancel-p1').click();
    assert.equal(els.model.disabled, false);
  });
});

test('保存进行中禁用两个角色选择，响应后恢复', async () => {
  let finish;
  await withPanel(async ({ els }) => {
    choose(els.model, pair('p1', 'same'));
    const saving = els.saveConfig.click();
    assert.equal(els.model.disabled, true); assert.equal(els.visionModel.disabled, true);
    finish(); await saving;
    assert.equal(els.model.disabled, false); assert.equal(els.visionModel.disabled, false);
  }, { respond: request => new Promise(resolve => { finish = () => resolve(response(200, { success: true, data: data(request.body.config.llm, providers(), 12) })); }) });
});

test('独立保存提供商后保留未保存的角色选择与保存条', async () => {
  let persisted = data();
  await withPanel(async ({ els, doc, panel, calls }) => {
    choose(els.model, pair('p2', 'same'));
    doc.getElementById('notify-llm-provider-edit-p1').click();
    doc.getElementById('notify-llm-provider-name-p1').value = '示例回话提供商改名';
    await doc.getElementById('notify-llm-provider-save-p1').click();
    assert.equal(calls[0].path, '/api/notify/llm/providers');
    assert.equal(els.model.value, pair('p2', 'same'));
    assert.equal(panel.state.dirty, true); assert.equal(els.saveConfig.disabled, false);
    assert.equal(els.configDirty.hidden, false);
  }, {
    reloadData: () => persisted,
    respond: request => {
      const catalog = request.body.providers.map(provider => ({ ...provider, api_key_set: true }));
      persisted = data(roleConfig, catalog, 12);
      return response(200, { success: true, data: { revision: 12, secret_revision: 3, providers: catalog } });
    },
  });
});

test('Image View 用所选 pair 和真实文件字节测试，不保存设置或收录图片', async () => {
  await withPanel(async ({ els, panel, calls }) => {
    assert.equal(els.visionTest.disabled, true);
    els.visionFile.files = [image()]; els.visionFile.dispatch('change');
    assert.equal(els.visionTest.disabled, false);
    await els.visionTest.click();
    assert.deepEqual(calls, [{ path: LLM_VISION_TEST_PATH, method: 'POST', body: { provider_id: 'p2', model_id: 'same', image_base64: 'iVBORw==' } }]);
    assert.equal(panel.state.dirty, false);
    assert.match(els.visionResult.textContent, /图片中有一只猫.*12 ms/);
    assert.equal(els.visionError.hidden, true); assert.equal(els.visionTest.disabled, false);
    panel.update(data());
    assert.match(els.visionResult.textContent, /图片中有一只猫/, 'ordinary readback retains the current test result');
    choose(els.visionModel, '');
    assert.equal(els.visionResult.textContent, ''); assert.equal(els.visionTest.disabled, true);
  });
});

test('未保存角色选择可测试已保存卡，busy 防重复，切换后忽略晚到结果', async () => {
  let finish; let started;
  const requested = new Promise(resolve => { started = resolve; });
  await withPanel(async ({ els, calls, panel }) => {
    choose(els.visionModel, pair('p2', 'same'));
    els.visionFile.files = [image()]; els.visionFile.dispatch('change');
    const pending = els.visionTest.click(); await requested;
    assert.equal(els.visionTest.disabled, true); assert.equal(els.visionFile.disabled, true);
    await els.visionTest.click(); assert.equal(calls.length, 1);
    assert.equal(calls[0].body.provider_id, 'p2'); assert.equal(panel.state.dirty, true);
    choose(els.visionModel, '');
    finish(); await pending;
    assert.equal(els.visionResult.textContent, ''); assert.equal(els.visionError.hidden, true);
    assert.equal(calls.length, 1);
  }, { llm: { ...roleConfig, vision_provider: '', vision_model: '' }, respond: () => new Promise(resolve => {
    finish = () => resolve(response(200, { success: true, data: { description: '旧结果', elapsed_ms: 12 } })); started();
  }) });
});

test('图片测试失败用安全文案且可重试；刷新后卡不可用会清除结果', async () => {
  let count = 0;
  await withPanel(async ({ els, panel, calls }) => {
    els.visionFile.files = [image()]; els.visionFile.dispatch('change');
    await els.visionTest.click();
    assert.match(els.visionError.textContent, /超时/); assert.equal(els.visionError.textContent.includes('sensitive'), false);
    assert.equal(els.visionTest.disabled, false);
    await els.visionTest.click();
    assert.equal(calls.length, 2); assert.equal(els.visionError.hidden, true);
    assert.match(els.visionResult.textContent, /有效描述/);
    const catalog = providers(); catalog[1].api_key_set = false;
    panel.update(data(roleConfig, catalog));
    assert.equal(els.visionResult.textContent, ''); assert.equal(els.visionTest.disabled, true);
    assert.match(els.visionSelected.textContent, /未就绪/);
  }, { respond: () => count++ === 0
    ? response(504, { success: false, message: 'sensitive upstream body', data: { code: 'vision_timeout' } })
    : response(200, { success: true, data: { description: '有效描述', elapsed_ms: 9 } }),
  });
});

test('无图、文件过大或非图片不发送 probe；半个 pair 保留草稿并报错', async () => {
  assert.match(visionFileProblem({ size: LLM_VISION_MAX_BYTES + 1, type: 'image/png' }), /8 MiB/);
  await withPanel(async ({ els, calls }) => {
    for (const file of [null, new File(['text'], 'example.txt', { type: 'text/plain' }), { size: LLM_VISION_MAX_BYTES + 1, type: 'image/png' }]) {
      els.visionFile.files = file ? [file] : []; els.visionFile.dispatch('change');
      await els.visionTest.click();
      assert.equal(calls.length, 0); assert.equal(els.visionTest.disabled, true);
      assert.equal(els.visionError.hidden, false);
    }
    choose(els.visionModel, pair('p2', ''));
    await els.saveConfig.click();
    assert.match(els.configError.textContent, /同时选择/); assert.equal(calls.length, 0);
    assert.equal(els.visionModel.value, pair('p2', ''));
  });
});
