import { normalizePersonas, personaDefaultSelected, personaEditorHeading, personaSaveLabel } from './notify-persona-model.js';

export function updatePersonaSelection(els, state) {
  for (const row of els.personaList?.children || []) {
    const selected = Boolean(state.personaEditor?.open && state.personaEditor.id === row.dataset.personaId);
    row.dataset.selected = String(selected);
    row.querySelector?.('button')?.setAttribute('aria-current', String(selected));
    const status = [...(row.children[0]?.children || [])].find(node => node.className === 'notify-resource-selection');
    if (status) status.hidden = !selected;
  }
  if (els.personaEditorEmpty) els.personaEditorEmpty.hidden = Boolean(state.personaEditor?.open);
}

export function renderPersona(doc, els, personas, state, handlers, options = {}) {
  if (!els.personaList || !els.personaDefault) return;
  const current = normalizePersonas(personas);
  const query = String(state.personaQuery || '');
  const needle = query.trim().toLocaleLowerCase();
  const cards = current.cards.filter(card => !needle || [card.name, card.content, ...card.aliases]
    .some(value => value.toLocaleLowerCase().includes(needle)));
  const disabled = options.busy === true || Boolean(state.personaPending) || options.ready === false || !current.available;
  const make = (tag, text, className) => {
    const node = doc.createElement(tag);
    if (text != null) node.textContent = text;
    if (className) node.className = className;
    return node;
  };
  const selected = personaDefaultSelected(current, state.personaDraftDefault);
  const choices = current.cards.map(card => [card.id, card.name]);
  if (!choices.some(([id]) => id === selected)) choices.unshift([selected, selected ? '原选择已不可读取' : '请选择人格']);
  els.personaDefault.replaceChildren(...choices.map(([id, name]) => {
    const option = make('option', name); option.value = id; option.selected = id === selected; return option;
  }));
  els.personaDefault.value = selected;
  const active = current.cards.find(card => card.id === current.default_id);
  if (els.personaActive) {
    els.personaActive.replaceChildren(make('strong', active ? `正在使用 ${active.name}` : '人格暂不可读取'),
      make('span', active ? active.aliases.length ? `回应称呼：${active.aliases.join('、')}` : '未设置称呼，仍可通过 @ 或引用互动' : '重新读取后再编辑。'));
  }
  if (els.personaCount) els.personaCount.textContent = needle ? `${cards.length} / ${current.cards.length} 张` : `${current.cards.length} 张`;
  if (els.personaSearch) {
    if (els.personaSearch.value !== query) els.personaSearch.value = query;
    els.personaSearch.disabled = options.busy === true;
  }
  if (els.personaEmpty) {
    els.personaEmpty.hidden = cards.length > 0;
    els.personaEmpty.textContent = current.available ? '没有匹配的人格，试试卡名或回应称呼。' : '当前人格目录不可读取。请重新读取，已有草稿会保留。';
  }
  els.personaList.replaceChildren(...cards.map(card => {
    const row = make('article', null, 'notify-llm-persona-row'); row.dataset.personaId = card.id;
    const summary = make('div', null, 'notify-llm-persona-info');
    const open = make('button', card.name, 'notify-llm-persona-name notify-llm-persona-edit notify-resource-row-title');
    open.type = 'button'; open.disabled = disabled;
    open.setAttribute('aria-label', `编辑：${card.name}`);
    open.addEventListener('click', () => handlers.editPersona?.(card.id));
    summary.append(open);
    if (card.id === current.default_id) summary.append(make('span', '使用中', 'cluster-badge is-active'));
    summary.append(make('span', '编辑中', 'notify-resource-selection'));
    summary.append(make('p', card.content || '没有人格说明', 'notify-llm-persona-preview'),
      make('small', card.aliases.length ? card.aliases.join(' · ') : '未设置称呼', 'notify-llm-persona-meta'));
    if (card.depiction) summary.append(make('small', `${card.depiction.enabled ? '角色形象' : '形象已停用'}：${card.depiction.character_id}`, 'notify-llm-persona-meta'));
    const actions = make('div', null, 'notify-llm-persona-actions');
    for (const [name, label, callback] of [
      ['default-action', '使用这张', () => handlers.setDefaultPersona?.(card.id)],
      ['delete', '删除', () => handlers.deletePersona?.(card.id)],
    ]) {
      const button = make('button', label, `btn-ghost compact-btn notify-llm-persona-${name}`);
      button.type = 'button'; button.disabled = disabled || name === 'default-action' && card.id === current.default_id;
      button.setAttribute('aria-label', `${label}：${card.name}`); button.addEventListener('click', callback); actions.append(button);
    }
    row.append(summary, actions); return row;
  }));
  updatePersonaSelection(els, state);
  if (els.personaEditor) els.personaEditor.hidden = !state.personaEditor.open;
  if (els.personaEditorTitle) els.personaEditorTitle.textContent = personaEditorHeading(state.personaEditor, current);
  if (els.personaSave) els.personaSave.textContent = personaSaveLabel(state.personaEditor);
  for (const key of ['personaDefault','personaName','personaContent','personaAliases','personaCharacter','personaCharacterEnabled',
    'personaCharacterQuery','personaCharacterLoad','personaSave','personaCancel','personaNew','personaCopy','personaSaveDefault']) {
    if (els[key]) els[key].disabled = disabled;
  }
  if (els.personaReload) els.personaReload.disabled = options.busy === true;
}
