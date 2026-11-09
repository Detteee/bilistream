import { jsonRequest } from './api.js';

const READ_OPERATIONS = new Set(['settings', 'knowledge_list', 'knowledge_document', 'meme_list', 'packs', 'learning_list', 'learning_detail', 'learning_export', 'administrators', 'characters', 'persona_presets', 'persona_preview', 'character_asset', 'character_reference_upload_status', 'character_catalogue', 'character_detail', 'character_initialize_preview', 'character_profile_delete_preview', 'learning_lifecycle', 'learning_catalogue', 'learning_entry', 'learning_history', 'learning_operation', 'learning_history_preview', 'learning_delete_preview', 'publication_prepare', 'publication_preview']);
const WRITE_OPERATIONS = new Set(['config', 'providers', 'search', 'decide', 'personas', 'persona_install', 'member_name', 'member_delete', 'memory_delete', 'knowledge_upload', 'knowledge_create', 'knowledge_save', 'knowledge_delete', 'meme_create', 'meme_bulk', 'meme_save', 'meme_delete', 'pack_import', 'learning_review', 'learning_revert', 'learning_edit', 'administrator_save', 'administrator_delete', 'character_save', 'character_reference_upload', 'character_initialize', 'character_profile_save', 'character_profile_delete', 'learning_activate', 'learning_entry_edit', 'learning_entry_delete', 'learning_entry_merge', 'learning_change_review', 'learning_change_revert', 'learning_history_clear', 'publication_commit', 'publication_export']);

export function sharedBinding(value) {
  const source = value?.shared_edit?.binding ?? value?.sharedEdit?.binding ?? value?.binding ?? value;
  if (!source || typeof source.writer !== 'string' || !source.writer.trim()
    || source.writer.length > 128 || /[\u0000-\u0020\u007f]/.test(source.writer)
    || typeof source.namespace !== 'string' || !/^[a-f0-9]{64}$/.test(source.namespace)) return null;
  return Object.freeze({ writer: source.writer, namespace: source.namespace });
}

export function sameSharedBinding(left, right) {
  const first = sharedBinding(left);
  const second = sharedBinding(right);
  return Boolean(first && second && first.writer === second.writer && first.namespace === second.namespace);
}

export function sharedEdit(value) {
  const source = value?.shared_edit ?? value?.sharedEdit;
  const binding = sharedBinding(source);
  return binding && source?.version === 1 && source.writer === binding.writer
    ? { version: 1, writable: source.writable === true, writer: binding.writer, binding }
    : null;
}

export function sharedOutcomeUnknown(error) {
  const outcome = error?.body?.data?.outcome;
  if (outcome === 'not_sent') return false;
  return outcome === 'unknown' || outcome === 'committed' || error?.outcomeUncertain === true
    || !error?.status || error?.invalidResponse === true || error.status >= 500;
}

export function sharedBindingError() {
  return Object.assign(new Error('保存节点或成员版本已变化，草稿已保留。请重新读取并核对后保存。'), {
    status: 409, body: { success: false, data: { code: 'shared_binding_changed', outcome: 'not_sent' } },
  });
}

async function requestShared(kind, operation, payload, expected) {
  const write = kind === 'write';
  if (!(write ? WRITE_OPERATIONS : READ_OPERATIONS).has(operation)) {
    throw Object.assign(new Error('不支持的共用设置操作。'), { status: 400 });
  }
  const binding = sharedBinding(expected);
  if (write && !binding || expected != null && !binding) throw sharedBindingError();
  const result = await jsonRequest('POST', `/api/notify/shared/${kind}`, {
    operation, payload, binding,
  }, { replayAfterLogin: false });
  if (result?.success !== true) {
    throw Object.assign(new Error(result?.message || '共用设置操作未完成。'), {
      status: write ? 503 : 502, body: result,
    });
  }
  const metadata = sharedEdit(result);
  if (!metadata || binding && !sameSharedBinding(binding, metadata.binding)) {
    const error = sharedBindingError();
    if (write) {
      error.body.data.outcome = 'unknown';
      error.outcomeUncertain = true;
    }
    throw error;
  }
  const data = result.data && typeof result.data === 'object' && !Array.isArray(result.data)
    ? { ...result.data, shared_edit: metadata } : result.data;
  return { ...result, data, shared_edit: metadata };
}

export function sharedRead(operation, payload = {}, binding = null) {
  return requestShared('read', operation, payload, binding);
}

export function sharedWrite(operation, payload, binding) {
  return requestShared('write', operation, payload, binding);
}

export function mergeSharedSettings(local, response) {
  const shared = response?.data ?? response;
  const metadata = sharedEdit(response) ?? sharedEdit(shared);
  if (!metadata || !shared?.config?.llm || !Number.isSafeInteger(shared.revision)) return null;
  const runtime = {};
  for (const key of ['stickers', 'participation', 'kb_stats', 'meme_stats']) {
    if (Object.hasOwn(local?.llm || {}, key)) runtime[key] = local.llm[key];
  }
  return { ...shared, shared_edit: metadata, llm: { ...shared.llm, ...runtime },
    local_packs: local?.local_packs ?? local?.llm?.packs ?? null,
    local_probe: local?.local_probe ?? { providers: local?.llm?.providers ?? [], search: local?.llm?.search ?? null, decide: local?.llm?.decide ?? null } };
}

export function sharedQuery(path) {
  const query = new URL(path, 'http://localhost').searchParams;
  const payload = {};
  for (const [key, value] of query) {
    payload[key] = ['local_id', 'expected_revision', 'expected_generation'].includes(key) ? Number(value)
      : key === 'all' ? value === 'true' : value;
  }
  return payload;
}
