import { sharedBinding, sameSharedBinding, sharedOutcomeUnknown } from './notify-shared.js';
import { publishNotifyScope } from './notify-scope-status.js';

export const CHARACTER_REFERENCE_MAX_BYTES = 3 * 1024 * 1024 - 4096;

export function characterReferenceFileProblem(file) {
  if (!file) return '先选择一张角色参考图。';
  if (!file.size || file.size > CHARACTER_REFERENCE_MAX_BYTES) return `参考图需大于 0 字节且最多 ${CHARACTER_REFERENCE_MAX_BYTES.toLocaleString('en-US')} 字节（约 3 MiB）。`;
  if (!['image/png', 'image/jpeg', 'image/gif', 'image/webp'].includes(file.type)) return '请选择 PNG、JPEG、GIF 或 WebP 图片。';
  return '';
}

export function characterUploadMatches(value, operation) {
  const asset = value?.asset;
  return Boolean(operation && value?.operation_id === operation.id && asset?.reference_only === true
    && asset.sha256 === operation.sha256 && asset.bytes === operation.bytes
    && typeof asset.id === 'string' && asset.id && typeof asset.file === 'string' && asset.file
    && typeof asset.name === 'string');
}

export function createCharacterUpload({ doc, canStart, getTarget, getBinding, getAuthority, read, write, onSaved }) {
  const element = id => doc.getElementById(`notify-character-upload-${id}`);
  let working = false;
  let pending = null;
  const message = text => { if (element('message')) element('message').textContent = text; };

  function availabilityChanged() {
    if (element('file')) element('file').disabled = working || Boolean(pending) || !canStart();
    if (element('submit')) {
      element('submit').disabled = working || Boolean(pending) || !canStart() || Boolean(characterReferenceFileProblem(element('file')?.files?.[0]));
      element('submit').textContent = working ? '正在处理参考图…' : '上传参考图';
    }
    if (element('recover')) { element('recover').hidden = !pending; element('recover').disabled = working; }
    if (element('end-wait')) {
      element('end-wait').hidden = !pending?.observed;
      element('end-wait').disabled = working || !sameSharedBinding(pending?.observed, getAuthority());
    }
    publishNotifyScope({ id: 'character-upload', label: '参考图上传', target: 'notify-character-panel',
      state: pending ? 'pending' : working ? 'saving' : 'clean', detail: pending ? '原上传结果待核对，请重新读取上传结果。' : '' }, doc);
  }

  async function accept(response, operation) {
    if (!sameSharedBinding(response, operation.binding) || !characterUploadMatches(response?.data, operation)) {
      throw new Error('上传回执未确认');
    }
    const selected = await onSaved(response.data.asset, operation.intent, operation.binding);
    pending = null;
    if (element('file')) element('file').value = '';
    message(selected ? `已上传到 ${operation.binding.writer}，尚未保存人物关联。请选择图中角色并保存。`
      : `已上传到 ${operation.binding.writer}。当前关联草稿已保留；重新选择素材后再保存关联。`);
  }

  async function upload() {
    if (working || pending || !canStart()) return;
    const file = element('file')?.files?.[0];
    const problem = characterReferenceFileProblem(file);
    if (problem) { message(problem); return; }
    const binding = sharedBinding(getBinding());
    if (!binding) return;
    const intent = structuredClone(getTarget());
    working = true; message('正在读取并校验参考图…'); availabilityChanged();
    let operation = null;
    let received = false;
    try {
      if (!globalThis.crypto?.subtle) throw new Error('此浏览器需通过 HTTPS 或 localhost 打开页面才能校验参考图。');
      const bytes = new Uint8Array(await file.arrayBuffer());
      if (bytes.length !== file.size) throw new Error('文件读取不完整，请重新选择。');
      const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes));
      const sha256 = [...digest].map(value => value.toString(16).padStart(2, '0')).join('');
      if (!canStart() || !sameSharedBinding(binding, getBinding()) || element('file')?.files?.[0] !== file) {
        throw new Error('保存节点或文件已变化，请检查后重新上传。');
      }
      let binary = '';
      for (let offset = 0; offset < bytes.length; offset += 0x8000) binary += String.fromCharCode(...bytes.subarray(offset, offset + 0x8000));
      const name = [...String(file.name || '').replace(/\.[^.]+$/, '').replace(/[\u0000-\u001f\u007f-\u009f]/gu, '').trim()].slice(0, 64).join('') || '角色参考图';
      operation = { id: `r${sha256}`, sha256, bytes: bytes.length, binding, intent };
      message(`正在上传到 ${binding.writer}…`);
      const response = await write('character_reference_upload', { operation_id: operation.id, sha256, name, base64: btoa(binary) }, binding);
      received = true;
      await accept(response, operation);
    } catch (error) {
      if (operation && (received || sharedOutcomeUnknown(error))) {
        pending = operation;
        message(`上传结果待核对，原文件与保存节点 ${binding.writer} 已保留；请重新读取上传结果，不会重复提交。`);
      } else message(error.message || '上传未完成，请检查参考图。');
    } finally { working = false; availabilityChanged(); }
  }

  async function recover() {
    if (working || !pending) return;
    const operation = pending;
    working = true; message('正在读取原上传结果…'); availabilityChanged();
    try {
      await accept(await read('character_reference_upload_status', { operation_id: operation.id }, operation.binding), operation);
    } catch {
      try {
        const comparison = await read('characters', {}, null);
        if (sameSharedBinding(comparison, getAuthority()) && Array.isArray(comparison?.data?.assets)) {
          operation.observed = sharedBinding(comparison);
        }
      } catch {}
      message(operation.observed
        ? `已读取当前保存节点 ${operation.observed.writer}，仍无法确认原节点 ${operation.binding.writer} 的上传结果。可继续核对，或明确结束等待；关联草稿保留。`
        : `原上传结果仍待核对（保存节点 ${operation.binding.writer}）。当前草稿保留，不会重复提交。`);
    } finally { working = false; availabilityChanged(); }
  }

  function endWait() {
    if (working || !pending?.observed || !sameSharedBinding(pending.observed, getAuthority())) return;
    if (!window.confirm('结束对原上传结果的等待？这不会确认成功或失败，也不会重传原图片；当前关联草稿保留。')) return;
    const writer = pending.binding.writer;
    pending = null;
    if (element('file')) element('file').value = '';
    message(`已结束对 ${writer} 上传结果的等待，原结果仍未知，未重新提交。关联草稿保留；重新读取关联后可选择其他参考图。`);
    availabilityChanged();
  }

  function wire() {
    element('submit')?.addEventListener('click', upload);
    element('recover')?.addEventListener('click', recover);
    element('end-wait')?.addEventListener('click', endWait);
    element('file')?.addEventListener('change', () => {
      if (working || pending) return;
      message(characterReferenceFileProblem(element('file')?.files?.[0])); availabilityChanged();
    });
    availabilityChanged();
  }

  return { wire, availabilityChanged, upload, recover };
}
