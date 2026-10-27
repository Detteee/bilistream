// 群助手（QQ 群 LLM）面板。刻意从 notify.js 拆出来：它有三条保存路径
// （配置走 PUT /api/notify，提供商与密钥走 PUT /api/notify/llm/providers，
// 人格卡走 PUT /api/notify/llm/personas），而且 API 密钥是 write-only ——
// 前端永不回填、永不显示、永不记录。
import { deleteJson, fetchWithWebUiAuth, putJson, readJsonApiResponse } from './api.js';
import { showNotification } from './dom.js';
import { formatUtc8 } from './notify-state.js';

import { AUTH_LABELS, IDS, LLM_AUTHS, LLM_MAX_EFFORTS, LLM_MAX_MODELS, LLM_MAX_PERSONAS, LLM_MAX_PINS, LLM_MAX_PIN_BYTES, LLM_MAX_PROVIDERS, LLM_PROTOCOLS, LLM_SWITCHES, LLM_THINKING_FORMATS, NEW_PROVIDER_ID, PERSONA_PATH, PROTOCOL_LABELS, THINKING_LABELS, cloneProvider, effort, intOr, llmElements, llmPatch, llmPatchMatches, llmView, memberDeletePath, memberGroups, memoryDeletePath, memoryGroups, modelsMeta, normalizeMemberProfiles, normalizeModel, normalizePersonas, normalizeProvider, off, parsePins, personaCopyDraft, personaSaveBody, personaTableAfterDelete, pinStats, providerErrorMessage, providerFromResponse, providerKey, providerLabel, providerPreset, providerTableAfterDelete, providersPayload, stickerDeletePath, stickerErrorMessage, stickerGroups, stickerNameFromFile, stickerPreviewPath, stickerUploadPath, validateLlmPatch, validatePersonaCards, validateProviders } from './notify-llm-view.js';

// 公开面不变：纯函数仍从 notify-llm.js 导出，测试与其它模块不用改。
export * from './notify-llm-view.js';

let view = null;
let reload = null;
let busy = false;
let dirty = false;
let initialized = false;
let pendingData = null;
// 编辑器的本地状态：open=false 表示还没动过任何字段；id='' 表示新建。
let personaEditor = { open: false, id: '' };
// 下拉框选了但还没提交的默认卡；null = 跟随服务端。
let personaDraftDefault = null;

// 提供商卡片：编辑中的草稿是本地副本，取消即丢；providerKeys 只存本次输入的
// 新 Key，永不写进 provider 对象，也永不回填到输入框。
let providerDraft = null;
let editingProvider = null;
const providerKeys = new Map();
const expandedModels = new Set();


function isConflict(error) {
  return error?.status === 409 || error?.body?.data?.code === 'revision_conflict';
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
    for (const button of document.querySelectorAll('.notify-llm-persona-edit, .notify-llm-persona-default-action, .notify-llm-persona-delete')) {
      button.disabled = disabled;
    }
  }
}

function setStickerControls(disabled) {
  const els = elements();
  for (const key of ['stickerName', 'stickerFile', 'stickerAdd']) {
    if (els[key]) els[key].disabled = disabled;
  }
  if (typeof document !== 'undefined' && typeof document.querySelectorAll === 'function') {
    for (const button of document.querySelectorAll('.notify-llm-sticker-delete')) {
      button.disabled = disabled;
    }
  }
}

async function reloadPanel() {
  if (typeof reload === 'function') await reload();
}

function checkedSwitch(key) {
  return document.getElementById(`notify-llm-switch-${key}`)?.checked === true;
}

function markDirty() {
  dirty = true;
  const marker = document.getElementById(IDS.configDirty);
  if (marker) marker.hidden = false;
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
  const data = error?.body?.data || {};
  const message = error?.body?.message || error?.message || '保存失败，请稍后重试。';
  return data.field ? `${message}（${data.field}）` : message;
}

// 400 的 data.message 是可直接显示的中文整句，原样展示，不追加 field；
// 409 单独翻译成「另一个页签」，提醒用户重新读取而不是覆盖。
export function personaErrorMessage(error) {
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
  return view ? normalizePersonas(view) : null;
}

