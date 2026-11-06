// Render the unified source list and full-text editor from panel-owned state.
import { knowledgeSourceRows, knowledgeSourceRules, knowledgeDraftDirty, knowledgeDownloadPath } from './notify-llm-knowledge-view.js';

function el(doc,tag,className,text) {
  const node=doc.createElement(tag); if(className) node.className=className;
  if(text!==undefined) node.textContent=String(text); return node;
}
function button(doc,text,disabled,action) {
  const node=el(doc,'button','btn-ghost compact-btn',text);node.type='button';node.disabled=disabled;
  node.addEventListener('click',action);return node;
}

export function renderKnowledgeGroups(doc,container,groups,scope,disabled,onChange,className) {
  if(!container) return;
  container.hidden=scope==='all';
  const selected=new Set(String(scope || '').split(','));
  container.replaceChildren(...groups.map(group=>{
    const row=el(doc,'label','notify-llm-check-row');
    const input=el(doc,'input',className);input.type='checkbox';input.value=String(group.local_id);input.checked=selected.has(input.value);input.disabled=disabled;
    input.addEventListener('change',onChange);row.append(input,el(doc,'span','',group.label || `群 ${group.local_id}`));return row;
  }));
}

export function renderKnowledgeManager(doc,els,view,state,handlers,disabled=false) {
  const writeDisabled = disabled || state.writer?.writable === false || Boolean(state.knowledgePublicationPending);
  const rules=state.knowledgeSourceDraft || knowledgeSourceRules(view);
  const allRows=knowledgeSourceRows(view,rules);
  const filter=state.knowledgeFilter || 'all';
  const rows=allRows.filter(row=>filter==='all' || (filter==='glossary' ? row.doc?.kind==='glossary' : filter==='packs' ? Boolean(row.pack) : Boolean(row.doc)));
  if(els.knowledgeCount) els.knowledgeCount.textContent=`${view?.knowledge?.length || 0} 份文档`;
  if(els.knowledgeEmpty) {els.knowledgeEmpty.hidden=rows.length>0;els.knowledgeEmpty.textContent=filter==='all'?'还没有文档。新建一份梗词或说明文档，也可以上传已有文件。':'没有符合筛选的来源。';}
  if(els.knowledgeFilter) {els.knowledgeFilter.value=filter;els.knowledgeFilter.disabled=disabled;}
  for(const key of ['knowledgeNew','knowledgeNewGlossary','knowledgeUpload','knowledgeTitle','knowledgeFile']) if(els[key]) els[key].disabled=writeDisabled;
  if(els.knowledgeList) els.knowledgeList.replaceChildren(...rows.map(row=>{
    const node=el(doc,'div','notify-llm-source-row');node.dataset.sourceKey=row.key;
    const info=el(doc,'div','notify-llm-source-info');
    info.append(el(doc,'strong','',row.title));
    const note=row.missing ? `来源标识：${row.key} · 当前未找到内容。移除来源后，请保存群助手设置。`
      : row.doc ? `${row.kind} · ${row.doc.filename} · ${row.scope}${row.doc.source_pack ? ` · 来自 ${row.doc.source_pack}` : ''}` : `${row.kind} · 已导入 ${row.count} 份文档 · ${row.scope}`;
    info.append(el(doc,'small','settings-help-text',note));
    const modeLabel=el(doc,'label','notify-llm-source-mode');modeLabel.append(el(doc,'span','','回话'));
    const select=el(doc,'select','notify-llm-source-reply');select.dataset.sourceKey=row.key;select.disabled=writeDisabled;select.dataset.knowledgeWrite='';
    if(row.doc?.source_pack) {const opt=el(doc,'option','','跟随知识包');opt.value='inherit';select.append(opt);}
    for(const [value,label] of [['off','关'],['search','按需'],['always','常驻']]) {const opt=el(doc,'option','',label);opt.value=value;select.append(opt);}
    select.value=row.inherited ? 'inherit' : row.usage.reply;
    select.addEventListener('change',()=>handlers.changeKnowledgeSource?.(row.key,select.value,row.usage));modeLabel.append(select);
    const caption=el(doc,'label','notify-llm-check-row notify-llm-source-caption');
    const input=el(doc,'input','notify-llm-source-caption-input');input.type='checkbox';input.dataset.sourceKey=row.key;input.checked=row.usage.caption;input.disabled=writeDisabled;input.dataset.knowledgeWrite='';
    input.addEventListener('change',()=>handlers.changeKnowledgeCaption?.(row.key,input.checked,row.usage));caption.append(input,el(doc,'span','','开播附句'));
    const actions=el(doc,'div','notify-llm-source-actions');
    if(row.doc) {
      actions.append(button(doc,'打开',disabled,()=>handlers.openKnowledgeFile?.(row.doc.id)));
      const download=el(doc,'a','btn-ghost compact-btn','下载');download.href=knowledgeDownloadPath(row.doc.id);download.setAttribute('download',row.doc.filename);actions.append(download);
      const remove=button(doc,'删除',writeDisabled,()=>handlers.deleteKnowledge?.(row.doc.id,row.title));remove.className+=' btn-danger';remove.dataset.knowledgeWrite='';actions.append(remove);
    } else if(row.pack) {const importButton=button(doc,'导入文档',writeDisabled,()=>handlers.selectKnowledgeImport?.(row.pack.id));importButton.dataset.knowledgeWrite='';actions.append(importButton);}
    else if(row.missing) {const remove=button(doc,'移除来源',writeDisabled,()=>handlers.removeKnowledgeSource?.(row.key));remove.dataset.knowledgeWrite='';actions.append(remove);}
    node.append(info,modeLabel,caption,actions);return node;
  }));
  renderEditor(doc,els,view,state,handlers,disabled);
  renderImport(doc,els,view,state,handlers,disabled);
  renderPreview(doc,els,view,state,disabled);
  updateKnowledgeAvailability(els,state,disabled);
}

