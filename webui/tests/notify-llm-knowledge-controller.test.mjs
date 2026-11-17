import test from 'node:test';
import assert from 'node:assert/strict';

if (!globalThis.document) globalThis.document = { addEventListener() {} };
const { bindKnowledgeManager } = await import('../src/js/notify-llm-knowledge-forms.js');
const { renderKnowledgeManager } = await import('../src/js/notify-llm-knowledge-cards.js');
const { KNOWLEDGE_IDS, knowledgeDraftDirty } = await import('../src/js/notify-llm-knowledge-view.js');
const { llmPatch } = await import('../src/js/notify-llm-view.js');

class Element {
  constructor(tag = 'div') {
    this.tagName = tag.toUpperCase(); this.children = []; this.listeners = new Map(); this.dataset = {};
    this.value = ''; this.checked = false; this.disabled = false; this.hidden = false; this.readOnly = false; this._text = '';
  }
  set textContent(value) { this._text = String(value ?? ''); this.children = []; }
  get textContent() { return this._text + this.children.map(child => child.textContent).join(''); }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; this._text = ''; }
  setAttribute(name, value) { this[name] = value; }
  addEventListener(type, handler) { this.listeners.set(type, handler); }
  dispatch(type) { return this.listeners.get(type)?.({ target: this }); }
  click() { return this.dispatch('click'); }
  focus() { document.activeElement = this; }
  scrollIntoView() {}
  querySelectorAll(selector) {
    const descendants = node => node.children.flatMap(child => [child, ...descendants(child)]);
    return descendants(this).filter(node => selector.split(',').some(part => {
      const query = part.trim();
      return query === '[data-knowledge-write]' ? Object.hasOwn(node.dataset, 'knowledgeWrite')
        : query === 'input:checked' ? node.tagName === 'INPUT' && node.checked : query === 'input' && node.tagName === 'INPUT';
    }));
  }
}

const binding={writer:'ny',namespace:'a'.repeat(64)};
const metadata={version:1,writable:true,writer:binding.writer,binding};
const reply = (status, data, message = '', shared_edit=metadata) => ({ status, ok: status < 300, text: async () => JSON.stringify({ success: status < 300, data, message, shared_edit }) });
const initial = () => ({ id: 'existing', title: '原文档', filename: '说明.md', kind: 'document', revision: 4,
  scope: { all_assistant_groups: true }, body: '原文内容' });
const change = (element, value) => { element.value = value; return element.dispatch('input'); };