export async function submitPersonaTable(personas, cards, defaultId, send = putJson) {
  const body = personaSaveBody(personas, cards, defaultId);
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


// ---------- 渲染（纯 DOM，测试用假 document 调 renderLlmInto） ----------

function setText(el, text) {
  if (el) el.textContent = text;
}

function setHidden(el, hidden) {
  if (el) el.hidden = hidden;
}

function selectOptions(doc, values, labels, current) {
  return values.map(value => {
    const option = doc.createElement('option');
    option.value = value;
    option.textContent = labels[value] || value;
    option.selected = value === current;
    return option;
  });
}

function field(doc, labelFor, labelText, control, help, helpId) {
  const group = doc.createElement('div');
  group.className = 'control-group';
  const label = doc.createElement('label');
  label.setAttribute('for', labelFor);
  label.textContent = labelText;
  group.append(label, control);
  if (help) {
    const small = doc.createElement('small');
    small.className = 'settings-help-text';
    small.id = helpId;
    small.textContent = help;
    group.append(small);
  }
  return group;
}

function textInput(doc, id, className, value, placeholder) {
  const input = doc.createElement('input');
  input.type = 'text';
  input.id = id;
  input.className = className;
  input.value = value;
  if (placeholder) input.placeholder = placeholder;
  input.spellcheck = false;
  return input;
}

function numberInput(doc, id, className, value, min, max) {
  const input = doc.createElement('input');
  input.type = 'number';
  input.id = id;
  input.className = className;
  input.value = String(value);
  input.min = String(min);
  input.max = String(max);
  return input;
}

function selectInput(doc, id, className, values, labels, current) {
  const select = doc.createElement('select');
  select.id = id;
  select.className = className;
  select.append(...selectOptions(doc, values, labels, current));
  select.value = values.includes(current) ? current : values[0];
  return select;
}

function badge(doc, id, text, className = 'cluster-badge') {
  const span = doc.createElement('span');
  span.id = id;
  span.className = className;
  span.textContent = text;
  return span;
}

function renderSwitches(doc, container, current, disabled) {
  if (!container) return;
  const switches = current?.switches || {};
  container.replaceChildren(...LLM_SWITCHES.map(item => {
    const row = doc.createElement('label');
    row.className = 'notify-llm-switch-row';
    const control = doc.createElement('span');
    control.className = 'notify-llm-switch-control';
    const input = doc.createElement('input');
    input.type = 'checkbox';
    input.id = `notify-llm-switch-${item.key}`;
    input.checked = switches[item.key] === true;
    input.disabled = disabled || item.pending === true;
    const label = doc.createElement('span');
    label.className = 'notify-llm-switch-label';
    label.textContent = item.label;
    control.append(input, label);
    const help = doc.createElement('small');
    help.className = 'settings-help-text notify-llm-switch-help';
    help.id = `notify-llm-switch-help-${item.key}`;
    help.textContent = item.help;
    row.append(control, help);
    return row;
  }));
}

function compactField(doc, id, labelText, control, className = 'notify-llm-model-field') {
  const wrap = doc.createElement('label');
  wrap.className = className;
  wrap.setAttribute('for', id);
  const span = doc.createElement('span');
  span.className = 'notify-llm-model-field-label';
  span.textContent = labelText;
  wrap.append(span, control);
  return wrap;
}

function providerRows(doc, providers, options = {}) {
  return providers.map(provider => {
    const key = providerKey(provider);
    const preset = providerPreset(provider);
    const editingHere = options.editing === true && key === options.editingKey;
    const card = doc.createElement('div');
    card.className = 'notify-llm-provider-card';
    card.id = `notify-llm-provider-card-${key}`;
    card.dataset.providerId = key;
    card.setAttribute('data-provider-id', key);

    const head = doc.createElement('div');
    head.className = 'notify-llm-provider-head';

    const info = doc.createElement('div');
    info.className = 'notify-llm-provider-info';
    const dot = doc.createElement('span');
    dot.className = provider.set ? 'notify-llm-provider-dot is-set' : 'notify-llm-provider-dot';
    dot.setAttribute('role', 'img');
    dot.setAttribute('title', provider.set ? '已配置密钥' : '未配置');
    dot.setAttribute('aria-label', provider.set ? '已配置密钥' : '未配置');
    const name = doc.createElement('strong');
    name.className = 'notify-llm-provider-name';
    name.textContent = providerLabel(provider);
    const tag = doc.createElement('span');
    tag.className = 'cluster-badge notify-llm-provider-tag';
    tag.textContent = preset ? '预设' : '自定义';
    info.append(dot, name, tag);

    const actions = doc.createElement('div');
    actions.className = 'notify-llm-provider-actions';
    const edit = doc.createElement('button');
    edit.type = 'button';
    edit.id = `notify-llm-provider-edit-${key}`;
    edit.className = 'btn-ghost compact-btn notify-llm-provider-edit';
    edit.textContent = '编辑';
    edit.disabled = options.disabled === true || options.editing === true;
    edit.addEventListener('click', () => beginProviderEdit(key));
    const remove = doc.createElement('button');
    remove.type = 'button';
    remove.id = `notify-llm-provider-delete-${key}`;
    remove.className = 'btn-ghost compact-btn btn-danger notify-llm-provider-delete';
    remove.textContent = '删除';
    remove.disabled = options.disabled === true || options.editing === true;
    remove.addEventListener('click', () => deleteProvider(key));
    actions.append(edit, remove);
    head.append(info, actions);
    card.append(head);
    if (editingHere) card.append(providerEditor(doc, provider, options));
    return card;
  });
}

export function providerEditor(doc, provider, options = {}) {
  const key = providerKey(provider);
  const preset = providerPreset(provider);
  const disabled = options.disabled === true;
  const editor = doc.createElement('div');
  editor.className = 'notify-llm-provider-editor';

  const head = doc.createElement('div');
  head.className = 'notify-llm-provider-editor-head';
  const nameField = doc.createElement('div');
  nameField.className = 'control-group notify-llm-provider-name-field';
  const nameLabel = doc.createElement('label');
  nameLabel.setAttribute('for', `notify-llm-provider-name-${key}`);
  nameLabel.textContent = '名称';
  const name = textInput(doc, `notify-llm-provider-name-${key}`, '', provider.name, '例如：DeepSeek 官方');
  name.maxLength = 40;
  name.disabled = disabled;
  nameField.append(nameLabel, name);
  const actions = doc.createElement('div');
  actions.className = 'notify-llm-provider-editor-actions';
  const cancel = doc.createElement('button');
  cancel.type = 'button';
  cancel.id = `notify-llm-provider-cancel-${key}`;
  cancel.className = 'btn-ghost compact-btn notify-llm-provider-cancel';
  cancel.textContent = '取消';
  cancel.disabled = disabled;
  cancel.addEventListener('click', cancelProviderEdit);
  const save = doc.createElement('button');
  save.type = 'button';
  save.id = `notify-llm-provider-save-${key}`;
  save.className = 'btn-primary compact-btn notify-llm-provider-save';
  save.textContent = '保存';
  save.disabled = disabled;
  save.addEventListener('click', () => saveProviderEditor(key));
  actions.append(cancel, save);
  head.append(nameField, actions);
  editor.append(head);

  const keyField = doc.createElement('div');
  keyField.className = 'control-group notify-llm-provider-key-field';
  const keyLabel = doc.createElement('label');
  keyLabel.setAttribute('for', `notify-llm-provider-key-${key}`);
  keyLabel.textContent = 'API 密钥';
  const keyInput = doc.createElement('input');
  keyInput.type = 'password';
  keyInput.id = `notify-llm-provider-key-${key}`;
  keyInput.className = 'notify-llm-provider-key';
  keyInput.value = '';
  keyInput.placeholder = '留空使用已保存凭据';
  keyInput.autocomplete = 'new-password';
  keyInput.spellcheck = false;
  keyInput.disabled = disabled;
  keyInput.setAttribute('aria-describedby', `notify-llm-provider-key-hint-${key}`);
  const keyHint = doc.createElement('small');
  keyHint.className = 'settings-help-text notify-llm-provider-key-hint';
  keyHint.id = `notify-llm-provider-key-hint-${key}`;
  keyHint.textContent = providerKeys.get(key) === null
    ? '保存后会清除已保存的密钥。'
    : providerKeys.has(key)
      ? '已输入新 Key（不会回显），保存后生效。'
      : provider.set
      ? '已配置：服务器只告诉你有没有存，不会回显。留空 = 保留；重新输入 = 替换。'
      : '未配置：输入 API Key 后保存；服务器不会回显已保存的 Key。';
  keyField.append(keyLabel, keyInput, keyHint);
  if (provider.set || providerKeys.get(key) === null) {
    const clear = doc.createElement('button');
    clear.type = 'button';
    clear.id = `notify-llm-provider-clear-key-${key}`;
    clear.className = 'btn-ghost compact-btn btn-danger notify-llm-provider-clear-key';
    clear.textContent = '清除已保存的密钥';
    clear.disabled = disabled;
    clear.addEventListener('click', () => {
      providerKeys.set(key, null);
      refreshProviderSection();
    });
    keyField.append(clear);
  }
  editor.append(keyField);

  const details = doc.createElement('details');
  details.className = 'notify-llm-provider-details';
  details.open = true;
  const summary = doc.createElement('summary');
  summary.className = 'notify-llm-provider-summary';
  summary.textContent = '自定义设置';
  details.append(summary);

  const fields = doc.createElement('div');
  fields.className = 'cluster-settings-fields notify-llm-provider-fields';
  const url = textInput(doc, `notify-llm-provider-url-${key}`, 'notify-mono', provider.base_url, preset?.base_url || 'https://api.example.com');
  url.inputMode = 'url';
  url.disabled = disabled;
  url.setAttribute('aria-describedby', `notify-llm-provider-url-hint-${key}`);
  const protocol = selectInput(doc, `notify-llm-provider-protocol-${key}`, '', LLM_PROTOCOLS, PROTOCOL_LABELS, provider.protocol);
  const auth = selectInput(doc, `notify-llm-provider-auth-${key}`, '', LLM_AUTHS, AUTH_LABELS, provider.auth);
  const thinking = selectInput(doc, `notify-llm-provider-thinking-${key}`, '', LLM_THINKING_FORMATS, THINKING_LABELS, provider.thinking_format);
  for (const select of [protocol, auth, thinking]) select.disabled = disabled;
  fields.append(
    field(doc, url.id, 'API 地址', url, `请填写兼容「${PROTOCOL_LABELS[provider.protocol] || provider.protocol}」协议的地址；只接受 https（本机可以是 http）。`, `notify-llm-provider-url-hint-${key}`),
    field(doc, protocol.id, 'API 协议', protocol),
    field(doc, auth.id, '认证方式', auth),
    field(doc, thinking.id, '思维链格式', thinking),
  );
  details.append(fields);
  editor.append(details);

  // 模型目录
  const section = doc.createElement('div');
  section.className = 'notify-llm-provider-models';
  const board = doc.createElement('div');
  board.className = 'notify-llm-provider-models-head';
  const title = doc.createElement('h4');
  title.className = 'notify-llm-provider-models-title';
  title.textContent = '模型目录';
  const meta = doc.createElement('span');
  meta.className = 'notify-llm-provider-models-meta';
  meta.id = `notify-llm-provider-meta-${key}`;
  meta.textContent = modelsMeta(provider);
  const tools = doc.createElement('div');
  tools.className = 'notify-llm-provider-models-actions';
  const restore = doc.createElement('button');
  restore.type = 'button';
  restore.id = `notify-llm-provider-restore-${key}`;
  restore.className = 'btn-ghost compact-btn notify-llm-provider-restore';
  restore.textContent = '恢复默认模型';
  restore.disabled = disabled || !preset;
  restore.addEventListener('click', () => restoreProviderModels(key));
  tools.append(restore);
  board.append(title, meta, tools);
  section.append(board);

  const list = doc.createElement('div');
  list.className = 'notify-llm-model-list';
  list.id = `notify-llm-provider-models-${key}`;
  list.replaceChildren(...provider.models.map((model, index) => modelRow(doc, key, model, index, disabled, expandedModels.has(`${key}:${index}`))));
  section.append(list);

  if (!provider.models.length) {
    const empty = doc.createElement('p');
    empty.className = 'settings-help-text notify-llm-provider-models-empty';
    empty.textContent = '还没有模型；目录外 ID 仍可直接发送。';
    section.append(empty);
  }

  const addModel = doc.createElement('button');
  addModel.type = 'button';
  addModel.id = `notify-llm-provider-add-model-${key}`;
  addModel.className = 'btn-ghost compact-btn notify-llm-provider-add-model';
  addModel.textContent = '+ 添加模型';
  addModel.disabled = disabled || provider.models.length >= LLM_MAX_MODELS;
  addModel.addEventListener('click', () => addProviderModel(key));
  section.append(addModel);
  editor.append(section);
  return editor;
}

function effortRow(doc, key, modelIndex, item, effortIndex, disabled) {
  const row = doc.createElement('div');
  row.className = 'notify-llm-effort-row';
  row.dataset.effortIndex = String(effortIndex);
  const kind = selectInput(doc, `notify-llm-effort-kind-${key}-${modelIndex}-${effortIndex}`, 'notify-llm-effort-kind',
    ['off', 'level', 'budget'], EFFORT_KIND_LABELS, item.kind.kind);
  const id = textInput(doc, `notify-llm-effort-id-${key}-${modelIndex}-${effortIndex}`, 'notify-llm-effort-id', item.id, 'low');
  id.maxLength = 32;
  const value = doc.createElement('input');
  value.type = 'text';
  value.id = `notify-llm-effort-value-${key}-${modelIndex}-${effortIndex}`;
  value.className = 'notify-llm-effort-value';
  value.value = item.kind.kind === 'off' ? '' : String(item.kind.value ?? '');
  value.disabled = disabled || item.kind.kind === 'off';
  value.placeholder = item.kind.kind === 'budget' ? '4096' : 'low';
  if (item.kind.kind === 'budget') value.inputMode = 'numeric';
  kind.disabled = disabled;
  kind.addEventListener('change', () => {
    value.disabled = disabled || kind.value === 'off';
    value.placeholder = kind.value === 'budget' ? '4096' : 'low';
  });
  const remove = doc.createElement('button');
  remove.type = 'button';
  remove.className = 'btn-ghost compact-btn btn-danger notify-llm-effort-remove';
  remove.textContent = '删除';
  remove.disabled = disabled;
  remove.addEventListener('click', () => removeProviderEffort(key, modelIndex, effortIndex));
  row.append(compactField(doc, id.id, '档位 ID', id, 'notify-llm-effort-field'),
    compactField(doc, kind.id, '类型', kind, 'notify-llm-effort-field'),
    compactField(doc, value.id, '值', value, 'notify-llm-effort-field'),
    remove);
  return row;
}

function modelRow(doc, key, model, modelIndex, disabled, expanded) {
  const row = doc.createElement('div');
  row.className = 'notify-llm-model-row';
  row.dataset.modelIndex = String(modelIndex);

  const id = textInput(doc, `notify-llm-model-id-${key}-${modelIndex}`, 'notify-llm-model-id notify-mono', model.id, 'deepseek-flash');
  id.maxLength = 120;
  const name = textInput(doc, `notify-llm-model-name-${key}-${modelIndex}`, 'notify-llm-model-name', model.name, '留空用 ID');
  name.maxLength = 120;
  const visionInput = doc.createElement('input');
  visionInput.type = 'checkbox';
  visionInput.id = `notify-llm-model-vision-${key}-${modelIndex}`;
  visionInput.className = 'notify-llm-model-vision';
  visionInput.checked = model.vision === true;
  const vision = doc.createElement('label');
  vision.className = 'notify-llm-model-vision-field';
  vision.setAttribute('for', visionInput.id);
  const visionText = doc.createElement('span');
  visionText.textContent = '探图';
  vision.append(visionInput, visionText);
  const context = numberInput(doc, `notify-llm-model-ctx-${key}-${modelIndex}`, 'notify-llm-model-ctx', model.context_window, 0, 2000000);
  context.placeholder = '0';
  const maxTokens = numberInput(doc, `notify-llm-model-max-${key}-${modelIndex}`, 'notify-llm-model-max', model.max_tokens, 1, 1000000);
  maxTokens.placeholder = '8192';
  const reasoningValues = ['', ...model.efforts.map(item => item.id)];
  const reasoning = selectInput(doc, `notify-llm-model-reasoning-${key}-${modelIndex}`, 'notify-llm-model-reasoning',
    reasoningValues, { '': '默认' }, model.reasoning);
  if (model.reasoning && !reasoningValues.includes(model.reasoning)) {
    const option = doc.createElement('option');
    option.value = model.reasoning;
    option.textContent = model.reasoning;
    option.selected = true;
    reasoning.append(option);
    reasoning.value = model.reasoning;
  }
  const effortButton = doc.createElement('button');
  effortButton.type = 'button';
  effortButton.id = `notify-llm-model-efforts-${key}-${modelIndex}`;
  effortButton.className = 'btn-ghost compact-btn notify-llm-effort-toggle';
  effortButton.textContent = `档位 ${model.efforts.length}`;
  effortButton.setAttribute('aria-expanded', expanded ? 'true' : 'false');
  effortButton.disabled = disabled;
  effortButton.addEventListener('click', () => toggleProviderEfforts(key, modelIndex));
  const remove = doc.createElement('button');
  remove.type = 'button';
  remove.id = `notify-llm-model-remove-${key}-${modelIndex}`;
  remove.className = 'btn-ghost compact-btn btn-danger notify-llm-model-remove';
  remove.textContent = '删除';
  remove.disabled = disabled;
  remove.addEventListener('click', () => removeProviderModel(key, modelIndex));

  for (const control of [id, name, visionInput, context, maxTokens, reasoning]) control.disabled = disabled;

  row.append(
    compactField(doc, id.id, '模型 ID', id),
    compactField(doc, name.id, '显示名', name),
    vision,
    compactField(doc, context.id, '上下文', context),
    compactField(doc, maxTokens.id, '输出上限', maxTokens),
    compactField(doc, reasoning.id, '推理', reasoning),
    effortButton,
    remove,
  );
  if (expanded) row.append(effortTable(doc, key, modelIndex, model, disabled));
  return row;
}

function effortTable(doc, key, modelIndex, model, disabled) {
  const table = doc.createElement('div');
  table.className = 'notify-llm-effort-table';
  table.id = `notify-llm-efforts-${key}-${modelIndex}`;
  const head = doc.createElement('div');
  head.className = 'notify-llm-effort-head';
  const title = doc.createElement('span');
  title.className = 'notify-llm-effort-title';
  title.textContent = '思考档（off 不需要值；level 填档位名；budget 填 token 数）';
  head.append(title);
  table.append(head);
  table.append(...model.efforts.map((item, index) => effortRow(doc, key, modelIndex, item, index, disabled)));
  const add = doc.createElement('button');
  add.type = 'button';
  add.id = `notify-llm-effort-add-${key}-${modelIndex}`;
  add.className = 'btn-ghost compact-btn notify-llm-effort-add';
  add.textContent = '+ 添加档位';
  add.disabled = disabled || model.efforts.length >= LLM_MAX_EFFORTS;
  add.addEventListener('click', () => addProviderEffort(key, modelIndex));
  table.append(add);
  return table;
}

function renderProviders(doc, els, current, options = {}) {
  if (!els?.providerList) return;
  const disabled = options.disabled === true;
  const editing = options.editing === true;
  const providers = editing ? (providerDraft || []) : (current?.ready ? current.providers : []);
  els.providerList.replaceChildren(...providerRows(doc, providers, {
    disabled,
    editing,
    editingKey: editingProvider,
  }));
  setText(els.providerCount, `${providers.length} / ${LLM_MAX_PROVIDERS}`);
  setHidden(els.providerEmpty, providers.length > 0 || editing);
  if (els.providerAdd) els.providerAdd.disabled = disabled || editing || providers.length >= LLM_MAX_PROVIDERS;
}

function modelOptions(providers) {
  const options = [{ value: '', label: '（第一个提供商的第一个模型）' }];
  for (const provider of Array.isArray(providers) ? providers : []) {
    for (const model of provider.models || []) {
      if (model.id) options.push({ value: model.id, label: `${providerLabel(provider)} · ${model.name || model.id}` });
    }
  }
  return options;
}

function renderModelSelect(doc, select, providers, selected, disabled) {
  if (!select) return;
  const options = modelOptions(providers);
  if (selected && !options.some(option => option.value === selected)) {
    options.push({ value: selected, label: `${selected}（已不在目录中）` });
  }
  select.replaceChildren(...options.map(item => {
    const option = doc.createElement('option');
    option.value = item.value;
    option.textContent = item.label;
    option.selected = item.value === selected;
    return option;
  }));
  select.value = selected || '';
  select.disabled = disabled;
}

function updatePinsCount(els) {
  if (!els.pinsCount) return;
  const stats = pinStats(parsePins(els.pins?.value));
  const over = stats.count > LLM_MAX_PINS || stats.bytes > LLM_MAX_PIN_BYTES;
  els.pinsCount.textContent = over
    ? `超出上限：${stats.count} / ${LLM_MAX_PINS} 行 · ${stats.bytes} / ${LLM_MAX_PIN_BYTES} 字节`
    : `${stats.count} / ${LLM_MAX_PINS} 行 · ${stats.bytes} / ${LLM_MAX_PIN_BYTES} 字节`;
  els.pinsCount.dataset.tone = over ? 'warn' : '';
}

export function renderMemoryInto(doc, els, memory, disabled = false) {
  if (!els?.memoryGroups) return;
  const groups = memoryGroups(memory);
  els.memoryGroups.replaceChildren(...groups.map(group => {
    const card = doc.createElement('div');
    card.className = 'notify-llm-memory-group';
    card.dataset.localId = String(group.local_id);
    card.setAttribute('data-local-id', String(group.local_id));

    const head = doc.createElement('div');
    head.className = 'notify-llm-memory-head';
    const title = doc.createElement('span');
    title.className = 'notify-llm-memory-title';
    title.textContent = group.label;
    const count = doc.createElement('span');
    count.className = 'cluster-badge';
    count.textContent = `${group.items.length} 条`;
    const clear = doc.createElement('button');
    clear.type = 'button';
    clear.className = 'btn-ghost compact-btn notify-llm-memory-clear-group';
    clear.textContent = '删除本群';
    clear.disabled = disabled;
    clear.setAttribute('data-local-id', String(group.local_id));
    clear.setAttribute('aria-label', `删除 ${group.label} 的情景记忆`);
    clear.addEventListener('click', () => deleteMemory(group.local_id));
    head.append(title, count, clear);

    const list = doc.createElement('ul');
    list.className = 'notify-llm-memory-list';
    list.replaceChildren(...group.items.map(item => {
      const row = doc.createElement('li');
      row.className = 'notify-llm-memory-item';
      const text = doc.createElement('span');
      text.className = 'notify-llm-memory-text';
      text.textContent = item.text;
      const at = doc.createElement('time');
      at.className = 'notify-llm-memory-time';
      at.textContent = formatUtc8(item.at);
      row.append(text, at);
      return row;
    }));

    card.append(head, list);
    return card;
  }));
  setHidden(els.memoryEmpty, groups.length > 0);
  setText(els.memoryCount, `${groups.length} 个群 · ${Array.isArray(memory) ? memory.length : 0} 条`);
  if (els.memoryClear) els.memoryClear.disabled = disabled || !Array.isArray(memory) || memory.length === 0;
}

export function renderMembersInto(doc, els, members, disabled = false) {
  if (!els?.memberGroups) return;
  const list = normalizeMemberProfiles(members);
  const groups = memberGroups(list);
  els.memberGroups.replaceChildren(...groups.map(group => {
    const card = doc.createElement('div');
    card.className = 'notify-llm-member-group';
    card.dataset.localId = String(group.local_id);
    card.setAttribute('data-local-id', String(group.local_id));

    const head = doc.createElement('div');
    head.className = 'notify-llm-member-head';
    const title = doc.createElement('span');
    title.className = 'notify-llm-member-group-title';
    title.textContent = group.label;
    const count = doc.createElement('span');
    count.className = 'cluster-badge';
    count.textContent = `${group.items.length} 人`;
    head.append(title, count);

    const rows = doc.createElement('div');
    rows.className = 'notify-llm-member-list';
    rows.replaceChildren(...group.items.map(item => {
      const row = doc.createElement('div');
      row.className = 'notify-llm-member-row';
      row.setAttribute('data-key', item.key);

      const meta = doc.createElement('div');
      meta.className = 'notify-llm-member-meta';
      const label = doc.createElement('span');
      label.className = 'notify-llm-member-label';
      label.textContent = item.label || '群友';
      const at = doc.createElement('time');
      at.className = 'notify-llm-member-time';
      at.textContent = formatUtc8(item.at);
      const remove = doc.createElement('button');
      remove.type = 'button';
      remove.className = 'btn-ghost compact-btn btn-danger notify-llm-member-delete';
      remove.textContent = '删除';
      remove.disabled = disabled;
      remove.setAttribute('aria-label', `删除 ${item.label || '群友'} 的成员档案`);
      remove.addEventListener('click', () => deleteMember(item.local_id, item.key, item.label || '群友'));
      meta.append(label, at, remove);

      const facts = doc.createElement('p');
      facts.className = 'notify-llm-member-facts';
      facts.textContent = item.facts;
      if (!item.facts) facts.hidden = true;

      row.append(meta, facts);
      return row;
    }));

    card.append(head, rows);
    return card;
  }));
  setHidden(els.memberEmpty, groups.length > 0);
  setText(els.memberCount, `${groups.length} 个群 · ${list.length} 人`);
}

// 表情包图库：GET 只带名字与不透明句柄，缩略图走同源 GET，不把字节塞进 JSON。
// 同名多张归到一组；每一组的计数是「名字下有几张」，不是去重后的名字数。
export function renderStickersInto(doc, els, items, disabled = false) {
  if (!els?.stickerGroups) return;
  const groups = stickerGroups(items);
  const total = groups.reduce((sum, group) => sum + group.items.length, 0);
  els.stickerGroups.replaceChildren(...groups.map(group => {
    const card = doc.createElement('div');
    card.className = 'notify-llm-sticker-group';
    card.dataset.name = group.name;
    card.setAttribute('data-name', group.name);

    const head = doc.createElement('div');
    head.className = 'notify-llm-sticker-head';
    const title = doc.createElement('span');
    title.className = 'notify-llm-sticker-group-title';
    title.textContent = group.name;
    const count = doc.createElement('span');
    count.className = 'cluster-badge';
    count.textContent = `${group.items.length} 张`;
    head.append(title, count);

    const grid = doc.createElement('div');
    grid.className = 'notify-llm-sticker-grid';
    grid.replaceChildren(...group.items.map(item => {
      const tile = doc.createElement('div');
      tile.className = 'notify-llm-sticker-tile';

      const image = doc.createElement('img');
      image.className = 'notify-llm-sticker-thumb';
      image.src = stickerPreviewPath(item.file);
      image.alt = item.name;
      image.loading = 'lazy';
      image.decoding = 'async';

      const remove = doc.createElement('button');
      remove.type = 'button';
      remove.className = 'btn-ghost compact-btn btn-danger notify-llm-sticker-delete';
      remove.textContent = '删除';
      remove.title = `删除表情包「${item.name}」`;
      remove.disabled = disabled;
      remove.setAttribute('data-file', item.file);
      remove.setAttribute('aria-label', `删除表情包「${item.name}」`);
      remove.addEventListener('click', () => deleteSticker(item.file, item.name));

      tile.append(image, remove);
      return tile;
    }));
    card.append(head, grid);
    return card;
  }));
  setHidden(els.stickerEmpty, groups.length > 0);
  setText(els.stickerCount, `${groups.length} 个名字 · ${total} 张`);
  for (const key of ['stickerName', 'stickerFile', 'stickerAdd']) {
    if (els[key]) els[key].disabled = disabled;
  }
}

function personaEditorTitle(personas) {
  if (!personaEditor.open || !personaEditor.id) return '新建人格卡';
  const card = (personas?.cards || []).find(item => item.id === personaEditor.id);
  return card ? `正在编辑：${card.name || '未命名'}` : '新建人格卡';
}

function personaDirtyFrom(els, personas) {
  if (!els) return false;
  const defaultId = personas?.default_id || '';
  if ((els.personaDefault?.value || '') !== defaultId) return true;
  if (!personaEditor.open) return false;
  const name = els.personaName?.value ?? '';
  const content = els.personaContent?.value ?? '';
  if (personaEditor.id) {
    const card = (personas?.cards || []).find(item => item.id === personaEditor.id);
    if (!card) return true;
    return name !== card.name || content !== card.content;
  }
  return name.trim() !== '' || content !== '';
}

function personaRow(doc, card, isDefault, disabled) {
  const row = doc.createElement('div');
  row.className = 'notify-llm-persona-row';
  row.dataset.personaId = card.id;
  row.setAttribute('data-persona-id', card.id);

  const name = doc.createElement('strong');
  name.className = 'notify-llm-persona-name';
  name.textContent = card.name || '未命名';
  row.append(name);

  if (isDefault) {
    const mark = doc.createElement('span');
    mark.className = 'cluster-badge is-active notify-llm-persona-default-badge';
    mark.textContent = '默认';
    row.append(mark);
  }
  if (card.updated_at) {
    const meta = doc.createElement('span');
    meta.className = 'notify-llm-persona-meta';
    meta.textContent = `更新于 ${formatUtc8(card.updated_at)}`;
    row.append(meta);
  }

  const actions = doc.createElement('div');
  actions.className = 'notify-llm-persona-actions';
  const edit = doc.createElement('button');
  edit.type = 'button';
  edit.className = 'btn-ghost compact-btn notify-llm-persona-edit';
  edit.textContent = '编辑';
  edit.disabled = disabled;
  edit.addEventListener('click', () => editPersona(card.id));
  const setDefault = doc.createElement('button');
  setDefault.type = 'button';
  setDefault.className = 'btn-ghost compact-btn notify-llm-persona-default-action';
  setDefault.textContent = '设为默认';
  setDefault.disabled = disabled || isDefault;
  setDefault.addEventListener('click', () => setDefaultPersona(card.id));
  const remove = doc.createElement('button');
  remove.type = 'button';
  remove.className = 'btn-ghost compact-btn notify-llm-persona-delete';
  remove.textContent = '删除';
  remove.disabled = disabled;
  remove.addEventListener('click', () => deletePersona(card.id));
  actions.append(edit, setDefault, remove);
  row.append(actions);
  return row;
}

export function renderPersonaInto(doc, els, personas, options = {}) {
  if (!els?.personaDefault || !els?.personaList) return;
  const current = normalizePersonas(personas);
  const cards = current.cards;
  const disabled = options.busy === true || options.ready === false;

  let chosen = personaDraftDefault ?? current.default_id;
  if (chosen && !cards.some(card => card.id === chosen)) {
    personaDraftDefault = null;
    chosen = current.default_id;
  }
  const values = ['', ...cards.map(card => card.id)];
  const labels = { '': current.builtin.name };
  for (const card of cards) labels[card.id] = card.name || '未命名';
  els.personaDefault.replaceChildren(...selectOptions(doc, values, labels, chosen));
  els.personaDefault.value = values.includes(chosen) ? chosen : '';
  els.personaDefault.disabled = disabled;

  setText(els.personaCount, `共 ${cards.length} 张`);
  els.personaList.replaceChildren(...cards.map(card => personaRow(doc, card, card.id === current.default_id, disabled)));
  setHidden(els.personaEmpty, cards.length > 0);
  setText(els.personaEditorTitle, personaEditorTitle(current));
  if (personaEditor.id && !cards.some(card => card.id === personaEditor.id)) {
    personaEditor = { open: false, id: '' };
    if (els.personaName) els.personaName.value = '';
    if (els.personaContent) els.personaContent.value = '';
    setText(els.personaEditorTitle, '新建人格卡');
  }
  setHidden(els.personaDirty, !personaDirtyFrom(els, current));

  for (const el of [els.personaName, els.personaContent, els.personaSave, els.personaCancel,
    els.personaNew, els.personaCopy, els.personaSaveDefault, els.personaReload]) {
    if (el) el.disabled = disabled;
  }
}

export function renderLlmInto(doc, els, current, options = {}) {
  if (!els?.panel) return;
  const ready = current?.ready === true;
  const disabled = options.busy === true || !ready;
  if (els.panel?.dataset) els.panel.dataset.state = ready ? (current.enabled ? 'on' : 'off') : 'loading';
  setText(els.badge, ready ? (current.enabled ? '已启用' : '已关闭') : '读取中');
  if (els.badge) els.badge.className = current?.enabled ? 'cluster-badge is-active' : 'cluster-badge';
  setText(els.summary, !ready
    ? '正在读取群助手设置…'
    : current.enabled
      ? `群助手已启用：${current.providers.length} 个提供商 · ${current.providers.reduce((n, p) => n + p.models.length, 0)} 个模型 · ${memoryGroups(current.memory).length} 个群有情景记忆。`
      : '群助手未启用。配好提供商与模型后打开总开关。');
  if (els.enabled) {
    els.enabled.checked = current?.enabled === true;
    els.enabled.disabled = disabled;
  }
  renderSwitches(doc, els.switches, current, disabled);
  renderProviders(doc, els, current, { disabled, editing: editingProvider !== null });
  renderModelSelect(
    doc,
    els.model,
    editingProvider !== null && providerDraft ? providerDraft : (ready ? current.providers : []),
    ready ? current.model : '',
    disabled || editingProvider !== null,
  );
  if (els.pins) {
    els.pins.value = (current?.pins || []).join('\n');
    els.pins.disabled = disabled;
  }
  updatePinsCount(els);
  renderMemoryInto(doc, els, current?.memory || [], disabled);
  renderMembersInto(doc, els, current?.memberProfiles || [], disabled);
  renderStickersInto(doc, els, current?.stickerItems || [], disabled);
  renderPersonaInto(doc, els, current?.personas, { busy: options.busy, ready });
  if (els.saveConfig) els.saveConfig.disabled = disabled || editingProvider !== null;
  if (els.configDirty) els.configDirty.hidden = options.dirty !== true;
}

// ---------- DOM 读取 ----------

function draftProvider(key) {
  return (providerDraft || []).find(provider => providerKey(provider) === key) || null;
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
  if (keyInput && keyInput.value.trim()) providerKeys.set(key, keyInput.value);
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
    const expanded = expandedModels.has(`${key}:${index}`);
    const contextRaw = Number.parseInt(providerInput(`notify-llm-model-ctx-${key}-${index}`)?.value ?? '', 10);
    const maxRaw = Number.parseInt(providerInput(`notify-llm-model-max-${key}-${index}`)?.value ?? '', 10);
    models.push(normalizeModel({
      id: idInput.value,
      name: providerInput(`notify-llm-model-name-${key}-${index}`)?.value ?? '',
      vision: providerInput(`notify-llm-model-vision-${key}-${index}`)?.checked === true,
      context_window: Number.isInteger(contextRaw) ? contextRaw : 0,
      max_tokens: Number.isInteger(maxRaw) ? maxRaw : 128,
      reasoning: providerInput(`notify-llm-model-reasoning-${key}-${index}`)?.value || '',
      efforts: expanded ? readEffortsFromDom(key, index) : (prior?.efforts || []),
    }));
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
    if (kindInput.value === 'off') {
      efforts.push({ id: rawId || 'off', kind: { kind: 'off' } });
    } else if (kindInput.value === 'budget') {
      const budget = Number.parseInt(rawValue, 10);
      efforts.push({ id: rawId || `budget-${index + 1}`, kind: { kind: 'budget', value: Number.isInteger(budget) ? budget : 0 } });
    } else {
      efforts.push({ id: rawId || rawValue, kind: { kind: 'level', value: String(rawValue) } });
    }
  }
  return efforts;
}

