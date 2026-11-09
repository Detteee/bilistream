import {
  LLM_PRESETS, PROTOCOL_LABELS, modelPair, modelPairValue, modelRoleOptions,
  modelTokensInput, normalizeProvider, providerLabel, modelGroupRoutes,
} from './notify-llm-view.js';
import { sharedBinding } from './notify-shared.js';

export function providerHost(value) {
  try {
    const url = new URL(String(value || ''));
    return ['https:', 'http:'].includes(url.protocol) ? url.host : '地址未填写';
  } catch { return '地址未填写'; }
}

export function providerSummary(provider, roles = {}) {
  const current = normalizeProvider(provider);
  const used = [];
  if (current.id && (roles.replyRoutes == null ? modelPair(roles.reply).providerId === current.id
    : roles.replyRoutes.some(route => route.provider_id === current.id))) used.push('回话');
  if (current.id && roles.plannerRoutes?.some(route => route.provider_id === current.id)) used.push('生图规划');
  if (current.id && modelPair(roles.vision).providerId === current.id) used.push('Image View');
  return {
    host: providerHost(current.base_url),
    protocol: PROTOCOL_LABELS[current.protocol] || current.protocol,
    models: current.models.length,
    credential: current.set ? '密钥已配置' : '未配置密钥',
    roles: used,
  };
}

export function presetChoices(query = '') {
  const needle = String(query).trim().toLocaleLowerCase();
  const choices = [...LLM_PRESETS, { key: 'custom', label: '自定义提供商', base_url: '', models: [] }];
  return choices.filter(preset => `${preset.label} ${preset.key} ${preset.base_url}`.toLocaleLowerCase().includes(needle));
}

export function rolePickerRows(providers, selected, vision = false, query = '') {
  const list = (providers || []).map(normalizeProvider);
  const needle = String(query).trim().toLocaleLowerCase();
  return modelRoleOptions(list, selected, vision).map(option => {
    const pair = modelPair(option.value);
    const provider = list.find(item => item.id === pair.providerId);
    const model = provider?.models.find(item => item.id === pair.modelId);
    const available = Boolean(model && (!vision || model.vision));
    return {
      ...option,
      providerId: pair.providerId,
      modelId: pair.modelId,
      group: option.value ? available ? providerLabel(provider) : '当前设置' : '默认选择',
      name: option.value ? model?.name || pair.modelId || option.label : option.label,
      details: available
        ? `${model.id} · ${model.vision ? '支持图像' : '文字'} · ${model.context_window ? `${modelTokensInput(model.context_window)} 配置窗口` : '窗口未知'}${provider.set ? '' : ' · 未配置密钥'}`
        : option.value ? option.label : vision ? '不使用独立 Image View 模型' : '沿用现有回话回退顺序',
      stale: Boolean(option.value && !available),
      selected: option.value === selected,
    };
  }).filter(row => `${row.group} ${row.name} ${row.modelId} ${row.label}`.toLocaleLowerCase().includes(needle));
}

export function modelEditorTarget(providers, providerId, modelId) {
  const provider = (providers || []).find(item => item.id && item.id === providerId);
  const modelIndex = provider?.models?.findIndex(model => model.id === modelId) ?? -1;
  return provider && modelIndex >= 0 ? { provider, modelIndex, value: modelPairValue(providerId, modelId) } : null;
}

