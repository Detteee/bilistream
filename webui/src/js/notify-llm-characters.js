import { getJson, jsonRequest } from './api.js';
import { publishNotifyScope } from './notify-scope-status.js';

const PATH='/api/notify/llm/learning/characters';
export function createCharacterEditor({doc=document,getView,canWrite,writeHint}) {
  const element=id=>doc.getElementById(`notify-character-${id}`);
  let data=null;let dirty=false;let busy=false;let pending=false;let conflict=false;
  const selection={type:'persona',persona:'',asset:''};
  const message=text=>{if(element('message'))element('message').textContent=text;};
  const choices=(select,rows)=>{if(!select)return;const held=select.value;select.replaceChildren(...rows.map(([value,text])=>{const option=doc.createElement('option');option.value=value;option.textContent=text;return option;}));select.value=rows.some(([value])=>value===held)?held:rows[0]?.[0]||'';};
  const selected=()=>data?.associations?.find(row=>element('type').value==='persona'
    ? row.association.type==='persona'&&row.association.persona_id===element('persona').value
    : row.association.type==='asset'&&row.file===element('asset').value);
  function availabilityChanged(){
    for(const id of ['type','persona','asset'])if(element(id))element(id).disabled=busy||pending;
    for(const id of ['character','depicted','variant','source','reference','enabled','save'])if(element(id))element(id).disabled=busy||pending||!canWrite();
    if(element('access'))element('access').textContent=canWrite()?'确认素材描绘的角色；表情台词与动作不改变机器人身份。':writeHint();
    publishNotifyScope({id:'characters',label:'角色关联',target:'notify-character-panel',state:pending?'pending':conflict?'conflict':dirty?'dirty':data?'clean':'unloaded',detail:pending?'请重新读取角色关联并核对结果。':conflict?'原关联草稿保留，请重新读取比较。':''},doc);
  }
  function loadSelection(){
    if(dirty)return;
    for(const id of Object.keys(selection))selection[id]=element(id).value;
    const row=selected();const association=row?.association;
    if(element('type').value==='persona')element('character').value=association?.character_id || data?.identity || data?.cards?.[0]?.id || '';
    else {
      if(element('preview')){element('preview').src=`/api/notify/llm/stickers/${encodeURIComponent(element('asset').value)}`;element('preview').hidden=!element('asset').value;}
      element('depicted').value=(association?.depicted || []).map(row=>`${row.character_id} | ${row.region} | ${row.role}`).join('\n');
      element('variant').value=association?.variant || '';element('source').value=association?.source || '';
      element('reference').checked=association?.reference===true;
    }
    element('enabled').checked=row?row.entry.value.status==='user_confirmed':true;
    if(element('persona-fields'))element('persona-fields').hidden=element('type').value!=='persona';
    if(element('asset-fields'))element('asset-fields').hidden=element('type').value!=='asset';
  }
  async function refresh(){
    if(busy)return;
    if(dirty&&!window.confirm('放弃未保存的角色关联草稿并重读？'))return;
    busy=true;availabilityChanged();
    try{const response=await getJson(PATH);if(!response.success)throw new Error(response.message);data=response.data;dirty=false;conflict=false;pending=data.publication==='pending';
      choices(element('character'),data.cards.map(card=>[card.id,card.name]));
      const personas=getView()?.personas;
      choices(element('persona'),[['builtin',personas?.builtin?.name || '内置人格'],...(personas?.cards||[]).map(card=>[card.id,card.name])]);
      choices(element('asset'),(data.assets||[]).map(asset=>[asset.file,asset.name]));
      if(element('catalog'))element('catalog').textContent=data.cards.map(card=>`${card.name} (${card.id}) · ${card.aliases.join(' / ')} · ${card.description}\n来源：${card.source} · ${card.version}`).join('\n\n');
      loadSelection();message(pending?'角色关联已保存，仍待发布。请稍后重新读取；不会重复提交。':'已读取当前角色关联');
    }catch(error){message(error.message);}finally{busy=false;availabilityChanged();}
  }
  async function save(){
    if(busy||pending||!canWrite()||!data)return;
    const operation_id=crypto.randomUUID();const row=selected();
    const body={type:element('type').value,expected_revision:row?.entry.revision || 0,operation_id,enabled:element('enabled').checked};
    if(body.type==='persona')Object.assign(body,{persona_id:element('persona').value,character_id:element('character').value});
    else {
      const depicted=element('depicted').value.split('\n').map(value=>value.trim()).filter(Boolean).map(line=>{const [character_id,region='',role='']=line.split('|').map(value=>value.trim());return {character_id,region,role};});
      Object.assign(body,{file:element('asset').value,depicted,variant:element('variant').value.trim(),source:element('source').value.trim(),reference:element('reference').checked});
    }
    busy=true;availabilityChanged();
    try{const response=await jsonRequest('PUT',PATH,body,{replayAfterLogin:false});if(!response.success)throw new Error(response.message);dirty=false;
      const fresh=await getJson(PATH);if(!fresh.success)throw new Error(fresh.message);data=fresh.data;conflict=false;pending=data.publication==='pending';loadSelection();message(pending?'角色关联已保存，仍待发布。请稍后重新读取；不会重复提交。':'角色关联已保存，最近变更可查看来源与撤销');}
    catch(error){pending=error?.body?.data?.outcome==='committed'||!error.status;conflict=error.status===409;message(error.status===409?'角色关联已更新，草稿保留，请重新读取比较。':pending?'结果待核对，请重新读取后再操作。':error.message);}
    finally{busy=false;availabilityChanged();}
  }
  function wire(){
    if(element('asset-fields')&&!element('preview')){const image=doc.createElement('img');image.id='notify-character-preview';image.alt='当前选中的图库素材';image.className='notify-character-preview';image.hidden=true;element('asset-fields').prepend(image);}
    element('refresh')?.addEventListener('click',refresh);element('save')?.addEventListener('click',save);
    element('panel')?.addEventListener('toggle',()=>{if(element('panel').open&&!data)refresh();});
    for(const id of ['type','persona','asset'])element(id)?.addEventListener('change',()=>{if(dirty&&!window.confirm('切换对象会放弃当前角色关联草稿，继续？')){element(id).value=selection[id];return;}dirty=false;conflict=false;loadSelection();availabilityChanged();});
    for(const id of ['character','depicted','variant','source','reference','enabled'])element(id)?.addEventListener(id==='reference'||id==='enabled'||id==='character'?'change':'input',()=>{dirty=true;message('有未保存的角色关联');availabilityChanged();});
  }
  return {wire,availabilityChanged};
}
