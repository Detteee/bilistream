// Saved identity contract. Every card, including the initial card, has one shape.
import { sharedEdit } from './notify-shared-binding.js';

export const PERSONA_PATH = '/api/notify/llm/personas';
export const PERSONA_BUILTIN_ID = 'builtin';
export const LLM_MAX_PERSONAS = 20;
export const LLM_PERSONA_NAME_MAX = 40;
export const LLM_PERSONA_CONTENT_MAX = 4096;
export const LLM_MAX_ALIASES = 8;
export const LLM_ALIAS_MAX_CHARS = 12;
const length = value => [...String(value ?? '')].length;

export function normalizePersonaCard(raw = {}) {
  return {
    id: String(raw.id ?? ''), name: String(raw.name ?? ''), content: String(raw.content ?? ''),
    aliases: Array.isArray(raw.aliases) ? raw.aliases.map(String) : [],
    depiction: raw.depiction && typeof raw.depiction.character_id === 'string'
      ? { character_id: raw.depiction.character_id, enabled: raw.depiction.enabled === true } : null,
    updated_at: Number.isSafeInteger(raw.updated_at) ? raw.updated_at : 0,
  };
}

export function normalizePersonas(raw = {}) {
  raw = raw && typeof raw === 'object' ? raw : {};
  const cards = Array.isArray(raw.cards) ? raw.cards.map(normalizePersonaCard) : [];
  const defaultId = typeof raw.default_id === 'string' ? raw.default_id : '';
  return {
    available: raw.available !== false && Number.isSafeInteger(raw.revision) && cards.some(card => card.id === defaultId),
    revision: Number.isSafeInteger(raw.revision) ? raw.revision : null,
    ...(sharedEdit(raw) ? { sharedEdit: sharedEdit(raw) } : {}),
    default_id: defaultId, cards,
  };
}

export function personaDefaultSelected(personas, draft) {
  return String(draft == null ? personas?.default_id ?? '' : draft);
}
export const personaDefaultSubmit = personaDefaultSelected;

export function personaRows(personas) {
  return normalizePersonas(personas).cards.map(card => ({
    ...card, kind: 'card', isDefault: card.id === personas.default_id,
    subtitle: card.aliases.length ? `称呼：${card.aliases.join('、')}` : '未设置称呼',
    actions: ['edit', 'default', 'delete'],
  }));
}

export function personaEditorHeading(editor, personas) {
  if (!editor?.open) return '选择一张人格卡开始编辑';
  const card = personas?.cards?.find(item => item.id === editor.id);
  return card ? `编辑 ${card.name || '未命名人格'}` : '新建人格';
}
export const personaSaveLabel = editor => editor?.id ? '保存人格' : '创建人格';

const draftShape = (name, content, aliases = [], depiction = null) => ({name, content, aliases, depiction});
export function personaEditorDirty(editor, personas, name, content, aliases = [], depiction = null) {
  if (!editor?.open) return false;
  const card = personas?.cards?.find(item => item.id === editor.id);
  if (!card) return Boolean(name.trim() || content || aliases.length || depiction);
  return JSON.stringify(draftShape(name, content, aliases, depiction))
    !== JSON.stringify(draftShape(card.name, card.content, card.aliases, card.depiction));
}
export function personaDraftDirty(personas, editor, draftDefault, name, content, aliases = [], depiction = null) {
  return (draftDefault != null && draftDefault !== personas?.default_id)
    || personaEditorDirty(editor, personas, name, content, aliases, depiction);
}

export function personaSaveBody(personas, cards, defaultId) {
  return {
    expected_revision: personas?.revision,
    default_id: String(defaultId ?? ''),
    cards: cards.map(raw => {
      const {id, name, content, aliases, depiction} = normalizePersonaCard(raw);
      return {id, name: name.trim(), content, aliases, depiction};
    }),
  };
}

export function validatePersonaCards(cards, defaultId = '') {
  const problems = [];
  if (!Array.isArray(cards)) return ['人格目录未读取，请重新读取。'];
  if (cards.filter(card => card.id !== PERSONA_BUILTIN_ID).length > LLM_MAX_PERSONAS) problems.push(`最多保存 ${LLM_MAX_PERSONAS} 张自建人格。`);
  const ids = new Set();
  for (const [index, card] of cards.entries()) {
    const label = card.name?.trim() || `第 ${index + 1} 张人格`;
    if (!card.name?.trim()) problems.push(`${label}：请填写名字。`);
    if (length(card.name?.trim()) > LLM_PERSONA_NAME_MAX) problems.push(`${label}：名字最多 ${LLM_PERSONA_NAME_MAX} 字。`);
    if (length(card.content) > LLM_PERSONA_CONTENT_MAX) problems.push(`${label}：人格说明最多 ${LLM_PERSONA_CONTENT_MAX} 字。`);
    if (!Array.isArray(card.aliases) || card.aliases.length > LLM_MAX_ALIASES
      || card.aliases.some(alias => !alias.trim() || length(alias) > LLM_ALIAS_MAX_CHARS || /[\u0000-\u001f\u007f]/u.test(alias))) problems.push(`${label}：称呼最多 ${LLM_MAX_ALIASES} 个，每个 1–${LLM_ALIAS_MAX_CHARS} 字。`);
    if (card.depiction && (!/^[A-Za-z0-9_.-]{1,128}$/u.test(card.depiction.character_id) || typeof card.depiction.enabled !== 'boolean')) problems.push(`${label}：请选择有效的角色形象。`);
    if (card.id && ids.has(card.id)) problems.push('人格标识重复，请重新读取。');
    ids.add(card.id);
  }
  if (!defaultId || !cards.some(card => card.id === defaultId)) problems.push('请选择一张保留的人格卡；删除当前人格前须选定替代人格。');
  return problems;
}

export function personaTableAfterDelete(personas, id, selectedDefault = personas?.default_id) {
  if (selectedDefault === id) throw new Error('先在当前人格中选择一张保留的卡片，再删除这张人格。');
  const cards = personas.cards.filter(card => card.id !== id).map(card => ({...card}));
  if (!cards.some(card => card.id === selectedDefault)) throw new Error('请选择一张保留的人格卡。');
  return {default_id: selectedDefault, cards};
}

export function personaCopyDraft(personas, id = personas?.default_id) {
  const card = personas?.cards?.find(item => item.id === id);
  if (!card) throw new Error('要复制的人格当前不可读取。');
  const suffix = '（副本）';
  return {...normalizePersonaCard(card), id: '', name: `${[...card.name].slice(0, LLM_PERSONA_NAME_MAX - length(suffix)).join('')}${suffix}`, updated_at: 0};
}
