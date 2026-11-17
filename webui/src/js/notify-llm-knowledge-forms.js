// Knowledge actions use the parent panel's state, busy flag and reload path.
import { getJson, postJson } from './api.js';
import { sharedRead, sharedWrite, sharedBinding, sameSharedBinding, sharedBindingError, sharedOutcomeUnknown } from './notify-shared.js';
import { KNOWLEDGE_IDS,
  knowledgeDraft, knowledgeDraftBody, knowledgeDraftDirty, knowledgeDraftFromResponse, knowledgeDraftProblem,
  knowledgeSourceRules, knowledgeSourceRows, normalizeSourceMap } from './notify-llm-knowledge-view.js';
import { indexHealthLine } from './notify-llm-resource.js';
import { botProfileWriteError } from './notify-state.js';
import { updateKnowledgeAvailability, renderKnowledgePreview } from './notify-llm-knowledge-cards.js';
import { normalizeKnowledgeDoc, packImportSummary } from './notify-llm-view.js';
import { validReferencePreview } from './notify-reference-preview.js';

export function bindKnowledgeManager({ doc, state, getView, render, setBusy, onDirty, reload, notify, canWrite = () => true, writeHint = () => '请在当前可写节点保存。', read = sharedRead, write = sharedWrite }) {
  state.knowledgeDraft ??= null;
  state.knowledgeSourceDraft ??= null;
  state.knowledgeFilter ??= 'all';
  state.knowledgeQuery ??= '';
  state.knowledgeImportScope ??= 'all';
  state.knowledgeImportPaths ??= null;
  state.knowledgePreview ??= null;
  state.knowledgePublicationPending ??= null;
  state.knowledgeImportBinding ??= sharedBinding(getView());
  let previewVersion=0;
  const elements=()=>Object.fromEntries(Object.entries(KNOWLEDGE_IDS).map(([key,id])=>[key,doc.getElementById(id)]));
  const ready=()=>!state.busy && getView()?.ready;
  const writable=key=>{
    if(!canWrite()){showError(key,new Error(writeHint()));return false;}
    if(state.knowledgePublicationPending){showError(key,new Error('知识操作结果待核对；请先重新读取，避免重复提交。'));return false;}
    return true;
  };
  const hideError=key=>{const node=elements()[key];if(node){node.hidden=true;node.textContent='';}};
  const showError=(key,error)=>{const node=elements()[key];if(node){node.hidden=false;node.textContent=botProfileWriteError(error) || error?.body?.message || error?.message || String(error);}};
  const rules=()=>state.knowledgeSourceDraft || knowledgeSourceRules(getView());
  const confirmDiscard=()=>!knowledgeDraftDirty(state.knowledgeDraft) || typeof window==='undefined' || window.confirm('这份文档有未保存的内容，放弃这些改动？');
  const clearResult=()=>{const node=elements().knowledgeEditorResult;if(node)node.textContent='';};
  const savedBody=draft=>{
    const body=knowledgeDraftBody(draft);
    body.title=body.title ? Array.from(body.title).slice(0,80).join('') : body.filename;
    if(body.scope!=='all')body.scope=[...new Set(body.scope.split(','))].sort((left,right)=>Number(left)-Number(right)).join(',');
    return body;
  };
  const sameDocument=(draft,expected)=>{
    const current=savedBody(draft);
    return ['title','filename','kind','body','scope'].every(key=>current[key]===expected[key]);
  };
  function adoptDocument(document,binding) {
    const view=getView();
    if(!view || !sameSharedBinding(view,binding))return;
    const documents=view.knowledge || [];
    const previous=documents.find(item=>item.id===document.id);
    const saved=normalizeKnowledgeDoc({...previous,...document});
    view.knowledge=previous ? documents.map(item=>item.id===saved.id ? saved : item) : [saved,...documents];
  }
  function holdPublication(error,draft) {
    if(!sharedOutcomeUnknown(error))return false;
    state.knowledgePublicationPending={id:draft.id || '',payload:savedBody(draft),knownIds:(getView()?.knowledge || []).map(document=>document.id),
      binding:sharedBinding(draft.binding),committed:error?.body?.data?.outcome==='committed',preserveDraft:Boolean(state.knowledgeDraft && state.knowledgeDraft!==draft)};
    state.knowledgeDraft ??= draft;
    clearResult();render();showError('knowledgeEditorError',error);
    return true;
  }

  function syncKnowledgeDraft() {
    const draft=state.knowledgeDraft;if(!draft)return;
    if(!canWrite() || state.knowledgePublicationPending)return;
    clearResult();
    const els=elements();
    for(const [key,field] of [['knowledgeEditorTitle','title'],['knowledgeEditorFilename','filename'],['knowledgeEditorKind','kind'],['knowledgeEditorBody','body']]) if(els[key]) draft[field]=els[key].value;
    draft.scope=els.knowledgeEditorScopeAll?.checked ? 'all' : [...(els.knowledgeEditorScopeList?.querySelectorAll?.('input:checked') || [])].map(input=>input.value).join(',');
    render();
  }

  function newFile(kind) {
    if(!ready() || !writable('knowledgeOperationError') || !confirmDiscard())return;
    clearResult();
    state.knowledgeDraft=knowledgeDraft(kind);
    state.knowledgeDraft.binding=sharedBinding(getView());
    hideError('knowledgeEditorError');render();
    elements().knowledgeEditor?.scrollIntoView?.({block:'center',behavior:'smooth'});
    elements().knowledgeEditorBody?.focus?.();
  }

  async function openKnowledgeFile(id) {
    if(!ready() || !confirmDiscard())return;
    if(state.knowledgePublicationPending){showError('knowledgeEditorError',new Error('这份文档已提交，请先点「重新读取」核对发布结果。'));return;}
    clearResult();
    hideError('knowledgeEditorError');hideError('knowledgeOperationError');setBusy(true);render();
    try {
      const response=await read('knowledge_document',{id},sharedBinding(getView()));
      const draft=knowledgeDraftFromResponse(response);
      if(!draft) throw new Error('文档全文未读取完整。');
      draft.binding=sharedBinding(response);
      draft.publication=response.data?.publication || null;
      state.knowledgeDraft=draft;
      doc.dispatchEvent?.(new CustomEvent('bilistream:knowledge-document-read',{detail:{id,publication:draft.publication,body:draft.body,document:response.data?.document,binding:draft.binding}}));
      setBusy(false);render();
      elements().knowledgeEditor?.scrollIntoView?.({block:'center',behavior:'smooth'});
    } catch(error) {setBusy(false);showError(state.knowledgeDraft ? 'knowledgeEditorError' : 'knowledgeOperationError',error);render();}
  }

  async function saveKnowledgeFile() {
    if(!ready() || !state.knowledgeDraft)return;
    clearResult();
    if(!writable('knowledgeEditorError'))return;
    syncKnowledgeDraft();hideError('knowledgeEditorError');
    const draft=state.knowledgeDraft;
    if(draft.needsBaseline){showError('knowledgeEditorError',new Error('原提交结果尚未核对，草稿已保留。请重新读取并确认已有文档，或明确作为新文档创建。'));return;}
    if(!draft.id&&state.knowledgeUnresolvedCreation){const binding=prepareNewCreation(draft);if(!binding)return;draft.binding=binding;}
    if(!sameSharedBinding(draft.binding,getView())){showError('knowledgeEditorError',sharedBindingError());return;}
    const problem=knowledgeDraftProblem(draft);
    if(problem){showError('knowledgeEditorError',new Error(problem));return;}
    const payload=knowledgeDraftBody(draft);
    setBusy(true);render();
    try {
      const response=await write(draft.id?'knowledge_save':'knowledge_create',draft.id?{id:draft.id,body:payload}:payload,draft.binding);
      const saved=response?.data?.document || response?.document;
      if(!saved?.id)throw new Error('服务器没有返回文档信息。');
      if(!sameSharedBinding(draft.binding,getView())){
        const error=sharedBindingError();error.body.data.outcome='committed';throw error;
      }
      draft.id=saved.id;draft.revision=saved.revision || 1;draft.title=saved.title;draft.filename=saved.filename;
      draft.scope=Array.isArray(saved.scope?.local_ids)?saved.scope.local_ids.join(','):'all';
      draft.baseline=knowledgeDraftBody(draft);
      adoptDocument(saved,draft.binding);
      state.knowledgePreview=null;
      setBusy(false);render();
      if(elements().knowledgeEditorResult)elements().knowledgeEditorResult.textContent='文档已保存，可立即检索。';
      notify?.('知识文档已保存','success');
    } catch(error){
      holdPublication(error,draft);
      clearResult();setBusy(false);render();showError('knowledgeEditorError',error);
    }
  }

  async function reloadKnowledgeFile() {
    if(!ready() || !state.knowledgeDraft)return;
    const pending=state.knowledgePublicationPending || state.knowledgeUnresolvedCreation;
    if(pending?.kind==='import'){await rereadImport();return;}
    const original=state.knowledgeDraft;
    if(!pending && !confirmDiscard())return;
    const moved=pending&&(pending.moved||!sameSharedBinding(pending.binding,getView()));
    if(moved&&typeof window!=='undefined'&&!window.confirm('保存节点已变化。读取当前节点的权威内容用于核对？原草稿和未确认操作会保留，不会重新提交。'))return;
    clearResult();hideError('knowledgeEditorError');setBusy(true);
    try {
      let id=pending ? pending.id : original.id;
      let readBinding=pending?.binding || null;
      if(pending){
        const listing=await read('knowledge_list',{},moved?null:pending.binding);
        pending.checkedBinding=sharedBinding(listing);readBinding=pending.checkedBinding;
      }
      if(pending && !id) {
        const response=await read('knowledge_list',{},readBinding);
        const data=response?.data || response || {};
        const candidates=(data.docs || []).filter(document=>!pending.knownIds.includes(document.id)
          && document.filename===pending.payload.filename && document.title===pending.payload.title
          && document.kind===pending.payload.kind);
        if(candidates.length!==1)throw new Error('尚未唯一确认已保存的文档，请稍后重新读取；当前内容已保留，不会重复创建。');
        id=candidates[0].id;
      }
      if(!id)throw new Error('新文档尚未保存；当前草稿已保留。');
      const response=await read('knowledge_document',{id},readBinding);
      const fresh=knowledgeDraftFromResponse(response);
      if(!fresh)throw new Error('文档全文未读取完整。');
      fresh.binding=sharedBinding(response);
      if(pending && !sameDocument(fresh,pending.payload))throw new Error('服务器文档与提交内容不同，当前草稿已保留，请核对后再处理。');
      let adoptedCurrent=false;
      if(pending&&!sameSharedBinding(pending.binding,fresh.binding)){
        if(!state.knowledgeUnresolvedCreation)throw new Error('已读取当前保存节点，原操作结果仍未确认。草稿保留，可核对后结束等待，再重新读取编辑基线。');
        if(typeof window!=='undefined'&&!window.confirm('当前节点有一份内容一致的已有文档。采用其文档标识与版本继续编辑？这不证明原创建结果，不会再次创建。')){setBusy(false);render();return;}
        adoptedCurrent=true;
      }
      if(!pending?.preserveDraft)state.knowledgeDraft=fresh;
      state.knowledgePublicationPending=null;
      state.knowledgeUnresolvedCreation=null;
      adoptDocument(response?.data?.document || response?.document,fresh.binding);
      state.knowledgePreview=null;
      setBusy(false);render();
      if(elements().knowledgeEditorResult)elements().knowledgeEditorResult.textContent=adoptedCurrent?'已采用当前已有文档；原创建结果未证明，没有重复创建。':'已重新读取并核对服务器文档。';
    } catch(error){if(pending&&error?.body?.data?.code==='shared_binding_changed')pending.moved=true;setBusy(false);render();showError('knowledgeEditorError',error);}
  }

  function changeKnowledgeSource(key,value,usage) {
    if(!ready() || !writable('knowledgeOperationError'))return;
    const next={...rules()};
    if(value==='inherit')delete next[key];else next[key]={...usage,reply:value};
    state.knowledgeSourceDraft=normalizeSourceMap(next);state.knowledgePreview=null;onDirty();render();
  }
  function changeKnowledgeCaption(key,caption,usage) {
    if(!ready() || !writable('knowledgeOperationError'))return;
    state.knowledgeSourceDraft=normalizeSourceMap({...rules(),[key]:{...usage,caption}});
    state.knowledgePreview=null;onDirty();render();
  }
  function removeKnowledgeSource(key) {
    if(!ready() || !writable('knowledgeOperationError'))return;
    const next={...rules()};
    if(!knowledgeSourceRows(getView(),next).some(row=>row.key===key && row.missing))return;
    delete next[key];
    hideError('knowledgeOperationError');
    state.knowledgeSourceDraft=normalizeSourceMap(next);state.knowledgePreview=null;onDirty();render();
  }

  function selectKnowledgeImport(id) {
    if(!ready())return;
    state.knowledgeImportPack=id;state.knowledgeImportPaths=null;state.knowledgeImportBinding=sharedBinding(getView());render();
    if(elements().knowledgeImportPanel)elements().knowledgeImportPanel.open=true;
    elements().knowledgeImportPanel?.scrollIntoView?.({block:'center',behavior:'smooth'});
  }
  function syncKnowledgeImportScope() {
    const els=elements();
    state.knowledgeImportScope=els.knowledgeImportScopeAll?.checked ? 'all' : [...(els.knowledgeImportScopeList?.querySelectorAll?.('input:checked') || [])].map(input=>input.value).join(',');render();
  }
  function syncKnowledgeImportPaths() {
    state.knowledgeImportPaths=[...(elements().knowledgeImportFiles?.querySelectorAll?.('input:checked') || [])].map(input=>input.value);
  }
  async function importKnowledgePack() {
    if(!ready() || !writable('knowledgeOperationError'))return;
    hideError('knowledgeOperationError');
    const els=elements();
    const paths=[...(els.knowledgeImportFiles?.querySelectorAll?.('input:checked') || [])].map(input=>input.value);
    const scope=state.knowledgeImportScope || '';
    if(!paths.length || !scope){showError('knowledgeOperationError',new Error('选择要导入的文档与适用范围。'));return;}
    state.knowledgeImportPaths=paths;
    const pack=els.knowledgeImportPack?.value || state.knowledgeImportPack;
    const binding=state.knowledgeImportBinding;
    if(!sameSharedBinding(binding,getView())){showError('knowledgeOperationError',sharedBindingError());return;}
    setBusy(true);render();
    try {
      const response=await write('pack_import',{pack_id:pack,paths,scope},binding);
      if(response?.success===false)throw new Error(response.message || '知识包导入未完成。');
      const result=response?.data || response;
      const summary=packImportSummary(result);
      if((result?.skipped || []).length || !(result?.imported || []).length || (result?.imported || []).some(item=>item.ok===false))throw new Error(summary);
      setBusy(false);await reload();render();notify?.(summary,'success');
    } catch(error){
      if(sharedOutcomeUnknown(error))state.knowledgePublicationPending={kind:'import',binding,payload:{pack_id:pack,paths,scope}};
      setBusy(false);render();showError('knowledgeOperationError',error);
    }
  }

  async function rereadImport() {
    const pending=state.knowledgePublicationPending;
    if(!ready() || pending?.kind!=='import')return;
    const moved=pending.moved||!sameSharedBinding(pending.binding,getView());
    if(moved&&typeof window!=='undefined'&&!window.confirm('保存节点已变化。读取当前权威文档用于核对？原导入不会重试。'))return;
    setBusy(true);render();
    try {
      const response=await read('knowledge_list',{},moved?null:pending.binding);
      pending.checkedBinding=sharedBinding(response);
      const documents=response.data?.docs || [];
      const rows=pending.payload.paths.map(path=>documents.filter(document=>document.source_pack===pending.payload.pack_id&&document.source_path===path));
      pending.checked=true;
      for(const document of rows.flat())adoptDocument(document,pending.binding);
      setBusy(false);render();
      showError('knowledgeOperationError',new Error(`已读取保存节点，${rows.filter(matches=>matches.length===1).length} / ${rows.length} 个路径有当前文档。这不能单独证明原导入已完成；请下载核对后确认保留当前结果。`));
    } catch(error){if(error?.body?.data?.code==='shared_binding_changed')pending.moved=true;setBusy(false);render();showError('knowledgeOperationError',error);}
  }

  function acceptImportResult() {
    if(!ready()||state.knowledgePublicationPending?.kind!=='import'||!state.knowledgePublicationPending.checked)return;
    if(typeof window!=='undefined'&&!window.confirm('已核对保存节点的当前文档，保留现有结果并结束等待？此操作不会重新导入。'))return;
    state.knowledgePublicationPending=null;hideError('knowledgeOperationError');render();
  }

  function endKnowledgeWait() {
    const pending=state.knowledgePublicationPending;
    if(!ready()||!pending?.checkedBinding)return;
    if(typeof window!=='undefined'&&!window.confirm('已核对当前权威内容，结束原操作的等待并保留草稿？原操作结果仍未证明；不会再次提交。重新编辑前请重新读取。'))return;
    if(!pending.id){state.knowledgeUnresolvedCreation=pending;}
    if(!pending.preserveDraft&&state.knowledgeDraft){state.knowledgeDraft.needsBaseline=true;state.knowledgeDraft.binding=null;}
    state.knowledgePublicationPending=null;clearResult();hideError('knowledgeEditorError');render();
  }

  function prepareNewCreation(draft) {
    const previous=state.knowledgeUnresolvedCreation;
    if(!previous||!sameDocument(draft,previous.payload))return sharedBinding(draft.binding);
    if(!previous.checkedBinding){showError('knowledgeOperationError',new Error('先重新读取当前权威文档并核对原创建结果，再决定是否创建另一份文档。'));return null;}
    const text=previous.committed?'原文档已确认保存。已核对当前列表，仍要把这些内容创建为另一份独立文档？请优先打开已有文档，继续会产生新文档。'
      :'原创建可能已经保存。已核对当前列表，仍要把这些内容作为新的独立文档创建？这不是重试原操作，可能得到另一份相同内容。';
    if(typeof window!=='undefined'&&!window.confirm(text))return null;
    state.knowledgePreviousOutcome=previous;
    state.knowledgeUnresolvedCreation=null;
    return sharedBinding(previous.checkedBinding);
  }

  function createFromRetainedDraft() {
    const draft=state.knowledgeDraft;
    if(!ready()||!draft?.needsBaseline||draft.id||!state.knowledgeUnresolvedCreation?.checkedBinding)return;
    const binding=prepareNewCreation(draft);
    if(!binding)return;
    draft.binding=binding;draft.needsBaseline=false;draft.revision=0;draft.baseline=null;
    hideError('knowledgeEditorError');render();
    if(elements().knowledgeEditorResult)elements().knowledgeEditorResult.textContent='已准备新的独立文档草稿；原操作未重试。请再次核对后创建。';
  }

  async function downloadKnowledgeFile(id) {
    if(!ready())return;
    hideError('knowledgeOperationError');
    try {
      const response=await read('knowledge_document',{id},sharedBinding(getView()));
      const draft=knowledgeDraftFromResponse(response);
      if(!draft)throw new Error('文档全文未读取完整。');
      const url=URL.createObjectURL(new Blob([draft.body],{type:'text/plain;charset=utf-8'}));
      const anchor=doc.createElement('a');anchor.href=url;anchor.download=draft.filename;
      anchor.click();setTimeout(()=>URL.revokeObjectURL(url),0);
    } catch(error){showError('knowledgeOperationError',error);}
  }

  async function bytesToBase64(bytes) {
    let binary = '';
    const step = 0x8000;
    for (let index = 0; index < bytes.length; index += step) {
      binary += String.fromCharCode(...bytes.subarray(index, index + step));
    }
    return btoa(binary);
  }

  async function loadPackIndex() {
    const els = elements();
    try {
      const response = await getJson('/api/notify/llm/packs/community');
      const data = response?.data ?? response ?? {};
      state.packIndex = data.meta || null;
      if (els.packsInstallHealth) els.packsInstallHealth.textContent = indexHealthLine(state.packIndex);
    } catch (error) {
      state.packIndex = { sources: [{ label: '暂无公开索引', ok: false, error_zh: error?.body?.message || error?.message || String(error) }], total: 0 };
      if (els.packsInstallHealth) els.packsInstallHealth.textContent = indexHealthLine(state.packIndex);
    }
  }

  async function installKnowledgePack() {
    if (!ready()) return;
    hideError('knowledgeOperationError');
    const els = elements();
    const url = String(els.packsInstallUrl?.value || '').trim();
    const file = els.packsInstallFile?.files?.[0] || null;
    if (els.packsInstallResult) els.packsInstallResult.textContent = '';
    if (!url && !file) { showError('knowledgeOperationError', new Error('填写 HTTPS 网址，或选择一个 ZIP。')); return; }
    if (url && file) { showError('knowledgeOperationError', new Error('网址和 ZIP 只填一个。')); return; }
    if (file && file.size > 32 * 1024 * 1024) { showError('knowledgeOperationError', new Error('知识包 ZIP 超过 32 MiB。')); return; }
    let overwrite = els.packsInstallOverwrite?.checked === true;
    if (overwrite) {
      const confirmed = typeof window === 'undefined' || window.confirm('覆盖同名知识包？已有目录将被替换。');
      if (!confirmed) return;
    }
    setBusy(true); render();
    try {
      const body = overwrite ? { overwrite: true } : {};
      if (url) body.url = url;
      else body.zip_base64 = await bytesToBase64(new Uint8Array(await file.arrayBuffer()));
      const response = await postJson('/api/notify/llm/packs/install', body);
      if (response?.success === false) throw new Error(response.message || '知识包安装未完成。');
      const note = response?.data?.note_zh || '已安装到本机 · 可编辑 · 尚未导入到知识库';
      if (els.packsInstallUrl) els.packsInstallUrl.value = '';
      if (els.packsInstallFile) els.packsInstallFile.value = '';
      if (els.packsInstallOverwrite) els.packsInstallOverwrite.checked = false;
      setBusy(false);
      await reload();
      render();
      if (elements().packsInstallResult) elements().packsInstallResult.textContent = note;
      notify?.(note, 'success');
      elements().knowledgeImportPanel?.setAttribute?.('open', '');
    } catch (error) {
      setBusy(false); render(); showError('knowledgeOperationError', error);
    }
  }

  async function previewKnowledge() {
    if(!ready())return;
    const els=elements();hideError('knowledgePreviewError');
    const text=String(els.knowledgePreviewText?.value || '').trim();
    if(!text){showError('knowledgePreviewError',new Error('输入想试的问题。'));return;}
    const localId=Number(els.knowledgePreviewGroup?.value);
    const group=(getView()?.assistantGroups || []).find(row=>row.local_id===localId);
    if(localId>0&&!group){showError('knowledgePreviewError',new Error('原群范围已不可用，请重新选择。'));return;}
    const captured={text,localId:localId>0?localId:null,label:localId>0?group?.label || `群 ${localId}`:'未指定群（私聊上下文）',binding:sharedBinding(getView())};
    const version=++previewVersion;
    setBusy(true);render();
    try {
      const response=await read('knowledge_preview',{text,...(localId>0?{local_id:localId}:{}),caption:false},captured.binding);
      if(version!==previewVersion||!sameSharedBinding(captured.binding,getView()))return;
      const data=response?.data;
      if(!response?.success||!validReferencePreview(data))throw new Error('预览结果未读取完整。');
      state.knowledgePreview=data;
      state.knowledgePreviewRequest=captured;
      state.knowledgePreviewFailed=false;
    } catch(error){if(version===previewVersion){state.knowledgePreviewFailed=true;showError('knowledgePreviewError',error);}}
    finally{setBusy(false);render();}
  }

  function wire() {
    doc.addEventListener?.('bilistream:open-knowledge-document',event=>{if(typeof event.detail?.id==='string')openKnowledgeFile(event.detail.id);});
    const els=elements();
    els.knowledgeNew?.addEventListener('click',()=>newFile('document'));
    els.knowledgeNewGlossary?.addEventListener('click',()=>newFile('glossary'));
    els.knowledgeEditorSave?.addEventListener('click',saveKnowledgeFile);
    els.knowledgeEditorReload?.addEventListener('click',reloadKnowledgeFile);
    els.knowledgeEditorCancel?.addEventListener('click',()=>{
      if(!ready())return;
      if(state.knowledgePublicationPending){showError('knowledgeEditorError',new Error('这份文档已提交，请先点「重新读取」核对结果，再关闭编辑器。'));return;}
      if(!confirmDiscard())return;
      state.knowledgeDraft=null;clearResult();render();
    });
    for(const key of ['knowledgeEditorTitle','knowledgeEditorFilename','knowledgeEditorKind','knowledgeEditorBody'])els[key]?.addEventListener('input',syncKnowledgeDraft);
    for(const key of ['knowledgeEditorScopeAll','knowledgeEditorScopeGroups'])els[key]?.addEventListener('change',syncKnowledgeDraft);
    els.knowledgeFilter?.addEventListener('change',()=>{state.knowledgeFilter=els.knowledgeFilter.value;render();});
    els.knowledgeQuery?.addEventListener('input',()=>{state.knowledgeQuery=els.knowledgeQuery.value;render();});
    els.knowledgeImportPack?.addEventListener('change',()=>selectKnowledgeImport(els.knowledgeImportPack.value));
    for(const key of ['knowledgeImportScopeAll','knowledgeImportScopeGroups'])els[key]?.addEventListener('change',syncKnowledgeImportScope);
    els.knowledgeImportSubmit?.addEventListener('click',importKnowledgePack);
    els.knowledgePreviewRun?.addEventListener('click',previewKnowledge);
    els.knowledgePreviewText?.addEventListener('input',()=>{previewVersion++;renderKnowledgePreview(doc,elements(),state);});
    els.knowledgePreviewGroup?.addEventListener('change',()=>{previewVersion++;renderKnowledgePreview(doc,elements(),state);});
    els.packsInstallPanel?.addEventListener('toggle', () => {
      if (els.packsInstallPanel.open && !state.packIndex) loadPackIndex();
    });
    els.packsInstallSubmit?.addEventListener('click', installKnowledgePack);
  }
  return {wire,rules,holdPublication,prepareNewCreation,handlers:{openKnowledgeFile,downloadKnowledgeFile,rereadImport,acceptImportResult,endKnowledgeWait,createFromRetainedDraft,changeKnowledgeSource,changeKnowledgeCaption,removeKnowledgeSource,syncKnowledgeDraft,selectKnowledgeImport,syncKnowledgeImportScope,syncKnowledgeImportPaths},
    availabilityChanged(){updateKnowledgeAvailability(elements(),state,!ready());},
    saved(){state.knowledgeSourceDraft=null;state.knowledgePreview=null;},
    updated(){if(!state.knowledgeImportPack&&!state.knowledgeImportPaths&&!state.knowledgePublicationPending)state.knowledgeImportBinding=sharedBinding(getView());if(state.knowledgeSourceDraft)onDirty();},
  };
}