function refreshProviderSection() {
  const els = elements();
  renderProviders(document, els, view, { disabled: busy, editing: editingProvider !== null });
  const chosen = els.model?.value || view?.model || '';
  const providers = editingProvider !== null && providerDraft ? providerDraft : (view?.providers || []);
  renderModelSelect(document, els.model, providers, chosen, busy || !view?.ready);
}

function beginProviderEdit(key) {
  if (busy || !view?.ready || editingProvider !== null) return;
  const provider = view.providers.find(item => providerKey(item) === key);
  if (!provider) return;
  providerDraft = view.providers.map(cloneProvider);
  editingProvider = key;
  providerKeys.clear();
  expandedModels.clear();
  hideError(elements().providerError);
  setText(elements().providerResult, '');
  refreshProviderSection();
  providerInput(`notify-llm-provider-name-${key}`)?.focus?.();
}

function beginProviderAdd() {
  if (busy || !view?.ready || editingProvider !== null) return;
  providerDraft = view.providers.map(cloneProvider);
  providerDraft.push(normalizeProvider({
    name: '',
    base_url: '',
    protocol: 'chat_completions',
    auth: 'auto',
    thinking_format: 'auto',
    models: [],
  }));
  editingProvider = NEW_PROVIDER_ID;
  providerKeys.clear();
  expandedModels.clear();
  hideError(elements().providerError);
  setText(elements().providerResult, '');
  refreshProviderSection();
  providerInput(`notify-llm-provider-name-${NEW_PROVIDER_ID}`)?.focus?.();
}

