import { LLM_MAX_SEARCH_PROVIDERS, LLM_SEARCH_KIND_LABELS, LLM_SEARCH_KINDS, normalizeSearch, normalizeSearchProvider, searchKindNeedsKey, searchProviderKey, searchProviderLabel, searchProviderReady, searchProviderPlan, searchProviderRole, searchModeHelp } from './notify-llm-view.js';
import { setHidden, setText, field, textInput, selectInput, badge } from './notify-llm-card-elements.js';
import { llmElements } from './notify-llm-view.js';

export function bindSearchCards(state, handlers) {
  const elements = () => llmElements();
function searchProviderRows(doc, providers, activeId, options = {}) {
  const plan = searchProviderPlan(providers, activeId, options.mode, options.maxUses);
  return providers.map((provider, index) => {
    const key = searchProviderKey(provider);
    const editingHere = options.editing === true && key === options.editingKey;
    const card = doc.createElement('div');
    card.className = 'notify-llm-provider-card notify-llm-search-provider-card';
    card.id = `notify-llm-search-provider-card-${key}`;
    card.dataset.searchProviderId = key;
    card.setAttribute('data-search-provider-id', key);

    const head = doc.createElement('div');
    head.className = 'notify-llm-provider-head';
    const info = doc.createElement('div');
    info.className = 'notify-llm-provider-info';

    const active = doc.createElement('input');
    active.type = 'radio';
    active.name = 'notify-llm-search-active';
    active.id = `notify-llm-search-active-${key}`;
    active.className = 'notify-llm-search-active';
    active.value = key;
    active.checked = key === activeId || (!activeId && providers[0] && searchProviderKey(providers[0]) === key);
    active.disabled = options.disabled === true || options.editing === true;
    active.setAttribute('aria-label', `优先使用「${searchProviderLabel(provider)}」搜索`);
    active.addEventListener('change', () => handlers.setSearchActive?.(key));

    const ready = searchProviderReady(provider);
    const dot = doc.createElement('span');
    dot.className = ready ? 'notify-llm-provider-dot is-set' : 'notify-llm-provider-dot';
    dot.setAttribute('role', 'img');
    const readyLabel = ready
      ? '已就绪'
      : (provider.enabled === false ? '未启用' : '未配置密钥，此源未就绪');
    dot.setAttribute('title', readyLabel);
    dot.setAttribute('aria-label', readyLabel);

    const name = doc.createElement('strong');
    name.className = 'notify-llm-provider-name';
    name.textContent = searchProviderLabel(provider);
    const tag = doc.createElement('span');
    tag.className = 'cluster-badge notify-llm-provider-tag';
    tag.textContent = LLM_SEARCH_KIND_LABELS[provider.kind] || provider.kind;
    info.append(active, dot, name, tag);
    const badge = searchProviderRole(provider, index, plan);
    const role = doc.createElement('span');
    role.className = 'cluster-badge notify-llm-search-role';
    role.textContent = badge.text;
    role.dataset.role = badge.role;
    if (badge.title) {
      role.title = badge.title;
      role.setAttribute('aria-label', `${badge.text}：${badge.title}`);
    }
    info.append(role);
    if (searchKindNeedsKey(provider.kind) && !provider.key_set) {
      const muted = doc.createElement('span');
      muted.className = 'settings-help-text notify-llm-search-not-ready';
      muted.textContent = '未配置密钥，此源未就绪';
      info.append(muted);
    }

    const actions = doc.createElement('div');
    actions.className = 'notify-llm-provider-actions';
    const locked = options.disabled === true || options.editing === true;
    const priorityN = index + 1;
    const moveUp = doc.createElement('button');
    moveUp.type = 'button';
    moveUp.id = `notify-llm-search-provider-up-${key}`;
    moveUp.className = 'btn-ghost compact-btn notify-llm-search-provider-up';
    moveUp.textContent = '↑';
    moveUp.title = `优先级 ${priorityN} · 上移`;
    moveUp.setAttribute('aria-label', `上移搜索源（优先级 ${priorityN}）`);
    moveUp.disabled = locked || index === 0;
    moveUp.addEventListener('click', () => handlers.moveSearchProvider?.(key, -1));
    const moveDown = doc.createElement('button');
    moveDown.type = 'button';
    moveDown.id = `notify-llm-search-provider-down-${key}`;
    moveDown.className = 'btn-ghost compact-btn notify-llm-search-provider-down';
    moveDown.textContent = '↓';
    moveDown.title = `优先级 ${priorityN} · 下移`;
    moveDown.setAttribute('aria-label', `下移搜索源（优先级 ${priorityN}）`);
    moveDown.disabled = locked || index === providers.length - 1;
    moveDown.addEventListener('click', () => handlers.moveSearchProvider?.(key, 1));
    const edit = doc.createElement('button');
    edit.type = 'button';
    edit.id = `notify-llm-search-provider-edit-${key}`;
    edit.className = 'btn-ghost compact-btn notify-llm-search-provider-edit';
    edit.textContent = '编辑';
    edit.disabled = locked;
    edit.addEventListener('click', () => handlers.beginSearchProviderEdit?.(key));
    const remove = doc.createElement('button');
    remove.type = 'button';
    remove.id = `notify-llm-search-provider-delete-${key}`;
    remove.className = 'btn-ghost compact-btn btn-danger notify-llm-search-provider-delete';
    remove.textContent = '删除';
    remove.disabled = locked;
    remove.addEventListener('click', () => handlers.deleteSearchProvider?.(key));
    actions.append(moveUp, moveDown, edit, remove);
    head.append(info, actions);
    card.append(head);
    if (editingHere) card.append(searchProviderEditor(doc, provider, options));
    return card;
  });
}

function searchProviderEditor(doc, provider, options = {}) {
  const key = searchProviderKey(provider);
  const disabled = options.disabled === true;
  const editor = doc.createElement('div');
  editor.className = 'notify-llm-provider-editor notify-llm-search-provider-editor';

  const head = doc.createElement('div');
  head.className = 'notify-llm-provider-editor-head';
  const nameField = doc.createElement('div');
  nameField.className = 'control-group notify-llm-provider-name-field';
  const nameLabel = doc.createElement('label');
  nameLabel.setAttribute('for', `notify-llm-search-provider-name-${key}`);
  nameLabel.textContent = '名称';
  const name = textInput(doc, `notify-llm-search-provider-name-${key}`, '', provider.name, LLM_SEARCH_KIND_LABELS[provider.kind] || '搜索源');
  name.maxLength = 40;
  name.disabled = disabled;
  nameField.append(nameLabel, name);
  const actions = doc.createElement('div');
  actions.className = 'notify-llm-provider-editor-actions';
  const cancel = doc.createElement('button');
  cancel.type = 'button';
  cancel.className = 'btn-ghost compact-btn';
  cancel.id = `notify-llm-search-provider-cancel-${key}`;
  cancel.textContent = '取消';
  cancel.disabled = disabled;
  cancel.addEventListener('click', () => handlers.cancelSearchProviderEdit?.());
  const save = doc.createElement('button');
  save.type = 'button';
  save.className = 'btn-primary compact-btn';
  save.id = `notify-llm-search-provider-apply-${key}`;
  save.textContent = '完成';
  save.disabled = disabled;
  save.addEventListener('click', () => handlers.applySearchProviderEditor?.(key));
  actions.append(cancel, save);
  head.append(nameField, actions);
  editor.append(head);

  const fields = doc.createElement('div');
  fields.className = 'cluster-settings-fields notify-llm-provider-fields';
  const kind = selectInput(doc, `notify-llm-search-provider-kind-${key}`, '', LLM_SEARCH_KINDS, LLM_SEARCH_KIND_LABELS, provider.kind);
  kind.disabled = disabled;
  const enabled = doc.createElement('input');
  enabled.type = 'checkbox';
  enabled.id = `notify-llm-search-provider-enabled-${key}`;
  enabled.checked = provider.enabled !== false;
  enabled.disabled = disabled;
  const enabledRow = doc.createElement('label');
  enabledRow.className = 'notify-llm-check-row';
  enabledRow.setAttribute('for', enabled.id);
  const enabledSpan = doc.createElement('span');
  enabledSpan.textContent = '启用此源';
  enabledRow.append(enabled, enabledSpan);
  const url = textInput(doc, `notify-llm-search-provider-url-${key}`, 'notify-mono', provider.base_url, '留空用默认地址');
  url.inputMode = 'url';
  url.disabled = disabled;
  const enabledHelp = doc.createElement('small');
  enabledHelp.className = 'settings-help-text';
  enabledHelp.textContent = searchModeHelp(options.mode);
  fields.append(
    field(doc, kind.id, '搜索服务', kind, '免 Key：Bing / DuckDuckGo；其余需密钥。切换类型后密钥栏会跟着开/关。'),
    enabledRow,
    enabledHelp,
    field(doc, url.id, '搜索地址（可选）', url, '代理或自建镜像填这里，必须是 https。'),
  );
  editor.append(fields);

  const keyField = doc.createElement('div');
  keyField.className = 'control-group notify-llm-provider-key-field';
  const keyLabel = doc.createElement('label');
  keyLabel.setAttribute('for', `notify-llm-search-provider-key-${key}`);
  keyLabel.textContent = '服务密钥';
  const keyInput = doc.createElement('input');
  keyInput.type = 'password';
  keyInput.id = `notify-llm-search-provider-key-${key}`;
  keyInput.className = 'notify-llm-search-provider-key';
  keyInput.value = '';
  keyInput.placeholder = '留空使用已保存凭据';
  keyInput.autocomplete = 'new-password';
  keyInput.spellcheck = false;
  const keyHint = doc.createElement('small');
  keyHint.className = 'settings-help-text';
  keyHint.id = `notify-llm-search-provider-key-hint-${key}`;
  const staged = state.searchProviderKeys.get(key);
  keyField.append(keyLabel, keyInput, keyHint);
  // Keep a clear button node when a saved/cleared key exists; sync() toggles it with kind.
  let clearBtn = null;
  if (provider.key_set || staged === null) {
    clearBtn = doc.createElement('button');
    clearBtn.type = 'button';
    clearBtn.id = `notify-llm-search-provider-clear-key-${key}`;
    clearBtn.className = 'btn-ghost compact-btn btn-danger';
    clearBtn.textContent = '清除已保存的密钥';
    clearBtn.disabled = disabled;
    clearBtn.addEventListener('click', () => {
      state.searchProviderKeys.set(key, null);
      handlers.refreshSearchProviders?.();
    });
    keyField.append(clearBtn);
  }
  const syncSearchKeyUi = () => {
    const needsKey = searchKindNeedsKey(kind.value);
    keyInput.disabled = disabled || !needsKey;
    keyInput.placeholder = needsKey ? '留空使用已保存凭据' : '此服务无需密钥';
    if (staged === null) keyHint.textContent = '保存后会清除已保存的密钥。';
    else if (state.searchProviderKeys.has(key)) keyHint.textContent = '已输入新 Key（不会回显），保存搜索设置后生效。';
    else if (provider.key_set) keyHint.textContent = '已配置：密钥只写不读，与中转提供商相同。留空 = 保留；重新输入 = 替换。';
    else if (needsKey) keyHint.textContent = '未配置密钥，此源未就绪。';
    else keyHint.textContent = '此服务无需密钥。';
    if (clearBtn) clearBtn.hidden = disabled || !needsKey;
  };
  let previousKind = kind.value;
  kind.addEventListener('change', () => {
    const next = kind.value;
    const prevLabel = LLM_SEARCH_KIND_LABELS[previousKind] || previousKind;
    const nextLabel = LLM_SEARCH_KIND_LABELS[next] || next;
    if (!name.value.trim() || name.value.trim() === prevLabel) name.value = nextLabel;
    name.placeholder = nextLabel || '搜索源';
    previousKind = next;
    syncSearchKeyUi();
  });
  syncSearchKeyUi();
  editor.append(keyField);
  return editor;
}

function renderSearchProviders(doc, els, current, options = {}) {
  if (!els?.searchProviderList) return;
  const disabled = options.disabled === true;
  const editing = options.editing === true;
  // Draft (add/edit/delete before 「保存搜索设置」) wins over the saved view.
  const search = normalizeSearch(current?.search);
  const providers = (state.searchProviderDraft || search.providers).map(provider => {
    const next = normalizeSearchProvider(provider);
    const key = searchProviderKey(next);
    if (state.searchProviderKeys.has(key)) next.key_set = Boolean(state.searchProviderKeys.get(key)?.trim());
    return next;
  });
  const activeId = options.activeId ?? search.active_id;
  const mode = els.searchMode?.value || search.mode;
  setText(els.searchModeHelp, searchModeHelp(mode));
  els.searchProviderList.replaceChildren(...searchProviderRows(doc, providers, activeId, {
    disabled,
    editing,
    mode,
    maxUses: els.searchUses?.value || search.max_uses,
    editingKey: state.editingSearchProvider,
  }));
  setText(els.searchProviderCount, `${providers.length} / ${LLM_MAX_SEARCH_PROVIDERS}`);
  setHidden(els.searchProviderEmpty, providers.length > 0 || editing);
  if (els.searchProviderAdd) {
    els.searchProviderAdd.disabled = disabled || editing || providers.length >= LLM_MAX_SEARCH_PROVIDERS;
  }
}

function renderSearchControls(els, current, options = {}) {
  if (!els?.searchEnabled) return;
  const disabled = options.busy === true || current?.ready !== true;
  const editing = state.editingSearchProvider !== null;
  if (els.searchEnabled) els.searchEnabled.disabled = disabled;
  if (els.searchMode) els.searchMode.disabled = disabled || editing;
  if (els.searchUses) els.searchUses.disabled = disabled || editing;
  if (els.searchSave) els.searchSave.disabled = disabled || state.editingSearchProvider !== null;
  if (els.searchTest) els.searchTest.disabled = disabled || state.editingSearchProvider !== null;
  if (els.searchProviderAdd) {
    const count = (state.searchProviderDraft || current?.search?.providers || []).length;
    els.searchProviderAdd.disabled = disabled || state.editingSearchProvider !== null || count >= LLM_MAX_SEARCH_PROVIDERS;
  }
}

function renderSearchDirty(els, dirty) {
  if (!els?.searchResult) return;
  setText(els.searchResult, dirty === true ? '有未保存的改动' : '');
}

function renderSearchInto(doc, els, current, options = {}) {
  if (!els?.searchEnabled) return;
  const search = normalizeSearch(current?.search);
  if (els.searchEnabled) els.searchEnabled.checked = search.enabled;
  if (els.searchMode) els.searchMode.value = search.mode;
  if (els.searchUses) els.searchUses.value = String(search.max_uses);
  if (els.searchError) {
    els.searchError.hidden = true;
    els.searchError.textContent = '';
  }
  renderSearchProviders(doc, els, current, {
    disabled: options.busy === true || current?.ready !== true,
    editing: state.editingSearchProvider !== null,
    activeId: options.activeId ?? search.active_id,
  });
  renderSearchControls(els, current, options);
  renderSearchDirty(els, options.dirty === true);
}

  return { renderSearchInto, renderSearchControls, renderSearchDirty, renderSearchProviders };
}
