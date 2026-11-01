// 群助手面板的 DOM 构建层：只按传进来的数据画界面，自己不存东西。
//
// 「正在编辑哪张卡」「展开了哪些模型目录」这类状态由调用方放进 `state`，
// 按钮点下去要做什么由调用方放进 `handlers`——两者都用可选调用，所以这一层
// 可以拿假 document 单独渲染，也可以在测试里不传回调。
import { formatUtc8 } from './notify-state.js';
import { POST_BOT_JUDGE_SECS_DEFAULT, normalizeTalk, talkBudgetLine, contextRows, llmReadiness, shortChars, AUTH_LABELS, IDS, LLM_ALIAS_MAX_CHARS, LLM_DECIDE_STYLES, LLM_AUTHS, LLM_EFFORT_BUDGET, LLM_EFFORT_CUSTOM, LLM_MAX_ALIASES, LLM_MAX_EFFORTS, LLM_MAX_MODELS, LLM_MAX_PINS, LLM_MAX_PIN_BYTES, LLM_MAX_PROVIDERS, LLM_PROTOCOLS, LLM_KNOWLEDGE_DELETE_CONFIRM, LLM_KNOWLEDGE_EMPTY, LLM_MAX_SEARCH_PROVIDERS, LLM_SEARCH_KIND_LABELS, LLM_SEARCH_KINDS, LLM_SWITCHES, LLM_THINKING_FORMATS, NEW_PROVIDER_ID, NEW_SEARCH_PROVIDER_ID, PERSONA_BUILTIN_ID, PROTOCOL_LABELS, THINKING_LABELS, cloneProvider, cloneSearchProvider, decidePercent, effort, effortChoices, filterModelCatalog, llmElements, llmPatch, llmPatchMatches, llmView, memberDeletePath, memberGroups, memoryDeletePath, memoryGroups, modelsMeta, normalizeDecide, normalizeKnowledgeDocs, normalizeMemberProfiles, normalizeModel, normalizePersonas, normalizeProvider, normalizeSearch, normalizeSearchProvider, off, parseAliases, parsePins, personaDefaultSelected, personaDraftDirty, personaEditorHeading, personaRows, personaSaveLabel, pinStats, providerErrorMessage, providerFromResponse, providerKey, providerLabel, providerPreset, providerTableAfterDelete, providersPayload, reasoningChoices, searchKindNeedsKey, searchProviderKey, searchProviderLabel, searchProviderReady, searchActiveIndex, searchProviderRole, LLM_SEARCH_PRIORITY_HELP, stickerDeletePath, stickerErrorMessage, stickerGroups, stickerNameFromFile, stickerPreviewPath, stickerUploadPath, validateLlmPatch, validateProviders, WAKE_KEYWORD_MAX_CHARS, WAKE_MAX_KEYWORDS, normalizeWake, parseWakeKeywords, wakeKeywordsText, groupReasonsByLayer, decisionStripRow, participationLayerLabel, PARTICIPATION_LAYER_ORDER, PARTICIPATION_POST_BOT_FOOTNOTE, PARTICIPATION_INFLIGHT_FOOTNOTE, LLM_PACKS_EMPTY, LLM_KNOWLEDGE_PREFER_LABEL, LLM_KNOWLEDGE_PREFER_HELP, LLM_KNOWLEDGE_PREFER_MISSING, knowledgePreferMissing, normalizeKnowledgePreferPacks, LLM_CAPTION_PREFER_LABEL, LLM_CAPTION_PREFER_HELP, LLM_CAPTION_PREFER_MISSING, captionPreferMissing, normalizeCaptionPreferPacks, LLM_KNOWLEDGE_SECTION_HELP, LLM_PACKS_IMPORT_HELP, normalizeKnowledgePreferDocs, normalizeCaptionPreferDocs, knowledgePreferDocsMissing, captionPreferDocsMissing, LLM_MEMORY_LAYER_ORDER, knowledgeProvenanceLabel, normalizePacks, defaultPackSelection, packFileSelectable, memoryLayerLabelsSafe, normalizeMemoryKnobs, normalizeMemorySummaryStats, memorySummarySoakLine, memorySummaryReasonTitle, LLM_MEMORY_WINDOW_SUMMARY_LABEL, LLM_MEMORY_WINDOW_SUMMARY_HELP, normalizeTools, normalizeKbStats, kbToolsMetaLine, LLM_KB_SEARCH_LABEL, LLM_KB_SEARCH_HELP, normalizeMemes, normalizeMemeStats, memeStatsLine, LLM_MEME_GLOSSARY_LABEL, LLM_MEME_GLOSSARY_HELP, LLM_MEME_LOOKUP_LABEL, LLM_MEME_LOOKUP_HELP, LLM_MEME_PLANE_HELP, LLM_MEME_EMPTY } from './notify-llm-view.js';

/// 显隐是渲染层最常用的一步；交互层也要用，所以放在模块顶层。
export function setHidden(el, hidden) {
  if (el) el.hidden = hidden;
}

/// 渲染层需要的可变状态：面板持有一份，测试里每次渲染现造一份。
export function createCardsState() {
  return {
    providerKeys: new Map(),
    expandedModels: new Set(),
    providerDraft: null,
    editingProvider: null,
    searchProviderKeys: new Map(),
    searchProviderDraft: null,
    editingSearchProvider: null,
    personaEditor: { open: false, mode: 'card', id: '' },
    personaDraftDefault: null,
  };
}