async function harness(run, options = {}) {
  const original = { document: globalThis.document, window: globalThis.window, fetch: globalThis.fetch };
  const nodes = new Map(Object.values(KNOWLEDGE_IDS).map(id => [id, new Element()]));
  const descendants=node=>node.children.flatMap(child=>[child,...descendants(child)]);
  const doc = { createElement: tag => new Element(tag), getElementById: id => nodes.get(id)||[...nodes.values()].flatMap(descendants).find(node=>node.id===id), addEventListener() {} };
  const els = Object.fromEntries(Object.entries(KNOWLEDGE_IDS).map(([key, id]) => [key, nodes.get(id)]));
  const view = { ready: true, sharedEdit:metadata, knowledge: [initial()], assistantGroups: [{ local_id: 1, label: '群一' }, { local_id: 2, label: '群二' }],
    packs: [{ id: 'pack', title: '资料包', files: [{ path: '说明.md', selectable: true }] }] };
  const state = { busy: false, writer: { writable: options.writable !== false } };
  const calls = [], confirmations = [];
  let documentData = initial(), reloads = 0, dirtyMarks = 0, manager;
  globalThis.document = doc;
  globalThis.window = { confirm: text => { confirmations.push(text); return options.confirm?.() ?? true; } };
  globalThis.fetch = async (path, request = {}) => {
    const call = { path: String(path), method: request.method || 'GET', body: JSON.parse(request.body || '{}') };
    if(call.path.startsWith('/api/notify/shared/')){
      const wire=call.body;call.wire={path:call.path,method:call.method,...wire};
      const routes={knowledge_preview:['POST','/api/notify/llm/preview'],knowledge_document:['GET',`/api/notify/llm/knowledge/documents/${wire.payload.id}`],knowledge_list:['GET','/api/notify/llm/knowledge'],
        knowledge_create:['POST','/api/notify/llm/knowledge/documents'],knowledge_save:['PUT',`/api/notify/llm/knowledge/documents/${wire.payload.id}`],pack_import:['POST','/api/notify/llm/packs/import']};
      assert.ok(routes[wire.operation],`unexpected shared operation ${wire.operation}`);
      [call.method,call.path]=routes[wire.operation];call.body=wire.operation==='knowledge_save'?wire.payload.body:wire.payload;
    }
    calls.push(call);
    const override = await options.respond?.(call, documentData);
    if (override) return override;
    if (call.method === 'GET') return reply(200, { document: documentData, body: documentData.body });
    if (call.path.endsWith('/preview')) return reply(200, {selected:[],omitted:[],query_limited:false});
    documentData = { ...documentData, ...call.body, title: call.body.title || call.body.filename, revision: documentData.revision + 1,
      scope: { all_assistant_groups: true } };
    return reply(200, { document: documentData });
  };
  const render = () => renderKnowledgeManager(doc, els, view, state, manager.handlers, state.busy);
  manager = bindKnowledgeManager({ doc, state, getView: () => view, render, setBusy: value => { state.busy = value; },
    onDirty() { dirtyMarks++; }, reload: async () => { reloads++; }, canWrite: () => state.writer.writable, writeHint: () => '由 remote 管理，只读。' });
  manager.wire(); render();
  try { await run({ els, state, view, manager, calls, confirmations, reloads: () => reloads, dirtyMarks: () => dirtyMarks, render }); }
  finally { Object.assign(globalThis, original); }
}

test('remote knowledge allows open, download, filtering, preview and close while preventing writes', async () => {
  await harness(async ({ els, state, manager, calls }) => {
    await manager.handlers.openKnowledgeFile('existing');
    assert.equal(els.knowledgeEditorBody.readOnly, true);
    assert.equal(els.knowledgeEditorBody.disabled, false);
    assert.equal(els.knowledgeEditorSave.disabled, true);
    assert.equal(els.knowledgeFilter.disabled, false);
    assert.equal(els.knowledgeImportPack.disabled, false);
    assert.equal(els.knowledgeImportSubmit.disabled, true);
    const actions = els.knowledgeList.children.at(-1).children.at(-1).children;
    assert.equal(actions[0].disabled, false);
    assert.equal(actions[1].textContent, '下载');
    assert.equal(actions[1].href, undefined);
    assert.equal(actions[2].disabled, true);
    await els.knowledgeEditorSave.click();
    await els.knowledgeNew.click();
    await els.knowledgeImportSubmit.click();
    assert.equal(calls.length, 1);
    els.knowledgeFilter.value = 'glossary'; els.knowledgeFilter.dispatch('change');
    assert.equal(state.knowledgeFilter, 'glossary');
    els.knowledgePreviewText.value = '原文'; await els.knowledgePreviewRun.click();
    assert.equal(calls.at(-1).path, '/api/notify/llm/preview');
    await els.knowledgeEditorCancel.click(); assert.equal(state.knowledgeDraft, null);
    state.writer.writable = true; manager.availabilityChanged();
    assert.equal(els.knowledgeImportSubmit.disabled, false);
  }, { writable: false });
});

