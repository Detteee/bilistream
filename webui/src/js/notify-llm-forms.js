// 群助手面板的交互层：读表单、写接口、把结果放回界面。
//
// 状态全部活在 `createLlmPanel()` 的闭包里——模块级没有任何变量，面板只有一份
// 实例，由 `initNotifyLlm` 建。这样「谁改了什么」只有一处可查，也不会出现两个
// 页签各持一份模块状态的老问题。
import { deleteJson, fetchWithWebUiAuth, postJson, postJsonApi, putJson, readJsonApiResponse } from './api.js';
import { bindDialog, bindListboxKeyboard } from './dialog.js';
import { showNotification } from './dom.js';
import { botProfileWriteError, formatUtc8 } from './notify-state.js';
import { settingsWriterView } from './notify-management.js';
import { sharedRead, sharedWrite, sharedBinding, sharedEdit, sameSharedBinding, sharedOutcomeUnknown, sharedBindingError, mergeSharedSettings, sharedQuery } from './notify-shared.js';
import { parseModelTokens, normalizeLearning, normalizeDecide, learningIssue, llmPatchIssues, llmIssueTarget, memoryDeletePrecondition } from './notify-llm-view.js';
import { createLearningReview } from './notify-llm-learning.js';
import { createContentManager } from './notify-content.js';
import { createKnowledgePublication } from './notify-knowledge-publish.js';
import { createCharacterEditor } from './notify-llm-characters.js';

import { AUTH_LABELS, IDS, LLM_AUTHS, LLM_DECIDE_PATH, LLM_DECIDE_TEST_PATH, LLM_UNMUTE_PATH, LLM_EFFORT_BUDGET, LLM_EFFORT_CUSTOM, LLM_MAX_EFFORTS, LLM_MAX_MODELS, LLM_MAX_PERSONAS, LLM_MAX_PINS, LLM_MAX_PIN_BYTES, LLM_MAX_PROVIDERS, LLM_PICKER_PATH, LLM_PROTOCOLS, LLM_KNOWLEDGE_DELETE_CONFIRM, LLM_KNOWLEDGE_EMPTY, LLM_KNOWLEDGE_REJECT, LLM_MAX_SEARCH_PROVIDERS, LLM_SEARCH_KIND_LABELS, LLM_SEARCH_PATH, LLM_SEARCH_TEST_PATH, LLM_SWITCHES, LLM_THINKING_FORMATS, NEW_PROVIDER_ID, NEW_SEARCH_PROVIDER_ID, PERSONA_PATH, PROTOCOL_LABELS, STICKER_MAX_TAG_CHARS, STICKER_MAX_TAGS, THINKING_LABELS, addModelEffort, cloneProvider, cloneSearchProvider, decideDirty, decideErrorMessage, decideFromResponse, decidePatch, effort, ensureReasoningEffort, filterModelCatalog, intOr, knowledgeClientReject, knowledgeDeletePath, knowledgeErrorMessage, knowledgeScopeQuery, knowledgeUploadPath, LLM_MEME_PATH, LLM_MEME_BULK_PATH, memeBulkBody, memeBulkProblem, memeBulkResultText, LLM_MEME_DELETE_CONFIRM, memeClientReject, memeDeletePath, memeErrorMessage, memeSaveBody, normalizeMeme, LLM_PACKS_IMPORT_PATH, packImportPayload, packImportSummary, packsErrorMessage, normalizePacks, normalizeKnowledgeDocs, normalizeKnowledgePreferPacks, mergeKnowledgePreferOrder, normalizeCaptionPreferPacks, mergeCaptionPreferOrder, normalizeKnowledgePreferDocs, mergeKnowledgePreferDocsOrder, normalizeCaptionPreferDocs, mergeCaptionPreferDocsOrder, normalizeMemoryKnobs, memoryKnobsPatch, normalizeTalk, llmElements, llmPatch, llmPatchMatches, llmView, memberDeletePath, memberGroups, memoryDeletePath, memoryClearPath, mergeSelectedModels, modelCatalogErrorMessage, modelsMeta, normalizeKnowledgeDoc, normalizeMemberProfiles, normalizeModel, normalizePersonas, normalizeProvider, normalizeSearch, normalizeSearchProvider, off, parseAliases, parseModelCatalog, parsePins, parseStickerTags, personaCopyDraft, personaDefaultSubmit, personaDraftDirty, personaEditorHeading, personaSaveBody, personaSaveLabel, personaTableAfterDelete, pinStats, providerErrorMessage, providerFromResponse, providerKey, providerLabel, providerPreset, providerProbeBody, providerTableAfterDelete, providersPayload, removeModelEffort, searchDirty, searchErrorMessage, searchFromResponse, searchKindNeedsKey, searchPatch, searchProviderKey, searchProviderLabel, moveSearchProviderInList, stickerDeletePath, stickerErrorMessage, stickerGroups, stickerNameFromFile, stickerPreviewPath, stickerTagsPath, stickerTagsProblem, stickerUploadPath, validateLlmPatch, validatePersonaBuiltin, validatePersonaCards, validateProviders, validateWake, wakePatch, parseWakeKeywords } from './notify-llm-view.js';

import { modelPair, modelPairValue, modelRoleValues, modelRolePlan, modelGroupRoutes, modelRouteRows,
  editModelRoutes, LLM_MAX_MODEL_ROUTES, LLM_PRESETS, LLM_VISION_TEST_PATH, visionFileProblem, visionErrorMessage } from './notify-llm-view.js';

import { bindCards, createCardsState, setHidden, setText } from './notify-llm-cards.js';
import { activateLlmTab } from './notify-llm-tabs.js';
import { revealNotifyTarget } from './notify-navigation.js';
import { publishNotifyScope } from './notify-scope-status.js';
import { bindKnowledgeManager } from './notify-llm-knowledge-forms.js';
import { bindPersonaPresets } from './notify-llm-preset-forms.js';
import { bindStickerManager } from './notify-llm-sticker-forms.js';
import { bindProviderBrowser, modelEditorTarget, rolePickerRows } from './notify-llm-provider-browser.js';
import { imageGenerationStatus } from './notify-image-generation.js';

/// 409 是「别人先改过」而不是校验失败，所有保存路径都要区别对待。
function isConflict(error) {
  return !botProfileWriteError(error)
    && (error?.status === 409 || error?.body?.data?.code === 'revision_conflict');
}

/// 400/409 的文案：人格卡单独翻译，其它接口共用一份。
// 400 的 data.message 是可直接显示的中文整句，原样展示，不追加 field；
// 409 单独翻译成「另一个页签」，提醒用户重新读取而不是覆盖。
export function personaErrorMessage(error) {
  const profile = botProfileWriteError(error);
  if (profile) return profile;
  if (isConflict(error)) {
    const current = error?.body?.data?.current_revision;
    const suffix = Number.isInteger(current) ? `（服务器版本 ${current}）` : '';
    return `另一个页签先改过人格卡${suffix}，请点「重新读取」后再改。`;
  }
  const data = error?.body?.data;
  if (data && typeof data.message === 'string' && data.message.trim()) return data.message;
  return error?.body?.message || error?.message || '保存失败，请稍后重试。';
}

export function personaViewFromResponse(result) {
  const raw = result && typeof result === 'object' ? result : {};
  const view = raw.data && Array.isArray(raw.data.cards) ? raw.data : (Array.isArray(raw.cards) ? raw : null);
  return view ? normalizePersonas({ ...view, shared_edit: sharedEdit(result) ?? sharedEdit(view) }) : null;
}

export async function submitPersonaTable(personas, cards, defaultId, extra = {}, send = putJson) {
  const body = personaSaveBody(personas, cards, defaultId, extra);
  const result = await send(PERSONA_PATH, body);
  const saved = personaViewFromResponse(result);
  if (!saved) throw new Error('服务器没有返回人格卡数据。');
  return saved;
}

export function showPersonaError(els, error) {
  if (!els?.personaError) return;
  els.personaError.textContent = personaErrorMessage(error);
  els.personaError.hidden = false;
  if (els.personaResult) setText(els.personaResult, '');
}

const TALK_NOTICE_KEY = 'notifyTalkContinuousSeen';
function showTalkNotice() {
  try { return typeof window === 'undefined' || window.localStorage?.getItem(TALK_NOTICE_KEY) !== '1'; } catch { return true; }
}

