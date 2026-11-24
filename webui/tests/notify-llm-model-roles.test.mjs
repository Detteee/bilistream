import test from 'node:test';
import assert from 'node:assert/strict';
import { installSharedFixture, SHARED_METADATA } from './shared-settings-fixture.mjs';
import { readFile } from 'node:fs/promises';
import { createPluginFixture } from '../mock/plugin-fixtures.mjs';

if (!globalThis.document) globalThis.document = { addEventListener() {} };
const { createLlmPanel } = await import('../src/js/notify-llm-forms.js');
const {
  IDS, LLM_PRESETS, LLM_VISION_TEST_PATH, LLM_VISION_MAX_BYTES, llmElements, llmPatch,
  llmPatchMatches, llmReadiness, llmView, modelPair, modelPairValue, modelRoleValues,
  modelRoleOptions, modelRolePlan, modelRolesHelp, providerThinkingFormat,
  reasoningChoices, validateLlmPatch, visionFileProblem,
  parseModelTokens, modelTokensInput, modelTokensHint, cloneProvider, validateProviders, providersPayload,
  modelRouteRows, editModelRoutes, modelRoutesProblem, LLM_MAX_MODEL_ROUTES,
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
  focus() { globalThis.document.activeElement = this; }
  select() {}
  querySelector(selector) {
    for (const child of this.children) {
      if (child.tagName.toLowerCase() === selector) return child;
      const found = child.querySelector(selector);
      if (found) return found;
    }
    return null;
  }
  querySelectorAll(selector) {
    const tags = selector.split(',').map(value => value.trim());
    return this.children.flatMap(child => [
      ...(tags.includes(child.tagName.toLowerCase()) ? [child] : []), ...child.querySelectorAll(selector),
    ]);
  }
  closest(selector) {
    return selector.startsWith('.') && this.className.split(/\s+/).includes(selector.slice(1))
      ? this : this.parentNode?.closest?.(selector) || null;
  }
}

function makeDocument() {
  const nodes = new Map(); const created = [];
  const doc = {
    events: [], dispatchEvent(event) { this.events.push(event); },
    body: new Element('body'), createElement(tag) { const el = new Element(tag); created.push(el); return el; },
    createTextNode: text => Object.assign(new Element('#text'), { _text: String(text) }),
    getElementById: id => created.findLast(el => el.id === id) || nodes.get(id) || null,
    querySelectorAll: selector => selector === '.notify-llm-route-row button'
      ? nodes.get(IDS.replyRoutes)?.querySelectorAll('button') || [] : [],
    addEventListener() {}, removeEventListener() {},
  };
  for (const id of Object.values(IDS)) {
    const el = new Element([IDS.model, IDS.visionModel].includes(id) ? 'select' : 'div');
    el.id = id; el.parentNode = doc.body; nodes.set(id, el);
  }
  for (const [id, type] of [['notify-sticker-collect-enabled', 'checkbox'], ['notify-sticker-collect-budget', 'number']]) {
    const element = new Element('input'); element.id = id; element.type = type; nodes.set(id, element);
  }
  for (const suffix of ['topics', 'search', 'batches', 'models', 'searches']) {
    const element = new Element('input'); element.id = `notify-llm-learning-${suffix}`; nodes.set(element.id, element);
  }
  for (const suffix of ['panel','count','list','empty','implicit','scope','candidate','candidate-field','candidate-help','manual','actor','actor-title','label','help','save','remove','reload','message']) {
    const element = new Element(['scope','candidate'].includes(suffix)?'select':suffix==='manual'?'details':['actor','label'].includes(suffix)?'input':'div');
    element.id=`notify-learning-admin-${suffix}`;nodes.set(element.id,element);
  }
  const modes=new Element('div');modes.id='notify-llm-group-modes';nodes.set(modes.id,modes);
  return doc;
}

const providers = () => [
  { id: 'p1', name: '示例回话提供商 001', base_url: 'https://text.example/v1', api_key_set: true,
    models: [{ id: 'same', name: '同名型号', vision: false }] },
  { id: 'p2', name: '示例图片提供商 002', base_url: 'https://vision.example/v1', api_key_set: true,
    models: [{ id: 'same', name: '同名型号', vision: true }] },
];
const pair = modelPairValue;
const route = (provider, model = 'same') => ({ provider_id: provider, model_id: model });
const routeValues = list => list.children.map(row => row.dataset.routePair);
const pickRoute = (doc, els, role, provider, model = 'same', replaceIndex = null) => {
  const trigger = replaceIndex === null ? els.modelChoose
    : doc.getElementById(`notify-llm-${role}-route-${replaceIndex}-choose`);
  trigger.click();
  const option = els.providerBrowserList.children.find(child => child.dataset.pair === pair(provider, model));
  assert.ok(option, `picker contains ${provider}/${model}`);
  option.click();
};
const roleConfig = { reply_routes: [route('p1')], vision_provider: 'p2', vision_model: 'same' };
const data = (llm = roleConfig, catalog = providers(), revision = 11) => ({
  revision, secret_revision: 3, config: { llm: { enabled: true, ...llm } }, llm: { providers: catalog },
  local_probe: { providers: catalog, search: null, decide: null },
});
const response = (status, body) => ({ status, ok: status < 300, text: async () => JSON.stringify(body) });
const image = () => new File([new Uint8Array([137, 80, 78, 71])], 'example.png', { type: 'image/png' });
const choose = (el, value) => { el.value = value; el.dispatch('change'); };

async function withPanel(run, options = {}) {
  const original = { document: globalThis.document, window: globalThis.window, fetch: globalThis.fetch };
  const doc = makeDocument(); const calls = [];
  let saved = { ...data(options.llm ?? roleConfig, options.providers ?? providers()), groups: options.groups || [] };
  if (options.sharedMetadata) saved.shared_edit = options.sharedMetadata;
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
  if (!options.sharedWire) installSharedFixture(panel);
  panel.wire(); panel.status(options.status || { openid_writer: { node_id: 'local', is_local: true } }); panel.update(saved);
  try { await run({ doc, els: llmElements(doc), panel, calls, saved: () => saved }); }
  finally {
    globalThis.document = original.document; globalThis.fetch = original.fetch;
    if (original.window === undefined) delete globalThis.window; else globalThis.window = original.window;
  }
}

test('writer refresh preserves draft controls and revisions while blocking each shared save', async () => {
  await withPanel(async ({ doc, els, panel, calls }) => {
    choose(els.model, pair('p2', 'same'));
    els.pins.tagName = 'TEXTAREA';
    els.pins.value = '保留未保存资料';
    els.pins.dispatch('input');
    doc.activeElement = els.pins;
    const view = panel.state.view;
    const pins = els.pins;
    const revision = view.revision;
    const draft = panel.state.modelRoleDraft;
    for (const status of [{ openid_writer: { node_id: 'remote', is_local: false } }, { openid_writer: null }]) {
      panel.status(status);
      assert.equal(panel.state.view, view);
      assert.equal(panel.state.modelRoleDraft, draft);
      assert.equal(panel.state.view.revision, revision);
      assert.equal(doc.activeElement, pins);
      assert.equal(els.pins.value, '保留未保存资料');
      assert.equal(els.pins.readOnly, true);
      assert.equal(els.model.disabled, true);
      assert.equal(els.visionModel.disabled, true);
      assert.equal(els.saveConfig.disabled, true);
      assert.equal(doc.getElementById('notify-sticker-collect-enabled').disabled, true);
      assert.equal(doc.getElementById('notify-sticker-collect-budget').readOnly, true);
      await els.saveConfig.click();
      await els.searchSave.click();
      await els.decideSave.click();
      await els.personaSave.click();
      assert.equal(calls.length, 0);
    }
    panel.status({ openid_writer: { node_id: 'local', is_local: true } });
    assert.notEqual(els.pins.readOnly, true);
    assert.equal(els.model.disabled, false);
    assert.equal(els.saveConfig.disabled, false);
    await els.saveConfig.click();
    assert.equal(calls[0].body.expected_revision, revision);
    assert.deepEqual(calls[0].body.config.llm.reply_routes, [route('p2')]);
  });
});

const remoteMetadata = (writer, namespace) => ({ version: 1, writable: true, writer, binding: { writer, namespace: namespace.repeat(64) } });

test('remote editor sends its authoritative revision and binding directly without navigation', async () => {
  const shared = remoteMetadata('ny','b');
  let saved;
  await withPanel(async ({ els,panel,calls }) => {
    assert.equal(panel.state.writer.writable,true);
    assert.equal(els.managementLink.hidden,true);
    els.pins.value='远端保存';els.pins.dispatch('input');
    await els.saveConfig.click();
    assert.equal(calls.length,1);
    assert.equal(calls[0].path,'/api/notify/shared/write');
    assert.equal(calls[0].body.operation,'config');
    assert.deepEqual(calls[0].body.binding,shared.binding);
    assert.equal(calls[0].body.payload.expected_revision,11);
    assert.deepEqual(calls[0].body.payload.config.llm.pins,['远端保存']);
    assert.equal(panel.state.dirty,false);
    assert.equal(panel.state.view.revision,12);
  },{sharedWire:true,sharedMetadata:shared,status:{openid_writer:{node_id:'ny',is_local:false}},
    reloadData:()=>saved,
    respond:request=>{saved={...data(request.body.payload.config.llm,providers(),12),shared_edit:shared};return response(200,{success:true,data:saved,shared_edit:shared});}});
});

test('same numeric versions on a new writer preserve all original dirty namespaces', async () => {
  const original=remoteMetadata('ny','b');const moved=remoteMetadata('jp','c');
  await withPanel(async ({doc,els,panel,calls})=>{
    els.pins.value='原共用草稿';els.pins.dispatch('input');
    els.searchUses.value='3';els.searchUses.dispatch('input');
    els.decideModel.value='原判定草稿';els.decideModel.dispatch('input');
    els.decideKey.value='private-key';els.decideKey.dispatch('input');
    await doc.getElementById('notify-llm-provider-edit-p1').click();
    doc.getElementById('notify-llm-provider-key-p1').value='provider-key';
    els.personaContent.value='保留人格'.repeat(16384);els.personaContent.dispatch('input');
    panel.status({openid_writer:{node_id:'jp',is_local:false}});
    panel.update({...data(),shared_edit:moved});
    assert.equal(els.pins.value,'原共用草稿');assert.equal(els.decideKey.value,'private-key');
    assert.equal(els.personaContent.value.length,'保留人格'.length*16384);
    for(const baseline of [panel.state.commonBinding,panel.state.searchVersions.binding,panel.state.decideVersions.binding,panel.state.providerVersions.binding,panel.state.personaBaseline.sharedEdit.binding])assert.deepEqual(baseline,original.binding);
    assert.equal(panel.state.commonConflict,true);assert.equal(panel.state.searchConflict,true);assert.equal(panel.state.decideConflict,true);assert.equal(panel.state.providerConflict,true);
    window.confirm=()=>false;
    await els.searchSave.click();await els.decideSave.click();await doc.getElementById('notify-llm-provider-save-p1').click();
    assert.equal(calls.length,0);
  },{sharedWire:true,sharedMetadata:original,status:{openid_writer:{node_id:'ny',is_local:false}}});
});

