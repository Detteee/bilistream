import { sharedBinding, sameSharedBinding } from './notify-shared-binding.js';
import { imageGenerationIssues, imageGenerationPatch } from './notify-image-generation.js';

const IMAGE_PLUGIN_ID = 'image-generation';
const PLUGIN_ZIP_BYTES = 3 * 1024 * 1024 - 4096;
export const ARTWORK_TYPES = { meme:'梗图', illustration:'插画', setting:'设定图', standing:'立绘', comic:'漫画', other:'其他' };
export const REFERENCE_PURPOSES = { identity:'人物形象', style:'画风', layout:'构图', base:'编辑底图' };
const string = value => typeof value === 'string' ? value : '';
const array = value => Array.isArray(value) ? value : [];

export function pluginUrl(value) {
  try {
    const url = new URL(value);
    return ['https:', 'http:'].includes(url.protocol) && !url.username && !url.password ? url.href : null;
  } catch { return null; }
}

export function pluginFromResponse(raw) {
  const id = string(raw?.id);
  const system = id === IMAGE_PLUGIN_ID && raw.kind === 'image_generation' && raw.origin === 'system';
  const external = id && id !== IMAGE_PLUGIN_ID && raw.kind === 'characters' && raw.origin === 'external';
  if ((!system && !external) || typeof raw.installed !== 'boolean'
    || (system && !raw.installed)
    || (raw.installed && (typeof raw.enabled !== 'boolean' || !Number.isSafeInteger(raw.revision) || raw.revision < 1
      || !Number.isSafeInteger(raw.generation) || raw.generation < 1 || !raw.characters || typeof raw.characters !== 'object' || Array.isArray(raw.characters)))) {
    throw new Error('插件响应不完整，已有状态已保留。');
  }
  const {characters, ...metadata} = raw;
  if (raw.installed && Object.entries(characters).some(([id, member]) => !member || id !== member.character_id
    || typeof member.enabled !== 'boolean' || typeof member.deleted !== 'boolean')) {
    throw new Error('插件成员响应不完整，已有状态已保留。');
  }
  return { ...metadata, id, name:string(raw.name) || id, description:string(raw.description), version:string(raw.version),
    enabled:raw.enabled === true, members:raw.installed ? Object.values(characters) : [], profiles:[],
    download_url:pluginUrl(raw.download_url), source_id:'', settings:raw.settings ?? null };
}

export function pluginIsImage(plugin) {
  return plugin?.id === IMAGE_PLUGIN_ID;
}

export function pluginOrigin(plugin) {
  return plugin?.origin === 'system' ? '随程序提供' : '外部资料插件';
}

export function pluginStateLine(plugin) {
  if (!plugin.installed) return '尚未安装';
  return `${plugin.enabled ? '已启用' : '已停用'}${plugin.version ? ` · v${plugin.version.replace(/^v/, '')}` : ''}`;
}

export function pluginMatches(plugin, query = '', kind = '') {
  const needle = String(query).trim().toLocaleLowerCase();
  return (!kind || (kind === 'image' ? pluginIsImage(plugin) : !pluginIsImage(plugin)))
    && (!needle || [plugin.id,plugin.name,plugin.description,plugin.author].join(' ').toLocaleLowerCase().includes(needle));
}

export function pluginImageSettings(raw = {}) {
  return { planner_routes:array(raw.planner_routes).map(route => ({provider_id:string(route.provider_id), model_id:string(route.model_id)})),
    provider_id:string(raw.provider_id), model_id:string(raw.model_id), per_group_hourly:raw.per_group_hourly ?? 3 };
}

export function imagePluginSettingsPatch(raw) {
  const settings = pluginImageSettings(raw);
  const image = imageGenerationPatch({ ...settings, enabled:false });
  const issue = imageGenerationIssues(image)[0];
  if (issue) throw new Error(issue.message);
  if (settings.planner_routes.length > 8) throw new Error('生图规划最多 8 条线路。');
  const seen = new Set();
  for (const route of settings.planner_routes) {
    if (!route.provider_id || !route.model_id) throw new Error('请完整选择生图规划提供商与模型。');
    const key = JSON.stringify(route);
    if (seen.has(key)) throw new Error('生图规划线路不能重复。');
    seen.add(key);
  }
  return { ...settings, per_group_hourly:Number(String(settings.per_group_hourly).trim()) };
}

function artworkView(work) {
  if (!string(work?.id)) throw new Error('作品缺少稳定标识，已有内容已保留。');
  return { ...work, description:string(work.description), types:array(work.types), tags:array(work.tags),
    author:string(work.author), credit:string(work.submission_credit), preview_url:pluginUrl(work.preview_url),
    original_url:pluginUrl(work.original_url), work_url:pluginUrl(work.work_url), source_url:pluginUrl(work.source_url),
    rights:work.rights || {}, license_note:string(work.license_note) };
}

export function catalogueArtwork(work) {
  return { ...artworkView(work), work_id:work.id, title:string(work.title) || work.id,
    character_ids:array(work.character_ids), revision:0 };
}

export function savedArtwork(work) {
  if (!string(work?.work_id) || !Number.isSafeInteger(work.revision) || work.revision < 1 || !Array.isArray(work.roles)) {
    throw new Error('已保存作品响应不完整，已有内容已保留。');
  }
  return { ...artworkView(work), title:string(work.name) || work.id, character_ids:work.roles.map(role => role.character_id),
    source_url:pluginUrl(work.original_source_url), work_digest:work.content_digest };
}

