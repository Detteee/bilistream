// Pack browsing and ordered conversation rules; no DOM or network calls.
export const STICKER_PATH = '/api/notify/llm/stickers';
export const STICKER_PAGE_SIZE = 64;
export const STICKER_FILE_BYTES = 4 * 1024 * 1024;
export const STICKER_ARCHIVE_BYTES = 64 * 1024 * 1024;
export const STICKER_IDS = Object.fromEntries([
  'library','market','rules','browse-pack','browse-category','filter','grid','count','info',
  'pack-new','pack-edit','pack-delete','pack-export','pack-editor','pack-id','pack-name','pack-enabled','pack-save','pack-cancel',
  'category-new','category-edit','category-delete','category-editor','category-name','category-description','category-save','category-cancel',
  'upload-name','upload-tags','upload-file','upload','select-page','selected-count','target-pack','target-category','move','delete',
  'page-prev','page-next','page-label','community-health','community-refresh','community-search','community-list','github-repo','github-ref','github-subpath','github-install','import-file','import',
  'rule-scope','rule-inherit-row','rule-inherit','rule-packs','rule-save','rule-reset','rule-dirty','rule-summary','error','result',
].map(key => [key, `notify-sticker-${key}`]));

const order = raw => [...new Set((Array.isArray(raw) ? raw : []).filter(id => typeof id === 'string' && id.trim()).map(id => id.trim()))];
export function stickerUiState(state) {
  state.stickersUI ??= { tab:'library',pack:'',category:'*',filter:'',page:0,selected:new Set(),targetPack:'',targetCategory:'',
    packDraft:null,categoryDraft:null,rulesDraft:null,ruleScope:'default',community:[],communityMeta:null,communityLoaded:false,communityQuery:'' };
  return state.stickersUI;
}
export function normalizeStickerRules(raw = {}) {
  if(!raw || typeof raw!=='object')raw={};
  return { default_packs: order(raw.default_packs), groups: Object.fromEntries(Object.entries(raw.groups || {})
    .filter(([id,ids]) => /^[1-9]\d*$/.test(id) && Array.isArray(ids)).map(([id,ids]) => [id,order(ids)])) };
}
export function normalizeStickerGallery(raw = {}) {
  const packs = (Array.isArray(raw?.packs) ? raw.packs : []).filter(pack => typeof pack?.id === 'string' && pack.id)
    .map(pack => ({ ...pack, name: String(pack.name || pack.id), enabled: pack.enabled !== false,
      categories: Object.fromEntries(Object.entries(pack.categories || {}).map(([id,meta]) => [id,{description:String(meta?.description ?? meta ?? '')}])) }));
  const items = (Array.isArray(raw?.items) ? raw.items : []).filter(item => item && typeof item.file === 'string')
    .map(item => ({ ...item, id: String(item.id || ''), pack_id: String(item.pack_id || 'local'), category: String(item.category || 'legacy'), name: String(item.name || '表情'), tags: order(item.tags) }));
  return { packs, items, rules: normalizeStickerRules(raw?.rules), groups: Array.isArray(raw?.groups) ? raw.groups : [], error: String(raw?.error || '') };
}
export function stickerPackPath(id, suffix = '') { return `${STICKER_PATH}/packs/${encodeURIComponent(id)}${suffix}`; }
export function stickerCategoryPath(pack, category) { return stickerPackPath(pack,`/categories/${encodeURIComponent(category)}`); }
export function stickerUploadTo(pack, category, name, tags = []) {
  const query = new URLSearchParams({pack_id:pack,category,name});
  if(tags.length)query.set('tags',tags.join(','));
  return `${STICKER_PATH}?${query}`;
}
export function stickerBrowseItems(gallery, pack, category = '*', query = '') {
  const needle=String(query).trim().toLocaleLowerCase();
  return gallery.items.filter(item => item.pack_id === pack && (category === '*' || item.category === category)
    && (!needle || `${item.name} ${item.category} ${item.tags.join(' ')}`.toLocaleLowerCase().includes(needle)));
}
export function stickerRuleSelection(rules, scope) {
  const own=scope !== 'default' && Object.hasOwn(rules.groups,scope);
  return { inherit: scope !== 'default' && !own, ids: own ? [...rules.groups[scope]] : [...rules.default_packs] };
}
export function stickerRuleChange(rules, scope, ids, inherit = false) {
  const next=normalizeStickerRules(rules);
  if(scope === 'default')next.default_packs=order(ids);
  else if(inherit)delete next.groups[scope];
  else next.groups[scope]=order(ids);
  return next;
}
export function stickerRuleMove(ids,id,direction) {
  const next=order(ids), from=next.indexOf(id), to=from+direction;
  if(from < 0 || to < 0 || to >= next.length)return next;
  next.splice(from,1);next.splice(to,0,id);return next;
}
export function filterStickerCommunity(packs,query) {
  const needle=String(query).trim().toLocaleLowerCase();
  return packs.filter(pack => !needle || `${pack.name} ${pack.description} ${pack.maintainer} ${pack.id} ${(pack.tags || []).join(' ')}`.toLocaleLowerCase().includes(needle));
}
export function stickerGithubSource(repo,reference = 'main',subpath = '.') {
  repo=String(repo).trim().replace(/^https:\/\/github\.com\//,'').replace(/\/$/,'').replace(/\.git$/,'');
  reference=String(reference).trim() || 'main';subpath=String(subpath).trim() || '.';
  if(!/^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(repo) || repo.split('/').some(part => ['.','..'].includes(part)))throw new Error('填写公开 GitHub 仓库，例如 owner/repo。');
  if(reference.length > 200 || /[\u0000-\u001f]/.test(reference) || (subpath !== '.' && (subpath.includes('..') || /[\\:\u0000-\u001f]/.test(subpath) || subpath.split('/').some(part => !part || part === '.'))))throw new Error('检查分支或标签，以及包所在的相对目录。');
  return {type:'github',repo,ref:reference,subpath};
}
export function stickerImageProblem(file) {
  if(!file)return '先选择图片。';
  if(file.size > STICKER_FILE_BYTES)return '单张图片最多 4 MiB。';
  if(!['image/png','image/jpeg','image/gif','image/webp'].includes(file.type) && !/\.(png|jpe?g|gif|webp)$/i.test(file.name))return '选择 PNG / JPEG / GIF / WebP 图片。';
  return '';
}
