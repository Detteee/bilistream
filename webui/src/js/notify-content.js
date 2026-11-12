import { sharedRead, sharedWrite, sharedBinding, sameSharedBinding, sharedOutcomeUnknown } from './notify-shared.js';
import { activateNotifyPage, revealNotifyTarget } from './notify-navigation.js';
import { publishNotifyScope } from './notify-scope-status.js';
import { createLearningDebug } from './notify-learning-debug.js';
import { formatUtc8 } from './notify-state.js';
import { CONTENT_KINDS, CONTENT_STATUS, CONTENT_REASONS, CONTENT_USES, contentAudience, contentTitle, contentExpression,
  sourceScope, contentQuery, currentEntry, entryPublishable, contentRetention, contentCharacterProfile, contentExcerpt, operationKey, receiptMatches, createContentState } from './notify-content-state.js';

export function openContent(detail = {}, doc = document) {
  const EventType = doc.defaultView?.CustomEvent || globalThis.CustomEvent;
  if (EventType) doc.dispatchEvent(new EventType('bilistream:open-content', { detail }));
}

export function createContentManager({ doc = document, read = sharedRead, write = sharedWrite, getView = () => null,
  canWrite = () => false, confirm = text => window.confirm(text) } = {}) {
  const state = createContentState();
  const element = id => doc.getElementById(`notify-content-${id}`);
  const make = (tag, text, className) => { const node = doc.createElement(tag); if (text != null) node.textContent = text; if (className) node.className = className; return node; };
  const button = (label, action, className = 'btn-secondary') => { const node = make('button', label, className); node.type = 'button'; node.addEventListener('click', action); return node; };
  const message = (text, failed = false) => { const node = element('message'); if (node) { node.textContent = text; node.classList.toggle('is-invalid', failed); } };
  const dataOf = async promise => { const result = await promise; if (!result?.success || !result.data) throw new Error(result?.message || '读取未完成'); return result.data; };
  const writable = () => state.writable(canWrite(), getView());
  const debug = createLearningDebug({ doc, read, write, getView, canWrite: () => writable(), confirm });
  const scopeChoices = new Map();
  let preview = null;
  let queryTimer;
  let returnFocusId;
  let listScroll = 0;
  let detailSignature = '';
  let lifecycle = null;
  let navigating = false;

  function publish() {
    const count = [...state.drafts.values()].filter(draft => draft.dirty).length;
    publishNotifyScope({ id:'current-content', label:'当前内容', target:'notify-content-panel',
      state:state.pending ? 'pending' : count ? 'dirty' : 'clean',
      detail:state.pending ? '原操作结果待核对，不会重复提交。' : count ? `${count} 项独立编辑草稿` : '' }, doc);
    const recover = element('recover'); if (recover) recover.hidden = !state.pending;
    const end = element('end-wait'); if (end) end.hidden = !state.pending?.checked;
  }

  function paintScopes() {
    const selector = element('scope'); if (!selector) return;
    for (const row of lifecycle?.scopes || []) if (row.domain) scopeChoices.set(JSON.stringify(row.domain), { domain:row.domain, label:row.label || contentAudience({kind:'community',domain:row.domain}) });
    for (const entry of state.items) if (entry.value.audience?.domain) {
      const domain = entry.value.audience.domain;
      scopeChoices.set(JSON.stringify(domain), { domain, label:contentAudience({kind:'community',domain}) });
    }
    if (state.filters.domain) scopeChoices.set(JSON.stringify(state.filters.domain), {domain:state.filters.domain,label:contentAudience({kind:'community',domain:state.filters.domain})});
    const choices = [['','全部范围'], ['global','相关公共话题'], ...[...scopeChoices].map(([key, value]) => [key, value.label])];
    const signature = JSON.stringify(choices);
    if (selector.dataset.options !== signature) {
      selector.replaceChildren(...choices.map(([value,label]) => { const option = make('option',label); option.value = value; return option; }));
      selector.dataset.options = signature;
    }
    selector.value = state.filters.audience?.kind === 'global' ? 'global' : state.filters.domain ? JSON.stringify(state.filters.domain) : '';
  }

  function paintList() {
    const list = element('list'); if (!list) return;
    const focused = list.contains?.(doc.activeElement) ? doc.activeElement?.id : null;
    list.replaceChildren(...state.items.map(entry => {
      const row = make('div', null, 'notify-content-row');
      const check = make('input'); check.type = 'checkbox'; check.checked = state.selected.has(entry.id);
      check.id = `notify-content-check-${entry.id}`; check.setAttribute('aria-label', `选择 ${contentTitle(entry.value,entry.member_display)}`);
      check.disabled = !writable(); check.addEventListener('change', () => { if (check.checked) state.selected.add(entry.id); else state.selected.delete(entry.id); paintActions(); });
      const open = button('', () => openEntry(entry.id), 'notify-content-open'); open.id = `notify-content-entry-${entry.id}`;
      open.setAttribute('aria-pressed', String(state.selectedId === entry.id));
      open.append(make('strong',contentTitle(entry.value,entry.member_display)), make('span',contentExcerpt(entry.value),'notify-content-excerpt'),
        make('small',`${CONTENT_KINDS[entry.value.kind]} · ${contentAudience(entry.value.audience)} · ${CONTENT_REASONS[entry.qualification?.reason] || '资格待核验'}`));
      row.append(check,open); return row;
    }));
    if (focused) doc.getElementById(focused)?.focus?.({preventScroll:true});
    element('panel')?.setAttribute('aria-busy', String(state.loading));
    if (element('empty')) { element('empty').hidden = state.items.length > 0; element('empty').textContent = state.loading ? '正在查询当前内容…' : !state.loaded ? '尚未读取当前目录。' : '这个范围没有匹配内容。可更换范围或筛选条件。'; }
    if (element('summary')) element('summary').textContent = state.loaded
      ? `${state.stale ? '上次读取 · ' : ''}${state.total} 项当前内容 · 第 ${state.page + 1} 页 · 本页 ${state.items.length} 项${state.stale ? ' · 需要重新读取后再修改' : ''}` : '每次从服务器读取最多 25 项；称呼观察不计入当前内容。';
    if (element('prev')) element('prev').disabled = state.loading || state.page === 0;
    if (element('next')) element('next').disabled = state.loading || !state.next;
    paintScopes(); paintActions(); publish();
  }

  function paintActions() {
    debug.availabilityChanged();
    if (element('selected')) element('selected').textContent = `已选 ${state.selected.size} 项（仅当前页）`;
    if (element('select-page')) { element('select-page').checked = state.items.length > 0 && state.selected.size === state.items.length; element('select-page').disabled = !writable(); }
    for (const name of ['delete','merge','publish']) if (element(name)) element(name).disabled = !writable() || !state.selected.size
      || state.items.some(entry => state.selected.has(entry.id) && entry.value.kind === 'character_profile') || name === 'merge' && state.selected.size < 2
      || name === 'publish' && !state.items.filter(entry => state.selected.has(entry.id)).every(entryPublishable);
    for (const node of element('detail')?.querySelectorAll('[data-content-mutation]') || []) node.disabled = !writable() || !state.detail?.management_binding || node.dataset.conflict === 'true' || node.dataset.blocked==='true';
    for (const node of element('detail')?.querySelectorAll('input, select, textarea') || []) node.disabled=state.busy||Boolean(state.pending);
    if (element('confirm')) element('confirm').disabled = !writable() || !preview;
  }

  function field(label, input) { const holder = make('label', label); holder.append(input); return holder; }
  function sourceNodes(evidence) {
    return (evidence || []).map(source => {
      const row = make('li', null, 'notify-learning-source disclosure-source-card');
      const metadata = make('dl',null,'disclosure-source-meta');
      for(const [label,value] of [['范围',sourceScope(source) || '未记录'],['收录时间',formatUtc8(source.observed_at)],['发生时间',source.occurred_at ? formatUtc8(source.occurred_at) : '未记录']]) {
        const field = make('div'); field.append(make('dt',label),make('dd',value));metadata.append(field);
      }
      row.append(make('strong',source.label || '原来源未记录'),metadata,make('blockquote',source.excerpt || '未保存来源摘录'));
      if (source.url) { try { const url = new URL(source.url); if (['http:','https:'].includes(url.protocol) && !url.username && !url.password) { const link = make('a','打开公开来源'); link.href = url.href; link.target = '_blank'; link.rel = 'noopener noreferrer'; row.append(link); } } catch {} }
      return row;
    });
  }

  function paintDetail(force = false) {
    const host = element('detail'); if (!host) return;
    const detail = state.detail;
    const signature = JSON.stringify([detail,state.selectedId,state.busy,state.stale,state.pending,canWrite()]);
    if (!force && signature === detailSignature) { paintActions(); return; }
    detailSignature = signature; host.hidden = !detail;
    element('browser')?.classList.toggle('has-detail', Boolean(detail));
    if (!detail) { debug.detach('detail'); host.replaceChildren(); return; }
    const entry = detail.entry; const value = entry.value;
    const heading = make('h3',contentTitle(value,detail.member_display || entry.member_display)); heading.tabIndex = -1;
    const back = button('返回目录', closeDetail, 'btn-ghost'); back.id = 'notify-content-back';
    const badges = make('p',`${CONTENT_KINDS[value.kind]} · 修订 ${entry.revision} · ${CONTENT_STATUS[value.status] || '状态待核验'}`,'settings-help-text');
    if (value.kind === 'character_profile') {
      debug.detach('detail');
      const profile = contentCharacterProfile(value);
      const open = button('打开此角色资料',() => {
        revealNotifyTarget('notify-character-panel',{doc});
        const EventType = doc.defaultView?.CustomEvent || globalThis.CustomEvent;
        if (EventType) doc.dispatchEvent(new EventType('bilistream:open-character',{detail:{id:profile?.id || ''}}));
      });
      host.replaceChildren(back,heading,badges,make('p',contentExcerpt(value)),make('p','角色资料的编辑、停用与删除在专用目录中进行；人格和素材关联分别保存。','settings-help-text'),open);
      paintActions(); publish(); return;
    }
    const content = make('div',null,'notify-content-body'); const sample = contentExpression(value);
    if (sample) content.append(make('strong','场景'),make('blockquote',sample.cue),make('strong','回应'),make('blockquote',sample.response));
    else content.append(make('p',value.text));
    const facts = make('dl',null,'notify-content-facts');
    for (const [label,text] of [['用途',value.predicate],['范围',contentAudience(value.audience)],['当前资格',CONTENT_REASONS[detail.qualification?.reason] || '待核验'],
      ['适用语境',value.context || '未指定'],['有效时间',`${value.valid_from ? formatUtc8(value.valid_from) : '未指定开始'} → ${value.expires_at ? formatUtc8(value.expires_at) : '无指定到期时间'}`],
      ['创建 / 更新',`${formatUtc8(entry.created_at)} / ${formatUtc8(entry.updated_at)}`]]) facts.append(make('dt',label),make('dd',text));
    if(value.kind==='member_note')facts.append(make('dt','原记录主题'),make('dd',value.topic || '未指定'));
    const use = make('section'); use.append(make('h4','保留与使用'),make('p',(detail.qualification?.consumers || []).map(name => CONTENT_USES[name] || '专用参考').join('、') || '尚无可用消费者'),
      make('p','可供参考表示具备采用资格；实际使用还取决于问题、授权和上下文预算。','settings-help-text'),make('p',contentRetention(entry,getView()?.memoryKnobs?.fresh_half_days || 14),'settings-help-text'));
    const evidence = make('details',null,'disclosure-panel disclosure-panel--detail');
    const timeline = make('ol',null,'disclosure-timeline'); timeline.append(...sourceNodes(detail.evidence));
    evidence.append(make('summary',`来源与时间（${detail.evidence?.length || 0}）`),timeline.children.length ? timeline : make('p','这条内容没有可读取的来源明细。','settings-help-text'));
    const actions = make('div',null,'notify-content-actions');
    const history = button('查看变化', () => { const EventType = doc.defaultView?.CustomEvent || globalThis.CustomEvent; doc.dispatchEvent(new EventType('bilistream:open-learning-history',{detail:{targetId:entry.id}})); });
    const related = button('打开知识文档', () => revealNotifyTarget('notify-llm-knowledge-title',{doc}));
    actions.append(history,related);
    if (entryPublishable({...entry,qualification:detail.qualification})) actions.append(button('整理为资料', () => publishEntries([entry])));
    host.replaceChildren(back,heading,badges,content,facts,use,evidence,actions);
    const debugInput = debug.mount(detail.debug_batch_id, detail);
    if (debugInput) host.append(debugInput);
    if (detail.merge_candidates?.length) {
      const candidates = make('details',null,'disclosure-panel disclosure-panel--detail');candidates.append(make('summary',`可能相关的事件（${detail.merge_candidates.length}）`),make('p','根据同范围、主体以及来源或发生时间重合列出，不代表是同一事件。先核对，再明确选择是否合并。','settings-help-text'));
      const reasons = {same_subject:'相同主体',shared_source:'共用来源',shared_occurrence:'发生时间重合',occurrence_unknown:'发生时间未完整记录'};
      for(const candidate of detail.merge_candidates.slice(0,8)) {
        if(!currentEntry(candidate.entry)) continue;
        const row = make('section');row.append(button(`${candidate.entry.value.topic} · 修订 ${candidate.entry.revision}`,()=>openEntry(candidate.entry.id),'btn-ghost'),make('p',candidate.entry.value.text),make('p',(candidate.reasons || []).map(reason=>reasons[reason] || '待核对关联').join(' · '),'settings-help-text'));
        if(candidate.shared_occurred_at?.length)row.append(make('p',`共同发生时间：${candidate.shared_occurred_at.map(formatUtc8).join('、')}`,'settings-help-text'));
        const compare = button('比较这两项',()=>prepareTargets('merge',[entry,candidate.entry]));compare.dataset.contentMutation = 'merge';row.append(compare);candidates.append(row);
      }
      host.append(candidates);
    }
    const documents=(getView()?.knowledge || []).filter(document=>`${document.title || ''} ${document.filename || ''}`.toLowerCase().includes(value.topic.toLowerCase())).slice(0,8);
    const relatedDocs=make('details',null,'disclosure-panel disclosure-panel--detail');relatedDocs.append(make('summary',`相关文档（标题匹配 ${documents.length}）`),make('p','文档按原使用规则参与学习比较与回复。学习内容不会自动覆盖人工资料。','settings-help-text'));
    for(const document of documents)relatedDocs.append(button(`${document.title || document.filename} · ${document.source_pack ? '包导入文档' : '人工文档'}`,()=>{revealNotifyTarget('notify-llm-knowledge-title',{doc});doc.dispatchEvent(new CustomEvent('bilistream:open-knowledge-document',{detail:{id:document.id}}));}));
    if(!documents.length)relatedDocs.append(make('p','当前已读文档标题中没有匹配项；这不表示全文没有相关资料。','settings-help-text'));
    host.append(relatedDocs);
    const identities=make('details',null,'disclosure-panel disclosure-panel--detail');identities.append(make('summary','名字与配置身份'),make('p','配置别名用于识别和比较已有内容，不是独立公开事实证据。','settings-help-text'));
    if(Array.isArray(detail.configured_identities)){
      for(const identity of detail.configured_identities.slice(0,8)){
        const row=make('dl',null,'notify-content-facts');
        for(const [label,text] of [['规范名',identity.canonical],['命中的名字',(identity.terms || []).join('、')],['平台身份',Object.entries(identity.platforms || {}).map(([platform,id])=>`${platform} · ${id}`).join('；')],['映射情况',identity.ambiguous?'存在同名候选，不能自动合并':'唯一配置映射']])row.append(make('dt',label),make('dd',text));
        identities.append(row);
      }
      if(!detail.configured_identities.length)identities.append(make('p','这次有界查询没有匹配的配置身份。','settings-help-text'));
    }else identities.append(make('p','配置身份暂不可读取；不能据此判断没有已知别名。','settings-help-text'));
    identities.append(button('在配置管理中查看频道',()=>doc.getElementById('tab-manage')?.click(),'btn-ghost'));host.append(identities);
    if (detail.retired) host.append(make('p','此条目有删除记录；独立新证据须重新核对后才能恢复使用。','settings-help-text'));
    if (!detail.management_binding) host.append(make('p','原范围的管理权限暂不可用。当前内容可查阅，重新读取后再修改。','settings-help-text'));
    else if (!['admin_rule','character_association'].includes(value.kind)) {
      const draft = state.draft(detail); const conflict = !state.draftCurrent(draft,detail);
      const editor = make('details',null,'disclosure-panel disclosure-panel--editor'); editor.open = draft.dirty; editor.append(make('summary',sample ? '审查表达样本' : '编辑当前内容 / 停用'));
      if (!sample) {
        for (const [key,label,rows] of [['text','当前内容',5],['context','适用语境',2]]) {
          const input = make('textarea'); input.rows = rows; input.value = draft[key]; input.id = `notify-content-edit-${key}`;
          input.addEventListener('input', () => { if(state.busy||state.pending)return;draft[key] = input.value; draft.dirty = true; publish(); }); editor.append(field(label,input));
        }
        const status = make('select'); status.id = 'notify-content-edit-status';
        for (const [key,label] of Object.entries(CONTENT_STATUS)) { if (key === 'retracted' || key === 'public_source' && value.status !== key) continue; const option = make('option',label); option.value = key; status.append(option); }
        status.value = draft.status; status.addEventListener('change', () => { if(state.busy||state.pending)return;draft.status = status.value; draft.dirty = true; publish(); }); editor.append(field('内容状态',status));
        const times=make('details',null,'disclosure-panel disclosure-panel--editor');times.append(make('summary','有效时间（UTC，可留空）'));
        for(const [key,label] of [['valid_from','开始时间'],['expires_at','到期时间']]){
          const input=make('input');input.type='datetime-local';const date=new Date(draft[key]*1000);input.value=draft[key]==null||!Number.isFinite(date.getTime())?'':date.toISOString().slice(0,16);
          input.addEventListener('input',()=>{if(state.busy||state.pending)return;draft[key]=input.value?Math.floor(Date.parse(`${input.value}:00Z`)/1000):null;draft.dirty=true;publish();});times.append(field(label,input));
        }
        editor.append(times);
      }
      const save = button(sample ? '批准此样本' : '保存当前修订', () => saveEntry(draft,sample ? 'user_confirmed' : null), 'btn-primary');
      save.id = 'notify-content-save'; save.dataset.contentMutation = 'edit'; save.dataset.conflict = String(conflict);
      save.dataset.blocked=String(Boolean(sample&&['user_confirmed','retracted'].includes(value.status)));
      const disable = button(sample ? '拒绝 / 停用' : '停用当前内容', () => saveEntry(draft,'disabled'), 'btn-secondary'); disable.dataset.contentMutation = 'disable'; disable.dataset.conflict = String(conflict);
      disable.dataset.blocked=String(['disabled','retracted'].includes(value.status));
      const discard = button('放弃此草稿，载入刚读取的内容', () => { if (!state.busy&&!state.pending&&confirm('放弃此条目未保存的编辑？')) { state.drafts.delete(entry.id); paintDetail(true); publish(); } }, 'btn-ghost');
      editor.append(make('p',conflict ? `原草稿基于修订 ${draft.expected_revision}，当前修订或保存范围已变化；草稿保留。` : `基于当前修订 ${draft.expected_revision}；只保存这一项。`,'settings-help-text'),save,disable,discard);
      host.append(editor);
    } else host.append(make('p','管理员约束与角色关联使用各自的专用编辑器。','settings-help-text'),button('打开专用设置', () => revealNotifyTarget(value.kind === 'admin_rule' ? 'notify-learning-admin-panel' : 'notify-character-panel',{doc})));
    const more = make('details',null,'disclosure-panel disclosure-panel--editor'); const remove = button('删除当前内容', () => prepareTargets('delete',[entry]),'btn-ghost btn-danger'); remove.dataset.contentMutation = 'delete';
    more.append(make('summary','更多管理操作'),make('p','删除后停止采用，并保留阻止旧任务或同源恢复的必要凭据。清理变更记录是另一项操作。','settings-help-text'),remove); host.append(more);
    paintActions(); publish();
  }

  async function refresh(page = 0) {
    if (state.busy) return;
    debug.invalidate();
    clearTimeout(queryTimer);
    let query; try { query = contentQuery(state.filters,page ? state.cursors[page] : null); } catch (error) { message(error.message,true); return; }
    const request = ++state.readVersion; state.loading = true; message(''); paintList();
    try {
      if (!lifecycle) lifecycle = await dataOf(read('learning_lifecycle'));
      if (!lifecycle.active) { message('知识管理等待三节点升级完成并启用。现有内容和草稿保留。'); if (element('activate')) { element('activate').hidden = !lifecycle.all_members_ready; element('activate').disabled = !canWrite(); } return; }
      const response = await read('learning_catalogue',query,page ? state.binding : null);
      if (request !== state.readVersion) return;
      if (!response?.success) throw new Error(response?.message || '目录读取未完成');
      state.receive(response.data,page,response);
      lifecycle.scopes = response.data.scopes || [];
      if (element('activate')) element('activate').hidden = true;
    } catch (error) { if (request === state.readVersion) { state.stale = state.loaded; message(error.status === 409 ? '内容或保存范围已变化，请从第一页重新读取；编辑草稿仍保留。' : error.message,true); } }
    finally { if (request === state.readVersion) { state.loading = false; paintList(); paintDetail(); await debug.refreshOpened(); } }
  }

  async function openEntry(id) {
    if (!id || state.busy) return;
    debug.detach('detail');
    returnFocusId = `notify-content-entry-${id}`; listScroll = element('list')?.scrollTop || 0;
    state.selectedId = id; state.detail = null; const version = ++state.detailVersion; paintDetail(); message('正在读取当前内容…');
    try {
      const detail = await dataOf(read('learning_entry',{id},state.binding));
      if (version !== state.detailVersion || state.selectedId !== id) return;
      if (!currentEntry(detail.entry)) throw new Error('条目详情不完整，不能修改。');
      state.detail = detail; state.epoch = detail.operation_epoch; state.binding = sharedBinding(detail); message(''); paintList(); paintDetail();
      element('detail')?.querySelector('h3')?.focus?.({preventScroll:true});
    } catch (error) { if (version === state.detailVersion) message(error.status === 404 ? '此条目已删除或不可读；不会从旧变更恢复正文。' : error.message,true); }
  }

  function closeDetail() {
    debug.detach('detail');
    state.detailVersion++; state.selectedId = null; state.detail = null; paintDetail(); paintList();
    if (element('list')) element('list').scrollTop = listScroll;
    (doc.getElementById(returnFocusId)||element('query'))?.focus?.({preventScroll:true});
  }

  async function saveEntry(draft,status = null) {
    if (!writable() || !state.draftCurrent(draft,state.detail)) return;
    const value = state.detail.entry.value; const nextStatus = status || draft.status;
    if (nextStatus === 'public_source' && (value.text !== draft.text || value.context !== draft.context)) { message('修改正文或语境后，请选择与当前依据相符的状态。',true); return; }
    if(!status && ([draft.valid_from,draft.expires_at].some(value=>value!=null&&(!Number.isSafeInteger(value)||value<0)) || draft.valid_from!=null&&draft.expires_at!=null&&draft.valid_from>=draft.expires_at)){message('有效时间需可读取，开始时间应早于到期时间。',true);return;}
    if (status === 'disabled' && !confirm('停用此项内容？正文与来源保留，助手不再采用。')) return;
    const operation = operationKey(draft.epoch);
    const payload = { id:draft.id, binding:draft.management_binding, operation, expected_revision:draft.expected_revision,
      text:status ? value.text : draft.text, context:status ? value.context : draft.context, status:nextStatus,
      valid_from:status ? value.valid_from : draft.valid_from, expires_at:status ? value.expires_at : draft.expires_at };
    await commit('learning_entry_edit',payload,operation,draft.binding,[draft.id],!status||!draft.dirty);
  }

  async function commit(action,payload,operation,binding,ids,clearDrafts=true) {
    if (!writable()) return;
    state.busy = true; message('正在提交…'); paintActions();
    try {
      const result = await dataOf(write(action,payload,binding));
      if (!receiptMatches(result.receipt,operation)) throw new Error('提交响应缺少原操作回执，结果需要核对。');
      if(clearDrafts)for (const id of ids) state.drafts.delete(id);
      preview = null; if (element('confirmation')) element('confirmation').hidden = true;
      message(action === 'learning_entry_delete' ? `已删除所选 ${ids.length} 项。其他内容按依赖资格保留。` : '当前内容已保存。');
      state.busy = false;
      await refresh(); if (state.selectedId && action !== 'learning_entry_delete') await openEntry(state.selectedId); else closeDetail();
    } catch (error) {
      if (sharedOutcomeUnknown(error)) state.pending = { action,payload,operation,binding,ids,clearDrafts,committed:error?.body?.data?.outcome === 'committed',checked:false };
      state.stale = true; message(state.pending ? '结果待核对，请读取原操作回执；不会重复提交。' : error.status === 409 ? '版本或原范围已变化；草稿保留，请重新读取核对。' : error.message,true);
    } finally { state.busy = false; paintActions(); publish(); }
  }

  async function recover() {
    const pending = state.pending; if (!pending || state.busy) return;
    state.busy = true;
    try {
      const receipt = await dataOf(read('learning_operation',pending.operation,pending.binding));
      if (!receiptMatches(receipt,pending.operation)) throw new Error('原回执未核对成功。');
      state.pending = null; if(pending.clearDrafts)for (const id of pending.ids) state.drafts.delete(id);
      state.busy = false; await refresh(); if (state.selectedId) await openEntry(state.selectedId);
      message('已通过原操作回执核对保存结果。副本同步请查看节点状态。');
    } catch (error) { pending.checked = true; message(`原操作结果尚未确认：${error.message}。草稿保留，没有再次提交。`,true); }
    finally { state.busy = false; paintActions(); publish(); }
  }

  async function prepareTargets(kind, entries = state.items.filter(entry => state.selected.has(entry.id))) {
    if (!writable() || !entries.length) return;
    if (entries.some(entry => entry.value.kind === 'character_profile')) { message('请在角色资料目录中管理角色资料。',true); return; }
    const binding = state.binding; state.busy = true; paintActions(); message('正在读取精确范围及影响…');
    try {
      const details = [];
      for (const entry of entries) {
        const detail = await dataOf(read('learning_entry',{id:entry.id},binding));
        if (detail.entry.revision !== entry.revision) throw new Error('所选内容已有新修订，请重新读取。'); details.push(detail);
      }
      const scope = details[0].management_binding;
      if (!scope || details.some(detail => JSON.stringify(detail.management_binding) !== JSON.stringify(scope))) throw new Error('所选内容属于不同保存范围，请分范围管理。');
      if (kind === 'merge' && (details.length < 2 || details.some(detail => detail.entry.value.kind !== details[0].entry.value.kind || JSON.stringify(detail.entry.value.audience) !== JSON.stringify(details[0].entry.value.audience) || ['style','admin_rule','character_association'].includes(detail.entry.value.kind)))) throw new Error('请选择同类型、同范围的事件或内容；表达样本和专用规则不参与合并。');
      const targets = entries.map(entry => ({id:entry.id,expected_revision:entry.revision}));
      const impact = await dataOf(read('learning_delete_preview',{targets},binding));
      preview = {kind,details,binding,scope,impact,operation:operationKey(impact.operation_epoch)};
      paintPreview(); message('已读取影响，确认后仅提交所选对象。');
    } catch (error) { message(error.message,true); }
    finally { state.busy = false; paintActions(); }
  }

  function paintPreview() {
    const host = element('confirmation'); if (!host || !preview) return;
    host.hidden = false; const {details,impact,kind} = preview;
    const description = make('p',`选中 ${details.length} 项 · 依赖条目 ${impact.dependents.length} 项 · 相关资料段 ${impact.document_blocks.length} 段 · 仅共享来源且保留 ${impact.shared_source_preserved} 项`);
    host.replaceChildren(make('h3',kind === 'merge' ? '比较并合并所选内容' : '删除影响预览'),description);
    const list = make('div',null,'notify-content-comparison');
    for (const detail of details) list.append(make('h4',`${detail.entry.value.topic} · 修订 ${detail.entry.revision}`),make('p',detail.entry.value.text),make('p',detail.entry.value.context,'settings-help-text'));
    host.append(list);
    if (kind === 'merge') {
      const target = make('select'); target.id = 'notify-content-merge-target';
      target.append(make('option','请选择保留的条目')); target.firstElementChild.value = '';
      for (const detail of details) { const option = make('option',`${detail.entry.value.topic} · ${formatUtc8(detail.entry.created_at)}`); option.value = detail.entry.id; target.append(option); }
      const text = make('textarea'); text.id = 'notify-content-merge-text'; text.rows = 5;
      const context = make('textarea'); context.id = 'notify-content-merge-context'; context.rows = 2;
      target.addEventListener('change', () => { const entry = details.find(detail => detail.entry.id === target.value)?.entry; if (entry) { text.value = entry.value.text; context.value = entry.value.context; } });
      host.append(field('保留对象',target),field('合并后的正文（核对主体、否定与时间）',text),field('适用语境',context));
      const sources = make('fieldset'); sources.append(make('legend','保留的来源'));
      const seen = new Set();
      for (const detail of details) for (const source of detail.evidence || []) { if (seen.has(source.id)) continue; seen.add(source.id); const check = make('input'); check.type = 'checkbox'; check.checked = true; check.value = source.id; check.dataset.mergeEvidence = ''; sources.append(field(source.excerpt || source.label || '来源',check)); }
      host.append(sources,make('p','仅人工确认后合并。保留对象形成新修订，其他所选对象退役；不会依据相似文本自动合并。','settings-help-text'));
    }
    const submit = button(kind === 'merge' ? '确认合并并保存新修订' : '确认删除所选内容', submitPreview, kind === 'merge' ? 'btn-primary' : 'btn-secondary btn-danger'); submit.id = 'notify-content-confirm';
    host.append(submit,button('取消', () => {preview = null; host.hidden = true;},'btn-ghost')); host.scrollIntoView?.({block:'nearest'});
  }

  async function submitPreview() {
    if (!writable() || !preview) return;
    const {details,binding,scope,impact,operation,kind} = preview;
    let request = {operation,targets:impact.targets,impact_digest:impact.impact_digest};
    if (kind === 'merge') {
      const id = element('merge-target').value; const target = impact.targets.find(item => item.id === id);
      const text = element('merge-text').value.trim(); const evidence_ids = [...element('confirmation').querySelectorAll('[data-merge-evidence]:checked')].map(node => node.value);
      if (!target || !text || !evidence_ids.length) { message('请选择保留对象、正文和有效来源。',true); return; }
      request = {operation,target,donors:impact.targets.filter(item => item.id !== id),impact_digest:impact.impact_digest,text,context:element('merge-context').value,evidence_ids};
    }
    await commit(kind === 'merge' ? 'learning_entry_merge' : 'learning_entry_delete',{binding:scope,request},operation,binding,details.map(detail => detail.entry.id));
  }

  function publishEntries(entries = state.items.filter(entry => state.selected.has(entry.id))) {
    const EventType = doc.defaultView?.CustomEvent || globalThis.CustomEvent;
    if (entries.length && EventType) doc.dispatchEvent(new EventType('bilistream:prepare-publication',{detail:{entries:entries.map(entry => ({id:entry.id,revision:entry.revision})),binding:state.binding}}));
  }

  function changeFilters() {
    const scope = element('scope')?.value;
    state.filters = {q:element('query')?.value || '',kind:element('kind')?.value || '',status:element('status')?.value || '',
      ...(scope === 'global' ? {audience:{kind:'global'}} : scopeChoices.has(scope) ? {domain:scopeChoices.get(scope).domain} : {})};
    state.cursors = [null]; state.selected.clear(); state.readVersion++; state.detailVersion++; preview = null;
    if (element('confirmation')) element('confirmation').hidden = true;
    clearTimeout(queryTimer); queryTimer = setTimeout(() => refresh(),250); paintActions();
  }

  function wire() {
    if(!element('panel')) return;
    for (const name of ['query','scope','kind','status']) element(name)?.addEventListener(name === 'query' ? 'input' : 'change',changeFilters);
    element('refresh')?.addEventListener('click',() => { lifecycle = null; refresh(); });
    element('prev')?.addEventListener('click',() => refresh(state.page - 1)); element('next')?.addEventListener('click',() => refresh(state.page + 1));
    element('select-page')?.addEventListener('change',() => { state.selected = new Set(element('select-page').checked ? state.items.map(entry => entry.id) : []); paintList(); });
    element('delete')?.addEventListener('click',() => prepareTargets('delete')); element('merge')?.addEventListener('click',() => prepareTargets('merge'));
    element('publish')?.addEventListener('click',() => publishEntries()); element('recover')?.addEventListener('click',recover);
    element('end-wait')?.addEventListener('click',() => { if (state.pending?.checked && confirm('结束原操作等待？结果仍未证明，草稿保留；不会再次提交。')) { for(const id of state.pending.ids){const draft=state.drafts.get(id);if(draft)draft.needsBaseline=true;} state.pending = null; state.stale = true; publish(); paintActions(); message('已结束等待。请重新读取当前对象并明确比较草稿。'); } });
    element('activate')?.addEventListener('click',async () => { if (!lifecycle?.all_members_ready || !canWrite() || !confirm('全部成员已支持新格式，启用知识管理？启用后旧二进制不能接管新格式。')) return; try { await write('learning_activate',{},sharedBinding(getView())); lifecycle = null; await refresh(); } catch (error) { message(error.message,true); } });
    doc.addEventListener('bilistream:open-content',async event => {
      const detail = event.detail || {}; state.detailVersion++; state.readVersion++;
      state.filters = { q:detail.query || '',kind:detail.kind || '',status:detail.status || '',...(detail.domain ? {domain:structuredClone(detail.domain)} : {}) };
      for (const [name,key] of [['query','q'],['kind','kind'],['status','status']]) if (element(name)) element(name).value = state.filters[key];
      navigating = true;activateNotifyPage('assistants/memory',{doc,returnTo:true});navigating = false;paintScopes();
      await refresh(); if (detail.id) await openEntry(detail.id);
    });
    doc.addEventListener('bilistream:notify-page-change',event => { if (event.detail?.page === 'assistants/memory' && !state.loaded && !state.loading && !navigating) refresh(); else if (event.detail?.page !== 'assistants/memory') { clearTimeout(queryTimer); state.detailVersion++; debug.invalidate(); } });
    paintList(); paintDetail();
  }
  return {state,wire,refresh,openEntry,close:closeDetail,prepareTargets,recover,availabilityChanged:paintActions};
}
