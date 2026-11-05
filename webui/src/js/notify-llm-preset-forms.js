// Public preset browse / preview / install. Editing stays on the persona card editor.
import { getJson, postJson } from './api.js';
import { conversionReportLine, indexHealthLine, presetMatches } from './notify-llm-resource.js';
import { botProfileWriteError } from './notify-state.js';

const PRESET_PATH = '/api/notify/llm/personas/presets';

export function bindPersonaPresets({ doc, state, getView, setBusy, reload, notify, openCard, canWrite = () => true }) {
  const ready = () => !state.busy && getView()?.ready;
  const byId = id => doc.getElementById(id);
  const message = error => botProfileWriteError(error) || error?.body?.message || error?.message || String(error);

  function slot() {
    state.personaPresets ??= { loaded: false, entries: [], meta: null, query: '', preview: null, previewName: '' };
    return state.personaPresets;
  }

  function paint() {
    const ui = slot();
    const health = byId('notify-llm-persona-presets-health');
    const list = byId('notify-llm-persona-presets-list');
    const preview = byId('notify-llm-persona-presets-preview');
    const body = byId('notify-llm-persona-presets-preview-body');
    const report = byId('notify-llm-persona-presets-preview-report');
    const install = byId('notify-llm-persona-presets-install');
    if (health) health.textContent = ui.loaded ? indexHealthLine(ui.meta) : '';
    const failed = ui.loaded && ui.meta?.sources?.[0]?.ok === false;
    if (list) {
      list.replaceChildren();
      if (!ui.loaded) {
        const hint = doc.createElement('p');
        hint.className = 'settings-help-text';
        hint.textContent = '打开后加载公开预设。';
        list.append(hint);
      } else if (!failed) {
        const rows = ui.entries.filter(entry => presetMatches(entry, ui.query));
        if (!rows.length) {
          const hint = doc.createElement('p');
          hint.className = 'settings-help-text';
          hint.textContent = '没有匹配的预设。';
          list.append(hint);
        }
        for (const entry of rows) {
          const card = doc.createElement('article');
          card.className = 'notify-sticker-community-card';
          const title = doc.createElement('strong');
          title.textContent = entry.name;
          const desc = doc.createElement('p');
          desc.className = 'settings-help-text';
          desc.textContent = entry.description || '';
          const button = doc.createElement('button');
          button.type = 'button';
          button.className = 'btn-secondary compact-btn';
          button.textContent = '预览';
          button.disabled = state.busy;
          button.addEventListener('click', () => previewPreset(entry.name));
          card.append(title, desc, button);
          list.append(card);
        }
      }
    }
    const shown = ui.preview && ui.previewName;
    if (preview) preview.hidden = !shown;
    if (body) body.textContent = shown ? ui.preview.content || '' : '';
    if (report) {
      report.replaceChildren(...(shown ? ui.preview.conversion_report || [] : []).map(item => {
        const line = doc.createElement('li');
        line.textContent = conversionReportLine(item);
        return line;
      }));
    }
    if (install) install.disabled = state.busy || !canWrite() || !shown || !String(ui.preview?.content || '').trim();
  }

  function showError(error) {
    const node = byId('notify-llm-persona-presets-error');
    if (!node) return;
    node.hidden = false;
    node.textContent = message(error);
  }

  function clearError() {
    const node = byId('notify-llm-persona-presets-error');
    if (node) { node.hidden = true; node.textContent = ''; }
  }

  async function loadPresets() {
    if (!ready()) return;
    clearError();
    setBusy(true);
    paint();
    try {
      const response = await getJson(PRESET_PATH);
      const data = response?.data ?? response ?? {};
      const ui = slot();
      ui.entries = Array.isArray(data.presets) ? data.presets : [];
      ui.meta = data.meta || null;
      ui.loaded = true;
      setBusy(false);
      paint();
      const line = indexHealthLine(ui.meta);
      const failed = ui.meta?.sources?.[0]?.ok === false;
      notify?.(line, failed ? 'error' : 'success');
    } catch (error) {
      const ui = slot();
      ui.entries = [];
      ui.meta = { sources: [{ label: 'ChatLuna 公开预设', ok: false, error_zh: message(error) }], total: 0 };
      ui.loaded = true;
      setBusy(false);
      paint();
      notify?.(indexHealthLine(ui.meta), 'error');
    }
  }

  async function previewPreset(name) {
    if (!ready() || !name) return;
    clearError();
    setBusy(true);
    paint();
    try {
      const response = await postJson(`${PRESET_PATH}/preview`, { name });
      const data = response?.data ?? response ?? {};
      const ui = slot();
      ui.preview = data;
      ui.previewName = name;
      setBusy(false);
      paint();
      byId('notify-llm-persona-presets-preview')?.scrollIntoView?.({ block: 'nearest' });
    } catch (error) {
      const ui = slot();
      ui.preview = null;
      ui.previewName = '';
      setBusy(false);
      paint();
      showError(error);
    }
  }

  async function installPreview() {
    const ui = slot();
    if (!ready() || !canWrite() || !ui.previewName) return;
    clearError();
    setBusy(true);
    paint();
    try {
      const response = await postJson(`${PRESET_PATH}/install`, { name: ui.previewName });
      const data = response?.data ?? response ?? {};
      const installed = data.installed || {};
      setBusy(false);
      await reload();
      const note = data.note_zh || '已安装为可编辑卡 · 尚未设为默认';
      notify?.(note, 'success');
      if (installed.id) openCard?.(installed.id);
      paint();
    } catch (error) {
      setBusy(false);
      paint();
      showError(error);
    }
  }

  function wire() {
    const panel = byId('notify-llm-persona-presets');
    if (!panel) return;
    panel.addEventListener('toggle', () => {
      if (panel.open && !slot().loaded) loadPresets();
    });
    byId('notify-llm-persona-presets-refresh')?.addEventListener('click', loadPresets);
    byId('notify-llm-persona-presets-search')?.addEventListener('input', event => {
      slot().query = event.target.value;
      paint();
    });
    byId('notify-llm-persona-presets-install')?.addEventListener('click', installPreview);
    paint();
  }

  return { wire, paint, availabilityChanged() {
    const install=byId('notify-llm-persona-presets-install');
    if(install)install.disabled=state.busy || !canWrite() || !slot().previewName || !String(slot().preview?.content || '').trim();
  } };
}