test('missing source removal edits only the source draft and survives the settings payload without deleting content', async () => {
  await harness(async ({ els, state, view, manager, calls, dirtyMarks, render }) => {
    view.knowledgeSources={existing:{reply:'off',caption:false},'pack:pack':{reply:'priority_excerpt',caption:true},
      removed:{reply:'off',caption:false},'pack:missing':{reply:'on_demand',caption:true}};
    state.knowledgeSourceDraft={...view.knowledgeSources,existing:{reply:'priority_excerpt',caption:false}};
    state.knowledgePreview=[{label:'先前预览',items:1,lines:['旧内容']}];
    await manager.handlers.openKnowledgeFile('existing');
    change(els.knowledgeEditorBody,'保留编辑中的正文');
    const draft=state.knowledgeDraft, baseline=draft.baseline;
    const row=els.knowledgeList.children.find(item=>item.dataset.sourceKey==='removed');
    assert.match(row.textContent,/来源标识：removed/);
    assert.match(row.textContent,/移除来源后，请保存群助手设置/);
    assert.doesNotMatch(row.textContent,/已导入 0 份文档/);
    const remove=row.children.at(-1).children[0];
    assert.equal(remove.textContent,'移除来源');
    assert.equal(remove.disabled,false);
    await remove.click();
    assert.equal(dirtyMarks(),1);
    assert.equal(calls.length,1);
    assert.equal(calls[0].method,'GET');
    assert.equal(state.knowledgeDraft,draft);assert.equal(draft.baseline,baseline);
    assert.equal(draft.body,'保留编辑中的正文');assert.equal(draft.revision,4);
    assert.equal(state.knowledgePreview,null);
    assert.ok(Object.hasOwn(view.knowledgeSources,'removed'));
    assert.ok(!els.knowledgeList.children.some(item=>item.dataset.sourceKey==='removed'));
    const remaining={existing:{reply:'priority_excerpt',caption:false},'pack:pack':{reply:'priority_excerpt',caption:true},'pack:missing':{reply:'on_demand',caption:true}};
    assert.deepEqual(manager.rules(),remaining);
    assert.deepEqual(llmPatch({knowledgeSources:manager.rules()}).knowledge_sources,remaining);
    manager.updated();render();
    assert.ok(!els.knowledgeList.children.some(item=>item.dataset.sourceKey==='removed'));
    await els.knowledgeList.children.find(item=>item.dataset.sourceKey==='pack:missing').children.at(-1).children[0].click();
    assert.equal(Object.hasOwn(manager.rules(),'pack:missing'),false);
    assert.deepEqual(manager.rules()['pack:pack'],{reply:'priority_excerpt',caption:true});
    assert.equal(calls.length,1);
  });
});

test('source changes retain keyboard focus and removing a missing source focuses the next usable row', async () => {
  await harness(async ({ els, view, render, calls }) => {
    view.knowledgeSources={existing:{reply:'on_demand',caption:false},missing:{reply:'off',caption:false}};
    render();
    const select=els.knowledgeList.children.find(row=>row.dataset.sourceKey==='existing').children[1].children[1];
    select.focus();select.value='priority_excerpt';select.dispatch('change');
    const focused=document.activeElement;
    assert.notEqual(focused,select);
    assert.equal(focused.dataset.sourceKey,'existing');
    assert.equal(focused.value,'priority_excerpt');
    assert.match(focused['aria-label'],/回话用法.*原文档/);
    const caption=els.knowledgeList.children.find(row=>row.dataset.sourceKey==='existing').children[2].children[0];
    caption.focus();caption.checked=true;caption.dispatch('change');
    assert.equal(document.activeElement.dataset.knowledgeSourceFocus,'1');
    assert.equal(document.activeElement.checked,true);
    const remove=els.knowledgeList.children.find(row=>row.dataset.sourceKey==='missing').children[3].children[0];
    remove.focus();await remove.click();
    assert.notEqual(document.activeElement,remove);
    assert.ok(els.knowledgeList.children.some(row=>row.dataset.sourceKey===document.activeElement.dataset.sourceKey));
    assert.equal(calls.length,0);
  });
});

