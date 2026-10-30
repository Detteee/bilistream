// 上传文档行优选：knowledge/caption_prefer_docs ≠ packs；IA 重排 + Owner 文案 (10-31-llm-doc-prefer).
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

if (!globalThis.document) globalThis.document = { addEventListener() {} };

const {
  IDS,
  LLM_CAPTION_PREFER_LABEL,
  LLM_KNOWLEDGE_EMPTY,
  LLM_KNOWLEDGE_PREFER_LABEL,
  LLM_KNOWLEDGE_PREFER_MISSING,
  LLM_KNOWLEDGE_SECTION_HELP,
  LLM_PACKS_IMPORT_HELP,
  captionPreferDocsMatches,
  captionPreferDocsMissing,
  captionPreferDocsPatch,
  knowledgePreferDocsMatches,
  knowledgePreferDocsMissing,
  knowledgePreferDocsPatch,
  llmPatch,
  llmPatchMatches,
  llmView,
  mergeKnowledgePreferDocsOrder,
  normalizeCaptionPreferDocs,
  normalizeKnowledgePreferDocs,
  normalizeKnowledgeDocs,
} = await import('../src/js/notify-llm-view.js');

const { renderKnowledgeInto } = await import('../src/js/notify-llm-cards.js');

const rootDir = join(dirname(fileURLToPath(import.meta.url)), '..');

class FakeElement {
  constructor(tagName = 'div') {
    this.tagName = String(tagName).toUpperCase();
    this.children = [];
    this.dataset = {};
    this.attributes = {};
    this.className = '';
    this.id = '';
    this.hidden = false;
    this.disabled = false;
    this.checked = false;
    this.value = '';
    this._text = '';
  }
  set textContent(value) { this._text = String(value ?? ''); this.children = []; }
  get textContent() { return this._text + this.children.map(child => child.textContent).join(''); }
  append(...nodes) {
    for (const node of nodes) {
      if (!node || typeof node === 'string') continue;
      node.parentNode = this;
      this.children.push(node);
    }
  }
  appendChild(node) { node.parentNode = this; this.children.push(node); return node; }
  replaceChildren(...nodes) { this.children = []; this._text = ''; this.append(...nodes); }
  setAttribute(name, value) { this.attributes[name] = String(value); }
  querySelectorAll(selector) {
    const out = [];
    const walk = (node) => {
      if (!node || typeof node !== 'object') return;
      const classes = String(node.className || '').split(/\s+/);
      if (selector.startsWith('.') && classes.includes(selector.slice(1))) out.push(node);
      for (const child of node.children || []) walk(child);
    };
    walk(this);
    return out;
  }
  addEventListener() {}
}

function makeKnowledgeEls() {
  const mk = (id, tag = 'div') => {
    const el = new FakeElement(tag);
    el.id = id;
    return el;
  };
  return {
    knowledgeList: mk(IDS.knowledgeList, 'div'),
    knowledgeCount: mk(IDS.knowledgeCount, 'span'),
    knowledgeEmpty: mk(IDS.knowledgeEmpty, 'p'),
    knowledgeSectionHelp: mk(IDS.knowledgeSectionHelp, 'p'),
    packsImportHelp: mk(IDS.packsImportHelp, 'p'),
    knowledgeTitle: mk(IDS.knowledgeTitle, 'input'),
    knowledgeFile: mk(IDS.knowledgeFile, 'input'),
    knowledgeUpload: mk(IDS.knowledgeUpload, 'button'),
    knowledgeScopeAll: mk(IDS.knowledgeScopeAll, 'input'),
    knowledgeScopeGroups: mk(IDS.knowledgeScopeGroups, 'input'),
    knowledgeScopeList: mk(IDS.knowledgeScopeList, 'div'),
    kbSearchEnabled: mk(IDS.kbSearchEnabled, 'input'),
    kbSearchLabel: mk(IDS.kbSearchLabel, 'span'),
    kbSearchHelp: mk(IDS.kbSearchHelp, 'small'),
    kbToolsMeta: mk(IDS.kbToolsMeta, 'p'),
    kbToolsMaxUses: mk(IDS.kbToolsMaxUses, 'span'),
    kbStatsOk: mk(IDS.kbStatsOk, 'span'),
    kbStatsEmpty: mk(IDS.kbStatsEmpty, 'span'),
    kbStatsFail: mk(IDS.kbStatsFail, 'span'),
    kbToolsSince: mk(IDS.kbToolsSince, 'small'),
  };
}

