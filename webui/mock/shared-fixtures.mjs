import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { createNotifyState } from './notify-fixtures.mjs';
import { createContentFixture } from './content-fixtures.mjs';
import { createCharacterFixture } from './character-fixtures.mjs';
import { createLearningDebugFixture } from './learning-debug-fixtures.mjs';
import { createPluginFixture } from './plugin-fixtures.mjs';

const empty = Object.freeze({});
const notifyPath = '/api/notify/llm';
const readOperations = {
  settings: ['GET', '/api/notify'], knowledge_list: ['GET', `${notifyPath}/knowledge`],
  meme_list: ['GET', `${notifyPath}/meme`], packs: ['GET', `${notifyPath}/packs`],
  learning_list: ['GET', `${notifyPath}/learning`], learning_export: ['GET', `${notifyPath}/learning/export`],
  administrators: ['GET', `${notifyPath}/learning/administrators`], characters: ['GET', `${notifyPath}/learning/characters`],
  persona_presets: ['GET', `${notifyPath}/personas/presets`], persona_preview: ['POST', `${notifyPath}/personas/presets/preview`],
};
const writeOperations = {
  config: ['PUT', '/api/notify'], providers: ['PUT', `${notifyPath}/providers`],
  search: ['PUT', `${notifyPath}/search`], decide: ['PUT', `${notifyPath}/decide`],
  personas: ['PUT', `${notifyPath}/personas`], persona_install: ['POST', `${notifyPath}/personas/presets/install`],
  member_name: ['POST', `${notifyPath}/members/name`], member_delete: ['DELETE', `${notifyPath}/members`],
  memory_delete: ['DELETE', `${notifyPath}/memory`], knowledge_create: ['POST', `${notifyPath}/knowledge/documents`],
  meme_create: ['POST', `${notifyPath}/meme`], meme_bulk: ['POST', `${notifyPath}/meme/bulk`],
  pack_import: ['POST', `${notifyPath}/packs/import`], administrator_save: ['PUT', `${notifyPath}/learning/administrators`],
  administrator_delete: ['DELETE', `${notifyPath}/learning/administrators`], character_save: ['PUT', `${notifyPath}/learning/characters`],
};