function cancelProviderEdit() {
  if (busy || editingProvider === null) return;
  editingProvider = null;
  providerDraft = null;
  providerKeys.clear();
  expandedModels.clear();
  hideError(elements().providerError);
  refreshProviderSection();
}

function deleteProvider(key) {
  if (busy || !view?.ready || editingProvider !== null) return;
  const provider = view.providers.find(item => providerKey(item) === key);
  if (!provider || !provider.id) return;
  if (typeof window !== 'undefined' && typeof window.confirm === 'function'
    && !window.confirm(`删除提供商「${providerLabel(provider)}」？已保存的 API 密钥也会一起删除。`)) return;
  const providers = providerTableAfterDelete(view.providers, provider.id);
  submitProviderTable(providers, new Map(), '提供商已删除', { validate: false });
}

function restoreProviderModels(key) {
  if (busy) return;
  const provider = draftProvider(key);
  const preset = providerPreset(provider);
  if (!provider || !preset) return;
  collectProviderDom(key);
  provider.models = preset.models.map(normalizeModel);
  expandedModels.clear();
  refreshProviderSection();
  markDirty();
}

function addProviderModel(key) {
  if (busy) return;
  collectProviderDom(key);
  const provider = draftProvider(key);
  if (!provider || provider.models.length >= LLM_MAX_MODELS) return;
  provider.models.push(normalizeModel({}));
  expandedModels.add(`${key}:${provider.models.length - 1}`);
  refreshProviderSection();
  markDirty();
}