test('late old-writer success cannot advance the new view and enters non-replayable pending', async () => {
  const original=remoteMetadata('ny','b');const moved=remoteMetadata('jp','c');
  let release;
  await withPanel(async ({els,panel,calls})=>{
    els.pins.value='飞行中草稿';els.pins.dispatch('input');
    const save=els.saveConfig.click();
    panel.status({openid_writer:{node_id:'jp',is_local:false}});panel.update({...data({...roleConfig,pins:['新节点内容']}),shared_edit:moved});
    release();await save;
    assert.deepEqual(panel.state.view.sharedEdit.binding,moved.binding);
    assert.deepEqual(panel.state.commonPending.binding,original.binding);
    assert.equal(panel.state.view.revision,11);assert.equal(els.pins.value,'飞行中草稿');
    await els.saveConfig.click();assert.equal(calls.length,1);
  },{sharedWire:true,sharedMetadata:original,status:{openid_writer:{node_id:'ny',is_local:false}},
    respond:request=>new Promise(resolve=>{release=()=>resolve(response(200,{success:true,data:data(request.body.payload.config.llm,providers(),12),shared_edit:original}));})});
});

test('search unknown result blocks repeated clicks and preserves write-only draft', async()=>{
  const shared=remoteMetadata('ny','b');
  await withPanel(async({els,panel,calls})=>{
    els.searchUses.value='3';els.searchUses.dispatch('input');
    await els.searchSave.click();
    assert.deepEqual(panel.state.searchPending.binding,shared.binding);
    await els.searchSave.click();assert.equal(calls.length,1);
    assert.equal(els.searchUses.value,'3');
    assert.equal(calls[0].body.operation,'search');
  },{sharedWire:true,sharedMetadata:shared,status:{openid_writer:{node_id:'ny',is_local:false}},respond:()=>response(503,{success:false,data:{outcome:'unknown',code:'shared_outcome_unknown'},message:'保存响应丢失'})});
});

test('post-commit provider 409 enters pending before conflict and cannot repeat the save',async()=>{
  const shared=remoteMetadata('ny','b');
  await withPanel(async({doc,els,panel,calls})=>{
    await doc.getElementById('notify-llm-provider-edit-p1').click();
    doc.getElementById('notify-llm-provider-name-p1').value='提交后的提供商';
    doc.getElementById('notify-llm-provider-key-p1').value='retained-secret';
    await doc.getElementById('notify-llm-provider-save-p1').click();
    assert.deepEqual(panel.state.providerPending.binding,shared.binding);
    assert.equal(panel.state.providerConflict,false);
    assert.match(els.providerError.textContent,/待核对/);
    await doc.getElementById('notify-llm-provider-save-p1').click();
    assert.equal(calls.length,1);assert.equal(panel.state.providerKeys.get('p1'),'retained-secret');
    assert.equal(calls[0].body.operation,'providers');
    const recovery=doc.getElementById('notify-provider-recovery');
    assert.ok(recovery);
  },{sharedWire:true,sharedMetadata:shared,status:{openid_writer:{node_id:'ny',is_local:false}},respond:()=>response(409,{success:false,data:{code:'revision_conflict',outcome:'committed'},message:'已保存，随后目录变化'})});
});

test('post-commit search and Judge conflicts keep pending wording and do not auto reread or retry',async()=>{
  const shared=remoteMetadata('ny','b');
  for(const kind of ['search','decide'])await withPanel(async({els,panel,calls})=>{
    if(kind==='search'){els.searchUses.value='3';els.searchUses.dispatch('input');await els.searchSave.click();await els.searchSave.click();}
    else{els.decideModel.value='changed';els.decideModel.dispatch('input');await els.decideSave.click();await els.decideSave.click();}
    assert.equal(calls.length,1);assert.deepEqual(panel.state[`${kind}Pending`].binding,shared.binding);
    assert.match(els[`${kind}Error`].textContent,/待核对/);assert.doesNotMatch(els[`${kind}Error`].textContent,/重试/);
  },{sharedWire:true,sharedMetadata:shared,status:{openid_writer:{node_id:'ny',is_local:false}},respond:()=>response(409,{success:false,data:{code:'revision_conflict',outcome:'committed'},message:'已保存'})});
});

test('unknown save can be compared with a new authority without replaying or relabelling the old operation', async()=>{
  const original=remoteMetadata('ny','b');const moved=remoteMetadata('jp','c');
  await withPanel(async({doc,els,panel,calls})=>{
    els.searchUses.value='3';els.searchUses.dispatch('input');await els.searchSave.click();
    panel.status({openid_writer:{node_id:'jp',is_local:false}});panel.update({...data(),shared_edit:moved});
    const recovery=doc.getElementById('notify-shared-recovery-searchPending');
    assert.ok(recovery);
    await recovery.children[0].click();
    assert.deepEqual(panel.state.searchPending.binding,original.binding);
    assert.deepEqual(panel.state.searchPending.checkedBinding,moved.binding);
    assert.match(els.searchError.textContent,/无法据此证明/);
    assert.equal(els.searchUses.value,'3');
    await recovery.children[1].click();
    assert.equal(panel.state.searchPending,null);
    assert.equal(calls.filter(call=>call.path.endsWith('/write')).length,1);
    const read=calls.find(call=>call.path.endsWith('/read'));
    assert.equal(read.body.binding,null);
  },{sharedWire:true,sharedMetadata:original,status:{openid_writer:{node_id:'ny',is_local:false}},respond:request=>request.path.endsWith('/write')
    ?response(503,{success:false,data:{outcome:'unknown'}})
    :response(200,{success:true,data:data(),shared_edit:moved})});
});

test('a newer read in the same namespace prevents a late saved response from lowering revisions',async()=>{
  const shared=remoteMetadata('ny','b');let release;
  await withPanel(async({els,panel})=>{
    els.pins.value='旧请求';els.pins.dispatch('input');const save=els.saveConfig.click();
    panel.update({...data({...roleConfig,pins:['后来保存']},providers(),20),shared_edit:shared});
    release();await save;
    assert.equal(panel.state.view.revision,20);assert.deepEqual(panel.state.view.pins,['后来保存']);
    assert.equal(els.pins.value,'旧请求');assert.ok(panel.state.commonPending);
  },{sharedWire:true,sharedMetadata:shared,status:{openid_writer:{node_id:'ny',is_local:false}},respond:request=>new Promise(resolve=>{release=()=>resolve(response(200,{success:true,data:data(request.body.payload.config.llm,providers(),12),shared_edit:shared}));})});
});

test('independent provider success retains every ordinary common draft and advances only its acknowledged revision', async () => {
  const catalog = providers();
  await withPanel(async ({ doc, els, panel, calls }) => {
    const values = { pins: '保留置顶', talkValue: '77', memoryRoomLines: '53', memoryShortTurns: '5', wakeKeywords: '主题词' };
    for (const [key, value] of Object.entries(values)) { els[key].value = value; els[key].dispatch('input'); }
    doc.getElementById('notify-llm-learning-topics').value = '待保存话题';
    doc.getElementById('notify-llm-learning-topics').dispatch('input');
    choose(els.model, pair('p2', 'same'));
    const groupMode=doc.getElementById('notify-llm-group-modes').querySelector('select');
    pickRoute(doc, els, 'reply', 'p1');
    choose(groupMode,'learn');
    panel.state.knowledgeSourceDraft={'doc:retained':{reply:'off',caption:true}};
    panel.state.stickersUI.collectionDraft={enabled:true,budget:'9'};
    await doc.getElementById('notify-llm-provider-edit-p1').click();
    doc.getElementById('notify-llm-provider-name-p1').value = '已保存提供商';
    await doc.getElementById('notify-llm-provider-save-p1').click();
    for (const [key, value] of Object.entries(values)) assert.equal(els[key].value, value, key);
    assert.equal(doc.getElementById('notify-llm-learning-topics').value, '待保存话题');
    assert.equal(els.model.value, pair('p2', 'same'));
    assert.equal(groupMode.value,'learn');
    assert.deepEqual(routeValues(els.replyRoutes), [pair('p2', 'same'), pair('p1', 'same')]);
    assert.deepEqual(panel.state.knowledgeSourceDraft,{'doc:retained':{reply:'off',caption:true}});
    assert.equal(panel.state.stickersUI.collectionDraft.budget,'9');
    assert.equal(panel.state.dirty, true);
    assert.equal(panel.state.commonRevision, 12);
    assert.equal(panel.state.commonConflict, true, 'later unrelated GET is not an implicit rebase');
    assert.equal(calls.length, 1);
    globalThis.window.confirm = () => false;
    await els.saveConfig.click();
    assert.equal(calls.length, 1, 'conflicting draft requires explicit reconciliation');
    assert.equal(panel.state.commonRevision, 12);
  }, {
    groups:[{local_id:1,name:'示例群',assistant:true,enabled:true,present:true,active:true}],
    reloadData: () => ({...data({ ...roleConfig, pins: ['另一窗口的内容'] }, catalog, 19),secret_revision:4,groups:[{local_id:1,name:'示例群',assistant:true,enabled:true,present:true,active:true}]}),
    respond: request => response(200, { success: true, data: { providers: request.body.providers, revision: 12, secret_revision: 4 } }),
  });
});