test('knowledge preview discards late changed-input responses and retains a valid prior preview on failure',async()=>{
  let resolvePreview;let previews=0;
  const data={selected:[{source_key:'existing',revision:4,attribution:'原文档',text:'完整参考内容'}],omitted:[{source_key:'large',reason:'oversize'}],query_limited:true};
  await harness(async({els,state,calls})=>{
    els.knowledgePreviewGroup.value='1';els.knowledgePreviewText.value='原先的问题';const pending=els.knowledgePreviewRun.click();await new Promise(resolve=>setImmediate(resolve));
    els.knowledgePreviewText.value='后来的问题';els.knowledgePreviewText.dispatch('input');resolvePreview(reply(200,data));await pending;
    assert.equal(state.knowledgePreview,null);assert.deepEqual(calls[0].body,{text:'原先的问题',local_id:1,caption:false});assert.deepEqual(calls[0].wire.binding,binding);
    await els.knowledgePreviewRun.click();assert.match(els.knowledgePreviewResult.textContent,/完整参考内容/);assert.match(els.knowledgePreviewResult.textContent,/超过容量/);assert.match(els.knowledgePreviewResult.textContent,/覆盖有限/);
    await els.knowledgePreviewRun.click();assert.match(els.knowledgePreviewResult.textContent,/上次成功预览/);assert.equal(state.knowledgePreviewRequest.text,'后来的问题');
  },{respond:call=>call.path.endsWith('/preview')?++previews===1?new Promise(resolve=>{resolvePreview=resolve;}):previews===2?reply(200,data):reply(503,{},'暂时不能预览'):null});
});

test('missing source removal controls and direct handler obey writer, busy and pending publication guards', async () => {
  await harness(async ({ els, state, view, manager, calls, dirtyMarks, render }) => {
    view.knowledgeSources={removed:{reply:'off',caption:false}};
    for(const guard of ['readonly','busy','pending']) {
      state.writer.writable=guard!=='readonly';state.busy=guard==='busy';
      state.knowledgePublicationPending=guard==='pending' ? {id:'existing'} : null;
      render();
      const row=els.knowledgeList.children.find(item=>item.dataset.sourceKey==='removed');
      const controls=row.querySelectorAll('[data-knowledge-write]');
      assert.equal(controls.length,3);
      assert.ok(controls.every(control=>control.disabled),guard);
      await row.children.at(-1).children[0].click();
      manager.handlers.removeKnowledgeSource('removed');
      assert.equal(state.knowledgeSourceDraft,null,guard);
      assert.equal(dirtyMarks(),0,guard);
    }
    state.writer.writable=true;state.busy=false;state.knowledgePublicationPending=null;
    manager.availabilityChanged();
    const row=els.knowledgeList.children.find(item=>item.dataset.sourceKey==='removed');
    assert.ok(row.querySelectorAll('[data-knowledge-write]').every(control=>!control.disabled));
    await row.children.at(-1).children[0].click();
    assert.deepEqual(manager.rules(),{});
    assert.deepEqual(llmPatch({knowledgeSources:manager.rules()}).knowledge_sources,{});
    assert.equal(dirtyMarks(),1);assert.equal(calls.length,0);
  });
});

test('a missing-source button cannot remove settings for content that reappeared after rendering', async () => {
  await harness(async ({ els, state, view, manager, calls, dirtyMarks, render }) => {
    view.knowledgeSources={existing:{reply:'off',caption:false},'pack:pack':{reply:'priority_excerpt',caption:true},
      waiting:{reply:'priority_excerpt',caption:false},'pack:waiting':{reply:'off',caption:false}};
    render();
    const buttons=['waiting','pack:waiting'].map(key=>els.knowledgeList.children.find(item=>item.dataset.sourceKey===key).children.at(-1).children[0]);
    view.knowledge.push({id:'waiting',title:'稍后同步的文档',kind:'document'});
    view.packs.push({id:'waiting',title:'稍后同步的知识包'});
    for(const button of buttons)await button.click();
    for(const key of ['existing','pack:pack','unknown'])manager.handlers.removeKnowledgeSource(key);
    assert.equal(state.knowledgeSourceDraft,null);
    assert.equal(dirtyMarks(),0);assert.equal(calls.length,0);
    render();
    assert.ok(els.knowledgeList.children.every(row=>!row.children.at(-1).textContent.includes('移除来源')));
  });
});

