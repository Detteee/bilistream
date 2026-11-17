import { sharedRead, sharedWrite, sharedBinding, sameSharedBinding, sharedOutcomeUnknown } from './notify-shared.js';
import { operationKey, receiptMatches } from './notify-assistant-common.js';
import { openLearned } from './notify-learned.js';
import { activateNotifyPage } from './notify-navigation.js';
import { publishNotifyScope } from './notify-scope-status.js';
import { changeDiff } from './notify-text-diff.js';

export function publicationRequest(draft) {
  const prepared = draft.prepared;
  const suggestion = draft.suggestion;
  if (!prepared || !draft.operation) throw new Error('先选择当前条目并读取材料。');
  if (draft.target === 'existing' && !suggestion) throw new Error('明确选择一个已有文档与段落；不会自动采用匹配结果。');
  const target = draft.target === 'new'
    ? {kind:'new',title:draft.title.trim(),filename:draft.filename.trim(),scope:{all_assistant_groups:true}}
    : {kind:'existing',id:suggestion.document_id,revision:suggestion.document_revision,body_sha256:suggestion.body_sha256};
  if (target.kind === 'new' && (!target.title || !/\.(md|txt)$/i.test(target.filename))) throw new Error('新文档需要标题及 .md 或 .txt 文件名。');
  const edits = draft.replaceBlock ? [{section:null,replace_block:draft.replaceBlock,entries:prepared.materials.map(material=>material.entry),text:draft.texts.join('\n')}]
    : prepared.materials.map((material,index) => ({ section:suggestion && draft.target === 'existing' ? suggestion.section : null,
      replace_block:null,entries:[material.entry],text:draft.texts[index] }));
  if (edits.some(edit => !edit.text.trim()) || [...edits.map(edit => edit.text).join('')].length > 4000) throw new Error('每份材料都需保留正文；合计最多 4000 字。');
  const routes = new Map();
  if (draft.rememberTarget && target.kind === 'existing') {
    if (!suggestion.section || !Number.isSafeInteger(suggestion.occurrence) || suggestion.occurrence < 0) throw new Error('目标段落定位不完整，不能记住此目标。');
    for (const material of prepared.materials) {
      const key = JSON.stringify([material.subject_key,material.kind,material.predicate]);
      routes.set(key,{subject_key:material.subject_key,claim_kind:material.kind,predicate:material.predicate,
        heading:{heading:suggestion.heading,occurrence:suggestion.occurrence,section_sha256:suggestion.section.sha256}});
    }
  }
  return {operation:draft.operation,identity_digest:prepared.identity_digest,target,edits,routes:[...routes.values()]};
}

export function publicationZip(data) {
  if (data?.content_type !== 'application/zip' || typeof data.base64 !== 'string' || data.base64.length > 8 * 1024 * 1024
    || typeof data.filename !== 'string' || !/^[^/\\\u0000-\u001f]+\.zip$/.test(data.filename)) throw new Error('知识包文件响应不完整，未生成下载。');
  const bytes = Uint8Array.from(atob(data.base64), character => character.charCodeAt(0));
  if (bytes.length < 4 || bytes[0] !== 0x50 || bytes[1] !== 0x4b) throw new Error('返回文件不是有效的 ZIP。');
  return {filename:data.filename,blob:new Blob([bytes],{type:'application/zip'})};
}