test('provider conflict retains ordinary common draft baseline through a newer GET', async () => {
  await withPanel(async ({ doc, els, panel, calls }) => {
    els.pins.value = '保留冲突草稿'; els.pins.dispatch('input');
    pickRoute(doc, els, 'reply', 'p2');
    await doc.getElementById('notify-llm-provider-edit-p1').click();
    doc.getElementById('notify-llm-provider-name-p1').value = '保留提供商草稿';
    await doc.getElementById('notify-llm-provider-save-p1').click();
    assert.equal(els.pins.value, '保留冲突草稿');
    assert.equal(panel.state.commonRevision, 11);
    assert.equal(panel.state.commonConflict, true);
    assert.deepEqual(routeValues(els.replyRoutes), [pair('p1', 'same'),pair('p2', 'same')]);
    assert.equal(doc.getElementById('notify-llm-provider-name-p1').value, '保留提供商草稿');
    assert.equal(calls.length, 1);
  }, {
    reloadData: () => data(roleConfig, providers(), 19),
    respond: () => response(409, { success: false, data: { code: 'revision_conflict', current_revision: 19 } }),
  });
});

test('provider save preserves independent search and Judge keys with matching acknowledged baselines', async () => {
  await withPanel(async ({ doc, els, panel, calls }) => {
    els.searchUses.value='3';els.searchUses.dispatch('input');
    els.decideModel.value='待保存判定模型';els.decideModel.dispatch('input');
    els.decideKey.value='staged-judge-key';els.decideKey.dispatch('input');
    await doc.getElementById('notify-llm-provider-edit-p1').click();
    await doc.getElementById('notify-llm-provider-save-p1').click();
    assert.equal(els.searchUses.value,'3');assert.equal(els.decideModel.value,'待保存判定模型');assert.equal(els.decideKey.value,'staged-judge-key');
    assert.deepEqual(panel.state.searchVersions,{revision:12,secretRevision:4,binding:SHARED_METADATA.binding});
    assert.deepEqual(panel.state.decideVersions,{revision:12,secretRevision:4,binding:SHARED_METADATA.binding});
    assert.equal(panel.state.searchConflict,true);assert.equal(panel.state.decideConflict,true);
    globalThis.window.confirm=()=>false;await els.searchSave.click();await els.decideSave.click();
    assert.equal(calls.length,1);
  },{
    reloadData:()=>({...data(roleConfig,providers(),19),secret_revision:7}),
    respond:request=>response(200,{success:true,data:{providers:request.body.providers,revision:12,secret_revision:4}}),
  });
});

test('common save retains later input and requires exact readback before releasing committed pending',async()=>{
  let release;
  let submitted;
  await withPanel(async({els,panel,calls})=>{
    els.pins.value='提交时内容';els.pins.dispatch('input');
    const save=els.saveConfig.click();
    els.pins.value='请求期间新输入';els.pins.dispatch('input');
    release();await save;
    assert.equal(els.pins.value,'请求期间新输入');assert.equal(panel.state.dirty,true);assert.equal(panel.state.commonRevision,12);
    assert.equal(calls.length,1);
  },{
    reloadData:()=>data(submitted,providers(),12),
    respond:request=>{submitted=request.body.config.llm;return new Promise(resolve=>{release=()=>resolve(response(200,{success:true,data:data(submitted,providers(),12)}));});},
  });
  await withPanel(async({els,panel,calls})=>{
    els.pins.value='待核对内容';els.pins.dispatch('input');
    await els.saveConfig.click();
    assert.ok(panel.state.commonPending);assert.equal(els.saveConfig.disabled,true);
    await els.saveConfig.click();assert.equal(calls.length,1);
    panel.update(data({...submitted,pins:['其他内容']},providers(),12));
    assert.ok(panel.state.commonPending);assert.equal(els.pins.value,'待核对内容');
    panel.update(data(submitted,providers(),12));
    assert.equal(panel.state.commonPending,null);assert.equal(panel.state.dirty,false);assert.equal(els.pins.value,'待核对内容');
  },{
    respond:request=>{submitted=request.body.config.llm;return response(503,{success:false,data:{code:'text_publication_pending',outcome:'committed'}});},
  });
});

test('common save preserves existing and newly created independent drafts edited while its response is pending',async()=>{
  for(const existing of [false,true]){
    let release;let submitted;
    await withPanel(async({els,panel,calls})=>{
      if(existing){
        els.searchUses.value='3';els.searchUses.dispatch('input');
        els.decideModel.value='提交前的独立草稿';els.decideModel.dispatch('input');
      }
      els.pins.value='提交共用设置';els.pins.dispatch('input');
      const save=els.saveConfig.click();
      assert.equal(els.searchUses.disabled,false);assert.equal(els.decideModel.disabled,false);
      els.searchUses.value='4';els.searchUses.dispatch('input');
      els.decideModel.value='请求期间的新判定草稿';els.decideModel.dispatch('input');
      els.decideKey.value='later-private-key';els.decideKey.dispatch('input');
      release();await save;
      assert.equal(els.searchUses.value,'4');
      assert.equal(els.decideModel.value,'请求期间的新判定草稿');
      assert.equal(els.decideKey.value,'later-private-key');
      assert.deepEqual(panel.state.searchVersions,{revision:12,secretRevision:3,binding:SHARED_METADATA.binding});
      assert.deepEqual(panel.state.decideVersions,{revision:12,secretRevision:3,binding:SHARED_METADATA.binding});
      assert.equal(panel.state.searchConflict,true);assert.equal(panel.state.decideConflict,true);
      globalThis.window.confirm=()=>false;await els.searchSave.click();await els.decideSave.click();
      assert.equal(calls.length,1);
      assert.equal(submitted.search,undefined);assert.equal(submitted.decide,undefined);
    },{
      reloadData:()=>data(submitted,providers(),19),
      respond:request=>{submitted=request.body.config.llm;return new Promise(resolve=>{release=()=>resolve(response(200,{success:true,data:data(submitted,providers(),12)}));});},
    });
  }
});

test('QQ clear and member-name uncertainty stay independent until verified readback or explicit acceptance',async()=>{
  const member={key:'member-key',local_id:1,group:'示例群',label:'已保存名字',notes:[{id:'note',revision:1,text:'备注',enabled:true}],names:{revision:4,preferred:{value:'已保存名字'}}};
  const memoryData=()=>({...data(),llm:{providers:providers(),members:[member],memory_stamp:{memory_revision:2,memory_generation:1}}});
  await withPanel(async({doc,els,panel,calls})=>{
    panel.update(memoryData());
    const scope=id=>doc.events.findLast(event=>event.type==='bilistream:notify-scope-change'&&event.detail.id===id)?.detail;
    const input=doc.getElementById('notify-llm-member-name-1%3Amember-key');
    input.value='private-name-draft';input.dispatch('input');
    const save=input.parentNode.children.find(child=>child.className.includes('notify-llm-member-name-save'));
    await save.click();
    assert.equal(scope('qq-name-1%3Amember-key').state,'pending');
    assert.ok(!JSON.stringify(doc.events).includes('private-name-draft'));
    await save.click();assert.equal(calls.length,1);
    await els.memoryClear.click();
    assert.equal(scope('qq-memory-cleanup').state,'pending');
    const clear=new URL(calls[1].path,'http://localhost');
    assert.deepEqual(Object.fromEntries(clear.searchParams),{all:'true',expected_revision:'2'});
    await els.memoryClear.click();assert.equal(calls.length,2);
    panel.update(memoryData());
    assert.equal(scope('qq-name-1%3Amember-key').state,'pending');
    assert.equal(scope('qq-memory-cleanup').state,'pending');
    member.names={revision:5,preferred:{value:'private-name-draft'}};
    panel.update(memoryData());
    assert.equal(scope('qq-name-1%3Amember-key').state,'clean');
    assert.equal(scope('qq-memory-cleanup').state,'pending','a name update does not prove a clear result');
    const recovery=doc.getElementById('notify-shared-recovery-memoryPending');
    assert.equal(recovery.children[1].disabled,true);
    await recovery.children[0].click();
    assert.equal(recovery.children[1].disabled,false);
    await recovery.children[1].click();
    assert.equal(scope('qq-memory-cleanup').state,'clean');
    assert.equal(calls.filter(call=>call.method!=='GET').length,2,'read and acceptance never repeat a mutation');
  },{respond:request=>request.method==='GET'?response(200,{success:true,data:memoryData()}):response(503,{success:false,data:{outcome:'unknown',code:'shared_outcome_unknown'}})});
});

test('member-name request locks its editor across selection and preserves unrelated AI drafts until confirmed readback',async()=>{
  let release;
  const member={key:'member-key',local_id:1,group:'示例群',label:'已保存名字',notes:[{id:'note',revision:1,text:'备注',enabled:true}],names:{revision:4,preferred:{value:'已保存名字'}}};
  const memoryData=()=>({...data(),llm:{providers:providers(),members:[member]}});
  await withPanel(async({doc,els,panel,calls})=>{
    panel.update(memoryData());
    els.pins.value='独立AI草稿';els.pins.dispatch('input');
    const input=doc.getElementById('notify-llm-member-name-1%3Amember-key');
    input.value='新称呼';input.dispatch('input');
    const saving=input.parentNode.children.find(child=>child.className.includes('notify-llm-member-name-save')).click();
    const locked=doc.getElementById(input.id);
    assert.equal(locked.readOnly,true);
    assert.equal(locked.parentNode.children.find(child=>child.className.includes('notify-llm-member-name-save')).disabled,true);
    locked.value='迟到输入';locked.dispatch('input');
    assert.equal(panel.state.memberNameDrafts.get('1:member-key').name,'新称呼');
    els.memoryFilterKind.value='names';els.memoryFilterKind.dispatch('change');
    els.memoryFilterKind.value='content';els.memoryFilterKind.dispatch('change');
    assert.equal(doc.getElementById(input.id).readOnly,true);
    assert.equal(els.pins.value,'独立AI草稿');
    member.names={revision:5,preferred:{value:'新称呼'}};
    release(response(200,{success:true,data:{revision:5}}));await saving;
    assert.equal(doc.getElementById(input.id).value,'新称呼');
    assert.equal(doc.getElementById(input.id).readOnly,false);
    assert.equal(panel.state.memberNameDrafts.get('1:member-key').revision,5);
    assert.equal(panel.state.memberNameDrafts.get('1:member-key').dirty,false);
    assert.equal(els.pins.value,'独立AI草稿');assert.equal(panel.state.commonRevision,11);
    assert.equal(calls.length,1);
    assert.deepEqual(calls[0].body,{local_id:1,key:'member-key',name:'新称呼',expected_revision:4});
  },{reloadData:memoryData,respond:()=>new Promise(resolve=>{release=resolve;})});
});

