// 「我的字体」Owner panel (FontLibrary v2). Mutations prefer /api/notify/fonts*;
// settings.card_font projection still drives poll refresh.

import { getJson, postJson, putJson, jsonRequest, fetchWithWebUiAuth } from './api.js';
import { showNotification, setButtonLoading, reconcileChildren } from './dom.js';
import { cardFontApplyError } from './notify-state.js';
import { publishNotifyScope } from './notify-scope-status.js';
import {
  installStateLabel,
  fontBytesLabel,
  libraryFromCard,
  mergeLibraryIntoCard,
} from './notify-font-model.js';

export { installStateLabel, fontBytesLabel, libraryFromCard, mergeLibraryIntoCard } from './notify-font-model.js';

const SOURCE_DOWNLOAD = 'download';
const SOURCE_UPLOAD = 'upload';

/** @type {WeakMap<Element, object>} */
const rowCache = new WeakMap();


function $(id, root = document) {
  return root.getElementById(id);
}

function fontConflictMessage(err) {
  const code = err?.body?.data?.code || err?.body?.code || '';
  if (code === 'card_font_revision') return '字体设置已更新，请刷新后重试';
  if (code === 'card_font_busy') return '该字体正在安装，请稍后再试';
  return err?.message || '字体操作失败';
}

/**
 * Owns the 「我的字体」panel DOM + drafts. Host passes getters for settings/busy.
 */
