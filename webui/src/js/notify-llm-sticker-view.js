// Pack browsing and ordered conversation rules; no DOM or network calls.
export const STICKER_PATH = '/api/notify/llm/stickers';
export const STICKER_PAGE_SIZE = 64;
export const STICKER_FILE_BYTES = 8 * 1024 * 1024;
export const STICKER_ARCHIVE_BYTES = 128 * 1024 * 1024;
export const STICKER_REVIEW_PAGE_SIZE = 24;
export const STICKER_PERSPECTIVES = { self:'自己 / 自嘲',other:'对方 / 指责',neutral:'中性',unknown:'不确定' };
export const STICKER_SOURCE_LABELS = { current:'当前消息的图片',quote:'引用的图片',previous:'紧邻上一条图片' };
export const STICKER_APPROVAL_HELP = '收录到所选表情包，仅供本群使用；是否参与回复仍由使用规则决定。';
export function stickerCategoryLabel(category) {
  return ({ general:'常用', happy:'开心', sad:'难过', angry:'生气' })[category] || category;
}
export const STICKER_IDS = Object.fromEntries([
  'library','market','rules','collection','scope','browse-pack','browse-category','pack-list','category-list','pack-title','filter','grid','count','info',
  'pack-new','pack-edit','pack-delete','pack-export','pack-editor','pack-id','pack-name','pack-enabled','pack-save','pack-cancel',
  'category-new','category-edit','category-delete','category-editor','category-name','category-description','category-save','category-cancel',
  'upload-name','upload-tags','upload-file','upload','upload-open','upload-panel','upload-selection','upload-destination','bulk','clear-selection','select-page','selected-count','target-pack','target-category','move','delete',
  'page-prev','page-next','page-label','community-health','community-refresh','community-search','community-list','github-repo','github-ref','github-subpath','github-install','import-file','import',
  'rule-scope','rule-inherit-row','rule-inherit','rule-packs','rule-save','rule-reset','rule-dirty','rule-summary','error','result',
  'collect-enabled','collect-budget','collect-state','export-note',
  'review','review-refresh','review-group','review-count','review-grid','review-empty','review-prev','review-next','review-page',
  'review-editor','review-context','review-pack','review-category','review-name','review-tags','review-usage','review-perspective',
  'review-approve','review-discard','review-cancel','review-error','review-result',
  'meaning-editor','meaning-context','meaning-usage','meaning-perspective','meaning-save','meaning-refresh','meaning-cancel','meaning-error','meaning-result',
].map(key => [key, `notify-sticker-${key}`]));

const order = raw => [...new Set((Array.isArray(raw) ? raw : []).filter(id => typeof id === 'string' && id.trim()).map(id => id.trim()))];
export function stickerUiState(state) {
  state.stickersUI ??= { tab:'library',pack:'',category:'*',filter:'',page:0,selected:new Set(),targetPack:'',targetCategory:'',
    packDraft:null,categoryDraft:null,rulesDraft:null,ruleScope:'default',community:[],communityMeta:null,communityLoaded:false,communityQuery:'' };
  state.stickersUI.review ??= { data:null,group:'',page:1,draft:null,stale:false,error:'',result:'' };
  state.stickersUI.meaningDraft ??= null;
  state.stickersUI.collectionDraft ??= null;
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
  const items = (Array.isArray(raw?.items) ? raw.items : []).filter(item => item && typeof item.file === 'string' && item.id && item.pack_id && item.category)
    .map(item => ({ ...item, id: String(item.id), pack_id: String(item.pack_id), category: String(item.category), name: String(item.name || '图片'), tags: order(item.tags) }));
  return { revision: Number.isSafeInteger(raw?.revision) ? raw.revision : null, packs, items, rules: normalizeStickerRules(raw?.rules), groups: Array.isArray(raw?.groups) ? raw.groups : [], error: String(raw?.error || '') };
}
export function stickerReviewPath(page=1,group='') {
  const query=new URLSearchParams({page:String(page)});
  if(group)query.set('local_id',group);
  return `${STICKER_PATH}/review?${query}`;
}
export function normalizeStickerReview(raw) {
  if(!Number.isSafeInteger(raw?.revision) || !Array.isArray(raw?.items))return null;
  return {revision:raw.revision,items:raw.items.slice(0,STICKER_REVIEW_PAGE_SIZE),groups:Array.isArray(raw.groups)?raw.groups:[],
    page:Math.max(1,Number(raw.page)||1),pages:Math.max(1,Number(raw.pages)||1),total:Number(raw.total)||0,
    counts:{total:0,bytes:0,groups:{},...raw.counts},limits:{pending:128,per_group:16,bytes:33554432,ttl_secs:604800,page_size:24,...raw.limits}};
}
export function stickerReviewDraft(item,gallery) {
  const pack=gallery.packs[0];
  return {item,expected_revision:null,pack_id:pack?.id||'',category:Object.keys(pack?.categories||{})[0]||'',
    name:item.suggested_name||'图片',tags:'',usage:item.facts?.suggested_usage||'',perspective:item.facts?.perspective||'unknown'};
}
export function stickerMeaningProblem(usage,perspective) {
  if(!String(usage).trim() || Array.from(String(usage).trim()).length>160)return '群内用途需填写 1–160 个字。';
  if(!Object.hasOwn(STICKER_PERSPECTIVES,perspective))return '请选择有效的图片视角。';
  return '';
}
export function stickerReviewError(error) {
  const code=error?.body?.data?.code;
  if(code==='revision_conflict' || error?.status===409)return '图库已被其他操作更新。草稿已保留，请先重新读取，再确认重试。';
  if(code==='sticker_missing' || error?.status===404)return '这张图片已不存在，请重新读取；编辑草稿仍保留。';
  if(code==='gallery_corrupt')return '图库暂时无法读取，请检查图库数据后重试。';
  if(error?.status===400)return '审核内容或目标分类无效，请检查名称、标签和群内用途；已解绑的群只能丢弃。';
  return '图库操作未确认完成，请重新读取后检查结果。';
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
  if(reference.length > 200 || /[\u0000-\u001f]/.test(reference) || (subpath !== '.' && (/[\\:\u0000-\u001f]/.test(subpath) || subpath.split('/').some(part => !part || part === '.' || part === '..'))))throw new Error('检查分支或标签，以及包所在的相对目录。');
  return {type:'github',repo,ref:reference,subpath};
}
export function stickerImageProblem(file) {
  if(!file)return '先选择图片。';
  if(file.size > STICKER_FILE_BYTES)return '单张图片最多 8 MiB。';
  if(!['image/png','image/jpeg','image/gif','image/webp'].includes(file.type) && !/\.(png|jpe?g|gif|webp)$/i.test(file.name))return '选择 PNG / JPEG / GIF / WebP 图片。';
  return '';
}
