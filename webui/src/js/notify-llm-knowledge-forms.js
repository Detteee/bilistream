// Knowledge actions use the parent panel's state, busy flag and reload path.
import { getJson, postJson, putJson } from './api.js';
import { KNOWLEDGE_IDS, KNOWLEDGE_DOCUMENT_PATH, KNOWLEDGE_PREVIEW_PATH, knowledgeDocumentPath,
  knowledgeDraft, knowledgeDraftBody, knowledgeDraftDirty, knowledgeDraftFromResponse, knowledgeDraftProblem,
  knowledgeSourceRules, normalizeSourceMap } from './notify-llm-knowledge-view.js';
import { indexHealthLine } from './notify-llm-resource.js';
import { botProfileWriteError } from './notify-state.js';

export function bindKnowledgeManager({ doc, state, getView, render, setBusy, onDirty, reload, notify }) {
  state.knowledgeDraft ??= null;
  state.knowledgeSourceDraft ??= null;
  state.knowledgeFilter ??= 'all';
  state.knowledgeImportScope ??= 'all';
  state.knowledgeImportPaths ??= null;
  state.knowledgePreview ??= null;
  const elements=()=>Object.fromEntries(Object.entries(KNOWLEDGE_IDS).map(([key,id])=>[key,doc.getElementById(id)]));
  const ready=()=>!state.busy && getView()?.ready;
  const hideError=key=>{const node=elements()[key];if(node){node.hidden=true;node.textContent='';}};
  const showError=(key,error)=>{const node=elements()[key];if(node){node.hidden=false;node.textContent=botProfileWriteError(error) || error?.body?.message || error?.message || String(error);}};
  const rules=()=>state.knowledgeSourceDraft || knowledgeSourceRules(getView());
  const confirmDiscard=()=>!knowledgeDraftDirty(state.knowledgeDraft) || typeof window==='undefined' || window.confirm('这份文档有未保存的内容，放弃这些改动？');

  function syncKnowledgeDraft() {
    const draft=state.knowledgeDraft;if(!draft)return;
    const els=elements();
    for(const [key,field] of [['knowledgeEditorTitle','title'],['knowledgeEditorFilename','filename'],['knowledgeEditorKind','kind'],['knowledgeEditorBody','body']]) if(els[key]) draft[field]=els[key].value;
    draft.scope=els.knowledgeEditorScopeAll?.checked ? 'all' : [...(els.knowledgeEditorScopeList?.querySelectorAll?.('input:checked') || [])].map(input=>input.value).join(',');
    render();
  }

  function newFile(kind) {
    if(!ready() || !confirmDiscard())return;
    state.knowledgeDraft=knowledgeDraft(kind);
    hideError('knowledgeEditorError');render();
    elements().knowledgeEditor?.scrollIntoView?.({block:'center',behavior:'smooth'});
    elements().knowledgeEditorBody?.focus?.();
  }

  async function openKnowledgeFile(id) {
    if(!ready() || !confirmDiscard())return;
    hideError('knowledgeEditorError');setBusy(true);render();
    try {
      const response=await getJson(knowledgeDocumentPath(id));
      const draft=knowledgeDraftFromResponse(response);
      if(!draft) throw new Error('文档全文未读取完整。');
      state.knowledgeDraft=draft;
      setBusy(false);render();
      elements().knowledgeEditor?.scrollIntoView?.({block:'center',behavior:'smooth'});
    } catch(error) {setBusy(false);showError('knowledgeEditorError',error);render();}
  }

  async function saveKnowledgeFile() {
    if(!ready() || !state.knowledgeDraft)return;
    syncKnowledgeDraft();hideError('knowledgeEditorError');
    const draft=state.knowledgeDraft;
    const problem=knowledgeDraftProblem(draft);
    if(problem){showError('knowledgeEditorError',new Error(problem));return;}
    const payload=knowledgeDraftBody(draft);
    setBusy(true);render();
    try {
      const response=draft.id ? await putJson(knowledgeDocumentPath(draft.id),payload) : await postJson(KNOWLEDGE_DOCUMENT_PATH,payload);
      const saved=response?.data?.document || response?.document;
      if(!saved?.id)throw new Error('服务器没有返回文档信息。');
      draft.id=saved.id;draft.revision=saved.revision || 1;draft.title=saved.title;draft.filename=saved.filename;
      draft.scope=Array.isArray(saved.scope?.local_ids)?saved.scope.local_ids.join(','):'all';
      draft.baseline=knowledgeDraftBody(draft);
      state.knowledgePreview=null;
      setBusy(false);await reload();render();
      if(elements().knowledgeEditorResult)elements().knowledgeEditorResult.textContent='文档已保存，可立即检索。';
      notify?.('知识文档已保存','success');
    } catch(error){setBusy(false);render();showError('knowledgeEditorError',error);}
  }

  function changeKnowledgeSource(key,value,usage) {
    if(!ready())return;
    const next={...rules()};
    if(value==='inherit')delete next[key];else next[key]={...usage,reply:value};
    state.knowledgeSourceDraft=normalizeSourceMap(next);state.knowledgePreview=null;onDirty();render();
  }
  function changeKnowledgeCaption(key,caption,usage) {
    if(!ready())return;
    state.knowledgeSourceDraft=normalizeSourceMap({...rules(),[key]:{...usage,caption}});
    state.knowledgePreview=null;onDirty();render();
  }

  function selectKnowledgeImport(id) {
    if(!ready())return;
    state.knowledgeImportPack=id;state.knowledgeImportPaths=null;render();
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
    if(!ready())return;
    hideError('knowledgeEditorError');
    const els=elements();
    const paths=[...(els.knowledgeImportFiles?.querySelectorAll?.('input:checked') || [])].map(input=>input.value);
    const scope=state.knowledgeImportScope || '';
    if(!paths.length || !scope){showError('knowledgeEditorError',new Error('选择要导入的文档与适用范围。'));return;}
    state.knowledgeImportPaths=paths;
    const pack=els.knowledgeImportPack?.value || state.knowledgeImportPack;
    setBusy(true);render();
    try {
      const response=await postJson('/api/notify/llm/packs/import',{pack_id:pack,paths,scope});
      if(response?.success===false)throw new Error(response.message || '知识包导入未完成。');
      const result=response?.data || response;
      if((result?.imported || []).some(item=>item.ok===false))throw new Error('部分文档未导入，请检查文件和容量。');
      setBusy(false);await reload();render();notify?.('知识包文档已导入','success');
    } catch(error){setBusy(false);render();showError('knowledgeEditorError',error);}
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
    hideError('knowledgeEditorError');
    const els = elements();
    const url = String(els.packsInstallUrl?.value || '').trim();
    const file = els.packsInstallFile?.files?.[0] || null;
    if (els.packsInstallResult) els.packsInstallResult.textContent = '';
    if (!url && !file) { showError('knowledgeEditorError', new Error('填写 HTTPS 网址，或选择一个 ZIP。')); return; }
    if (url && file) { showError('knowledgeEditorError', new Error('网址和 ZIP 只填一个。')); return; }
    if (file && file.size > 32 * 1024 * 1024) { showError('knowledgeEditorError', new Error('知识包 ZIP 超过 32 MiB。')); return; }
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
      setBusy(false); render(); showError('knowledgeEditorError', error);
    }
  }

  async function previewKnowledge() {
    if(!ready())return;
    const els=elements();hideError('knowledgePreviewError');
    const text=String(els.knowledgePreviewText?.value || '').trim();
    if(!text){showError('knowledgePreviewError',new Error('输入想试的问题。'));return;}
    const localId=Number(els.knowledgePreviewGroup?.value);
    setBusy(true);render();
    try {
      const response=await postJson(KNOWLEDGE_PREVIEW_PATH,{text,...(localId>0?{local_id:localId}:{})});
      state.knowledgePreview=response?.data?.sections || response?.sections || [];
      setBusy(false);render();
    } catch(error){setBusy(false);render();showError('knowledgePreviewError',error);}
  }

  function wire() {
    const els=elements();
    els.knowledgeNew?.addEventListener('click',()=>newFile('document'));
    els.knowledgeNewGlossary?.addEventListener('click',()=>newFile('glossary'));
    els.knowledgeEditorSave?.addEventListener('click',saveKnowledgeFile);
    els.knowledgeEditorCancel?.addEventListener('click',()=>{if(!ready()||!confirmDiscard())return;state.knowledgeDraft=null;render();});
    for(const key of ['knowledgeEditorTitle','knowledgeEditorFilename','knowledgeEditorKind','knowledgeEditorBody'])els[key]?.addEventListener('input',syncKnowledgeDraft);
    for(const key of ['knowledgeEditorScopeAll','knowledgeEditorScopeGroups'])els[key]?.addEventListener('change',syncKnowledgeDraft);
    els.knowledgeFilter?.addEventListener('change',()=>{state.knowledgeFilter=els.knowledgeFilter.value;render();});
    els.knowledgeImportPack?.addEventListener('change',()=>selectKnowledgeImport(els.knowledgeImportPack.value));
    for(const key of ['knowledgeImportScopeAll','knowledgeImportScopeGroups'])els[key]?.addEventListener('change',syncKnowledgeImportScope);
    els.knowledgeImportSubmit?.addEventListener('click',importKnowledgePack);
    els.knowledgePreviewRun?.addEventListener('click',previewKnowledge);
    els.packsInstallPanel?.addEventListener('toggle', () => {
      if (els.packsInstallPanel.open && !state.packIndex) loadPackIndex();
    });
    els.packsInstallSubmit?.addEventListener('click', installKnowledgePack);
  }
  return {wire,rules,handlers:{openKnowledgeFile,changeKnowledgeSource,changeKnowledgeCaption,syncKnowledgeDraft,selectKnowledgeImport,syncKnowledgeImportScope,syncKnowledgeImportPaths},
    saved(){state.knowledgeSourceDraft=null;state.knowledgePreview=null;},
    updated(){if(state.knowledgeSourceDraft)onDirty();},
  };
}
