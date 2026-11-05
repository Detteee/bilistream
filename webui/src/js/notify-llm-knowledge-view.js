// Knowledge-file state and source-policy normalization; no DOM or requests.
export const KNOWLEDGE_IDS = {
  knowledgeList: 'notify-llm-knowledge-list', knowledgeTitle: 'notify-llm-knowledge-title-input',
  knowledgeFile: 'notify-llm-knowledge-file', knowledgeUpload: 'notify-llm-knowledge-upload',
  knowledgeNew: 'notify-llm-knowledge-new', knowledgeNewGlossary: 'notify-llm-knowledge-new-glossary',
  knowledgeEditor: 'notify-llm-knowledge-editor', knowledgeEditorHeading: 'notify-llm-knowledge-editor-heading',
  knowledgeEditorTitle: 'notify-llm-knowledge-editor-title', knowledgeEditorFilename: 'notify-llm-knowledge-editor-filename',
  knowledgeEditorKind: 'notify-llm-knowledge-editor-kind', knowledgeEditorBody: 'notify-llm-knowledge-editor-body',
  knowledgeEditorScopeAll: 'notify-llm-knowledge-editor-scope-all', knowledgeEditorScopeGroups: 'notify-llm-knowledge-editor-scope-groups',
  knowledgeEditorScopeList: 'notify-llm-knowledge-editor-scope-list', knowledgeEditorSave: 'notify-llm-knowledge-editor-save',
  knowledgeEditorCancel: 'notify-llm-knowledge-editor-cancel', knowledgeEditorDirty: 'notify-llm-knowledge-editor-dirty',
  knowledgeEditorReload: 'notify-llm-knowledge-editor-reload', knowledgeAccess: 'notify-llm-knowledge-access',
  knowledgeOperationError: 'notify-llm-knowledge-operation-error',
  knowledgeEditorHelp: 'notify-llm-knowledge-editor-help', knowledgeEditorError: 'notify-llm-knowledge-editor-error',
  knowledgeEditorResult: 'notify-llm-knowledge-editor-result', knowledgeFilter: 'notify-llm-knowledge-filter',
  knowledgeImportPack: 'notify-llm-knowledge-import-pack', knowledgeImportFiles: 'notify-llm-knowledge-import-files',
  knowledgeImportSubmit: 'notify-llm-knowledge-import-submit', knowledgeImportScopeAll: 'notify-llm-knowledge-import-scope-all',
  knowledgeImportScopeGroups: 'notify-llm-knowledge-import-scope-groups', knowledgeImportScopeList: 'notify-llm-knowledge-import-scope-list',
  knowledgeImportPanel: 'notify-llm-knowledge-import-panel',
  packsInstallPanel: 'notify-llm-packs-install-panel', packsInstallHealth: 'notify-llm-packs-install-health',
  packsInstallUrl: 'notify-llm-packs-install-url', packsInstallFile: 'notify-llm-packs-install-file',
  packsInstallOverwrite: 'notify-llm-packs-install-overwrite', packsInstallSubmit: 'notify-llm-packs-install-submit',
  packsInstallResult: 'notify-llm-packs-install-result',
  knowledgePreviewText: 'notify-llm-knowledge-preview-text', knowledgePreviewGroup: 'notify-llm-knowledge-preview-group',
  knowledgePreviewRun: 'notify-llm-knowledge-preview-run', knowledgePreviewResult: 'notify-llm-knowledge-preview-result',
  knowledgePreviewError: 'notify-llm-knowledge-preview-error',
};

export const KNOWLEDGE_DOCUMENT_PATH = '/api/notify/llm/knowledge/documents';
export const KNOWLEDGE_PREVIEW_PATH = '/api/notify/llm/preview';
export const KNOWLEDGE_FILE_MAX_BYTES = 512 * 1024;
export const GLOSSARY_FILE_TEMPLATE = '# 群聊梗词\n\n# 每行：词 = 意思 | 可选的接话提示\n# 示例：群里常用的词 = 在这里写群里的约定含义\n';

export function normalizeSourceUsage(raw = {}) {
  return { reply: ['off', 'search', 'always'].includes(raw?.reply) ? raw.reply : 'search', caption: raw?.caption === true };
}

export function normalizeSourceMap(raw) {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return {};
  return Object.fromEntries(Object.entries(raw).map(([key,value]) => [key.trim(), normalizeSourceUsage(value)])
    .filter(([key]) => key && key.length <= 128 && !/[\u0000-\u001f\u007f]/.test(key) && !['__proto__','constructor','prototype'].includes(key))
    .sort(([a],[b]) => a.localeCompare(b)).slice(0,256));
}

export function sourceMapsMatch(a,b) { return JSON.stringify(normalizeSourceMap(a)) === JSON.stringify(normalizeSourceMap(b)); }

function legacyUsage(view,id,pack,glossary = false) {
  const replyPacks = view?.knowledgePreferPacks || [];
  const replyDocs = view?.knowledgePreferDocs || [];
  const listed = replyDocs.includes(id) || (pack && replyPacks.includes(pack));
  const reply = glossary ? (view?.tools?.meme_glossary_enabled === false ? 'off' : 'search')
    : (!replyPacks.length && !replyDocs.length ? 'search' : listed ? 'always' : 'off');
  return { reply, caption: (view?.captionPreferDocs || []).includes(id) || Boolean(pack && (view?.captionPreferPacks || []).includes(pack)) };
}