export function createFontLibraryController(opts) {
  const getSettings = opts.getSettings;
  const setSettingsCard = opts.setSettingsCard;
  const isBusy = () => Boolean(opts.isBusy?.());
  const onBusy = opts.onBusy || (() => {});

  let open = false;
  let listSig = '';
  let draft = {
    label: '',
    url: '',
    source: SOURCE_DOWNLOAD,
    file: null,
    fileName: '',
  };
  let draftDirty = false;
  let emojiDraft = null; // null = follow server; bool = dirty
  let selectionSaving = false;
  let addSaving = false;
  /** id → checked (draft). Missing id follows server active. */
  const checkDraft = new Map();
  let previewUrl = '';
  let previewObjectUrl = '';

  function library() {
    return libraryFromCard(getSettings()?.card_font);
  }

  function revision() {
    return library()?.revision || 0;
  }

  function entryChecked(entry) {
    if (checkDraft.has(entry.id)) return checkDraft.get(entry.id);
    return entry.active === true;
  }

  function emojiChecked(lib) {
    if (typeof emojiDraft === 'boolean') return emojiDraft;
    return Boolean(lib?.emoji?.active);
  }

  function clearDraftChecks() {
    checkDraft.clear();
    emojiDraft = null;
  }

  function syncDisclosure() {
    const button = $('notify-card-font-disclosure');
    const panel = $('notify-card-font-panel');
    const label = button?.querySelector('.notify-font-disclosure-label');
    const ready = Boolean(library());
    const shown = ready && open;
    if (button) {
      button.disabled = !ready;
      button.setAttribute('aria-expanded', String(shown));
      if (label) label.textContent = shown ? '收起' : '管理字体';
    }
    if (panel) panel.hidden = !shown;
  }

  function updateSummary(lib) {
    const badge = $('notify-card-font-badge');
    const summary = $('notify-card-font-summary');
    const meta = $('notify-card-font-summary-meta');
    const status = $('notify-card-font-status');
    if (!lib) {
      if (badge) {
        badge.textContent = '读取中';
        badge.className = 'cluster-badge';
      }
      if (summary) summary.textContent = '读取中…';
      if (meta) meta.textContent = '正在读取字体状态。';
      if (status) status.textContent = '';
      return;
    }
    const activeIds = lib.active;
    const activeEntries = lib.entries.filter(entry => activeIds.includes(entry.id));
    const names = activeEntries.map(entry => entry.label).filter(Boolean);
    const pending = pendingSelection(lib);
    if (badge) {
      badge.textContent = lib.entries.length
        ? `${lib.entries.length} 个字体`
        : (lib.available ? '使用系统字体' : '无可用字体');
      badge.className = lib.available || activeEntries.length ? 'cluster-badge' : 'cluster-badge is-warn';
    }
    if (!activeEntries.length) {
      if (summary) summary.textContent = '使用系统字体';
      if (meta) {
        meta.textContent = lib.available
          ? '没有启用字体时，查询图用系统回落或上次成功的字。'
          : '没有可用字体时，用系统回落或上次成功的字。';
      }
    } else {
      if (summary) summary.textContent = `${activeEntries.length} 个字体已启用 · ${names.slice(0, 3).join('、')}${names.length > 3 ? '…' : ''}`;
      if (meta) meta.textContent = pending ? '选择有改动，点「应用选择」后生效。' : '字体保存在当前节点。';
    }
    if (status) {
      const bits = [];
      if (activeEntries.length > 1) bits.push(`勾了 ${activeEntries.length} 个，每次随机用其中一个。`);
      else if (activeEntries.length === 1) bits.push('查询图固定用这个字体。');
      else bits.push('未启用已安装字体时，查询图用系统回落。');
      if (emojiChecked(lib)) bits.push('标题符号用 OpenMoji。');
      else bits.push('标题符号未启用。');
      if (pending) bits.push('待应用。');
      status.textContent = bits.join('');
    }
  }

  function pendingSelection(lib) {
    if (!lib) return false;
    const checked = lib.entries.filter(entry => entryChecked(entry)).map(entry => entry.id).sort();
    const saved = [...lib.active].map(String).sort();
    if (JSON.stringify(checked) !== JSON.stringify(saved)) return true;
    return emojiChecked(lib) !== Boolean(lib.emoji?.active);
  }

  function publishScopes(lib = library()) {
    const adding = Boolean(draft.label.trim() || draft.url.trim() || draft.file);
    publishNotifyScope({ id: 'fonts-selection', label: '查询图字体选择', target: 'notify-card-font',
      state: selectionSaving ? 'saving' : pendingSelection(lib) ? 'dirty' : lib ? 'clean' : 'unloaded',
      detail: '当前节点；展开管理字体后，点击「应用选择」。' });
    publishNotifyScope({ id: 'fonts-add', label: '添加查询图字体', target: 'notify-card-font',
      state: addSaving ? 'saving' : adding ? 'dirty' : 'clean',
      detail: '当前节点；展开管理字体后，点击「添加并安装」。' });
  }

  function syncAddForm() {
    const label = $('notify-card-font-add-label');
    const url = $('notify-card-font-add-url');
    const file = $('notify-card-font-add-file');
    const urlBox = $('notify-card-font-add-url-box');
    const fileBox = $('notify-card-font-add-file-box');
    const fileName = $('notify-card-font-add-file-name');
    const downloadBtn = $('notify-card-font-source-download');
    const uploadBtn = $('notify-card-font-source-upload');
    if (label && draftDirty && label.value !== draft.label) label.value = draft.label;
    if (url && draftDirty && url.value !== draft.url) url.value = draft.url;
    if (urlBox) urlBox.hidden = draft.source !== SOURCE_DOWNLOAD;
    if (fileBox) fileBox.hidden = draft.source !== SOURCE_UPLOAD;
    if (fileName) fileName.textContent = draft.fileName || '未选择文件';
    if (downloadBtn) {
      downloadBtn.classList.toggle('is-selected', draft.source === SOURCE_DOWNLOAD);
      downloadBtn.setAttribute('aria-pressed', String(draft.source === SOURCE_DOWNLOAD));
    }
    if (uploadBtn) {
      uploadBtn.classList.toggle('is-selected', draft.source === SOURCE_UPLOAD);
      uploadBtn.setAttribute('aria-pressed', String(draft.source === SOURCE_UPLOAD));
    }
    if (file && !draft.file) file.value = '';
  }

  function entryRow(entry, lib) {
    const li = document.createElement('li');
    li.className = 'notify-font-entry';
    li.dataset.fontId = entry.id;
    li.dataset.state = entry.install_state;

    const head = document.createElement('div');
    head.className = 'notify-font-entry-head';

    const checkLabel = document.createElement('label');
    checkLabel.className = 'notify-font-check';
    const input = document.createElement('input');
    input.type = 'checkbox';
    input.checked = entryChecked(entry);
    const canEnable = entry.install_state === 'installed' && !isBusy();
    input.disabled = !canEnable || entry.install_state === 'installing';
    input.setAttribute('aria-label', `启用 ${entry.label}`);
    input.addEventListener('change', () => {
      checkDraft.set(entry.id, input.checked);
      checkLabel.classList.toggle('is-selected', input.checked);
      updateSummary(library());
      syncApplyButton(library());
    });
    checkLabel.classList.toggle('is-selected', input.checked);
    checkLabel.append(input);

    const text = document.createElement('div');
    text.className = 'notify-font-entry-text';
    const title = document.createElement('div');
    title.className = 'notify-font-entry-title';
    title.textContent = entry.label; // keep full-width parentheses
    const meta = document.createElement('div');
    meta.className = 'notify-font-entry-meta';
    const bits = [];
    if (entry.source.kind === 'upload') bits.push(`上传 · ${entry.source_hint || entry.source.filename || '文件'}`);
    else bits.push(`下载 · ${entry.source_hint || '链接'}`);
    const size = entry.installed?.bytes;
    if (size) bits.push(fontBytesLabel(size));
    if (entry.last_error && entry.install_state === 'failed') bits.push('已保留这条设置');
    meta.textContent = bits.join(' · ');
    text.append(title, meta);

    const status = document.createElement('span');
    status.className = 'notify-font-entry-status';
    status.dataset.state = entry.install_state;
    status.textContent = installStateLabel(entry.install_state);

    head.append(checkLabel, text, status);

    const actions = document.createElement('div');
    actions.className = 'notify-font-entry-actions';

    const preview = document.createElement('button');
    preview.type = 'button';
    preview.className = 'btn-secondary compact-btn';
    preview.textContent = '预览';
    preview.disabled = isBusy() || entry.install_state !== 'installed';
    preview.addEventListener('click', () => previewFont(entry.id));

    const rename = document.createElement('button');
    rename.type = 'button';
    rename.className = 'btn-secondary compact-btn';
    rename.textContent = '改名';
    rename.disabled = isBusy();
    rename.addEventListener('click', () => startRename(li, entry));

    const more = document.createElement('button');
    more.type = 'button';
    more.className = entry.install_state === 'installed'
      ? 'btn-danger compact-btn'
      : 'btn-secondary compact-btn';
    more.textContent = entry.install_state === 'failed' || entry.install_state === 'missing'
      ? '重试安装'
      : entry.install_state === 'not_installed'
        ? '安装'
        : '删除';
    more.disabled = isBusy() || entry.install_state === 'installing';
    more.addEventListener('click', () => {
      if (entry.install_state === 'installed') deleteFont(entry);
      else installFont(entry.id, entry.install_state === 'missing');
    });

    actions.append(preview, rename, more);
    li.append(head, actions);
    rowCache.set(li, entry);
    return li;
  }

  function startRename(li, entry) {
    const title = li.querySelector('.notify-font-entry-title');
    if (!title || li.querySelector('.notify-font-rename-input')) return;
    const input = document.createElement('input');
    input.className = 'notify-font-rename-input';
    input.type = 'text';
    input.maxLength = 64;
    input.value = entry.label;
    input.setAttribute('aria-label', '字体显示名');
    title.replaceWith(input);
    input.focus();
    input.select();
    let done = false;
    const finish = async (save) => {
      if (done) return;
      done = true;
      const value = input.value.trim();
      if (save && value && value !== entry.label) {
        await patchFont(entry.id, { label: value });
      } else {
        listSig = '';
        render();
      }
    };
    input.addEventListener('keydown', event => {
      if (event.key === 'Enter') {
        event.preventDefault();
        finish(true);
      } else if (event.key === 'Escape') {
        event.preventDefault();
        finish(false);
      }
    });
    input.addEventListener('blur', () => finish(true));
  }

  function templateRow(template) {
    const li = document.createElement('li');
    li.className = 'notify-font-template';
    const text = document.createElement('div');
    text.className = 'notify-font-entry-text';
    const title = document.createElement('div');
    title.className = 'notify-font-entry-title';
    title.textContent = template.label;
    const meta = document.createElement('div');
    meta.className = 'notify-font-entry-meta';
    meta.textContent = `${fontBytesLabel(template.size) || '示例'} · 填入后可改名，不会自动下载`;
    text.append(title, meta);
    const fill = document.createElement('button');
    fill.type = 'button';
    fill.className = 'btn-secondary compact-btn';
    fill.textContent = '填入';
    fill.disabled = isBusy();
    fill.addEventListener('click', () => fillTemplate(template));
    li.append(text, fill);
    return li;
  }

  function syncApplyButton(lib) {
    publishScopes(lib);
    const apply = $('notify-card-font-apply');
    if (!apply) return;
    const pending = pendingSelection(lib);
    const installing = (lib?.installing || []).length > 0;
    apply.disabled = isBusy() || !lib || !pending || installing;
    apply.textContent = '应用选择';
  }

  function renderEmoji(lib) {
    const list = $('notify-card-emoji-font');
    if (!list || !lib?.emoji) {
      if (list) reconcileChildren(list, []);
      return;
    }
    const emoji = lib.emoji;
    const li = document.createElement('li');
    li.className = 'notify-font-entry notify-font-emoji-row';
    const label = document.createElement('label');
    label.className = 'notify-font-check';
    const input = document.createElement('input');
    input.type = 'checkbox';
    input.checked = emojiChecked(lib);
    input.disabled = isBusy();
    input.setAttribute('aria-label', `启用 ${emoji.label}`);
    input.addEventListener('change', () => {
      emojiDraft = input.checked;
      label.classList.toggle('is-selected', input.checked);
      updateSummary(library());
      syncApplyButton(library());
    });
    label.classList.toggle('is-selected', input.checked);
    label.append(input);
    const text = document.createElement('div');
    text.className = 'notify-font-entry-text';
    const title = document.createElement('div');
    title.className = 'notify-font-entry-title';
    title.textContent = emoji.label || 'OpenMoji';
    const meta = document.createElement('div');
    meta.className = 'notify-font-entry-meta';
    meta.textContent = '标题 emoji 用这项，不进随机池';
    text.append(title, meta);
    li.append(label, text);
    reconcileChildren(list, [li]);
  }

  function render() {
    const list = $('notify-card-font-list');
    if (!list) return;
    const lib = library();
    const apply = $('notify-card-font-apply');
    if (apply) apply.disabled = isBusy() || !lib;
    const entries = lib?.entries || [];
    const templates = lib?.templates || [];
    const sig = JSON.stringify([
      lib?.revision,
      entries.map(e => [e.id, e.label, e.install_state, e.active, e.source_hint, e.last_error]),
      templates.map(t => t.id),
      lib?.emoji,
      lib?.installing,
      isBusy(),
      [...checkDraft.entries()],
      emojiDraft,
      draft.source,
      draftDirty,
    ]);
    if (sig !== listSig) {
      listSig = sig;
      reconcileChildren(list, entries.map(entry => entryRow(entry, lib)));
      const empty = $('notify-card-font-installed-empty');
      if (empty) {
        empty.hidden = entries.length > 0;
        empty.textContent = '还没有字体。添加下载链接或上传文件，或从示例填入。';
      }
      const count = $('notify-card-font-installed-count');
      if (count) count.textContent = entries.length ? `${entries.length} 个` : '0 个';
      const templateList = $('notify-card-font-template-list');
      if (templateList) reconcileChildren(templateList, templates.map(templateRow));
      const templateWrap = $('notify-card-font-templates');
      if (templateWrap) templateWrap.hidden = templates.length === 0;
      renderEmoji(lib);
    }
    syncAddForm();
    updateSummary(lib);
    syncApplyButton(lib);
    syncDisclosure();
    const preview = $('notify-card-font-preview');
    const previewClose = $('notify-card-font-preview-close');
    if (preview) {
      preview.hidden = !previewUrl;
      if (previewUrl) preview.src = previewUrl;
    }
    if (previewClose) previewClose.hidden = !previewUrl;
  }

  async function ingestFontsPayload(data) {
    const fonts = data?.fonts || data?.card_font || data;
    if (!fonts) return;
    const settings = getSettings();
    if (!settings) return;
    settings.card_font = mergeLibraryIntoCard(settings.card_font, fonts);
    setSettingsCard?.(settings.card_font);
    clearDraftChecks();
    listSig = '';
    render();
  }

  async function applySelection() {
    const lib = library();
    if (!lib) return;
    const error = $('notify-card-font-error');
    if (error) {
      error.hidden = true;
      error.textContent = '';
    }
    const active = lib.entries.filter(entry => entryChecked(entry) && entry.install_state === 'installed').map(entry => entry.id);
    const missing = cardFontApplyError(active, lib.available);
    // Empty pool is allowed when system fallback exists; fail-closed copy only when unavailable.
    if (missing && active.length === 0 && lib.available === false) {
      if (error) {
        error.textContent = '没有可用字体时，用系统回落或上次成功的字。请先安装字体。';
        error.hidden = false;
      }
      return;
    }
    const button = $('notify-card-font-apply');
    setButtonLoading(button, null, true);
    onBusy(true);
    selectionSaving = true;
    publishScopes();
    try {
      const result = await putJson('/api/notify/fonts/selection', {
        expected_revision: revision(),
        active,
        emoji: emojiChecked(lib),
      });
      await ingestFontsPayload(result?.data);
      showNotification('已应用字体选择', 'success');
    } catch (err) {
      if (error) {
        error.textContent = fontConflictMessage(err);
        error.hidden = false;
      }
      if ((err?.body?.data?.code || err?.body?.code) === 'card_font_revision') {
        await refreshLibrary();
      }
    } finally {
      selectionSaving = false;
      setButtonLoading(button, null, false);
      onBusy(false);
      render();
    }
  }

  async function refreshLibrary() {
    try {
      const result = await getJson('/api/notify/fonts');
      await ingestFontsPayload(result?.data);
    } catch {
      /* poll path still refreshes card_font */
    }
  }

  async function addAndInstall() {
    const lib = library();
    if (!lib) return;
    const error = $('notify-card-font-error');
    if (error) {
      error.hidden = true;
      error.textContent = '';
    }
    const label = (draft.label || $('notify-card-font-add-label')?.value || '').trim();
    if (!label) {
      if (error) {
        error.textContent = '请填写字体名称';
        error.hidden = false;
      }
      return;
    }
    const button = $('notify-card-font-add');
    setButtonLoading(button, null, true);
    onBusy(true);
    addSaving = true;
    publishScopes();
    try {
      let body;
      if (draft.source === SOURCE_UPLOAD) {
        if (!draft.file) {
          throw Object.assign(new Error('请选择字体文件'), { body: {} });
        }
        body = {
          expected_revision: revision(),
          label,
          upload_filename: draft.fileName || draft.file.name || 'upload.ttf',
        };
      } else {
        const url = (draft.url || $('notify-card-font-add-url')?.value || '').trim();
        if (!url) throw Object.assign(new Error('请填写字体文件直链（HTTPS）'), { body: {} });
        body = {
          expected_revision: revision(),
          label,
          urls: [url],
        };
      }
      const created = await postJson('/api/notify/fonts', body, { timeoutMs: 60000 });
      await ingestFontsPayload(created?.data);
      const createdLib = libraryFromCard(created?.data?.fonts);
      const newId = createdLib?.entries?.[createdLib.entries.length - 1]?.id
        || library()?.entries?.slice(-1)[0]?.id;
      if (!newId) throw Object.assign(new Error('添加成功但未返回条目'), { body: {} });
      if (draft.source === SOURCE_UPLOAD && draft.file) {
        const bytes = await draft.file.arrayBuffer();
        const uploaded = await fetchWithWebUiAuth(
          `/api/notify/fonts/${encodeURIComponent(newId)}/file?expected_revision=${revision()}`,
          {
            method: 'POST',
            headers: {
              'Content-Type': 'application/octet-stream',
              'x-filename': draft.fileName || draft.file.name || 'upload.ttf',
            },
            body: bytes,
            timeoutMs: 300000,
          },
          async response => {
            const text = await response.text();
            let result = null;
            try { result = text ? JSON.parse(text) : null; } catch { /* ignore */ }
            if (!response.ok) {
              throw Object.assign(new Error(result?.message || '上传失败'), { status: response.status, body: result });
            }
            return result;
          },
        );
        await ingestFontsPayload(uploaded?.data || uploaded);
      } else if (draft.source === SOURCE_DOWNLOAD) {
        const installed = await postJson(`/api/notify/fonts/${encodeURIComponent(newId)}/install`, {
          expected_revision: revision(),
          force: false,
        }, { timeoutMs: 300000 });
        await ingestFontsPayload(installed?.data);
      }
      draft = { label: '', url: '', source: draft.source, file: null, fileName: '' };
      draftDirty = false;
      const labelEl = $('notify-card-font-add-label');
      const urlEl = $('notify-card-font-add-url');
      if (labelEl) labelEl.value = '';
      if (urlEl) urlEl.value = '';
      showNotification('字体已添加', 'success');
    } catch (err) {
      draftDirty = true;
      if (error) {
        error.textContent = fontConflictMessage(err) || '安装失败，已保留这条设置';
        error.hidden = false;
      }
    } finally {
      addSaving = false;
      setButtonLoading(button, null, false);
      onBusy(false);
      render();
    }
  }

  async function fillTemplate(template) {
    const error = $('notify-card-font-error');
    if (error) {
      error.hidden = true;
      error.textContent = '';
    }
    onBusy(true);
    try {
      const result = await postJson('/api/notify/fonts', {
        expected_revision: revision(),
        label: template.label,
        from_template: template.id,
      });
      await ingestFontsPayload(result?.data);
      showNotification('已从示例填入，可改名后安装', 'success');
    } catch (err) {
      if (error) {
        error.textContent = fontConflictMessage(err);
        error.hidden = false;
      }
    } finally {
      onBusy(false);
      render();
    }
  }

  async function installFont(id, force = false) {
    const error = $('notify-card-font-error');
    if (error) {
      error.hidden = true;
      error.textContent = '';
    }
    onBusy(true);
    listSig = '';
    render();
    try {
      const result = await postJson(`/api/notify/fonts/${encodeURIComponent(id)}/install`, {
        expected_revision: revision(),
        force: Boolean(force),
      }, { timeoutMs: 300000 });
      await ingestFontsPayload(result?.data);
      showNotification('字体已安装', 'success');
    } catch (err) {
      if (error) {
        error.textContent = fontConflictMessage(err);
        error.hidden = false;
      }
      await refreshLibrary();
    } finally {
      onBusy(false);
      render();
    }
  }

  async function patchFont(id, patch) {
    const error = $('notify-card-font-error');
    if (error) {
      error.hidden = true;
      error.textContent = '';
    }
    onBusy(true);
    try {
      const result = await jsonRequest('PATCH', `/api/notify/fonts/${encodeURIComponent(id)}`, {
        expected_revision: revision(),
        ...patch,
      });
      await ingestFontsPayload(result?.data);
      showNotification('字体已更新', 'success');
    } catch (err) {
      if (error) {
        error.textContent = fontConflictMessage(err);
        error.hidden = false;
      }
      listSig = '';
      render();
    } finally {
      onBusy(false);
    }
  }

  async function deleteFont(entry) {
    const error = $('notify-card-font-error');
    if (error) {
      error.hidden = true;
      error.textContent = '';
    }
    onBusy(true);
    try {
      const result = await jsonRequest(
        'DELETE',
        `/api/notify/fonts/${encodeURIComponent(entry.id)}?expected_revision=${revision()}`,
      );
      await ingestFontsPayload(result?.data);
      checkDraft.delete(entry.id);
      showNotification('字体已删除', 'success');
    } catch (err) {
      if (error) {
        error.textContent = fontConflictMessage(err);
        error.hidden = false;
      }
    } finally {
      onBusy(false);
      render();
    }
  }

  async function previewFont(id) {
    const error = $('notify-card-font-error');
    if (error) {
      error.hidden = true;
      error.textContent = '';
    }
    try {
      const blob = await fetchWithWebUiAuth(
        `/api/notify/fonts/${encodeURIComponent(id)}/preview`,
        { method: 'GET', timeoutMs: 60000 },
        async response => {
          if (!response.ok) {
            let result = null;
            try { result = JSON.parse(await response.text()); } catch { /* ignore */ }
            throw Object.assign(new Error(result?.message || '预览失败'), { status: response.status, body: result });
          }
          return response.blob();
        },
      );
      if (previewObjectUrl) URL.revokeObjectURL(previewObjectUrl);
      previewObjectUrl = URL.createObjectURL(blob);
      previewUrl = previewObjectUrl;
      render();
    } catch (err) {
      if (error) {
        error.textContent = fontConflictMessage(err);
        error.hidden = false;
      }
    }
  }

  function wire() {
    $('notify-card-font-disclosure')?.addEventListener('click', () => {
      if (!library()) return;
      open = !open;
      syncDisclosure();
    });
    $('notify-card-font-apply')?.addEventListener('click', applySelection);
    $('notify-card-font-add')?.addEventListener('click', addAndInstall);
    $('notify-card-font-source-download')?.addEventListener('click', () => {
      draft.source = SOURCE_DOWNLOAD;
      draftDirty = true;
      syncAddForm();
    });
    $('notify-card-font-source-upload')?.addEventListener('click', () => {
      draft.source = SOURCE_UPLOAD;
      draftDirty = true;
      syncAddForm();
    });
    $('notify-card-font-add-label')?.addEventListener('input', event => {
      draft.label = event.target.value;
      draftDirty = true;
      publishScopes();
    });
    $('notify-card-font-add-url')?.addEventListener('input', event => {
      draft.url = event.target.value;
      draftDirty = true;
      publishScopes();
    });
    $('notify-card-font-add-file')?.addEventListener('change', event => {
      const file = event.target.files?.[0] || null;
      draft.file = file;
      draft.fileName = file?.name || '';
      draftDirty = true;
      syncAddForm();
      publishScopes();
    });
    $('notify-card-font-preview-close')?.addEventListener('click', () => {
      previewUrl = '';
      if (previewObjectUrl) {
        URL.revokeObjectURL(previewObjectUrl);
        previewObjectUrl = '';
      }
      render();
    });
  }

  return {
    render,
    wire,
    refreshLibrary,
    // expose for tests
    libraryFromCard,
    installStateLabel,
    pendingSelection: () => pendingSelection(library()),
  };
}