function removeProviderModel(key, modelIndex) {
  if (busy) return;
  collectProviderDom(key);
  const provider = draftProvider(key);
  if (!provider) return;
  provider.models.splice(modelIndex, 1);
  expandedModels.clear();
  refreshProviderSection();
  markDirty();
}

function toggleProviderEfforts(key, modelIndex) {
  if (busy) return;
  collectProviderDom(key);
  const tag = `${key}:${modelIndex}`;
  if (expandedModels.has(tag)) expandedModels.delete(tag);
  else expandedModels.add(tag);
  refreshProviderSection();
}

function addProviderEffort(key, modelIndex) {
  if (busy) return;
  collectProviderDom(key);
  const provider = draftProvider(key);
  const model = provider?.models[modelIndex];
  if (!model || model.efforts.length >= LLM_MAX_EFFORTS) return;
  model.efforts.push({ id: '', kind: { kind: 'level', value: '' } });
  expandedModels.add(`${key}:${modelIndex}`);
  refreshProviderSection();
  markDirty();
}

function removeProviderEffort(key, modelIndex, effortIndex) {
  if (busy) return;
  collectProviderDom(key);
  const model = draftProvider(key)?.models[modelIndex];
  if (!model) return;
  model.efforts.splice(effortIndex, 1);
  expandedModels.add(`${key}:${modelIndex}`);
  refreshProviderSection();
  markDirty();
}