export function createLlmPanel({ onReload } = {}) {
  const state = {
    ...createCardsState(),
    talkNoticeVisible: showTalkNotice(),
    view: null,
    writer: settingsWriterView(null),
    writerStatus: null,
    reload: null,
    busy: false,
    dirty: false,
    commonRevision: null,
    commonBinding: null,
    commonConflict: false,
    commonPending: null,
    commonSaving: false,
    readEpoch: 0,
    commonTarget: null,
    providerVersions: null,
    providerConflict: false,
    providerPending: false,
    providerSaving: false,
    searchBusy: false,
    searchVersions: null,
    searchConflict: false,
    searchPending: null,
    decideBusy: false,
    decideVersions: null,
    decideConflict: false,
    decidePending: null,
    decideKeyTouched: false,
    decideThresholdTouched: false,
    modelRoleDraft: null,
    imageGenerationDraft: null,
    providerBaseline: null,
    modelReturnTo: null,
    visionProbe: { busy: false, token: 0 },
    memoryPending: false,
    personaBaseline: null,
    personaPending: null,
    contentPending: null,
    memeBinding: null,
    memeBulkBinding: null,
    packBinding: null,
    knowledgeUploadBinding: null,
    sharedAvailable: false,
    localSettings: null,
    administrators: { view: null, busy: false, writing: false, pending: null, conflict: false, stale: false, message: '' },
    picker: {
      open: false,
      token: 0,
      triggerId: '',
      providerKey: '',
      providerLabel: '',
      loading: false,
      error: '',
      catalog: [],
      query: '',
      selected: new Set(),
      existing: new Set(),
    },
  };
  state.reload = typeof onReload === 'function' ? onReload : null;
  const lockedControls = new Map();
  const groupModeControls = new Map();
  let groupModes = {};
  const learningElement = id => document.getElementById(`notify-llm-learning-${id}`);
  const learningReview = createLearningReview({getView:()=>state.view,canWrite:()=>state.writer.writable,writeHint:()=>state.writer.text});
  const contentManager = createContentManager({getView:()=>state.view,canWrite:()=>state.writer.writable});
  const publicationManager = createKnowledgePublication({getView:()=>state.view,canWrite:()=>state.writer.writable});
  const characterEditor = createCharacterEditor({getView:()=>state.view,canWrite:()=>state.writer.writable,writeHint:()=>state.writer.text});

function readLearning() {
  const previous = normalizeLearning(state.view?.learning);
  return {
    search_enabled: learningElement('search')?.checked ?? previous.search_enabled,
    public_topics: learningElement('topics') ? learningElement('topics').value.split('\n').map(value=>value.trim()).filter(Boolean) : previous.public_topics,
    batches_per_scope_hour: learningElement('batches') ? Number(learningElement('batches').value) : previous.batches_per_scope_hour,
    model_attempts_per_hour: learningElement('models') ? Number(learningElement('models').value) : previous.model_attempts_per_hour,
    searches_per_hour: learningElement('searches') ? Number(learningElement('searches').value) : previous.searches_per_hour,
  };
}

function paintLearningSettings(replace = false) {
  const value = normalizeLearning(state.view?.learning);
  if(replace){
    groupModes={...state.view?.groupModes};
    if(learningElement('topics'))learningElement('topics').value=value.public_topics.join('\n');
    if(learningElement('search'))learningElement('search').checked=value.search_enabled;
    for(const [id,key] of [['batches','batches_per_scope_hour'],['models','model_attempts_per_hour'],['searches','searches_per_hour']]) if(learningElement(id))learningElement(id).value=String(value[key]);
  }
  for(const id of ['topics','search','batches','models','searches'])if(learningElement(id))learningElement(id).disabled=state.busy || !state.writer.writable || !state.view?.ready;
  const container=document.getElementById('notify-llm-group-modes');
  const controls=[];
  for(const group of state.view?.assistantGroups || []){
    let control=groupModeControls.get(group.local_id);
    if(!control){
      const label=document.createElement('label');const title=document.createElement('span');const select=document.createElement('select');
      for(const [value,text] of [['off','关闭'],['learn','只学习'],['participate','参与并学习']]){const option=document.createElement('option');option.value=value;option.textContent=text;select.append(option);}
      select.addEventListener('change',()=>{groupModes[group.local_id]=select.value;markDirty();});label.append(title,select);control={label,title,select};groupModeControls.set(group.local_id,control);
    }
    control.title.textContent=group.name || group.label || `群 ${group.local_id}`;
    control.select.value=groupModes[group.local_id] || 'participate';
    control.select.disabled=state.busy || !state.writer.writable;
    controls.push(control.label);
  }
  if(container){const previous=Array.from(container.children);if(previous.length!==controls.length || previous.some((row,index)=>row!==controls[index]))container.replaceChildren(...controls);}
  paintAdministrators();
}

function administratorElement(id) {
  return document.getElementById(`notify-learning-admin-${id}`);
}

function administratorScopeValue(scope) {
  return scope?.platform === 'qq' ? `qq:${scope.local_id}:${scope.binding}` : scope?.platform === 'bilibili' ? `bilibili:${scope.room_id}:${scope.binding}` : '';
}

function paintAdministrators() {
  if (!administratorElement('panel')) return;
  const admin = state.administrators;
  const loaded = admin.view;
  const blocked = state.busy || admin.busy || !state.writer.writable || !sameSharedBinding(loaded,state.view) || !Number.isSafeInteger(loaded?.revision) || Boolean(admin.pending) || admin.conflict || admin.stale;
  const list = administratorElement('list');
  const grants = loaded?.grants || [];
  const signature = JSON.stringify([grants, blocked]);
  if (list && list.dataset.signature !== signature) {
    list.dataset.signature = signature;
    list.replaceChildren(...grants.map(grant => {
      const row = document.createElement('li');
      const content = document.createElement('div');
      const name = document.createElement('strong');name.textContent = grant.label || '未填写备注名';
      const scope = document.createElement('small');scope.textContent = grant.resolved && grant.scope ? grant.scope.label : '原授权范围已不可识别';
      const status = document.createElement('span');status.textContent = !grant.resolved ? '历史授权，可直接撤销' : grant.scope?.available === false ? '当前不在可授权范围，可撤销原授权' : '已授权';
      content.append(name, scope, status);
      const revoke = document.createElement('button');revoke.type = 'button';revoke.className = 'btn-ghost btn-danger compact-btn';revoke.textContent = '撤销';revoke.disabled = blocked;
      revoke.setAttribute('aria-label', `撤销「${name.textContent}」在${scope.textContent}的授权`);
      revoke.addEventListener('click', () => revokeAdministrator(grant));
      row.append(content, revoke);return row;
    }));
  }
  setText(administratorElement('count'), loaded ? `· ${grants.length} 项授权` : '');
  setHidden(administratorElement('empty'), Boolean(grants.length));
  setText(administratorElement('empty'), loaded ? '尚未添加管理员。' : admin.busy ? '正在读取授权…' : '展开后读取当前授权，也可点击「重新读取授权」。');
  const implicit = administratorElement('implicit');
  setHidden(implicit, !loaded?.implicit_broadcaster);
  setText(implicit, loaded?.implicit_broadcaster ? '直播间主播拥有本房间的管理权限，无需重复添加；列表中的撤销仅移除额外授权。' : '');
  const scope = administratorElement('scope');
  const scopes = (loaded?.scopes || []).filter(item => item.available !== false && /^[a-f0-9]{64}$/.test(item.binding));
  if (scope) {
    const selected = scope.value;
    const choices = [['', '请选择 QQ 群或 B站直播间'], ...scopes.map(item => [administratorScopeValue(item), item.label])];
    if (selected && !choices.some(([value]) => value === selected)) choices.push([selected, '原选择已失效，请重新选择']);
    const nextSignature = JSON.stringify(choices);
    if (scope.dataset.options !== nextSignature) {
      scope.replaceChildren(...choices.map(([value, label]) => {
        const option = document.createElement('option');option.value = value;option.textContent = label;
        option.disabled = Boolean(value) && !scopes.some(item => administratorScopeValue(item) === value);return option;
      }));
      scope.dataset.options = nextSignature;scope.value = selected || '';
    }
  }
  const selected = scopes.find(item => administratorScopeValue(item) === scope?.value);
  const actor = administratorElement('actor');
  setText(administratorElement('actor-title'), selected?.platform === 'qq' ? '群成员 member_openid' : selected?.platform === 'bilibili' ? 'B站账号 UID' : '平台账号标识');
  if (actor) {actor.inputMode = selected?.platform === 'bilibili' ? 'numeric' : 'text';actor.placeholder = selected?.platform === 'qq' ? '填写本群消息中的 member_openid' : selected?.platform === 'bilibili' ? '填写数字 UID' : '先选择授权范围';}
  const help = selected?.platform === 'qq' ? '使用这个群的消息事件 author.member_openid，不是 QQ 号、昵称或私聊 openid。标识只提交，不回填。'
    : selected?.platform === 'bilibili' ? '填写 B站个人主页中的数字 UID，不是昵称或直播间号。此授权仅作用于所选直播间。'
      : scope?.value ? '原先选择的授权范围已不可用，请明确选择新的群或直播间。填写内容已保留。' : '先选择授权范围；QQ 群与 B站直播间使用不同的账号标识。';
  setText(administratorElement('help'), !state.writer.writable ? `${help} ${state.writer.text}` : help);
  for (const id of ['scope', 'actor', 'label']) {const control=administratorElement(id);if(control)control.disabled=blocked;}
  for (const id of ['save', 'remove']) {const control=administratorElement(id);if(control)control.disabled=blocked || !selected;}
  const reload=administratorElement('reload');if(reload)reload.disabled=admin.busy;
  setText(administratorElement('save'), admin.writing ? '正在保存…' : '添加管理员');
  setText(administratorElement('message'), admin.message);
  publishNotifyScope({id:'trusted-administrators',label:'可信管理员',target:'notify-learning-admin-panel',state:admin.pending?'pending':admin.writing?'saving':admin.conflict?'conflict':loaded?'clean':'unloaded',detail:admin.pending?'请重新读取授权列表并核对结果，不会重复提交。':admin.conflict?'授权或范围已变化，请重新读取后操作。':''});
}

async function readAdministrators({ afterWrite = false } = {}) {
  const admin = state.administrators;
  if (admin.busy) return;
  const changed = admin.pending && !sameSharedBinding(admin.pending.binding,state.view);
  if (changed && !window.confirm('保存节点已变化。读取当前节点的权威授权并结束原操作核对？填写内容保留，不会重复提交。')) return;
  admin.busy = true;paintAdministrators();
  try{
    const result = await sharedRead('administrators', {}, changed ? null : admin.pending?.binding ?? null);
    const view = result?.data;
    if (!view || !Array.isArray(view.scopes) || !Array.isArray(view.grants) || view.revision !== null && !Number.isSafeInteger(view.revision)) throw new Error('授权列表返回不完整，请重新读取。');
    if (admin.pending && !changed && (!sameSharedBinding(view, admin.pending.binding) || !Number.isSafeInteger(view.revision) || view.revision < admin.pending.revision)) throw new Error('读取来源或版本尚未覆盖本次操作，请稍后重新读取。');
    const pending = admin.pending;
    admin.view = view;admin.conflict = false;admin.stale = false;admin.pending = null;
    admin.message = afterWrite ? '授权已保存，列表已更新。' : pending ? '已重新读取当前授权，请核对本次操作结果后再操作。' : '已重新读取授权列表。';
  }catch(error){admin.stale=true;admin.message=`${afterWrite?'授权已保存，':''}读取未完成：${errorMessage(error)}`;}
  finally{admin.busy=false;paintAdministrators();}
}

async function changeAdministrator(method, body) {
  const admin = state.administrators;
  if (state.busy || admin.busy || admin.pending || admin.conflict || admin.stale || !Number.isSafeInteger(admin.view?.revision) || !writerAllows(administratorElement('message'))) return;
  const revision = admin.view.revision;
  const binding = sharedBinding(admin.view);
  admin.busy=true;admin.writing=true;admin.message='正在保存授权…';paintAdministrators();
  let saved = false;
  try{
    const result=await writeShared(method==='PUT'?'administrator_save':'administrator_delete',{...body,expected_revision:revision},binding);
    const nextRevision=result?.data?.revision;
    if(!Number.isSafeInteger(nextRevision))throw new Error('保存结果未返回版本，请重新读取授权并核对。');
    acceptIndependentRevision(revision,nextRevision,binding);
    advanceOtherVersions({revision,binding},{revision:nextRevision,binding},'administrators');
    admin.pending={revision:nextRevision,binding};saved=true;
    if(method==='PUT'){const actor=administratorElement('actor');if(actor)actor.value='';}
  }catch(error){
    if(sharedOutcomeUnknown(error))admin.pending={revision,binding};
    else if(error.status===409)admin.conflict=true;
    admin.message=admin.pending?'授权操作结果待确认，请重新读取列表并核对；不会重复提交。':admin.conflict?'授权或范围已变化，填写内容已保留。请重新读取后操作。':errorMessage(error);
  }finally{admin.busy=false;admin.writing=false;paintAdministrators();}
  if(saved){
    try{await reloadPanel();}catch{admin.message='授权已保存，共用设置读取未完成；原草稿已保留。';}
    await readAdministrators({afterWrite:true});
  }
}

async function saveAdministrator(remove) {
  const admin=state.administrators;
  if(state.busy||admin.busy||admin.pending||admin.conflict||admin.stale||!writerAllows(administratorElement('message')))return;
  const selected=(admin.view?.scopes||[]).find(scope=>scope.available!==false&&/^[a-f0-9]{64}$/.test(scope.binding)&&administratorScopeValue(scope)===administratorElement('scope')?.value);
  let actor=String(administratorElement('actor')?.value||'').trim();
  const label=String(administratorElement('label')?.value||'').trim();
  let problem='';
  let problemField=selected?'actor':'scope';
  if(!selected)problem='请选择当前有效的 QQ 群或 B站直播间。';
  else if(selected.platform==='qq'&&!/^[A-Za-z0-9]{1,128}$/.test(actor))problem='请填写本群消息中的 member_openid（字母和数字），不是 QQ 号或昵称。';
  else if(selected.platform==='bilibili'&&(!/^\d{1,20}$/.test(actor)||BigInt(actor)===0n||BigInt(actor)>18446744073709551615n))problem='请填写有效的 B站数字 UID。';
  else if(!remove){
    problemField='label';
    if(!label)problem='请填写备注名，便于在授权列表中辨认这位管理员。';
    else if(Array.from(label).length>64)problem='备注名最多 64 个字。';
    else if(/[\u0000-\u001f\u007f-\u009f]/.test(label))problem='备注名不能包含换行或控制字符。';
  }
  if(problem){admin.message=problem;paintAdministrators();administratorElement(problemField)?.focus?.();return;}
  if(selected.platform==='bilibili')actor=BigInt(actor).toString();
  if(remove&&!globalThis.window?.confirm?.(`撤销填写账号在「${selected.label}」的额外管理授权？`))return;
  await changeAdministrator('PUT',{platform:selected.platform,local_id:selected.local_id??null,room_id:selected.room_id??null,expected_binding:selected.binding,actor,label,remove});
}

async function revokeAdministrator(grant) {
  const admin=state.administrators;
  if(state.busy||admin.busy||admin.pending||admin.conflict||admin.stale||!writerAllows(administratorElement('message')))return;
  if(!admin.view?.grants.some(current=>current.id===grant.id))return;
  const scope=grant.resolved&&grant.scope?grant.scope.label:'原授权范围（当前无法识别）';
  if(!globalThis.window?.confirm?.(`撤销「${grant.label||'未填写备注名'}」在${scope}的额外管理授权？`))return;
  await changeAdministrator('DELETE',{id:grant.id});
}

function releaseWriterControls() {
  for (const [control, previous] of lockedControls) control[previous.property] = previous.value;
  lockedControls.clear();
}

function applyWriterControls() {
  const els = elements();
  const writer = state.writer;
  for (const key of ['visionTest','searchTest','decideTest']) if (els[key]) els[key].title='在当前页面节点执行，使用本机已保存的密钥；不会在保存节点重复测试。';
  if (state.searchPending && els.searchSave) els.searchSave.disabled = true;
  if (state.decidePending && els.decideSave) els.decideSave.disabled = true;
  if (state.personaPending) {
    for (const key of ['personaSave', 'personaSaveDefault', 'personaNew', 'personaCopy']) if (els[key]) els[key].disabled = true;
  }
  if(state.memoryPending){
    for(const control of [els.memoryClear,...(document.querySelectorAll?.('.notify-llm-memory-delete') || [])])if(control)control.disabled=true;
  }
  setText(els.managementText, writer.text);
  if (els.management) els.management.dataset.state = writer.state;
  if (els.managementLink) {
    els.managementLink.hidden = !writer.url;
    if (writer.url) els.managementLink.href = writer.url;
    else els.managementLink.removeAttribute?.('href');
    els.managementLink.textContent = writer.nodeId ? `打开 ${writer.nodeId} 管理` : '';
    els.managementLink.target = '_blank';
    els.managementLink.rel = 'noopener noreferrer';
  }
  setText(els.knowledgeAccess, writer.writable ? '文档单独保存；来源用法随群助手设置保存。' : writer.text);
  if (writer.writable) return;
  const lock = control => {
    if (!control) return;
    const text = control.tagName === 'TEXTAREA' || control.tagName === 'INPUT' && ['text', 'number', 'password', 'url'].includes(control.type);
    const property = text ? 'readOnly' : 'disabled';
    if (!lockedControls.has(control)) lockedControls.set(control, { property, value: control[property] });
    control[property] = true;
  };
  for (const key of [
    'enabled','commentLive','commentGrace','pins','aliases','talkRange','talkValue','postBotSeconds','replyLimitEnabled','replyLimit',
    'wakeName','wakeTopic','wakeChance','wakeKeywords','model','visionModel','modelChoose','plannerChoose','visionChoose','providerAdd','saveConfig',
    'imageEnabled','imageProvider','imageModel','imageHourly',
    'memoryRoomLines','memoryRoomChars','memoryIdleSecs','memoryShortTurns','memoryShortChars','memoryImportance',
    'memoryFreshHalfDays','memoryEpisodesPerGroup','memoryEpisodesTotal','memoryClear',
    'searchEnabled','searchMode','searchUses','searchProviderAdd','searchSave',
    'decideEnabled','decideStyle','decideEndpoint','decideModel','decideThreshold','decidePerHour','decideHourlyEnabled','decideKey','decideSave',
    'personaDefault','personaName','personaContent','personaSave','personaNew','personaCopy','personaSaveDefault',
    'kbSearchEnabled','memeGlossaryEnabled','memeLookupEnabled','knowledgeUpload','knowledgeTitle','knowledgeFile',
    'knowledgeScopeAll','knowledgeScopeGroups','memeSave','memeBulkImport','packsImport',
  ]) lock(els[key]);
  for (const item of LLM_SWITCHES) lock(document.getElementById(`notify-llm-switch-${item.key}`));
  for (const id of ['notify-llm-persona-presets-install', 'notify-sticker-collect-enabled', 'notify-sticker-collect-budget']) lock(document.getElementById(id));
  for (const selector of [
    '.notify-llm-provider-delete','.notify-llm-provider-save','.notify-llm-persona-restore',
    '.notify-llm-persona-default-action','.notify-llm-persona-delete','.notify-llm-persona-save-as',
    '.notify-llm-memory-delete','.notify-llm-member-name','.notify-llm-member-name-save','.notify-llm-participation-unmute','.notify-llm-meme-delete',
    '.notify-llm-knowledge-scope-id',
    '.notify-llm-route-row button',
  ]) for (const control of document.querySelectorAll?.(selector) || []) lock(control);
  for (const container of [els.providerList, els.searchProviderList]) {
    for (const control of container?.querySelectorAll?.('input, select, textarea') || []) lock(control);
    for (const control of container?.querySelectorAll?.('button') || []) {
      if (!/(?:cancel|fetch-models|effort-toggle|provider-edit)/.test(control.className || '')) lock(control);
    }
  }
}

function writerAllows(errorElement) {
  if (state.writer.writable) return true;
  if (errorElement) showError(errorElement, state.writer.text);
  applyWriterControls();
  return false;
}

function updateWriterStatus(data) {
  releaseWriterControls();
  state.writerStatus = data;
  state.writer = settingsWriterView(data, typeof window === 'undefined' ? null : window.configData,
    state.sharedAvailable ? state.view?.sharedEdit ?? null : null);
  knowledgeManager.availabilityChanged();
  presetManager.availabilityChanged?.();
  applyWriterControls();
  syncSaveConfigEnabled();
  stickerManager.status(data?.image_collection ?? null);
  paintLearningSettings();
  learningReview.availabilityChanged();
  contentManager.availabilityChanged();
  publicationManager.availabilityChanged();
  characterEditor.availabilityChanged();
}

function isConflict(error) {
  return !botProfileWriteError(error)
    && (error?.status === 409 || error?.body?.data?.code === 'revision_conflict');
}

function elements() {
  return llmElements(document);
}

function setPersonaControls(disabled) {
  const els = elements();
  for (const key of ['personaDefault', 'personaName', 'personaContent', 'personaSave',
    'personaCancel', 'personaNew', 'personaCopy', 'personaSaveDefault', 'personaReload']) {
    if (els[key]) els[key].disabled = disabled;
  }
  if (typeof document !== 'undefined' && typeof document.querySelectorAll === 'function') {
    for (const button of document.querySelectorAll('.notify-llm-persona-edit, .notify-llm-persona-save-as, .notify-llm-persona-restore, .notify-llm-persona-default-action, .notify-llm-persona-delete')) {
      button.disabled = disabled;
    }
  }
}

function setStickerControls(disabled) {
  const els = elements();
  for (const key of ['stickerName', 'stickerTags', 'stickerFile', 'stickerAdd']) {
    if (els[key]) els[key].disabled = disabled;
  }
  if (typeof document !== 'undefined' && typeof document.querySelectorAll === 'function') {
    for (const button of document.querySelectorAll('.notify-llm-sticker-delete, .notify-llm-sticker-edit-tags')) {
      button.disabled = disabled;
    }
  }
}

async function reloadPanel() {
  if (typeof state.reload === 'function') return state.reload();
}

function versionsOf(view = state.view) {
  return { revision: view?.revision, secretRevision: view?.secretRevision, binding: sharedBinding(view) };
}

async function writeShared(operation, payload, binding) {
  if (!sameSharedBinding(binding, state.view)) throw sharedBindingError();
  const result = await sharedWrite(operation, payload, binding);
  const configWrite=['config','providers','search','decide','administrator_save','administrator_delete'].includes(operation);
  const outdated = configWrite && (Number.isSafeInteger(result.data?.revision) && result.data.revision < state.view.revision
    || Number.isSafeInteger(result.data?.secret_revision) && result.data.secret_revision < state.view.secretRevision);
  if (!sameSharedBinding(binding, state.view) || outdated) {
    const error = sharedBindingError();
    error.body.data.outcome = 'committed';
    throw error;
  }
  return result;
}

function localProbeAllows(kind, selected, suppliedKey, errorElement) {
  if (suppliedKey || state.writerStatus?.openid_writer?.is_local === true) return true;
  const local=state.view?.localProbe;
  const saved=kind==='provider' ? local?.providers?.find(row=>row.id===selected?.id)
    : kind==='search' ? local?.search?.providers?.find(row=>row.id===selected?.id) : local?.decide;
  const normalize=kind==='provider'?normalizeProvider:kind==='search'?normalizeSearchProvider:normalizeDecide;
  if (saved && JSON.stringify(normalize(saved))===JSON.stringify(normalize(selected))) return true;
  showError(errorElement,'本机尚未读取到相同的已保存配置；请等待同步后重新读取，或在测试输入中提供完整配置与密钥。此操作只在本机执行。');
  return false;
}

function showRecovery(key, target, discard) {
  const pending = state[key];
  const id = `notify-shared-recovery-${key}`;
  let container = document.getElementById(id);
  if (!pending) { if (container) container.hidden = true; return; }
  if (!container) {
    container = document.createElement('div');container.id = id;container.className = 'notify-llm-actions';
    const read = document.createElement('button');read.type = 'button';read.className = 'btn-secondary';read.textContent = '重新读取并核对结果';
    const accept = document.createElement('button');accept.type = 'button';accept.className = 'btn-ghost';accept.textContent = '采用读取内容，结束核对';
    read.addEventListener('click', async () => {
      const original = state[key];
      if (!original || state.busy) return;
      const observed = sharedBinding(state.view);
      const changed = !sameSharedBinding(original.binding,observed) || state.writerStatus?.openid_writer?.node_id !== original.binding?.writer;
      if (changed && !window.confirm('原保存节点已变化。读取当前权威内容以供核对？原操作不会重新提交，草稿继续保留。')) return;
      setBusy(true);
      try {
        const result = await sharedRead('settings', {}, changed ? null : original.binding);
        if (!sameSharedBinding(result,state.view) && (!changed || !sameSharedBinding(observed,state.view))) throw sharedBindingError();
        update(mergeSharedSettings(state.localSettings, result));
        if (state[key] === original) { original.checked = true;original.checkedBinding=sharedBinding(result); }
        showError(target, changed ? '已读取当前保存节点；无法据此证明原节点操作结果。请比较草稿与当前内容，再决定是否采用读取内容；不会重复提交。' : '已读取保存节点的当前内容。请核对结果；不会重复提交。');
      } catch (error) { showError(target, errorMessage(error)); }
      finally { setBusy(false);showRecovery(key,target,discard); }
    });
    accept.addEventListener('click', () => {
      const original = state[key];
      if (state.busy || !original?.checked || !sameSharedBinding(original.checkedBinding, state.view)) return;
      if (!window.confirm('采用刚读取的服务器内容并结束核对？此编辑器草稿将清除，不会再次提交。')) return;
      state[key] = null;discard();hideError(target);container.hidden = true;
    });
    container.append(read,accept);(target?.parentElement || target?.parentNode)?.append(container);
  }
  container.hidden = false;
  const buttons = container.children || [];
  if (buttons[0]) buttons[0].disabled = state.busy;
  if (buttons[1]) buttons[1].disabled = state.busy || !pending.checked || !sameSharedBinding(pending.checkedBinding,state.view);
}

function refreshIndependentRecovery() {
  const els = elements();
  showRecovery('searchPending', els.searchError, () => {
    state.searchVersions=null;state.searchConflict=false;state.searchProviderDraft=null;state.searchProviderKeys=new Map();state.editingSearchProvider=null;state._searchActiveId=null;
    screen.renderSearchInto(document,els,state.view,{busy:false,dirty:false});refreshSearchDirty();
  });
  showRecovery('decidePending', els.decideError, () => {
    state.decideVersions=null;state.decideConflict=false;state.decideKeyTouched=false;state.decideThresholdTouched=false;
    screen.renderDecideInto(document,els,state.view,{busy:false,dirty:false});refreshDecideDirty();
  });
  showRecovery('personaPending', els.personaError, () => {
    state.personaDraftDefault=null;clearPersonaEditor();screen.renderPersonaInto(document,els,state.view.personas,{busy:false,ready:true});refreshPersonaDirty();
  });
  if (state.memoryPending && typeof state.memoryPending === 'object') showRecovery('memoryPending', els.memoryError, () => {
    screen.renderMemoryInto(document,els,state.view,!state.writer.writable);
  });
  if (state.contentPending) showRecovery('contentPending', document.getElementById(state.contentPending.target), () => {
    state.memeBinding=null;clearMemeEditor();refreshMemes();
  });
}

function holdContent(error, binding, target) {
  if (!sharedOutcomeUnknown(error)) return;
  state.contentPending = { binding, target: target?.id || IDS.knowledgeOperationError, checked: false };
  refreshIndependentRecovery();
}

function checkedSwitch(key) {
  return document.getElementById(`notify-llm-switch-${key}`)?.checked === true;
}

function syncSaveConfigEnabled() {
  const els = elements();
  const editing = state.editingProvider !== null || state.editingSearchProvider !== null;
  const canSave = state.dirty === true
    && state.busy !== true
    && state.view?.ready === true
    && state.writer.writable
    && !state.commonPending
    && !editing;
  if (els.saveConfig) els.saveConfig.disabled = !canSave;
  if (els.saveConfig) els.saveConfig.textContent = state.commonSaving ? '正在保存…' : '保存共用AI设置';
  const reason = !state.view?.ready ? '尚未读取共用AI设置。' : state.commonPending ? '保存结果待核对，请重新读取后确认；不会重复提交。' : state.busy ? '正在完成当前操作。' : !state.writer.writable ? state.writer.text : editing ? '请先完成或取消提供商、搜索源编辑。' : state.commonConflict ? `草稿基于版本 ${state.commonRevision}，当前服务器版本 ${state.view.revision}；保存前需确认。` : state.dirty ? '一起保存全部共用AI草稿，独立卡片仍各自保存。' : '没有未保存的共用AI设置。';
  setText(document.getElementById('notify-llm-save-reason'), reason);
  const discard=document.getElementById('notify-llm-config-discard');
  if(discard){discard.hidden=!state.dirty&&!state.commonPending;discard.disabled=state.busy;}
  const reread=document.getElementById('notify-llm-config-reread');
  if(reread){reread.hidden=!state.commonPending&&!state.commonConflict&&state.sharedAvailable;reread.disabled=state.busy;}
  const marker = document.getElementById(IDS.configDirty);
  if (marker) marker.hidden = state.dirty !== true;
  const scope = marker?.closest?.('.notify-save-scope')
    || els.saveConfig?.closest?.('.notify-save-scope');
  const saveState = scope?.querySelector?.('.notify-save-state');
  if (saveState) {
    saveState.textContent = state.dirty ? '未保存' : '已保存';
    const classes = String(saveState.className || '').split(/\s+/).filter(Boolean);
    const next = classes.filter(c => c !== 'is-dirty');
    if (state.dirty) next.push('is-dirty');
    saveState.className = next.join(' ');
  }
  publishNotifyScope({ id: 'ai', label: '共用AI设置', target: state.commonTarget || IDS.enabled, state: !state.view?.ready ? 'unloaded' : state.commonPending ? 'pending' : state.commonSaving ? 'saving' : state.commonConflict ? 'conflict' : state.dirty ? 'dirty' : 'clean', detail: reason });
  let comparison=document.getElementById('notify-llm-conflict-current');
  if(!comparison&&state.commonConflict){comparison=document.createElement('details');comparison.className='disclosure-panel disclosure-panel--detail';comparison.id='notify-llm-conflict-current';els.configError?.parentElement?.append(comparison);}
  if(comparison){
    comparison.hidden=!state.commonConflict;
    const identity=JSON.stringify([sharedBinding(state.view),state.view.revision]);
    if(state.commonConflict&&comparison.dataset.identity!==identity){
      comparison.dataset.identity=identity;
      const title=document.createElement('summary');title.textContent=`比较服务器当前设置（版本 ${state.view.revision}）`;
      const text=document.createElement('pre');
      text.textContent=JSON.stringify({'保存节点':sharedBinding(state.view)?.writer,'助手开关':state.view.enabled,'开播附句':state.view.commentLive,
        '置顶内容':state.view.pins,'名字线索':state.view.aliases,'插话意愿':state.view.talk,
        '回话提供商':state.view.modelProvider,'回话模型':state.view.model,
        '回话路由组':state.view.replyRoutes??'沿用当前回话模型与备用顺序','生图规划路由组':state.view.plannerRoutes,
        'Image View 提供商':state.view.visionProvider,'Image View 模型':state.view.visionModel,'图片生成':state.view.imageGeneration,
        '群模式':state.view.groupModes,'关注主题':state.view.learning?.public_topics,'后续关注秒数':state.view.postBotJudgeSecs},null,2);
      comparison.replaceChildren(title,text);
    }
  }
}

function markDirty(event) {
  if (state.commonRevision === null) {
    state.commonRevision = state.view?.revision ?? null;
    state.commonBinding = sharedBinding(state.view);
  }
  if(event?.target?.id)state.commonTarget=event.target.id;
  state.dirty = true;
  syncSaveConfigEnabled();
}

function hideError(el) {
  if (!el) return;
  el.hidden = true;
  el.textContent = '';
}

function showError(el, message) {
  if (!el) return;
  el.textContent = message;
  el.hidden = false;
}

function errorMessage(error) {
  const profile = botProfileWriteError(error);
  if (profile) return profile;
  const data = error?.body?.data || {};
  const message = error?.body?.message || error?.message || '保存失败，请稍后重试。';
  return data.field ? `${message}（${data.field}）` : message;
}


  const handlers = {
    beginProviderEdit, deleteProvider, cancelProviderEdit, saveProviderEditor, fillProviderPreset,
    restoreProviderModels, addProviderModel, removeProviderModel, toggleProviderEfforts,
    addProviderEffort, removeProviderEffort, changeProviderReasoning, clearProviderKey,
    openModelPicker, closeModelPicker, togglePickerModel, toggleAllPickerModels,
    addPickedModels, deleteMemory, deleteMember, editMemberName, deleteSticker, unmuteGroup, editStickerTags,
    editPersona, editBuiltinPersona, copyBuiltinPersona, restoreBuiltinPersona,
    setDefaultPersona, deletePersona,
    beginSearchProviderEdit, deleteSearchProvider, cancelSearchProviderEdit,
    applySearchProviderEditor, setSearchActive, moveSearchProvider, refreshSearchProviders, deleteKnowledge,
    editMeme, deleteMeme,
    openRoute, editRoute,
    switchChanged: () => { refreshTalkControls(); markDirty(); },
  };
  const screen = bindCards(state, handlers, { before: releaseWriterControls, after: applyWriterControls });
  const knowledgeManager = bindKnowledgeManager({
    doc: document, state, getView: () => state.view,
    render: () => screen.renderKnowledgeInto(document, elements(), state.view, { disabled: state.busy || !state.view?.ready }),
    setBusy, onDirty: markDirty, reload: reloadPanel, notify: showNotification,
    canWrite: () => state.writer.writable, writeHint: () => state.writer.text,
  });
  Object.assign(handlers, knowledgeManager.handlers);
  const stickerManager = bindStickerManager({
    doc: document, state, getView: () => state.view,
    render: () => screen.renderStickersInto(document, elements(), state.view?.stickerItems || [], state.busy || !state.view?.ready, state.view),
    setBusy, reload: reloadPanel, notify: showNotification, onDirty: markDirty,
  });
  Object.assign(handlers, stickerManager.handlers);
  const presetManager = bindPersonaPresets({
    doc: document, state, getView: () => state.view, setBusy, reload: reloadPanel,
    notify: showNotification, openCard: id => editPersona(id),
    canWrite: () => state.writer.writable,
  });

  const providerBrowser = bindProviderBrowser({
    doc: document, getView: () => state.view, getRoles: currentModelRoles,
    canChoose: () => !state.busy && state.view?.ready === true && state.writer.writable && state.editingProvider === null,
    onPreset: presetKey => {
      beginProviderAdd();
      if (presetKey !== 'custom') fillProviderPreset(presetKey);
    },
    onRole: changeModelRole, onRoute: chooseRoute, bindDialog, bindListboxKeyboard,
  });

// ---------- DOM 读取 ----------

function draftProvider(key) {
  return (state.providerDraft || []).find(provider => providerKey(provider) === key) || null;
}

function providerInput(id) {
  return document.getElementById(id);
}

// 把卡片编辑器里当前可见的值收进草稿；折叠的档位表沿用草稿里的旧值。
function collectProviderDom(key) {
  const provider = draftProvider(key);
  if (!provider) return null;
  const name = providerInput(`notify-llm-provider-name-${key}`);
  if (name) provider.name = name.value.trim();
  const keyInput = providerInput(`notify-llm-provider-key-${key}`);
  if (keyInput && keyInput.value.trim()) state.providerKeys.set(key, keyInput.value);
  const url = providerInput(`notify-llm-provider-url-${key}`);
  if (url) provider.base_url = url.value.trim();
  const protocol = providerInput(`notify-llm-provider-protocol-${key}`);
  if (protocol) provider.protocol = protocol.value;
  const auth = providerInput(`notify-llm-provider-auth-${key}`);
  if (auth) provider.auth = auth.value;
  const thinking = providerInput(`notify-llm-provider-thinking-${key}`);
  if (thinking) provider.thinking_format = thinking.value;

  const models = [];
  for (let index = 0; ; index += 1) {
    const idInput = providerInput(`notify-llm-model-id-${key}-${index}`);
    if (!idInput) break;
    const prior = provider.models[index];
    const expanded = state.expandedModels.has(`${key}:${index}`);
    const contextInput = providerInput(`notify-llm-model-ctx-${key}-${index}`)?.value ?? '';
    const maxInput = providerInput(`notify-llm-model-max-${key}-${index}`)?.value ?? '';
    const context = parseModelTokens(contextInput, true);
    const output = parseModelTokens(maxInput);
    const next = normalizeModel({
      id: idInput.value,
      name: providerInput(`notify-llm-model-name-${key}-${index}`)?.value ?? '',
      vision: providerInput(`notify-llm-model-vision-${key}-${index}`)?.checked === true,
      context_window: context.value ?? prior?.context_window ?? 0,
      max_tokens: output.value ?? prior?.max_tokens ?? 128,
      token_input: { context_window: contextInput, max_tokens: maxInput },
      reasoning: providerInput(`notify-llm-model-reasoning-${key}-${index}`)?.value || '',
      efforts: expanded ? readEffortsFromDom(key, index) : (prior?.efforts || []),
    });
    // 后端按档位名查找；失效值按首个档位处理，界面同步回到默认选择。
    if (next.reasoning && !next.efforts.some((item) => item.id === next.reasoning)) next.reasoning = '';
    models.push(next);
  }
  provider.models = models;
  return provider;
}

function readEffortsFromDom(key, modelIndex) {
  const efforts = [];
  for (let index = 0; ; index += 1) {
    const kindInput = providerInput(`notify-llm-effort-kind-${key}-${modelIndex}-${index}`);
    if (!kindInput) break;
    const rawId = providerInput(`notify-llm-effort-id-${key}-${modelIndex}-${index}`)?.value.trim() || '';
    const rawValue = providerInput(`notify-llm-effort-value-${key}-${modelIndex}-${index}`)?.value ?? '';
    const kindValue = kindInput.value;
    if (kindValue === 'off') {
      efforts.push({ id: rawId || 'off', kind: { kind: 'off' } });
    } else if (kindValue === LLM_EFFORT_BUDGET) {
      const budget = Number.parseInt(rawValue, 10);
      efforts.push({ id: rawId || `budget-${index + 1}`, kind: { kind: 'budget', value: Number.isInteger(budget) ? budget : 0 } });
    } else {
      const value = kindValue === LLM_EFFORT_CUSTOM ? String(rawValue) : String(rawValue || kindValue);
      efforts.push({ id: rawId || value, kind: { kind: 'level', value } });
    }
  }
  return efforts;
}

function refreshProviderSection() {
  const els = elements();
  screen.renderProviders(document, els, state.view, { disabled: state.busy, editing: state.editingProvider !== null });
  refreshModelRoles();
  syncSaveConfigEnabled();
  publishProvider();
}

function publishProvider() {
  const dirty = providerEditDirty();
  publishNotifyScope({ id: 'providers', label: '提供商设置', target: IDS.providerList,
    state: state.providerPending ? 'pending' : state.providerSaving ? 'saving' : state.providerConflict ? 'conflict' : dirty ? 'dirty' : 'clean',
    detail: state.providerPending ? '结果未确认，请重新读取提供商核对。' : state.providerConflict ? '目录已变化，保留原卡片草稿与版本；再次保存需要确认。' : '' });
  let recovery=document.getElementById('notify-provider-recovery');
  if(!recovery){
    recovery=document.createElement('div');recovery.id='notify-provider-recovery';recovery.className='notify-llm-actions';
    const read=document.createElement('button');read.type='button';read.className='btn-secondary';read.textContent='重新读取提供商核对';
    read.addEventListener('click',async()=>{if(state.busy)return;const original=state.providerPending;const changed=!sameSharedBinding(original.binding,state.view);if(changed&&!window.confirm('保存节点已变化。读取当前权威目录并核对原操作？草稿保留，不会重新提交。'))return;try{const result=await sharedRead('settings',{},changed?null:original.binding);if(!sameSharedBinding(result,state.view))throw sharedBindingError();update(mergeSharedSettings(state.localSettings,result));original.checked=true;original.checkedBinding=sharedBinding(result);setText(elements().providerResult,'已重新读取当前目录。密钥不回显；请核对当前配置，或采用服务器目录结束本次编辑。');}catch(error){showError(elements().providerError,errorMessage(error));}publishProvider();});
    const discard=document.createElement('button');discard.type='button';discard.className='btn-secondary';discard.textContent='采用服务器目录，结束核对';
    discard.addEventListener('click',()=>{if(state.busy||!state.providerPending?.checked||!sameSharedBinding(state.providerPending.checkedBinding,state.view))return;if(!window.confirm('结束本次提供商核对并采用刚读取的服务器目录？卡片草稿与暂存密钥会清除，不会再次写入。'))return;state.providerPending=false;cancelProviderEdit();setText(elements().providerResult,'已采用当前服务器目录，未重复提交。');});
    recovery.append(read,discard);elements().providerResult?.parentElement?.append(recovery);
  }
  recovery.hidden=!state.providerPending;
  for(const button of recovery.querySelectorAll?.('button') || [])button.disabled=state.busy;
}

function beginProviderEdit(key) {
  if (state.busy || !state.view?.ready || state.editingProvider !== null) return;
  const provider = state.view.providers.find(item => providerKey(item) === key);
  if (!provider) return;
  state.providerDraft = state.view.providers.map(cloneProvider);
  state.providerBaseline = JSON.stringify(providersPayload(state.providerDraft, new Map()));
  state.providerVersions = versionsOf();
  state.providerConflict = false;
  state.editingProvider = key;
  state.providerKeys.clear();
  state.expandedModels.clear();
  state.openProviderModel = provider.models.length ? `${key}:0` : null;
  hideError(elements().providerError);
  setText(elements().providerResult, '');
  refreshProviderSection();
  providerInput(`notify-llm-provider-name-${key}`)?.focus?.();
}

function beginProviderAdd() {
  if (state.busy || !state.view?.ready || state.editingProvider !== null) return;
  state.providerDraft = state.view.providers.map(cloneProvider);
  state.providerDraft.push(normalizeProvider({
    name: '',
    base_url: '',
    protocol: 'chat_completions',
    auth: 'auto',
    thinking_format: 'auto',
    models: [],
  }));
  state.editingProvider = NEW_PROVIDER_ID;
  state.providerBaseline = null;
  state.providerVersions = versionsOf();
  state.providerConflict = false;
  state.providerKeys.clear();
  state.expandedModels.clear();
  state.openProviderModel = null;
  hideError(elements().providerError);
  setText(elements().providerResult, '');
  refreshProviderSection();
  providerInput(`notify-llm-provider-name-${NEW_PROVIDER_ID}`)?.focus?.();
}

function providerEditDirty() {
  if (state.editingProvider === null) return false;
  collectProviderDom(state.editingProvider);
  return state.providerBaseline === null || state.providerKeys.size > 0
    || validateProviders(state.providerDraft || []).length > 0
    || JSON.stringify(providersPayload(state.providerDraft || [], new Map())) !== state.providerBaseline;
}

function cancelProviderEdit() {
  if (state.busy || state.editingProvider === null) return false;
  if (state.providerPending) return false;
  if (providerEditDirty() && typeof window !== 'undefined' && typeof window.confirm === 'function'
    && !window.confirm('放弃这张提供商卡片的未保存修改？角色设置草稿会保留。')) return false;
  state.editingProvider = null;
  state.providerDraft = null;
  state.providerBaseline = null;
  state.providerVersions = null;
  state.providerConflict = false;
  state.providerKeys.clear();
  state.expandedModels.clear();
  state.openProviderModel = null;
  hideError(elements().providerError);
  refreshProviderSection();
  return true;
}

function clearProviderKey(key) {
  if (state.busy || state.editingProvider !== key || !state.writer.writable) return;
  collectProviderDom(key);
  state.providerKeys.set(key, null);
  refreshProviderSection();
}

function fillProviderPreset(presetKey) {
  if (state.busy || state.editingProvider !== NEW_PROVIDER_ID) return;
  const preset = LLM_PRESETS.find(item => item.key === presetKey);
  const provider = collectProviderDom(NEW_PROVIDER_ID);
  if (!preset || !provider) return;
  Object.assign(provider, cloneProvider({ ...preset, id: '', name: preset.label }));
  state.expandedModels.clear();
  state.openProviderModel = provider.models.length ? `${NEW_PROVIDER_ID}:0` : null;
  refreshProviderSection();
  setText(elements().providerResult, '已填入预设草稿。输入密钥并保存这张卡后，才能选择其中的模型。');
}

function deleteProvider(key) {
  if (state.busy || !state.view?.ready || state.editingProvider !== null) return;
  const provider = state.view.providers.find(item => providerKey(item) === key);
  if (!provider || !provider.id) return;
  if (typeof window !== 'undefined' && typeof window.confirm === 'function'
    && !window.confirm(`删除提供商「${providerLabel(provider)}」？已保存的 API 密钥也会一起删除。`)) return;
  const providers = providerTableAfterDelete(state.view.providers, provider.id);
  submitProviderTable(providers, new Map(), '提供商已删除', { validate: false });
}

function restoreProviderModels(key) {
  if (state.busy) return;
  const provider = draftProvider(key);
  const preset = providerPreset(provider);
  if (!provider || !preset) return;
  collectProviderDom(key);
  provider.models = preset.models.map(normalizeModel);
  state.expandedModels.clear();
  state.openProviderModel = provider.models.length ? `${key}:0` : null;
  refreshProviderSection();
}

function addProviderModel(key) {
  if (state.busy) return;
  collectProviderDom(key);
  const provider = draftProvider(key);
  if (!provider || provider.models.length >= LLM_MAX_MODELS) return;
  provider.models.push(normalizeModel({}));
  state.openProviderModel = `${key}:${provider.models.length - 1}`;
  refreshProviderSection();
  providerInput(`notify-llm-model-id-${key}-${provider.models.length - 1}`)?.focus();
}

function removeProviderModel(key, modelIndex) {
  if (state.busy) return;
  collectProviderDom(key);
  const provider = draftProvider(key);
  if (!provider) return;
  provider.models.splice(modelIndex, 1);
  state.expandedModels.clear();
  state.openProviderModel = provider.models.length ? `${key}:${Math.min(modelIndex, provider.models.length - 1)}` : null;
  refreshProviderSection();
}

function toggleProviderEfforts(key, modelIndex) {
  if (state.busy) return;
  collectProviderDom(key);
  const tag = `${key}:${modelIndex}`;
  if (state.expandedModels.has(tag)) state.expandedModels.delete(tag);
  else state.expandedModels.add(tag);
  refreshProviderSection();
}

function addProviderEffort(key, modelIndex) {
  if (state.busy) return;
  collectProviderDom(key);
  const provider = draftProvider(key);
  const model = provider?.models[modelIndex];
  if (!model) return;
  const result = addModelEffort(model);
  if (!result.added) return;
  provider.models[modelIndex] = result.model;
  state.expandedModels.add(`${key}:${modelIndex}`);
  refreshProviderSection();
}

function removeProviderEffort(key, modelIndex, effortIndex) {
  if (state.busy) return;
  collectProviderDom(key);
  const provider = draftProvider(key);
  const model = provider?.models[modelIndex];
  if (!model) return;
  const result = removeModelEffort(model, effortIndex);
  if (!result.removed) return;
  provider.models[modelIndex] = result.model;
  state.expandedModels.add(`${key}:${modelIndex}`);
  refreshProviderSection();
}

// Only declared model capabilities can be selected; additions live in advanced editing.
function changeProviderReasoning(key, modelIndex, reasoning) {
  if (state.busy) return;
  collectProviderDom(key);
  const provider = draftProvider(key);
  const model = provider?.models[modelIndex];
  if (!model) return;
  hideError(elements().providerError);
  const result = ensureReasoningEffort(model, reasoning);
  provider.models[modelIndex] = result.model;
  if (result.rejected) {
    showError(elements().providerError, '该型号没有声明这个思考档，请先在「思考档」中配置。');
  }
  refreshProviderSection();
}

// ---------- 获取可用模型 ----------

function renderPicker() {
  screen.renderModelPicker(document, elements(), state.picker);
}

function openModelPicker(key) {
  if (state.busy || state.editingProvider === null || state.picker.open) return;
  const provider = collectProviderDom(key);
  if (!provider) return;
  const body = providerProbeBody(provider, providerInput(`notify-llm-provider-key-${key}`)?.value.trim() || null);
  if (!localProbeAllows('provider',state.view.providers.find(row=>row.id===provider.id),body.api_key,elements().providerError)) return;
  if (!body.base_url && !body.id) {
    showError(elements().providerError, '先填 API 地址与密钥，再获取可用模型。');
    return;
  }
  const picker = state.picker;
  picker.open = true;
  picker.token += 1;
  picker.providerKey = key;
  picker.providerLabel = providerLabel(provider);
  picker.triggerId = `notify-llm-provider-fetch-models-${key}`;
  picker.loading = true;
  picker.error = '';
  picker.catalog = [];
  picker.query = '';
  picker.selected = new Set();
  picker.existing = new Set(provider.models.map(model => model.id).filter(Boolean));
  hideError(elements().providerError);
  renderPicker();

  const token = picker.token;
  postJson(LLM_PICKER_PATH, body).then(result => {
    if (!picker.open || picker.token !== token) return;
    picker.catalog = parseModelCatalog(result);
    picker.loading = false;
    renderPicker();
  }).catch(error => {
    if (!picker.open || picker.token !== token) return;
    picker.loading = false;
    picker.error = modelCatalogErrorMessage(error);
    renderPicker();
  });
}

function closeModelPicker() {
  const picker = state.picker;
  if (!picker.open) return;
  const triggerId = picker.triggerId;
  picker.open = false;
  picker.token += 1;
  picker.selected = new Set();
  renderPicker();
  document.getElementById(triggerId)?.focus?.();
}

function togglePickerModel(id, checked) {
  if (!state.picker.open) return;
  if (checked) state.picker.selected.add(id);
  else state.picker.selected.delete(id);
}

function toggleAllPickerModels() {
  const picker = state.picker;
  if (!picker.open || picker.loading) return;
  const visible = filterModelCatalog(picker.catalog, picker.query)
    .filter(model => !picker.existing.has(model.id));
  if (!visible.length) return;
  const allSelected = visible.every(model => picker.selected.has(model.id));
  for (const model of visible) {
    if (allSelected) picker.selected.delete(model.id);
    else picker.selected.add(model.id);
  }
  renderPicker();
}

function addPickedModels() {
  const picker = state.picker;
  if (!picker.open || picker.loading || picker.error || !picker.selected.size) return;
  const key = picker.providerKey;
  // closeModelPicker 会清空 selected；勾选项必须在关窗前钉住，否则「添加所选」永远是空的。
  const picked = picker.catalog.filter(model => picker.selected.has(model.id));
  // 先关窗再合并：添加成功与否都要立刻有反应，不然按下去像没生效。
  closeModelPicker();
  const provider = draftProvider(key);
  if (!provider) {
    showNotification('服务商编辑器已收起，请重新点「编辑」再试', 'warning');
    return;
  }
  const result = mergeSelectedModels(provider.models, picked);
  if (!result.added) {
    setText(elements().providerResult, result.skipped
      ? `${result.skipped} 个已在目录里，没有新模型。`
      : '没有可添加的模型。');
    return;
  }
  provider.models = result.models;
  refreshProviderSection();
  const parts = [`已添加 ${result.added} 个模型。`];
  if (result.limited) parts.push(`最多 ${LLM_MAX_MODELS} 个模型，还有 ${result.limited} 个没有添加。`);
  if (result.skipped) parts.push(`${result.skipped} 个已在目录里，已跳过。`);
  parts.push('记得点卡片底部的「保存」才会写进配置。');
  setText(elements().providerResult, parts.join(''));
  showNotification(`已添加 ${result.added} 个模型，记得保存`, result.limited ? 'warning' : 'success');
}

function setBusy(next) {
  releaseWriterControls();
  state.busy = next;
  const els = elements();
  syncSaveConfigEnabled();
  if (els.providerAdd) els.providerAdd.disabled = next || !state.view?.ready || state.editingProvider !== null;
  setPersonaControls(next || !state.view?.ready);
  setStickerControls(next || !state.view?.ready);
  stickerManager.collectionControls(next || !state.view?.ready);
  refreshVisionControls();
  refreshTalkControls();
  applyWriterControls();
  paintLearningSettings();
  screen.publishMemoryScopes(document,state.view);
}

function currentModelRoles() {
  if (state.modelRoleDraft) return state.modelRoleDraft;
  const els = elements();
  const saved = modelRoleValues(state.view);
  return { ...saved, reply: els.model?.value ?? saved.reply, vision: els.visionModel?.value ?? saved.vision };
}

function changeModelRole(role, value) {
  if (state.busy || !state.view?.ready || !state.writer.writable || state.editingProvider !== null) return;
  const rows = rolePickerRows(state.view.providers, currentModelRoles()[role], role === 'vision');
  if (!rows.some(row => row.value === value && !row.stale)) return;
  const select = role === 'vision' ? elements().visionModel : elements().model;
  if (!select) return;
  select.value = value;
  modelRoleChanged({ target: select });
}

function modelRoleChanged(event) {
  const roles = structuredClone(currentModelRoles());
  roles.vision = elements().visionModel?.value ?? roles.vision;
  if (event?.target === elements().model) {
    const pair = modelPair(elements().model.value);
    roles.reply = elements().model.value;
    roles.replyRoutes = pair.providerId && pair.modelId ? [{ provider_id: pair.providerId, model_id: pair.modelId }] : [];
  }
  state.modelRoleDraft = roles;
  clearVisionResult();
  refreshModelRoles();
  markDirty();
}

function routeEditable() {
  return !state.busy && state.view?.ready && state.writer.writable && state.editingProvider === null;
}

function openRoute(role, trigger, replace = null) {
  if (!routeEditable() || !['reply', 'planner'].includes(role)) return;
  const routes = modelGroupRoutes(state.view.providers, currentModelRoles(), role);
  if (!replace && routes.length >= LLM_MAX_MODEL_ROUTES) return;
  providerBrowser.openRoute(role, trigger, replace);
}

function chooseRoute(role, value, intent) {
  if (!routeEditable() || !['reply', 'planner'].includes(role)) return;
  const roles = currentModelRoles();
  const routes = modelGroupRoutes(state.view.providers, roles, role);
  if (JSON.stringify(routes) !== intent?.routes || !sameSharedBinding(intent.binding, sharedBinding(state.view))) return;
  const rows = rolePickerRows(state.view.providers, value);
  if (!rows.some(row => row.value === value && !row.stale)) return;
  const next = editModelRoutes(routes, intent.replace ? 'replace' : 'add', intent.replace || value, value);
  if (next) {
    const index = intent.replace ? routes.findIndex(route => modelPairValue(route.provider_id, route.model_id) === intent.replace) : routes.length;
    applyRouteDraft(role, next);
    document.getElementById(`notify-llm-${role}-route-${index}-choose`)?.focus?.();
  }
}

function editRoute(role, action, value) {
  if (!routeEditable() || !['reply', 'planner'].includes(role)) return;
  const routes = modelGroupRoutes(state.view.providers, currentModelRoles(), role);
  const next = editModelRoutes(routes, action, value);
  if (!next) return;
  const oldIndex = routes.findIndex(route => modelPairValue(route.provider_id, route.model_id) === value);
  applyRouteDraft(role, next);
  const nextIndex = action === 'up' ? oldIndex - 1 : action === 'down' ? oldIndex + 1 : Math.min(oldIndex, next.length - 1);
  const target = nextIndex >= 0 ? document.getElementById(`notify-llm-${role}-route-${nextIndex}-${action === 'remove' ? 'choose' : action}`)
    : role === 'reply' ? elements().modelChoose : elements().plannerChoose;
  if (target?.disabled) document.getElementById(`notify-llm-${role}-route-${nextIndex}-choose`)?.focus?.();
  else target?.focus?.();
}

function applyRouteDraft(role, routes) {
  const roles = structuredClone(currentModelRoles());
  if (roles.replyRoutes === null) roles.replyRoutes = modelGroupRoutes(state.view.providers, roles, 'reply');
  roles[role === 'reply' ? 'replyRoutes' : 'plannerRoutes'] = routes;
  roles.reply = modelPairValue(roles.replyRoutes[0]?.provider_id, roles.replyRoutes[0]?.model_id);
  state.modelRoleDraft = roles;
  clearVisionResult();
  refreshModelRoles();
  markDirty();
}

function imageGenerationChanged() {
  if (state.busy || !state.view?.ready || !state.writer.writable) return;
  const els = elements();
  state.imageGenerationDraft = {
    enabled: els.imageEnabled?.checked === true,
    provider_id: els.imageProvider?.value ?? '',
    model_id: els.imageModel?.value ?? '',
    per_group_hourly: els.imageHourly?.value ?? '',
  };
  setText(els.imageStatus, imageGenerationStatus(state.imageGenerationDraft, state.view.providers,
    modelRouteRows(state.view.providers, currentModelRoles().plannerRoutes).some(row => row.available)));
  markDirty();
}

function openModelEditor({ providerId, modelId, returnTo, role } = {}) {
  if (state.busy || !state.view?.ready) return false;
  activateLlmTab('channels');
  if (role === 'planner' || role === 'image_generation') {
    state.modelReturnTo = returnTo === 'analytics' ? 'analytics' : null;
    setHidden(elements().modelReturn, !state.modelReturnTo);
    revealNotifyTarget(role === 'planner' ? IDS.plannerChoose : IDS.imageModel, { focus: true });
    return true;
  }
  const target = modelEditorTarget(state.view.providers, providerId, modelId);
  if (!target) {
    showError(elements().providerError, '该模型已从提供商目录移除。历史用量仍保留原模型与容量。');
    elements().providerError?.focus?.();
    return false;
  }
  if (state.editingProvider !== null && state.editingProvider !== providerId && !cancelProviderEdit()) return false;
  if (state.editingProvider === null) beginProviderEdit(providerId);
  else collectProviderDom(providerId);
  const draftIndex = draftProvider(providerId)?.models.findIndex(model => model.id === modelId) ?? -1;
  if (draftIndex < 0) {
    showError(elements().providerError, '此模型已在当前草稿中移除；请先保存或取消该草稿。');
    return false;
  }
  state.openProviderModel = `${providerId}:${draftIndex}`;
  state.modelReturnTo = returnTo === 'analytics' ? 'analytics' : null;
  setHidden(elements().modelReturn, !state.modelReturnTo);
  refreshProviderSection();
  const input = providerInput(`notify-llm-model-ctx-${providerId}-${draftIndex}`);
  input?.focus?.();
  input?.scrollIntoView?.({ block: 'center', behavior: 'auto' });
  return true;
}

function refreshModelRoles() {
  const roles = state.modelRoleDraft || currentModelRoles();
  screen.renderModelRoles(document, elements(), state.view, { ...roles, disabled: state.busy });
  refreshVisionControls();
  stickerManager.refreshStatus();
}

function refreshVisionControls() {
  releaseWriterControls();
  const els = elements();
  const roles = currentModelRoles();
  const configured = modelRolePlan(state.view?.providers, roles.reply, roles.vision, roles.replyRoutes).vision;
  const unavailable = state.busy || !state.view?.ready || state.editingProvider !== null;
  for (const key of ['imageEnabled', 'imageProvider', 'imageModel', 'imageHourly']) {
    if (els[key]) els[key].disabled = state.busy || !state.view?.ready;
  }
  for (const select of [els.model, els.visionModel, els.visionChoose]) if (select) select.disabled = unavailable;
  for (const role of ['reply', 'planner']) {
    const routes = modelGroupRoutes(state.view?.providers, roles, role);
    const add = role === 'reply' ? els.modelChoose : els.plannerChoose;
    if (add) add.disabled = unavailable || routes.length >= LLM_MAX_MODEL_ROUTES;
    const list = role === 'reply' ? els.replyRoutes : els.plannerRoutes;
    for (const [index, row] of [...(list?.children || [])].entries()) {
      for (const button of row.querySelectorAll?.('button') || []) {
        button.disabled = unavailable || button.dataset.routeAction === 'up' && index === 0
          || button.dataset.routeAction === 'down' && index === routes.length - 1;
      }
    }
  }
  if (els.visionFile) els.visionFile.disabled = unavailable || state.visionProbe.busy;
  if (els.visionTest) {
    els.visionTest.disabled = unavailable || state.visionProbe.busy || !configured || Boolean(visionFileProblem(els.visionFile?.files?.[0]));
    els.visionTest.textContent = state.visionProbe.busy ? '本机正在看图…' : '本机测试图片 / 动图';
  }
  applyWriterControls();
}

function clearVisionResult() {
  state.visionProbe.token += 1;
  setText(elements().visionResult, '');
  hideError(elements().visionError);
}

async function testVision() {
  if (state.visionProbe.busy || state.busy || !state.view?.ready || state.editingProvider !== null) return;
  const els = elements();
  const file = els.visionFile?.files?.[0];
  const issue = visionFileProblem(file);
  if (issue) { showError(els.visionError, issue); return; }
  const roles = currentModelRoles();
  const pair = modelPair(roles.vision);
  if (!modelRolePlan(state.view.providers, roles.reply, roles.vision, roles.replyRoutes).vision) {
    showError(els.visionError, '请选择已保存且可用的 Image View 模型。');
    return;
  }
  if (!localProbeAllows('provider',state.view.providers.find(provider=>provider.id===pair.providerId),false,els.visionError)) return;
  clearVisionResult();
  const token = state.visionProbe.token;
  state.visionProbe.busy = true;
  refreshVisionControls();
  setText(els.visionResult, '正在读取测试图片…');
  const current = () => token === state.visionProbe.token
    && currentModelRoles().vision === roles.vision && elements().visionFile?.files?.[0] === file;
  try {
    const bytes = new Uint8Array(await file.arrayBuffer());
    if (bytes.length !== file.size) throw new Error('invalid image bytes');
    let binary = '';
    for (let offset = 0; offset < bytes.length; offset += 0x8000) {
      binary += String.fromCharCode(...bytes.subarray(offset, offset + 0x8000));
    }
    if (!current()) return;
    setText(els.visionResult, 'Image View 正在看图…');
    const response = await postJson(LLM_VISION_TEST_PATH, {
      provider_id: pair.providerId, model_id: pair.modelId, image_base64: btoa(binary),
    });
    if (!current()) return;
    const result = response?.data;
    if (!result || !String(result.description || '').trim()) throw new Error('missing image description');
    setText(els.visionResult, `${result.description}（${Number.isFinite(result.elapsed_ms) ? result.elapsed_ms : 0} ms）`);
  } catch (error) {
    if (current()) {
      setText(els.visionResult, '');
      showError(els.visionError, visionErrorMessage(error));
    }
  } finally {
    state.visionProbe.busy = false;
    refreshVisionControls();
  }
}

// Preserve only this form's controls across a revision refresh. Independent
// provider/search/persona forms retain their own draft lifecycles.
function controlDraft(ids) {
  return ids.flatMap(id => {
    const el = document.getElementById(id);
    return el ? [{ id, value: el.value, checked: el.checked }] : [];
  });
}

function restoreControlDraft(draft) {
  for (const item of draft) {
    const el = document.getElementById(item.id);
    if (el) { el.value = item.value; el.checked = item.checked; }
  }
}

function commonDraft() {
  if (!state.dirty || !state.view?.ready) return null;
  return {
    controls: controlDraft([
      ...['enabled', 'commentLive', 'commentGrace', 'pins', 'aliases', 'talkRange', 'talkValue', 'postBotSeconds',
        'replyLimitEnabled', 'replyLimit', 'wakeName', 'wakeTopic', 'wakeChance', 'wakeKeywords',
        'memoryRoomLines', 'memoryRoomChars', 'memoryIdleSecs', 'memoryShortTurns', 'memoryShortChars',
        'memoryImportance', 'memoryFreshHalfDays', 'memoryEpisodesPerGroup', 'memoryEpisodesTotal',
        'kbSearchEnabled', 'memeGlossaryEnabled', 'memeLookupEnabled'].map(key => IDS[key]),
      ...LLM_SWITCHES.map(item => `notify-llm-switch-${item.key}`),
      ...['topics', 'search', 'batches', 'models', 'searches'].map(key => `notify-llm-learning-${key}`),
    ]),
    groupModes: { ...groupModes }, revision: state.commonRevision ?? state.view.revision,
    binding: state.commonBinding ?? sharedBinding(state.view),
    roles: state.modelRoleDraft ? structuredClone(state.modelRoleDraft) : null,
    imageGeneration: state.imageGenerationDraft ? structuredClone(state.imageGenerationDraft) : null,
    collection: state.stickersUI?.collectionDraft ? { ...state.stickersUI.collectionDraft } : null,
    sources: state.knowledgeSourceDraft ? structuredClone(state.knowledgeSourceDraft) : null,
  };
}

function restoreCommonDraft(draft) {
  if (!draft) return;
  restoreControlDraft(draft.controls);
  groupModes = draft.groupModes;
  state.modelRoleDraft = draft.roles ? structuredClone(draft.roles) : null;
  state.imageGenerationDraft = draft.imageGeneration ? structuredClone(draft.imageGeneration) : null;
  if(state.stickersUI)state.stickersUI.collectionDraft=draft.collection;
  state.knowledgeSourceDraft=draft.sources;
  state.commonRevision = draft.revision;
  state.commonBinding = draft.binding;
  state.commonConflict = state.view.revision !== draft.revision || !sameSharedBinding(state.view, draft.binding);
  state.dirty = true;
  paintLearningSettings();
  refreshTalkControls();
  screen.updatePinsCount(elements());
  screen.updateAliasesCount(elements());
}

function acceptIndependentRevision(before, saved, binding) {
  if (state.dirty && sameSharedBinding(state.commonBinding, binding) && state.commonRevision === before && Number.isSafeInteger(saved)) state.commonRevision = saved;
}

function advanceOtherVersions(before, after, except) {
  if (!sameSharedBinding(before, after)) return;
  for (const name of ['provider', 'search', 'decide']) {
    if (name === except) continue;
    const versions=state[`${name}Versions`];
    if (!versions || !sameSharedBinding(versions, before)) continue;
    if (versions.revision === before.revision && Number.isSafeInteger(after.revision)) versions.revision=after.revision;
    if (versions.secretRevision === before.secretRevision && Number.isSafeInteger(after.secretRevision)) versions.secretRevision=after.secretRevision;
  }
}

function independentDrafts() {
  if (!state.view?.ready) return {};
  const search=readSearchForm();
  const decide=readDecideForm();
  return {
    search: searchDirty(state.view.search,search) || state.searchPending ? {form:search,versions:state.searchVersions || versionsOf(),editing:state.editingSearchProvider} : null,
    decide: decideDirty(state.view.decide,decide,state.decideKeyTouched) || state.decidePending ? {controls:controlDraft(['decideEnabled','decideStyle','decideEndpoint','decideModel','decideThreshold','decidePerHour','decideHourlyEnabled','decideKey'].map(key=>IDS[key])),versions:state.decideVersions || versionsOf(),keyTouched:state.decideKeyTouched,thresholdTouched:state.decideThresholdTouched} : null,
  };
}

function restoreIndependentDrafts(held) {
  const els=elements();
  if(held.search){
    const {form,versions,editing}=held.search;
    state.searchVersions=versions;state.searchConflict=versions.revision!==state.view.revision||versions.secretRevision!==state.view.secretRevision||!sameSharedBinding(versions,state.view);
    state.searchProviderDraft=form.providers;state.searchProviderKeys=form.keys;state.editingSearchProvider=editing;state._searchActiveId=form.activeId;
    if(els.searchEnabled)els.searchEnabled.checked=form.enabled;
    if(els.searchMode)els.searchMode.value=form.mode;
    if(els.searchUses)els.searchUses.value=form.maxUses;
    refreshSearchProviders();
  }
  if(held.decide){
    const {versions}=held.decide;state.decideVersions=versions;
    state.decideConflict=versions.revision!==state.view.revision||versions.secretRevision!==state.view.secretRevision||!sameSharedBinding(versions,state.view);
    restoreControlDraft(held.decide.controls);state.decideKeyTouched=held.decide.keyTouched;state.decideThresholdTouched=held.decide.thresholdTouched;
    refreshDecideDirty();
  }
}

function revealIssue(issue, errorElement = elements().configError) {
  showError(errorElement, issue.message);
  const id = llmIssueTarget(issue.field);
  if (!id) return;
  const control = document.getElementById(id);
  control?.setAttribute('aria-invalid', 'true');
  if (errorElement?.id) control?.setAttribute('aria-describedby', errorElement.id);
  if (!revealNotifyTarget(id, { focus: true })) control?.focus?.();
}

function readTalkForm() {
  const value = elements().talkValue?.value;
  return value === undefined ? normalizeTalk(state.view?.talk) : value.trim() === '' ? NaN : Number(value);
}

function refreshTalkControls() {
  const els = elements();
  screen.renderTalkControls(els, {
    auto: document.getElementById('notify-llm-switch-auto')?.checked ?? state.view?.switches?.auto === true,
    judge: els.decideEnabled?.checked ?? state.view?.decide?.enabled === true,
    disabled: state.busy || !state.view?.ready,
  });
}

// ---------- 什么时候能插话 ----------

// 元素不在（老测试的假 DOM）时留 undefined，交给 wakePatch 回落到已保存值。
function readWakeForm() {
  const els = elements();
  const form = {};
  if (els.wakeName) form.name = els.wakeName.checked === true;
  if (els.wakeTopic) form.topic = els.wakeTopic.checked === true;
  if (els.wakeChance) form.permille = els.wakeChance.checked ? Math.max(1, state.view?.wake?.permille || 0) : 0;
  if (els.wakeKeywords) form.keywords = parseWakeKeywords(els.wakeKeywords.value);
  return form;
}

// ---------- 联网搜索（多源） ----------

function ensureSearchDraft() {
  if (!state.searchProviderDraft) {
    state.searchProviderDraft = normalizeSearch(state.view?.search).providers.map(cloneSearchProvider);
  }
  return state.searchProviderDraft;
}

function currentSearchActiveId() {
  const saved = normalizeSearch(state.view?.search);
  if (state._searchActiveId) return state._searchActiveId;
  return saved.active_id;
}

function readSearchForm() {
  const els = elements();
  const providers = state.searchProviderDraft
    ? state.searchProviderDraft.map(cloneSearchProvider)
    : normalizeSearch(state.view?.search).providers.map(cloneSearchProvider);
  return {
    enabled: els.searchEnabled?.checked === true,
    mode: els.searchMode?.value ?? state.view?.search?.mode,
    maxUses: els.searchUses?.value ?? '',
    activeId: currentSearchActiveId(),
    providers,
    keys: state.searchProviderKeys,
  };
}

function refreshSearchProviders() {
  const els = elements();
  screen.renderSearchProviders(document, els, state.view, {
    disabled: state.searchBusy || !state.view?.ready,
    editing: state.editingSearchProvider !== null,
    activeId: currentSearchActiveId(),
  });
  screen.renderSearchControls(els, state.view, { busy: state.searchBusy });
  refreshSearchDirty();
  syncSaveConfigEnabled();
}

function refreshSearchDirty() {
  const els = elements();
  const form = readSearchForm();
  screen.renderSearchControls(els, state.view, { busy: state.searchBusy });
  const dirty=searchDirty(state.view?.search, form);
  if(dirty&&!state.searchVersions&&state.view)state.searchVersions=versionsOf();
  screen.renderSearchDirty(els, dirty);
  publishNotifyScope({id:'search',label:'搜索设置',target:IDS.searchEnabled,state:state.searchConflict?'conflict':dirty?'dirty':'clean',detail:state.searchConflict?'保留原草稿版本，保存前需核对服务器更改。':''});
}

function beginSearchProviderAdd() {
  if (state.searchBusy || !state.view?.ready || state.editingSearchProvider !== null) return;
  const draft = ensureSearchDraft();
  if (draft.length >= LLM_MAX_SEARCH_PROVIDERS) {
    showError(elements().searchError, `最多 ${LLM_MAX_SEARCH_PROVIDERS} 个搜索源。`);
    return;
  }
  const next = normalizeSearchProvider({
    id: '',
    name: 'Bing',
    kind: 'bing',
    base_url: '',
    enabled: true,
    key_set: false,
  });
  draft.push(next);
  state.editingSearchProvider = NEW_SEARCH_PROVIDER_ID;
  hideError(elements().searchError);
  refreshSearchProviders();
}

function beginSearchProviderEdit(key) {
  if (state.searchBusy || !state.view?.ready || state.editingSearchProvider !== null) return;
  ensureSearchDraft();
  state.editingSearchProvider = key;
  hideError(elements().searchError);
  refreshSearchProviders();
}

function cancelSearchProviderEdit() {
  if (state.editingSearchProvider === NEW_SEARCH_PROVIDER_ID) {
    state.searchProviderDraft = (state.searchProviderDraft || []).filter(p => searchProviderKey(p) !== NEW_SEARCH_PROVIDER_ID);
  } else {
    // 恢复到服务器快照，丢掉未应用的草稿编辑。
    state.searchProviderDraft = normalizeSearch(state.view?.search).providers.map(cloneSearchProvider);
    state.searchProviderKeys = new Map();
  }
  state.editingSearchProvider = null;
  refreshSearchProviders();
}

function collectSearchProviderDom(key) {
  const draft = ensureSearchDraft();
  const provider = draft.find(item => searchProviderKey(item) === key);
  if (!provider) return null;
  const name = document.getElementById(`notify-llm-search-provider-name-${key}`);
  if (name) provider.name = name.value.trim();
  const kind = document.getElementById(`notify-llm-search-provider-kind-${key}`);
  if (kind) provider.kind = kind.value;
  const enabled = document.getElementById(`notify-llm-search-provider-enabled-${key}`);
  if (enabled) provider.enabled = enabled.checked === true;
  const url = document.getElementById(`notify-llm-search-provider-url-${key}`);
  if (url) provider.base_url = url.value.trim();
  const keyInput = document.getElementById(`notify-llm-search-provider-key-${key}`);
  if (keyInput && keyInput.value.trim()) state.searchProviderKeys.set(key, keyInput.value);
  return provider;
}

function applySearchProviderEditor(key) {
  const provider = collectSearchProviderDom(key);
  if (!provider) return;
  if (!provider.name.trim()) provider.name = LLM_SEARCH_KIND_LABELS[provider.kind] || provider.kind;
  state.editingSearchProvider = null;
  refreshSearchProviders();
}

function deleteSearchProvider(key) {
  if (state.searchBusy || state.editingSearchProvider !== null) return;
  const draft = ensureSearchDraft();
  const provider = draft.find(item => searchProviderKey(item) === key);
  if (!provider) return;
  // Mirror LLM 中转 deleteProvider: confirm before dropping a row (and its saved Key on save).
  if (typeof window !== 'undefined' && typeof window.confirm === 'function'
    && !window.confirm(`删除搜索源「${searchProviderLabel(provider)}」？保存后已存密钥也会一起删。`)) return;
  state.searchProviderDraft = draft.filter(item => searchProviderKey(item) !== key);
  state.searchProviderKeys.delete(key);
  if (state._searchActiveId === key) state._searchActiveId = state.searchProviderDraft[0] ? searchProviderKey(state.searchProviderDraft[0]) : '';
  refreshSearchProviders();
}

function setSearchActive(key) {
  state._searchActiveId = key;
  refreshSearchProviders();
}

function moveSearchProvider(key, delta) {
  if (state.searchBusy || !state.view?.ready || state.editingSearchProvider !== null) return;
  const draft = ensureSearchDraft();
  const next = moveSearchProviderInList(draft, key, delta);
  if (!next) return;
  state.searchProviderDraft = next;
  hideError(elements().searchError);
  refreshSearchProviders();
}

async function testSearch() {
  const els = elements();
  if (state.searchBusy || !state.view?.ready || state.editingSearchProvider !== null) return;
  hideError(els.searchError);
  setHidden(els.searchTestResult, true);
  state.searchBusy = true;
  screen.renderSearchControls(els, state.view, { busy: true });
  const form = readSearchForm();
  const active = form.providers.find(p => searchProviderKey(p) === form.activeId) || form.providers[0];
  if (!localProbeAllows('search',active,active&&state.searchProviderKeys.get(searchProviderKey(active)),els.searchError)) {
    state.searchBusy=false;screen.renderSearchControls(els,state.view,{busy:false});return;
  }
  try {
    const body = {};
    if (active) {
      if (active.id) body.id = active.id;
      body.kind = active.kind;
      if (active.base_url) body.base_url = active.base_url;
      const staged = state.searchProviderKeys.get(searchProviderKey(active));
      if (typeof staged === 'string' && staged.trim()) body.api_key = staged.trim();
    }
    const result = await postJsonApi(LLM_SEARCH_TEST_PATH, body);
    const data = result?.data || {};
    const titles = Array.isArray(data.titles) ? data.titles.filter(Boolean) : [];
    const label = data.backend || data.provider_id || active?.kind || 'search';
    const head = `单源测试：让 ${label} 查「${data.query || ''}」：`;
    const line = data.hits
      ? `${head}${data.hits} 条${titles.length ? `，第一条「${titles[0]}」` : ''}（${data.elapsed_ms ?? 0}ms）`
      : `${head}0 条。后端通了，但这次没结果。`;
    setText(els.searchTestResult, line);
    setHidden(els.searchTestResult, false);
  } catch (error) {
    const message = searchErrorMessage(error);
    setText(els.searchTestResult, message);
    setHidden(els.searchTestResult, false);
    setText(els.searchError, message);
    setHidden(els.searchError, false);
  } finally {
    state.searchBusy = false;
    screen.renderSearchControls(elements(), state.view, { busy: false });
  }
}

async function saveSearch() {
  if (state.searchBusy || !state.view?.ready || state.editingSearchProvider !== null) return;
  if (state.searchPending) return;
  if (!writerAllows(elements().searchError)) return;
  if(state.searchConflict){
    if(!window.confirm('搜索设置已有更新，确认保留当前草稿并按已读取的新版本保存？'))return;
    state.searchVersions=versionsOf();state.searchConflict=false;
  }
  const els = elements();
  hideError(els.searchError);
  state.searchBusy = true;
  screen.renderSearchControls(els, state.view, { busy: true });
  const form = readSearchForm();
  const versions=state.searchVersions || state.view;
  publishNotifyScope({id:'search',label:'搜索设置',target:IDS.searchEnabled,state:'saving'});
  try {
    // 新行 id 为空，让服务端发号；searchProviderKey('') === NEW_SEARCH_PROVIDER_ID，与 keys Map 对齐。
    const providers = form.providers.map(provider => {
      const next = cloneSearchProvider(provider);
      if (!next.id || next.id === NEW_SEARCH_PROVIDER_ID) next.id = '';
      return next;
    });
    const payload = { ...form, providers, activeId: form.activeId === NEW_SEARCH_PROVIDER_ID ? '' : form.activeId };
    const saved = searchFromResponse(await writeShared('search', searchPatch({...state.view,...versions}, payload), sharedBinding(versions)));
    if (!saved?.search) throw new Error('保存结果未返回搜索设置，请重新读取核对。');
    if (saved?.search) {
      acceptIndependentRevision(versions.revision, saved.revision, sharedBinding(versions));
      advanceOtherVersions(versions,saved,'search');
      state.view = {
        ...state.view,
        search: saved.search,
        revision: saved.revision ?? state.view.revision,
        secretRevision: saved.secretRevision ?? state.view.secretRevision,
      };
    }
    state.searchProviderDraft = null;
    state.searchProviderKeys = new Map();
    state.editingSearchProvider = null;
    state._searchActiveId = null;
    state.searchVersions=null;state.searchConflict=false;
    state.searchBusy = false;
    const next = elements();
    screen.renderSearchInto(document, next, state.view, { busy: false, dirty: false });
    refreshSearchDirty();
    setText(next.searchResult, '已保存');
    showNotification('搜索设置已保存', 'success');
  } catch (error) {
    if (sharedOutcomeUnknown(error)) state.searchPending = { binding: sharedBinding(versions), checked: false };
    if (!state.searchPending && isConflict(error)) {
      state.searchConflict=true;
      await reloadPanel();
      // Reload advances revisions; keep the user's search draft for an explicit retry.
      state.searchProviderDraft = form.providers;
      state.searchProviderKeys = form.keys;
      state._searchActiveId = form.activeId;
      const next = elements();
      if (next.searchEnabled) next.searchEnabled.checked = form.enabled;
      if (next.searchMode) next.searchMode.value = form.mode;
      if (next.searchUses) next.searchUses.value = form.maxUses;
    }
    state.searchBusy = false;
    const next = elements();
    refreshSearchProviders();
    showError(next.searchError, state.searchPending ? '搜索设置操作结果待核对，请重新读取；不会重复提交。' : searchErrorMessage(error));
    refreshIndependentRecovery();
  }
}

// ---------- 知识库 ----------

function readKnowledgeScope() {
  const els = elements();
  const all = els.knowledgeScopeAll?.checked !== false && els.knowledgeScopeGroups?.checked !== true;
  if (all) return 'all';
  const ids = [];
  if (typeof document !== 'undefined' && typeof document.querySelectorAll === 'function') {
    for (const input of document.querySelectorAll('.notify-llm-knowledge-scope-id')) {
      if (input.checked) ids.push(input.value);
    }
  }
  return knowledgeScopeQuery(false, ids);
}

async function uploadKnowledge() {
  if (state.busy || !state.view?.ready) return;
  if (state.contentPending) return;
  if (!writerAllows(elements().knowledgeOperationError)) return;
  if (state.knowledgePublicationPending) return;
  const els = elements();
  hideError(els.knowledgeError);
  const file = els.knowledgeFile?.files?.[0] || null;
  const reject = knowledgeClientReject(file);
  if (reject) {
    showError(els.knowledgeError, reject);
    return;
  }
  const title = String(els.knowledgeTitle?.value ?? '').trim();
  const scope = readKnowledgeScope();
  let binding = state.knowledgeUploadBinding ?? sharedBinding(state.view);
  let text = '';
  let sent = false;
  state.busy = true;
  setBusy(true);
  try {
    text = await file.text();
    const bytes = new Uint8Array(await file.arrayBuffer());
    binding = knowledgeManager.prepareNewCreation({ id:'',title,filename:file.name,kind:'document',body:text.trim(),scope,binding });
    if (!binding) { setBusy(false); return; }
    let binary = '';
    for (let offset = 0; offset < bytes.length; offset += 0x8000) binary += String.fromCharCode(...bytes.subarray(offset, offset + 0x8000));
    sent = true;
    const result = await writeShared('knowledge_upload', { query: { filename: file.name, title, scope }, base64: btoa(binary) }, binding);
    const doc = normalizeKnowledgeDoc(result?.data?.doc);
    if (!doc.id) throw new Error('服务器没有返回文档信息。');
    state.view = {
      ...state.view,
      knowledge: [doc, ...(state.view.knowledge || []).filter(item => item.id !== doc.id)],
    };
    if (els.knowledgeTitle) els.knowledgeTitle.value = '';
    if (els.knowledgeFile) els.knowledgeFile.value = '';
    state.knowledgeUploadBinding = null;
    setText(els.knowledgeResult, '已上传');
    showNotification('知识库文档已上传', 'success');
    setBusy(false);
    screen.renderKnowledgeInto(document, elements(), state.view, { disabled: false });
  } catch (error) {
    setBusy(false);
    if (sent && sharedOutcomeUnknown(error)) {
      const draft = { id: '', title, filename: file.name, kind: 'document', body: text.trim(), scope, revision: 0, baseline: null, binding };
      knowledgeManager.holdPublication(error, draft);
    }
    showError(els.knowledgeError, knowledgeErrorMessage(error));
  }
}

async function deleteKnowledge(id, label) {
  if (state.busy || !state.view?.ready) return;
  if (state.contentPending) return;
  if (!writerAllows(elements().knowledgeOperationError)) return;
  if (state.knowledgePublicationPending) return;
  const els = elements();
  hideError(els.knowledgeError);
  if (typeof window !== 'undefined' && typeof window.confirm === 'function') {
    if (!window.confirm(`${LLM_KNOWLEDGE_DELETE_CONFIRM}
删除「${label || id}」？`)) return;
  }
  state.busy = true;
  setBusy(true);
  const binding = sharedBinding(state.view);
  try {
    await writeShared('knowledge_delete', { id }, binding);
    state.view = {
      ...state.view,
      knowledge: (state.view.knowledge || []).filter(item => item.id !== id),
    };
    showNotification('知识库文档已删除', 'success');
    setBusy(false);
    screen.renderKnowledgeInto(document, elements(), state.view, { disabled: false });
  } catch (error) {
    setBusy(false);
    holdContent(error,binding,els.knowledgeOperationError);
    showError(els.knowledgeError, knowledgeErrorMessage(error));
  }
}

// ---------- 梗词表 ----------

function readMemeScope() {
  const els = elements();
  const all = els.memeScopeAll?.checked !== false && els.memeScopeGroups?.checked !== true;
  if (all) return 'all';
  const ids = [];
  if (typeof document !== 'undefined' && typeof document.querySelectorAll === 'function') {
    for (const input of document.querySelectorAll('.notify-llm-meme-scope-id')) {
      if (input.checked) ids.push(input.value);
    }
  }
  return knowledgeScopeQuery(false, ids);
}

function clearMemeEditor() {
  state.memeBinding = null;
  const els = elements();
  if (els.memeEditId) els.memeEditId.value = '';
  if (els.memeTerm) els.memeTerm.value = '';
  if (els.memeMeaning) els.memeMeaning.value = '';
  if (els.memeHowToReply) els.memeHowToReply.value = '';
  if (els.memeEnabled) els.memeEnabled.checked = true;
  if (els.memeScopeAll) els.memeScopeAll.checked = true;
  if (els.memeScopeGroups) els.memeScopeGroups.checked = false;
  setText(els.memeResult, '');
  hideError(els.memeError);
}

function refreshMemes(extra = {}) {
  screen.renderMemesInto(document, elements(), state.view, {
    disabled: state.busy || !state.view?.ready,
    ...extra,
  });
}

function editMeme(entry) {
  if (state.busy || !state.view?.ready || !entry) return;
  const els = elements();
  hideError(els.memeError);
  const meme = normalizeMeme(entry);
  state.memeBinding = sharedBinding(state.view);
  if (els.memeEditId) els.memeEditId.value = meme.id;
  if (els.memeTerm) els.memeTerm.value = meme.term;
  if (els.memeMeaning) els.memeMeaning.value = meme.meaning;
  if (els.memeHowToReply) els.memeHowToReply.value = meme.how_to_reply;
  if (els.memeEnabled) els.memeEnabled.checked = meme.enabled !== false;
  const all = meme.scope?.all_assistant_groups !== false && !(meme.scope?.local_ids || []).length;
  if (els.memeScopeAll) els.memeScopeAll.checked = all;
  if (els.memeScopeGroups) els.memeScopeGroups.checked = !all;
  setText(els.memeResult, '');
  refreshMemes({
    editingId: meme.id,
    scopeIds: all ? [] : (meme.scope?.local_ids || []),
  });
}

function cancelMemeEdit() {
  clearMemeEditor();
  refreshMemes({ editingId: '' });
}

async function saveMeme() {
  if (state.busy || !state.view?.ready) return;
  if (state.contentPending) return;
  if (!writerAllows(elements().memeError)) return;
  const els = elements();
  hideError(els.memeError);
  const form = {
    term: els.memeTerm?.value,
    meaning: els.memeMeaning?.value,
    how_to_reply: els.memeHowToReply?.value,
    scope: readMemeScope(),
    enabled: els.memeEnabled?.checked !== false,
  };
  const reject = memeClientReject(form);
  if (reject) {
    showError(els.memeError, reject);
    return;
  }
  const body = memeSaveBody(form);
  const editId = String(els.memeEditId?.value ?? '').trim();
  const binding = state.memeBinding ?? sharedBinding(state.view);
  state.busy = true;
  setBusy(true);
  try {
    const result = editId
      ? await writeShared('meme_save', { id: editId, body }, binding)
      : await writeShared('meme_create', body, binding);
    const meme = normalizeMeme(result?.data?.meme ?? result?.meme);
    if (!meme.id) throw new Error('服务器没有返回梗词信息。');
    const prev = Array.isArray(state.view.memes) ? state.view.memes : [];
    let next;
    if (editId) {
      next = prev.some(item => item.id === meme.id)
        ? prev.map(item => (item.id === meme.id ? meme : item))
        : [meme, ...prev];
    } else {
      next = [meme, ...prev.filter(item => item.id !== meme.id)];
    }
    state.view = { ...state.view, memes: next };
    clearMemeEditor();
    setText(els.memeResult, editId ? '已保存' : '已添加');
    showNotification(editId ? '梗词已更新' : '梗词已添加', 'success');
    setBusy(false);
    refreshMemes({ editingId: '' });
  } catch (error) {
    setBusy(false);
    holdContent(error,binding,els.memeError);
    showError(els.memeError, memeErrorMessage(error));
  }
}

async function importMemeBulk() {
  if (state.busy || !state.view?.ready) return;
  if (state.contentPending) return;
  if (!writerAllows(elements().memeBulkError)) return;
  const els = elements();
  hideError(els.memeBulkError);
  const body = memeBulkBody({ text: els.memeBulkText?.value, scope: readMemeScope() });
  const reject = memeBulkProblem(body);
  if (reject) { showError(els.memeBulkError, reject); return; }
  const binding = state.memeBulkBinding ?? sharedBinding(state.view);
  setBusy(true);
  refreshMemes();
  try {
    const result = await writeShared('meme_bulk', body, binding);
    const report = result?.data ?? result;
    setBusy(false);
    refreshMemes();
    await reloadPanel();
    setText(els.memeBulkResult, memeBulkResultText(report));
    if (!report?.errors?.length && els.memeBulkText) els.memeBulkText.value = '';
    state.memeBulkBinding = null;
  } catch (error) {
    setBusy(false);
    refreshMemes();
    holdContent(error,binding,els.memeBulkError);
    showError(els.memeBulkError, memeErrorMessage(error));
  }
}

async function deleteMeme(id, label) {
  if (state.busy || !state.view?.ready) return;
  if (state.contentPending) return;
  if (!writerAllows(elements().memeError)) return;
  const els = elements();
  hideError(els.memeError);
  if (typeof window !== 'undefined' && typeof window.confirm === 'function') {
    if (!window.confirm(`${LLM_MEME_DELETE_CONFIRM}
删除「${label || id}」？`)) return;
  }
  state.busy = true;
  setBusy(true);
  const binding = sharedBinding(state.view);
  try {
    await writeShared('meme_delete', { id }, binding);
    state.view = {
      ...state.view,
      memes: (state.view.memes || []).filter(item => item.id !== id),
    };
    if (String(els.memeEditId?.value ?? '') === String(id)) clearMemeEditor();
    showNotification('梗词已删除', 'success');
    setBusy(false);
    refreshMemes({ editingId: String(els.memeEditId?.value ?? '') });
  } catch (error) {
    setBusy(false);
    holdContent(error,binding,els.memeError);
    showError(els.memeError, memeErrorMessage(error));
  }
}

function readPacksScope() {
  const els = elements();
  const all = els.packsScopeAll?.checked !== false && els.packsScopeGroups?.checked !== true;
  if (all) return 'all';
  const ids = [];
  if (typeof document !== 'undefined' && typeof document.querySelectorAll === 'function') {
    for (const input of document.querySelectorAll('.notify-llm-packs-scope-id')) {
      if (input.checked) ids.push(input.value);
    }
  }
  return knowledgeScopeQuery(false, ids);
}

function selectedPackPaths() {
  const byPack = new Map();
  if (typeof document === 'undefined' || typeof document.querySelectorAll !== 'function') return byPack;
  for (const input of document.querySelectorAll('.notify-llm-pack-file-input:checked')) {
    const packId = String(input.dataset.packId || '').trim();
    const path = String(input.value || '').trim();
    if (!packId || !path) continue;
    if (!byPack.has(packId)) byPack.set(packId, []);
    byPack.get(packId).push(path);
  }
  return byPack;
}

/** Collect「接话优选」ids; preserve prior config order, append newly checked in DOM order. */
function readKnowledgePreferPacks() {
  const previous = normalizeKnowledgePreferPacks(state.view?.knowledgePreferPacks);
  if (typeof document === 'undefined' || typeof document.querySelectorAll !== 'function') {
    return previous;
  }
  const checked = [];
  const appendOrder = [];
  for (const input of document.querySelectorAll('.notify-llm-pack-prefer-input')) {
    const id = String(input.dataset.packId || input.value || '').trim();
    if (!id) continue;
    appendOrder.push(id);
    if (input.checked) checked.push(id);
  }
  // No prefer inputs yet (empty packs / first paint) → keep stored list.
  if (!appendOrder.length) return previous;
  return mergeKnowledgePreferOrder(previous, checked, appendOrder);
}

/** Collect「开播附句优选」ids; independent of 接话优选 (never write both from one control). */
function readCaptionPreferPacks() {
  const previous = normalizeCaptionPreferPacks(state.view?.captionPreferPacks);
  if (typeof document === 'undefined' || typeof document.querySelectorAll !== 'function') {
    return previous;
  }
  const checked = [];
  const appendOrder = [];
  for (const input of document.querySelectorAll('.notify-llm-pack-caption-prefer-input')) {
    const id = String(input.dataset.packId || input.value || '').trim();
    if (!id) continue;
    appendOrder.push(id);
    if (input.checked) checked.push(id);
  }
  if (!appendOrder.length) return previous;
  return mergeCaptionPreferOrder(previous, checked, appendOrder);
}

/** Collect doc-row「接话优选」ids → knowledge_prefer_docs only (never packs / caption docs). */
function readKnowledgePreferDocs() {
  const previous = normalizeKnowledgePreferDocs(state.view?.knowledgePreferDocs);
  if (typeof document === 'undefined' || typeof document.querySelectorAll !== 'function') {
    return previous;
  }
  const checked = [];
  const appendOrder = [];
  for (const input of document.querySelectorAll('.notify-llm-doc-prefer-input')) {
    const id = String(input.dataset.docId || input.value || '').trim();
    if (!id) continue;
    appendOrder.push(id);
    if (input.checked) checked.push(id);
  }
  // No prefer inputs yet (empty docs / first paint) → keep stored list (omit-preserves).
  if (!appendOrder.length) return previous;
  return mergeKnowledgePreferDocsOrder(previous, checked, appendOrder);
}

/** Collect doc-row「开播附句优选」ids → caption_prefer_docs only. */
function readCaptionPreferDocs() {
  const previous = normalizeCaptionPreferDocs(state.view?.captionPreferDocs);
  if (typeof document === 'undefined' || typeof document.querySelectorAll !== 'function') {
    return previous;
  }
  const checked = [];
  const appendOrder = [];
  for (const input of document.querySelectorAll('.notify-llm-doc-caption-prefer-input')) {
    const id = String(input.dataset.docId || input.value || '').trim();
    if (!id) continue;
    appendOrder.push(id);
    if (input.checked) checked.push(id);
  }
  if (!appendOrder.length) return previous;
  return mergeCaptionPreferDocsOrder(previous, checked, appendOrder);
}

async function importPacks() {
  if (state.busy || !state.view?.ready) return;
  if (state.contentPending) return;
  if (!writerAllows(elements().knowledgeOperationError)) return;
  const els = elements();
  hideError(els.packsError);
  setText(els.packsResult, '');
  const selected = selectedPackPaths();
  if (!selected.size) {
    showError(els.packsError, '先勾选要导入的文件。');
    return;
  }
  const scope = readPacksScope();
  const binding = state.packBinding ?? sharedBinding(state.view);
  state.busy = true;
  setBusy(true);
  const summaries = [];
  let anyImported = false;
  try {
    for (const [packId, paths] of selected) {
      const body = packImportPayload(packId, paths, scope);
      const result = await writeShared('pack_import', body, binding);
      const data = result?.data || result;
      summaries.push(packImportSummary(data));
      if (Array.isArray(data?.imported) && data.imported.some(item => item?.ok !== false)) {
        anyImported = true;
      }
    }
    setText(els.packsResult, summaries.join(' '));
    if (anyImported) {
      showNotification('知识包已导入', 'success');
      await reloadPanel();
    } else {
      setBusy(false);
      screen.renderPacksInto(document, elements(), state.view, { disabled: false });
    }
  } catch (error) {
    setBusy(false);
    holdContent(error,binding,els.packsError);
    showError(els.packsError, packsErrorMessage(error));
  }
}

function readToolsForm() {
  const els = elements();
  return {
    kb_search_enabled: els.kbSearchEnabled?.checked === true,
    meme_glossary_enabled: els.memeGlossaryEnabled ? els.memeGlossaryEnabled.checked === true : state.view?.tools?.meme_glossary_enabled !== false,
    meme_lookup_enabled: els.memeLookupEnabled ? els.memeLookupEnabled.checked === true : state.view?.tools?.meme_lookup_enabled === true,
  };
}

function readMemoryKnobsForm() {
  const els = elements();
  return {
    room_lines: els.memoryRoomLines?.value,
    room_chars: els.memoryRoomChars?.value,
    idle_secs: els.memoryIdleSecs?.value,
    short_turns: els.memoryShortTurns?.value,
    short_chars: els.memoryShortChars?.value,
    importance_default: els.memoryImportance?.value,
    fresh_half_days: els.memoryFreshHalfDays?.value,
    episodes_per_group: els.memoryEpisodesPerGroup?.value,
    episodes_total: els.memoryEpisodesTotal?.value,
  };
}

function readDecideForm() {
  const els = elements();
  const form = {};
  if (els.decideEnabled) form.enabled = els.decideEnabled.checked === true;
  if (els.decideStyle) form.style = els.decideStyle.value;
  if (els.decideEndpoint) form.endpoint = els.decideEndpoint.value;
  if (els.decideModel) form.model = els.decideModel.value;
  // 滑杆只有 0–100 的精度；没碰过就不送，避免把 83.5% 这样的旧值抹成 84%。
  if (state.decideThresholdTouched && els.decideThreshold) form.threshold = els.decideThreshold.value;
  if (els.decidePerHour) form.perHour = els.decidePerHour.value;
  if (els.decideHourlyEnabled) form.hourlyLimitEnabled = els.decideHourlyEnabled.checked;
  // 密钥只写不读：没碰过就不带字段；碰过则以当前输入为准（空串 = 清空）。
  if (state.decideKeyTouched) form.apiKey = els.decideKey?.value ?? '';
  return form;
}

function refreshDecideDirty() {
  const els = elements();
  screen.renderDecideThreshold(els);
  screen.renderDecideControls(els, state.view, { busy: state.decideBusy });
  refreshTalkControls();
  const dirty=decideDirty(state.view?.decide, readDecideForm(), state.decideKeyTouched);
  if(dirty&&!state.decideVersions&&state.view)state.decideVersions=versionsOf();
  screen.renderDecideDirty(els, dirty);
  publishNotifyScope({id:'judge',label:'接话判定设置',target:'notify-llm-decide-title',state:state.decideConflict?'conflict':dirty?'dirty':'clean',detail:state.decideConflict?'保留原草稿版本，保存前需核对服务器更改。':''});
  hideError(els.decideError);
}

/// Ask the judge one canned question with whatever is on screen. A judge that
/// is misconfigured fails silently by design, so without this button a broken
/// address and a model that simply said no look the same from the panel.
async function testDecide() {
  const els = elements();
  if (state.decideBusy || !state.view?.ready) return;
  hideError(els.decideError);
  const form = readDecideForm();
  const body = {
    style: form.style,
    endpoint: form.endpoint,
    model: form.model,
    confidence_permille: form.confidencePermille,
  };
  if (state.decideKeyTouched) body.api_key = String(els.decideKey?.value ?? '').trim();
  if (!localProbeAllows('decide',state.view.decide,body.api_key,els.decideError)) return;
  state.decideBusy = true;
  setText(els.decideTestResult, '正在问判定服务…');
  if (els.decideTestResult) els.decideTestResult.hidden = false;
  try {
    const result = await postJsonApi(LLM_DECIDE_TEST_PATH, body);
    const data = result?.data && typeof result.data === 'object' ? result.data : result;
    const percent = Math.round(Number(data?.probability ?? 0) / 10);
    const intent = String(data?.intent ?? 'other');
    setText(
      els.decideTestResult,
      `判定服务可用：${data?.spoke === true ? '接' : '不接'}（概率 ${percent}%，${intent}，${Number(data?.elapsed_ms ?? 0)}ms）`,
    );
  } catch (error) {
    const code = error?.body?.data?.code ?? error?.body?.code ?? '';
    const hint = code === 'judge_busy'
      ? '判定服务说密钥这一分钟用满了'
      : code === 'judge_unreachable'
        ? '连不上判定服务：地址写错、证书问题或被墙'
        : code === 'judge_rejected'
          ? '判定服务有回应，但不是我们约定的 JSON 形状（检查接口类型选对没有）'
          : String(error?.body?.message ?? error?.message ?? '');
    setText(els.decideTestResult, '');
    showError(els.decideError, `判定不可用：${hint}`);
  } finally {
    state.decideBusy = false;
  }
}

async function saveDecide() {
  if (state.decideBusy || !state.view?.ready) return;
  if (state.decidePending) return;
  if (!writerAllows(elements().decideError)) return;
  if(state.decideConflict){
    if(!window.confirm('接话判定设置已有更新，确认保留当前草稿并按已读取的新版本保存？'))return;
    state.decideVersions=versionsOf();state.decideConflict=false;
  }
  const els = elements();
  const draft = controlDraft(['decideEnabled', 'decideStyle', 'decideEndpoint', 'decideModel', 'decideThreshold', 'decidePerHour', 'decideHourlyEnabled', 'decideKey'].map(key => IDS[key]));
  const keyTouched = state.decideKeyTouched;
  const thresholdTouched = state.decideThresholdTouched;
  const versions=state.decideVersions || state.view;
  hideError(els.decideError);
  state.decideBusy = true;
  screen.renderDecideControls(els, state.view, { busy: true });
  setText(els.decideResult, '正在保存判定设置…');
  publishNotifyScope({id:'judge',label:'接话判定设置',target:'notify-llm-decide-title',state:'saving'});
  try {
    const saved = decideFromResponse(await writeShared('decide', decidePatch({...state.view,...versions}, readDecideForm()), sharedBinding(versions)));
    if (!saved) throw new Error('保存未返回判定设置。');
    acceptIndependentRevision(versions.revision, saved.revision, sharedBinding(versions));
    advanceOtherVersions(versions,saved,'decide');
    state.view = {
      ...state.view,
      decide: saved.decide,
      revision: saved.revision ?? state.view.revision,
      secretRevision: saved.secretRevision ?? state.view.secretRevision,
    };
    state.decideBusy = false;
    state.decideKeyTouched = false;
    state.decideThresholdTouched = false;
    state.decideVersions=null;state.decideConflict=false;
    const next = elements();
    screen.renderDecideInto(document, next, state.view, { busy: false, dirty: false });
    refreshTalkControls();
    refreshDecideDirty();
    // renderDecideInto 会清空 result，先重画再写「已保存」。
    setText(next.decideResult, '已保存');
    showNotification('判定设置已保存', 'success');
  } catch (error) {
    if (sharedOutcomeUnknown(error)) state.decidePending = { binding: sharedBinding(versions), checked: false };
    // Read the new revision while preserving this independent form, including
    // write-only key draft and its touched state, for an explicit retry.
    if (!state.decidePending && isConflict(error)) {
      state.decideConflict=true;
      await reloadPanel();
      restoreControlDraft(draft);
      state.decideKeyTouched = keyTouched;
      state.decideThresholdTouched = thresholdTouched;
    }
    state.decideBusy = false;
    const next = elements();
    screen.renderDecideControls(next, state.view, { busy: false });
    screen.renderDecideDirty(next, decideDirty(state.view?.decide, readDecideForm(), state.decideKeyTouched));
    setText(next.decideResult, '');
    const message=state.decidePending?'判定设置操作结果待核对，请重新读取；不会重复提交。':decideErrorMessage(error);
    showError(next.decideError, message);
    publishNotifyScope({id:'judge',label:'接话判定设置',target:'notify-llm-decide-title',state:state.decidePending?'pending':state.decideConflict?'conflict':'error',detail:message});
    refreshIndependentRecovery();
  }
}

async function saveConfig() {
  if (state.busy || !state.view?.ready) return;
  if (state.editingProvider !== null || state.editingSearchProvider !== null) return;
  if (!writerAllows(elements().configError)) return;
  if (state.commonPending) return;
  if (state.commonConflict) {
    if (!window.confirm(`共用AI草稿基于版本 ${state.commonRevision}，服务器已到版本 ${state.view.revision}。确认已比较当前服务器内容，并保留本地草稿继续保存？`)) return;
    state.commonRevision = state.view.revision;
    state.commonBinding = sharedBinding(state.view);
    state.commonConflict = false;
  }
  const els = elements();
  const startedDraft = commonDraft();
  hideError(els.configError);
  hideError(els.wakeError);
  const wake = wakePatch(readWakeForm(), state.view.wake);
  const roles = currentModelRoles();
  const reply = modelPair(roles.reply);
  const vision = modelPair(roles.vision);
  const collection = stickerManager.settings();
  const learning = readLearning();
  const learningError = learningIssue(learning);
  if(learningError){revealIssue(learningError);return;}
  const patch = llmPatch({
    groupModes,
    learning,
    enabled: document.getElementById(IDS.enabled)?.checked === true,
    // 开播通知的一句话与其它 llm 开关共用同一条 patch 保存路径。
    commentLive: document.getElementById(IDS.commentLive)?.checked === true,
    commentGrace: document.getElementById(IDS.commentGrace)?.value ?? '',
    switches: {
      episodic: checkedSwitch('episodic'),
      members: checkedSwitch('members'),
      auto: checkedSwitch('auto'),
      direct: checkedSwitch('direct'),
      knowledge: checkedSwitch('knowledge'),
      stickers: checkedSwitch('stickers'),
    },
    model: reply.modelId,
    modelProvider: reply.providerId,
    visionProvider: vision.providerId,
    visionModel: vision.modelId,
    ...(roles.replyRoutes !== null ? {
      replyRoutes: modelGroupRoutes(state.view.providers, roles, 'reply'),
      plannerRoutes: modelGroupRoutes(state.view.providers, roles, 'planner'),
    } : {}),
    ...(state.imageGenerationDraft ? { imageGeneration: state.imageGenerationDraft } : {}),
    ...(collection ? { collectImages: collection.enabled, imageExtraHourly: collection.budget } : {}),
    pins: parsePins(els.pins?.value),
    aliases: parseAliases(els.aliases?.value),
    wake,
    talk: readTalkForm(),
    postBotJudgeSecs: els.postBotSeconds?.value ?? state.view.postBotJudgeSecs,
    replyTasksPerHour: els.replyLimitEnabled ? (els.replyLimitEnabled.checked ? els.replyLimit?.value : null) : state.view.replyTasksPerHour,
    memory: readMemoryKnobsForm(),
    memoryFallback: state.view.memoryKnobs,
    tools: readToolsForm(),
    toolsFallback: state.view.tools,
    ...(els.knowledgeEditor ? { knowledgeSources: knowledgeManager.rules() } : {
      knowledgePreferPacks: readKnowledgePreferPacks(), knowledgePreferPacksFallback: state.view.knowledgePreferPacks,
      captionPreferPacks: readCaptionPreferPacks(), captionPreferPacksFallback: state.view.captionPreferPacks,
      knowledgePreferDocs: readKnowledgePreferDocs(), knowledgePreferDocsFallback: state.view.knowledgePreferDocs,
      captionPreferDocs: readCaptionPreferDocs(), captionPreferDocsFallback: state.view.captionPreferDocs,
    }),
  });
  const wakeIssue = validateWake(wake);
  if (wakeIssue) {
    revealIssue({ field: 'wake.keywords', message: wakeIssue }, els.wakeError);
    return;
  }
  const problems = llmPatchIssues(patch);
  if (problems.length) {
    revealIssue(problems[0]);
    return;
  }
  state.commonSaving = true;
  const submittedRevision = state.commonRevision ?? state.view.revision;
  const binding = state.commonBinding ?? sharedBinding(state.view);
  state.busy = true;
  setBusy(true);
  setText(els.configResult, '正在保存共用AI设置…');
  try {
    const result = await writeShared('config', { config: { llm: patch }, expected_revision: submittedRevision }, binding);
    const saved = result?.data;
    if (!saved || !llmPatchMatches(patch, saved.config?.llm)) {
      state.commonPending = { patch, draft: startedDraft, revision: submittedRevision, binding, readEpoch:state.readEpoch };
      setBusy(false);
      setText(els.configResult, '保存未确认生效（可能已被其他节点更新），正在重新读取…');
      showNotification('共用AI设置结果待核对', 'warning');
      await reloadPanel();
      return;
    }
    const latestDraft = commonDraft();
    const heldIndependent = independentDrafts();
    const editedDuringSave = JSON.stringify(latestDraft) !== JSON.stringify(startedDraft);
    if (!editedDuringSave) { state.modelRoleDraft = null; state.imageGenerationDraft = null; }
    stickerManager.settingsSaved();
    state.view = llmView(mergeSharedSettings(state.localSettings, result));
    advanceOtherVersions({revision:submittedRevision,binding},{revision:state.view.revision,binding},'common');
    knowledgeManager.saved();
    state.dirty = false;
    state.commonRevision = null;
    state.commonBinding = null;
    state.commonConflict = false;
    screen.renderLlmInto(document, elements(), state.view, { busy: false, dirty: false });
    if (editedDuringSave && latestDraft) restoreCommonDraft({ ...latestDraft, revision: state.view.revision, binding });
    restoreIndependentDrafts(heldIndependent);
    setText(els.configResult, editedDuringSave ? '已保存提交时的共用AI设置，后续修改仍为草稿。' : '共用AI设置已保存');
    showNotification('共用AI设置已保存', 'success');
    setBusy(false);
    await reloadPanel();
  } catch (error) {
    setBusy(false);
    if (sharedOutcomeUnknown(error)) {
      state.commonPending = { patch, draft: startedDraft, revision: submittedRevision, binding, readEpoch:state.readEpoch };
      setText(els.configResult, '');
      showError(els.configError, '操作结果待核对，请重新读取；不会重复提交。');
    } else if (botProfileWriteError(error)) {
      setText(els.configResult, '');
      showError(els.configError, botProfileWriteError(error));
    } else if (error?.body?.data?.code === 'route_group_members_not_ready') {
      setText(els.configResult, '');
      showError(els.configError, error.body?.message || '部分节点尚未支持路由组，当前草稿已保留；请待节点更新就绪后保存。');
    } else if (isConflict(error)) {
      setText(els.configResult, '设置已在其他节点更新，正在重新读取…');
      state.commonConflict = true;
      showNotification('共用AI设置冲突，草稿已保留', 'warning');
      await reloadPanel();
      refreshModelRoles();
      refreshTalkControls();
      markDirty();
      showError(elements().configError, '设置已被其他窗口改动，当前设置草稿已保留，请核对后重试。');
    } else {
      const field = error?.body?.data?.field;
      const target = llmIssueTarget(field);
      revealIssue({ field, message: state.commonPending ? '操作结果待核对，请重新读取；不会重复提交。' : errorMessage(error) }, target === IDS.wakeKeywords ? els.wakeError : els.configError);
    }
  } finally {
    state.commonSaving = false;
    setBusy(false);
  }
}

async function saveProviderEditor(key) {
  if (state.busy || !state.view?.ready || state.editingProvider !== key) return;
  collectProviderDom(key);
  const providers = (state.providerDraft || []).map(cloneProvider);
  const problems = validateProviders(providers);
  if (problems.length) {
    showError(elements().providerError, problems[0]);
    for (let index = 0; index < (draftProvider(key)?.models.length || 0); index += 1) {
      for (const [part, context] of [['ctx', true], ['max', false]]) {
        const input = providerInput(`notify-llm-model-${part}-${key}-${index}`);
        if (input && parseModelTokens(input.value, context).error) {
          state.openProviderModel = `${key}:${index}`;
          const row = providerInput(`notify-llm-model-row-${key}-${index}`);
          if (row) row.open = true;
          input.focus();
          return;
        }
      }
    }
    return;
  }
  await submitProviderTable(providers, new Map(state.providerKeys), '提供商已保存');
}

// 保存 = 一次 PUT；成功后直接用响应回读并收起卡片，不再额外 GET。
async function submitProviderTable(providers, keys, successText, options = {}) {
  if (state.busy || !state.view?.ready) return false;
  if (!writerAllows(elements().providerError)) return false;
  if (state.providerPending) return false;
  if (state.providerConflict) {
    if (!window.confirm('提供商目录已有更新。确认已比较当前目录，并保留本地卡片草稿按当前版本保存？')) return false;
    state.providerVersions = versionsOf();
    state.providerConflict = false;
  }
  const els = elements();
  hideError(els.providerError);
  if (options.validate !== false) {
    const problems = validateProviders(providers);
    if (problems.length) {
      showError(els.providerError, problems[0]);
      return false;
    }
  }
  const body = { providers: providersPayload(providers, keys) };
  const versions = state.providerVersions || state.view;
  if (Number.isSafeInteger(versions.revision)) body.expected_revision = versions.revision;
  if (Number.isSafeInteger(versions.secretRevision)) body.expected_secret_revision = versions.secretRevision;
  state.providerSaving = true;
  state.busy = true;
  setBusy(true);
  setText(els.providerResult, '正在保存提供商…');
  publishProvider();
  try {
    const response = await writeShared('providers', body, sharedBinding(versions));
    const saved = providerFromResponse(response);
    const complete = saved !== null
      && saved.providers.length === providers.length
      && saved.providers.every(provider => provider.id);
    // 名称留空时服务器会回落成主机名；只有我们明确填了名称才做回读比对。
    const namesMatch = complete
      && saved.providers.every((provider, index) => {
        const name = providers[index].name.trim();
        return !name || provider.name === name;
      });
    if (!complete || !namesMatch) {
      state.providerPending = { checked: false, binding: sharedBinding(versions) };
      setText(els.providerResult, '保存未确认生效（可能与其他页签冲突），正在重新读取…');
      showNotification('提供商保存未确认生效，已重新读取', 'warning');
      state.busy = false;
      setBusy(false);
      await reloadPanel();
      return false;
    }
    state.view.providers = saved.providers;
    clearVisionResult();
    acceptIndependentRevision(body.expected_revision, saved.revision, sharedBinding(versions));
    advanceOtherVersions(versions,saved,'provider');
    if (saved.revision !== null) state.view.revision = saved.revision;
    if (saved.secretRevision !== null) state.view.secretRevision = saved.secretRevision;
    state.editingProvider = null;
    state.providerDraft = null;
    state.providerBaseline = null;
    state.providerVersions = null;
    state.providerConflict = false;
    state.providerKeys.clear();
    state.expandedModels.clear();
    state.openProviderModel = null;
    screen.renderProviders(document, elements(), state.view, { disabled: false, editing: false });
    refreshModelRoles();
    if (state.modelRoleDraft || state.imageGenerationDraft || stickerManager.settingsDirty()) state.dirty = true;
    setText(els.providerResult, successText);
    showNotification(successText, 'success');
    state.busy = false;
    setBusy(false);
    await reloadPanel();
    return true;
  } catch (error) {
    state.busy = false;
    setBusy(false);
    if (sharedOutcomeUnknown(error)) {
      state.providerPending = { checked: false, binding: sharedBinding(versions) };
      showError(els.providerError, '提供商操作结果待核对，请重新读取当前目录；不会重复提交。');
      setText(els.providerResult, '');
    } else if (isConflict(error)) {
      state.providerConflict = true;
      setText(els.providerResult, providerErrorMessage(error));
      showNotification('提供商列表已在另一个页签更新，已重新读取', 'warning');
      await reloadPanel();
    } else {
      showError(els.providerError, providerErrorMessage(error));
      setText(els.providerResult, '');
    }
    return false;
  } finally {
    state.providerSaving = false;
    publishProvider();
  }
}

async function unmuteGroup(localId) {
  if (state.busy || !state.view?.ready) return;
  if (!writerAllows(elements().participationError)) return;
  const els = elements();
  hideError(els.participationError);
  state.busy = true;
  setBusy(true);
  try {
    await putJson(LLM_UNMUTE_PATH, { local_id: localId });
    showNotification('已恢复这个群的接话', 'success');
    setBusy(false);
    await reloadPanel();
  } catch (error) {
    setBusy(false);
    showError(els.participationError, errorMessage(error));
  }
}

async function deleteMemory(localId, id, row, sourceBinding) {
  if (state.busy || state.memoryPending || !state.view?.ready) return;
  if (!writerAllows(elements().memoryError)) return;
  const els = elements();
  hideError(els.memoryError);
  if (!id && typeof window !== 'undefined' && typeof window.confirm === 'function'
    && !window.confirm(localId == null ? '清空所有群的长期记忆？事件和成员备注都会删除，也会影响关联这些群的 Bili 直播间。独立房间历史保留。' : '清空这个群的长期记忆？事件和成员备注都会删除，也会影响关联此群的 Bili 直播间。独立房间历史保留。')) return;
  state.busy = true;
  setBusy(true);
  const binding = sourceBinding ?? sharedBinding(state.view);
  try {
    const path = id ? memoryDeletePrecondition(memoryDeletePath(localId, id),row) : memoryDeletePrecondition(memoryClearPath(localId),state.view.memoryStamp);
    await writeShared('memory_delete', sharedQuery(path), binding);
    showNotification(id ? '已删除这条记忆' : '已清空长期记忆', 'success');
    setBusy(false);
    await reloadPanel();
  } catch (error) {
    if(sharedOutcomeUnknown(error))state.memoryPending={binding,committed:error?.body?.data?.outcome==='committed'};
    setBusy(false);
    showError(els.memoryError, errorMessage(error));
    refreshIndependentRecovery();
  }
}

function memberDeleteErrorMessage(error) {
  const data = error?.body?.data || {};
  if (data.code === 'invalid_field') {
    return data.field === 'key'
      ? '这份群友备注的标识已失效，请点「重新读取」后再试。'
      : '这个群的编号无效，请点「重新读取」后再试。';
  }
  return errorMessage(error);
}

async function deleteMember(localId, key, label, row, sourceBinding) {
  if (state.busy || state.memoryPending || !state.view?.ready) return;
  if (!writerAllows(elements().memoryError)) return;
  const els = elements();
  hideError(els.memoryError);
  state.busy = true;
  setBusy(true);
  const binding = sourceBinding ?? sharedBinding(state.view);
  try {
    await writeShared('member_delete', sharedQuery(memoryDeletePrecondition(memberDeletePath(localId, key),row)), binding);
    showNotification(`已删除「${label || '群友'}」的群友备注`, 'success');
    setBusy(false);
    await reloadPanel();
  } catch (error) {
    if(sharedOutcomeUnknown(error))state.memoryPending={binding,committed:error?.body?.data?.outcome==='committed'};
    setBusy(false);
    showError(els.memoryError, memberDeleteErrorMessage(error));
    refreshIndependentRecovery();
  }
}

async function editMemberName(localId,key,name,revision) {
  if(state.busy || !writerAllows(elements().memoryError))return false;
  const draftKey=`${localId}:${key}`;
  const draft=state.memberNameDrafts.get(draftKey);
  if(!draft || draft.pending || draft.saving)return false;
  hideError(elements().memoryError);
  draft.saving=true;
  screen.renderMemoryInto(document,elements(),state.view,!state.writer.writable);
  try{
    await writeShared('member_name',{local_id:localId,key,name,expected_revision:revision},draft.binding);
  }catch(error){
    if(sharedOutcomeUnknown(error))draft.pending=true;
    screen.publishMemoryScopes(document,state.view);
    showError(elements().memoryError,draft?.pending?'称呼保存结果待确认，请重新读取后核对，草稿已保留。':errorMessage(error));
    return false;
  }finally{
    draft.saving=false;
  }
  draft.pending=true;
  screen.renderMemoryInto(document,elements(),state.view,!state.writer.writable);
  try{await reloadPanel();}catch{showError(elements().memoryError,'称呼已保存，重新读取未完成；请重新读取后核对。');}
  return true;
}

// ---------- 表情包：交互 ----------

// 上传不是 JSON：body 直接是图片字节，Content-Type 跟着文件类型走。
// 失败时服务端会给稳定的 code，错误行优先翻成固定文案，避免只看到浏览器原文。
async function uploadSticker() {
  if (state.busy || !state.view?.ready) return;
  const els = elements();
  hideError(els.stickerError);
  const name = String(els.stickerName?.value ?? '').trim();
  const file = els.stickerFile?.files?.[0] || null;
  if (!name) {
    showError(els.stickerError, '先给表情包起个名字。');
    els.stickerName?.focus?.();
    return;
  }
  if (Array.from(name).length > 12) {
    showError(els.stickerError, '名字最多 12 个字。');
    return;
  }
  const tags = parseStickerTags(els.stickerTags?.value ?? '');
  const tagsProblem = stickerTagsProblem(tags);
  if (tagsProblem) {
    showError(els.stickerError, tagsProblem);
    els.stickerTags?.focus?.();
    return;
  }
  if (!file) {
    showError(els.stickerError, '先选一张图片。');
    return;
  }
  state.busy = true;
  setBusy(true);
  try {
    const result = await fetchWithWebUiAuth(
      stickerUploadPath(name, tags),
      {
        method: 'POST',
        headers: { 'Content-Type': file.type || 'application/octet-stream' },
        body: file,
      },
      readJsonApiResponse,
    );
    if (!result?.data?.sticker?.file) throw new Error('服务器没有返回表情包信息。');
    if (els.stickerName) els.stickerName.value = '';
    if (els.stickerTags) els.stickerTags.value = '';
    if (els.stickerFile) els.stickerFile.value = '';
    showNotification('表情包已上传', 'success');
    setBusy(false);
    await reloadPanel();
  } catch (error) {
    setBusy(false);
    showError(els.stickerError, stickerErrorMessage(error));
  }
}

async function deleteSticker(file, name) {
  if (state.busy || !state.view?.ready) return;
  const els = elements();
  hideError(els.stickerError);
  if (typeof window !== 'undefined' && typeof window.confirm === 'function'
    && !window.confirm(`删除表情包「${name || '未命名'}」？`)) return;
  state.busy = true;
  setBusy(true);
  try {
    await deleteJson(stickerDeletePath(file));
    showNotification('表情包已删除', 'success');
    setBusy(false);
    await reloadPanel();
  } catch (error) {
    setBusy(false);
    showError(els.stickerError, stickerErrorMessage(error));
  }
}

// 手改标签：prompt 里一行，顿号或逗号分隔；留空 = 清空标签，取消 = 不改。
async function editStickerTags(file, name, currentTags = []) {
  if (state.busy || !state.view?.ready) return;
  const els = elements();
  hideError(els.stickerError);
  if (typeof window === 'undefined' || typeof window.prompt !== 'function') return;
  const entered = window.prompt(
    `「${name || '未命名'}」的标签：最多 ${STICKER_MAX_TAGS} 个，每个 ≤${STICKER_MAX_TAG_CHARS} 字，用顿号或逗号分隔。`,
    (currentTags || []).join('、'),
  );
  if (entered === null) return;
  const tags = parseStickerTags(entered);
  const problem = stickerTagsProblem(tags);
  if (problem) {
    showError(els.stickerError, problem);
    return;
  }
  state.busy = true;
  setBusy(true);
  try {
    const result = await putJson(stickerTagsPath(), { file, tags });
    if (!result?.data?.sticker?.file) throw new Error('服务器没有返回表情包信息。');
    showNotification('标签已更新', 'success');
    setBusy(false);
    await reloadPanel();
  } catch (error) {
    setBusy(false);
    showError(els.stickerError, stickerErrorMessage(error));
  }
}

// ---------- 人格卡：交互 ----------

function builtinPersona() {
  return state.view?.personas?.builtin || null;
}

function personaDirtyNow({ includeDefault = true } = {}) {
  const els = elements();
  return personaDraftDirty(state.view?.personas, state.personaEditor,
    includeDefault ? state.personaDraftDefault : null,
    els.personaName?.value ?? '', els.personaContent?.value ?? '');
}

function refreshPersonaDirty() {
  const els = elements();
  if (!els) return;
  setHidden(els.personaDirty, !personaDirtyNow());
  setText(els.personaEditorTitle, personaEditorHeading(state.personaEditor, state.view?.personas));
  setText(els.personaSave, personaSaveLabel(state.personaEditor));
  const conflict = state.personaBaseline && (!sameSharedBinding(state.personaBaseline,state.view) || state.personaBaseline.revision !== state.view?.personas?.revision);
  publishNotifyScope({id:'persona',label:'人格卡',target:IDS.personaName,state:state.personaPending?'pending':conflict?'conflict':personaDirtyNow()?'dirty':'clean',detail:conflict?'原人格草稿和保存节点保留，请重新读取核对。':''});
}

function personaLocalError(message) {
  return { body: { data: { message } } };
}

// 丢草稿前的确认：下拉选择只是本地草稿，换张卡编辑、保存默认卡都不该丢它，
// 所以默认只拦编辑器里的输入；只有「重新读取」会把下拉选择一起清掉。
function confirmPersonaDiscard({ includeDefault = false } = {}) {
  if (!personaDirtyNow({ includeDefault })) return true;
  if (typeof window !== 'undefined' && typeof window.confirm === 'function') {
    return window.confirm('人格卡还有未保存的改动，继续会丢失它们。');
  }
  return true;
}

function confirmPersona(message) {
  if (typeof window !== 'undefined' && typeof window.confirm === 'function') return window.confirm(message);
  return true;
}

function clearPersonaEditor() {
  state.personaEditor = { open: false, mode: 'card', id: '' };
  state.personaBaseline = null;
  const els = elements();
  if (els.personaName) els.personaName.value = '';
  if (els.personaContent) els.personaContent.value = '';
  setText(els.personaEditorTitle, personaEditorHeading(state.personaEditor));
  setText(els.personaSave, personaSaveLabel(state.personaEditor));
  setHidden(els.personaDirty, true);
}

// 自己的卡、改内置卡、把内置卡另存出去，都走同一个编辑器；mode 决定提交到哪。
function beginPersonaEdit({ mode = 'card', id = '', name = '', content = '' } = {}) {
  state.personaEditor = { open: true, mode, id };
  state.personaBaseline = structuredClone(state.view.personas);
  const els = elements();
  if (els.personaName) els.personaName.value = name;
  if (els.personaContent) els.personaContent.value = content;
  hideError(els.personaError);
  setText(els.personaResult, '');
  refreshPersonaDirty();
  els.personaName?.focus?.();
}

function editPersona(id) {
  if (state.busy || !state.view?.ready) return;
  const card = (state.view.personas?.cards || []).find(item => item.id === id);
  if (!card) return;
  if (!confirmPersonaDiscard()) return;
  beginPersonaEdit({ id: card.id, name: card.name, content: card.content });
}

function editBuiltinPersona() {
  if (state.busy || !state.view?.ready) return;
  const builtin = builtinPersona();
  if (!builtin) return;
  if (!confirmPersonaDiscard()) return;
  beginPersonaEdit({ mode: 'builtin', name: builtin.name, content: builtin.content });
}

function copyBuiltinPersona() {
  if (state.busy || !state.view?.ready) return;
  const builtin = builtinPersona();
  if (!builtin) return;
  if (!confirmPersonaDiscard()) return;
  beginPersonaEdit({ mode: 'copy', name: builtin.name, content: builtin.content });
}

function openNewPersona() {
  if (state.busy || !state.view?.ready) return;
  if (!confirmPersonaDiscard()) return;
  beginPersonaEdit();
}

function openCopyPersona() {
  if (state.busy || !state.view?.ready) return;
  if (!confirmPersonaDiscard()) return;
  const draft = personaCopyDraft(state.view.personas);
  beginPersonaEdit({ name: draft.name, content: draft.content });
}

function cancelPersonaEdit() {
  if (state.busy) return;
  if (!confirmPersonaDiscard()) return;
  clearPersonaEditor();
  const els = elements();
  hideError(els.personaError);
  setText(els.personaResult, '已取消编辑。');
}

function personaRoomForNewCard(els, cards) {
  if (cards.length < LLM_MAX_PERSONAS) return true;
  showPersonaError(els, personaLocalError(`人格卡最多 ${LLM_MAX_PERSONAS} 张。`));
  return false;
}

async function runPersonaSave({ cards, defaultId, builtin = null, clearBuiltin = false }, successText) {
  if (state.busy || !state.view?.ready) return false;
  if (state.personaPending) return false;
  if (!writerAllows(elements().personaError)) return false;
  const els = elements();
  hideError(els.personaError);
  const problems = [
    ...validatePersonaCards(cards, defaultId),
    ...(builtin ? validatePersonaBuiltin(builtin) : []),
  ];
  if (problems.length) {
    showPersonaError(els, personaLocalError(problems[0]));
    return false;
  }
  state.busy = true;
  setBusy(true);
  setText(els.personaResult, '正在保存人格卡…');
  const baseline = state.personaBaseline || state.view.personas;
  const binding = sharedBinding(baseline);
  try {
    const saved = await submitPersonaTable(baseline, cards, defaultId, { builtin, clearBuiltin }, (_path,body) => writeShared('personas',body,binding));
    // 直接采用服务端回读的真值：新卡的 id 由这里变成 c2 之类。
    state.view.personas = saved;
    state.personaDraftDefault = null;
    clearPersonaEditor();
    state.busy = false;
    setBusy(false);
    // 只重画人格卡，别顺手把旁边未保存的中转 / 置顶输入框冲掉。
    screen.renderPersonaInto(document, elements(), state.view.personas, { busy: false, ready: true });
    setText(els.personaResult, successText);
    showNotification(successText, 'success');
    return true;
  } catch (error) {
    state.busy = false;
    setBusy(false);
    // 失败路径不改 state.view / revision：409 时 submitPersonaTable 原样抛出。
    showPersonaError(els, error);
    if (sharedOutcomeUnknown(error)) state.personaPending = { binding, checked: false };
    if (state.personaPending) {
      setText(els.personaResult,'人格操作结果待核对，请重新读取；不会重复提交。');
    } else if (isConflict(error)) {
      // 服务端已有更新版本，按约定重新读取；编辑器里的草稿留在输入框里，不回填。
      await reloadPanel();
      setText(els.personaResult, '已重新读取人格卡，请确认后重试。');
      showPersonaError(els, error);
    }
    refreshIndependentRecovery();refreshPersonaDirty();
    return false;
  }
}

async function savePersonaEditor() {
  if (state.busy || !state.view?.ready) return;
  const els = elements();
  const name = els.personaName?.value.trim() || '';
  const content = els.personaContent?.value ?? '';
  const current = state.personaBaseline || state.view.personas;
  const cards = (current?.cards || []).map(card => ({ ...card }));
  const defaultId = personaDefaultSubmit(current, state.personaDraftDefault);
  const editor = state.personaEditor;

  if (editor.mode === 'builtin') {
    await runPersonaSave({ cards, defaultId, builtin: { name, content } }, '内置卡已保存');
    return;
  }
  if (editor.mode === 'copy') {
    if (!personaRoomForNewCard(els, cards)) return;
    cards.push({ id: '', name, content, updated_at: 0 });
    await runPersonaSave({ cards, defaultId }, `已另存为「${name}」`);
    return;
  }
  if (editor.id) {
    const index = cards.findIndex(card => card.id === editor.id);
    if (index === -1) {
      showPersonaError(els, personaLocalError('这张人格卡已被删除，请重新读取。'));
      return;
    }
    cards[index] = { ...cards[index], name, content };
    await runPersonaSave({ cards, defaultId }, '人格卡已保存');
    return;
  }
  if (!personaRoomForNewCard(els, cards)) return;
  cards.push({ id: '', name, content, updated_at: 0 });
  await runPersonaSave({ cards, defaultId }, '人格卡已新建');
}

async function restoreBuiltinPersona() {
  if (state.busy || !state.view?.ready) return;
  const builtin = builtinPersona();
  if (!builtin?.overridden) return;
  if (!confirmPersona('恢复内置卡的出厂文本？当前覆盖会删掉。')) return;
  const cards = (state.view.personas?.cards || []).map(card => ({ ...card }));
  const defaultId = personaDefaultSubmit(state.view.personas, state.personaDraftDefault);
  await runPersonaSave({ cards, defaultId, clearBuiltin: true }, '已恢复出厂');
}

async function saveDefaultPersona() {
  if (state.busy || !state.view?.ready) return;
  if (!confirmPersonaDiscard()) return;
  const current = state.personaBaseline || state.view.personas;
  const cards = (current?.cards || []).map(card => ({ ...card }));
  const defaultId = personaDefaultSubmit(current, state.personaDraftDefault);
  await runPersonaSave({ cards, defaultId }, '默认人格卡已保存');
}

async function setDefaultPersona(id) {
  if (state.busy || !state.view?.ready) return;
  if (!confirmPersonaDiscard()) return;
  const cards = (state.view.personas?.cards || []).map(card => ({ ...card }));
  await runPersonaSave({ cards, defaultId: id }, '默认人格卡已切换');
}

async function deletePersona(id) {
  if (state.busy || !state.view?.ready) return;
  const card = (state.view.personas?.cards || []).find(item => item.id === id);
  if (!card) return;
  if (!confirmPersonaDiscard()) return;
  if (!confirmPersona(`删除人格卡「${card.name || '未命名'}」？`)) return;
  const selected = personaDefaultSubmit(state.view.personas, state.personaDraftDefault);
  const next = personaTableAfterDelete(state.view.personas, id, selected);
  await runPersonaSave({ cards: next.cards, defaultId: next.default_id }, '人格卡已删除');
}

async function reloadPersonas() {
  if (state.busy) return;
  if (!confirmPersonaDiscard({ includeDefault: true })) return;
  const moved = state.personaPending && !sameSharedBinding(state.personaPending.binding,state.view);
  if (moved && !window.confirm('保存节点已变化，读取当前权威人格目录并结束原操作核对？不会重新提交。')) return;
  const els = elements();
  setText(els.personaResult, '正在重新读取人格卡…');
  setBusy(true);
  try {
    const result = await sharedRead('settings', {}, moved ? null : state.personaPending?.binding ?? null);
    clearPersonaEditor();state.personaDraftDefault=null;state.personaPending=null;
    update(mergeSharedSettings(state.localSettings,result));
    setText(els.personaResult, '已重新读取人格卡，未重复提交。');
  } catch (error) { showPersonaError(els,error); }
  finally { setBusy(false);refreshIndependentRecovery(); }
}

function wire() {
  learningReview.wire();
  contentManager.wire();
  publicationManager.wire();
  characterEditor.wire();
  for(const id of ['topics','search','batches','models','searches'])learningElement(id)?.addEventListener(id==='search'?'change':'input',markDirty);
  document.getElementById('notify-learning-admin-save')?.addEventListener('click',()=>saveAdministrator(false));
  document.getElementById('notify-learning-admin-remove')?.addEventListener('click',()=>saveAdministrator(true));
  administratorElement('reload')?.addEventListener('click',()=>readAdministrators());
  administratorElement('panel')?.addEventListener('toggle',()=>{if(administratorElement('panel')?.open&&!state.administrators.view)return readAdministrators();});
  administratorElement('scope')?.addEventListener('change',()=>{state.administrators.message='';paintAdministrators();});
  for(const id of ['actor','label'])administratorElement(id)?.addEventListener('input',()=>{if(!state.administrators.busy&&!state.administrators.pending){state.administrators.message='';setText(administratorElement('message'),'');}});
  const els = elements();
  if (!els.panel) return;
  for (const [field, keys] of [
    ['memeBinding',['memeTerm','memeMeaning','memeHowToReply','memeEnabled','memeScopeAll','memeScopeGroups']],
    ['memeBulkBinding',['memeBulkText']],
    ['knowledgeUploadBinding',['knowledgeTitle','knowledgeFile','knowledgeScopeAll','knowledgeScopeGroups']],
    ['packBinding',['packsImport']],
  ]) for (const key of keys) for (const event of ['input','change']) els[key]?.addEventListener(event,()=>{state[field]??=sharedBinding(state.view);});
  for (const event of ['input', 'change']) els.providerList?.addEventListener(event, publishProvider);
  knowledgeManager.wire();
  stickerManager.wire();
  presetManager.wire();
  els.enabled?.addEventListener('change', markDirty);
  els.commentLive?.addEventListener('change', markDirty);
  els.commentGrace?.addEventListener('input', markDirty);
  els.talkMigrationDismiss?.addEventListener('click', () => {
    state.talkNoticeVisible = false;
    setHidden(els.talkMigration, true);
    try { window.localStorage?.setItem(TALK_NOTICE_KEY, '1'); } catch { /* browser storage may be unavailable */ }
  });
  els.talkRange?.addEventListener('input', () => {
    if (els.talkValue) els.talkValue.value = els.talkRange.value;
    refreshTalkControls();
    markDirty();
  });
  els.talkValue?.addEventListener('input', () => {
    const value = readTalkForm();
    if (els.talkRange && Number.isInteger(value) && value >= 0 && value <= 100) els.talkRange.value = String(value);
    refreshTalkControls();
    markDirty();
  });
  els.postBotSeconds?.addEventListener('input', markDirty);
  els.replyLimitEnabled?.addEventListener('change', () => { refreshTalkControls(); markDirty(); });
  els.replyLimit?.addEventListener('input', markDirty);
  const wakeChanged = () => {
    hideError(els.wakeError);
    markDirty();
  };
  els.wakeName?.addEventListener('change', wakeChanged);
  els.wakeTopic?.addEventListener('change', wakeChanged);
  els.wakeChance?.addEventListener('change', wakeChanged);
  els.wakeKeywords?.addEventListener('input', () => {
    screen.updateWakeKeywordCount(els);
    wakeChanged();
  });
  els.pins?.addEventListener('input', () => {
    screen.updatePinsCount(els);
    markDirty();
  });
  els.aliases?.addEventListener('input', () => {
    screen.updateAliasesCount(els);
    markDirty();
  });
  els.model?.addEventListener('change', modelRoleChanged);
  els.visionModel?.addEventListener('change', modelRoleChanged);
  els.modelChoose?.addEventListener('click', () => openRoute('reply', els.modelChoose));
  els.plannerChoose?.addEventListener('click', () => openRoute('planner', els.plannerChoose));
  els.visionChoose?.addEventListener('click', () => providerBrowser.openRole('vision', els.visionChoose));
  els.visionFile?.addEventListener('change', () => {
    clearVisionResult();
    const file = elements().visionFile?.files?.[0];
    const problem = file ? visionFileProblem(file) : '';
    if (problem) showError(elements().visionError, problem);
    refreshVisionControls();
  });
  els.visionTest?.addEventListener('click', testVision);
  // 搜索设置单独保存；模式与次数决定当前参与查询的源。
  els.searchEnabled?.addEventListener('change', refreshSearchDirty);
  els.searchMode?.addEventListener('change', refreshSearchProviders);
  els.searchUses?.addEventListener('input', refreshSearchProviders);
  els.searchProviderAdd?.addEventListener('click', beginSearchProviderAdd);
  els.searchSave?.addEventListener('click', saveSearch);
  els.searchTest?.addEventListener('click', testSearch);
  els.knowledgeUpload?.addEventListener('click', uploadKnowledge);
  els.kbSearchEnabled?.addEventListener('change', markDirty);
  els.memeGlossaryEnabled?.addEventListener('change', markDirty);
  els.memeLookupEnabled?.addEventListener('change', markDirty);
  els.memeSave?.addEventListener('click', saveMeme);
  els.memeBulkImport?.addEventListener('click', importMemeBulk);
  els.memeCancel?.addEventListener('click', cancelMemeEdit);
  const syncMemeScope = () => {
    refreshMemes({
      editingId: String(elements().memeEditId?.value ?? ''),
    });
  };
  els.memeScopeAll?.addEventListener('change', syncMemeScope);
  els.memeScopeGroups?.addEventListener('change', syncMemeScope);
  const syncKnowledgeScope = () => {
    screen.renderKnowledgeInto(document, elements(), state.view, {
      disabled: state.busy || !state.view?.ready,
    });
  };
  els.knowledgeScopeAll?.addEventListener('change', syncKnowledgeScope);
  els.knowledgeScopeGroups?.addEventListener('change', syncKnowledgeScope);
  els.packsImport?.addEventListener('click', importPacks);
  const syncPacksScope = () => {
    screen.renderPacksInto(document, elements(), state.view, {
      disabled: state.busy || !state.view?.ready,
    });
  };
  els.packsScopeAll?.addEventListener('change', syncPacksScope);
  els.packsScopeGroups?.addEventListener('change', syncPacksScope);
  els.packsList?.addEventListener('change', (event) => {
    const target = event?.target;
    if (!target || !target.classList) return;
    const isKnowledgePrefer = target.classList.contains('notify-llm-pack-prefer-input');
    const isCaptionPrefer = target.classList.contains('notify-llm-pack-caption-prefer-input');
    if (!isKnowledgePrefer && !isCaptionPrefer) return;
    markDirty();
  });
  els.knowledgeList?.addEventListener('change', (event) => {
    const target = event?.target;
    if (!target || !target.classList) return;
    const isKnowledgePrefer = target.classList.contains('notify-llm-doc-prefer-input');
    const isCaptionPrefer = target.classList.contains('notify-llm-doc-caption-prefer-input');
    if (!isKnowledgePrefer && !isCaptionPrefer) return;
    markDirty();
  });
  const memoryKnobChanged = () => {
    markDirty();
  };
  els.memoryRoomLines?.addEventListener('input', memoryKnobChanged);
  els.memoryRoomChars?.addEventListener('input', memoryKnobChanged);
  els.memoryShortTurns?.addEventListener('input', memoryKnobChanged);
  els.memoryShortChars?.addEventListener('input', memoryKnobChanged);
  els.memoryIdleSecs?.addEventListener('input', memoryKnobChanged);
  els.memoryImportance?.addEventListener('input', memoryKnobChanged);
  els.memoryFreshHalfDays?.addEventListener('input', memoryKnobChanged);
  els.memoryEpisodesPerGroup?.addEventListener('input', memoryKnobChanged);
  els.memoryEpisodesTotal?.addEventListener('input', memoryKnobChanged);
  els.knowledgeFile?.addEventListener('change', () => {
    hideError(els.knowledgeError);
    const file = els.knowledgeFile?.files?.[0];
    if (!file) return;
    const reject = knowledgeClientReject(file);
    if (reject) showError(els.knowledgeError, reject);
    if (!String(els.knowledgeTitle?.value ?? '').trim() && els.knowledgeTitle) {
      const stem = String(file.name || '').replace(/\.[^.]+$/, '');
      els.knowledgeTitle.value = stem;
    }
  });
  // 判定设置单独保存；滑杆 input 时同步百分比，密钥输入才算碰过。
  els.decideEnabled?.addEventListener('change', refreshDecideDirty);
  els.decideEndpoint?.addEventListener('input', refreshDecideDirty);
  els.decideModel?.addEventListener('input', refreshDecideDirty);
  els.decideThreshold?.addEventListener('input', () => {
    state.decideThresholdTouched = true;
    refreshDecideDirty();
  });
  els.decidePerHour?.addEventListener('input', refreshDecideDirty);
  els.decideHourlyEnabled?.addEventListener('change', refreshDecideDirty);
  els.decideKey?.addEventListener('input', () => {
    state.decideKeyTouched = true;
    refreshDecideDirty();
  });
  els.decideSave?.addEventListener('click', saveDecide);
  els.decideTest?.addEventListener('click', testDecide);
  els.saveConfig?.addEventListener('click', saveConfig);
  for (const [key, event] of [['imageEnabled', 'change'], ['imageProvider', 'change'], ['imageModel', 'input'], ['imageHourly', 'input']]) {
    els[key]?.addEventListener(event, imageGenerationChanged);
  }
  document.getElementById('notify-llm-config-reread')?.addEventListener('click', async () => {
    if (state.busy) return;
    await reloadPanel();
    if (state.commonPending) showError(elements().configError, '已重新读取，保存结果仍待核对；不会重复提交。');
    syncSaveConfigEnabled();
  });
  document.getElementById('notify-llm-config-discard')?.addEventListener('click', () => {
    if(state.busy||!state.view?.ready)return;
    if(state.commonPending && state.readEpoch<=state.commonPending.readEpoch){showError(elements().configError,'请先重新读取当前权威设置并核对，再采用服务器内容；不会重复提交。');return;}
    if(!window.confirm('放弃全部共用AI草稿，并载入最近读取的服务器设置？独立卡片草稿保留，不会再次提交待核对的写入。'))return;
    const independent=independentDrafts();
    state.dirty=false;state.commonRevision=null;state.commonBinding=null;state.commonConflict=false;state.commonPending=null;state.modelRoleDraft=null;state.imageGenerationDraft=null;
    knowledgeManager.saved();stickerManager.settingsSaved();
    screen.renderLlmInto(document,elements(),state.view,{busy:false,dirty:false});paintLearningSettings(true);restoreIndependentDrafts(independent);
    hideError(elements().configError);hideError(elements().wakeError);syncSaveConfigEnabled();
  });
  els.providerAdd?.addEventListener('click', () => providerBrowser.openPresets(els.providerAdd));
  providerBrowser.wire();
  els.modelReturn?.addEventListener('click', () => {
    if (state.modelReturnTo === 'analytics') document.getElementById('tab-analytics')?.click();
  });
  const filterMemory = () => {
    state.memoryFilters = {
      group: els.memoryFilterGroup?.value || '',
      kind: els.memoryFilterKind?.value || 'content',
      query: els.memorySearch?.value || '',
    };
    state.memoryPage = 0;
    screen.renderMemoryInto(document, elements(), state.view, state.busy || !state.view?.ready);
  };
  els.memoryFilterGroup?.addEventListener('change', filterMemory);
  els.memoryFilterKind?.addEventListener('change', filterMemory);
  els.memorySearch?.addEventListener('input', filterMemory);
  els.memoryShowAll?.addEventListener('click', () => {
    state.memoryFilters.kind = 'all';
    state.memoryPage = 0;
    screen.renderMemoryInto(document, elements(), state.view, state.busy || !state.view?.ready);
  });
  for (const [control, delta] of [[els.memoryPagePrev, -1], [els.memoryPageNext, 1]]) {
    control?.addEventListener('click', () => {
      if (control.disabled) return;
      state.memoryPage += delta;
      screen.renderMemoryInto(document, elements(), state.view, state.busy || !state.view?.ready);
    });
  }
  els.memoryClear?.addEventListener('click', () => deleteMemory(state.memoryFilters?.group ? Number(state.memoryFilters.group) : null));
  els.stickerFile?.addEventListener('change', () => {
    const file = els.stickerFile.files?.[0];
    if (!file) return;
    hideError(els.stickerError);
    if (String(els.stickerName?.value ?? '').trim()) return;
    if (els.stickerName) els.stickerName.value = stickerNameFromFile(file.name);
  });
  els.stickerAdd?.addEventListener('click', uploadSticker);
  els.personaDefault?.addEventListener('change', () => {
    state.personaBaseline ??= structuredClone(state.view.personas);
    state.personaDraftDefault = els.personaDefault.value || '';
    refreshPersonaDirty();
  });
  els.personaName?.addEventListener('input', () => {
    state.personaBaseline ??= structuredClone(state.view.personas);
    state.personaEditor.open = true;
    refreshPersonaDirty();
  });
  els.personaContent?.addEventListener('input', () => {
    state.personaBaseline ??= structuredClone(state.view.personas);
    state.personaEditor.open = true;
    refreshPersonaDirty();
  });
  els.personaSave?.addEventListener('click', savePersonaEditor);
  els.personaCancel?.addEventListener('click', cancelPersonaEdit);
  els.personaNew?.addEventListener('click', openNewPersona);
  els.personaCopy?.addEventListener('click', openCopyPersona);
  els.personaSaveDefault?.addEventListener('click', saveDefaultPersona);
  els.personaReload?.addEventListener('click', reloadPersonas);
  if (els.picker) {
    if (typeof MutationObserver === 'function') bindDialog(els.picker, closeModelPicker);
    els.picker.addEventListener('click', event => {
      if (event.target === els.picker) closeModelPicker();
    });
    els.pickerCancel?.addEventListener('click', closeModelPicker);
    els.pickerAll?.addEventListener('click', toggleAllPickerModels);
    els.pickerAdd?.addEventListener('click', addPickedModels);
    els.picker.addEventListener('click', event => {
      const target = event.target;
      if (target === els.pickerAdd || target?.closest?.(`#${IDS.pickerAdd}`) === els.pickerAdd) {
        event.preventDefault();
        addPickedModels();
      }
    });
    els.pickerSearch?.addEventListener('input', () => {
      state.picker.query = els.pickerSearch.value;
      renderPicker();
    });
  }
}

  function update(data) {
    if (!document.getElementById(IDS.panel)) return;
    if (sameSharedBinding(state.view,data) && (data?.revision < state.view.revision
      || Number.isSafeInteger(data?.secret_revision) && data.secret_revision < state.view.secretRevision)) return;
    if (state.view?.sharedEdit && !sharedEdit(data)) { unavailable(new Error('共用设置来源未验证，已有草稿保留。')); return; }
    releaseWriterControls();
    state.readEpoch++;
    let heldCommon = commonDraft();
    const heldIndependent = independentDrafts();
    const heldContent = controlDraft([
      ...(state.memeBinding?['memeEditId','memeTerm','memeMeaning','memeHowToReply','memeEnabled','memeScopeAll','memeScopeGroups']:[]),
      ...(state.memeBulkBinding?['memeBulkText']:[]),
      ...(state.knowledgeUploadBinding?['knowledgeTitle','knowledgeScopeAll','knowledgeScopeGroups']:[]),
    ].map(key=>IDS[key]));
    if (state.commonPending && sameSharedBinding(state.commonPending.binding,data) && data?.revision > state.commonPending.revision && llmPatchMatches(state.commonPending.patch, data?.config?.llm)) {
      if(JSON.stringify(heldCommon)===JSON.stringify(state.commonPending.draft)){
        heldCommon=null;state.dirty=false;state.modelRoleDraft=null;state.imageGenerationDraft=null;knowledgeManager.saved();stickerManager.settingsSaved();
      }
      state.commonPending = null;
      state.commonRevision = heldCommon ? data.revision : null;
      state.commonBinding = heldCommon ? sharedBinding(data) : null;
      state.commonConflict = false;
      if (heldCommon) heldCommon.revision = data.revision;
    }
    if (state.editingProvider !== null) collectProviderDom(state.editingProvider);
    providerBrowser.close();
    if (state.picker.open) {
      state.picker.open = false;
      state.picker.token += 1;
      state.picker.selected = new Set();
      renderPicker();
    }
    const previousRoles = currentModelRoles();
    const previousVision = modelRolePlan(state.view?.providers, previousRoles.reply, previousRoles.vision, previousRoles.replyRoutes).vision;
    const previousSecretRevision = state.view?.secretRevision;
    if (state.memoryPending?.committed && sameSharedBinding(state.memoryPending.binding,data)
      && state.view?.memoryCleanupPending && data?.llm?.memory_cleanup_pending === false) state.memoryPending=false;
    state.localSettings = data;
    state.view = llmView(data);
    state.sharedAvailable = Boolean(state.view.sharedEdit);
    state.writer = settingsWriterView(state.writerStatus, typeof window === 'undefined' ? null : window.configData, state.view.sharedEdit);
    if (state.providerVersions && (state.providerVersions.revision !== state.view.revision || state.providerVersions.secretRevision !== state.view.secretRevision || !sameSharedBinding(state.providerVersions,state.view))) state.providerConflict = true;
    if (state.administrators.view && !sameSharedBinding(state.administrators.view,state.view)) {
      state.administrators.stale=true;state.administrators.message='保存节点已变化，填写内容保留；请重新读取授权并核对范围。';
    }
    state.dirty = false;
    state.searchBusy = false;
    state.searchProviderDraft = null;
    state.searchProviderKeys = new Map();
    state.editingSearchProvider = null;
    state._searchActiveId = null;
    state.decideBusy = false;
    state.decideKeyTouched = false;
    state.decideThresholdTouched = false;
    screen.renderLlmInto(document, elements(), state.view, { busy: state.busy, dirty: false });
    paintLearningSettings(true);
    restoreCommonDraft(heldCommon);
    restoreIndependentDrafts(heldIndependent);
    restoreControlDraft(heldContent);
    knowledgeManager.updated();
    refreshModelRoles();
    const roles = currentModelRoles();
    const vision = modelRolePlan(state.view.providers, roles.reply, roles.vision, roles.replyRoutes).vision;
    if (roles.vision !== previousRoles.vision || JSON.stringify(vision) !== JSON.stringify(previousVision)
      || state.view.secretRevision !== previousSecretRevision) clearVisionResult();
    if (state.modelRoleDraft || state.imageGenerationDraft || stickerManager.settingsDirty()) state.dirty = true;
    syncSaveConfigEnabled();
    applyWriterControls();
    publishProvider();
    refreshPersonaDirty();
    refreshIndependentRecovery();
    if (data?.shared_error) unavailable(new Error(data.shared_error));
  }

  function unavailable(error, local) {
    if (!state.view?.ready && local) update({ ...local, shared_edit: null });
    if (local && state.view?.ready) {
      const localView=llmView(local);
      for (const key of ['stickerItems','stickerGallery','participation','kbStats','memeStats']) state.view[key]=localView[key];
      screen.renderStickersInto(document,elements(),state.view.stickerItems,state.busy,state.view);
    }
    state.sharedAvailable=false;
    updateWriterStatus(state.writerStatus);
    state.writer.text=error?.message || '共用设置暂时不可用，已有草稿保留，请重新读取。';
    applyWriterControls();syncSaveConfigEnabled();
  }

  return {
    wire,
    update,
    unavailable,
    status: updateWriterStatus,
    imageCollectionStatus: data => stickerManager.status(data),
    openModelEditor,
    state,
    /// 面板元素在不在（notify.js 只在 QQ 通知页渲染时调用）。
    present: () => Boolean(document.getElementById(IDS.panel)),
  };
}

export function llmPanelView(data) {
  return llmView(data);
}
