import { sharedRead, sharedBinding, sameSharedBinding, sharedOutcomeUnknown, mergeSharedSettings } from './notify-shared.js';
import { publishNotifyScope } from './notify-scope-status.js';
import { updatePersonaSelection } from './notify-persona-view.js';
import { personaCopyDraft, personaDefaultSubmit, personaDraftDirty, personaEditorHeading, personaSaveLabel,
  personaTableAfterDelete, validatePersonaCards, LLM_MAX_PERSONAS, PERSONA_BUILTIN_ID } from './notify-persona-model.js';

export function bindPersonaEditor({doc, state, elements, render, setBusy, writerAllows, write, submit, update, reload,
  showError, notify, recovery, read = sharedRead, confirm = text => window.confirm(text)}) {
  let characterRead = 0;
  const text = (element, value) => { if (element) element.textContent = value; };
  const clearError = () => { if (elements().personaError) { elements().personaError.hidden = true; elements().personaError.textContent = ''; } };
  const report = message => showError(elements(), new Error(message));
  const ready = () => !state.busy && !state.personaPending && state.view?.ready && state.view.personas?.available !== false;
  const fields = () => {
    const els = elements();
    const id = els.personaCharacter?.value || '';
    return {name: els.personaName?.value.trim() || '', content: els.personaContent?.value ?? '',
      aliases: (els.personaAliases?.value || '').split('\n').map(value => value.trim()).filter(Boolean),
      depiction: id ? {character_id: id, enabled: els.personaCharacterEnabled?.checked === true} : null};
  };
  function dirty({includeDefault = true} = {}) {
    const value = fields();
    return personaDraftDirty(state.personaBaseline || state.view?.personas, state.personaEditor,
      includeDefault ? state.personaDraftDefault : null, value.name, value.content, value.aliases, value.depiction);
  }
  function refresh() {
    const els = elements();
    updatePersonaSelection(els, state);
    if (els.personaDirty) els.personaDirty.hidden = !dirty();
    text(els.personaEditorTitle, personaEditorHeading(state.personaEditor, state.view?.personas));
    text(els.personaSave, personaSaveLabel(state.personaEditor));
    const conflict = state.personaBaseline && (!sameSharedBinding(state.personaBaseline, state.view)
      || state.personaBaseline.revision !== state.view?.personas?.revision);
    publishNotifyScope({id:'persona', label:'人格', target:'notify-llm-persona',
      state:state.personaPending ? 'pending' : conflict ? 'conflict' : dirty() ? 'dirty' : 'clean',
      detail:conflict ? '原草稿和保存节点保留，请重新读取核对。' : ''}, doc);
  }
  const discard = (options = {}) => !dirty(options) || confirm('人格还有未保存的改动。放弃这些改动？');
  function choices(items = [], selected = fields().depiction?.character_id || '') {
    const select = elements().personaCharacter;
    if (!select) return;
    const rows = [['','不使用角色形象'], ...items.map(item => [item.id, item.name || item.id])];
    if (selected && !items.some(item => item.id === selected)) rows.push([selected, `已保存引用：${selected}（当前目录未列出）`]);
    select.replaceChildren(...rows.map(([value,label]) => {
      const option = doc.createElement('option'); option.value = value; option.textContent = label; option.selected = value === selected; return option;
    }));
    select.value = selected;
  }
  function clear() {
    characterRead++;
    state.personaEditor = {open:false, mode:'card', id:''}; state.personaBaseline = null;
    const els = elements();
    for (const key of ['personaName','personaContent','personaAliases','personaCharacterQuery']) if (els[key]) els[key].value = '';
    if (els.personaCharacterEnabled) els.personaCharacterEnabled.checked = true;
    choices(); text(els.personaCharacterStatus,'');
    if (els.personaEditor) els.personaEditor.hidden = true;
    refresh();
  }
  function begin(card = {id:'',name:'',content:'',aliases:[],depiction:null}) {
    characterRead++;
    state.personaEditor = {open:true, mode:'card', id:card.id};
    state.personaBaseline = structuredClone(state.view.personas);
    const els = elements();
    for (const [key,value] of [['personaName',card.name],['personaContent',card.content],['personaAliases',(card.aliases || []).join('\n')]]) if (els[key]) els[key].value = value;
    if (els.personaCharacterQuery) els.personaCharacterQuery.value = '';
    if (els.personaCharacterEnabled) els.personaCharacterEnabled.checked = card.depiction?.enabled !== false;
    choices([],card.depiction?.character_id || '');
    text(els.personaCharacterStatus, card.depiction ? '引用已保留，可查找角色核对当前可用性。' : '可选；选择角色资料中的外观身份。');
    clearError(); text(els.personaResult,'');
    if (els.personaEditor) els.personaEditor.hidden = false;
    refresh(); els.personaName?.focus?.();
  }
  function edit(id) {
    if (!ready() || !discard({includeDefault:false})) return;
    const card = state.view.personas.cards.find(item => item.id === id);
    if (card) begin(card);
  }
  function create(copy = false) {
    if (!ready() || !discard({includeDefault:false})) return;
    if (state.view.personas.cards.filter(card => card.id !== PERSONA_BUILTIN_ID).length >= LLM_MAX_PERSONAS) {
      report(`最多保存 ${LLM_MAX_PERSONAS} 张自建人格。`); return;
    }
    try { begin(copy ? personaCopyDraft(state.view.personas, state.personaEditor.id || state.view.personas.default_id) : undefined); }
    catch (error) { report(error.message); }
  }
  async function saveTable(cards, defaultId, success) {
    if (!ready() || state.personaPending || !writerAllows(elements().personaError)) return false;
    const problems = validatePersonaCards(cards, defaultId);
    if (problems.length) { report(problems[0]); return false; }
    const baseline = state.personaBaseline || state.view.personas;
    if (!sameSharedBinding(baseline,state.view) || baseline.revision !== state.view.personas.revision) {
      report('人格已在别处更新。草稿保留，请重新读取并核对后再保存。'); return false;
    }
    const binding = sharedBinding(baseline);
    clearError(); setBusy(true); text(elements().personaResult,'正在保存人格…');
    try {
      const saved = await submit(baseline,cards,defaultId,{},(_path,body) => write('personas',body,binding));
      state.view.personas = saved; state.personaDraftDefault = null; clear(); setBusy(false); render();
      text(elements().personaResult,success); notify?.(success,'success'); return true;
    } catch (error) {
      setBusy(false); showError(elements(),error);
      if (sharedOutcomeUnknown(error)) {
        state.personaPending = {binding,checked:false};
        text(elements().personaResult,'保存结果待核对。请重新读取，不会重复提交。');
      }
      recovery(); refresh(); return false;
    }
  }
  async function save() {
    if (!ready() || !state.personaEditor.open) return;
    const baseline = state.personaBaseline || state.view.personas;
    const cards = baseline.cards.map(card => ({...card}));
    const value = fields();
    if (state.personaEditor.id) {
      const index = cards.findIndex(card => card.id === state.personaEditor.id);
      if (index < 0) { report('原人格已不存在。草稿保留，请重新读取。'); return; }
      cards[index] = {...cards[index], ...value};
    } else cards.push({id:'',...value});
    await saveTable(cards,personaDefaultSubmit(baseline,state.personaDraftDefault),state.personaEditor.id ? '人格已保存' : '人格已创建；可在列表中使用这张人格');
  }
  async function select(id = personaDefaultSubmit(state.view.personas,state.personaDraftDefault)) {
    if (!ready() || !discard({includeDefault:false})) return;
    const baseline = state.personaBaseline || state.view.personas;
    await saveTable(baseline.cards,id,'当前人格已更新');
  }
  async function remove(id) {
    if (!ready() || !discard({includeDefault:false})) return;
    const current = state.personaBaseline || state.view.personas;
    const card = current.cards.find(item => item.id === id);
    if (!card) return;
    let next;
    try { next = personaTableAfterDelete(current,id,personaDefaultSubmit(current,state.personaDraftDefault)); }
    catch (error) { report(error.message); elements().personaDefault?.focus?.(); return; }
    if (!confirm(`删除人格「${card.name}」？`)) return;
    await saveTable(next.cards,next.default_id,'人格已删除');
  }
  async function reread() {
    if (state.busy || !discard()) return;
    const moved = state.personaPending && !sameSharedBinding(state.personaPending.binding,state.view);
    if (moved && !confirm('保存节点已变化。读取当前人格并结束原操作核对？不会重新提交。')) return;
    setBusy(true); text(elements().personaResult,'正在重新读取人格…');
    try {
      const response = await read('settings',{},moved ? null : state.personaPending?.binding ?? null);
      clear(); state.personaDraftDefault = null; state.personaPending = null;
      update(mergeSharedSettings(state.localSettings,response)); text(elements().personaResult,'已重新读取人格。');
    } catch (error) { showError(elements(),error); }
    finally { setBusy(false); recovery(); }
  }
  async function loadCharacters() {
    if (!ready() || !state.personaEditor.open) return;
    const version = ++characterRead;
    const binding = sharedBinding(state.personaBaseline);
    const query = elements().personaCharacterQuery?.value.trim() || '';
    text(elements().personaCharacterStatus,'正在查找角色…');
    try {
      const result = await read('character_catalogue',{query,status:'usable',limit:50},binding);
      if (version !== characterRead || !state.personaEditor.open || !sameSharedBinding(binding,state.view)) return;
      if (!result?.success || !Array.isArray(result.data?.items)) throw new Error(result?.message || '角色目录不可读取。');
      choices(result.data.items);
      text(elements().personaCharacterStatus,result.data.next_cursor ? '显示前 50 项，请输入更具体的名字缩小范围。' : `找到 ${result.data.items.length} 项可用角色。`);
    } catch (error) { if (version === characterRead) text(elements().personaCharacterStatus,error.message); }
  }
  function wire() {
    const els = elements();
    els.personaSearch?.addEventListener('input', () => { state.personaQuery = els.personaSearch.value; render(); });
    els.personaDefault?.addEventListener('change',() => { state.personaBaseline ??= structuredClone(state.view.personas); state.personaDraftDefault=els.personaDefault.value; refresh(); });
    for (const key of ['personaName','personaContent','personaAliases','personaCharacter','personaCharacterEnabled']) {
      els[key]?.addEventListener(key === 'personaCharacter' || key === 'personaCharacterEnabled' ? 'change' : 'input',() => {
        state.personaBaseline ??= structuredClone(state.view.personas); state.personaEditor.open=true; clearError(); text(els.personaResult,''); refresh();
      });
    }
    els.personaSave?.addEventListener('click',save);
    els.personaSaveDefault?.addEventListener('click',() => select());
    els.personaNew?.addEventListener('click',() => create());
    els.personaCopy?.addEventListener('click',() => create(true));
    els.personaCancel?.addEventListener('click',() => { if (!state.busy && !state.personaPending && discard({includeDefault:false})) { clear(); clearError(); } });
    els.personaReload?.addEventListener('click',reread);
    els.personaCharacterLoad?.addEventListener('click',loadCharacters);
    els.personaCharacterQuery?.addEventListener('keydown',event => { if (event.key === 'Enter') { event.preventDefault(); loadCharacters(); } });
  }
  return {wire,edit,select,remove,clear,refresh,dirty,loadCharacters};
}