function setBusy(next) {
  busy = next;
  const els = elements();
  if (els.saveConfig) els.saveConfig.disabled = next || !view?.ready || editingProvider !== null;
  if (els.providerAdd) els.providerAdd.disabled = next || !view?.ready || editingProvider !== null;
  setPersonaControls(next || !view?.ready);
  setStickerControls(next || !view?.ready);
}

async function saveConfig() {
  if (busy || !view?.ready) return;
  const els = elements();
  hideError(els.configError);
  const patch = llmPatch({
    enabled: document.getElementById(IDS.enabled)?.checked === true,
    switches: {
      episodic: checkedSwitch('episodic'),
      members: checkedSwitch('members'),
      auto: checkedSwitch('auto'),
      direct: checkedSwitch('direct'),
      knowledge: checkedSwitch('knowledge'),
      stickers: checkedSwitch('stickers'),
    },
    model: els.model?.value || '',
    pins: parsePins(els.pins?.value),
  });
  const problems = validateLlmPatch(patch);
  if (problems.length) {
    showError(els.configError, problems[0]);
    return;
  }
  busy = true;
  setBusy(true);
  setText(els.configResult, '正在保存群助手设置…');
  try {
    const result = await putJson('/api/notify', { config: { llm: patch }, expected_revision: view.revision });
    const saved = result?.data;
    if (!saved || !llmPatchMatches(patch, saved.config?.llm)) {
      setBusy(false);
      setText(els.configResult, '保存未确认生效（可能已被其他节点更新），正在重新读取…');
      showNotification('群助手设置未确认生效，已重新读取', 'warning');
      await reloadPanel();
      return;
    }
    view = llmView(saved);
    dirty = false;
    renderLlmInto(document, elements(), view, { busy: false, dirty: false });
    setText(els.configResult, '群助手设置已保存');
    showNotification('群助手设置已保存', 'success');
    setBusy(false);
    await reloadPanel();
  } catch (error) {
    setBusy(false);
    if (isConflict(error)) {
      setText(els.configResult, '设置已在其他节点更新，正在重新读取…');
      showNotification('群助手设置冲突，已重新读取', 'warning');
      await reloadPanel();
    } else {
      showError(els.configError, errorMessage(error));
    }
  }
}