export function updateKnowledgeAvailability(els,state,disabled=false) {
  const readonly=state.writer?.writable === false || Boolean(state.knowledgePublicationPending);
  const writeDisabled=disabled || readonly;
  for(const key of ['knowledgeNew','knowledgeNewGlossary','knowledgeUpload','knowledgeTitle','knowledgeFile','knowledgeEditorKind','knowledgeEditorScopeAll','knowledgeEditorScopeGroups']) {
    if(els[key])els[key].disabled=writeDisabled;
  }
  for(const key of ['knowledgeEditorTitle','knowledgeEditorFilename','knowledgeEditorBody']) {
    if(els[key]){els[key].disabled=disabled;els[key].readOnly=readonly;}
  }
  for(const container of [els.knowledgeList,els.knowledgeEditorScopeList]) {
    for(const control of container?.querySelectorAll?.('[data-knowledge-write], input') || [])control.disabled=writeDisabled;
  }
  if(els.knowledgeEditorSave)els.knowledgeEditorSave.disabled=writeDisabled || !knowledgeDraftDirty(state.knowledgeDraft);
  if(els.knowledgeImportSubmit)els.knowledgeImportSubmit.disabled=writeDisabled || !els.knowledgeImportPack?.value;
  if(els.knowledgeEditorCancel)els.knowledgeEditorCancel.disabled=disabled;
  if(els.knowledgeEditorReload){els.knowledgeEditorReload.hidden=!state.knowledgeDraft;els.knowledgeEditorReload.disabled=disabled;}
}