const administratorPath='/api/notify/llm/administrators';
const administratorScope=(local_id=1,binding='a'.repeat(64))=>({platform:'qq',local_id,room_id:null,binding,label:`QQ群 ${local_id} · 示例群`,available:true});
const administratorView=()=>({revision:11,scopes:[administratorScope(),administratorScope(2,'c'.repeat(64)),{platform:'bilibili',local_id:null,room_id:25,binding:'b'.repeat(64),label:'B站直播间 25',available:true}],
  candidates:[{id:`ac_${'4'.repeat(64)}`,label:'同名管理员',scope_binding:'a'.repeat(64),observed_at:Math.floor(Date.now()/1000)-40,expires_at:Math.floor(Date.now()/1000)+300},
    {id:`ac_${'5'.repeat(64)}`,label:'同名管理员',scope_binding:'a'.repeat(64),observed_at:Math.floor(Date.now()/1000)-20,expires_at:Math.floor(Date.now()/1000)+300},
    {id:`ac_${'6'.repeat(64)}`,label:'其他群成员',scope_binding:'c'.repeat(64),observed_at:Math.floor(Date.now()/1000)-20,expires_at:Math.floor(Date.now()/1000)+300}],
  grants:[{id:`ag_${'1'.repeat(64)}`,label:'同名管理员',resolved:true,scope:administratorScope()},
    {id:`ag_${'2'.repeat(64)}`,label:'同名管理员',resolved:true,scope:administratorScope(2,'c'.repeat(64))},
    {id:`ag_${'3'.repeat(64)}`,label:'旧授权',resolved:false,scope:null}],implicit_broadcaster:true});
const administratorControls=doc=>Object.fromEntries(['panel','count','list','empty','implicit','scope','candidate','candidate-field','candidate-help','manual','actor','actor-title','label','help','save','remove','reload','message'].map(id=>[id,doc.getElementById(`notify-learning-admin-${id}`)]));

test('administrator list explains scopes, distinguishes same names and revokes the exact historical grant without an actor',async()=>{
  let current=administratorView();
  await withPanel(async({doc,els,panel,calls})=>{
    const admin=administratorControls(doc);
    await admin.reload.click();
    assert.equal(admin.list.children.length,3);
    assert.match(admin.list.children[0].textContent,/QQ群 1/);assert.match(admin.list.children[1].textContent,/QQ群 2/);
    assert.match(admin.list.children[2].textContent,/原授权范围已不可识别/);
    assert.ok(!admin.list.textContent.includes('ag_'));assert.ok(!admin.list.textContent.includes('member_openid'));
    assert.match(admin.implicit.textContent,/无需重复添加/);
    els.pins.value='保留共用AI草稿';els.pins.dispatch('input');
    els.searchUses.value='4';els.searchUses.dispatch('input');
    const originalScope=admin.list.children[2].children[1];
    await originalScope.click();
    const writes=calls.filter(call=>call.method==='DELETE');
    assert.equal(writes.length,1);assert.deepEqual(writes[0].body,{id:`ag_${'3'.repeat(64)}`,expected_revision:11});
    assert.equal(admin.list.children.length,2);assert.equal(els.pins.value,'保留共用AI草稿');
    assert.equal(panel.state.commonRevision,12);assert.equal(panel.state.searchVersions.revision,12);
    assert.equal(els.searchUses.value,'4');
  },{reloadData:()=>data(roleConfig,providers(),current.revision),respond:request=>{
    if(request.path===administratorPath&&request.method==='DELETE'){current={...current,revision:12,grants:current.grants.filter(grant=>grant.id!==request.body.id)};return response(200,{success:true,data:{revision:12}});}
    return response(200,{success:true,data:current});
  }});
});

