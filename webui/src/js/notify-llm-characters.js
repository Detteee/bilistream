import { sharedRead, sharedWrite, sharedBinding, sameSharedBinding, sharedOutcomeUnknown } from './notify-shared.js';
import { publishNotifyScope } from './notify-scope-status.js';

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
  const selection = { type: 'persona', persona: '', asset: '' };
  const message = text => { if (element('message')) element('message').textContent = text; };
  const choices = (select, rows) => {
    if (!select) return;
    const held = select.value;
    select.replaceChildren(...rows.map(([value, text]) => {
      const option = doc.createElement('option'); option.value = value; option.textContent = text; return option;
    }));
    select.value = rows.some(([value]) => value === held) ? held : rows[0]?.[0] || '';
  };
  const selected = () => data?.associations?.find(row => element('type').value === 'persona'
    ? row.association.type === 'persona' && row.association.persona_id === element('persona').value
    : row.association.type === 'asset' && row.file === element('asset').value);

  function availabilityChanged() {
    const waiting = Boolean(pending) || data?.publication === 'pending';
    for (const id of ['type', 'persona', 'asset']) if (element(id)) element(id).disabled = busy || waiting;
    for (const id of ['character', 'depicted', 'variant', 'source', 'reference', 'enabled', 'save']) {
      if (element(id)) element(id).disabled = busy || waiting || !canWrite() || !sharedBinding(data);
    }
    if (element('access')) element('access').textContent = canWrite()
      ? '确认素材描绘的角色；表情台词与动作不改变机器人身份。' : writeHint();
    if(element('end-wait')){element('end-wait').hidden=!pending?.observed;element('end-wait').disabled=busy;}
    publishNotifyScope({ id: 'characters', label: '角色关联', target: 'notify-character-panel',
      state: waiting ? 'pending' : conflict ? 'conflict' : dirty ? 'dirty' : data ? 'clean' : 'unloaded',
      detail: waiting ? '请重新读取角色关联并核对结果。' : conflict ? '原关联草稿保留，请重新读取比较。' : '' }, doc);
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
    if (!image || !file || !binding) return;
    const sequence = previewSequence;
    try {
      const response = await read('character_asset', { file }, binding);
      const asset = response.data;
      if (sequence !== previewSequence || !sameSharedBinding(binding, data)) return;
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
    for (const id of Object.keys(selection)) selection[id] = element(id).value;
    const row = selected();
    const association = row?.association;
    if (element('type').value === 'persona') {
      clearPreview();
      element('character').value = association?.character_id || data?.identity || data?.cards?.[0]?.id || '';
    } else {
      element('depicted').value = (association?.depicted || []).map(item => `${item.character_id} | ${item.region} | ${item.role}`).join('\n');
      element('variant').value = association?.variant || '';
      element('source').value = association?.source || '';
      element('reference').checked = association?.reference === true;
    }
    element('enabled').checked = row ? row.entry.value.status === 'user_confirmed' : true;
    if (element('persona-fields')) element('persona-fields').hidden = element('type').value !== 'persona';
    if (element('asset-fields')) element('asset-fields').hidden = element('type').value !== 'asset';
    if (element('type').value === 'asset') await loadPreview(element('asset').value, sharedBinding(data));
  }

  async function adopt(fresh) {
    let personas = getView()?.personas;
    if (!sameSharedBinding(getView(), fresh)) {
      const response = await read('settings', {}, sharedBinding(fresh));
      personas = response.data?.llm?.personas;
    }
    data = fresh; dirty = false; conflict = false;
    choices(element('character'), data.cards.map(card => [card.id, card.name]));
    choices(element('persona'), [['builtin', personas?.builtin?.name || '内置人格'], ...(personas?.cards || []).map(card => [card.id, card.name])]);
    choices(element('asset'), (data.assets || []).map(asset => [asset.file, asset.name]));
    if (element('catalog')) element('catalog').textContent = data.cards.map(card => `${card.name} (${card.id}) · ${card.aliases.join(' / ')} · ${card.description}\n来源：${card.source} · ${card.version}`).join('\n\n');
    await loadSelection();
  }

  async function refresh() {
    if (busy) return;
    if (!pending && dirty && !window.confirm('放弃未保存的角色关联草稿并重读？')) return;
    const moved=pending&&(pending.moved||!sameSharedBinding(pending.binding,getView()));
    if(moved&&!window.confirm('保存节点已变化。读取当前权威角色关联用于核对？原草稿和未确认操作保留，不会重试。'))return;
    busy = true; availabilityChanged();
    try {
      const response = await read('characters', {}, moved?null:pending?.binding || null);
      const fresh = response.data;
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
    if (busy || pending || data?.publication === 'pending' || !canWrite() || !sharedBinding(data)) return;
    const binding = sharedBinding(data);
    const row = selected();
    const body = { type: element('type').value, expected_revision: row?.entry.revision || 0,
      operation_id: crypto.randomUUID(), operation_epoch:data.operation_epoch, enabled: element('enabled').checked };
    if (body.type === 'persona') Object.assign(body, { persona_id: element('persona').value, character_id: element('character').value });
    else {
      const depicted = element('depicted').value.split('\n').map(value => value.trim()).filter(Boolean).map(line => {
        const [character_id, region = '', role = ''] = line.split('|').map(value => value.trim());
        return { character_id, region, role };
      });
      Object.assign(body, { file: element('asset').value, depicted, variant: element('variant').value.trim(),
        source: element('source').value.trim(), reference: element('reference').checked });
    }
    busy = true; availabilityChanged();
    let committed = false;
    try {
      await write('character_save', body, binding); committed = true;
      const fresh = (await read('characters', {}, binding)).data;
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
    for (const id of ['character', 'depicted', 'variant', 'source', 'reference', 'enabled']) {
      element(id)?.addEventListener(['reference', 'enabled', 'character'].includes(id) ? 'change' : 'input', () => {
        if (busy || pending) return;
        dirty = true; message('有未保存的角色关联'); availabilityChanged();
      });
    }
    doc.addEventListener?.('bilistream:notify-page-change', event => { if (event.detail?.page !== 'assistants/characters') clearPreview(); });
  }
  return { wire, availabilityChanged, refresh, save };
}