const SAMPLE_DOCS = [
  {
    id: 'doc-upload-1',
    title: 'vspo-relationships',
    filename: 'vspo-relationships.md',
    bytes: 1200,
    chunk_count: 4,
    scope_summary: '全部助手群',
    source_pack: '',
  },
  {
    id: 'doc-from-pack',
    title: 'ops-faq',
    filename: 'faq.md',
    bytes: 800,
    chunk_count: 2,
    scope_summary: '全部助手群',
    source_pack: 'ops-faq',
  },
];

test('Owner section help: plain Chinese dual sources + empty prefer semantics; no FTS/文档id/kb_search jargon', () => {
  assert.match(LLM_KNOWLEDGE_SECTION_HELP, /自己上传的文档/);
  assert.match(LLM_KNOWLEDGE_SECTION_HELP, /本机知识包/);
  assert.match(LLM_KNOWLEDGE_SECTION_HELP, /接话优选/);
  assert.match(LLM_KNOWLEDGE_SECTION_HELP, /开播附句优选/);
  assert.match(LLM_KNOWLEDGE_SECTION_HELP, /全部可见知识/);
  assert.match(LLM_KNOWLEDGE_SECTION_HELP, /附句不塞参考/);
  assert.match(LLM_KNOWLEDGE_SECTION_HELP, /知识库工具/);
  assert.doesNotMatch(LLM_KNOWLEDGE_SECTION_HELP, /FTS|文档 id|kb_search|pin-on-miss/);
  assert.match(LLM_PACKS_IMPORT_HELP, /knowledge-packs/);
  assert.match(LLM_PACKS_IMPORT_HELP, /包卡片上勾优选/);
  assert.equal(LLM_KNOWLEDGE_EMPTY, '还没有上传的文档。');
  assert.equal(LLM_KNOWLEDGE_PREFER_LABEL, '接话优选');
  assert.equal(LLM_CAPTION_PREFER_LABEL, '开播附句优选');
  assert.equal(LLM_KNOWLEDGE_PREFER_MISSING, '未导入');
});

test('normalizeKnowledgePreferDocs shares sanitize caps with packs; independent lists', () => {
  assert.deepEqual(normalizeKnowledgePreferDocs(null), []);
  assert.deepEqual(
    normalizeKnowledgePreferDocs(['  doc-upload-1 ', '', 'doc-upload-1', 'ghost']),
    ['doc-upload-1', 'ghost'],
  );
  assert.deepEqual(
    normalizeCaptionPreferDocs(['a', 'b']),
    normalizeKnowledgePreferDocs(['a', 'b']),
  );
  const long = 'x'.repeat(80);
  assert.equal(normalizeKnowledgePreferDocs([long])[0].length, 64);
  const many = Array.from({ length: 40 }, (_, i) => `doc-${i}`);
  assert.equal(normalizeKnowledgePreferDocs(many).length, 32);
});

test('knowledgePreferDocsMissing lists prefer ids not in docs list()', () => {
  const docs = normalizeKnowledgeDocs(SAMPLE_DOCS);
  assert.deepEqual(
    knowledgePreferDocsMissing(['doc-upload-1', 'ghost-doc', 'doc-from-pack'], docs),
    ['ghost-doc'],
  );
  assert.deepEqual(captionPreferDocsMissing(['ghost-a', 'doc-upload-1'], docs), ['ghost-a']);
});

test('mergeKnowledgePreferDocsOrder keeps prior order and appends new checks', () => {
  assert.deepEqual(
    mergeKnowledgePreferDocsOrder(
      ['doc-upload-1', 'gone'],
      ['doc-from-pack', 'doc-upload-1'],
      ['doc-from-pack', 'doc-upload-1'],
    ),
    ['doc-upload-1', 'doc-from-pack'],
  );
});

