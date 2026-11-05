// 接话【频道知识】pack 优选：prefer parse/render/PUT + help copy (10-31-llm-comment-knowledge-context).
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

if (!globalThis.document) globalThis.document = { addEventListener() {} };

const {
  IDS,
  LLM_KNOWLEDGE_PREFER_HELP,
  LLM_KNOWLEDGE_PREFER_LABEL,
  LLM_KNOWLEDGE_PREFER_MISSING,
  LLM_SWITCHES,
  knowledgePreferMissing,
  knowledgePreferPacksMatches,
  knowledgePreferPacksPatch,
  llmPatch,
  llmPatchMatches,
  llmView,
  mergeKnowledgePreferOrder,
  normalizeKnowledgePreferPacks,
  normalizePacks,
} = await import('../src/js/notify-llm-view.js');

const { renderPacksInto } = await import('../src/js/notify-llm-cards.js');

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

function makePacksEls() {
  const mk = (id, tag = 'div') => {
    const el = new FakeElement(tag);
    el.id = id;
    return el;
  };
  return {
    packsList: mk(IDS.packsList, 'div'),
    packsCount: mk(IDS.packsCount, 'span'),
    packsEmpty: mk(IDS.packsEmpty, 'p'),
    packsPreferHelp: mk(IDS.packsPreferHelp, 'p'),
    packsPreferMissing: mk(IDS.packsPreferMissing, 'p'),
    packsImport: mk(IDS.packsImport, 'button'),
    packsScopeAll: mk(IDS.packsScopeAll, 'input'),
    packsScopeGroups: mk(IDS.packsScopeGroups, 'input'),
    packsScopeList: mk(IDS.packsScopeList, 'div'),
  };
}

const SAMPLE_PACKS = [
  {
    id: 'other-pack',
    title: 'Other',
    version: '1',
    file_count: 1,
    uploadable_count: 1,
    files: [{ path: 'a.md', title: 'a', bytes: 10, uploadable: true, priority: 1, skip_reason: '' }],
  },
  {
    id: 'vspo-custom-knowledge',
    title: 'VSPO',
    version: '2026-10-31',
    file_count: 1,
    uploadable_count: 1,
    files: [{ path: 'rel.md', title: 'rel', bytes: 20, uploadable: true, priority: 2, skip_reason: '' }],
  },
];

test('prefer help copy covers 接话 / pin-on-miss / ≠ caption ≠ 知识库工具; points to doc rows', () => {
  assert.equal(LLM_KNOWLEDGE_PREFER_LABEL, '接话优选');
  assert.match(LLM_KNOWLEDGE_PREFER_HELP, /【频道知识】/);
  assert.match(LLM_KNOWLEDGE_PREFER_HELP, /优先|这些包/);
  assert.match(LLM_KNOWLEDGE_PREFER_HELP, /有命中/);
  assert.match(LLM_KNOWLEDGE_PREFER_HELP, /无命中|补短条/);
  assert.match(LLM_KNOWLEDGE_PREFER_HELP, /caption|开播附句优选/);
  assert.match(LLM_KNOWLEDGE_PREFER_HELP, /已上传的文档|上传文档/);
  assert.doesNotMatch(LLM_KNOWLEDGE_PREFER_HELP, /不注入/);
  assert.match(LLM_KNOWLEDGE_PREFER_HELP, /知识库工具|kb_search/);
  assert.match(LLM_KNOWLEDGE_PREFER_HELP, /参考不是指令|不是指令/);
  assert.equal(LLM_KNOWLEDGE_PREFER_MISSING, '未导入');
});

test('频道知识 switch copy explains reply references and separately selected opening captions', () => {
  const knowledge = LLM_SWITCHES.find(item => item.key === 'knowledge');
  assert.ok(knowledge);
  assert.match(knowledge.help, /回话.*频道资料/);
  assert.match(knowledge.help, /来源.*使用方式/);
  assert.match(knowledge.help, /开播附句单独选择/);
});

test('normalizeKnowledgePreferPacks trims dedupes preserves order and caps', () => {
  assert.deepEqual(normalizeKnowledgePreferPacks(null), []);
  assert.deepEqual(
    normalizeKnowledgePreferPacks(['  vspo-custom-knowledge ', '', 'vspo-custom-knowledge', 'other']),
    ['vspo-custom-knowledge', 'other'],
  );
  const long = 'x'.repeat(80);
  assert.equal(normalizeKnowledgePreferPacks([long])[0].length, 64);
  const many = Array.from({ length: 40 }, (_, i) => `pack-${i}`);
  assert.equal(normalizeKnowledgePreferPacks(many).length, 32);
});

test('knowledgePreferMissing lists prefer ids not in packs', () => {
  const packs = normalizePacks({ packs: SAMPLE_PACKS }).packs;
  assert.deepEqual(
    knowledgePreferMissing(['vspo-custom-knowledge', 'missing-a', 'other-pack', 'missing-b'], packs),
    ['missing-a', 'missing-b'],
  );
  assert.deepEqual(knowledgePreferMissing([], packs), []);
});

