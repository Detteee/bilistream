// Public preset browse / preview / install. Editing stays on the persona card editor.
import { sharedRead, sharedWrite, sharedBinding, sameSharedBinding, sharedBindingError, sharedOutcomeUnknown } from './notify-shared.js';
import { conversionReportLine, indexHealthLine, presetMatches } from './notify-llm-resource.js';
import { botProfileWriteError } from './notify-state.js';

export function bindPersonaPresets({ doc, state, getView, setBusy, reload, notify, openCard, canWrite = () => true, read = sharedRead, write = sharedWrite }) {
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
          button.disabled = state.busy || Boolean(ui.pending);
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
    if (install) {
      install.disabled = state.busy || !canWrite() || Boolean(ui.pending) || Boolean(ui.unresolvedInstall&&!ui.newInstallPrepared) || !sameSharedBinding(ui.previewBinding,getView()) || !shown || !String(ui.preview?.content || '').trim();
      install.textContent=ui.unresolvedInstall?'另行安装为新卡片':'安装为可编辑卡';
    }
    const refresh=byId('notify-llm-persona-presets-refresh');
    if(refresh)refresh.textContent=ui.pending||ui.unresolvedInstall?'重新读取核对':'刷新';
    const end=byId('notify-llm-persona-presets-end-wait');
    if(end){end.hidden=!ui.pending?.checkedBinding;end.disabled=state.busy;}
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
    if(slot().pending||slot().unresolvedInstall){await reconcileInstall();return;}
    clearError();
    setBusy(true);
    paint();
    try {
      const response = await read('persona_presets');
      const data = response?.data ?? response ?? {};
      const ui = slot();
      ui.entries = Array.isArray(data.presets) ? data.presets : [];
      ui.meta = data.meta || null;
      ui.loaded = true;
      ui.binding = sharedBinding(response);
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
    if (!ready() || !name || slot().pending) return;
    slot().newInstallPrepared=null;
    clearError();
    setBusy(true);
    paint();
    try {
      const response = await read('persona_preview', { name }, slot().binding || sharedBinding(getView()));
      const data = response?.data ?? response ?? {};
      const ui = slot();
      ui.preview = data;
      ui.previewName = name;
      ui.previewBinding = sharedBinding(response);
      if(ui.unresolvedInstall){
        const current=await read('settings',{},ui.previewBinding);
        ui.unresolvedInstall.checkedBinding=sharedBinding(current);
        ui.newInstallPrepared=sharedBinding(current);
      }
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
    if (!ready() || !canWrite() || !ui.previewName || ui.pending) return;
    if(ui.unresolvedInstall){
      if(!sameSharedBinding(ui.newInstallPrepared,ui.previewBinding)){showError(new Error('先重新预览并读取当前人格卡，再决定是否另行安装。原操作不会重试。'));return;}
      const text=ui.unresolvedInstall.committed?'原人格卡已确认安装。已重新预览并读取当前卡片，仍要另行安装一张新的卡片？请优先使用已有卡片，继续会新增一张卡片。'
        :'原安装可能已成功。已重新预览并读取当前卡片，仍要另行安装一张新的卡片？这不是重试，可能出现另一张相同卡片。';
      if(typeof window!=='undefined'&&!window.confirm(text))return;
      ui.previousOutcome=ui.unresolvedInstall;ui.unresolvedInstall=null;ui.newInstallPrepared=null;
    }
    clearError();
    if(!sameSharedBinding(ui.previewBinding,getView())){showError(sharedBindingError());return;}
    const pending={binding:ui.previewBinding,knownIds:(getView()?.personas?.cards || []).map(card=>card.id),content:ui.preview.content,name:ui.preview.name};
    setBusy(true);
    paint();
    try {
      const response = await write('persona_install', { name: ui.previewName },pending.binding);
      const data = response?.data ?? response ?? {};
      const installed = data.installed || {};
      if(!installed.id)throw new Error('安装已提交，但未返回人格卡标识。请重新读取核对。');
      pending.id=installed.id;pending.committed=true;ui.pending=pending;
      setBusy(false);
      await reconcileInstall();
    } catch (error) {
      if(sharedOutcomeUnknown(error)){pending.committed ||= error?.body?.data?.outcome==='committed';ui.pending=pending;}
      setBusy(false);
      paint();
      showError(error);
    }
  }

  async function reconcileInstall() {
    const ui=slot();const pending=ui.pending || ui.unresolvedInstall;
    if(!ready()||!pending)return;
    const moved=pending.moved||!sameSharedBinding(pending.binding,getView());
    if(moved&&typeof window!=='undefined'&&!window.confirm('保存节点已变化。读取当前人格卡用于核对？原安装不会重试。'))return;
    clearError();setBusy(true);paint();
    try {
      const response=await read('settings',{},moved?null:pending.binding);
      pending.checkedBinding=sharedBinding(response);
      const cards=response.data?.llm?.personas?.cards || [];
      const candidates=pending.id?cards.filter(card=>card.id===pending.id):cards.filter(card=>!pending.knownIds.includes(card.id)
        &&card.content===pending.content&&(!pending.name||card.name===pending.name));
      if(candidates.length!==1)throw new Error('已读取当前人格卡，但原安装结果尚未唯一确认。预览保留；核对后可结束等待，不会重复安装。');
      const adoptedCurrent=!sameSharedBinding(pending.binding,response);
      if(adoptedCurrent){
        if(!ui.unresolvedInstall)throw new Error('已读取当前节点的人格卡。原安装结果未确认，请先结束等待，再明确采用已有卡片。');
        if(typeof window!=='undefined'&&!window.confirm('采用当前读取到的已有卡片？这不证明原安装结果，不会重复安装。')){setBusy(false);paint();return;}
      }
      setBusy(false);await reload();ui.pending=null;ui.unresolvedInstall=null;ui.previewBinding=null;paint();
      notify?.(adoptedCurrent?'已采用当前已有的人格卡；原安装未重试。':'已读取并确认安装的人格卡。','success');openCard?.(candidates[0].id);
    } catch(error){if(error?.body?.data?.code==='shared_binding_changed')pending.moved=true;setBusy(false);paint();showError(error);}
  }

  function wire() {
    const panel = byId('notify-llm-persona-presets');
    if (!panel) return;
    if(!byId('notify-llm-persona-presets-end-wait')){
      const end=doc.createElement('button');end.id='notify-llm-persona-presets-end-wait';end.type='button';end.className='btn-secondary compact-btn';end.hidden=true;end.textContent='结束等待，保留预览';
      end.addEventListener('click',()=>{if(!ready()||!slot().pending?.checkedBinding)return;
        if(typeof window!=='undefined'&&!window.confirm('已核对当前人格卡，结束原安装等待？原操作结果仍未证明，不会重新安装。'))return;
        slot().unresolvedInstall=slot().pending;slot().pending=null;slot().previewBinding=null;slot().newInstallPrepared=null;clearError();paint();});panel.append(end);
    }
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

  return { wire, paint, loadPresets, previewPreset, installPreview, availabilityChanged() {
    const install=byId('notify-llm-persona-presets-install');
    if(install)install.disabled=state.busy || !canWrite() || Boolean(slot().pending) || Boolean(slot().unresolvedInstall&&!slot().newInstallPrepared) || !sameSharedBinding(slot().previewBinding,getView()) || !slot().previewName || !String(slot().preview?.content || '').trim();
  } };
}