test('llmView reads knowledge/caption_prefer_docs default [] independent of packs', () => {
  const empty = llmView({
    config: { llm: {} },
    llm: { knowledge: [], packs: { packs: [], errors: 0 } },
    revision: 1,
  });
  assert.deepEqual(empty.knowledgePreferDocs, []);
  assert.deepEqual(empty.captionPreferDocs, []);
  assert.deepEqual(empty.knowledgePreferPacks, []);
  assert.deepEqual(empty.captionPreferPacks, []);

  const filled = llmView({
    config: {
      llm: {
        knowledge_prefer_packs: ['ops-faq'],
        caption_prefer_packs: ['ops-faq'],
        knowledge_prefer_docs: ['  doc-upload-1 ', 'doc-upload-1'],
        caption_prefer_docs: ['doc-from-pack', 'ghost'],
      },
    },
    llm: {
      knowledge_prefer_packs: ['ops-faq'],
      caption_prefer_packs: ['ops-faq'],
      knowledge_prefer_docs: ['  doc-upload-1 ', 'doc-upload-1'],
      caption_prefer_docs: ['doc-from-pack', 'ghost'],
      knowledge: SAMPLE_DOCS,
      packs: { packs: [], errors: 0 },
    },
    revision: 2,
  });
  assert.deepEqual(filled.knowledgePreferPacks, ['ops-faq']);
  assert.deepEqual(filled.knowledgePreferDocs, ['doc-upload-1']);
  assert.deepEqual(filled.captionPreferDocs, ['doc-from-pack', 'ghost']);
});

test('llmPatch: docs prefer omit-preserves; one field does not write packs or sibling docs', () => {
  const docsOnly = llmPatch({
    enabled: true,
    switches: {},
    knowledgePreferDocs: [' doc-upload-1 ', 'other', 'other'],
  });
  assert.deepEqual(docsOnly.knowledge_prefer_docs, ['doc-upload-1', 'other']);
  assert.equal('caption_prefer_docs' in docsOnly, false);
  assert.equal('knowledge_prefer_packs' in docsOnly, false);
  assert.equal('caption_prefer_packs' in docsOnly, false);
  assert.equal('search' in docsOnly, false);
  assert.equal('tools' in docsOnly, false);

  const captionDocsOnly = llmPatch({
    enabled: true,
    switches: {},
    captionPreferDocs: ['doc-from-pack'],
  });
  assert.deepEqual(captionDocsOnly.caption_prefer_docs, ['doc-from-pack']);
  assert.equal('knowledge_prefer_docs' in captionDocsOnly, false);

  const without = llmPatch({
    enabled: true,
    switches: {},
    knowledgePreferPacks: ['ops-faq'],
    tools: { kb_search_enabled: true },
  });
  assert.equal('knowledge_prefer_docs' in without, false);
  assert.equal('caption_prefer_docs' in without, false);
  assert.deepEqual(without.knowledge_prefer_packs, ['ops-faq']);
});

test('llmPatchMatches docs prefer; saving docs must not clear packs/search/kb/meme', () => {
  const patch = llmPatch({
    enabled: true,
    switches: { knowledge: true },
    knowledgePreferDocs: ['doc-upload-1'],
    captionPreferDocs: ['doc-from-pack'],
    tools: { kb_search_enabled: false },
  });
  const saved = {
    enabled: true,
    comment_live: false,
    comment_grace_secs: 30,
    episodic: true,
    members: true,
    auto: false,
    direct: true,
    knowledge: true,
    stickers: true,
    model: '',
    pins: [],
    aliases: [],
    knowledge_prefer_packs: ['ops-faq'],
    caption_prefer_packs: [],
    knowledge_prefer_docs: ['doc-upload-1'],
    caption_prefer_docs: ['doc-from-pack'],
    tools: { kb_search_enabled: false, meme_glossary_enabled: false, meme_lookup_enabled: false },
    search: { enabled: true, providers: [{ id: 'bing' }] },
  };
  assert.equal(llmPatchMatches(patch, saved), true);
  assert.equal(knowledgePreferDocsMatches(['a', 'b'], ['a', 'b']), true);
  assert.equal(captionPreferDocsMatches(['a', 'b'], ['b', 'a']), false);
  assert.deepEqual(knowledgePreferDocsPatch([' a ', 'a', 'b'], null), ['a', 'b']);
  assert.deepEqual(captionPreferDocsPatch(null, ['keep']), ['keep']);
});