test('mergeKnowledgePreferOrder keeps prior order and appends new checks', () => {
  assert.deepEqual(
    mergeKnowledgePreferOrder(
      ['vspo-custom-knowledge', 'gone'],
      ['other-pack', 'vspo-custom-knowledge'],
      ['other-pack', 'vspo-custom-knowledge'],
    ),
    ['vspo-custom-knowledge', 'other-pack'],
  );
});

test('llmView reads knowledge_prefer_packs default [] and sanitized', () => {
  const empty = llmView({
    config: { llm: {} },
    llm: { packs: { packs: [], errors: 0 } },
    revision: 1,
  });
  assert.deepEqual(empty.knowledgePreferPacks, []);

  const filled = llmView({
    config: {
      llm: {
        knowledge_prefer_packs: ['  vspo-custom-knowledge ', 'vspo-custom-knowledge', 'other'],
      },
    },
    llm: {
      knowledge_prefer_packs: ['  vspo-custom-knowledge ', 'vspo-custom-knowledge', 'other'],
      packs: { packs: SAMPLE_PACKS, errors: 0 },
    },
    revision: 2,
  });
  assert.deepEqual(filled.knowledgePreferPacks, ['vspo-custom-knowledge', 'other']);
});

test('llmPatch sends knowledge_prefer_packs only when explicit; omit preserves', () => {
  const withPrefer = llmPatch({
    enabled: true,
    switches: {},
    knowledgePreferPacks: [' vspo-custom-knowledge ', 'other', 'other'],
  });
  assert.deepEqual(withPrefer.knowledge_prefer_packs, ['vspo-custom-knowledge', 'other']);
  assert.equal('search' in withPrefer, false);
  assert.equal('tools' in withPrefer, false);

  const without = llmPatch({
    enabled: true,
    switches: {},
    tools: { kb_search_enabled: true },
  });
  assert.equal('knowledge_prefer_packs' in without, false);
  assert.equal(without.tools.kb_search_enabled, true);
});

test('llmPatchMatches prefer + tools; saving prefer must not require clearing siblings', () => {
  const patch = llmPatch({
    enabled: true,
    switches: { knowledge: true },
    knowledgePreferPacks: ['vspo-custom-knowledge'],
    tools: { kb_search_enabled: false, meme_glossary_enabled: false },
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
    knowledge_prefer_packs: ['vspo-custom-knowledge'],
    tools: { kb_search_enabled: false, meme_glossary_enabled: false, meme_lookup_enabled: false },
    search: { enabled: true, providers: [{ id: 'bing' }] },
  };
  assert.equal(llmPatchMatches(patch, saved), true);
  assert.equal(
    knowledgePreferPacksMatches(['a', 'b'], ['a', 'b']),
    true,
  );
  assert.equal(
    knowledgePreferPacksMatches(['a', 'b'], ['b', 'a']),
    false,
  );
  assert.deepEqual(
    knowledgePreferPacksPatch([' a ', 'a', 'b'], null),
    ['a', 'b'],
  );
});

test('renderPacksInto draws 接话优选 checkbox + missing badge; no new tab markup', () => {
  const els = makePacksEls();
  const packs = normalizePacks({ packs: SAMPLE_PACKS }).packs;
  const doc = {
    createElement(tag) { return new FakeElement(tag); },
  };
  renderPacksInto(doc, els, {
    ready: true,
    packs,
    knowledgePreferPacks: ['vspo-custom-knowledge', 'ghost-pack'],
    assistantGroups: [],
  }, { disabled: false });

  assert.match(els.packsPreferHelp.textContent, /【频道知识】/);
  assert.match(els.packsPreferMissing.textContent, /ghost-pack/);
  assert.match(els.packsPreferMissing.textContent, /未导入/);
  assert.equal(els.packsPreferMissing.hidden, false);

  const preferInputs = els.packsList.querySelectorAll('.notify-llm-pack-prefer-input');
  assert.ok(preferInputs.length >= 3); // 2 packs + 1 missing
  const byId = Object.fromEntries(
    preferInputs.map(input => [input.dataset.packId || input.value, input]),
  );
  assert.equal(byId['vspo-custom-knowledge'].checked, true);
  assert.equal(byId['other-pack'].checked, false);
  assert.equal(byId['ghost-pack'].checked, true);
  assert.equal(byId['ghost-pack'].dataset.missing, '1');

  const html = readFileSync(join(rootDir, 'src/index.html'), 'utf8');
  assert.ok(html.includes('id="notify-llm-knowledge-new-glossary"'), 'current UI creates glossary files as knowledge sources');
  assert.doesNotMatch(html, /id="notify-llm-tab-prefer"|知识包优选<\/span>/);
});

test('IDS expose prefer help + missing status nodes', () => {
  assert.equal(IDS.packsPreferHelp, 'notify-llm-packs-prefer-help');
  assert.equal(IDS.packsPreferMissing, 'notify-llm-packs-prefer-missing');
});