export function knowledgeSourceRules(view = {}) {
  if (view.knowledgeSources !== null && view.knowledgeSources !== undefined) return normalizeSourceMap(view.knowledgeSources);
  const rules = {};
  for (const pack of Array.isArray(view.packs) ? view.packs : view.packs?.packs || []) rules[`pack:${pack.id}`] = legacyUsage(view,'',pack.id);
  for (const doc of view.knowledge || []) {
    if (!doc.source_pack || (view.knowledgePreferDocs || []).includes(doc.id) || (view.captionPreferDocs || []).includes(doc.id)) {
      rules[doc.id] = doc.usage ? normalizeSourceUsage(doc.usage) : legacyUsage(view,doc.id,doc.source_pack,doc.kind === 'glossary');
    }
  }
  for (const id of [...view.knowledgePreferPacks || [], ...view.captionPreferPacks || []]) if (!Object.hasOwn(rules,`pack:${id}`)) rules[`pack:${id}`] = legacyUsage(view,'',id);
  for (const id of [...view.knowledgePreferDocs || [], ...view.captionPreferDocs || []]) if (!Object.hasOwn(rules,id)) rules[id] = legacyUsage(view,id,'');
  return normalizeSourceMap(rules);
}

export function sourceUsage(rules,id,pack = '') {
  return normalizeSourceUsage(rules?.[id] || (pack && rules?.[`pack:${pack}`]) || {});
}

export function knowledgeSourceRows(view = {}, rules = knowledgeSourceRules(view)) {
  const docs = view.knowledge || [];
  const packs = Array.isArray(view.packs) ? view.packs : view.packs?.packs || [];
  const rows = packs.map(pack => ({ key: `pack:${pack.id}`, title: pack.title || pack.id, pack,
    scope: '按文档范围', kind: '知识包', count: docs.filter(doc => doc.source_pack === pack.id).length,
    usage: sourceUsage(rules,`pack:${pack.id}`), inherited: false }));
  for (const doc of docs) rows.push({ key: doc.id, title: doc.title || doc.filename || doc.id, doc,
    scope: doc.scope_summary || '全部助手群', kind: doc.kind === 'glossary' ? '梗词文档' : '知识文档',
    count: doc.chunk_count || 0, usage: sourceUsage(rules,doc.id,doc.source_pack),
    inherited: Boolean(doc.source_pack && !Object.hasOwn(rules,doc.id)) });
  for (const key of Object.keys(rules)) if (!rows.some(row=>row.key===key)) rows.push({key,title:key.startsWith('pack:')?key.slice(5):'已移除的文档',kind:'未导入',scope:'暂无内容',count:0,usage:sourceUsage(rules,key),inherited:false,missing:true});
  return rows;
}

export function knowledgeDocumentPath(id) { return `/api/notify/llm/knowledge/${encodeURIComponent(String(id))}`; }
export function knowledgeDownloadPath(id) { return `${knowledgeDocumentPath(id)}/file`; }

export function knowledgeDraft(kind = 'document') {
  const glossary = kind === 'glossary';
  return { id: '', revision: 0, title: glossary ? '群聊梗词' : '', filename: glossary ? '群聊梗词.md' : '知识说明.md',
    kind: glossary ? 'glossary' : 'document', body: glossary ? GLOSSARY_FILE_TEMPLATE : '', scope: 'all', baseline: null };
}

export function knowledgeDraftBody(draft) {
  const body = { title: String(draft?.title ?? '').trim(), filename: String(draft?.filename ?? '').trim(),
    kind: draft?.kind === 'glossary' ? 'glossary' : 'document', body: String(draft?.body ?? ''), scope: String(draft?.scope || 'all') };
  if (draft?.id) body.expected_revision = draft.revision;
  return body;
}

export function knowledgeDraftDirty(draft) {
  if (!draft) return false;
  return !draft.baseline || JSON.stringify(knowledgeDraftBody(draft)) !== JSON.stringify(draft.baseline);
}

export function knowledgeDraftFromResponse(result) {
  const data = result?.data || result || {};
  const doc = data.document;
  if (!doc?.id || typeof data.body !== 'string') return null;
  const scope = Array.isArray(doc.scope?.local_ids) ? doc.scope.local_ids.join(',') : 'all';
  const draft = { id: doc.id, revision: doc.revision || 1, title: doc.title || '', filename: doc.filename || '知识说明.md',
    kind: doc.kind === 'glossary' ? 'glossary' : 'document', body: data.body, scope };
  draft.baseline = knowledgeDraftBody(draft);
  return draft;
}

export function knowledgeDraftProblem(draft) {
  if (!String(draft?.filename || '').toLowerCase().match(/\.(md|txt)$/)) return '文件名使用 .md 或 .txt。';
  if (!String(draft?.body || '').trim()) return '文档内容不能为空。';
  if (new TextEncoder().encode(String(draft.body)).length > KNOWLEDGE_FILE_MAX_BYTES) return '一份文档最多 512 KiB。';
  if (draft.scope !== 'all' && (!draft.scope || draft.scope.split(',').some(id => !/^[1-9]\d*$/.test(id)))) return '选择文档适用的助手群。';
  return '';
}