export function galleryImportTargets(data) {
  if (!Number.isSafeInteger(data?.revision) || data.revision < 0 || !Array.isArray(data.packs)
    || !string(data.saving_node) || new Set(data.packs.map(pack => pack?.id)).size !== data.packs.length
    || data.packs.some(pack => !string(pack?.id) || !string(pack.name)
      || !pack.categories || typeof pack.categories !== 'object' || Array.isArray(pack.categories)
      || Object.entries(pack.categories).some(([id, category]) => !id || typeof category?.description !== 'string'))) {
    throw new Error('图库目标响应不完整，请重新读取目标。');
  }
  return data;
}

export function artworkQuery(filters, cursor = null) {
  const query = String(filters.query || '').trim();
  if ([...query].length > 128) throw new Error('作品关键词最多 128 字。');
  return { plugin_id:filters.plugin_id, source_id:filters.source_id || '',
    character_id:filters.character_id || '', query, types:filters.type ? [filters.type] : [],
    tags:String(filters.tags || '').split(/[,，]/).map(value => value.trim()).filter(Boolean),
    author:String(filters.author || '').trim() || null, sort:filters.sort || 'newest', limit:25,
    ...(cursor ? {cursor} : {}) };
}

export function artworkSelectionKey(work, sourceId = '') {
  return `${sourceId || work.source_id}\n${work.work_id || work.id}`;
}

export function createArtworkState() {
  return { plugin_id:'', source_id:'', character_id:'', query:'', type:'', tags:'', author:'', sort:'newest',
    mode:'catalogue', items:[], total:null, page:0, cursors:[null], next:null, stamp:'', binding:null,
    selected:new Map(), readVersion:0, detailVersion:0, loading:false, stale:false,
    receive(data, page, binding) {
      if (!Array.isArray(data?.items) || data.items.length > 50 || !Number.isSafeInteger(data.total) || data.total < 0) {
        throw new Error('作品列表响应不完整，原列表与选择已保留。');
      }
      const items = data.items.map(this.mode === 'selected' ? savedArtwork : catalogueArtwork);
      const stamp = string(data.catalogue_stamp);
      if (this.mode === 'catalogue' && !stamp) throw new Error('作品目录缺少版本，原列表与选择已保留。');
      if (this.mode==='catalogue' && page && this.stamp && stamp !== this.stamp) throw new Error('作品目录已更新，请从第一页重新读取；勾选的作品保留。');
      this.items = items; this.total = data.total; this.page = page;
      this.next = this.mode === 'selected' ? (data.next == null ? null : String(data.next)) : data.next_cursor || null;
      this.cursors[page + 1] = this.next; this.cursors.length = page + 2; this.stamp = stamp;
      this.binding = sharedBinding(binding); this.health = data.source_health || null;
      this.stale = this.health?.ok === false;
    },
    select(work, checked) {
      const key = artworkSelectionKey(work,this.source_id);
      if (checked) this.selected.set(key,{ work:structuredClone(work), catalogue_stamp:work.catalogue_stamp||this.stamp, binding:this.binding, character_id:this.character_id, plugin_id:this.mode==='selected'?work.plugin_id||'':this.plugin_id, source_id:work.source_id||this.source_id });
      else this.selected.delete(key);
    },
    selectedCurrent(current) {
      return [...this.selected.values()].every(item => sameSharedBinding(item.binding,current));
    },
  };
}

export function emptyCharacterDesign(characterId = '') {
  return { id:'', character_id:characterId, name:'', description:'', enabled:true, reference_bindings:[], provenance:'user_supplied', revision:0,generation:0,updated_at:0,plugin_id:null,deleted:false };
}

export function validateDesign(raw) {
  const design = structuredClone(raw);
  if (!/^[A-Za-z0-9._:-]{1,128}$/.test(design.id || '')) throw new Error('请为外观版本填写字母、数字、点、冒号、下划线或短横线组成的 ID。');
  if (!design.character_id || !String(design.name || '').trim()) throw new Error('请选择角色并填写外观版本名称。');
  if (new TextEncoder().encode(design.description || '').length > 8192) throw new Error('外观描述超过 8192 UTF-8 字节，原文尚未保存。');
  if (new TextEncoder().encode(JSON.stringify(design)).length > 16384) throw new Error('外观版本与参考信息超过 16 KiB，原文尚未保存。');
  for (const binding of array(design.reference_bindings)) {
    if (!binding.id || !Object.hasOwn(REFERENCE_PURPOSES,binding.purpose)) throw new Error('参考图需有稳定标识和明确用途。');
  }
  return design;
}

export function pluginPackageProblem(file) {
  if (!file) return '先选择插件 ZIP。';
  if (!file.size || file.size > PLUGIN_ZIP_BYTES) return '插件 ZIP 需大于 0 字节且不超过约 3 MiB。';
  if (!/\.zip$/i.test(file.name || '')) return '请选择插件 ZIP 文件。';
  return '';
}

export function sourceHealthLine(health) {
  const fetchedAt = health?.fetched_at || '';
  const time = typeof fetchedAt === 'number' ? new Date(fetchedAt * 1000).toLocaleString('zh-CN') : fetchedAt;
  if (health?.ok === false || health?.error) return `${time ? '使用已有目录 · ' : ''}来源暂不可用${health.error ? `：${health.error}` : '，可重新读取'}。`;
  return time ? `目录更新于 ${time}` : '作品图片按需预览，选择范围覆盖完整目录。';
}