test('initial document read failure is visible outside the hidden editor and clears on successful retry', async () => {
  let reads = 0;
  await harness(async ({ els, state, manager, calls }) => {
    await manager.handlers.openKnowledgeFile('existing');
    assert.equal(state.knowledgeDraft, null);
    assert.equal(els.knowledgeEditor.hidden, true);
    assert.equal(els.knowledgeEditorError.hidden, true);
    assert.equal(els.knowledgeOperationError.hidden, false);
    assert.equal(els.knowledgeOperationError.textContent, '文档读取失败，请稍后重试。');
    assert.equal(state.busy, false);
    await manager.handlers.openKnowledgeFile('existing');
    assert.equal(calls.length, 2);
    assert.ok(calls.every(call => call.method === 'GET'));
    assert.equal(state.knowledgeDraft.id, 'existing');
    assert.equal(els.knowledgeEditor.hidden, false);
    assert.equal(els.knowledgeOperationError.hidden, true);
    assert.equal(els.knowledgeOperationError.textContent, '');
  }, { respond: call => call.method === 'GET' && ++reads === 1
    ? reply(503, {}, '文档读取失败，请稍后重试。') : null });
});

test('knowledge status changes preserve dirty draft, focus and CAS; file save leaves other settings alone', async () => {
  await harness(async ({ els, state, view, manager, calls, reloads }) => {
    await manager.handlers.openKnowledgeFile('existing');
    change(els.knowledgeEditorBody, '未保存内容');
    const draft = state.knowledgeDraft, baseline = draft.baseline;
    const source = els.knowledgeList.children.at(-1);
    const sourceControls = source.querySelectorAll('[data-knowledge-write]');
    assert.equal(sourceControls.length, 3);
    els.knowledgeEditorBody.focus();
    state.writer.writable = false; manager.availabilityChanged();
    assert.equal(els.knowledgeList.children.at(-1), source);
    assert.ok(sourceControls.every(control => control.disabled));
    assert.equal(state.knowledgeDraft, draft); assert.equal(draft.baseline, baseline);
    assert.equal(document.activeElement, els.knowledgeEditorBody);
    assert.equal(els.knowledgeEditorBody.value, '未保存内容');
    await els.knowledgeEditorSave.click(); assert.equal(calls.length, 1);
    state.writer.writable = true; manager.availabilityChanged();
    assert.ok(sourceControls.every(control => !control.disabled));
    await els.knowledgeEditorSave.click();
    assert.equal(calls.at(-1).body.expected_revision, 4);
    assert.equal(reloads(), 0);
    assert.equal(view.knowledge[0].revision, 5);
    assert.equal(knowledgeDraftDirty(state.knowledgeDraft), false);
    assert.match(els.knowledgeEditorResult.textContent, /已保存/);
    change(els.knowledgeEditorBody, '下一次修改');
    assert.equal(els.knowledgeEditorResult.textContent, '');
  });
});

test('catalogue search retains an open dirty document without HTTP or a hidden deletion target', async () => {
  await harness(async ({els,state,manager,calls,render}) => {
    assert.equal(els.knowledgeEditorEmpty.hidden,false);
    await manager.handlers.openKnowledgeFile('existing');
    change(els.knowledgeEditorBody,'保留正在写的内容');
    const draft=state.knowledgeDraft;
    const before=calls.length;
    assert.equal(els.knowledgeEditorEmpty.hidden,true);
    assert.equal(els.knowledgeList.children.find(row=>row.dataset.sourceKey==='existing').dataset.selected,'true');
    change(els.knowledgeQuery,'不匹配');
    assert.equal(els.knowledgeList.children.length,0);
    assert.equal(state.knowledgeDraft,draft);
    assert.equal(els.knowledgeEditorBody.value,'保留正在写的内容');
    assert.equal(calls.length,before);
    change(els.knowledgeQuery,'说明');
    assert.deepEqual(els.knowledgeList.children.map(row=>row.dataset.sourceKey),['existing']);
    render();
    assert.equal(els.knowledgeQuery.value,'说明');
    assert.equal(calls.length,before);
  });
});