test('renderKnowledgeInto: dual doc prefer + 未导入 orphan; classes never write packs', () => {
  const els = makeKnowledgeEls();
  const docs = normalizeKnowledgeDocs(SAMPLE_DOCS);
  const doc = {
    createElement(tag) { return new FakeElement(tag); },
  };
  renderKnowledgeInto(doc, els, {
    ready: true,
    knowledge: docs,
    knowledgePreferDocs: ['doc-upload-1', 'ghost-doc'],
    captionPreferDocs: ['doc-from-pack', 'ghost-doc'],
    knowledgePreferPacks: ['ops-faq'],
    captionPreferPacks: ['ops-faq'],
    assistantGroups: [],
    tools: { kb_search_enabled: false },
    kbStats: { ok: 0, empty: 0, fail: 0 },
  }, { disabled: false });

  assert.match(els.knowledgeSectionHelp.textContent, /自己上传的文档/);
  assert.match(els.packsImportHelp.textContent, /包卡片上勾优选/);
  assert.equal(els.knowledgeEmpty.hidden, true);

  const knowledgeInputs = els.knowledgeList.querySelectorAll('.notify-llm-doc-prefer-input');
  const captionInputs = els.knowledgeList.querySelectorAll('.notify-llm-doc-caption-prefer-input');
  assert.ok(knowledgeInputs.length >= 2); // upload + orphan (and pack-sourced doc may be unchecked)
  assert.ok(captionInputs.length >= 2);

  const byDoc = new Map(knowledgeInputs.map(input => [input.dataset.docId || input.value, input]));
  assert.equal(byDoc.get('doc-upload-1')?.checked, true);
  assert.equal(byDoc.get('ghost-doc')?.checked, true);
  assert.equal(byDoc.get('ghost-doc')?.dataset.missing, '1');

  const captionByDoc = new Map(captionInputs.map(input => [input.dataset.docId || input.value, input]));
  assert.equal(captionByDoc.get('doc-from-pack')?.checked, true);
  assert.equal(captionByDoc.get('ghost-doc')?.checked, true);

  // No pack prefer class on knowledge list (forbid one checkbox writing packs).
  assert.equal(els.knowledgeList.querySelectorAll('.notify-llm-pack-prefer-input').length, 0);
  assert.equal(els.knowledgeList.querySelectorAll('.notify-llm-pack-caption-prefer-input').length, 0);

  const missingRows = els.knowledgeList.querySelectorAll('.notify-llm-knowledge-missing');
  assert.ok(missingRows.length >= 1);
  assert.match(els.knowledgeList.textContent, /未导入/);
  assert.doesNotMatch(els.knowledgeList.textContent, /升级为知识包/);
});

test('HTML IA: 已上传的文档 above 知识包; upload near docs; kb tools secondary; no promote', () => {
  const html = readFileSync(join(rootDir, 'src/index.html'), 'utf8');
  const docsTitle = html.indexOf('id="notify-llm-docs-title"');
  const packsTitle = html.indexOf('id="notify-llm-packs-title"');
  const upload = html.indexOf('id="notify-llm-knowledge-upload"');
  const list = html.indexOf('id="notify-llm-knowledge-list"');
  const kbTools = html.indexOf('id="notify-llm-kb-tools"');
  const sectionHelp = html.indexOf('id="notify-llm-knowledge-section-help"');
  assert.ok(docsTitle > 0 && packsTitle > docsTitle, 'docs H4 above packs H4');
  assert.ok(upload > docsTitle && upload < list, 'upload between docs title and list');
  assert.ok(list < packsTitle, 'docs list before packs');
  assert.ok(kbTools > packsTitle, 'kb_tools after packs (secondary)');
  assert.ok(sectionHelp > 0 && sectionHelp < docsTitle, 'section help before docs');
  assert.match(html, />已上传的文档</);
  assert.match(html, /id="notify-llm-packs-title"[\s\S]*?>知识包</);
  assert.match(html, /还没有上传的文档/);
  assert.match(html, /本机还没有知识包/);
  assert.doesNotMatch(html, /升级为知识包/);
  assert.equal(IDS.knowledgeSectionHelp, 'notify-llm-knowledge-section-help');
  assert.equal(IDS.docsTitle, 'notify-llm-docs-title');
});