export function createKnowledgePublication({doc = document, read = sharedRead, write = sharedWrite, getView = () => null, canWrite = () => false,
  confirm = text => window.confirm(text)} = {}) {
  const element = id => doc.getElementById(`notify-publication-${id}`);
  const make = (tag,text,className) => {const node = doc.createElement(tag); if (text != null) node.textContent = text; if (className) node.className = className; return node;};
  const button = (text,action,className = 'btn-secondary') => {const node = make('button',text,className); node.type = 'button'; node.addEventListener('click',action); return node;};
  const field = (label,input) => {const node = make('label',label); node.append(input); return node;};
  const message = (text,failed = false) => {if(element('message')) {element('message').textContent = text; element('message').classList.toggle('is-invalid',failed);}};
  const dataOf = async promise => {const response = await promise; if(!response?.success || !response.data) throw new Error(response?.message || '操作未完成'); return response.data;};
  let draft = null;
  let busy = false;
  let pending = null;
  let reviewed = null;
  let requestVersion = 0;
  let documents = [];
  let exportBinding = null;
  const selectedFiles = new Map();

  function availabilityChanged() {
    const allowed = canWrite() && !busy && !pending;
    for(const node of element('draft')?.querySelectorAll('input, select, textarea, button') || [])node.disabled=busy||Boolean(pending);
    for(const node of element('export')?.querySelectorAll('input, select, textarea') || [])node.disabled=busy;
    for (const node of element('panel')?.querySelectorAll('[data-publication-write]') || []) node.disabled = !allowed || !sameSharedBinding(draft?.binding || reviewed?.binding,getView());
    if(element('recover')) element('recover').hidden = !pending;
    if(element('end-wait')) element('end-wait').hidden = !pending?.checked;
    if(element('download')) element('download').disabled = !allowed || !selectedFiles.size || !element('public-confirmed')?.checked || !sameSharedBinding(exportBinding,getView());
    publishNotifyScope({id:'knowledge-publication',label:'资料草稿',target:'notify-publication-panel',state:pending?'pending':draft?'dirty':'clean',detail:pending?'按原操作回执核对；不会重复创建资料。':draft?'独立于人工文档编辑器，需审阅后明确保存。':''},doc);
  }

  function changed() { requestVersion++; reviewed = null; if(element('preview')) element('preview').hidden = true; message('草稿已保留；修改后需要重新审阅。'); availabilityChanged(); }

  function paintDraft() {
    const host = element('draft'); if(!host) return;
    host.hidden = !draft; if(!draft) {host.replaceChildren(); return;}
    const prepared = draft.prepared;
    host.replaceChildren(make('p',`当前材料 ${prepared.materials.length} 项 · 保存节点 ${draft.binding.writer} · ${prepared.model_called === false ? '确定性模板，未调用模型' : '处理方式待核对'}`,'settings-help-text'));
    for(const [index,material] of prepared.materials.entries()) {
      const area = make('textarea'); area.rows = 4; area.value = draft.texts[index]; area.id = `notify-publication-text-${index}`;
      area.addEventListener('input',() => {if(busy||pending)return;draft.texts[index] = area.value;changed();});
      host.append(field(`${material.topic} · 当前修订 ${material.entry.revision}`,area));
      const source = make('details',null,'disclosure-panel disclosure-panel--detail'); source.append(make('summary','核对原始当前内容与限定'),make('blockquote',material.text),make('p',material.context || '无补充语境','settings-help-text'));
      host.append(source);
    }
    const select = make('select'); select.id = 'notify-publication-target';
    const placeholder = make('option','选择保存目标'); placeholder.value = ''; select.append(placeholder);
    const fresh = make('option','新建公开资料文档'); fresh.value = 'new'; select.append(fresh);
    for(const [index,suggestion] of prepared.suggestions.entries()) {const option = make('option',`${suggestion.title} / ${suggestion.heading} · ${suggestion.reason === 'saved_target' ? '已保存的目标规则' : '同主题标题匹配'}`);option.value = `existing:${index}`;select.append(option);}
    select.value = draft.target === 'new' ? 'new' : draft.suggestion ? `existing:${prepared.suggestions.indexOf(draft.suggestion)}` : '';
    select.addEventListener('change',async() => {
      if(busy||pending)return;
      const selected = select.value;
      draft.target = selected === 'new' ? 'new' : selected ? 'existing' : '';
      draft.rememberTarget = false;
      if(selected==='new')draft.replaceBlock=null;
      draft.suggestion = selected.startsWith('existing:') ? prepared.suggestions[Number(selected.split(':')[1])] : null;
      changed();
      if(draft.suggestion) {
        const held = draft;const target = draft.suggestion;const version = ++requestVersion;
        try {const detail = await dataOf(read('knowledge_document',{id:target.document_id},draft.binding));
          if(version !== requestVersion || draft !== held || draft.suggestion !== target) return;
          if(detail.document.revision !== target.document_revision) throw new Error('目标文档已修改，请重新读取当前材料与建议；草稿保留。');
          draft.targetBody = detail.body;
        } catch(error) {if(version!==requestVersion||draft!==held||draft.suggestion!==target)return;message(error.message,true);draft.target = '';draft.suggestion = null;}
      }
      paintTargetFields();
    });
    host.append(field('保存至',select));
    if(prepared.suggestions.length > 1) host.append(make('p','有多个匹配段落，请明确选择；不会自动覆盖。','settings-help-text'));
    if(!prepared.suggestions.length) host.append(make('p','未找到明确目标。可新建资料文档，原条目仍留在当前目录。','settings-help-text'));
    if(prepared.limited) host.append(make('p','目标建议覆盖有限；未找到不代表资料库中没有相关内容。','settings-help-text'));
    const targetFields = make('div'); targetFields.id = 'notify-publication-target-fields'; host.append(targetFields);
    const preview = button('核对保存差异',previewDraft,'btn-primary'); preview.id = 'notify-publication-review'; preview.dataset.publicationWrite = '';
    host.append(preview,button('重新核对材料，保留正文',refreshMaterials),button('放弃资料草稿',() => {if(!busy&&!pending && confirm('放弃这份资料草稿？人工文档编辑器的草稿保持。')) {requestVersion++;draft = null;reviewed = null;paintDraft();element('preview').hidden = true;availabilityChanged();}},'btn-ghost'));
    paintTargetFields();availabilityChanged();
  }

  function paintTargetFields() {
    const host = element('target-fields'); if(!host || !draft) return;
    host.replaceChildren();
    if(draft.target === 'new') {
      for(const [key,label] of [['title','文档标题'],['filename','文件名']]) {const input = make('input');input.type = 'text';input.value = draft[key];input.id = `notify-publication-${key}`;input.addEventListener('input',() => {if(busy||pending)return;draft[key] = input.value;changed();});host.append(field(label,input));}
    } else if(draft.suggestion) {
      host.append(make('p',`明确目标：《${draft.suggestion.title}》 / ${draft.suggestion.heading} · 修订 ${draft.suggestion.document_revision}`,'settings-help-text'));
      const before = make('details',null,'disclosure-panel disclosure-panel--detail');before.append(make('summary','查看目标完整文档'),make('pre',draft.targetBody || '目标正文正在读取','notify-content-document'));host.append(before);
      if(draft.suggestion.section && Number.isSafeInteger(draft.suggestion.occurrence)) {
        const remember = make('input');remember.type = 'checkbox';remember.id = 'notify-publication-remember-target';remember.checked = Boolean(draft.rememberTarget);
        remember.addEventListener('change',()=>{if(busy||pending)return;draft.rememberTarget=remember.checked;changed();});
        host.append(field('保存此主题与用途的目标段落，供下次整理建议',remember),make('p','仅保存建议规则；今后的正文仍需逐次审阅确认，不会自动写入。','settings-help-text'));
      }
    }
  }

  async function prepare(entries,binding = null) {
    if(busy || pending) return;
    if(draft && !confirm('已有资料草稿，替换为这次选择？人工文档编辑器的草稿保持。')) return;
    busy = true;message('正在核对当前材料与来源…');availabilityChanged();
    const version = ++requestVersion;
    try {
      const prepared = await dataOf(read('publication_prepare',{entries},binding));
      if(version !== requestVersion) return;
      if(prepared.model_called !== false || !prepared.materials?.length) throw new Error('材料准备结果不完整。');
      draft = {prepared,binding:sharedBinding(prepared),entries:structuredClone(entries),texts:prepared.materials.map(material => material.draft),
        title:prepared.materials[0].topic,filename:'整理资料.md',target:'',suggestion:null,targetBody:'',operation:operationKey(prepared.operation_epoch)};
      reviewed = null;activateNotifyPage('resources/knowledge',{doc,returnTo:true,target:'notify-publication-panel'});paintDraft();message('材料已核对，请凝练正文并明确选择目标。');
    } catch(error) {message(error.message,true);activateNotifyPage('resources/knowledge',{doc,returnTo:true,target:'notify-publication-panel'});}
    finally {busy = false;availabilityChanged();}
  }

  async function refreshMaterials() {
    if(!draft || busy || pending || !confirm('重新核对材料来源与当前版本？正文保留，原目标与审阅需重新选择。')) return;
    const held = draft;busy = true;availabilityChanged();
    try {
      const entries = [];
      for(const entry of held.entries) {const detail = await dataOf(read('learned_item',{id:entry.id},held.binding)); entries.push({id:detail.item.id,revision:detail.item.revision});}
      const prepared = await dataOf(read('publication_prepare',{entries}));
      const texts = new Map(held.prepared.materials.map((material,index) => [material.entry.id,held.texts[index]]));
      draft = {...held,prepared,entries,binding:sharedBinding(prepared),texts:prepared.materials.map(material => texts.get(material.entry.id) ?? material.draft),operation:operationKey(prepared.operation_epoch),target:'',suggestion:null,targetBody:'',rememberTarget:false};
      changed();paintDraft();message('已读取当前材料；正文保留，请逐项核对变化后重新选择目标。');
    } catch(error) {message(error.message,true);}
    finally {busy = false;availabilityChanged();}
  }

  async function previewDraft() {
    if(!draft || busy || pending || !canWrite() || !sameSharedBinding(draft.binding,getView())) return;
    let request;
    try {request = publicationRequest(draft);} catch(error) {message(error.message,true);return;}
    busy = true;availabilityChanged();
    const version=++requestVersion;const held=draft;
    try {const result = await dataOf(read('publication_preview',request,held.binding));if(version!==requestVersion||draft!==held)return;reviewed = {request,result,binding:held.binding};paintPreview();message('请核对完整差异；确认后只保存此文档。');}
    catch(error) {reviewed = null;message(`${error.message}；草稿保留。`,true);}
    finally {busy = false;availabilityChanged();}
  }

  function paintPreview() {
    const host = element('preview');if(!host || !reviewed) return;host.hidden = false;
    const {request,result} = reviewed;
    host.replaceChildren(make('h4',request.target.kind === 'new' ? '审阅新文档' : '审阅资料段更新'),make('p',`已覆盖 ${result.covered} 份材料 · ${result.model_called === false ? '没有新增模型调用' : '处理方式待核验'} · 原人工段落保留`,'settings-help-text'));
    const diff = make('div',null,'notify-learning-diff');
    for(const row of changeDiff(result.before,result.after)) diff.append(make('pre',`${{removed:'− ',added:'+ ',same:'  '}[row.kind]}${row.text}`,`notify-learning-diff-${row.kind}`));
    const full = make('details',null,'disclosure-panel disclosure-panel--detail');full.append(make('summary','查看完整保存结果'),make('pre',result.after,'notify-content-document'));
    const submit = button(request.target.kind === 'new' ? '创建资料文档' : '保存至所选文档',commit,'btn-primary');submit.id = 'notify-publication-commit';submit.dataset.publicationWrite = '';
    host.append(diff,full,submit,button('返回修改',() => {host.hidden = true;element('draft')?.scrollIntoView?.({block:'start'});},'btn-ghost'));
    host.scrollIntoView?.({block:'nearest'});
  }

  async function commit() {
    if(!reviewed || busy || pending || !canWrite() || !sameSharedBinding(reviewed.binding,getView())) return;
    const captured = structuredClone(reviewed);const operation = captured.request.operation;
    busy = true;availabilityChanged();
    try {
      const result = await dataOf(write('publication_commit',{preview:captured.request,preview_digest:captured.result.preview_digest},captured.binding));
      if(!receiptMatches(result.receipt,operation)||result.receipt.operation_kind!=='knowledge_publication') throw new Error('发布回执不完整，需要读取原操作核对。');
      completed(result.receipt);
    } catch(error) {
      if(sharedOutcomeUnknown(error)) pending = {...captured,operation,committed:error?.body?.data?.outcome === 'committed',checked:false};
      message(pending ? '发布结果待核对；保留原操作，不会重复创建或保存。' : `${error.message}；正文和原版本已保留，请重新核对。`,true);
    } finally {busy = false;availabilityChanged();}
  }

  function completed(receipt) {
    const result = receipt.result;pending = null;draft = null;reviewed = null;paintDraft();element('preview').hidden = true;
    message(`资料已保存 · 文档修订 ${result.revision}。原学习条目保留；下载知识包需另行审阅。`);
    const open = button('打开已保存文档',() => {doc.dispatchEvent(new CustomEvent('bilistream:open-knowledge-document',{detail:{id:result.document_id}}));});element('message')?.append(open);
  }

  async function recover() {
    if(!pending || busy) return;busy = true;availabilityChanged();
    try {const {receipt} = await dataOf(read('publication_operation',pending.operation,pending.binding));if(!receiptMatches(receipt,pending.operation) || receipt.operation_kind !== 'knowledge_publication' || receipt.result.kind !== 'publication') throw new Error('原发布回执尚未核对');completed(receipt);}
    catch(error) {pending.checked = true;message(`原发布结果仍未证明：${error.message}。草稿保留，不会重新提交。`,true);}
    finally {busy = false;availabilityChanged();}
  }

  async function loadDocuments() {
    if(busy) return;busy = true;
    try {
      const data = await dataOf(read('knowledge_list'));exportBinding = sharedBinding(data);documents = (data.docs || []).filter(document => document.scope?.all_assistant_groups === true).slice(0,256);selectedFiles.clear();
      element('files')?.replaceChildren(...documents.map(document => {const check = make('input');check.type = 'checkbox';check.value = document.id;check.addEventListener('change',() => {if(check.checked) selectedFiles.set(document.id,document.revision);else selectedFiles.delete(document.id);availabilityChanged();});return field(`${document.title || document.filename} · 修订 ${document.revision} · ${document.source_pack ? `包来源 ${document.source_pack}` : '人工文档'}`,check);}));
      if(element('export-message')) element('export-message').textContent = `已读取保存节点 ${exportBinding.writer} 的 ${documents.length} 份公开范围文档；最多选择 16 份。`;
    } catch(error) {if(element('export-message')) element('export-message').textContent = error.message;}
    finally {busy = false;availabilityChanged();}
  }

  async function download() {
    if(busy || pending || !canWrite() || !sameSharedBinding(exportBinding,getView()) || !element('public-confirmed')?.checked) return;
    if(!selectedFiles.size || selectedFiles.size > 16) {element('export-message').textContent = '选择 1–16 份已保存文档。';return;}
    const payload = {documents:[...selectedFiles].map(([id,revision]) => ({id,revision})),public_confirmed:true};
    for(const key of ['id','title','version','license','attribution']) payload[key] = element(`pack-${key}`)?.value.trim() || '';
    busy = true;availabilityChanged();element('export-message').textContent = '正在核对文件版本、公开来源与授权…';
    try {const data = await dataOf(write('publication_export',payload,exportBinding));const file = publicationZip(data);const url = URL.createObjectURL(file.blob);const link = make('a');link.href = url;link.download = file.filename;link.click();URL.revokeObjectURL(url);element('export-message').textContent = `已生成 ${file.filename}；仅下载文件，没有安装或导入任何节点。`;}
    catch(error) {element('export-message').textContent = `文件生成未完成：${error.message}`;}
    finally {busy = false;availabilityChanged();}
  }

  function wire() {
    if(!element('panel')) return;
    element('select')?.addEventListener('click',() => openLearned({state:'enabled',audience:{kind:'global'}},doc));
    element('recover')?.addEventListener('click',recover);
    element('end-wait')?.addEventListener('click',() => {if(pending?.checked && confirm('结束原发布等待？原结果仍未证明，草稿保留；再次编辑须重新核对材料，不会重放此操作。')) {pending = null;reviewed = null;if(draft) draft.operation = null;message('原操作未重放；请先重新核对材料。');availabilityChanged();}});
    element('documents')?.addEventListener('click',loadDocuments);element('download')?.addEventListener('click',download);element('public-confirmed')?.addEventListener('change',availabilityChanged);
    doc.addEventListener('bilistream:prepare-publication',event => {const detail = event.detail || {};if(Array.isArray(detail.entries)) prepare(detail.entries,sharedBinding(detail.binding));});
    doc.addEventListener('bilistream:knowledge-document-read',event => paintDocumentBlocks(event.detail));
    availabilityChanged();
  }
  function paintDocumentBlocks(detail) {
    const editor = doc.getElementById('notify-llm-knowledge-editor');if(!editor) return;
    doc.getElementById('notify-publication-document-blocks')?.remove();
    if(!detail?.publication?.blocks?.length) return;
    const host = make('details',null,'disclosure-panel disclosure-panel--detail');host.id = 'notify-publication-document-blocks';
    host.append(make('summary',`资料来源段（${detail.publication.blocks.length}）`),make('p','这些段落保留来源依赖，不能在全文编辑中解除。人工段落可继续原样编辑；失效段可单独删除。','settings-help-text'));
    for(const block of detail.publication.blocks) {
      const row = make('section');row.append(make('p',`${block.origin.kind === 'local' ? '由当前学习条目整理' : '外部出版快照'} · ${block.usable ? '来源仍可用' : '当前不可采用'}`));
      const bytes = new TextEncoder().encode(detail.body);row.append(make('pre',new TextDecoder().decode(bytes.slice(block.start,block.end)),'notify-content-document'));
      for(const reference of block.origin.entries || [])row.append(button(`查看来源修订 ${reference.revision}`,()=>openLearned({id:reference.id},doc),'btn-ghost'));
      if(block.origin.kind==='local'&&block.usable){
        row.append(button('编辑此资料段',async()=>{
          if(busy||pending||!canWrite()||draft&&!confirm('替换当前资料草稿为此资料段？原文档编辑器草稿保留。'))return;
          busy=true;availabilityChanged();
          try{
            const prepared=await dataOf(read('publication_prepare',{entries:block.origin.entries},detail.binding));
            const suggestion={document_id:detail.id,document_revision:detail.document.revision,body_sha256:detail.publication.body_sha256,title:detail.document.title,heading:'所选资料段',section:null,reason:'explicit_block'};
            prepared.suggestions=[suggestion];
            draft={prepared,binding:detail.binding,entries:block.origin.entries,texts:prepared.materials.map(material=>material.draft),title:detail.document.title,filename:detail.document.filename,target:'existing',suggestion,targetBody:detail.body,operation:operationKey(prepared.operation_epoch),replaceBlock:block.id};
            reviewed=null;activateNotifyPage('resources/knowledge',{doc,target:'notify-publication-panel'});paintDraft();message('已按原来源准备替换草稿。请核对语义与限定后审阅差异。');
          }catch(error){message(error.message,true);}finally{busy=false;availabilityChanged();}
        }));
      }
      const remove = button('审阅删除此资料段',async()=>{
        if(busy || pending || !canWrite() || !sameSharedBinding(detail.binding,getView()) || !confirm('删除这一资料段？其他人工正文保留；不会删除原学习条目。'))return;
        if(draft && !confirm('替换当前资料草稿为这次删除审阅？人工文档草稿仍保留。'))return;
        const publication = detail.publication;
        const request = {operation:operationKey(publication.operation_epoch),identity_digest:publication.identity_digest,
          target:{kind:'existing',id:detail.id,revision:detail.document.revision,body_sha256:publication.body_sha256},edits:[],remove_blocks:[block.id],routes:[]};
        busy = true;availabilityChanged();
        try {const result = await dataOf(read('publication_preview',request,detail.binding));draft = null;reviewed = {request,result,binding:detail.binding};activateNotifyPage('resources/knowledge',{doc,target:'notify-publication-panel'});paintDraft();paintPreview();message('已准备删除差异，请核对后明确保存。');}
        catch(error){message(error.message,true);}
        finally {busy = false;availabilityChanged();}
      },'btn-ghost btn-danger');remove.disabled = !canWrite();row.append(remove);host.append(row);
    }
    editor.append(host);
  }
  return {wire,prepare,recover,availabilityChanged,get draft(){return draft;},get pending(){return pending;}};
}