test('pending upload reconciliation preserves another dirty editor and its original CAS', async () => {
  const uploaded = { id: 'uploaded', title: '上传.md', filename: '上传.md', kind: 'document', revision: 1,
    scope: { all_assistant_groups: true }, body: '已上传内容' };
  await harness(async ({ els, state, view, manager }) => {
    await manager.handlers.openKnowledgeFile('existing');
    change(els.knowledgeEditorBody, '已有文档的草稿');
    const draft = state.knowledgeDraft, baseline = draft.baseline;
    const error = { body: { data: { code: 'text_publication_pending', outcome: 'committed' } } };
    assert.equal(manager.holdPublication(error, { ...uploaded, id: '', scope: 'all',binding }), true);
    assert.equal(state.knowledgeDraft, draft);
    await els.knowledgeEditorReload.click();
    assert.equal(state.knowledgePublicationPending, null);
    assert.equal(state.knowledgeDraft, draft);
    assert.equal(draft.baseline, baseline);
    assert.equal(draft.revision, 4);
    assert.equal(draft.body, '已有文档的草稿');
    assert.ok(view.knowledge.some(document => document.id === 'uploaded'));
  }, { respond: call => call.path.endsWith('/knowledge') ? reply(200, { docs: [initial(), uploaded] })
    : call.path.endsWith('/uploaded') ? reply(200, { document: uploaded, body: uploaded.body }) : null });
});

test('pack import skipped outcomes are reported beside import controls without false success', async () => {
  await harness(async ({ els, calls }) => {
    await els.knowledgeImportSubmit.click();
    assert.equal(calls.length, 1);
    assert.equal(calls[0].path, '/api/notify/llm/packs/import');
    assert.equal(els.knowledgeOperationError.hidden, false);
    assert.equal(els.knowledgeOperationError.textContent, '已导入 0 个，跳过 1 个。');
  }, { respond: () => reply(200, { imported: [], skipped: [{ path: '说明.md', ok: false, reason: '知识内容等待发布' }] }) });
});

test('knowledge conflict retains text and revision until explicit confirmed reread', async () => {
  let allowDiscard = false;
  await harness(async ({ els, state, manager, calls, confirmations }) => {
    await manager.handlers.openKnowledgeFile('existing');
    change(els.knowledgeEditorBody, '需要保留的草稿');
    els.knowledgeEditorResult.textContent = '陈旧成功';
    await els.knowledgeEditorSave.click();
    assert.equal(els.knowledgeEditorResult.textContent, '');
    assert.equal(state.knowledgeDraft.body, '需要保留的草稿');
    assert.equal(state.knowledgeDraft.revision, 4);
    const before = calls.length;
    await els.knowledgeEditorReload.click();
    assert.equal(calls.length, before); assert.equal(confirmations.length, 1);
    allowDiscard = true; await els.knowledgeEditorReload.click();
    assert.equal(calls.at(-1).method, 'GET');
    assert.equal(state.knowledgeDraft.body, '原文内容');
    assert.equal(knowledgeDraftDirty(state.knowledgeDraft), false);
  }, { confirm: () => allowDiscard, respond: call => call.method === 'PUT' ? reply(409, { code: 'revision_conflict', current_revision: 7 }, '文档已更新，请重新读取。') : null });
});