function renderEditor(doc,els,view,state,handlers,disabled) {
  if(!els.knowledgeEditor) return;
  const draft=state.knowledgeDraft;els.knowledgeEditor.hidden=!draft;
  if(!draft) return;
  if(els.knowledgeEditorHeading) els.knowledgeEditorHeading.textContent=draft.id ? `编辑「${draft.title || draft.filename}」` : draft.kind==='glossary' ? '新建梗词文档' : '新建知识文档';
  for(const [key,field] of [['knowledgeEditorTitle','title'],['knowledgeEditorFilename','filename'],['knowledgeEditorKind','kind'],['knowledgeEditorBody','body']]) {
    if(els[key]) {if(els[key].value!==(draft[field] || ''))els[key].value=draft[field] || '';els[key].disabled=disabled;}
  }
  const all=draft.scope==='all';
  if(els.knowledgeEditorScopeAll) {els.knowledgeEditorScopeAll.checked=all;els.knowledgeEditorScopeAll.disabled=disabled;}
  if(els.knowledgeEditorScopeGroups) {els.knowledgeEditorScopeGroups.checked=!all;els.knowledgeEditorScopeGroups.disabled=disabled;}
  renderKnowledgeGroups(doc,els.knowledgeEditorScopeList,view.assistantGroups || [],draft.scope,disabled,()=>handlers.syncKnowledgeDraft?.(),'notify-llm-editor-scope-id');
  if(els.knowledgeEditorDirty) els.knowledgeEditorDirty.hidden=!knowledgeDraftDirty(draft);
  if(els.knowledgeEditorSave) {els.knowledgeEditorSave.disabled=disabled || !knowledgeDraftDirty(draft);els.knowledgeEditorSave.textContent=draft.id ? '保存文档' : '创建文档';}
  if(els.knowledgeEditorCancel) els.knowledgeEditorCancel.disabled=disabled;
  if(els.knowledgeEditorHelp) els.knowledgeEditorHelp.textContent=draft.kind==='glossary' ? '每行记录一个词及含义：词 = 意思 | 可选的接话提示。也支持 Markdown 表格；说明行以 # 开头。' : '在这里编辑完整说明，保存后可立即检索。支持 Markdown 和纯文本。';
}

function renderImport(doc,els,view,state,handlers,disabled) {
  const packs=Array.isArray(view.packs) ? view.packs : [];
  const selected=packs.find(pack=>pack.id===state.knowledgeImportPack) || packs[0];
  if(els.knowledgeImportPack) {
    els.knowledgeImportPack.replaceChildren(...packs.map(pack=>{const option=el(doc,'option','',pack.title || pack.id);option.value=pack.id;return option;}));
    els.knowledgeImportPack.value=selected?.id || '';els.knowledgeImportPack.disabled=disabled || !packs.length;
  }
  if(els.knowledgeImportFiles) els.knowledgeImportFiles.replaceChildren(...(selected?.files || []).filter(file=>file.selectable).map(file=>{
    const row=el(doc,'label','notify-llm-check-row');const input=el(doc,'input','notify-llm-import-file');input.type='checkbox';input.value=file.path;input.checked=state.knowledgeImportPaths===null || state.knowledgeImportPaths===undefined || state.knowledgeImportPaths.includes(file.path);input.disabled=disabled;
    input.addEventListener('change',()=>handlers.syncKnowledgeImportPaths?.());
    row.append(input,el(doc,'span','',file.title || file.path));return row;
  }));
  const scope=state.knowledgeImportScope || 'all';
  if(els.knowledgeImportScopeAll) {els.knowledgeImportScopeAll.checked=scope==='all';els.knowledgeImportScopeAll.disabled=disabled;}
  if(els.knowledgeImportScopeGroups) {els.knowledgeImportScopeGroups.checked=scope!=='all';els.knowledgeImportScopeGroups.disabled=disabled;}
  renderKnowledgeGroups(doc,els.knowledgeImportScopeList,view.assistantGroups || [],scope,disabled,()=>handlers.syncKnowledgeImportScope?.(),'notify-llm-import-scope-id');
  if(els.knowledgeImportSubmit) els.knowledgeImportSubmit.disabled=disabled || !selected;
}

function renderPreview(doc,els,view,state,disabled) {
  if(els.knowledgePreviewGroup) {
    const value=els.knowledgePreviewGroup.value || '';
    const all=el(doc,'option','','全部群共用');all.value='';
    els.knowledgePreviewGroup.replaceChildren(all,...(view.assistantGroups || []).map(group=>{const option=el(doc,'option','',group.label);option.value=String(group.local_id);return option;}));
    els.knowledgePreviewGroup.value=value;els.knowledgePreviewGroup.disabled=disabled;
  }
  if(els.knowledgePreviewRun) els.knowledgePreviewRun.disabled=disabled;
  if(els.knowledgePreviewResult) els.knowledgePreviewResult.replaceChildren(...(state.knowledgePreview || []).map(section=>{
    const node=el(doc,'div','notify-llm-reference-preview');
    node.append(el(doc,'strong','',`${section.label} · ${section.items} 条`));
    for(const line of section.lines || []) node.append(el(doc,'p','',line));
    if(!section.items) node.append(el(doc,'p','settings-help-text','这次没有命中。'));
    return node;
  }));
}
