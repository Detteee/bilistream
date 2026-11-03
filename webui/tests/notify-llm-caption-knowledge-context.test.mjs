// 开播附句 pack 优选：独立 caption_prefer_packs ≠ knowledge_prefer_packs (10-31-llm-caption-knowledge-context).
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

if (!globalThis.document) globalThis.document = { addEventListener() {} };

const {
  IDS,
  LLM_CAPTION_PREFER_HELP,
  LLM_CAPTION_PREFER_LABEL,
  LLM_CAPTION_PREFER_MISSING,
  LLM_KNOWLEDGE_PREFER_HELP,
  LLM_KNOWLEDGE_PREFER_LABEL,
  captionPreferMissing,
  captionPreferPacksMatches,
  captionPreferPacksPatch,
  llmPatch,
  llmPatchMatches,
  llmView,
  mergeCaptionPreferOrder,
  normalizeCaptionPreferPacks,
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
    packsCaptionPreferHelp: mk(IDS.packsCaptionPreferHelp, 'p'),
    packsCaptionPreferMissing: mk(IDS.packsCaptionPreferMissing, 'p'),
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

test('caption prefer help: empty=附句不塞参考 + ≠接话 ≠ 知识库工具', () => {
  assert.equal(LLM_CAPTION_PREFER_LABEL, '开播附句优选');
  assert.match(LLM_CAPTION_PREFER_HELP, /开播通知附句|caption/);
  assert.match(LLM_CAPTION_PREFER_HELP, /附句不塞参考|今日无注入|完全一样/);
  assert.match(LLM_CAPTION_PREFER_HELP, /有命中/);
  assert.match(LLM_CAPTION_PREFER_HELP, /无命中|pin-on-miss|补短条/);
  assert.match(LLM_CAPTION_PREFER_HELP, /接话优选独立|与接话优选独立/);
  assert.match(LLM_CAPTION_PREFER_HELP, /知识库工具|kb_search/);
  assert.match(LLM_CAPTION_PREFER_HELP, /参考不是指令|不是指令/);
  assert.equal(LLM_CAPTION_PREFER_MISSING, '未导入');
});

test('接话 help micro-edit: caption 走开播附句优选 (not 不注入); docs row pointed', () => {
  assert.equal(LLM_KNOWLEDGE_PREFER_LABEL, '接话优选');
  assert.match(LLM_KNOWLEDGE_PREFER_HELP, /开播附句优选/);
  assert.match(LLM_KNOWLEDGE_PREFER_HELP, /已上传的文档|上传文档/);
  assert.doesNotMatch(LLM_KNOWLEDGE_PREFER_HELP, /不注入/);
  assert.match(LLM_KNOWLEDGE_PREFER_HELP, /【频道知识】/);
});

test('normalizeCaptionPreferPacks shares sanitize caps with knowledge prefer', () => {
  assert.deepEqual(normalizeCaptionPreferPacks(null), []);
  assert.deepEqual(
    normalizeCaptionPreferPacks(['  vspo-custom-knowledge ', '', 'vspo-custom-knowledge', 'other']),
    ['vspo-custom-knowledge', 'other'],
  );
  assert.deepEqual(
    normalizeCaptionPreferPacks(['a', 'b']),
    normalizeKnowledgePreferPacks(['a', 'b']),
  );
  const long = 'x'.repeat(80);
  assert.equal(normalizeCaptionPreferPacks([long])[0].length, 64);
  const many = Array.from({ length: 40 }, (_, i) => `pack-${i}`);
  assert.equal(normalizeCaptionPreferPacks(many).length, 32);
});

test('captionPreferMissing lists prefer ids not in packs', () => {
  const packs = normalizePacks({ packs: SAMPLE_PACKS }).packs;
  assert.deepEqual(
    captionPreferMissing(['vspo-custom-knowledge', 'ghost-cap', 'other-pack'], packs),
    ['ghost-cap'],
  );
});

test('mergeCaptionPreferOrder keeps prior order and appends new checks', () => {
  assert.deepEqual(
    mergeCaptionPreferOrder(
      ['vspo-custom-knowledge', 'gone'],
      ['other-pack', 'vspo-custom-knowledge'],
      ['other-pack', 'vspo-custom-knowledge'],
    ),
    ['vspo-custom-knowledge', 'other-pack'],
  );
});

test('llmView reads caption_prefer_packs default [] independent of knowledge prefer', () => {
  const empty = llmView({
    config: { llm: {} },
    llm: { packs: { packs: [], errors: 0 } },
    revision: 1,
  });
  assert.deepEqual(empty.captionPreferPacks, []);
  assert.deepEqual(empty.knowledgePreferPacks, []);

  const filled = llmView({
    config: {
      llm: {
        knowledge_prefer_packs: ['other-pack'],
        caption_prefer_packs: ['  vspo-custom-knowledge ', 'vspo-custom-knowledge'],
      },
    },
    llm: {
      knowledge_prefer_packs: ['other-pack'],
      caption_prefer_packs: ['  vspo-custom-knowledge ', 'vspo-custom-knowledge'],
      packs: { packs: SAMPLE_PACKS, errors: 0 },
    },
    revision: 2,
  });
  assert.deepEqual(filled.knowledgePreferPacks, ['other-pack']);
  assert.deepEqual(filled.captionPreferPacks, ['vspo-custom-knowledge']);
});

test('llmPatch: caption prefer independent — checking one field does not write the other', () => {
  const captionOnly = llmPatch({
    enabled: true,
    switches: {},
    captionPreferPacks: [' vspo-custom-knowledge ', 'other', 'other'],
  });
  assert.deepEqual(captionOnly.caption_prefer_packs, ['vspo-custom-knowledge', 'other']);
  assert.equal('knowledge_prefer_packs' in captionOnly, false);
  assert.equal('search' in captionOnly, false);
  assert.equal('tools' in captionOnly, false);

  const knowledgeOnly = llmPatch({
    enabled: true,
    switches: {},
    knowledgePreferPacks: ['other-pack'],
  });
  assert.deepEqual(knowledgeOnly.knowledge_prefer_packs, ['other-pack']);
  assert.equal('caption_prefer_packs' in knowledgeOnly, false);

  const both = llmPatch({
    enabled: true,
    switches: {},
    knowledgePreferPacks: ['other-pack'],
    captionPreferPacks: ['vspo-custom-knowledge'],
  });
  assert.deepEqual(both.knowledge_prefer_packs, ['other-pack']);
  assert.deepEqual(both.caption_prefer_packs, ['vspo-custom-knowledge']);

  const without = llmPatch({
    enabled: true,
    switches: {},
    tools: { kb_search_enabled: true },
  });
  assert.equal('caption_prefer_packs' in without, false);
  assert.equal('knowledge_prefer_packs' in without, false);
});

test('llmPatchMatches caption prefer; saving caption must not clear knowledge prefer / search / tools', () => {
  const patch = llmPatch({
    enabled: true,
    switches: { knowledge: true },
    captionPreferPacks: ['vspo-custom-knowledge'],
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
    knowledge_prefer_packs: ['other-pack'],
    caption_prefer_packs: ['vspo-custom-knowledge'],
    tools: { kb_search_enabled: false, meme_glossary_enabled: false, meme_lookup_enabled: false },
    search: { enabled: true, providers: [{ id: 'bing' }] },
  };
  assert.equal(llmPatchMatches(patch, saved), true);
  assert.equal(captionPreferPacksMatches(['a', 'b'], ['a', 'b']), true);
  assert.equal(captionPreferPacksMatches(['a', 'b'], ['b', 'a']), false);
  assert.deepEqual(captionPreferPacksPatch([' a ', 'a', 'b'], null), ['a', 'b']);
});

test('renderPacksInto draws independent 开播附句优选 + 接话优选; checking one class ≠ the other', () => {
  const els = makePacksEls();
  const packs = normalizePacks({ packs: SAMPLE_PACKS }).packs;
  const doc = {
    createElement(tag) { return new FakeElement(tag); },
  };
  renderPacksInto(doc, els, {
    ready: true,
    packs,
    knowledgePreferPacks: ['other-pack'],
    captionPreferPacks: ['vspo-custom-knowledge', 'ghost-cap'],
    assistantGroups: [],
  }, { disabled: false });

  assert.match(els.packsPreferHelp.textContent, /开播附句优选/);
  assert.match(els.packsCaptionPreferHelp.textContent, /附句不塞参考|今日无注入|完全一样/);
  assert.match(els.packsCaptionPreferMissing.textContent, /ghost-cap/);
  assert.match(els.packsCaptionPreferMissing.textContent, /未导入|开播附句优选/);
  assert.equal(els.packsCaptionPreferMissing.hidden, false);
  assert.equal(els.packsPreferMissing.hidden, true);

  const knowledgeInputs = els.packsList.querySelectorAll('.notify-llm-pack-prefer-input');
  const captionInputs = els.packsList.querySelectorAll('.notify-llm-pack-caption-prefer-input');
  assert.ok(knowledgeInputs.length >= 2);
  assert.ok(captionInputs.length >= 3); // 2 packs + 1 missing caption

  const knowledgeById = Object.fromEntries(
    knowledgeInputs.map(input => [input.dataset.packId || input.value, input]),
  );
  const captionById = Object.fromEntries(
    captionInputs.map(input => [input.dataset.packId || input.value, input]),
  );

  assert.equal(knowledgeById['other-pack'].checked, true);
  assert.equal(knowledgeById['vspo-custom-knowledge'].checked, false);
  assert.equal(captionById['vspo-custom-knowledge'].checked, true);
  assert.equal(captionById['other-pack'].checked, false);
  assert.equal(captionById['ghost-cap'].checked, true);
  assert.equal(captionById['ghost-cap'].dataset.missing, '1');
  // Independent: ghost-cap is caption-only missing — no knowledge prefer input for it
  assert.equal(knowledgeById['ghost-cap'], undefined);

  const html = readFileSync(join(rootDir, 'src/index.html'), 'utf8');
  assert.ok(html.includes('id="notify-llm-knowledge-editor"'), 'current UI exposes full-text source editing');
  assert.ok(html.includes('id="notify-llm-knowledge-preview-group"'), 'current UI exposes scoped reference preview');
  assert.doesNotMatch(html, /id="notify-llm-tab-prefer"|知识包优选<\/span>/);
});

test('IDS expose caption prefer help + missing status nodes', () => {
  assert.equal(IDS.packsCaptionPreferHelp, 'notify-llm-packs-caption-prefer-help');
  assert.equal(IDS.packsCaptionPreferMissing, 'notify-llm-packs-caption-prefer-missing');
});