test('committed pending creation holds repeat writes and Close until explicit full-text reconciliation', async () => {
  let submitted;
  await harness(async ({ els, state, view, calls }) => {
    els.knowledgeNew.click();
    change(els.knowledgeEditorFilename, '已提交.md');
    change(els.knowledgeEditorBody, '已提交内容');
    await els.knowledgeEditorSave.click();
    assert.equal(calls.filter(call => call.method === 'POST').length, 1);
    assert.ok(state.knowledgePublicationPending);
    assert.equal(els.knowledgeEditorBody.readOnly, true);
    await els.knowledgeEditorSave.click(); await els.knowledgeEditorCancel.click(); await els.knowledgeNew.click();
    assert.ok(state.knowledgeDraft);
    assert.equal(els.knowledgeEditorReload.hidden, false);
    assert.equal(calls.filter(call => call.method === 'POST').length, 1);
    await els.knowledgeEditorReload.click();
    assert.equal(state.knowledgePublicationPending, null);
    assert.equal(state.knowledgeDraft.id, 'created');
    assert.equal(state.knowledgeDraft.title, '已提交.md');
    assert.equal(knowledgeDraftDirty(state.knowledgeDraft), false);
    assert.ok(view.knowledge.some(document => document.id === 'created'));
    assert.equal(calls.filter(call => call.method === 'POST').length, 1);
    await els.knowledgeEditorCancel.click(); assert.equal(state.knowledgeDraft, null);
  }, { respond: call => {
    if (call.method === 'POST') {
      submitted = { ...call.body, id: 'created', revision: 1, title: call.body.filename, scope: { all_assistant_groups: true } };
      return reply(503, { code: 'text_publication_pending', outcome: 'committed' }, '知识内容已保存，等待发布');
    }
    return call.path.endsWith('/knowledge') ? reply(200, { docs: [initial(), submitted] }) : reply(200, { document: submitted, body: submitted.body });
  } });
});

test('knowledge draft keeps its original writer namespace when equal revisions arrive from a different node', async () => {
  await harness(async({els,state,view,manager,calls})=>{
    await manager.handlers.openKnowledgeFile('existing');
    change(els.knowledgeEditorBody,'A'.repeat(65536));
    const draft=state.knowledgeDraft;
    const other={writer:'jp',namespace:'b'.repeat(64)};
    view.sharedEdit={version:1,writable:true,writer:'jp',binding:other};
    manager.updated();manager.availabilityChanged();
    await els.knowledgeEditorSave.click();
    assert.equal(calls.length,1);
    assert.equal(state.knowledgeDraft,draft);
    assert.equal(draft.body.length,65536);
    assert.equal(draft.revision,4);
    assert.deepEqual(draft.binding,binding);
    assert.match(els.knowledgeEditorError.textContent,/保存节点或成员版本已变化/);
  });
});

test('unknown knowledge response holds the original binding and does not retry after status updates', async () => {
  let saved=null;
  await harness(async({els,state,view,manager,calls})=>{
    await manager.handlers.openKnowledgeFile('existing');change(els.knowledgeEditorBody,'原节点上的新正文');
    await els.knowledgeEditorSave.click();
    assert.ok(state.knowledgePublicationPending);
    assert.deepEqual(state.knowledgePublicationPending.binding,binding);
    view.sharedEdit={version:1,writable:true,writer:'jp',binding:{writer:'jp',namespace:'b'.repeat(64)}};
    manager.updated();manager.availabilityChanged();await els.knowledgeEditorSave.click();
    assert.equal(calls.filter(call=>call.method==='PUT').length,1);
    await els.knowledgeEditorReload.click();
    assert.deepEqual(calls.at(-1).wire.binding,binding);
    assert.equal(state.knowledgePublicationPending,null);
    assert.equal(state.knowledgeDraft.body,'原节点上的新正文');
    assert.deepEqual(state.knowledgeDraft.binding,binding);
  },{respond:call=>{
    if(call.method==='PUT'){
      saved={...initial(),...call.body,revision:5,scope:{all_assistant_groups:true}};
      return reply(503,{code:'shared_outcome_unknown',outcome:'unknown'},'结果未知');
    }
    return saved?reply(200,{document:saved,body:saved.body}):null;
  }});
});