/// 把渲染函数绑到一份状态与一组回调上。
export function bindCards(state = createCardsState(), handlers = {}) {
  const elements = () => llmElements();


function setText(el, text) {
  if (el) el.textContent = text;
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

// 每个开关画进它那一页的容器；某页没有容器（旧页面、测试桩）就落回总表。
const SWITCH_HOMES = {
  overview: 'switches',
  gate: 'switchesGate',
  persona: 'switchesPersona',
  memory: 'switchesMemory',
  knowledge: 'switchesKnowledge',
};

function renderSwitches(doc, els, current, disabled) {
  const groups = new Map();
  for (const item of LLM_SWITCHES) {
    const container = els?.[SWITCH_HOMES[item.home]] || els?.switches;
    if (!container) continue;
    if (!groups.has(container)) groups.set(container, []);
    groups.get(container).push(item);
  }
  for (const [container, items] of groups) renderSwitchRows(doc, container, items, current, disabled);
}

function renderSwitchRows(doc, container, items, current, disabled) {
  const switches = current?.switches || {};
  container.replaceChildren(...items.map(item => {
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
    edit.addEventListener('click', () => handlers.beginProviderEdit?.(key));
    const remove = doc.createElement('button');
    remove.type = 'button';
    remove.id = `notify-llm-provider-delete-${key}`;
    remove.className = 'btn-ghost compact-btn btn-danger notify-llm-provider-delete';
    remove.textContent = '删除';
    remove.disabled = options.disabled === true || options.editing === true;
    remove.addEventListener('click', () => handlers.deleteProvider?.(key));
    actions.append(edit, remove);
    head.append(info, actions);
    card.append(head);
    if (editingHere) card.append(providerEditor(doc, provider, options));
    return card;
  });
}

function providerEditor(doc, provider, options = {}) {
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
  cancel.addEventListener('click', () => handlers.cancelProviderEdit?.());
  const save = doc.createElement('button');
  save.type = 'button';
  save.id = `notify-llm-provider-save-${key}`;
  save.className = 'btn-primary compact-btn notify-llm-provider-save';
  save.textContent = '保存';
  save.disabled = disabled;
  save.addEventListener('click', () => handlers.saveProviderEditor?.(key));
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
  keyHint.textContent = state.providerKeys.get(key) === null
    ? '保存后会清除已保存的密钥。'
    : state.providerKeys.has(key)
      ? '已输入新 Key（不会回显），保存后生效。'
      : provider.set
      ? '已配置：服务器只告诉你有没有存，不会回显。留空 = 保留；重新输入 = 替换。'
      : '未配置：输入 API Key 后保存；服务器不会回显已保存的 Key。';
  keyField.append(keyLabel, keyInput, keyHint);
  if (provider.set || state.providerKeys.get(key) === null) {
    const clear = doc.createElement('button');
    clear.type = 'button';
    clear.id = `notify-llm-provider-clear-key-${key}`;
    clear.className = 'btn-ghost compact-btn btn-danger notify-llm-provider-clear-key';
    clear.textContent = '清除已保存的密钥';
    clear.disabled = disabled;
    clear.addEventListener('click', () => {
      state.providerKeys.set(key, null);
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
  const fetchModels = doc.createElement('button');
  fetchModels.type = 'button';
  fetchModels.id = `notify-llm-provider-fetch-models-${key}`;
  fetchModels.className = 'btn-ghost compact-btn notify-llm-provider-fetch-models';
  fetchModels.textContent = '获取可用模型';
  fetchModels.disabled = disabled;
  fetchModels.addEventListener('click', () => handlers.openModelPicker?.(key));
  const restore = doc.createElement('button');
  restore.type = 'button';
  restore.id = `notify-llm-provider-restore-${key}`;
  restore.className = 'btn-ghost compact-btn notify-llm-provider-restore';
  restore.textContent = '恢复默认模型';
  restore.disabled = disabled || !preset;
  restore.addEventListener('click', () => handlers.restoreProviderModels?.(key));
  tools.append(fetchModels, restore);
  board.append(title, meta, tools);
  section.append(board);

  const list = doc.createElement('div');
  list.className = 'notify-llm-model-list';
  list.id = `notify-llm-provider-models-${key}`;
  list.replaceChildren(...provider.models.map((model, index) => modelRow(doc, key, model, index, disabled, state.expandedModels.has(`${key}:${index}`))));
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
  addModel.addEventListener('click', () => handlers.addProviderModel?.(key));
  section.append(addModel);
  editor.append(section);
  return editor;
}

function effortRow(doc, key, modelIndex, item, effortIndex, disabled) {
  const row = doc.createElement('div');
  row.className = 'notify-llm-effort-row';
  row.dataset.effortIndex = String(effortIndex);
  const choice = effortChoices(item);
  const kind = selectInput(doc, `notify-llm-effort-kind-${key}-${modelIndex}-${effortIndex}`, 'notify-llm-effort-kind',
    choice.values, choice.labels, choice.selected);
  kind.setAttribute('aria-label', '档位名');
  kind.disabled = disabled;
  const customId = textInput(doc, `notify-llm-effort-id-${key}-${modelIndex}-${effortIndex}`, 'notify-llm-effort-id', item.id, 'minimal');
  customId.maxLength = 32;
  const customField = compactField(doc, customId.id, '自定义档位名', customId, 'notify-llm-effort-field');
  const value = doc.createElement('input');
  value.type = 'text';
  value.id = `notify-llm-effort-value-${key}-${modelIndex}-${effortIndex}`;
  value.className = 'notify-llm-effort-value';
  value.value = item.kind.kind === 'off' ? '' : String(item.kind.value ?? '');
  const valueField = compactField(doc, value.id, 'API 参数值', value, 'notify-llm-effort-field');
  const offHint = doc.createElement('span');
  offHint.className = 'notify-llm-effort-off-hint';
  offHint.textContent = '关闭思考，不需要参数值';
  const sync = () => {
    const selection = kind.value;
    const custom = selection === LLM_EFFORT_CUSTOM;
    const budget = selection === LLM_EFFORT_BUDGET;
    const offMode = selection === 'off';
    customField.hidden = !custom;
    customId.disabled = disabled || !custom;
    if (!custom) customId.value = budget ? (item.id || 'budget') : selection;
    valueField.hidden = offMode;
    value.disabled = disabled || offMode;
    value.placeholder = budget ? '4096' : 'low';
    value.inputMode = budget ? 'numeric' : '';
    offHint.hidden = !offMode;
  };
  let previous = choice.selected;
  kind.addEventListener('change', () => {
    const selection = kind.value;
    if (selection !== previous) {
      if (selection === 'off') value.value = '';
      else if (selection === LLM_EFFORT_BUDGET) value.value = '';
      else if (selection !== LLM_EFFORT_CUSTOM) value.value = selection;
    }
    previous = selection;
    sync();
  });
  sync();
  const remove = doc.createElement('button');
  remove.type = 'button';
  remove.className = 'btn-ghost compact-btn btn-danger notify-llm-effort-remove';
  remove.textContent = '删除';
  remove.disabled = disabled;
  remove.addEventListener('click', () => handlers.removeProviderEffort?.(key, modelIndex, effortIndex));
  row.append(
    compactField(doc, kind.id, '档位名', kind, 'notify-llm-effort-field'),
    customField,
    valueField,
    offHint,
    remove,
  );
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
  const choices = reasoningChoices(model);
  const reasoning = selectInput(doc, `notify-llm-model-reasoning-${key}-${modelIndex}`, 'notify-llm-model-reasoning',
    choices.map(choice => choice.value), Object.fromEntries(choices.map(choice => [choice.value, choice.label])), model.reasoning);
  reasoning.addEventListener('change', () => handlers.changeProviderReasoning?.(key, modelIndex, reasoning.value));
  const effortButton = doc.createElement('button');
  effortButton.type = 'button';
  effortButton.id = `notify-llm-model-efforts-${key}-${modelIndex}`;
  effortButton.className = 'btn-ghost compact-btn notify-llm-effort-toggle';
  effortButton.textContent = `思考档 ${model.efforts.length} 档`;
  effortButton.setAttribute('aria-expanded', expanded ? 'true' : 'false');
  effortButton.disabled = disabled;
  effortButton.addEventListener('click', () => handlers.toggleProviderEfforts?.(key, modelIndex));
  const remove = doc.createElement('button');
  remove.type = 'button';
  remove.id = `notify-llm-model-remove-${key}-${modelIndex}`;
  remove.className = 'btn-ghost compact-btn btn-danger notify-llm-model-remove';
  remove.textContent = '删除';
  remove.disabled = disabled;
  remove.addEventListener('click', () => handlers.removeProviderModel?.(key, modelIndex));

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
  title.textContent = '思考档：off 不需要参数值；普通档位填档位名与 API 参数值；预算档填 token 数。';
  head.append(title);
  table.append(head);
  table.append(...model.efforts.map((item, index) => effortRow(doc, key, modelIndex, item, index, disabled)));
  const add = doc.createElement('button');
  add.type = 'button';
  add.id = `notify-llm-effort-add-${key}-${modelIndex}`;
  add.className = 'btn-ghost compact-btn notify-llm-effort-add';
  add.textContent = '+ 添加档位';
  add.disabled = disabled || model.efforts.length >= LLM_MAX_EFFORTS;
  add.addEventListener('click', () => handlers.addProviderEffort?.(key, modelIndex));
  table.append(add);
  return table;
}

function setModalOpen(el, open) {
  if (!el) return;
  el.hidden = !open;
  el.classList?.toggle('hidden', !open);
}

function pickerItem(doc, model, selected, existing, onChange) {
  const label = doc.createElement('label');
  label.className = `notify-llm-picker-item${existing ? ' is-existing' : ''}`;
  const box = doc.createElement('input');
  box.type = 'checkbox';
  box.className = 'notify-llm-picker-check';
  box.value = model.id;
  box.checked = selected;
  box.disabled = existing;
  box.addEventListener('change', () => {
    handlers.togglePickerModel?.(model.id, box.checked);
    onChange?.();
  });
  const text = doc.createElement('span');
  text.className = 'notify-llm-picker-item-text';
  const name = doc.createElement('span');
  name.className = 'notify-llm-picker-name';
  name.textContent = model.name || model.id;
  text.append(name);
  if (model.name && model.name !== model.id) {
    const code = doc.createElement('span');
    code.className = 'notify-llm-picker-id notify-mono';
    code.textContent = model.id;
    text.append(code);
  }
  if (existing) {
    const tag = doc.createElement('span');
    tag.className = 'cluster-badge notify-llm-picker-existing';
    tag.textContent = '已在目录';
    text.append(tag);
  }
  label.append(box, text);
  return label;
}

function renderModelPicker(doc, els, picker) {
  if (!els?.picker) return;
  const open = picker?.open === true;
  setModalOpen(els.picker, open);
  if (!open) return;
  const loading = picker.loading === true;
  const existing = picker.existing instanceof Set ? picker.existing : new Set(picker.existing || []);
  const selected = picker.selected instanceof Set ? picker.selected : new Set(picker.selected || []);
  const catalog = Array.isArray(picker.catalog) ? picker.catalog : [];
  const visible = filterModelCatalog(catalog, picker.query || '');
  const selectable = visible.filter(model => !existing.has(model.id));

  const refreshChrome = () => {
    const allSelected = selectable.length > 0 && selectable.every(model => selected.has(model.id));
    if (els.pickerAll) {
      els.pickerAll.disabled = loading || selectable.length === 0;
      els.pickerAll.textContent = allSelected ? '取消全选' : '全选';
    }
    setText(els.pickerCount, `已选 ${selected.size} 个；追加后最多 ${LLM_MAX_MODELS} 个模型`);
    if (els.pickerAdd) {
      els.pickerAdd.disabled = loading || selected.size === 0 || Boolean(picker.error);
      els.pickerAdd.textContent = selected.size ? `添加所选（${selected.size}）` : '添加所选';
    }
  };

  setText(els.pickerTitle, '获取可用模型');
  setText(els.pickerSummary, loading
    ? `正在向 ${picker.providerLabel || '这个地址'} 请求模型列表…`
    : `${picker.providerLabel || '这个地址'}：${catalog.length} 个可用模型`);
  if (els.pickerSearch && els.pickerSearch.value !== (picker.query || '')) {
    els.pickerSearch.value = picker.query || '';
  }
  if (els.pickerSearch) els.pickerSearch.disabled = loading;
  setText(els.pickerError, picker.error || '');
  setHidden(els.pickerError, !picker.error);
  refreshChrome();

  const rows = [];
  if (loading) {
    rows.push(pickerMessage(doc, '正在获取模型列表…'));
  } else if (picker.error) {
    rows.push(pickerMessage(doc, picker.error));
  } else if (!visible.length) {
    rows.push(pickerMessage(doc, catalog.length ? '没有匹配的模型。' : '这个地址没有返回模型。'));
  } else {
    rows.push(...visible.map(model => pickerItem(doc, model, selected.has(model.id), existing.has(model.id), refreshChrome)));
  }
  els.pickerList?.replaceChildren(...rows);
}

function pickerMessage(doc, text) {
  const p = doc.createElement('p');
  p.className = 'settings-help-text notify-llm-picker-empty';
  p.textContent = text;
  return p;
}

function renderProviders(doc, els, current, options = {}) {
  if (!els?.providerList) return;
  const disabled = options.disabled === true;
  const editing = options.editing === true;
  const providers = editing ? (state.providerDraft || []) : (current?.ready ? current.providers : []);
  els.providerList.replaceChildren(...providerRows(doc, providers, {
    disabled,
    editing,
    editingKey: state.editingProvider,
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

function updateAliasesCount(els) {
  if (!els.aliasesCount) return;
  const names = parseAliases(els.aliases?.value);
  const tooLong = names.filter(name => [...name].length > LLM_ALIAS_MAX_CHARS);
  const over = names.length > LLM_MAX_ALIASES || tooLong.length > 0;
  els.aliasesCount.textContent = over
    ? `超出上限：${names.length} / ${LLM_MAX_ALIASES} 个${tooLong.length ? ` · ${tooLong.length} 个太长` : ''}`
    : `${names.length} / ${LLM_MAX_ALIASES} 个`;
  els.aliasesCount.dataset.tone = over ? 'warn' : '';
}

function updateWakeKeywordCount(els) {
  if (!els?.wakeKeywordCount) return;
  const words = parseWakeKeywords(els.wakeKeywords?.value);
  const tooLong = words.some(word => [...word].length > WAKE_KEYWORD_MAX_CHARS);
  const over = words.length > WAKE_MAX_KEYWORDS || tooLong;
  els.wakeKeywordCount.textContent = `${words.length}/${WAKE_MAX_KEYWORDS}`;
  els.wakeKeywordCount.dataset.tone = over ? 'warn' : '';
}

function renderTalkInto(els, talk, disabled) {
  const selected = normalizeTalk(talk);
  for (const [value, radio] of [['quiet', els.talkQuiet], ['normal', els.talkNormal], ['chatty', els.talkChatty]]) {
    if (!radio) continue;
    radio.checked = value === selected;
    radio.disabled = disabled;
  }
  setText(els.talkBudget, talkBudgetLine(selected));
}

function renderWakeInto(doc, els, wake, disabled = false) {
  if (!els?.wakeName) return;
  const value = normalizeWake(wake);
  els.wakeName.checked = value.name;
  els.wakeName.disabled = disabled;
  if (els.wakeTopic) {
    els.wakeTopic.checked = value.topic;
    els.wakeTopic.disabled = disabled;
  }
  if (els.wakeKeywords) {
    els.wakeKeywords.value = wakeKeywordsText(value.keywords);
    els.wakeKeywords.disabled = disabled;
  }
  if (els.wakeChance) {
    els.wakeChance.value = String(value.permille);
    els.wakeChance.disabled = disabled;
  }
  updateWakeKeywordCount(els);
  if (els.wakeError) {
    els.wakeError.hidden = true;
    els.wakeError.textContent = '';
  }
}

function renderMemoryInto(doc, els, memory, disabled = false) {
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
    clear.addEventListener('click', () => handlers.deleteMemory?.(group.local_id));
    head.append(title, count, clear);

    const list = doc.createElement('ul');
    list.className = 'notify-llm-memory-list';
    list.replaceChildren(...group.items.map(item => {
      const row = doc.createElement('li');
      row.className = 'notify-llm-memory-item';
      const text = doc.createElement('span');
      text.className = 'notify-llm-memory-text';
      text.textContent = item.text;
      const mark = doc.createElement('span');
      mark.className = 'cluster-badge notify-llm-memory-importance';
      mark.textContent = `★${item.importance}`;
      mark.title = `重要度 ${item.importance}/5`;
      const at = doc.createElement('time');
      at.className = 'notify-llm-memory-time';
      at.textContent = item.expires_at > 0
        ? `${formatUtc8(item.at)} · ${formatUtc8(item.expires_at)} 到期`
        : formatUtc8(item.at);
      row.append(text, mark, at);
      return row;
    }));

    card.append(head, list);
    return card;
  }));
  setHidden(els.memoryEmpty, groups.length > 0);
  setText(els.memoryCount, `${groups.length} 个群 · ${Array.isArray(memory) ? memory.length : 0} 条`);
  if (els.memoryClear) els.memoryClear.disabled = disabled || !Array.isArray(memory) || memory.length === 0;
}

const PARTICIPATION_TRIGGERS = {
  mention: '@', reply: '引用', name: '名字', topic: '话题', chance: '概率', continue: '接着聊', judged: '判定',
};

function renderParticipationLegend(doc, els, layers) {
  if (!els?.participationLegend) return;
  const columns = Array.isArray(layers) && layers.length
    ? layers
    : groupReasonsByLayer([]);
  if (els.participationFootnote) {
    els.participationFootnote.textContent = PARTICIPATION_POST_BOT_FOOTNOTE;
    els.participationFootnote.hidden = false;
  }
  if (els.participationInflightFootnote) {
    els.participationInflightFootnote.textContent = PARTICIPATION_INFLIGHT_FOOTNOTE;
    els.participationInflightFootnote.hidden = false;
  }
  els.participationLegend.replaceChildren(...columns.filter(col => PARTICIPATION_LAYER_ORDER.includes(col.layer)).map(col => {
    const column = doc.createElement('div');
    column.className = 'notify-llm-gate-col';
    column.setAttribute('role', 'listitem');
    column.dataset.layer = col.layer;
    const title = doc.createElement('strong');
    title.className = 'notify-llm-gate-col-title';
    title.textContent = col.label || participationLayerLabel(col.layer);
    const list = doc.createElement('ul');
    list.className = 'notify-llm-gate-reasons';
    const reasons = Array.isArray(col.reasons) ? col.reasons : [];
    if (reasons.length === 0) {
      const empty = doc.createElement('li');
      empty.className = 'notify-llm-gate-reason is-empty';
      empty.textContent = '—';
      list.append(empty);
    } else {
      for (const item of reasons) {
        const li = doc.createElement('li');
        li.className = 'notify-llm-gate-reason';
        li.dataset.reason = item.reason;
        li.textContent = item.reason_zh || item.reason;
        list.append(li);
      }
    }
    column.append(title, list);
    return column;
  }));
}

// 概览的就绪清单：一排小按钮，点了跳到要配的那一页。
function renderReadiness(doc, els, current) {
  if (!els?.ready) return;
  if (current?.ready !== true) {
    els.ready.replaceChildren();
    return;
  }
  els.ready.replaceChildren(...llmReadiness(current).map(item => {
    const chip = doc.createElement('button');
    chip.type = 'button';
    chip.className = `notify-llm-ready-chip is-${item.state}`;
    chip.dataset.readyKey = item.key;
    chip.dataset.llmGoto = item.tab;
    const mark = doc.createElement('span');
    mark.className = 'notify-llm-ready-mark';
    mark.setAttribute('aria-hidden', 'true');
    mark.textContent = item.state === 'ok' ? '✓' : item.state === 'warn' ? '!' : '·';
    const text = doc.createElement('span');
    text.textContent = item.text;
    chip.append(mark, text);
    return chip;
  }));
}

// 「上一条回复带了什么」：每个群最近一次回复的参考分节与大小。
function renderContextInto(doc, els, context) {
  if (!els?.contextList) return;
  const rows = contextRows(context);
  if (els.contextEmpty) els.contextEmpty.hidden = rows.length > 0;
  els.contextList.replaceChildren(...rows.map(row => {
    const item = doc.createElement('li');
    item.className = 'notify-llm-context-row';
    item.dataset.localId = String(row.localId);
    const head = doc.createElement('div');
    head.className = 'notify-llm-context-head';
    const label = doc.createElement('strong');
    label.textContent = row.label;
    const meta = doc.createElement('span');
    meta.className = 'notify-llm-context-meta';
    const trigger = PARTICIPATION_TRIGGERS[row.trigger] || row.trigger || '—';
    meta.textContent = `${formatUtc8(row.at)} · ${trigger} · 共 ${shortChars(row.total)} 字`;
    head.append(label, meta);
    const chips = doc.createElement('div');
    chips.className = 'notify-llm-context-chips';
    chips.replaceChildren(...row.chips.map(chip => {
      const span = doc.createElement('span');
      span.className = 'notify-llm-context-chip';
      span.dataset.section = chip.key;
      span.textContent = chip.text;
      return span;
    }));
    item.append(head, chips);
    return item;
  }));
}

function renderParticipationInto(doc, els, participation, options = {}) {
  renderContextInto(doc, els, participation?.context);
  if (!els?.participationGroups && !els?.participationDecisions && !els?.participationLegend) return;
  const view = participation && typeof participation === 'object' ? participation : {};
  const groups = Array.isArray(view.groups) ? view.groups : [];
  const decisions = Array.isArray(view.decisions) ? view.decisions : [];
  const reasons = Array.isArray(view.reasons) ? view.reasons : [];
  const layers = Array.isArray(view.layers) && view.layers.length
    ? view.layers
    : groupReasonsByLayer(reasons);
  const now = Number.isInteger(view.now) ? view.now : Math.floor(Date.now() / 1000);
  setText(els.participationCount, `${groups.length} 个群 · ${decisions.length} 条决策`);

  renderParticipationLegend(doc, els, layers);

  if (els.participationGroups) {
    els.participationGroups.replaceChildren(...groups.map(group => {
      const row = doc.createElement('div');
      row.className = 'notify-llm-participation-group';
      row.dataset.localId = String(group.local_id);

      const head = doc.createElement('div');
      head.className = 'notify-llm-participation-head';
      const label = doc.createElement('strong');
      label.textContent = group.label || `群 ${group.local_id}`;
      const muted = group.muted_until > now;
      const state = doc.createElement('span');
      state.className = muted ? 'cluster-badge is-active' : 'cluster-badge';
      state.textContent = muted ? `静音到 ${formatUtc8(group.muted_until)}` : '未静音';
      head.append(label, state);
      if (group.post_bot_next === true) {
        const armed = doc.createElement('span');
        armed.className = 'cluster-badge is-active notify-llm-participation-armed';
        armed.textContent = '出站待判';
        head.append(armed);
      }
      if (group.inflight_followup === true) {
        const inflight = doc.createElement('span');
        inflight.className = 'cluster-badge is-active notify-llm-participation-inflight';
        inflight.textContent = '生成中续话';
        head.append(inflight);
      }
      if (muted) {
        const resume = doc.createElement('button');
        resume.type = 'button';
        resume.className = 'btn-ghost compact-btn notify-llm-participation-unmute';
        resume.textContent = '恢复';
        resume.disabled = options.disabled === true;
        resume.addEventListener('click', () => options.handlers?.unmuteGroup?.(group.local_id));
        head.append(resume);
      }

      const metrics = doc.createElement('div');
      metrics.className = 'notify-llm-participation-metrics';
      const judgedRate = group.judged === 0 ? 0 : group.judged_passed / group.judged;
      metrics.textContent = `${group.messages} 条消息 · 回复 ${group.replies}（${Number(group.replies_per_100 || 0).toFixed(1)}/百条）`
        + ` · Continue ${Math.round(Number(group.continue_share || 0) * 100)}%`
        + ` · 判定 ${group.judged_passed}/${group.judged}（${Math.round(judgedRate * 100)}%）`;
      row.append(head, metrics);
      return row;
    }));
  }

  if (els.participationEmpty) els.participationEmpty.hidden = groups.length > 0 || decisions.length > 0;
  if (els.participationDecisions) {
    els.participationDecisions.replaceChildren(...decisions.map(item => {
      const strip = item.why != null
        ? item
        : decisionStripRow(item, reasons);
      const row = doc.createElement('li');
      row.className = 'notify-llm-decision';
      if (strip.layer) row.dataset.layer = strip.layer;
      if (strip.reason) row.dataset.reason = strip.reason;
      if (strip.pending) row.dataset.pending = '1';
      if (strip.sent) row.dataset.sent = '1';
      if (strip.post_bot_next) row.dataset.postBotNext = '1';
      if (strip.inflight_followup) row.dataset.inflightFollowup = '1';

      const time = doc.createElement('time');
      time.textContent = formatUtc8(strip.at);

      const who = doc.createElement('span');
      who.className = 'notify-llm-decision-group';
      who.textContent = strip.label || `群 ${strip.local_id}`;

      const trigger = doc.createElement('span');
      trigger.className = 'cluster-badge notify-llm-decision-trigger';
      trigger.textContent = PARTICIPATION_TRIGGERS[strip.trigger] || strip.trigger || '—';

      const judge = doc.createElement('span');
      judge.className = 'cluster-badge notify-llm-decision-judge';
      judge.textContent = strip.judge_label || '—';

      const send = doc.createElement('span');
      send.className = strip.sent
        ? 'cluster-badge is-active notify-llm-decision-send'
        : 'cluster-badge notify-llm-decision-send';
      send.textContent = strip.send_label || '未发';

      const why = doc.createElement('span');
      why.className = 'notify-llm-decision-why';
      why.textContent = strip.why || '—';

      const layer = doc.createElement('span');
      layer.className = 'notify-llm-decision-layer';
      layer.textContent = strip.layer ? participationLayerLabel(strip.layer) : '';
      layer.hidden = !strip.layer;

      row.append(time, who, trigger, judge, send, why, layer);
      // judge_no + post_bot_next keeps reason id; badge carries post-bot decline context.
      if (strip.post_bot_next) {
        const mark = doc.createElement('span');
        mark.className = 'cluster-badge notify-llm-decision-post-bot';
        mark.textContent = strip.reason === 'judge_no' ? '出站后不接' : '出站后';
        row.append(mark);
      }
      // Drain Force-Jev reuses post_bot_jev/judge_* + inflight_followup (no inflight_force_jev).
      if (strip.inflight_followup) {
        const mark = doc.createElement('span');
        mark.className = 'cluster-badge notify-llm-decision-inflight';
        mark.textContent = '生成中续话';
        row.append(mark);
      }
      if (Number.isInteger(strip.sampled_permille)) {
        const sampling = doc.createElement('span');
        sampling.className = 'notify-llm-decision-probability';
        sampling.textContent = `抽样 p=${(strip.sampled_permille / 1000).toFixed(2)}`;
        row.append(sampling);
      }
      if (Number.isInteger(strip.probability)) {
        const probability = doc.createElement('span');
        probability.className = 'notify-llm-decision-probability';
        probability.textContent = `判定 ${Math.round(strip.probability / 10)}%`;
        row.append(probability);
      }
      return row;
    }));
  }
}

function renderMembersInto(doc, els, members, disabled = false) {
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
      remove.addEventListener('click', () => handlers.deleteMember?.(item.local_id, item.key, item.label || '群友'));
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
function renderStickersInto(doc, els, items, disabled = false) {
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
      remove.addEventListener('click', () => handlers.deleteSticker?.(item.file, item.name));

      // 标签是可选检索词，可能一个都没有；用内联尺寸是因为 72px 的格子放不下
      // 现成的 .cluster-badge（它不换行）。
      const tags = doc.createElement('div');
      tags.className = 'notify-llm-sticker-tags';
      tags.setAttribute('style', 'display:flex;flex-wrap:wrap;gap:2px;margin-top:2px;max-width:72px;');
      tags.replaceChildren(...(item.tags || []).map(tag => {
        const badge = doc.createElement('span');
        badge.className = 'notify-llm-sticker-tag';
        badge.setAttribute('data-tag', tag);
        badge.setAttribute(
          'style',
          'padding:0 3px;border:1px solid var(--line);border-radius:6px;background:var(--surface-2);color:var(--text-dim);font-size:10px;line-height:1.5;white-space:normal;overflow-wrap:anywhere;',
        );
        badge.textContent = tag;
        return badge;
      }));
      if (!tags.children.length) tags.hidden = true;

      const edit = doc.createElement('button');
      edit.type = 'button';
      edit.className = 'btn-ghost compact-btn notify-llm-sticker-edit-tags';
      edit.textContent = '改标签';
      edit.title = `编辑表情包「${item.name}」的标签`;
      edit.disabled = disabled;
      edit.setAttribute('data-file', item.file);
      edit.setAttribute('aria-label', `编辑表情包「${item.name}」的标签`);
      edit.addEventListener('click', () => handlers.editStickerTags?.(item.file, item.name, item.tags || []));

      tile.append(image, remove, tags, edit);
      return tile;
    }));
    card.append(head, grid);
    return card;
  }));
  setHidden(els.stickerEmpty, groups.length > 0);
  setText(els.stickerCount, `${groups.length} 个名字 · ${total} 张`);
  for (const key of ['stickerName', 'stickerTags', 'stickerFile', 'stickerAdd']) {
    if (els[key]) els[key].disabled = disabled;
  }
}

// 内置卡和普通卡共用一套按钮外观，动作不同：内置卡没有删除，多了另存为与恢复默认。
const PERSONA_ACTION_BUTTONS = {
  edit: { className: 'notify-llm-persona-edit', label: '编辑' },
  saveAs: { className: 'notify-llm-persona-save-as', label: '另存为' },
  restore: { className: 'notify-llm-persona-restore', label: '恢复默认' },
  default: { className: 'notify-llm-persona-default-action', label: '设为默认' },
  delete: { className: 'notify-llm-persona-delete', label: '删除' },
};

function personaActionHandler(action, row) {
  switch (action) {
    case 'edit':
      return row.kind === 'builtin'
        ? () => handlers.editBuiltinPersona?.()
        : () => handlers.editPersona?.(row.id);
    case 'saveAs': return () => handlers.copyBuiltinPersona?.();
    case 'restore': return () => handlers.restoreBuiltinPersona?.();
    case 'default': return () => handlers.setDefaultPersona?.(row.id);
    case 'delete': return () => handlers.deletePersona?.(row.id);
    default: return null;
  }
}

function personaRow(doc, row, disabled) {
  const wrapper = doc.createElement('div');
  wrapper.className = row.kind === 'builtin'
    ? 'notify-llm-persona-row notify-llm-persona-row-builtin'
    : 'notify-llm-persona-row';
  wrapper.dataset.personaId = row.id;
  wrapper.dataset.personaKind = row.kind;
  wrapper.setAttribute('data-persona-id', row.id);
  wrapper.setAttribute('data-persona-kind', row.kind);

  const name = doc.createElement('strong');
  name.className = 'notify-llm-persona-name';
  name.textContent = row.name || '未命名';
  wrapper.append(name);

  if (row.kind === 'builtin') {
    const tag = doc.createElement('span');
    tag.className = 'cluster-badge notify-llm-persona-builtin-badge';
    tag.textContent = '内置';
    wrapper.append(tag);
  }
  if (row.isDefault) {
    const mark = doc.createElement('span');
    mark.className = 'cluster-badge is-active notify-llm-persona-default-badge';
    mark.textContent = '默认';
    wrapper.append(mark);
  }
  const metaText = row.subtitle || (row.updatedAt ? `更新于 ${formatUtc8(row.updatedAt)}` : '');
  if (metaText) {
    const meta = doc.createElement('span');
    meta.className = row.subtitle
      ? 'notify-llm-persona-meta notify-llm-persona-subtitle'
      : 'notify-llm-persona-meta';
    meta.textContent = metaText;
    wrapper.append(meta);
  }

  const actions = doc.createElement('div');
  actions.className = 'notify-llm-persona-actions';
  for (const action of row.actions || []) {
    const spec = PERSONA_ACTION_BUTTONS[action];
    const listener = personaActionHandler(action, row);
    if (!spec || !listener) continue;
    const button = doc.createElement('button');
    button.type = 'button';
    button.className = `btn-ghost compact-btn ${spec.className}`;
    button.textContent = spec.label;
    button.disabled = disabled || (action === 'default' && row.isDefault === true);
    button.addEventListener('click', listener);
    actions.append(button);
  }
  wrapper.append(actions);
  return wrapper;
}

function renderPersonaInto(doc, els, personas, options = {}) {
  if (!els?.personaDefault || !els?.personaList) return;
  const current = normalizePersonas(personas);
  const cards = current.cards;
  const disabled = options.busy === true || options.ready === false;
  const values = [PERSONA_BUILTIN_ID, ...cards.map(card => card.id)];
  let selected = personaDefaultSelected(current, state.personaDraftDefault);
  if (!values.includes(selected)) {
    // 选中的卡被别处删了：丢掉草稿，回到服务端的默认值。
    state.personaDraftDefault = null;
    selected = personaDefaultSelected(current, null);
  }
  const labels = { [PERSONA_BUILTIN_ID]: `内置卡：${current.builtin.name}` };
  for (const card of cards) labels[card.id] = card.name || '未命名';
  els.personaDefault.replaceChildren(...selectOptions(doc, values, labels, selected));
  els.personaDefault.value = selected;
  els.personaDefault.disabled = disabled;

  setText(els.personaCount, `共 ${cards.length + 1} 张`);
  els.personaList.replaceChildren(...personaRows(current).map(row => personaRow(doc, row, disabled)));
  setHidden(els.personaEmpty, cards.length > 0);
  setText(els.personaEditorTitle, personaEditorHeading(state.personaEditor, current));
  setText(els.personaSave, personaSaveLabel(state.personaEditor));
  // 编辑中的卡被删掉后回到新建态；内置卡与「另存为」不靠 id 定位，不动。
  if (state.personaEditor.mode === 'card' && state.personaEditor.id
    && !cards.some(card => card.id === state.personaEditor.id)) {
    state.personaEditor = { open: false, mode: 'card', id: '' };
    if (els.personaName) els.personaName.value = '';
    if (els.personaContent) els.personaContent.value = '';
    setText(els.personaEditorTitle, personaEditorHeading(state.personaEditor, current));
    setText(els.personaSave, personaSaveLabel(state.personaEditor));
  }
  setHidden(els.personaDirty, !personaDraftDirty(current, state.personaEditor, state.personaDraftDefault,
    els.personaName?.value ?? '', els.personaContent?.value ?? ''));

  for (const el of [els.personaName, els.personaContent, els.personaSave, els.personaCancel,
    els.personaNew, els.personaCopy, els.personaSaveDefault, els.personaReload]) {
    if (el) el.disabled = disabled;
  }
}

// ---------- 联网搜索 ----------

function searchProviderRows(doc, providers, activeId, options = {}) {
  const activeIndex = searchActiveIndex(providers, activeId);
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
    active.setAttribute('aria-label', '设为当前优先搜索源（其后已启用就绪源作备用）');
    active.addEventListener('change', () => handlers.setSearchActive?.(key));

    const ready = searchProviderReady(provider);
    const dot = doc.createElement('span');
    dot.className = ready ? 'notify-llm-provider-dot is-set' : 'notify-llm-provider-dot';
    dot.setAttribute('role', 'img');
    const readyLabel = ready
      ? '已就绪'
      : (searchKindNeedsKey(provider.kind) && !provider.key_set ? '未配置密钥，此源未就绪' : '未启用');
    dot.setAttribute('title', readyLabel);
    dot.setAttribute('aria-label', readyLabel);

    const name = doc.createElement('strong');
    name.className = 'notify-llm-provider-name';
    name.textContent = searchProviderLabel(provider);
    const tag = doc.createElement('span');
    tag.className = 'cluster-badge notify-llm-provider-tag';
    tag.textContent = LLM_SEARCH_KIND_LABELS[provider.kind] || provider.kind;
    info.append(active, dot, name, tag);
    // Role badge: 当前 = active; 备用 = ready AFTER active only; 前序 = ready BEFORE (no wrap).
    const badge = searchProviderRole(provider, index, activeIndex);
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
  enabledHelp.textContent = LLM_SEARCH_PRIORITY_HELP;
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
  const providers = Array.isArray(state.searchProviderDraft)
    ? state.searchProviderDraft.map(normalizeSearchProvider)
    : search.providers;
  const activeId = options.activeId ?? search.active_id;
  els.searchProviderList.replaceChildren(...searchProviderRows(doc, providers, activeId, {
    disabled,
    editing,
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
  if (els.searchEnabled) els.searchEnabled.disabled = disabled;
  if (els.searchUses) els.searchUses.disabled = disabled;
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

function renderKbToolsInto(els, current, options = {}) {
  if (!els?.kbSearchEnabled && !els?.kbSearchLabel && !els?.kbToolsMeta) return;
  const disabled = options.disabled === true || current?.ready !== true;
  const tools = normalizeTools(current?.tools);
  const stats = normalizeKbStats(current?.kbStats);
  if (els.kbSearchEnabled) {
    els.kbSearchEnabled.checked = tools.kb_search_enabled === true;
    els.kbSearchEnabled.disabled = disabled;
  }
  if (els.kbSearchLabel) setText(els.kbSearchLabel, LLM_KB_SEARCH_LABEL);
  if (els.kbSearchHelp) setText(els.kbSearchHelp, LLM_KB_SEARCH_HELP);
  if (els.kbToolsMaxUses) setText(els.kbToolsMaxUses, `每轮最多 ${tools.kb_max_uses} 次`);
  if (els.kbStatsOk) setText(els.kbStatsOk, `命中 ${stats.ok}`);
  if (els.kbStatsEmpty) setText(els.kbStatsEmpty, `空 ${stats.empty}`);
  if (els.kbStatsFail) setText(els.kbStatsFail, `失败 ${stats.fail}`);
  if (els.kbToolsMeta) {
    els.kbToolsMeta.setAttribute('title', kbToolsMetaLine(tools, stats));
    els.kbToolsMeta.dataset.ok = String(stats.ok);
    els.kbToolsMeta.dataset.empty = String(stats.empty);
    els.kbToolsMeta.dataset.fail = String(stats.fail);
    els.kbToolsMeta.dataset.maxUses = String(tools.kb_max_uses);
  }
  if (els.kbToolsSince) {
    setText(els.kbToolsSince, '自进程启动起累计，重启清零');
    setHidden(els.kbToolsSince, false);
  }
}

function renderMemeToolsInto(els, current, options = {}) {
  if (!els?.memeGlossaryEnabled && !els?.memeLookupEnabled && !els?.memePlaneHelp) return;
  const disabled = options.disabled === true || current?.ready !== true;
  const tools = normalizeTools(current?.tools);
  const stats = normalizeMemeStats(current?.memeStats);
  if (els.memeGlossaryEnabled) {
    els.memeGlossaryEnabled.checked = tools.meme_glossary_enabled === true;
    els.memeGlossaryEnabled.disabled = disabled;
  }
  if (els.memeLookupEnabled) {
    els.memeLookupEnabled.checked = tools.meme_lookup_enabled === true;
    els.memeLookupEnabled.disabled = disabled;
  }
  if (els.memeGlossaryLabel) setText(els.memeGlossaryLabel, LLM_MEME_GLOSSARY_LABEL);
  if (els.memeGlossaryHelp) setText(els.memeGlossaryHelp, LLM_MEME_GLOSSARY_HELP);
  if (els.memeLookupLabel) setText(els.memeLookupLabel, LLM_MEME_LOOKUP_LABEL);
  if (els.memeLookupHelp) setText(els.memeLookupHelp, LLM_MEME_LOOKUP_HELP);
  if (els.memePlaneHelp) setText(els.memePlaneHelp, LLM_MEME_PLANE_HELP);
  if (els.memeStatsOk) setText(els.memeStatsOk, `命中 ${stats.ok}`);
  if (els.memeStatsEmpty) setText(els.memeStatsEmpty, `空 ${stats.empty}`);
  if (els.memeStatsFail) setText(els.memeStatsFail, `失败 ${stats.fail}`);
  if (els.memeStats) {
    els.memeStats.setAttribute('title', memeStatsLine(stats));
    els.memeStats.dataset.ok = String(stats.ok);
    els.memeStats.dataset.empty = String(stats.empty);
    els.memeStats.dataset.fail = String(stats.fail);
  }
  if (els.memeStatsSince) {
    setText(els.memeStatsSince, '自进程启动起累计，重启清零');
    setHidden(els.memeStatsSince, false);
  }
}

function renderMemesInto(doc, els, current, options = {}) {
  renderMemeToolsInto(els, current, options);
  if (!els?.memeList) return;
  const disabled = options.disabled === true || current?.ready !== true;
  const memes = Array.isArray(current?.memes) ? current.memes : normalizeMemes(current?.memes);
  const groups = Array.isArray(current?.assistantGroups) ? current.assistantGroups : [];
  const editingId = String(options.editingId ?? els.memeEditId?.value ?? '').trim();
  setText(els.memeCount, String(memes.length));
  setText(els.memeEmpty, LLM_MEME_EMPTY);
  setHidden(els.memeEmpty, memes.length > 0);
  for (const key of ['memeTerm', 'memeMeaning', 'memeHowToReply', 'memeEnabled', 'memeScopeAll', 'memeScopeGroups', 'memeSave']) {
    if (els[key]) els[key].disabled = disabled;
  }
  if (els.memeCancel) {
    els.memeCancel.disabled = disabled;
    setHidden(els.memeCancel, !editingId);
  }
  if (els.memeSave) setText(els.memeSave, editingId ? '保存修改' : '添加梗词');

  if (els.memeScopeList) {
    const scopeGroups = els.memeScopeGroups?.checked === true;
    setHidden(els.memeScopeList, !scopeGroups);
    const selected = new Set();
    if (typeof els.memeScopeList.querySelectorAll === 'function') {
      for (const input of els.memeScopeList.querySelectorAll('.notify-llm-meme-scope-id:checked')) {
        selected.add(String(input.value));
      }
    }
    // Prefer options.scopeIds when re-rendering for edit fill.
    if (Array.isArray(options.scopeIds)) {
      selected.clear();
      for (const id of options.scopeIds) selected.add(String(id));
    }
    els.memeScopeList.replaceChildren(...groups.map(group => {
      const row = doc.createElement('label');
      row.className = 'notify-llm-check-row notify-llm-meme-scope-item';
      const input = doc.createElement('input');
      input.type = 'checkbox';
      input.value = String(group.local_id);
      input.disabled = disabled;
      input.className = 'notify-llm-meme-scope-id';
      input.setAttribute('data-local-id', String(group.local_id));
      input.checked = selected.has(String(group.local_id));
      const span = doc.createElement('span');
      span.textContent = group.label || `群 ${group.local_id}`;
      row.append(input, span);
      return row;
    }));
    if (!groups.length && scopeGroups) {
      const empty = doc.createElement('p');
      empty.className = 'settings-help-text';
      empty.textContent = '还没有启用助手的群。';
      els.memeScopeList.append(empty);
    }
  }

  els.memeList.replaceChildren(...memes.map(entry => {
    const row = doc.createElement('div');
    row.className = 'notify-llm-meme-row' + (entry.enabled ? '' : ' is-disabled');
    row.dataset.memeId = entry.id;
    const info = doc.createElement('div');
    info.className = 'notify-llm-meme-info';
    const title = doc.createElement('strong');
    title.textContent = entry.term || entry.id;
    const meta = doc.createElement('span');
    meta.className = 'settings-help-text';
    const bits = [entry.meaning || '', entry.scope_summary || ''];
    if (entry.how_to_reply) bits.push(`怎么接：${entry.how_to_reply}`);
    bits.push(entry.enabled ? '启用' : '停用');
    meta.textContent = bits.filter(Boolean).join(' · ');
    info.append(title, meta);
    const actions = doc.createElement('div');
    actions.className = 'notify-llm-meme-actions';
    const edit = doc.createElement('button');
    edit.type = 'button';
    edit.className = 'btn-ghost compact-btn notify-llm-meme-edit';
    edit.textContent = '编辑';
    edit.disabled = disabled;
    edit.addEventListener('click', () => handlers.editMeme?.(entry));
    const remove = doc.createElement('button');
    remove.type = 'button';
    remove.className = 'btn-ghost compact-btn btn-danger notify-llm-meme-delete';
    remove.textContent = '删除';
    remove.disabled = disabled;
    remove.addEventListener('click', () => handlers.deleteMeme?.(entry.id, entry.term || entry.id));
    actions.append(edit, remove);
    row.append(info, actions);
    return row;
  }));
}

function renderKnowledgeInto(doc, els, current, options = {}) {
  renderKbToolsInto(els, current, options);
  if (!els?.knowledgeList) return;
  const disabled = options.disabled === true || current?.ready !== true;
  const docs = Array.isArray(current?.knowledge) ? current.knowledge : normalizeKnowledgeDocs(current?.knowledge);
  const groups = Array.isArray(current?.assistantGroups) ? current.assistantGroups : [];
  const preferFromView = normalizeKnowledgePreferDocs(current?.knowledgePreferDocs);
  const captionPreferFromView = normalizeCaptionPreferDocs(current?.captionPreferDocs);
  setText(els.knowledgeCount, String(docs.length));
  setText(els.knowledgeEmpty, LLM_KNOWLEDGE_EMPTY);
  setHidden(els.knowledgeEmpty, docs.length > 0);
  if (els.knowledgeSectionHelp) setText(els.knowledgeSectionHelp, LLM_KNOWLEDGE_SECTION_HELP);
  if (els.packsImportHelp) setText(els.packsImportHelp, LLM_PACKS_IMPORT_HELP);
  if (els.knowledgeTitle) els.knowledgeTitle.disabled = disabled;
  if (els.knowledgeFile) els.knowledgeFile.disabled = disabled;
  if (els.knowledgeUpload) els.knowledgeUpload.disabled = disabled;
  if (els.knowledgeScopeAll) els.knowledgeScopeAll.disabled = disabled;
  if (els.knowledgeScopeGroups) els.knowledgeScopeGroups.disabled = disabled;

  if (els.knowledgeScopeList) {
    const scopeGroups = els.knowledgeScopeGroups?.checked === true;
    setHidden(els.knowledgeScopeList, !scopeGroups);
    els.knowledgeScopeList.replaceChildren(...groups.map(group => {
      const row = doc.createElement('label');
      row.className = 'notify-llm-check-row notify-llm-knowledge-scope-item';
      const input = doc.createElement('input');
      input.type = 'checkbox';
      input.value = String(group.local_id);
      input.disabled = disabled;
      input.className = 'notify-llm-knowledge-scope-id';
      input.setAttribute('data-local-id', String(group.local_id));
      const span = doc.createElement('span');
      span.textContent = group.label || `群 ${group.local_id}`;
      row.append(input, span);
      return row;
    }));
    if (!groups.length && scopeGroups) {
      const empty = doc.createElement('p');
      empty.className = 'settings-help-text';
      empty.textContent = '还没有启用助手的群。';
      els.knowledgeScopeList.append(empty);
    }
  }

  // Prefer drafts: if doc prefer checkboxes already in DOM (re-render while dirty), keep them;
  // otherwise bind from view. Knowledge and caption prefer are independent controls.
  let preferSet;
  const existingPreferInputs = typeof els.knowledgeList.querySelectorAll === 'function'
    ? els.knowledgeList.querySelectorAll('.notify-llm-doc-prefer-input')
    : [];
  if (existingPreferInputs.length > 0) {
    preferSet = new Set();
    for (const input of existingPreferInputs) {
      if (input.checked) preferSet.add(String(input.dataset.docId || input.value || '').trim());
    }
  } else {
    preferSet = new Set(preferFromView);
  }

  let captionPreferSet;
  const existingCaptionPreferInputs = typeof els.knowledgeList.querySelectorAll === 'function'
    ? els.knowledgeList.querySelectorAll('.notify-llm-doc-caption-prefer-input')
    : [];
  if (existingCaptionPreferInputs.length > 0) {
    captionPreferSet = new Set();
    for (const input of existingCaptionPreferInputs) {
      if (input.checked) captionPreferSet.add(String(input.dataset.docId || input.value || '').trim());
    }
  } else {
    captionPreferSet = new Set(captionPreferFromView);
  }

  const knowledgeMissing = knowledgePreferDocsMissing([...preferSet], docs);
  const captionMissing = captionPreferDocsMissing([...captionPreferSet], docs);
  const missingIds = [];
  const missingSeen = new Set();
  for (const id of [...knowledgeMissing, ...captionMissing]) {
    if (missingSeen.has(id)) continue;
    missingSeen.add(id);
    missingIds.push(id);
  }

  const docRows = docs.map(docItem => {
    const row = doc.createElement('div');
    row.className = 'notify-llm-knowledge-row';
    row.dataset.docId = docItem.id;
    const head = doc.createElement('div');
    head.className = 'notify-llm-knowledge-head';
    const info = doc.createElement('div');
    info.className = 'notify-llm-knowledge-info';
    const title = doc.createElement('strong');
    title.textContent = docItem.title || docItem.filename || docItem.id;
    const meta = doc.createElement('span');
    meta.className = 'settings-help-text';
    const provenance = knowledgeProvenanceLabel(docItem);
    meta.textContent = `${docItem.filename || ''} · ${docItem.bytes} 字节 · ${docItem.chunk_count} 段 · ${docItem.scope_summary}${provenance ? ` · ${provenance}` : ''}`;
    info.append(title, meta);
    const remove = doc.createElement('button');
    remove.type = 'button';
    remove.className = 'btn-ghost compact-btn btn-danger notify-llm-knowledge-delete';
    remove.textContent = '删除';
    remove.disabled = disabled;
    remove.addEventListener('click', () => handlers.deleteKnowledge?.(docItem.id, docItem.title || docItem.filename));
    head.append(info, remove);
    const preferRow = doc.createElement('div');
    preferRow.className = 'notify-llm-doc-prefer-row';
    const knowledgePreferLabel = doc.createElement('label');
    knowledgePreferLabel.className = 'notify-llm-check-row notify-llm-doc-prefer';
    const preferInput = doc.createElement('input');
    preferInput.type = 'checkbox';
    preferInput.className = 'notify-llm-doc-prefer-input';
    preferInput.value = docItem.id;
    preferInput.dataset.docId = docItem.id;
    preferInput.checked = preferSet.has(docItem.id);
    preferInput.disabled = disabled;
    preferInput.setAttribute('aria-label', `${LLM_KNOWLEDGE_PREFER_LABEL} ${docItem.title || docItem.filename || docItem.id}`);
    const preferSpan = doc.createElement('span');
    preferSpan.textContent = LLM_KNOWLEDGE_PREFER_LABEL;
    knowledgePreferLabel.append(preferInput, preferSpan);
    const captionPreferLabel = doc.createElement('label');
    captionPreferLabel.className = 'notify-llm-check-row notify-llm-doc-caption-prefer';
    const captionPreferInput = doc.createElement('input');
    captionPreferInput.type = 'checkbox';
    captionPreferInput.className = 'notify-llm-doc-caption-prefer-input';
    captionPreferInput.value = docItem.id;
    captionPreferInput.dataset.docId = docItem.id;
    captionPreferInput.checked = captionPreferSet.has(docItem.id);
    captionPreferInput.disabled = disabled;
    captionPreferInput.setAttribute('aria-label', `${LLM_CAPTION_PREFER_LABEL} ${docItem.title || docItem.filename || docItem.id}`);
    const captionPreferSpan = doc.createElement('span');
    captionPreferSpan.textContent = LLM_CAPTION_PREFER_LABEL;
    captionPreferLabel.append(captionPreferInput, captionPreferSpan);
    preferRow.append(knowledgePreferLabel, captionPreferLabel);
    row.append(head, preferRow);
    return row;
  });

  // Weak「未导入」rows for prefer_docs ids not in current list() (union; independent checkboxes).
  const missingRows = missingIds.map(id => {
    const row = doc.createElement('div');
    row.className = 'notify-llm-knowledge-row notify-llm-knowledge-missing';
    row.dataset.docId = id;
    const head = doc.createElement('div');
    head.className = 'notify-llm-knowledge-head';
    const info = doc.createElement('div');
    info.className = 'notify-llm-knowledge-info';
    const title = doc.createElement('strong');
    title.textContent = id;
    const badge = doc.createElement('span');
    badge.className = 'cluster-badge notify-llm-doc-missing-badge';
    badge.textContent = LLM_KNOWLEDGE_PREFER_MISSING;
    info.append(title, badge);
    head.append(info);
    const preferRow = doc.createElement('div');
    preferRow.className = 'notify-llm-doc-prefer-row';
    const inKnowledge = preferSet.has(id);
    const inCaption = captionPreferSet.has(id);
    if (inKnowledge) {
      const knowledgePreferLabel = doc.createElement('label');
      knowledgePreferLabel.className = 'notify-llm-check-row notify-llm-doc-prefer';
      const preferInput = doc.createElement('input');
      preferInput.type = 'checkbox';
      preferInput.className = 'notify-llm-doc-prefer-input';
      preferInput.value = id;
      preferInput.dataset.docId = id;
      preferInput.dataset.missing = '1';
      preferInput.checked = true;
      preferInput.disabled = disabled;
      preferInput.setAttribute('aria-label', `${LLM_KNOWLEDGE_PREFER_LABEL} ${id}（${LLM_KNOWLEDGE_PREFER_MISSING}）`);
      const preferSpan = doc.createElement('span');
      preferSpan.textContent = `${LLM_KNOWLEDGE_PREFER_LABEL}（${LLM_KNOWLEDGE_PREFER_MISSING}）`;
      knowledgePreferLabel.append(preferInput, preferSpan);
      preferRow.append(knowledgePreferLabel);
    }
    if (inCaption) {
      const captionPreferLabel = doc.createElement('label');
      captionPreferLabel.className = 'notify-llm-check-row notify-llm-doc-caption-prefer';
      const captionPreferInput = doc.createElement('input');
      captionPreferInput.type = 'checkbox';
      captionPreferInput.className = 'notify-llm-doc-caption-prefer-input';
      captionPreferInput.value = id;
      captionPreferInput.dataset.docId = id;
      captionPreferInput.dataset.missing = '1';
      captionPreferInput.checked = true;
      captionPreferInput.disabled = disabled;
      captionPreferInput.setAttribute('aria-label', `${LLM_CAPTION_PREFER_LABEL} ${id}（${LLM_CAPTION_PREFER_MISSING}）`);
      const captionPreferSpan = doc.createElement('span');
      captionPreferSpan.textContent = `${LLM_CAPTION_PREFER_LABEL}（${LLM_CAPTION_PREFER_MISSING}）`;
      captionPreferLabel.append(captionPreferInput, captionPreferSpan);
      preferRow.append(captionPreferLabel);
    }
    row.append(head, preferRow);
    return row;
  });

  els.knowledgeList.replaceChildren(...docRows, ...missingRows);
}

function renderPacksInto(doc, els, current, options = {}) {
  if (!els?.packsList) return;
  const disabled = options.disabled === true || current?.ready !== true;
  const packs = Array.isArray(current?.packs) ? current.packs : normalizePacks(current?.packs).packs;
  const groups = Array.isArray(current?.assistantGroups) ? current.assistantGroups : [];
  const preferFromView = normalizeKnowledgePreferPacks(current?.knowledgePreferPacks);
  const captionPreferFromView = normalizeCaptionPreferPacks(current?.captionPreferPacks);
  setText(els.packsCount, String(packs.length));
  setText(els.packsEmpty, LLM_PACKS_EMPTY);
  setHidden(els.packsEmpty, packs.length > 0);
  if (els.packsPreferHelp) setText(els.packsPreferHelp, LLM_KNOWLEDGE_PREFER_HELP);
  if (els.packsCaptionPreferHelp) setText(els.packsCaptionPreferHelp, LLM_CAPTION_PREFER_HELP);
  if (els.packsImport) els.packsImport.disabled = disabled || packs.length === 0;
  if (els.packsScopeAll) els.packsScopeAll.disabled = disabled;
  if (els.packsScopeGroups) els.packsScopeGroups.disabled = disabled;

  if (els.packsScopeList) {
    const scopeGroups = els.packsScopeGroups?.checked === true;
    setHidden(els.packsScopeList, !scopeGroups);
    els.packsScopeList.replaceChildren(...groups.map(group => {
      const row = doc.createElement('label');
      row.className = 'notify-llm-check-row notify-llm-packs-scope-item';
      const input = doc.createElement('input');
      input.type = 'checkbox';
      input.value = String(group.local_id);
      input.disabled = disabled;
      input.className = 'notify-llm-packs-scope-id';
      input.setAttribute('data-local-id', String(group.local_id));
      const span = doc.createElement('span');
      span.textContent = group.label || `群 ${group.local_id}`;
      row.append(input, span);
      return row;
    }));
    if (!groups.length && scopeGroups) {
      const empty = doc.createElement('p');
      empty.className = 'settings-help-text';
      empty.textContent = '还没有启用助手的群。';
      els.packsScopeList.append(empty);
    }
  }

  const previousFiles = new Set();
  if (typeof els.packsList.querySelectorAll === 'function') {
    for (const input of els.packsList.querySelectorAll('.notify-llm-pack-file-input:checked')) {
      previousFiles.add(`${input.dataset.packId}::${input.value}`);
    }
  }

  // Prefer drafts: if prefer checkboxes already in DOM (re-render while dirty), keep them;
  // otherwise bind from view. Knowledge and caption prefer are independent controls.
  let preferSet;
  const existingPreferInputs = typeof els.packsList.querySelectorAll === 'function'
    ? els.packsList.querySelectorAll('.notify-llm-pack-prefer-input')
    : [];
  if (existingPreferInputs.length > 0) {
    preferSet = new Set();
    for (const input of existingPreferInputs) {
      if (input.checked) preferSet.add(String(input.dataset.packId || input.value || '').trim());
    }
  } else {
    preferSet = new Set(preferFromView);
  }

  let captionPreferSet;
  const existingCaptionPreferInputs = typeof els.packsList.querySelectorAll === 'function'
    ? els.packsList.querySelectorAll('.notify-llm-pack-caption-prefer-input')
    : [];
  if (existingCaptionPreferInputs.length > 0) {
    captionPreferSet = new Set();
    for (const input of existingCaptionPreferInputs) {
      if (input.checked) captionPreferSet.add(String(input.dataset.packId || input.value || '').trim());
    }
  } else {
    captionPreferSet = new Set(captionPreferFromView);
  }

  const knowledgeMissing = knowledgePreferMissing([...preferSet], packs);
  const captionMissing = captionPreferMissing([...captionPreferSet], packs);
  const missingIds = [];
  const missingSeen = new Set();
  for (const id of [...knowledgeMissing, ...captionMissing]) {
    if (missingSeen.has(id)) continue;
    missingSeen.add(id);
    missingIds.push(id);
  }

  const packCards = packs.map(pack => {
    const card = doc.createElement('article');
    card.className = 'notify-llm-pack';
    card.dataset.packId = pack.id;
    const head = doc.createElement('header');
    head.className = 'notify-llm-pack-head';
    const title = doc.createElement('strong');
    title.className = 'notify-llm-pack-title';
    title.textContent = pack.title || pack.id;
    const meta = doc.createElement('span');
    meta.className = 'settings-help-text notify-llm-pack-meta';
    const bits = [`v${pack.version}`, `${pack.uploadable_count}/${pack.file_count} 可导入`];
    if (pack.attribution) bits.push(pack.attribution);
    meta.textContent = bits.join(' · ');
    head.append(title, meta);
    if (pack.description) {
      const desc = doc.createElement('p');
      desc.className = 'settings-help-text notify-llm-pack-desc';
      desc.textContent = pack.description;
      head.append(desc);
    }
    const preferRow = doc.createElement('div');
    preferRow.className = 'notify-llm-pack-prefer-row';
    const knowledgePreferLabel = doc.createElement('label');
    knowledgePreferLabel.className = 'notify-llm-check-row notify-llm-pack-prefer';
    const preferInput = doc.createElement('input');
    preferInput.type = 'checkbox';
    preferInput.className = 'notify-llm-pack-prefer-input';
    preferInput.value = pack.id;
    preferInput.dataset.packId = pack.id;
    preferInput.checked = preferSet.has(pack.id);
    preferInput.disabled = disabled;
    preferInput.setAttribute('aria-label', `${LLM_KNOWLEDGE_PREFER_LABEL} ${pack.title || pack.id}`);
    const preferSpan = doc.createElement('span');
    preferSpan.textContent = LLM_KNOWLEDGE_PREFER_LABEL;
    knowledgePreferLabel.append(preferInput, preferSpan);
    const captionPreferLabel = doc.createElement('label');
    captionPreferLabel.className = 'notify-llm-check-row notify-llm-pack-caption-prefer';
    const captionPreferInput = doc.createElement('input');
    captionPreferInput.type = 'checkbox';
    captionPreferInput.className = 'notify-llm-pack-caption-prefer-input';
    captionPreferInput.value = pack.id;
    captionPreferInput.dataset.packId = pack.id;
    captionPreferInput.checked = captionPreferSet.has(pack.id);
    captionPreferInput.disabled = disabled;
    captionPreferInput.setAttribute('aria-label', `${LLM_CAPTION_PREFER_LABEL} ${pack.title || pack.id}`);
    const captionPreferSpan = doc.createElement('span');
    captionPreferSpan.textContent = LLM_CAPTION_PREFER_LABEL;
    captionPreferLabel.append(captionPreferInput, captionPreferSpan);
    preferRow.append(knowledgePreferLabel, captionPreferLabel);
    head.append(preferRow);
    const list = doc.createElement('div');
    list.className = 'notify-llm-pack-files';
    const defaults = new Set(defaultPackSelection(pack));
    for (const file of pack.files) {
      const selectable = packFileSelectable(file);
      const row = doc.createElement(selectable ? 'label' : 'div');
      row.className = 'notify-llm-pack-file' + (selectable ? '' : ' is-skipped');
      if (!selectable) row.setAttribute('aria-disabled', 'true');
      if (selectable) {
        const input = doc.createElement('input');
        input.type = 'checkbox';
        input.className = 'notify-llm-pack-file-input';
        input.value = file.path;
        input.dataset.packId = pack.id;
        input.disabled = disabled;
        const key = `${pack.id}::${file.path}`;
        input.checked = previousFiles.has(key) || (!previousFiles.size && defaults.has(file.path));
        row.append(input);
      }
      const body = doc.createElement('span');
      body.className = 'notify-llm-pack-file-body';
      const name = doc.createElement('span');
      name.className = 'notify-llm-pack-file-name';
      name.textContent = file.title || file.path;
      const detail = doc.createElement('span');
      detail.className = 'settings-help-text';
      detail.textContent = selectable
        ? `${file.path} · ${file.bytes} 字节`
        : `${file.path} · ${file.skip_reason || '不可导入'}`;
      body.append(name, detail);
      row.append(body);
      list.append(row);
    }
    card.append(head, list);
    return card;
  });

  // Weak「未导入」rows for prefer ids not in local packs (union; independent checkboxes).
  const missingCards = missingIds.map(id => {
    const card = doc.createElement('article');
    card.className = 'notify-llm-pack notify-llm-pack-missing';
    card.dataset.packId = id;
    const head = doc.createElement('header');
    head.className = 'notify-llm-pack-head';
    const title = doc.createElement('strong');
    title.className = 'notify-llm-pack-title';
    title.textContent = id;
    const badge = doc.createElement('span');
    badge.className = 'cluster-badge notify-llm-pack-missing-badge';
    badge.textContent = LLM_KNOWLEDGE_PREFER_MISSING;
    head.append(title, badge);
    const preferRow = doc.createElement('div');
    preferRow.className = 'notify-llm-pack-prefer-row';
    const inKnowledge = preferSet.has(id);
    const inCaption = captionPreferSet.has(id);
    if (inKnowledge) {
      const knowledgePreferLabel = doc.createElement('label');
      knowledgePreferLabel.className = 'notify-llm-check-row notify-llm-pack-prefer';
      const preferInput = doc.createElement('input');
      preferInput.type = 'checkbox';
      preferInput.className = 'notify-llm-pack-prefer-input';
      preferInput.value = id;
      preferInput.dataset.packId = id;
      preferInput.dataset.missing = '1';
      preferInput.checked = true;
      preferInput.disabled = disabled;
      preferInput.setAttribute('aria-label', `${LLM_KNOWLEDGE_PREFER_LABEL} ${id}（${LLM_KNOWLEDGE_PREFER_MISSING}）`);
      const preferSpan = doc.createElement('span');
      preferSpan.textContent = `${LLM_KNOWLEDGE_PREFER_LABEL}（${LLM_KNOWLEDGE_PREFER_MISSING}）`;
      knowledgePreferLabel.append(preferInput, preferSpan);
      preferRow.append(knowledgePreferLabel);
    }
    if (inCaption) {
      const captionPreferLabel = doc.createElement('label');
      captionPreferLabel.className = 'notify-llm-check-row notify-llm-pack-caption-prefer';
      const captionPreferInput = doc.createElement('input');
      captionPreferInput.type = 'checkbox';
      captionPreferInput.className = 'notify-llm-pack-caption-prefer-input';
      captionPreferInput.value = id;
      captionPreferInput.dataset.packId = id;
      captionPreferInput.dataset.missing = '1';
      captionPreferInput.checked = true;
      captionPreferInput.disabled = disabled;
      captionPreferInput.setAttribute('aria-label', `${LLM_CAPTION_PREFER_LABEL} ${id}（${LLM_CAPTION_PREFER_MISSING}）`);
      const captionPreferSpan = doc.createElement('span');
      captionPreferSpan.textContent = `${LLM_CAPTION_PREFER_LABEL}（${LLM_CAPTION_PREFER_MISSING}）`;
      captionPreferLabel.append(captionPreferInput, captionPreferSpan);
      preferRow.append(captionPreferLabel);
    }
    head.append(preferRow);
    card.append(head);
    return card;
  });

  els.packsList.replaceChildren(...packCards, ...missingCards);

  if (els.packsPreferMissing) {
    if (knowledgeMissing.length) {
      setText(els.packsPreferMissing, `接话优选里有 ${knowledgeMissing.length} 个包本机未导入：${knowledgeMissing.join('、')}`);
      setHidden(els.packsPreferMissing, false);
    } else {
      setText(els.packsPreferMissing, '');
      setHidden(els.packsPreferMissing, true);
    }
  }
  if (els.packsCaptionPreferMissing) {
    if (captionMissing.length) {
      setText(els.packsCaptionPreferMissing, `开播附句优选里有 ${captionMissing.length} 个包本机未导入：${captionMissing.join('、')}`);
      setHidden(els.packsCaptionPreferMissing, false);
    } else {
      setText(els.packsCaptionPreferMissing, '');
      setHidden(els.packsCaptionPreferMissing, true);
    }
  }
}

function renderMemorySummarySoak(els, statsRaw) {
  if (!els?.memorySummaryOk && !els?.memorySummaryFail && !els?.memorySummarySkipped && !els?.memorySummarySoak) {
    return;
  }
  const stats = normalizeMemorySummaryStats(statsRaw);
  setText(els.memorySummaryOk, `成功 ${stats.ok}`);
  setText(els.memorySummaryFail, `失败 ${stats.fail}`);
  setText(els.memorySummarySkipped, `跳过 ${stats.skipped}`);
  if (els.memorySummarySoak) {
    const title = memorySummaryReasonTitle(stats) || memorySummarySoakLine(stats);
    els.memorySummarySoak.setAttribute('title', title);
    els.memorySummarySoak.dataset.ok = String(stats.ok);
    els.memorySummarySoak.dataset.fail = String(stats.fail);
    els.memorySummarySoak.dataset.skipped = String(stats.skipped);
  }
  if (els.memorySummarySoakSince) {
    // Muted note: counters are process-local; restart clears.
    setText(els.memorySummarySoakSince, '自进程启动起累计，重启清零');
    setHidden(els.memorySummarySoakSince, false);
  }
}

function renderMemoryKnobsInto(doc, els, current, options = {}) {
  if (!els?.memoryLayers && !els?.memoryShortTurns) return;
  const disabled = options.disabled === true || current?.ready !== true;
  const layers = memoryLayerLabelsSafe(current?.memoryLayers);
  const knobs = normalizeMemoryKnobs(current?.memoryKnobs);
  if (els.memoryLayers) {
    els.memoryLayers.replaceChildren(...LLM_MEMORY_LAYER_ORDER.map((id, index) => {
      const item = doc.createElement('li');
      item.className = 'notify-llm-memory-layer';
      item.dataset.layer = id;
      const mark = doc.createElement('span');
      mark.className = 'notify-llm-memory-layer-index';
      mark.textContent = String(index + 1);
      const label = doc.createElement('span');
      label.className = 'notify-llm-memory-layer-label';
      label.textContent = layers[id] || id;
      item.append(mark, label);
      return item;
    }));
  }
  if (els.memoryKnobsHelp) {
    // Keep author help; append note from API when present and different.
    const note = layers.note;
    if (note && !String(els.memoryKnobsHelp.textContent || '').includes('摘要失败')) {
      // leave static HTML help
    }
  }
  if (els.memoryShortTurns) {
    els.memoryShortTurns.value = String(knobs.short_turns);
    els.memoryShortTurns.disabled = disabled;
  }
  if (els.memoryShortChars) {
    els.memoryShortChars.value = String(knobs.short_chars);
    els.memoryShortChars.disabled = disabled;
  }
  if (els.memoryIdleSecs) {
    els.memoryIdleSecs.value = String(knobs.idle_secs);
    els.memoryIdleSecs.disabled = disabled;
  }
  if (els.memoryImportance) {
    els.memoryImportance.value = String(knobs.importance_default);
    els.memoryImportance.disabled = disabled;
  }
  if (els.memoryFreshHalfDays) {
    els.memoryFreshHalfDays.value = String(knobs.fresh_half_days);
    els.memoryFreshHalfDays.disabled = disabled;
  }
  if (els.memoryEpisodesPerGroup) {
    els.memoryEpisodesPerGroup.value = String(knobs.episodes_per_group);
    els.memoryEpisodesPerGroup.disabled = disabled;
  }
  if (els.memoryEpisodesTotal) {
    els.memoryEpisodesTotal.value = String(knobs.episodes_total);
    els.memoryEpisodesTotal.disabled = disabled;
  }
  if (els.memoryWindowSummary) {
    els.memoryWindowSummary.checked = knobs.window_summary.enabled === true;
    els.memoryWindowSummary.disabled = disabled;
  }
  if (els.memoryWindowSummaryLabel) {
    setText(els.memoryWindowSummaryLabel, LLM_MEMORY_WINDOW_SUMMARY_LABEL);
  }
  if (els.memoryWindowSummaryHelp) {
    setText(els.memoryWindowSummaryHelp, LLM_MEMORY_WINDOW_SUMMARY_HELP);
  }
  renderMemorySummarySoak(els, current?.memorySummaryStats);
  if (els.memorySummaryProvider) {
    els.memorySummaryProvider.value = knobs.window_summary.summary_provider_id || '';
    els.memorySummaryProvider.disabled = disabled || !knobs.window_summary.enabled;
  }
  if (els.memoryExtract) {
    els.memoryExtract.checked = knobs.extract.enabled === true;
    els.memoryExtract.disabled = disabled;
  }
  if (els.memoryExtractEveryK) {
    els.memoryExtractEveryK.value = String(knobs.extract.every_k);
    els.memoryExtractEveryK.disabled = disabled || !knobs.extract.enabled;
  }
  if (els.memoryExtractMaxFacts) {
    els.memoryExtractMaxFacts.value = String(knobs.extract.max_facts);
    els.memoryExtractMaxFacts.disabled = disabled || !knobs.extract.enabled;
  }
}

function renderDecideThreshold(els) {
  if (!els?.decideThresholdValue) return;
  const raw = Number(els.decideThreshold?.value);
  const percent = Number.isFinite(raw) ? Math.min(100, Math.max(0, Math.round(raw))) : 70;
  setText(els.decideThresholdValue, `${percent}%`);
}

function renderDecideControls(els, current, options = {}) {
  if (!els?.decideEnabled) return;
  const disabled = options.busy === true || current?.ready !== true;
  for (const key of ['decideEnabled', 'decideStyle', 'decideEndpoint', 'decideModel', 'decideThreshold', 'decidePerHour', 'decideKey', 'decideSave', 'decideTest']) {
    if (els[key]) els[key].disabled = disabled;
  }
}

function renderDecideStyle(doc, els, style) {
  const select = els.decideStyle;
  if (!select) return;
  if (!select.options || select.options.length === 0) {
    for (const item of LLM_DECIDE_STYLES) {
      const option = doc.createElement('option');
      option.value = item.id;
      option.textContent = item.label;
      select.appendChild(option);
    }
  }
  select.value = style;
}

function renderDecideDirty(els, dirty) {
  if (!els?.decideResult) return;
  setText(els.decideResult, dirty === true ? '有未保存的改动' : '');
}

function renderDecideInto(doc, els, current, options = {}) {
  if (!els?.decideEnabled) return;
  const decide = normalizeDecide(current?.decide);
  els.decideEnabled.checked = decide.enabled;
  renderDecideStyle(doc, els, decide.style);
  if (els.decideEndpoint) els.decideEndpoint.value = decide.endpoint;
  if (els.decideModel) els.decideModel.value = decide.model;
  if (els.decideThreshold) els.decideThreshold.value = String(decidePercent(decide.confidence_permille));
  renderDecideThreshold(els);
  if (els.decidePerHour) els.decidePerHour.value = String(decide.per_hour);
  // 密钥从不回显；每次重画都清空输入框，状态只看 key_set。
  if (els.decideKey) els.decideKey.value = '';
  setText(els.decideKeyState, decide.key_set ? '已配置' : '未配置');
  if (els.decideKeyState) els.decideKeyState.className = decide.key_set ? 'cluster-badge is-active' : 'cluster-badge';
  if (els.decideError) {
    els.decideError.hidden = true;
    els.decideError.textContent = '';
  }
  renderDecideControls(els, current, options);
  renderDecideDirty(els, options.dirty === true);
}

function renderLlmInto(doc, els, current, options = {}) {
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
  if (els.commentLive) {
    els.commentLive.checked = current?.commentLive === true;
    els.commentLive.disabled = disabled;
  }
  if (els.commentGrace) {
    els.commentGrace.value = String(current?.commentGrace ?? 30);
    els.commentGrace.disabled = disabled;
  }
  renderSwitches(doc, els, current, disabled);
  renderReadiness(doc, els, current);
  renderProviders(doc, els, current, { disabled, editing: state.editingProvider !== null });
  renderModelSelect(
    doc,
    els.model,
    state.editingProvider !== null && state.providerDraft ? state.providerDraft : (ready ? current.providers : []),
    ready ? current.model : '',
    disabled || state.editingProvider !== null,
  );
  if (els.pins) {
    els.pins.value = (current?.pins || []).join('\n');
    els.pins.disabled = disabled;
  }
  if (els.aliases) {
    els.aliases.value = (current?.aliases || []).join('\n');
    els.aliases.disabled = disabled;
  }
  updatePinsCount(els);
  updateAliasesCount(els);
  renderSearchInto(doc, els, current, { busy: options.busy, dirty: options.dirty });
  renderKnowledgeInto(doc, els, current, { disabled: disabled });
  renderPacksInto(doc, els, current, { disabled: disabled });
  renderMemesInto(doc, els, current, { disabled: disabled, editingId: options.memeEditId });
  renderDecideInto(doc, els, current, { busy: options.busy, dirty: options.dirty });
  renderWakeInto(doc, els, current?.wake, disabled);
  renderTalkInto(els, current?.talk, disabled);
  setText(els.postBotNote, `机器人发言或开播通知后，${current?.postBotJudgeSecs ?? POST_BOT_JUDGE_SECS_DEFAULT} 秒内的下一句都交给 Jev；仍受话量额度限制，群友引用别人时照样按他们之间的对话理解。`);
  renderMemoryKnobsInto(doc, els, current, { disabled: disabled });
  renderMemoryInto(doc, els, current?.memory || [], disabled);
  renderParticipationInto(doc, els, current?.participation, { disabled, handlers });
  renderMembersInto(doc, els, current?.memberProfiles || [], disabled);
  renderStickersInto(doc, els, current?.stickerItems || [], disabled);
  renderPersonaInto(doc, els, current?.personas, { busy: options.busy, ready });
  const editing = state.editingProvider !== null || state.editingSearchProvider !== null;
  if (els.saveConfig) {
    els.saveConfig.disabled = disabled || options.dirty !== true || editing;
  }
  if (els.configDirty) els.configDirty.hidden = options.dirty !== true;
}

  return {
    renderLlmInto,
    renderProviders,
    renderModelSelect,
    renderModelPicker,
    providerEditor,
    renderPersonaInto,
    renderMemoryInto,
    renderParticipationInto,
    renderMembersInto,
    renderStickersInto,
    updatePinsCount,
    updateAliasesCount,
    renderSearchInto,
    renderSearchControls,
    renderSearchProviders,
    renderKnowledgeInto,
    renderKbToolsInto,
    renderPacksInto,
    renderMemeToolsInto,
    renderMemesInto,
    renderMemoryKnobsInto,
    renderDecideInto,
    renderDecideControls,
    renderDecideDirty,
    renderDecideThreshold,
    renderWakeInto,
    updateWakeKeywordCount,
    renderSearchDirty,
    setText,
  };
}

/// 小工具：写一段文字（`null` 元素时什么都不做）。
export function setText(el, text) {
  if (el) el.textContent = text;
}

// 测试与其它模块的直接入口：每次调用现造一份状态，不共享任何东西。
const once = (fn, options) => bindCards(options?.state, options?.handlers)[fn];

export const renderLlmInto = (doc, els, current, options = {}) =>
  once('renderLlmInto')(doc, els, current, options);
export const renderProviders = (doc, els, current, options = {}) =>
  once('renderProviders')(doc, els, current, options);
export const renderModelSelect = (doc, select, providers, selected, disabled) =>
  once('renderModelSelect')(doc, select, providers, selected, disabled);
export const renderModelPicker = (doc, els, picker) =>
  once('renderModelPicker')(doc, els, picker);
export const renderPersonaInto = (doc, els, personas, options = {}) =>
  once('renderPersonaInto')(doc, els, personas, options);
export const renderMemoryInto = (doc, els, memory, disabled = false, options = {}) =>
  once('renderMemoryInto')(doc, els, memory, disabled, options);
export const renderParticipationInto = (doc, els, participation, options = {}) =>
  once('renderParticipationInto')(doc, els, participation, options);
export const renderMembersInto = (doc, els, members, disabled = false, options = {}) =>
  once('renderMembersInto')(doc, els, members, disabled, options);
export const renderStickersInto = (doc, els, items, disabled = false, options = {}) =>
  once('renderStickersInto')(doc, els, items, disabled, options);
export const providerEditor = (doc, provider, options = {}) =>
  once('providerEditor')(doc, provider, options);
export const updatePinsCount = (els) => once('updatePinsCount')(els);
export const updateAliasesCount = (els) => once('updateAliasesCount')(els);
export const renderSearchInto = (doc, els, current, options = {}) =>
  once('renderSearchInto')(doc, els, current, options);
export const renderSearchControls = (els, current, options = {}) =>
  once('renderSearchControls')(els, current, options);
export const renderSearchDirty = (els, dirty) => once('renderSearchDirty')(els, dirty);
export const renderSearchProviders = (doc, els, current, options = {}) =>
  once('renderSearchProviders')(doc, els, current, options);
export const renderKnowledgeInto = (doc, els, current, options = {}) =>
  once('renderKnowledgeInto')(doc, els, current, options);
export const renderKbToolsInto = (els, current, options = {}) =>
  once('renderKbToolsInto')(els, current, options);
export const renderPacksInto = (doc, els, current, options = {}) =>
  once('renderPacksInto')(doc, els, current, options);
export const renderMemeToolsInto = (els, current, options = {}) =>
  once('renderMemeToolsInto')(els, current, options);
export const renderMemesInto = (doc, els, current, options = {}) =>
  once('renderMemesInto')(doc, els, current, options);
export const renderMemoryKnobsInto = (doc, els, current, options = {}) =>
  once('renderMemoryKnobsInto')(doc, els, current, options);
export const renderDecideInto = (doc, els, current, options = {}) =>
  once('renderDecideInto')(doc, els, current, options);
export const renderDecideControls = (els, current, options = {}) =>
  once('renderDecideControls')(els, current, options);
export const renderDecideDirty = (els, dirty) => once('renderDecideDirty')(els, dirty);
export const renderDecideThreshold = (els) => once('renderDecideThreshold')(els);
export const renderWakeInto = (doc, els, wake, disabled = false) =>
  once('renderWakeInto')(doc, els, wake, disabled);
export const updateWakeKeywordCount = (els) => once('updateWakeKeywordCount')(els);