test('administrator recent QQ candidate picker stays scope-bound and submits only its opaque ticket after confirmation',async()=>{
  let current=administratorView();
  let confirmation='';
  await withPanel(async({doc,calls})=>{
    const admin=administratorControls(doc);await admin.reload.click();
    await admin.save.click();assert.equal(calls.length,1);
    choose(admin.scope,`qq:1:${'a'.repeat(64)}`);
    assert.equal(admin['candidate-field'].hidden,false);
    assert.equal(admin.candidate.children.length,3);assert.match(admin.candidate.children[1].textContent,/同名管理员.*#444444/);assert.match(admin.candidate.children[2].textContent,/#555555/);
    assert.match(admin['candidate-help'].textContent,/发消息不会自动获得权限/);
    assert.equal(admin.actor.value,'');
    admin.candidate.value=`ac_${'5'.repeat(64)}`;await admin.candidate.dispatch('change');
    assert.equal(admin.label.value,'同名管理员');
    admin.label.value='跨班管理员';
    globalThis.window.confirm=message=>{confirmation=message;return true;};
    await admin.save.click();
    assert.match(confirmation,/同名管理员.*#555555.*QQ群 1.*跨班管理员/);
    const recent=calls.find(call=>call.method==='PUT');assert.ok(recent);
    assert.deepEqual(recent.body,{platform:'qq',local_id:1,room_id:null,expected_binding:'a'.repeat(64),candidate_id:`ac_${'5'.repeat(64)}`,label:'跨班管理员',remove:false,expected_revision:11});
    assert.equal(Object.hasOwn(recent.body,'actor'),false);
    assert.equal(admin.candidate.value,'');
    choose(admin.scope,`qq:2:${'c'.repeat(64)}`);
    assert.equal(admin.candidate.children.length,2);
    assert.equal(admin.candidate.children[1].value,`ac_${'6'.repeat(64)}`);
    admin.manual.open=true;await admin.manual.dispatch('toggle');
    assert.match(admin.help.textContent,/不是 QQ 号/);
    assert.equal(admin['candidate-field'].hidden,true);
    admin.actor.value='群昵称';await admin.save.click();
    assert.equal(calls.filter(call=>call.method==='PUT').length,1);
    assert.match(admin.message.textContent,/member_openid/);
    choose(admin.scope,`bilibili:25:${'b'.repeat(64)}`);
    assert.equal(admin.manual.open,true);
    assert.equal(admin.actor.inputMode,'numeric');assert.match(admin.help.textContent,/不是昵称或直播间号/);
    for(const invalid of ['','昵称','0','-1','12x','18446744073709551616']){admin.actor.value=invalid;await admin.save.click();}
    assert.equal(calls.filter(call=>call.method==='PUT').length,1);
    admin.actor.value='000123';admin.label.value='B站值班';await admin.save.click();
    const bili=calls.filter(call=>call.method==='PUT').at(-1);assert.equal(bili.body.actor,'123');assert.equal(bili.body.label,'B站值班');
  },{reloadData:()=>data(roleConfig,providers(),current.revision),respond:request=>{
    if(request.method==='PUT'){current={...current,revision:12};return response(200,{success:true,data:{revision:12}});}
    return response(200,{success:true,data:current});
  }});
});

test('administrator add requires a readable label and focuses that field without submitting',async()=>{
  await withPanel(async({doc,calls})=>{
    const admin=administratorControls(doc);await admin.reload.click();
    choose(admin.scope,`qq:1:${'a'.repeat(64)}`);admin.manual.open=true;admin.manual.dispatch('toggle');admin.actor.value='GroupMemberOpenid123';
    for(const [label,message] of [['',/请填写备注名/],['   ',/请填写备注名/],['字'.repeat(65),/最多 64/],['示例\n换行',/控制字符/],['示例\u007f名称',/控制字符/],['示例\u0085名称',/控制字符/]]){
      admin.label.value=label;await admin.save.click();
      assert.equal(calls.length,1);assert.equal(doc.activeElement,admin.label);assert.match(admin.message.textContent,message);
      assert.equal(admin.actor.value,'GroupMemberOpenid123');assert.equal(admin.label.value,label);
    }
  },{respond:()=>response(200,{success:true,data:administratorView()})});
});

test('administrator candidate picker handles empty, unnamed, expired and wrong-scope observations without guessing an identity',async()=>{
  let current=administratorView();
  const now=Math.floor(Date.now()/1000);
  current.candidates=[...current.candidates.map(candidate=>({...candidate,expires_at:now-1})),null,
    {id:`ac_${'7'.repeat(64)}`,label:'',scope_binding:'c'.repeat(64),observed_at:now-10,expires_at:now+300}];
  await withPanel(async({doc,calls})=>{
    const admin=administratorControls(doc);await admin.reload.click();
    choose(admin.scope,`qq:1:${'a'.repeat(64)}`);
    assert.equal(admin.candidate.children.length,1);
    assert.match(admin['candidate-help'].textContent,/@机器人发送一条消息/);
    admin.actor.value='PreservedManualIdentity';
    admin.label.value='保留备注';
    await admin.save.click();
    assert.equal(calls.filter(call=>call.method==='PUT').length,0);
    assert.equal(doc.activeElement,admin.candidate);
    choose(admin.scope,`qq:2:${'c'.repeat(64)}`);
    assert.match(admin.candidate.children[1].textContent,/最近发言成员.*#777777/);
    assert.equal(admin.candidate.value,'');
    choose(admin.candidate,`ac_${'7'.repeat(64)}`);
    assert.equal(admin.label.value,'保留备注');assert.equal(admin.actor.value,'PreservedManualIdentity');
    choose(admin.scope,`qq:1:${'a'.repeat(64)}`);
    assert.equal(admin.candidate.value,'');
    assert.equal(admin.label.value,'保留备注');assert.equal(admin.actor.value,'PreservedManualIdentity');
    current={...current,candidates:[]};await admin.reload.click();
    assert.equal(admin.candidate.value,'');
  },{respond:()=>response(200,{success:true,data:current})});
});

test('administrator candidate confirmation can cancel and requires a current candidate at submit time',async()=>{
  let current=administratorView();
  await withPanel(async({doc,panel,calls})=>{
    const admin=administratorControls(doc);await admin.reload.click();
    choose(admin.scope,`qq:1:${'a'.repeat(64)}`);choose(admin.candidate,`ac_${'4'.repeat(64)}`);
    let confirmation='';globalThis.window.confirm=message=>{confirmation=message;return false;};
    await admin.save.click();
    assert.match(confirmation,/同名管理员.*#444444.*QQ群 1/);
    assert.equal(calls.filter(call=>call.method==='PUT').length,0);
    assert.equal(admin.candidate.value,`ac_${'4'.repeat(64)}`);
    panel.state.administrators.view.candidates[0].expires_at=Math.floor(Date.now()/1000)-1;
    globalThis.window.confirm=()=>true;await admin.save.click();
    assert.match(admin.message.textContent,/请选择本群最近发言成员/);
    assert.equal(calls.filter(call=>call.method==='PUT').length,0);
    assert.equal(admin.candidate.value,'');
  },{respond:()=>response(200,{success:true,data:current})});
});

test('administrator candidate automatic labels follow selection while edited remarks and manual drafts survive',async()=>{
  const current=administratorView();current.candidates[1].label='另一位成员';
  await withPanel(async({doc,calls})=>{
    const admin=administratorControls(doc);await admin.reload.click();
    choose(admin.scope,`qq:1:${'a'.repeat(64)}`);
    choose(admin.candidate,`ac_${'4'.repeat(64)}`);assert.equal(admin.label.value,'同名管理员');
    choose(admin.candidate,`ac_${'5'.repeat(64)}`);assert.equal(admin.label.value,'另一位成员');
    choose(admin.scope,`qq:2:${'c'.repeat(64)}`);assert.equal(admin.label.value,'');
    choose(admin.candidate,`ac_${'6'.repeat(64)}`);assert.equal(admin.label.value,'其他群成员');
    admin.label.value='人工备注';admin.label.dispatch('input');
    admin.actor.value='ManualDraft';admin.actor.dispatch('input');
    choose(admin.scope,`qq:1:${'a'.repeat(64)}`);
    choose(admin.candidate,`ac_${'4'.repeat(64)}`);
    assert.equal(admin.label.value,'人工备注');assert.equal(admin.actor.value,'ManualDraft');
    await admin.reload.click();assert.equal(admin.candidate.value,`ac_${'4'.repeat(64)}`);
    assert.equal(calls.filter(call=>call.method==='PUT').length,0);
  },{respond:()=>response(200,{success:true,data:current})});
});

test('administrator candidate unknown outcome retains scope and draft and only reads back without replay',async()=>{
  let current=administratorView();
  await withPanel(async({doc,panel,calls})=>{
    const admin=administratorControls(doc);await admin.reload.click();
    choose(admin.scope,`qq:1:${'a'.repeat(64)}`);choose(admin.candidate,`ac_${'4'.repeat(64)}`);admin.label.value='原成员备注';
    await admin.save.click();
    assert.ok(panel.state.administrators.pending);
    assert.equal(admin.candidate.value,`ac_${'4'.repeat(64)}`);assert.equal(admin.label.value,'原成员备注');
    await admin.save.click();
    assert.equal(calls.filter(call=>call.method==='PUT').length,1);
    current={...current,revision:12};await admin.reload.click();
    assert.equal(panel.state.administrators.pending,null);
    assert.equal(admin.candidate.value,`ac_${'4'.repeat(64)}`);assert.equal(admin.label.value,'原成员备注');
    assert.equal(calls.filter(call=>call.method==='PUT').length,1);
    assert.match(admin.message.textContent,/核对本次操作结果/);
  },{respond:request=>{
    if(request.method==='PUT')throw new TypeError('lost candidate response');
    return response(200,{success:true,data:current});
  }});
});

test('administrator Bili UID is canonicalized without changing QQ identifiers and manual removal needs no label',async()=>{
  let current=administratorView();
  await withPanel(async({doc,calls})=>{
    const admin=administratorControls(doc);await admin.reload.click();
    choose(admin.scope,`bilibili:25:${'b'.repeat(64)}`);admin.actor.value='000123';admin.label.value='  示例管理员  ';
    await admin.save.click();
    const bili=calls.find(call=>call.method==='PUT');assert.equal(bili.body.actor,'123');assert.equal(bili.body.label,'示例管理员');
    choose(admin.scope,`qq:1:${'a'.repeat(64)}`);admin.manual.open=true;admin.manual.dispatch('toggle');admin.actor.value='000123';admin.label.value='';
    await admin.remove.click();
    const qq=calls.filter(call=>call.method==='PUT').at(-1);assert.equal(qq.body.actor,'000123');assert.equal(qq.body.remove,true);assert.equal(qq.body.label,'');
  },{reloadData:()=>data(roleConfig,providers(),current.revision),respond:request=>{
    if(request.method==='PUT'){current={...current,revision:current.revision+1};return response(200,{success:true,data:{revision:current.revision}});}
    return response(200,{success:true,data:current});
  }});
});

test('unknown administrator write blocks all mutations until explicit successful readback without rebasing common drafts',async()=>{
  let current=administratorView();let failRead=false;
  await withPanel(async({doc,els,panel,calls})=>{
    const admin=administratorControls(doc);await admin.reload.click();
    els.pins.value='独立未保存草稿';els.pins.dispatch('input');
    choose(admin.scope,`qq:1:${'a'.repeat(64)}`);admin.manual.open=true;admin.manual.dispatch('toggle');admin.actor.value='GroupMemberOpenid123';admin.label.value='原始备注';
    await admin.save.click();assert.equal(panel.state.administrators.pending.revision,11);
    await admin.save.click();await admin.list.children[0].children[1].click();
    assert.equal(calls.filter(call=>call.method==='PUT'||call.method==='DELETE').length,1);
    assert.equal(admin.actor.value,'GroupMemberOpenid123');assert.match(admin.message.textContent,/结果待确认/);
    failRead=true;await admin.reload.click();assert.ok(panel.state.administrators.pending);assert.equal(admin.save.disabled,true);
    failRead=false;current={...current,revision:19};await admin.reload.click();
    assert.equal(panel.state.administrators.pending,null);assert.equal(panel.state.commonRevision,11);
    assert.equal(els.pins.value,'独立未保存草稿');assert.match(admin.message.textContent,/核对本次操作结果/);
    assert.equal(calls.filter(call=>call.method==='PUT'||call.method==='DELETE').length,1);
  },{respond:request=>{
    if(request.method==='PUT')throw new TypeError('network lost');
    if(failRead)throw new TypeError('read failed');
    return response(200,{success:true,data:current});
  }});
});

test('administrator binding conflict preserves entered identity and requires explicit scope reselection',async()=>{
  let current=administratorView();let first=true;
  await withPanel(async({doc,panel,calls})=>{
    const admin=administratorControls(doc);await admin.reload.click();
    const previous=`qq:1:${'a'.repeat(64)}`;
    choose(admin.scope,previous);admin.manual.open=true;admin.manual.dispatch('toggle');admin.actor.value='GroupMemberOpenid123';admin.label.value='保留备注';
    await admin.save.click();assert.equal(panel.state.administrators.conflict,true);
    current={...current,revision:12,scopes:[administratorScope(1,'c'.repeat(64))]};
    await admin.reload.click();
    assert.equal(admin.scope.value,previous);assert.equal(admin.save.disabled,true);
    assert.match(admin.help.textContent,/原先选择.*不可用/);assert.equal(admin.actor.value,'GroupMemberOpenid123');
    assert.equal(admin.label.value,'保留备注');await admin.save.click();
    assert.equal(calls.filter(call=>call.method==='PUT').length,1);
    choose(admin.scope,`qq:1:${'c'.repeat(64)}`);admin.manual.open=true;admin.manual.dispatch('toggle');await admin.save.click();
    const last=calls.filter(call=>call.method==='PUT').at(-1);
    assert.equal(last.body.expected_binding,'c'.repeat(64));assert.equal(last.body.expected_revision,12);
  },{reloadData:()=>data(roleConfig,providers(),13),respond:request=>{
    if(request.method==='PUT'){
      if(first){first=false;return response(409,{success:false,message:'binding conflict',data:{code:'revision_conflict'}});}
      current={...current,revision:13};return response(200,{success:true,data:{revision:13}});
    }
    return response(200,{success:true,data:current});
  }});
});

test('administrator reading works without writer ownership while grant and revoke remain blocked',async()=>{
  await withPanel(async({doc,panel,calls})=>{
    panel.status({openid_writer:{node_id:'remote',is_local:false}});
    const admin=administratorControls(doc);await admin.reload.click();
    assert.equal(admin.list.children.length,3);assert.equal(admin.reload.disabled,false);
    assert.equal(admin.list.children[0].children[1].disabled,true);
    await admin.list.children[0].children[1].click();await admin.save.click();
    assert.equal(calls.length,1);assert.match(admin.help.textContent,/remote/);
  },{respond:()=>response(200,{success:true,data:administratorView()})});
});

test('common local validation focuses its stable control without making a write', async () => {
  await withPanel(async ({ doc, els, calls }) => {
    els.pins.value = '字'.repeat(3000); els.pins.dispatch('input');
    await els.saveConfig.click();
    assert.equal(calls.length, 0);
    assert.equal(doc.activeElement, els.pins);
    assert.match(els.configError.textContent, /置顶合计最多/);
    assert.equal(els.pins.value, '字'.repeat(3000));
  });
});

test('remote writer locks survive full paints and Image View availability updates', async () => {
  await withPanel(async ({ els, panel, calls }) => {
    panel.status({ openid_writer: { node_id: 'remote', is_local: false } });
    panel.update(data());
    assert.equal(els.model.disabled, true);
    assert.equal(els.visionModel.disabled, true);
    els.visionFile.files = [image()];
    els.visionFile.dispatch('change');
    assert.equal(els.model.disabled, true);
    assert.equal(els.visionModel.disabled, true);
    panel.status({ openid_writer: { node_id: 'local', is_local: true } });
    assert.equal(els.model.disabled, false);
    assert.equal(els.visionModel.disabled, false);
    assert.equal(calls.length, 0);
  });
});

test('provider draft remains present across writer changes and cannot submit remotely', async () => {
  await withPanel(async ({ doc, panel, calls }) => {
    await doc.getElementById('notify-llm-provider-edit-p1').click();
    const name = doc.getElementById('notify-llm-provider-name-p1');
    name.value = '未保存的提供商';
    const draft = panel.state.providerDraft;
    panel.status({ openid_writer: { node_id: 'remote', is_local: false } });
    await doc.getElementById('notify-llm-provider-save-p1').click();
    assert.equal(calls.length, 0);
    assert.equal(panel.state.providerDraft, draft);
    assert.equal(doc.getElementById(name.id), name);
    assert.equal(name.value, '未保存的提供商');
  });
});

test('pair 编解码只接受提供商与型号身份，共用设置只保存当前字段', () => {
  assert.deepEqual(modelPair(pair('p,2', 'm["id"]')), { providerId: 'p,2', modelId: 'm["id"]' });
  for (const invalid of ['same', '"same"', '["p1"]', '["p1",12]', '{"model":"same"}']) {
    assert.deepEqual(modelPair(invalid), { providerId: '', modelId: '' });
  }
  assert.deepEqual(modelRoleValues(llmView(data())), { reply: pair('p1', 'same'), vision: pair('p2', 'same'), replyRoutes: [route('p1')] });
  const patch = llmPatch({ replyRoutes: [route('p1')], visionProvider: 'p2', visionModel: 'same',
    modelProvider: 'removed', model: 'removed', plannerRoutes: [route('p2')], imageGeneration: { enabled: true } });
  assert.equal(llmPatchMatches(patch, { ...patch }), true);
  assert.equal(llmPatchMatches(patch, { ...patch, reply_routes: [route('p2')] }), false);
  for (const key of ['model', 'model_provider', 'planner_routes', 'image_generation']) assert.equal(Object.hasOwn(patch, key), false);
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
  assert.match(modelRoleOptions(catalog, pair('', 'removed')).at(-1).label, /未选提供商.*removed.*选择已失效/);
});

test('失效回话线路只使用组内备用，专用 Image View 不会变成回话线路', () => {
  const routes = [route('removed'), route('p1')];
  const plan = modelRolePlan(providers(), routes, pair('p2', 'same'));
  assert.equal(plan.chosen, null); assert.equal(plan.reply.provider.id, 'p1');
  assert.equal(plan.vision.provider.id, 'p2');
  assert.match(modelRolesHelp(providers(), routes, pair('p2', 'same')), /暂不可用，会按顺序尝试组内备用/);
  assert.equal(modelRolePlan(providers(), [route('removed')], pair('p2', 'same')).reply, null);
});

test('空组和缺省组都关闭回话，显式选入的 Image View 可兼作回话', () => {
  const onlyVision = [providers()[1]];
  for (const routes of [[], undefined, null]) {
    assert.equal(modelRolePlan(onlyVision, routes, pair('p2', 'same')).reply, null);
    assert.equal(llmReadiness({ providers: onlyVision, visionProvider: 'p2', visionModel: 'same', replyRoutes: routes })[0].state, 'warn');
  }
  onlyVision[0].models[0].vision = false;
  const lost = modelRolePlan(onlyVision, [], pair('p2', 'same'));
  assert.equal(lost.reply, null); assert.equal(lost.vision, null);
  onlyVision[0].models[0].vision = true;
  assert.equal(modelRolePlan(onlyVision, [route('p2')], pair('p2', 'same')).reply.provider.id, 'p2');
  assert.match(modelRolesHelp(onlyVision, [route('p2')], pair('p2', 'same')), /图片、动图采样和视频抽帧会直接交给它/);
});

test('同卡其它型号只有显式选入才作备用，失效 Image View 不会换成另一家', () => {
  const catalog = providers(); catalog[0].api_key_set = false;
  catalog[1].models.push({ id: 'text', vision: false });
  assert.equal(modelRolePlan(catalog, [route('p1')], pair('p2', 'same')).reply, null);
  assert.equal(modelRolePlan(catalog, [route('p1'), route('p2', 'text')], pair('p2', 'same')).reply.model.id, 'text');
  assert.equal(modelRolePlan(catalog, [route('p1')], pair('missing', 'same')).vision, null);
});

test('显式路由严格按 pair 排序，失效与缺密钥项可见且不引入未选择的备用', () => {
  const catalog = providers();
  catalog[0].models.push({ id: 'other', vision: false });
  catalog[1].api_key_set = false;
  const routes = [route('removed'), route('p2'), route('p1', 'other'), route('p1')];
  const rows = modelRouteRows(catalog, routes);
  assert.match(rows[0].problem, /已移除/);
  assert.match(rows[1].problem, /未配置密钥/);
  assert.deepEqual(rows.map(row => row.value), routes.map(item => pair(item.provider_id, item.model_id)));
  const plan = modelRolePlan(catalog, routes);
  assert.deepEqual(plan.routes.map(row => [row.provider.id, row.model.id]), [['p1', 'other'], ['p1', 'same']]);
  assert.equal(modelRolePlan(catalog, [route('removed')]).reply, null);
  assert.equal(modelRolePlan(catalog, []).reply, null);
  assert.equal(llmReadiness(llmView(data({ ...roleConfig, reply_routes: [], planner_routes: [route('p1')] }, catalog)))[0].state, 'warn');
  const roles = modelRoleValues(llmView(data({ ...roleConfig, reply_routes: [route('p1')], planner_routes: [] }, catalog)));
  assert.equal(Object.hasOwn(roles, 'plannerRoutes'), false);
  assert.equal(modelRolePlan(catalog, roles.replyRoutes, roles.vision).reply.provider.id, 'p1');
});

test('路由编辑拒绝重复和半个 pair，保留同提供商不同型号和显式空组', () => {
  const selected = [route('p1'), route('p1', 'other')];
  assert.equal(modelRoutesProblem(selected), '');
  assert.equal(editModelRoutes(selected, 'add', pair('p1', 'same')), null);
  assert.equal(editModelRoutes(selected, 'replace', pair('p1', 'other'), pair('p1', 'same')), null);
  assert.equal(editModelRoutes(selected, 'add', pair('', 'same')), null);
  assert.deepEqual(editModelRoutes(selected, 'up', pair('p1', 'other')), [selected[1], selected[0]]);
  assert.deepEqual(editModelRoutes([route('p1')], 'remove', pair('p1', 'same')), []);
  assert.equal(editModelRoutes(selected, 'up', pair('p1', 'same')), null);
  assert.equal(editModelRoutes(selected, 'remove', pair('missing', 'same')), null);
  assert.deepEqual(selected, [route('p1'), route('p1', 'other')]);
  const full = Array.from({ length: LLM_MAX_MODEL_ROUTES }, (_, index) => route('p1', `model-${index}`));
  assert.equal(editModelRoutes(full, 'add', pair('p2', 'same')), null);
  for (const invalid of [[route('p1', '')], [route(' p1')], [route('p1', 'bad\nmodel')], [route('p1', 'x'.repeat(121))]]) {
    assert.ok(modelRoutesProblem(invalid));
  }
  assert.deepEqual(validateLlmPatch({ reply_routes: [] }), []);
  const patch = llmPatch({ replyRoutes: selected });
  assert.equal(llmPatchMatches(patch, { ...patch, reply_routes: selected.map(item => ({ model_id: item.model_id, provider_id: item.provider_id })) }), true);
  assert.equal(llmPatchMatches(patch, { ...patch, reply_routes: [...selected].reverse() }), false);
  assert.equal(llmPatchMatches(patch, { ...patch, reply_routes: null }), false);
  assert.equal(llmPatchMatches(patch, { ...patch, reply_routes: undefined }), false);
});

test('回话路由增删排序随共用设置保存，生图规划保持独立', async () => {
  const catalog = providers(); catalog[0].models.push({ id: 'other', vision: false });
  await withPanel(async ({ doc, els, panel, calls, saved }) => {
    pickRoute(doc, els, 'reply', 'p1', 'other');
    pickRoute(doc, els, 'reply', 'p2');
    assert.equal(doc.getElementById('notify-llm-reply-route-0-up').disabled, true);
    assert.equal(doc.getElementById('notify-llm-reply-route-2-down').disabled, true);
    doc.getElementById('notify-llm-reply-route-2-up').click();
    doc.getElementById('notify-llm-reply-route-1-up').click();
    assert.equal(doc.activeElement.id, 'notify-llm-reply-route-0-choose');
    doc.getElementById('notify-llm-reply-route-1-remove').click();
    assert.deepEqual(routeValues(els.replyRoutes), [pair('p2', 'same'), pair('p1', 'other')]);
    assert.equal(calls.length, 0);
    await els.saveConfig.click();
    assert.deepEqual(calls[0].body.config.llm.reply_routes, [route('p2'), route('p1', 'other')]);
    assert.equal(Object.hasOwn(calls[0].body.config.llm,'planner_routes'),false);
    assert.equal(calls[0].body.config.llm.vision_provider, 'p2');
    panel.update(saved());
    assert.equal(panel.state.dirty, false);
    assert.deepEqual(routeValues(els.replyRoutes), [pair('p2', 'same'), pair('p1', 'other')]);
  }, { providers: catalog, llm: { ...roleConfig, reply_routes: [route('p1')], planner_routes: [] } });
});

test('编辑回话保留显式线路，普通设置和 Image View 保存不写图片插件设置', async () => {
  const catalog = [...providers(), { ...providers()[0], id: 'p3' }];
  await withPanel(async ({ doc, els, calls }) => {
    assert.deepEqual(routeValues(els.replyRoutes), [pair('p1', 'same'), pair('p3', 'same')]);
    pickRoute(doc, els, 'reply', 'p2');
    await els.saveConfig.click();
    assert.deepEqual(calls[0].body.config.llm.reply_routes, [route('p1'), route('p3'),route('p2')]);
    assert.equal(Object.hasOwn(calls[0].body.config.llm,'planner_routes'),false);
  }, { providers: catalog, llm: { ...roleConfig, reply_routes: [route('p1'), route('p3')] } });
  await withPanel(async ({ els, calls }) => {
    els.pins.value = '保留当前运行线路'; els.pins.dispatch('input');
    choose(els.visionModel, '');
    await els.saveConfig.click();
    assert.deepEqual(calls[0].body.config.llm.reply_routes, [route('p1')]);
    assert.equal(Object.hasOwn(calls[0].body.config.llm, 'planner_routes'), false);
  });
});

test('删除最后一条线路保存空组，新增选择器不显示自动或重复 pair', async () => {
  await withPanel(async ({ doc, els, panel, calls }) => {
    els.modelChoose.click();
    assert.deepEqual(els.providerBrowserList.children.filter(child => child.dataset.pair !== undefined).map(child => child.dataset.pair), [pair('p2', 'same')]);
    els.providerBrowserClose.click();
    doc.getElementById('notify-llm-reply-route-0-remove').click();
    assert.equal(doc.activeElement, els.modelChoose);
    assert.deepEqual(routeValues(els.replyRoutes), []);
    await els.saveConfig.click();
    assert.deepEqual(calls[0].body.config.llm.reply_routes, []);
    assert.deepEqual(panel.state.view.replyRoutes, []);
    assert.match(els.replyRoutesSummary.textContent, /回话不可用/);
    assert.deepEqual(routeValues(els.replyRoutes), []);
  });
});

test('失效线路保持原 pair，writer 变化锁定每个路由按钮并拒绝旧选择器 intent', async () => {
  await withPanel(async ({ doc, els, panel, calls }) => {
    assert.match(els.replyRoutes.textContent, /removed.*已移除/);
    const original = routeValues(els.replyRoutes);
    panel.status({ openid_writer: { node_id: 'remote', is_local: false } });
    assert.equal(els.replyRoutes.querySelectorAll('button').every(button => button.disabled), true);
    doc.getElementById('notify-llm-reply-route-0-remove').click();
    assert.deepEqual(routeValues(els.replyRoutes), original);
    panel.status({ openid_writer: { node_id: 'local', is_local: true } });
    els.modelChoose.click();
    const option = els.providerBrowserList.children.find(child => child.dataset.pair === pair('p2', 'same'));
    panel.update({ ...data({ ...roleConfig, reply_routes: [route('removed'), route('p1')], planner_routes: [] }),
      shared_edit: remoteMetadata('local', 'b') });
    option.click();
    assert.deepEqual(routeValues(els.replyRoutes), original);
    assert.equal(panel.state.dirty, false);
    assert.equal(calls.length, 0);
  }, { llm: { ...roleConfig, reply_routes: [route('removed'), route('p1')], planner_routes: [] } });
});

test('路由保存成功响应缺字段时保留待核对状态，只以相同顺序完整回读确认', async () => {
  let submitted;
  await withPanel(async ({ doc, els, panel, calls }) => {
    pickRoute(doc, els, 'reply', 'p2');
    await els.saveConfig.click();
    assert.ok(panel.state.commonPending);
    assert.equal(panel.state.dirty, true);
    await els.saveConfig.click();
    assert.equal(calls.length, 1);
    panel.update(data({ ...submitted, reply_routes: [...submitted.reply_routes].reverse() }, providers(), 12));
    assert.ok(panel.state.commonPending);
    assert.deepEqual(routeValues(els.replyRoutes), [pair('p1', 'same'), pair('p2', 'same')]);
    panel.update(data(submitted, providers(), 12));
    assert.equal(panel.state.commonPending, null);
    assert.equal(panel.state.dirty, false);
    assert.equal(Object.hasOwn(submitted,'planner_routes'),false);
  }, { respond: request => {
    submitted = request.body.config.llm;
    const incomplete = { ...submitted }; delete incomplete.reply_routes;
    return response(200, { success: true, data: data(incomplete, providers(), 12) });
  } });
});

test('409 比较显示服务器回话路由，图片插件设置保持独立', async () => {
  const current = { ...roleConfig, reply_routes: [route('p2'), route('p1')], planner_routes: [route('p1')],
    image_generation: { enabled: false, provider_id: 'p1', model_id: 'saved-image', per_group_hourly: 12 } };
  await withPanel(async ({ doc, els, panel, calls }) => {
    pickRoute(doc, els, 'reply', 'p2');
    await els.saveConfig.click();
    const comparison = doc.getElementById('notify-llm-conflict-current');
    assert.equal(comparison.hidden, false);
    const displayed = JSON.parse(comparison.querySelector('pre').textContent);
    assert.deepEqual(displayed['回话路由组'], current.reply_routes);
    assert.equal(Object.hasOwn(displayed,'生图规划路由组'),false);
    assert.equal(Object.hasOwn(displayed,'图片生成'),false);
    assert.deepEqual(routeValues(els.replyRoutes), [pair('p1', 'same'), pair('p2', 'same')]);
    assert.equal(panel.state.commonRevision, 11);
    window.confirm = () => false;
    await els.saveConfig.click();
    assert.equal(calls.length, 1);
  }, { reloadData: () => data(current, providers(), 19),
    respond: () => response(409, { success: false, data: { code: 'revision_conflict' } }) });
});

test('相同修订的新 writer 比较替换旧快照，原回话路由草稿不换绑定', async () => {
  const original = remoteMetadata('ny', 'b');
  const moved = remoteMetadata('jp', 'c');
  await withPanel(async ({ doc, els, panel, calls }) => {
    pickRoute(doc, els, 'reply', 'p2');
    panel.update({ ...data({ ...roleConfig, pins: ['原保存节点'], reply_routes: [route('p1')],
      planner_routes: [route('p1')] }, providers(), 12), shared_edit: original });
    const comparison = doc.getElementById('notify-llm-conflict-current');
    assert.deepEqual(JSON.parse(comparison.querySelector('pre').textContent)['置顶内容'], ['原保存节点']);
    const current = { ...roleConfig, pins: ['新保存节点'], reply_routes: [], planner_routes: [],
      image_generation: { enabled: false, provider_id: 'p1', model_id: 'new-writer-image', per_group_hourly: 9 } };
    panel.status({ openid_writer: { node_id: 'jp', is_local: false } });
    panel.update({ ...data(current, providers(), 12), shared_edit: moved });
    const displayed = JSON.parse(comparison.querySelector('pre').textContent);
    assert.deepEqual(displayed['置顶内容'], ['新保存节点']);
    assert.equal(displayed['保存节点'], 'jp');
    assert.deepEqual(displayed['回话路由组'], []);
    assert.equal(Object.hasOwn(displayed,'生图规划路由组'),false);
    assert.equal(Object.hasOwn(displayed,'图片生成'),false);
    assert.deepEqual(panel.state.commonBinding, original.binding);
    assert.equal(panel.state.commonRevision, 11);
    assert.deepEqual(routeValues(els.replyRoutes), [pair('p1', 'same'),pair('p2', 'same')]);
    assert.equal(calls.length, 0);
  }, { sharedWire: true, sharedMetadata: original, status: { openid_writer: { node_id: 'ny', is_local: false } } });
});

test('用量导航打开 planner 和图片设置时保留普通模型目录草稿', async () => {
  const pluginFixture=createPluginFixture();
  const shared=remoteMetadata('ny','a');
  const html=await readFile(new URL('../src/index.html',import.meta.url),'utf8');
  await withPanel(async ({ doc, els, panel, calls }) => {
    for(const [,tag,id]of html.matchAll(/<([a-z]+)[^>]*\bid="(notify-plugin-[^"]+)"[^>]*>/g)){
      const node=doc.createElement(tag);node.id=id;
    }
    panel.openModelEditor({ providerId: 'p1', modelId: 'same' });
    doc.getElementById('notify-llm-model-ctx-p1-0').value = '64k';
    assert.equal(panel.openModelEditor({ role: 'image_generation', returnTo: 'analytics' }), true);
    for(let index=0;index<30&&doc.getElementById('notify-plugin-detail-title').textContent!=='图片生成';index++)await new Promise(resolve=>setImmediate(resolve));
    assert.equal(doc.getElementById('notify-plugin-detail-title').textContent,'图片生成');
    assert.equal(panel.openModelEditor({ role: 'planner', returnTo: 'analytics' }), true);
    for(let index=0;index<5;index++)await new Promise(resolve=>setImmediate(resolve));
    assert.equal(panel.state.editingProvider, 'p1');
    assert.equal(doc.getElementById('notify-llm-model-ctx-p1-0').value, '64k');
    assert.equal(els.modelReturn.hidden, false);
    assert.equal(doc.getElementById('notify-plugin-return-usage').hidden,false);
    assert.equal(doc.getElementById('notify-plugin-image-config').hidden,false);
    assert.equal(calls.length,3);assert.ok(calls.every(call=>call.body.operation==='plugin_read'));
  },{sharedWire:true,sharedMetadata:shared,status:{openid_writer:{node_id:'ny',is_local:false}},respond:request=>{
    const [status,body]=pluginFixture.route(request.body.operation,request.body.payload);
    return response(status,{...body,shared_edit:shared});
  }});
});

test('媒体路由说明随模型草稿变化，无看图能力时保留文字和可用字幕说明', async () => {
  await withPanel(async ({ els, calls }) => {
    assert.match(els.modelRolesHelp.textContent, /图片、动图采样和视频抽帧先由 Image View 模型理解/);
    choose(els.model, pair('p2', 'same'));
    assert.match(els.modelRolesHelp.textContent, /视频抽帧会直接交给它/);
    choose(els.model, pair('p1', 'same'));
    choose(els.visionModel, '');
    assert.match(els.modelRolesHelp.textContent, /未设置 Image View.*仅按可用文字.*不读取图片或视频画面/);
    assert.match(els.modelRolesHelp.textContent, /B站视频.*能取得.*现有字幕/);
    choose(els.visionModel, pair('missing', 'same'));
    assert.match(els.modelRolesHelp.textContent, /Image View 选择暂不可用.*不读取图片或视频画面/);
    assert.doesNotMatch(els.modelRolesHelp.textContent, /会直接交给它|先由 .* 看懂/);
    assert.equal(calls.length, 0, 'changing role help does not probe or save');
  });
  const catalog = providers();
  catalog[0].api_key_set = false;
  catalog.push({ id: 'p3', name: '示例备用提供商 003', base_url: 'https://fallback.example/v1', api_key_set: true,
    models: [{ id: 'text', vision: false }] });
  assert.match(modelRolesHelp(catalog, [route('p1'), route('p3', 'text')], pair('p2', 'same')), /暂不可用.*视频抽帧先由 示例图片提供商 002 看懂.*示例备用提供商 003 回话/);
  assert.match(modelRolesHelp([], []), /未选择回话线路.*回话已关闭/);
  assert.match(modelRolesHelp([], [route('p1')]), /尚无可用的回话模型/);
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

test('实际选择保存发送路由与 Image View pair，回读保留提供商身份且不夹带凭据', async () => {
  await withPanel(async ({ els, panel, calls, saved }) => {
    assert.match(els.modelSelected.textContent, /001/); assert.match(els.visionSelected.textContent, /002/);
    assert.match(els.modelRolesHelp.textContent, /先由 Image View 模型理解，再交给回话模型/);
    choose(els.model, pair('p2', 'same')); choose(els.visionModel, pair('p2', 'same'));
    await els.saveConfig.click();
    assert.equal(calls.length, 1);
    assert.equal(calls[0].body.expected_revision, 11);
    for (const [field, value] of Object.entries({ ...roleConfig, reply_routes: [route('p2')] })) assert.deepEqual(calls[0].body.config.llm[field], value);
    assert.equal(JSON.stringify(calls).includes('api_key'), false);
    assert.deepEqual(saved().config.llm.reply_routes, [route('p2')]);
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

test('可搜索线路更换使用精确 pair，只有保存路由组才发请求', async () => {
  await withPanel(async ({ doc, els, panel, calls }) => {
    doc.getElementById('notify-llm-reply-route-0-choose').click();
    assert.equal(els.providerBrowser.hidden, false);
    els.providerBrowserSearch.value = '002';
    els.providerBrowserSearch.dispatch('input');
    const option = els.providerBrowserList.children.find(child => child.dataset.pair === pair('p2', 'same'));
    assert.ok(option);
    option.click();
    assert.equal(els.providerBrowser.hidden, true);
    assert.equal(els.model.value, pair('p2', 'same'));
    assert.match(doc.getElementById('notify-llm-reply-route-0-choose').textContent, /002/);
    assert.equal(doc.activeElement.id, 'notify-llm-reply-route-0-choose');
    assert.equal(panel.state.dirty, true);
    assert.equal(calls.length, 0);
    await els.saveConfig.click();
    assert.equal(Object.hasOwn(calls[0].body.config.llm, 'model_provider'), false);
    assert.equal(Object.hasOwn(calls[0].body.config.llm, 'model'), false);
    assert.deepEqual(calls[0].body.config.llm.reply_routes, [route('p2')]);
  });
});

test('预设目录搜索和自定义入口只打开草稿，不改变角色或联网', async () => {
  await withPanel(async ({ doc, els, panel, calls }) => {
    els.providerAdd.click();
    assert.equal(panel.state.editingProvider, null);
    assert.equal(els.providerBrowserList.children.length, LLM_PRESETS.length + 1);
    els.providerBrowserSearch.value = '自定义';
    els.providerBrowserSearch.dispatch('input');
    assert.equal(els.providerBrowserList.children.length, 1);
    els.providerBrowserList.children[0].click();
    assert.equal(panel.state.editingProvider, '__new__');
    assert.equal(doc.getElementById('notify-llm-provider-name-__new__').value, '');
    assert.equal(els.model.value, pair('p1', 'same'));
    assert.equal(calls.length, 0);
  });
});

test('模型规格深链精确定位并保留当前草稿；取消换卡不丢原始容量和密钥', async () => {
  await withPanel(async ({ doc, els, panel, calls }) => {
    assert.equal(panel.openModelEditor({ providerId: 'p2', modelId: 'same', returnTo: 'analytics' }), true);
    assert.equal(panel.state.editingProvider, 'p2');
    assert.equal(doc.getElementById('notify-llm-model-row-p2-0').open, true);
    assert.equal(els.modelReturn.hidden, false);
    doc.getElementById('notify-llm-model-ctx-p2-0').value = 'invalid-capacity';
    doc.getElementById('notify-llm-provider-key-p2').value = 'staged-only';
    globalThis.window.confirm = () => false;
    assert.equal(panel.openModelEditor({ providerId: 'p1', modelId: 'same' }), false);
    assert.equal(panel.state.editingProvider, 'p2');
    assert.equal(doc.getElementById('notify-llm-model-ctx-p2-0').value, 'invalid-capacity');
    assert.equal(panel.state.providerKeys.get('p2'), 'staged-only');
    assert.equal(panel.openModelEditor({ providerId: 'deleted', modelId: 'same' }), false);
    assert.match(els.providerError.textContent, /已从提供商目录移除/);
    assert.equal(calls.length, 0);
  });
});

test('完整回读保留正在编辑的提供商输入，展开状态不影响字段收集', async () => {
  await withPanel(async ({ doc, panel }) => {
    panel.openModelEditor({ providerId: 'p1', modelId: 'same' });
    const input = doc.getElementById('notify-llm-model-ctx-p1-0');
    input.value = '64k';
    const details = doc.getElementById('notify-llm-model-row-p1-0');
    details.open = false;
    details.dispatch('toggle');
    doc.getElementById('notify-llm-provider-key-p1').value = 'staged-reload';
    panel.update(data(roleConfig, providers(), 21));
    assert.equal(doc.getElementById('notify-llm-model-ctx-p1-0').value, '64k');
    assert.equal(doc.getElementById('notify-llm-model-row-p1-0').open, false);
    assert.equal(panel.state.providerKeys.get('p1'), 'staged-reload');
    assert.equal(panel.state.view.revision, 21);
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

test('模型 token 输入支持十进制 k/m，严格拒绝截断、小数 token 和越界', () => {
  for (const [input, expected] of [['32k', 32000], ['1m', 1000000], ['1.5M', 1500000],
    [' 128 K ', 128000], ['1.024k', 1024], ['0.001024m', 1024], ['8192', 8192]]) {
    assert.deepEqual(parseModelTokens(input, true), { value: expected, error: '' }, input);
  }
  assert.deepEqual(parseModelTokens('', true), { value: 0, error: '' });
  assert.deepEqual(parseModelTokens('0', true), { value: 0, error: '' });
  for (const input of ['32kb', '1e6', '-32k', 'NaN', '1.0245k', '1023', '2.001m', '9007199254740993']) {
    assert.equal(parseModelTokens(input, true).value, null, input);
    assert.ok(parseModelTokens(input, true).error, input);
  }
  for (const input of ['', '0', '1.001m', '2.5']) assert.ok(parseModelTokens(input).error, input);
  assert.equal(parseModelTokens('32K').value, 32000);
  assert.equal(modelTokensInput(0, true), '');
  assert.equal(modelTokensInput(32000), '32k');
  assert.equal(modelTokensInput(1000000), '1m');
  assert.equal(modelTokensInput(8192), '8192');
  assert.equal(modelTokensHint('1m', true), '1,000,000 tokens');
  assert.match(modelTokensHint('', true), /未填写.*未知/);
});

test('提供商模型 token 的文本草稿在重绘后保留，API 只接收整数', () => {
  const source = providers()[0];
  source.models[0] = { ...source.models[0], context_window: 32000, max_tokens: 8000,
    token_input: { context_window: '32k', max_tokens: '8k' } };
  const cloned = cloneProvider(source);
  assert.deepEqual(cloned.models[0].token_input, source.models[0].token_input);
  assert.deepEqual(validateProviders([cloned]), []);
  const payload = providersPayload([cloned], new Map())[0].models[0];
  assert.equal(payload.context_window, 32000);
  assert.equal(payload.max_tokens, 8000);
  assert.equal(Object.hasOwn(payload, 'token_input'), false);
  cloned.models[0].token_input.context_window = '32oops';
  assert.match(validateProviders([cloned])[0], /上下文窗口/);
  assert.equal(source.models[0].token_input.context_window, '32k');
});

test('未知上下文显示留空；输入 shorthand 更新实际值并以整数保存', async () => {
  await withPanel(async ({ doc, calls }) => {
    doc.getElementById('notify-llm-provider-edit-p1').click();
    const context = doc.getElementById('notify-llm-model-ctx-p1-0');
    const output = doc.getElementById('notify-llm-model-max-p1-0');
    assert.equal(context.type, 'text');
    assert.equal(context.value, '');
    assert.match(context.placeholder, /未填写/);
    context.value = '1m'; context.dispatch('input');
    output.value = '32k'; output.dispatch('input');
    assert.equal(doc.getElementById(`${context.id}-hint`).textContent, '1,000,000 tokens');
    assert.equal(context.getAttribute('aria-invalid'), 'false');
    await doc.getElementById('notify-llm-provider-save-p1').click();
    const body = calls[0].body;
    assert.equal(body.expected_revision, 11);
    assert.equal(body.expected_secret_revision, 3);
    assert.equal(body.providers[0].models[0].context_window, 1000000);
    assert.equal(body.providers[0].models[0].max_tokens, 32000);
    assert.equal(Object.hasOwn(body.providers[0].models[0], 'token_input'), false);
    assert.equal(Object.hasOwn(body.providers[0], 'api_key'), false);
  });
});

test('无效 token 输入阻止网络保存并跨思考档和新增模型重绘保留', async () => {
  await withPanel(async ({ doc, panel, calls, els }) => {
    doc.getElementById('notify-llm-provider-edit-p1').click();
    const context = doc.getElementById('notify-llm-model-ctx-p1-0');
    context.value = '32garbage'; context.dispatch('input');
    assert.equal(context.getAttribute('aria-invalid'), 'true');
    await doc.getElementById('notify-llm-provider-save-p1').click();
    assert.equal(calls.length, 0);
    assert.match(els.providerError.textContent, /上下文窗口/);
    doc.getElementById('notify-llm-model-efforts-p1-0').click();
    assert.equal(doc.getElementById(context.id).value, '32garbage');
    doc.getElementById('notify-llm-provider-add-model-p1').click();
    assert.equal(doc.getElementById(context.id).value, '32garbage');
    assert.equal(panel.state.expandedModels.has('p1:1'), false, 'new models start with ordinary fields');
    assert.equal(doc.getElementById('notify-llm-model-ctx-p1-1').value, '');
    await doc.getElementById('notify-llm-provider-save-p1').click();
    assert.equal(calls.length, 0);
  });
});

test('模型容量 shorthand 在版本冲突后保留，与密钥草稿一起使用新 revision 重试', async () => {
  let attempts = 0;
  await withPanel(async ({ doc, panel, calls }) => {
    doc.getElementById('notify-llm-provider-edit-p1').click();
    const contextId = 'notify-llm-model-ctx-p1-0';
    const outputId = 'notify-llm-model-max-p1-0';
    doc.getElementById(contextId).value = '1M';
    doc.getElementById(outputId).value = '32k';
    panel.state.providerKeys.set('p1', 'synthetic-model-editor-key');
    await doc.getElementById('notify-llm-provider-save-p1').click();
    assert.equal(panel.state.editingProvider, 'p1');
    assert.equal(doc.getElementById(contextId).value, '1M');
    assert.equal(doc.getElementById(outputId).value, '32k');
    assert.equal(panel.state.providerKeys.get('p1'), 'synthetic-model-editor-key');
    await doc.getElementById('notify-llm-provider-save-p1').click();
    assert.equal(calls[1].body.expected_revision, 19);
    assert.equal(calls[1].body.providers[0].models[0].context_window, 1000000);
    assert.equal(calls[1].body.providers[0].models[0].max_tokens, 32000);
  }, {
    reloadData: () => data(roleConfig, providers(), 19),
    respond: request => {
      if (attempts++ === 0) return response(409, { success: false, data: { code: 'revision_conflict' } });
      return response(200, { success: true, data: { providers: request.body.providers, revision: 20, secret_revision: 4 } });
    },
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