test('unknown import requires bound read and explicit acceptance without replaying its mutation',async()=>{
  await harness(async({els,state,manager,calls})=>{
    await els.knowledgeImportSubmit.click();
    assert.equal(state.knowledgePublicationPending.kind,'import');
    await els.knowledgeImportSubmit.click();
    assert.equal(calls.length,1);
    await manager.handlers.rereadImport();
    assert.deepEqual(calls.at(-1).wire.binding,binding);
    assert.equal(state.knowledgePublicationPending.checked,true);
    manager.handlers.acceptImportResult();
    assert.equal(state.knowledgePublicationPending,null);
    assert.equal(calls.filter(call=>call.wire.operation==='pack_import').length,1);
  },{respond:call=>call.wire?.operation==='pack_import'
    ?reply(503,{outcome:'unknown'},'导入结果未知')
    :reply(200,{docs:[{...initial(),source_pack:'pack',source_path:'说明.md'}]})});
});

test('ending an unresolved new-document creation cannot repeat Save without a distinct acknowledged intent',async()=>{
  let allowNew=false;
  await harness(async({els,state,manager,calls})=>{
    await els.knowledgeNew.click();change(els.knowledgeEditorFilename,'unknown.md');change(els.knowledgeEditorBody,'retained draft');
    await els.knowledgeEditorSave.click();await els.knowledgeEditorReload.click();
    assert.ok(state.knowledgePublicationPending.checkedBinding);
    allowNew=true;manager.handlers.endKnowledgeWait();allowNew=false;
    assert.equal(state.knowledgePublicationPending,null);assert.ok(state.knowledgeUnresolvedCreation);
    assert.equal(state.knowledgeDraft.needsBaseline,true);assert.equal(els.knowledgeEditorSave.disabled,true);
    await els.knowledgeEditorSave.click();assert.equal(calls.filter(call=>call.method==='POST').length,1);
    manager.handlers.createFromRetainedDraft();assert.equal(state.knowledgeDraft.needsBaseline,true);
    allowNew=true;manager.handlers.createFromRetainedDraft();
    assert.equal(state.knowledgeDraft.needsBaseline,false);assert.ok(state.knowledgePreviousOutcome);
    await els.knowledgeEditorSave.click();assert.equal(calls.filter(call=>call.method==='POST').length,2);
  },{confirm:()=>allowNew,respond:call=>call.method==='POST'?reply(503,{outcome:'unknown'},'response lost'):reply(200,{docs:[]})});
});

test('unresolved creation does not block a different upload but requires acknowledgement for the same payload',async()=>{
  await harness(async({state,manager})=>{
    const draft={id:'',title:'first',filename:'first.md',kind:'document',body:'first text',scope:'all',binding};
    state.knowledgeUnresolvedCreation={id:'',payload:{title:'first',filename:'first.md',kind:'document',body:'first text',scope:'all'},binding,checkedBinding:binding,committed:true};
    assert.deepEqual(manager.prepareNewCreation({...draft,filename:'another.md'}),binding);
    assert.ok(state.knowledgeUnresolvedCreation);
    assert.deepEqual(manager.prepareNewCreation(draft),binding);
    assert.equal(state.knowledgeUnresolvedCreation,null);assert.equal(state.knowledgePreviousOutcome.committed,true);
  });
});

test('a vanished preview scope stays selected and is rejected before any unscoped request',async()=>{
  await harness(async({els,view,render,calls})=>{
    els.knowledgePreviewGroup.value='2';els.knowledgePreviewText.value='待预览问题';view.assistantGroups=view.assistantGroups.filter(row=>row.local_id!==2);render();
    assert.equal(els.knowledgePreviewGroup.value,'2');assert.match(els.knowledgePreviewGroup.textContent,/原群 2 当前不可用/);
    await els.knowledgePreviewRun.click();assert.equal(calls.length,0);assert.match(els.knowledgePreviewError.textContent,/原群范围已不可用/);
  });
});