export function createSharedFixture(notify, learning, record = () => {}) {
  let isolated = false;
  let writer = 'ny';
  let generation = 1;
  let readOnly = false;
  let destination = createNotifyState();
  let loseNext = '';
  let unknownNext = '';
  let absentNext = '';
  const calls = [];
  const management = createContentFixture();
  const characters = createCharacterFixture(learning.characters);
  const debug = createLearningDebugFixture();
  const plugins = createPluginFixture();
  let managementActive = false;
  const current = () => isolated ? destination : notify;
  const readSettings = state => structuredClone(state.route('GET', '/api/notify')[1].data);
  const metadata = () => {
    const status = notify.route('GET', '/api/notify/status')[1].data;
    const target = isolated ? writer : status.openid_writer?.node_id || 'local';
    const binding = { writer: target, namespace: createHash('sha256').update(`${target}:${generation}`).digest('hex') };
    return { version: 1, writer: target, writable: !readOnly && (isolated || status.openid_writer?.is_local === true), binding };
  };
  const matches = (binding, current) => binding?.writer === current.writer && binding?.namespace === current.namespace;
  const fail = (status, code, message, outcome = 'not_sent') => [status, { success: false, message, data: { code, outcome } }];

  function route(kind, request = {}) {
    const meta = metadata();
    const { operation, payload = empty, binding } = request;
    const write = kind === 'write';
    calls.push({ kind, operation, payload: structuredClone(payload), binding: structuredClone(binding || null) });
    if (Object.keys(request).some(key => !['operation', 'payload', 'binding'].includes(key))) return fail(400, 'invalid_request', '不支持的共用请求');
    if (write && !binding || binding && !matches(binding, meta.binding)) return fail(409, 'shared_binding_changed', '保存节点或成员版本已变化，草稿已保留。');
    if (write && !meta.writable) return fail(503, 'shared_unavailable', '当前保存节点暂不可用');
    if(write&&operation===absentNext){absentNext='';return fail(503,'shared_outcome_unknown','请求结果未知','unknown');}
    const pluginResult=plugins.route(operation,payload);
    if(pluginResult){
      pluginResult[1].shared_edit=meta;
      if(write)record({path:`/api/notify/shared/${operation}`,method:'POST',patch:structuredClone(payload),binding:structuredClone(binding)});
      if(write&&pluginResult[1].success&&operation===loseNext){loseNext='';return {lost:true};}
      if(write&&pluginResult[1].success&&operation===unknownNext){unknownNext='';return fail(503,'shared_outcome_unknown','请求已发送，结果未知','unknown');}
      return pluginResult;
    }
    const debugResult = debug.route(operation, payload, meta.writer);
    if (debugResult) {
      debugResult[1].shared_edit = meta;
      if (write) record({path:`/api/notify/shared/${operation}`,method:'POST',patch:structuredClone(payload),binding:structuredClone(binding)});
      return debugResult;
    }
    const characterResult = characters.route(operation,payload);
    if (characterResult) {
      characterResult[1].shared_edit = meta;
      if (write) record({path:`/api/notify/shared/${operation}`,method:'POST',patch:structuredClone(payload),binding:structuredClone(binding)});
      if (write && characterResult[1].success && operation === loseNext) { loseNext = ''; return {lost:true}; }
      if (write && characterResult[1].success && operation === unknownNext) { unknownNext = ''; return fail(503,'shared_outcome_unknown','请求已发送，结果未知','unknown'); }
      return characterResult;
    }
    const managed = management.route(operation,payload);
    if(managed){
      const answer=debug.overlay(operation,management.after(operation,managed));answer[1].shared_edit=meta;
      if(write)record({path:`/api/notify/shared/${operation}`,method:'POST',patch:structuredClone(payload),binding:structuredClone(binding)});
      if(write&&answer[1].success&&operation===loseNext){loseNext='';return {lost:true};}
      return answer;
    }
    let legacy = (write ? writeOperations : readOperations)[operation];
    let body = payload;
    let query = new URLSearchParams();
    if (!write && operation === 'knowledge_document') legacy = ['GET', `${notifyPath}/knowledge/documents/${encodeURIComponent(payload.id)}`];
    if (!write && operation === 'learning_detail') legacy = ['GET', `${notifyPath}/learning/changes/${encodeURIComponent(payload.id)}`];
    if (!write && operation === 'character_asset') {
      const assets = learning.route('GET', `${notifyPath}/learning/characters`)[1].data.assets;
      if (!assets.some(asset => asset.file === payload.file)) return fail(404, 'asset_missing', '没有该素材');
      return [200, { success: true, data: { content_type: 'image/png', base64: readFileSync(new URL('../src/icon.png', import.meta.url)).toString('base64') }, shared_edit: meta }];
    }
    if (write && ['knowledge_save', 'meme_save'].includes(operation)) {
      legacy = ['PUT', `${notifyPath}/${operation === 'knowledge_save' ? 'knowledge/documents' : 'meme'}/${encodeURIComponent(payload.id)}`];
      body = payload.body;
    }
    if (write && ['knowledge_delete', 'meme_delete'].includes(operation)) legacy = ['DELETE', `${notifyPath}/${operation === 'knowledge_delete' ? 'knowledge' : 'meme'}/${encodeURIComponent(payload.id)}`];
    if (write && ['member_delete', 'memory_delete'].includes(operation)) query = new URLSearchParams(payload);
    if (write && operation === 'knowledge_upload') {
      legacy = ['POST', `${notifyPath}/knowledge/documents`];
      body = { ...payload.query, kind: 'document', body: Buffer.from(payload.base64, 'base64').toString('utf8') };
    }
    if (write && operation === 'learning_review') legacy = ['POST', `${notifyPath}/learning/changes/${encodeURIComponent(payload.id)}/review`];
    if (write && operation === 'learning_revert') { legacy = ['POST', `${notifyPath}/learning/changes/${encodeURIComponent(payload.id)}/revert`]; body = payload.body; }
    if (write && operation === 'learning_edit') { legacy = ['PUT', `${notifyPath}/learning/entries/${encodeURIComponent(payload.id)}`]; body = payload.body; }
    if (!legacy) return fail(400, 'invalid_operation', '不支持的共用操作');
    const [method, path] = legacy;
    if(write)record({path,method,patch:structuredClone(body),query:Object.fromEntries(query),binding:structuredClone(binding)});
    const target = path.startsWith(`${notifyPath}/learning`) && !path.endsWith('/administrators') ? learning : current();
    let answer = target.route(method, path, body, query);
    if (!answer && operation === 'packs') answer = [200, { success: true, data: readSettings(current()).llm.packs }];
    if (!answer) return fail(404, 'fixture_missing', `缺少夹具 ${operation}`);
    answer = structuredClone(answer);
    debug.overlay(operation, answer);
    const data = answer[1].data;
    if(operation==='knowledge_list'&&managementActive&&data?.docs)data.docs.push(...management.documents());
    if (operation === 'settings' || operation === 'config' && answer[1].success) {
      const runtime = new Set(['stickers', 'participation', 'kb_stats', 'meme_stats']);
      answer[1].data = { revision: data.revision, secret_revision: data.secret_revision, config: { llm: data.config.llm },
        groups: data.groups, group_roster_revision: data.group_roster_revision,
        llm: Object.fromEntries(Object.entries(data.llm).filter(([key]) => !runtime.has(key))) };
    }
    if (operation === 'characters' && data) {
      data.publication = learning.route('GET', `${notifyPath}/learning`)[1].data.publication;
      answer[1].data = characters.overlay(data);
    }
    answer[1].shared_edit = meta;
    if (write && answer[1].success && operation === loseNext) { loseNext = ''; return { lost: true }; }
    if (write && answer[1].success && operation === unknownNext) { unknownNext = ''; return fail(503, 'shared_outcome_unknown', '请求已发送，结果未知', 'unknown'); }
    return answer;
  }

  return {
    route,
    control(body) {
      if(body.plugins)plugins.control(body.plugins);
      if (body.learning_debug != null) debug.control(body.learning_debug === true);
      if (body.characters) characters.control(body.characters);
      if (body.read_only != null) readOnly = body.read_only;
      if(body.management){managementActive=true;management.control(body.management);}
      if (body.reset) {
        isolated = true; destination = createNotifyState(); writer = body.writer || 'ny'; generation++;
        destination.setMode('bot-takeover'); calls.length = 0; loseNext = ''; unknownNext = '';absentNext='';
        for (let index = 0; index < 50; index++) destination.route('PUT', '/api/notify', { expected_revision: index + 1, config: { llm: { hourly_limit: 120 } } });
      }
      if (body.writer) { writer = body.writer; generation++; }
      if (body.namespace_change) generation++;
      if (body.loss_next) loseNext = body.loss_next;
      if (body.unknown_next) unknownNext = body.unknown_next;
      if (body.absent_next) absentNext = body.absent_next;
      return { binding: metadata().binding, local_revision: readSettings(notify).revision, writer_revision: readSettings(current()).revision };
    },
    snapshot() { return { calls: structuredClone(calls), binding: metadata().binding, local: readSettings(notify), writer: readSettings(current()), plugins:plugins.snapshot() }; },
    status(status) { return isolated ? { ...status, node_id: 'ca', openid_writer: { node_id: writer, is_local: false } } : status; },
  };
}
