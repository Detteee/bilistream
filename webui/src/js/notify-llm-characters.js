import { sharedRead, sharedWrite, sharedBinding, sameSharedBinding, sharedOutcomeUnknown } from './notify-shared.js';
import { publishNotifyScope } from './notify-scope-status.js';
import { createCharacterBrowser, characterIntentCurrent } from './notify-character-browser.js';
import { characterStatus } from './notify-character-profile.js';
import { createCharacterUpload } from './notify-character-upload.js';

export function characterSaveMatches(data, pending) {
  if (!pending || !sameSharedBinding(data, pending.binding) || data.publication !== 'current') return false;
  const body = pending.body;
  const row = data.associations?.find(item => body.type === 'persona'
    ? item.association.type === 'persona' && item.association.persona_id === body.persona_id
    : item.association.type === 'asset' && item.file === body.file);
  if (!row || row.entry.revision !== body.expected_revision + 1
    || row.entry.value.status !== (body.enabled ? 'user_confirmed' : 'disabled')) return false;
  return body.type === 'persona' ? row.association.character_id === body.character_id
    : ['depicted', 'variant', 'source', 'reference'].every(key => JSON.stringify(row.association[key]) === JSON.stringify(body[key]));
}

export function createCharacterEditor({ doc = document, getView, canWrite, writeHint, read = sharedRead, write = sharedWrite }) {
  const element = id => doc.getElementById(`notify-character-${id}`);
  let data = null;
  let dirty = false;
  let busy = false;
  let pending = null;
  let conflict = false;
  let previewUrl = null;
  let previewSequence = 0;
  let readSequence = 0;
  let draftVersion = 0;
  let rowSequence = 0;
  let characterId = '';
  let depicted = [];
  let visible = true;
  const references = new Map();
  const selection = { type: 'persona', persona: '', asset: '' };
  const message = text => { if (element('message')) element('message').textContent = text; };
  const choices = (select, rows) => {
    if (!select) return;
    const held = select.value;
    if (held && !rows.some(([value]) => value === held)) rows.push([held,`${held} · 当前不可用`]);
    select.replaceChildren(...rows.map(([value, text]) => {
      const option = doc.createElement('option'); option.value = value; option.textContent = text; return option;
    }));
    select.value = rows.some(([value]) => value === held) ? held : rows[0]?.[0] || '';
  };
  const selected = () => data?.associations?.find(row => element('type').value === 'persona'
    ? row.association.type === 'persona' && row.association.persona_id === element('persona').value
    : row.association.type === 'asset' && row.file === element('asset').value);
  const targetKey = () => `${element('type').value}:${element(element('type').value === 'persona' ? 'persona' : 'asset').value}`;
  const currentTarget = rowKey => rowKey && !depicted.some(row => row.key === rowKey) ? null
    : {targetKey:targetKey(),binding:sharedBinding(data),draftVersion,rowKey};
  const reference = id => references.get(id) || data?.references?.find(row => row.id === id);
  const roleLabel = id => id ? `${reference(id)?.name || id}${reference(id)?.usable === false ? ` · ${characterStatus(reference(id))}` : ''}` : '未关联';
  const mutable = () => !busy && !pending && data?.publication !== 'pending' && canWrite() && sameSharedBinding(data,getView());
  const changed = () => { if (!mutable()) return; dirty = true; draftVersion++; message('有未保存的角色关联'); paintSummary(); availabilityChanged(); };
  const browser = createCharacterBrowser({doc,getView,getPublication:()=>data,canWrite,read,write,currentTarget,
    choose(detail,intent) {
      if (!mutable() || !characterIntentCurrent(intent,currentTarget(intent.rowKey))) return false;
      references.set(detail.profile.id,{...detail,id:detail.profile.id,name:detail.profile.name});
      if (intent.type === 'persona') characterId = detail.profile.id;
      else if (intent.rowKey) depicted.find(row => row.key === intent.rowKey).character_id = detail.profile.id;
      else if (depicted.length < 4) depicted.push({key:`person-${++rowSequence}`,character_id:detail.profile.id,region:'',role:''});
      else return false;
      changed(); paintRows(); return true;
    },
    profileChanged(detail) {
      if (detail?.profile) references.set(detail.profile.id,{...detail,id:detail.profile.id,name:detail.profile.name});
      paintSummary(); paintRows();
    },
  });

  const upload = createCharacterUpload({ doc, read, write, getBinding: () => data, getAuthority: getView, getTarget: () => currentTarget(),
    canStart: () => mutable() && element('type').value === 'asset',
    async onSaved(asset, intent, binding) {
      if (!sameSharedBinding(data,binding) || !sameSharedBinding(getView(),binding)) return false;
      const chooseUploaded = mutable() && !dirty && characterIntentCurrent(intent,currentTarget());
      data.assets = [...(data.assets || []).filter(item => item.file !== asset.file), asset];
      choices(element('asset'), data.assets.map(item => [item.file,`${item.name}${item.reference_only ? ' · 仅作参考' : ''}`]));
      if (!chooseUploaded) return false;
      element('asset').value = asset.file;
      const preview = loadSelection();
      element('reference').checked = true;
      changed();
      await preview;
      return true;
    },
  });

  function openPicker(rowKey=null,opener=element('character')) {
    if (!mutable()) return;
    const type = element('type').value;
    const select = element(type === 'persona' ? 'persona' : 'asset');
    browser.open({...currentTarget(rowKey),type,label:select.selectedOptions?.[0]?.textContent || select.value,rowKey},opener);
  }

  function paintSummary() {
    const row = selected();
    const association = row?.association;
    if (element('saved')) {
      const status = row ? row.entry.value.status === 'disabled' ? ' · 关联已停用' : ' · 已保存' : '';
      const value = element('type').value === 'persona' ? roleLabel(association?.character_id)
        : association?.depicted?.length ? association.depicted.map(item => roleLabel(item.character_id)).join('、') : '尚未标注人物';
      const implicit = !row && data?.initialized === false && element('type').value === 'persona' && element('persona').value === 'builtin' && data.identity
        ? `；内置人格当前默认身份：${roleLabel(data.identity)}` : '';
      element('saved').textContent = `当前保存：${value}${status}${implicit}`;
    }
    if (element('character')) element('character').textContent = characterId ? `${dirty ? '待保存角色' : '角色'}：${roleLabel(characterId)}` : '选择人格角色';
    if (element('draft-state')) element('draft-state').textContent = dirty ? '待保存的关联草稿' : '选择角色只修改草稿，点击下方保存后生效。';
    if (element('save')) element('save').textContent = element('type').value === 'persona' ? '保存人格关联' : '保存素材人物';
  }

  function paintRows() {
    const host = element('depicted'); if (!host) return;
    host.replaceChildren(...depicted.map((row,index) => {
      const group = doc.createElement('fieldset'); group.className = 'notify-character-person'; group.dataset.characterRow = row.key;
      const legend = doc.createElement('legend'); legend.textContent = `人物 ${index + 1}`;
      const picker = doc.createElement('button'); picker.type = 'button'; picker.className = 'btn-secondary'; picker.textContent = roleLabel(row.character_id); picker.dataset.characterPick = row.key;
      picker.addEventListener('click',() => openPicker(row.key,picker)); group.append(legend,picker);
      for (const [key,label] of [['region','图中位置'],['role','动作 / 角色关系']]) {
        const field = doc.createElement('label'); field.textContent = label;
        const input = doc.createElement('input'); input.type = 'text'; input.value = row[key]; input.maxLength = key === 'region' ? 80 : 120; input.dataset.characterPart = key;
        input.addEventListener('input',() => { if (!mutable()) return; row[key] = input.value; changed(); }); field.append(input); group.append(field);
      }
      const remove = doc.createElement('button'); remove.type = 'button'; remove.className = 'btn-ghost'; remove.textContent = '移除此人物'; remove.dataset.characterRemove = row.key;
      remove.addEventListener('click',() => { if (!mutable()) return; depicted = depicted.filter(item => item.key !== row.key); changed(); paintRows(); element('add-person')?.focus?.(); }); group.append(remove);
      return group;
    }));
    availabilityChanged();
  }

  function availabilityChanged() {
    const waiting = Boolean(pending) || data?.publication === 'pending';
    for (const id of ['type', 'persona', 'asset']) if (element(id)) element(id).disabled = busy || waiting;
    for (const id of ['character', 'add-person', 'variant', 'source', 'reference', 'enabled', 'save']) {
      if (element(id)) element(id).disabled = !mutable() || id === 'add-person' && depicted.length >= 4;
    }
    for (const node of element('depicted')?.querySelectorAll?.('input,button') || []) node.disabled = !mutable();
    if (element('access')) element('access').textContent = canWrite()
      ? data && !sameSharedBinding(data,getView()) ? '保存节点已变化，关联草稿保留，请重新读取后核对。' : '人格卡决定说话方式，角色资料提供身份参考；图中动作和台词不成为机器人经历。' : writeHint();
    if(element('end-wait')){element('end-wait').hidden=!pending?.observed;element('end-wait').disabled=busy;}
    publishNotifyScope({ id: 'characters', label: '角色关联', target: 'notify-character-panel',
      state: waiting ? 'pending' : conflict ? 'conflict' : dirty ? 'dirty' : data ? 'clean' : 'unloaded',
      detail: waiting ? '请重新读取角色关联并核对结果。' : conflict ? '原关联草稿保留，请重新读取比较。' : '' }, doc);
    browser.availabilityChanged();
    upload.availabilityChanged();
  }

  function clearPreview() {
    previewSequence++;
    if (previewUrl) URL.revokeObjectURL(previewUrl);
    previewUrl = null;
    if (element('preview')) { element('preview').hidden = true; element('preview').removeAttribute?.('src'); }
  }

  async function loadPreview(file, binding) {
    clearPreview();
    const image = element('preview');
    if (!image || !file || !binding || !visible) return;
    const sequence = previewSequence;
    try {
      const response = await read('character_asset', { file }, binding);
      const asset = response.data;
      if (sequence !== previewSequence || !sameSharedBinding(binding, data) || !sameSharedBinding(binding,getView()) || !visible) return;
      if (!/^image\/(png|jpeg|gif|webp)$/.test(asset?.content_type) || typeof asset.base64 !== 'string' || asset.base64.length > 8 * 1024 * 1024) throw new Error('素材预览不可用');
      const binary = atob(asset.base64);
      const bytes = Uint8Array.from(binary, character => character.charCodeAt(0));
      previewUrl = URL.createObjectURL(new Blob([bytes], { type: asset.content_type }));
      image.src = previewUrl; image.hidden = false; image.alt = '保存节点上的当前素材';
    } catch {
      if (sequence === previewSequence) { image.hidden = true; image.alt = '保存节点的素材预览暂不可用'; }
    }
  }

  async function loadSelection() {
    if (dirty) return;
    draftVersion++;
    for (const id of Object.keys(selection)) selection[id] = element(id).value;
    const row = selected();
    const association = row?.association;
    if (element('type').value === 'persona') {
      clearPreview();
      characterId = association?.character_id || '';
    } else {
      depicted = (association?.depicted || []).map(item => ({...item,key:`person-${++rowSequence}`}));
      element('variant').value = association?.variant || '';
      element('source').value = association?.source || '';
      element('reference').checked = association?.reference === true;
    }
    element('enabled').checked = row ? row.entry.value.status === 'user_confirmed' : true;
    if (element('persona-fields')) element('persona-fields').hidden = element('type').value !== 'persona';
    if (element('asset-fields')) element('asset-fields').hidden = element('type').value !== 'asset';
    paintSummary(); paintRows();
    if (element('type').value === 'asset') await loadPreview(element('asset').value, sharedBinding(data));
  }

  async function adopt(fresh) {
    let personas = getView()?.personas;
    if (!sameSharedBinding(getView(), fresh)) {
      const response = await read('settings', {}, sharedBinding(fresh));
      personas = response.data?.llm?.personas;
    }
    data = fresh; dirty = false; conflict = false; references.clear();
    choices(element('persona'), [['builtin', personas?.builtin?.name || '内置人格'], ...(personas?.cards || []).map(card => [card.id, card.name])]);
    choices(element('asset'), (data.assets || []).map(asset => [asset.file, `${asset.name}${asset.reference_only ? ' · 仅作参考' : ''}`]));
    await loadSelection();
  }

  async function refresh() {
    if (busy) return;
    if (!pending && dirty && !window.confirm('放弃未保存的角色关联草稿并重读？')) return;
    const moved=pending&&(pending.moved||!sameSharedBinding(pending.binding,getView()));
    if(moved&&!window.confirm('保存节点已变化。读取当前权威角色关联用于核对？原草稿和未确认操作保留，不会重试。'))return;
    busy = true; availabilityChanged();
    const request = ++readSequence;
    const authority = sharedBinding(getView());
    try {
      const response = await read('characters', {}, moved?null:pending?.binding || null);
      const fresh = response.data;
      if (request !== readSequence || authority && !sameSharedBinding(authority,getView())) { message('保存节点已变化，原关联草稿保留，请重新读取。'); return; }
      if(pending)pending.observed=fresh;
      if (pending && !characterSaveMatches(fresh, pending)) {
        message('原操作结果尚未确认，关联草稿保留。请核对保存节点上的修订后再次读取；不会重复提交。');
        return;
      }
      await adopt(fresh);
      pending = null;
      message(data.publication === 'pending' ? '角色关联已保存，仍待发布。请稍后重新读取；不会重复提交。' : '已读取当前角色关联');
    } catch (error) { if(pending&&error?.body?.data?.code==='shared_binding_changed')pending.moved=true;message(error.message); }
    finally { busy = false; availabilityChanged(); }
  }

  async function save() {
    if (!mutable()) return;
    const binding = sharedBinding(data);
    const row = selected();
    const body = { type: element('type').value, expected_revision: row?.entry.revision || 0,
      operation_id: crypto.randomUUID(), operation_epoch:data.operation_epoch, enabled: element('enabled').checked };
    if (body.type === 'persona') {
      if (!characterId) { message('请先选择人格角色。'); element('character')?.focus?.(); return; }
      Object.assign(body, { persona_id: element('persona').value, character_id: characterId });
    }
    else {
      if (!element('asset').value) { message('请先选择图库素材。'); return; }
      Object.assign(body, { file: element('asset').value, depicted:depicted.map(({character_id,region,role}) => ({character_id,region:region.trim(),role:role.trim()})), variant: element('variant').value.trim(),
        source: element('source').value.trim(), reference: element('reference').checked });
    }
    busy = true; availabilityChanged();
    let committed = false;
    try {
      await write('character_save', body, binding); committed = true;
      const fresh = (await read('characters', {}, binding)).data;
      if (!sameSharedBinding(binding,getView())) throw new Error('保存节点已变化，原结果待核对');
      if (!characterSaveMatches(fresh, { body, binding })) throw new Error('保存后的角色关联仍待核对');
      await adopt(fresh);
      pending = null;
      message('角色关联已保存，最近变更可查看来源与撤销');
    } catch (error) {
      if (committed || sharedOutcomeUnknown(error)) pending = { body, binding, committed: committed || error?.body?.data?.outcome === 'committed' };
      conflict = error.status === 409 && !pending;
      message(pending ? '结果待核对，草稿已保留，请重新读取后再操作。' : conflict ? '角色关联或保存节点已更新，草稿保留，请重新读取比较。' : error.message);
    } finally { busy = false; availabilityChanged(); }
  }

  function wire() {
    browser.wire();
    upload.wire();
    if (element('asset-fields') && !element('preview')) {
      const image = doc.createElement('img'); image.id = 'notify-character-preview'; image.alt = '当前选中的图库素材';
      image.className = 'notify-character-preview'; image.hidden = true; element('asset-fields').prepend(image);
    }
    element('refresh')?.addEventListener('click', refresh); element('save')?.addEventListener('click', save);
    if(element('panel')&&!element('end-wait')){
      const end=doc.createElement('button');end.id='notify-character-end-wait';end.type='button';end.className='btn-secondary compact-btn';end.hidden=true;end.textContent='采用读取内容，结束等待';
      end.addEventListener('click',async()=>{
        if(busy||!pending?.observed||!window.confirm('采用刚读取的角色关联并结束原操作等待？当前关联草稿会清除，原操作不会重新提交。'))return;
        busy=true;availabilityChanged();
        try{await adopt(pending.observed);pending=null;message('已采用读取到的当前角色关联；原操作未重新提交。');}
        catch(error){message(error.message);}finally{busy=false;availabilityChanged();}
      });element('panel').append?.(end);
    }
    element('panel')?.addEventListener('toggle', () => { if (element('panel').open && !data) refresh(); });
    for (const id of ['type', 'persona', 'asset']) element(id)?.addEventListener('change', async () => {
      if (pending || busy || dirty && !window.confirm('切换对象会放弃当前角色关联草稿，继续？')) { element(id).value = selection[id]; return; }
      dirty = false; conflict = false; await loadSelection(); availabilityChanged();
    });
    element('character')?.addEventListener('click',() => openPicker());
    element('add-person')?.addEventListener('click',() => { if (depicted.length < 4) openPicker(null,element('add-person')); });
    for (const id of ['variant', 'source', 'reference', 'enabled']) {
      element(id)?.addEventListener(['reference', 'enabled'].includes(id) ? 'change' : 'input',changed);
    }
    doc.addEventListener?.('bilistream:notify-page-change', event => {
      visible = event.detail?.page === 'resources/persona';
      if (!visible) { clearPreview(); browser.close(); }
      else if (data && element('type').value === 'asset') loadPreview(element('asset').value,sharedBinding(data));
    });
    doc.addEventListener?.('bilistream:open-character',async event => {
      await browser.open();
      if (event.detail?.id) await browser.openDetail(event.detail.id);
    });
  }
  return { wire, availabilityChanged, refresh, save, browser, upload };
}