async function saveProviderEditor(key) {
  if (busy || !view?.ready || editingProvider !== key) return;
  collectProviderDom(key);
  const providers = (providerDraft || []).map(cloneProvider);
  const problems = validateProviders(providers);
  if (problems.length) {
    showError(elements().providerError, problems[0]);
    return;
  }
  await submitProviderTable(providers, new Map(providerKeys), '提供商已保存');
}

// 保存 = 一次 PUT；成功后直接用响应回读并收起卡片，不再额外 GET。
async function submitProviderTable(providers, keys, successText, options = {}) {
  if (busy || !view?.ready) return false;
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
  if (Number.isSafeInteger(view.revision)) body.expected_revision = view.revision;
  if (Number.isSafeInteger(view.secretRevision)) body.expected_secret_revision = view.secretRevision;
  busy = true;
  setBusy(true);
  setText(els.providerResult, '正在保存提供商…');
  try {
    const response = await putJson('/api/notify/llm/providers', body);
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
      setText(els.providerResult, '保存未确认生效（可能与其他页签冲突），正在重新读取…');
      showNotification('提供商保存未确认生效，已重新读取', 'warning');
      busy = false;
      setBusy(false);
      await reloadPanel();
      return false;
    }
    view.providers = saved.providers;
    if (saved.revision !== null) view.revision = saved.revision;
    if (saved.secretRevision !== null) view.secretRevision = saved.secretRevision;
    editingProvider = null;
    providerDraft = null;
    providerKeys.clear();
    expandedModels.clear();
    dirty = false;
    renderLlmInto(document, elements(), view, { busy: false, dirty: false });
    setText(els.providerResult, successText);
    showNotification(successText, 'success');
    busy = false;
    setBusy(false);
    await reloadPanel();
    return true;
  } catch (error) {
    busy = false;
    setBusy(false);
    if (isConflict(error)) {
      setText(els.providerResult, providerErrorMessage(error));
      showNotification('提供商列表已在另一个页签更新，已重新读取', 'warning');
      await reloadPanel();
    } else {
      showError(els.providerError, providerErrorMessage(error));
      setText(els.providerResult, '');
    }
    return false;
  }
}

async function deleteMemory(localId) {
  if (busy || !view?.ready) return;
  const els = elements();
  hideError(els.memoryError);
  if (localId === null || localId === undefined) {
    if (typeof window !== 'undefined' && typeof window.confirm === 'function'
      && !window.confirm('清空所有群的情景记忆？此操作不可撤销。')) return;
  }
  busy = true;
  setBusy(true);
  try {
    await deleteJson(memoryDeletePath(localId));
    showNotification(localId === null || localId === undefined ? '已清空情景记忆' : '已删除本群的情景记忆', 'success');
    setBusy(false);
    await reloadPanel();
  } catch (error) {
    setBusy(false);
    showError(els.memoryError, errorMessage(error));
  }
}

function memberDeleteErrorMessage(error) {
  const data = error?.body?.data || {};
  if (data.code === 'invalid_field') {
    return data.field === 'key'
      ? '这条成员档案的标识已失效，请点「重新读取」后再试。'
      : '这个群的编号无效，请点「重新读取」后再试。';
  }
  return errorMessage(error);
}

async function deleteMember(localId, key, label) {
  if (busy || !view?.ready) return;
  const els = elements();
  hideError(els.memberError);
  busy = true;
  setBusy(true);
  try {
    const result = await deleteJson(memberDeletePath(localId, key));
    const revision = intOr(result?.data?.revision, null);
    if (revision !== null) view.revision = revision;
    showNotification(`已删除「${label || '群友'}」的成员档案`, 'success');
    setBusy(false);
    await reloadPanel();
  } catch (error) {
    setBusy(false);
    showError(els.memberError, memberDeleteErrorMessage(error));
  }
}

// ---------- 表情包：交互 ----------

