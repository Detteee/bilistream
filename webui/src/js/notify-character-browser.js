import { sharedBinding, sameSharedBinding, sharedOutcomeUnknown } from './notify-shared.js';
import { operationKey, receiptMatches } from './notify-content-state.js';
import { publishNotifyScope } from './notify-scope-status.js';
import { characterStatus, characterUrl, emptyCharacterProfile, validateCharacterProfile, renderCharacterProfileForm } from './notify-character-profile.js';

export function characterIntentCurrent(intent, target) {
  return Boolean(intent && target && intent.targetKey === target.targetKey && intent.draftVersion === target.draftVersion
    && sameSharedBinding(intent.binding,target.binding));
}

export function createCharacterBrowser({doc,getView,getPublication=()=>null,canWrite,read,write,currentTarget,choose,profileChanged}) {
  const element = id => doc.getElementById(`notify-character-${id}`);
  const make = (tag,text,className) => { const node = doc.createElement(tag); if (text != null) node.textContent = text; if (className) node.className = className; return node; };
  const button = (text,action,kind='btn-secondary') => { const node = make('button',text,kind); node.type = 'button'; node.addEventListener('click',action); return node; };
  const message = text => { if (element('browser-message')) element('browser-message').textContent = text; };
  const state = {open:false,items:[],total:null,page:0,cursors:[null],next:null,query:'',status:'usable',binding:null,epoch:0,initialized:false,
    loading:false,busy:false,readVersion:0,detailVersion:0,selectedId:null,detail:null,intent:null,drafts:new Map(),editing:null,pending:null,confirmation:null,
    publication:null,publicationBinding:null};
  let opener = null;
  let queryTimer;
  let observedBinding = null;
  let publicationSnapshot = null;
  const publicationPending = () => state.publication === 'pending' && sameSharedBinding(state.publicationBinding,getView());
  const writable = binding => canWrite() && sameSharedBinding(binding,getView()) && !state.busy && !state.pending && !publicationPending();
  const draft = () => state.drafts.get(state.editing);
  const validDraft = item => Boolean(item && writable(item.binding) && !item.conflict && state.initialized);
  const dataOf = async promise => { const result = await promise; if (!result?.data) throw new Error('角色资料响应不完整。'); return result.data; };

  function receivePublication(value) {
    if (!sameSharedBinding(value,getView()) || !['current','pending'].includes(value?.publication)) return;
    state.publication = value.publication; state.publicationBinding = sharedBinding(value);
  }

  function availabilityChanged() {
    const current = sharedBinding(getView());
    if (observedBinding && !sameSharedBinding(observedBinding,current)) {
      state.readVersion++; state.detailVersion++; state.loading = false; state.intent = null; state.confirmation = null;
      if (state.open) message('保存节点已变化；草稿保留，请重新读取目录和资料。');
    }
    observedBinding = current;
    const snapshot = getPublication();
    if (snapshot !== publicationSnapshot) { publicationSnapshot = snapshot; receivePublication(snapshot); }
    if (element('publication')) element('publication').hidden = !publicationPending();
    if (element('choose')) {
      element('choose').hidden = !state.intent;
      element('choose').disabled = state.loading || !state.detail?.usable || !writable(state.intent?.binding) || !sameSharedBinding(state.detail,state.intent?.binding)
        || !characterIntentCurrent(state.intent,currentTarget(state.intent.rowKey));
      element('choose').textContent = state.intent?.type === 'asset' ? '添加到图中人物' : '选择为此人格角色';
    }
    if (element('new')) element('new').disabled = !state.initialized || !writable(state.binding);
    if (element('initialize')) element('initialize').hidden = state.initialized;
    if (element('profile-save')) element('profile-save').disabled = !validDraft(draft());
    for (const node of element('profile-form')?.querySelectorAll('input,textarea,select,button') || []) node.disabled = !validDraft(draft()) || node.dataset.limit === 'true';
    for (const node of element('detail-actions')?.querySelectorAll('button') || []) node.disabled = !state.initialized || !writable(state.detail);
    if (element('recover')) { element('recover').hidden = !state.pending; element('recover').disabled = state.busy; }
    if (element('profile-end-wait')) element('profile-end-wait').hidden = !state.pending?.checked;
    if (element('confirmation')) element('confirmation').hidden = !state.confirmation;
    for (const node of element('confirmation')?.querySelectorAll('[data-character-confirm]') || []) node.disabled = !writable(state.confirmation?.binding);
    publishNotifyScope({id:'character-profiles',label:'角色资料',target:'notify-character-panel',state:state.pending || publicationPending() ? 'pending' : [...state.drafts.values()].some(item => item.dirty) ? 'dirty' : 'clean',
      detail:state.pending ? '请核对原资料操作回执。' : publicationPending() ? '角色资料仍待发布；可继续浏览，重新读取资料后再修改。' : ''},doc);
  }

  function paintList() {
    if (!element('list')) return;
    element('list').replaceChildren(...state.items.map(item => {
      const row = button('',() => openDetail(item.id),'notify-character-list-row'); row.dataset.characterId = item.id;
      row.setAttribute('aria-pressed',String(state.selectedId === item.id));
      const aliases = item.aliases.slice(0,2).join(' / ');
      row.append(make('strong',item.name),make('span',aliases ? `${aliases}${item.alias_count > 2 ? ` · 另 ${item.alias_count - 2} 个别名` : ''}` : item.id),
        make('small',`${characterStatus(item)} · ${item.source_count} 项来源 · ${item.variant_count} 个外观版本`)); return row;
    }));
    element('directory-summary').textContent = state.total == null ? '正在读取角色目录…' : `${state.total} 条匹配资料 · 第 ${state.page + 1} 页 · 本页 ${state.items.length} 条`;
    element('empty').hidden = state.items.length > 0;
    element('empty').textContent = state.loading ? '正在查找…' : state.total === 0 ? '没有匹配的角色资料。可更换关键词或查看其他状态。' : '目录暂不可读取，请重试。';
    element('prev').disabled = state.loading || state.page === 0;
    element('next').disabled = state.loading || !state.next;
    element('browser').setAttribute('aria-busy',String(state.loading));
    availabilityChanged();
  }

  async function refresh(page=0) {
    clearTimeout(queryTimer);
    const version = ++state.readVersion; state.detailVersion++; state.loading = true; state.confirmation = null;
    const authority = sharedBinding(getView());
    const query = {query:state.query.trim(),status:state.status,limit:25};
    if (page) query.cursor = state.cursors[page];
    message(''); paintList();
    try {
      const data = await dataOf(read('character_catalogue',query,page ? state.binding : null));
      if (!state.open || version !== state.readVersion || authority && !sameSharedBinding(authority,getView())) return;
      if (!Array.isArray(data.items) || data.items.length > 50 || !Number.isSafeInteger(data.total)) throw new Error('目录响应不完整，请重新读取。');
      state.items = data.items; state.total = data.total; state.page = page; state.next = data.next_cursor || null;
      state.cursors[page+1] = state.next; state.cursors.length = page+2; state.binding = sharedBinding(data);
      state.epoch = data.operation_epoch; state.initialized = data.initialized === true;
      if (element('browse-count')) element('browse-count').textContent = state.query || state.status !== 'usable' ? '' : ` · ${data.total}`;
    } catch (error) { if (version === state.readVersion) message(error.status === 409 ? '目录或保存节点已变化，请从第一页重新读取。草稿保留。' : error.message); }
    finally { if (version === state.readVersion) { state.loading = false; paintList(); } }
  }

  function link(source) {
    const url = characterUrl(source);
    if (!url) return make('span',source);
    const anchor = make('a',source); anchor.href = url; anchor.target = '_blank'; anchor.rel = 'noopener noreferrer'; return anchor;
  }

  function paintDetail() {
    const host = element('detail-body'); host.replaceChildren();
    element('detail').hidden = !state.selectedId;
    element('browser').dataset.detail = String(Boolean(state.selectedId));
    element('profile-editor').hidden = !state.editing;
    element('detail-actions').replaceChildren();
    if (!state.detail) { if (state.selectedId && state.selectedId !== '__new') host.append(make('p','资料正在读取，或暂不可读取。')); availabilityChanged(); return; }
    const detail = state.detail; const profile = detail.profile;
    const title = make('h3',profile.name); title.tabIndex = -1;
    host.append(title,make('p',`${profile.id} · ${characterStatus(detail)}${detail.initialized ? ` · 修订 ${detail.revision}` : ' · 内置资料，只读'}`,'settings-help-text'),
      make('p',profile.description,'notify-character-description'));
    if (profile.aliases.length) host.append(make('p',`别名：${profile.aliases.join(' / ')}`));
    if (profile.context_aliases.length) host.append(make('p',`需要角色语境：${profile.context_aliases.join(' / ')}`));
    const sources = make('details',null,'disclosure-panel disclosure-panel--detail'); sources.append(make('summary',`来源与版本 · ${profile.sources.length}`));
    const sourceList = make('ol',null,'disclosure-timeline');
    profile.sources.forEach((source,index) => {
      const block = make('li',null,'notify-character-source disclosure-source-card'); const url = characterUrl(source.url);
      block.append(make('strong',`来源 ${index + 1}${url ? ` · ${new URL(url).hostname}` : ''}`),link(source.url),make('p',source.version || '版本说明未填写'),make('small',`来源 ID：${source.id}`)); sourceList.append(block);
    });
    sources.append(sourceList.children.length ? sourceList : make('p','尚未填写来源。','settings-help-text'));
    host.append(sources);
    const variants = make('details',null,'disclosure-panel disclosure-panel--detail'); variants.append(make('summary',`外观版本 · ${profile.variants.length}`));
    const comparisons = make('div',null,'disclosure-variants');
    for (const variant of profile.variants) {
      const block = make('section',null,'notify-character-source disclosure-variant-card');
      block.append(make('h4',variant.name),make('span',variant.reference ? '含参考图链接' : '文字资料','disclosure-variant-status'),make('p',variant.description,'notify-character-description'));
      if (variant.source_ids.length) block.append(make('p',`来源：${variant.source_ids.join(' / ')}`));
      if (variant.reference) block.append(link(variant.reference.url),make('code',`SHA256 ${variant.reference.sha256}`)); comparisons.append(block);
    }
    variants.append(comparisons.children.length ? comparisons : make('p','尚未填写外观版本。','settings-help-text'));
    variants.append(button('编辑外观描述与参考图',()=>{close();doc.dispatchEvent?.(new CustomEvent('bilistream:open-plugin',{detail:{purpose:'design',character_id:profile.id}}));},'btn-ghost'));
    host.append(variants);
    if (detail.status !== 'retracted') {
      element('detail-actions').append(button('编辑此资料',() => editProfile(detail)),
        button(detail.status === 'disabled' ? '启用此资料' : '停用此资料',() => detail.status === 'disabled' ? enableProfile(detail) : prepareImpact('disable',detail)),
        button('删除此资料',() => prepareImpact('delete',detail),'btn-ghost btn-danger'));
    }
    availabilityChanged();
  }

  async function openDetail(id) {
    state.selectedId = id; state.detail = null; state.editing = null; state.confirmation = null;
    const version = ++state.detailVersion; const authority = sharedBinding(getView());
    paintList(); paintDetail(); message('');
    try {
      const detail = await dataOf(read('character_detail',{id},state.binding));
      if (!state.open || version !== state.detailVersion || id !== state.selectedId || authority && !sameSharedBinding(authority,getView())) return;
      if (!detail.profile || detail.profile.id !== id) throw new Error('角色详情不完整。');
      state.detail = detail; receivePublication(detail);
      const held = state.drafts.get(id); if (held) held.conflict = held.revision !== detail.revision || !sameSharedBinding(held.binding,detail);
      paintDetail(); element('detail-body')?.querySelector('h3')?.focus?.({preventScroll:true});
    } catch (error) { if (version === state.detailVersion) message(error.status === 404 ? '该角色资料不存在；已有角色 ID 与草稿仍保留，可更换角色或停用关联。' : error.message); }
  }

  function paintEditor() {
    const item = draft(); element('profile-editor').hidden = !item;
    if (!item) return;
    element('profile-baseline').textContent = item.conflict ? `原草稿基于修订 ${item.revision}；当前修订或保存节点已变化，请核对后放弃草稿重读。`
      : item.revision ? `编辑修订 ${item.revision}；只保存此角色资料，关联保持原角色 ID。` : '新增角色资料；保存后可在关联中明确选择。';
    renderCharacterProfileForm({doc,host:element('profile-form'),draft:item,changed:() => { item.dirty = true; message('资料有未保存的编辑。'); availabilityChanged(); }});
    availabilityChanged();
  }

  function editProfile(detail) {
    if (!writable(detail) || !state.initialized) return;
    const id = detail.profile.id; state.editing = id;
    if (!state.drafts.has(id)) state.drafts.set(id,{profile:structuredClone(detail.profile),revision:detail.revision,binding:sharedBinding(detail),epoch:detail.operation_epoch || state.epoch,
      enabled:detail.status !== 'disabled',dirty:false,conflict:false});
    paintEditor(); element('profile-form')?.querySelector('input:not([readonly])')?.focus?.();
  }

  function newProfile() {
    if (!writable(state.binding) || !state.initialized) return;
    state.selectedId = '__new'; state.detail = null; state.editing = '__new'; state.detailVersion++; state.confirmation = null;
    if (!state.drafts.has('__new')) state.drafts.set('__new',{profile:emptyCharacterProfile(),revision:0,binding:state.binding,epoch:state.epoch,enabled:true,dirty:true,conflict:false});
    paintDetail(); paintEditor(); element('profile-form')?.querySelector('input')?.focus?.();
  }

  async function saveProfile() {
    const item = draft(); if (!validDraft(item)) return;
    try {
      const profile = structuredClone(validateCharacterProfile(item.profile)); const operation = operationKey(item.epoch);
      await commit('character_profile_save',{profile,expected_revision:item.revision,enabled:item.enabled,operation},item.binding,state.editing,profile.id);
    } catch (error) { message(error.message); }
  }

  async function enableProfile(detail) {
    if (!writable(detail) || !window.confirm(`启用「${detail.profile.name}」资料？已有启用的关联将可再次采用。`)) return;
    const operation = operationKey(detail.operation_epoch || state.epoch);
    await commit('character_profile_save',{profile:detail.profile,expected_revision:detail.revision,enabled:true,operation},sharedBinding(detail),null,detail.profile.id);
  }

  async function prepareImpact(kind,detail) {
    if (!writable(detail)) return;
    const version = state.detailVersion; state.busy = true; availabilityChanged(); message('正在读取实际关联影响…');
    try {
      const impact = await dataOf(read('character_profile_delete_preview',{id:detail.profile.id,expected_revision:detail.revision},sharedBinding(detail)));
      if (!state.open || version !== state.detailVersion || !sameSharedBinding(detail,getView())) return;
      state.confirmation = {kind,detail,impact,binding:sharedBinding(detail)};
      const host = element('confirmation'); host.replaceChildren(make('h3',`${kind === 'delete' ? '删除' : '停用'}「${detail.profile.name}」`),
        make('p',`影响 ${impact.references.length} 条现存关联。关联保留原角色 ID，资料不可用时可换角、停用或移除人物。`));
      const list = make('ul');
      for (const row of impact.references) {
        const association = row.association;
        list.append(make('li',`${association.type === 'persona' ? `人格 ${association.persona_id}` : `素材 ${association.sha256}`} · 关联修订 ${row.revision} · ${characterStatus({...row,usable:row.status === 'user_confirmed'})}`));
      }
      host.append(list);
      const confirm = button(kind === 'delete' ? '确认删除此资料' : '确认停用此资料',submitImpact,'btn-secondary btn-danger'); confirm.dataset.characterConfirm = '';
      host.append(confirm,button('取消',() => { state.confirmation = null; availabilityChanged(); },'btn-ghost')); message('');
    } catch (error) { if (version === state.detailVersion) message(error.message); }
    finally { state.busy = false; availabilityChanged(); }
  }

  async function submitImpact() {
    const held = state.confirmation; if (!held || !writable(held.binding)) return;
    const {detail,impact,binding,kind} = held; const operation = operationKey(detail.operation_epoch || state.epoch);
    const payload = kind === 'delete' ? {id:detail.profile.id,expected_revision:detail.revision,impact_hash:impact.impact_hash,operation}
      : {profile:detail.profile,expected_revision:detail.revision,enabled:false,impact_hash:impact.impact_hash,operation};
    await commit(kind === 'delete' ? 'character_profile_delete' : 'character_profile_save',payload,binding,null,detail.profile.id);
  }

  async function initializePreview() {
    const version = ++state.detailVersion; message('正在读取初始化预览…');
    try {
      const preview = await dataOf(read('character_initialize_preview',{},state.binding));
      if (!state.open || version !== state.detailVersion || !sameSharedBinding(preview,getView())) return;
      state.confirmation = {kind:'initialize',binding:sharedBinding(preview),preview};
      const host = element('confirmation'); host.replaceChildren(make('h3','初始化可维护角色资料'),
        make('p',preview.initialized ? '角色资料已初始化；不会重新加入已删除的资料。' : `将原有 ${preview.profiles.length} 条资料保存为可维护资料。来源、版本与参考图校验值保持原样。`));
      const list = make('ul'); for (const profile of preview.profiles) list.append(make('li',`${profile.name} · ${profile.id}`)); host.append(list);
      if (preview.implicit_persona_id) host.append(make('p','内置人格当前默认身份将转换为等价的明确关联；已有自定义或停用关联保留。'));
      if (!preview.lifecycle_active) host.append(make('p','请先在当前内容管理中启用管理格式，再读取此预览。'));
      else if (!preview.all_members_ready) host.append(make('p','当前节点尚未全部支持角色资料，请完成升级与同步后重新读取。'));
      if (!preview.initialized && preview.all_members_ready && preview.lifecycle_active) {
        const confirm = button('确认初始化角色资料',() => {
          if (state.confirmation?.preview !== preview || !writable(preview)) return;
          commit('character_initialize',{operation:operationKey(preview.operation_epoch)},sharedBinding(preview),null,null);
        },'btn-primary'); confirm.dataset.characterConfirm = ''; host.append(confirm);
      }
      host.append(button('关闭预览',() => { state.confirmation = null; availabilityChanged(); },'btn-ghost')); message(''); availabilityChanged();
    } catch (error) { if (version === state.detailVersion) message(error.message); }
  }

  async function completed(operation) {
    if (operation.editing) state.drafts.delete(operation.editing);
    state.pending = null; state.confirmation = null; state.editing = null;
    if (state.open) {
      await refresh();
      if (operation.id) { await openDetail(operation.id); profileChanged(state.detail); }
    } else if (operation.id) {
      const detail = await dataOf(read('character_detail',{id:operation.id},operation.binding));
      if (sameSharedBinding(operation.binding,getView())) profileChanged(detail);
    }
    message('角色资料操作已完成。关联草稿保持原样。');
  }

  async function commit(action,payload,binding,editing,id) {
    if (!writable(binding)) return;
    const operation = {action,payload,binding,editing,id,operation:payload.operation,checked:false};
    state.busy = true; message('正在保存资料…'); availabilityChanged();
    let committed = false;
    try {
      const data = await dataOf(write(action,payload,binding));
      if (!receiptMatches(data.receipt,payload.operation)) throw new Error('原操作回执缺失，结果待核对。');
      committed = true;
      if (!sameSharedBinding(binding,getView())) throw new Error('保存节点已变化，请核对原操作回执。');
      const publication = await dataOf(read('characters',{},binding));
      receivePublication(publication);
      if (publication.publication !== 'current') throw new Error('资料已保存，发布结果待核对。');
      await completed(operation);
    } catch (error) {
      if (committed || sharedOutcomeUnknown(error)) state.pending = operation;
      else { const item = state.drafts.get(editing); if (item && error.status === 409) item.conflict = true; }
      message(state.pending ? '资料结果待核对，原草稿和操作已保留。请核对原回执；不会重复提交。' : error.status === 409 ? '资料或保存节点已更新，草稿保留，请重新读取比较。' : error.message);
    } finally { state.busy = false; availabilityChanged(); }
  }

  async function recover() {
    const pending = state.pending; if (!pending || state.busy) return;
    state.busy = true; availabilityChanged();
    try {
      const receipt = await dataOf(read('learning_operation',pending.operation,pending.binding));
      if (!receiptMatches(receipt,pending.operation)) throw new Error('原操作回执尚未确认。');
      const publication = await dataOf(read('characters',{},pending.binding));
      receivePublication(publication);
      if (publication.publication !== 'current') throw new Error('已保存，仍待发布。');
      await completed(pending);
    } catch (error) { pending.checked = true; message(`原操作结果尚未确认：${error.message}。草稿和原操作保留。`); }
    finally { state.busy = false; availabilityChanged(); }
  }

  function close() {
    const wasOpen = state.open;
    state.open = false; state.readVersion++; state.detailVersion++; state.loading = false; state.intent = null; state.confirmation = null;
    clearTimeout(queryTimer); element('browser')?.close?.(); element('browse')?.setAttribute('aria-expanded','false'); if (wasOpen) opener?.focus?.({preventScroll:true});
  }

  function open(intent=null,from=element('browse')) {
    if (!element('browser')) return;
    opener = from; state.open = true; state.intent = intent ? {...intent,binding:sharedBinding(intent.binding)} : null;
    state.detailVersion++; state.selectedId = null; state.detail = null; state.editing = null; paintDetail();
    element('browser-title').textContent = intent ? `${intent.type === 'asset' ? '图中人物' : '人格角色'} · ${intent.label}` : '浏览角色资料';
    element('browse')?.setAttribute('aria-expanded','true');
    if (!element('browser').open) element('browser').showModal();
    element('query')?.focus?.(); return refresh();
  }

  function wire() {
    element('browse')?.addEventListener('click',() => open()); element('browser-close')?.addEventListener('click',close);
    element('browser')?.addEventListener('cancel',event => { event.preventDefault(); close(); });
    element('directory-refresh')?.addEventListener('click',() => refresh());
    element('prev')?.addEventListener('click',() => refresh(state.page-1)); element('next')?.addEventListener('click',() => refresh(state.page+1));
    for (const id of ['query','status']) element(id)?.addEventListener(id === 'query' ? 'input' : 'change',() => {
      state.query = element('query').value; state.status = element('status').value; state.cursors = [null]; state.readVersion++; state.detailVersion++;
      state.selectedId = null; state.detail = null; state.editing = null; state.confirmation = null; paintDetail();
      clearTimeout(queryTimer); queryTimer = setTimeout(() => refresh(),200);
    });
    element('back')?.addEventListener('click',() => {
      const id = state.selectedId; state.detailVersion++; state.selectedId = null; state.detail = null; state.editing = null; state.confirmation = null; paintDetail();
      [...element('list').children].find(node => node.dataset.characterId === id)?.focus?.();
    });
    element('choose')?.addEventListener('click',() => {
      const intent = state.intent;
      if (!intent || state.loading || !state.detail?.usable || !writable(intent.binding) || !sameSharedBinding(state.detail,intent.binding) || !characterIntentCurrent(intent,currentTarget(intent.rowKey))) { message('选择目标或草稿已变化，请关闭目录后重新选择。'); return; }
      if (choose(state.detail,intent)) close();
    });
    element('new')?.addEventListener('click',newProfile); element('profile-save')?.addEventListener('click',saveProfile);
    element('profile-discard')?.addEventListener('click',() => {
      if (state.busy || state.pending || !window.confirm('放弃此角色资料草稿，采用刚读取的资料？')) return;
      state.drafts.delete(state.editing); state.editing = null;
      if (state.detail) editProfile(state.detail); else { element('profile-editor').hidden = true; availabilityChanged(); }
    });
    element('initialize')?.addEventListener('click',initializePreview); element('recover')?.addEventListener('click',recover);
    element('profile-end-wait')?.addEventListener('click',() => {
      if (state.busy || !state.pending?.checked || !window.confirm('结束原操作等待？结果仍未证明，原草稿保留；重新读取比较后才能保存。')) return;
      const held = state.drafts.get(state.pending.editing); if (held) held.conflict = true;
      state.pending = null; state.confirmation = null; availabilityChanged(); message('已结束等待。请重新读取当前资料并明确比较草稿。');
    });
  }
  return {state,wire,open,close,refresh,openDetail,recover,availabilityChanged};
}