export function bindProviderBrowser({ doc, getView, getRoles, canChoose, onPreset, onRole, onRoute, bindDialog, bindListboxKeyboard }) {
  const state = { mode: '', role: '', trigger: null, intent: null };
  const dialog = doc.getElementById('notify-llm-provider-browser');
  const title = doc.getElementById('notify-llm-provider-browser-title');
  const search = doc.getElementById('notify-llm-provider-browser-search');
  const list = doc.getElementById('notify-llm-provider-browser-list');
  const note = doc.getElementById('notify-llm-provider-browser-note');
  const closeButton = doc.getElementById('notify-llm-provider-browser-close');
  const element = (tag, className, text) => {
    const node = doc.createElement(tag);
    node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  };

  function close() {
    if (!dialog || !state.mode) return;
    const trigger = state.trigger;
    state.mode = '';
    state.trigger = null;
    state.intent = null;
    dialog.hidden = true;
    dialog.classList?.add('hidden');
    trigger?.focus?.();
  }

  function render() {
    if (!list || !state.mode) return;
    const nodes = [];
    if (state.mode === 'presets') {
      title.textContent = '添加提供商';
      note.textContent = '选择预设只填写草稿；输入密钥并保存后才可使用。';
      list.className = 'notify-llm-preset-grid';
      list.removeAttribute?.('role');
      for (const preset of presetChoices(search?.value)) {
        const button = element('button', 'notify-llm-preset-choice');
        button.type = 'button';
        button.id = preset.key === 'google-gemini' ? 'notify-llm-provider-google-preset' : `notify-llm-preset-${preset.key}`;
        button.dataset.preset = preset.key;
        button.append(element('strong', '', preset.label), element('small', '', preset.key === 'custom' ? '兼容协议的自有地址' : providerHost(preset.base_url)));
        button.addEventListener('click', () => {
          if (!canChoose()) return;
          close();
          onPreset(preset.key);
        });
        nodes.push(button);
      }
    } else {
      const vision = state.role === 'vision';
      const routeMode = state.mode === 'routes';
      const selected = routeMode ? state.intent?.replace || '' : getRoles()[state.role];
      const roleName = state.role === 'planner' ? '生图规划' : '回话';
      title.textContent = vision ? '选择 Image View 模型' : routeMode
        ? `${state.intent?.replace ? '更换' : '添加'}${roleName}线路` : '选择回话模型';
      note.textContent = '只选择已保存目录中的模型；选择后仍需保存群助手设置。';
      list.className = 'notify-llm-role-options';
      list.setAttribute('role', 'listbox');
      list.setAttribute('aria-label', title.textContent);
      let group = null;
      const existing = routeMode ? modelGroupRoutes(getView()?.providers, getRoles(), state.role)
        .map(route => modelPairValue(route.provider_id, route.model_id)) : [];
      const rows = rolePickerRows(getView()?.providers, selected, vision, search?.value)
        .filter(row => !routeMode || row.value && (!existing.includes(row.value) || row.value === selected));
      for (const row of rows) {
        if (row.group !== group) {
          nodes.push(element('h4', 'notify-llm-role-group', row.group));
          group = row.group;
        }
        const button = element('button', `notify-llm-role-option${row.selected ? ' is-selected' : ''}`);
        button.type = 'button';
        button.dataset.pair = row.value;
        if (!row.stale) {
          button.setAttribute('role', 'option');
          button.setAttribute('aria-selected', row.selected ? 'true' : 'false');
        }
        button.append(element('strong', '', row.name), element('small', '', row.details));
        button.disabled = row.stale;
        button.addEventListener('click', () => {
          if (!canChoose()) return;
          const role = state.role;
          const intent = state.intent;
          close();
          if (routeMode) onRoute?.(role, row.value, intent);
          else onRole(role, row.value);
        });
        nodes.push(button);
      }
    }
    if (!nodes.length) nodes.push(element('p', 'settings-help-text', '没有匹配项，请换个关键词。'));
    list.replaceChildren(...nodes);
  }

  function open(mode, role, trigger, replace = null) {
    if (!dialog || !canChoose()) return false;
    state.mode = mode;
    state.role = role;
    state.trigger = trigger;
    state.intent = mode === 'routes' ? {
      replace,
      routes: JSON.stringify(modelGroupRoutes(getView()?.providers, getRoles(), role)),
      binding: sharedBinding(getView()),
    } : null;
    if (search) search.value = '';
    render();
    dialog.hidden = false;
    dialog.classList?.remove('hidden');
    search?.focus?.();
    return true;
  }

  function wire() {
    if (!dialog) return;
    closeButton?.addEventListener('click', close);
    search?.addEventListener('input', render);
    dialog.addEventListener('click', event => { if (event.target === dialog) close(); });
    if (typeof MutationObserver === 'function') bindDialog?.(dialog, close);
    bindListboxKeyboard?.(list);
  }

  return { wire, close, render, openPresets: trigger => open('presets', '', trigger),
    openRole: (role, trigger) => open('roles', role, trigger),
    openRoute: (role, trigger, replace = null) => open('routes', role, trigger, replace) };
}