// 上传不是 JSON：body 直接是图片字节，Content-Type 跟着文件类型走。
// 失败时服务端会给稳定的 code，错误行优先翻成固定文案，避免只看到浏览器原文。
async function uploadSticker() {
  if (busy || !view?.ready) return;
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
  if (!file) {
    showError(els.stickerError, '先选一张图片。');
    return;
  }
  busy = true;
  setBusy(true);
  try {
    const result = await fetchWithWebUiAuth(
      stickerUploadPath(name),
      {
        method: 'POST',
        headers: { 'Content-Type': file.type || 'application/octet-stream' },
        body: file,
      },
      readJsonApiResponse,
    );
    if (!result?.data?.sticker?.file) throw new Error('服务器没有返回表情包信息。');
    if (els.stickerName) els.stickerName.value = '';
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
  if (busy || !view?.ready) return;
  const els = elements();
  hideError(els.stickerError);
  if (typeof window !== 'undefined' && typeof window.confirm === 'function'
    && !window.confirm(`删除表情包「${name || '未命名'}」？`)) return;
  busy = true;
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

// ---------- 人格卡：交互 ----------

function personaDirtyNow() {
  return personaDirtyFrom(elements(), view?.personas);
}

function refreshPersonaDirty() {
  const els = elements();
  if (!els) return;
  setHidden(els.personaDirty, !personaDirtyNow());
  if (personaEditor.open) {
    setText(els.personaEditorTitle, personaEditor.id
      ? `正在编辑：${els.personaName?.value.trim() || '未命名'}`
      : '新建人格卡');
  }
}

function personaLocalError(message) {
  return { body: { data: { message } } };
}

function confirmPersonaDiscard() {
  if (!personaDirtyNow()) return true;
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
  personaEditor = { open: false, id: '' };
  const els = elements();
  if (els.personaName) els.personaName.value = '';
  if (els.personaContent) els.personaContent.value = '';
  setText(els.personaEditorTitle, '新建人格卡');
  setHidden(els.personaDirty, true);
}

function beginPersonaEdit(id, name, content) {
  personaEditor = { open: true, id };
  const els = elements();
  if (els.personaName) els.personaName.value = name;
  if (els.personaContent) els.personaContent.value = content;
  hideError(els.personaError);
  setText(els.personaResult, '');
  refreshPersonaDirty();
  els.personaName?.focus?.();
}

function editPersona(id) {
  if (busy || !view?.ready) return;
  const card = (view.personas?.cards || []).find(item => item.id === id);
  if (!card) return;
  if (!confirmPersonaDiscard()) return;
  beginPersonaEdit(card.id, card.name, card.content);
}

function openNewPersona() {
  if (busy || !view?.ready) return;
  if (!confirmPersonaDiscard()) return;
  beginPersonaEdit('', '', '');
}

function openCopyPersona() {
  if (busy || !view?.ready) return;
  if (!confirmPersonaDiscard()) return;
  const draft = personaCopyDraft(view.personas);
  beginPersonaEdit('', draft.name, draft.content);
}

function cancelPersonaEdit() {
  if (busy) return;
  if (!confirmPersonaDiscard()) return;
  clearPersonaEditor();
  const els = elements();
  hideError(els.personaError);
  setText(els.personaResult, '已取消编辑。');
}

async function runPersonaSave(cards, defaultId, successText) {
  if (busy || !view?.ready) return false;
  const els = elements();
  hideError(els.personaError);
  const problems = validatePersonaCards(cards, defaultId);
  if (problems.length) {
    showPersonaError(els, personaLocalError(problems[0]));
    return false;
  }
  busy = true;
  setBusy(true);
  setText(els.personaResult, '正在保存人格卡…');
  try {
    const saved = await submitPersonaTable(view.personas, cards, defaultId);
    // 直接采用服务端回读的真值：新卡的 id 由这里变成 c2 之类。
    view.personas = saved;
    personaDraftDefault = null;
    clearPersonaEditor();
    busy = false;
    setBusy(false);
    // 只重画人格卡，别顺手把旁边未保存的中转 / 置顶输入框冲掉。
    renderPersonaInto(document, elements(), view.personas, { busy: false, ready: true });
    setText(els.personaResult, successText);
    showNotification(successText, 'success');
    return true;
  } catch (error) {
    busy = false;
    setBusy(false);
    // 失败路径不改 view / revision：409 时 submitPersonaTable 原样抛出。
    showPersonaError(els, error);
    if (isConflict(error)) {
      // 服务端已有更新版本，按约定重新读取；编辑器里的草稿留在输入框里，不回填。
      await reloadPanel();
      setText(els.personaResult, '已重新读取人格卡，请确认后重试。');
      showPersonaError(els, error);
    }
    return false;
  }
}

async function savePersonaEditor() {
  if (busy || !view?.ready) return;
  const els = elements();
  const name = els.personaName?.value.trim() || '';
  const content = els.personaContent?.value ?? '';
  const cards = (view.personas?.cards || []).map(card => ({ ...card }));
  let successText = '人格卡已新建';
  if (personaEditor.id) {
    const index = cards.findIndex(card => card.id === personaEditor.id);
    if (index === -1) {
      showPersonaError(els, personaLocalError('这张人格卡已被删除，请重新读取。'));
      return;
    }
    cards[index] = { ...cards[index], name, content };
    successText = '人格卡已保存';
  } else {
    if (cards.length >= LLM_MAX_PERSONAS) {
      showPersonaError(els, personaLocalError(`人格卡最多 ${LLM_MAX_PERSONAS} 张。`));
      return;
    }
    cards.push({ id: '', name, content, updated_at: 0 });
  }
  await runPersonaSave(cards, els.personaDefault?.value || '', successText);
}

async function saveDefaultPersona() {
  if (busy || !view?.ready) return;
  if (!confirmPersonaDiscard()) return;
  const els = elements();
  const cards = (view.personas?.cards || []).map(card => ({ ...card }));
  await runPersonaSave(cards, els.personaDefault?.value || '', '默认人格卡已保存');
}

async function setDefaultPersona(id) {
  if (busy || !view?.ready) return;
  if (!confirmPersonaDiscard()) return;
  const cards = (view.personas?.cards || []).map(card => ({ ...card }));
  await runPersonaSave(cards, id, '默认人格卡已切换');
}

async function deletePersona(id) {
  if (busy || !view?.ready) return;
  const card = (view.personas?.cards || []).find(item => item.id === id);
  if (!card) return;
  if (!confirmPersonaDiscard()) return;
  if (!confirmPersona(`删除人格卡「${card.name || '未命名'}」？`)) return;
  const els = elements();
  const selected = els.personaDefault?.value || '';
  const next = personaTableAfterDelete(view.personas, id, selected);
  await runPersonaSave(next.cards, next.default_id, '人格卡已删除');
}

async function reloadPersonas() {
  if (busy) return;
  if (!confirmPersonaDiscard()) return;
  clearPersonaEditor();
  personaDraftDefault = null;
  const els = elements();
  setText(els.personaResult, '正在重新读取人格卡…');
  await reloadPanel();
  setText(els.personaResult, '已重新读取人格卡。');
}

function wire() {
  const els = elements();
  if (!els.panel) return;
  els.enabled?.addEventListener('change', markDirty);
  els.pins?.addEventListener('input', () => {
    updatePinsCount(elements());
    markDirty();
  });
  els.model?.addEventListener('change', markDirty);
  els.saveConfig?.addEventListener('click', saveConfig);
  els.providerAdd?.addEventListener('click', beginProviderAdd);
  els.memoryClear?.addEventListener('click', () => deleteMemory(null));
  els.stickerFile?.addEventListener('change', () => {
    const file = els.stickerFile.files?.[0];
    if (!file) return;
    hideError(els.stickerError);
    if (String(els.stickerName?.value ?? '').trim()) return;
    if (els.stickerName) els.stickerName.value = stickerNameFromFile(file.name);
  });
  els.stickerAdd?.addEventListener('click', uploadSticker);
  els.personaDefault?.addEventListener('change', () => {
    personaDraftDefault = els.personaDefault.value || '';
    refreshPersonaDirty();
  });
  els.personaName?.addEventListener('input', () => {
    personaEditor.open = true;
    refreshPersonaDirty();
  });
  els.personaContent?.addEventListener('input', () => {
    personaEditor.open = true;
    refreshPersonaDirty();
  });
  els.personaSave?.addEventListener('click', savePersonaEditor);
  els.personaCancel?.addEventListener('click', cancelPersonaEdit);
  els.personaNew?.addEventListener('click', openNewPersona);
  els.personaCopy?.addEventListener('click', openCopyPersona);
  els.personaSaveDefault?.addEventListener('click', saveDefaultPersona);
  els.personaReload?.addEventListener('click', reloadPersonas);
}

export function initNotifyLlm(onReload) {
  if (initialized) return;
  const panel = document.getElementById(IDS.panel);
  if (!panel) return;
  initialized = true;
  reload = typeof onReload === 'function' ? onReload : null;
  wire();
  if (pendingData) {
    const data = pendingData;
    pendingData = null;
    notifyLlmUpdate(data);
  } else {
    renderLlmInto(document, elements(), view, { busy: false, dirty });
  }
}

// 由 notify.js 在每次 GET /api/notify 成功后调用（它已经拿到整份 view）。
export function notifyLlmUpdate(data) {
  if (!document.getElementById(IDS.panel)) return;
  if (!initialized) {
    pendingData = data;
    return;
  }
  view = llmView(data);
  dirty = false;
  renderLlmInto(document, elements(), view, { busy, dirty: false });
  const marker = document.getElementById(IDS.configDirty);
  if (marker) marker.hidden = true;
}

