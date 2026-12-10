import { sharedRead, sharedBinding, sameSharedBinding, sharedOutcomeUnknown } from './notify-shared.js';
import { setHidden, setText } from './notify-llm-card-elements.js';
import { publishNotifyScope } from './notify-scope-status.js';

export function bindAdministratorEditor({ state, writerAllows, writeShared, errorMessage, acceptIndependentRevision, advanceOtherVersions, reloadPanel }) {
function administratorElement(id) {
  return document.getElementById(`notify-learning-admin-${id}`);
}

function administratorScopeValue(scope) {
  return scope?.platform === 'qq' ? `qq:${scope.local_id}:${scope.binding}` : scope?.platform === 'bilibili' ? `bilibili:${scope.room_id}:${scope.binding}` : '';
}

function selectedAdministratorScope() {
  return (state.administrators.view?.scopes || []).find(scope => scope.available !== false && /^[a-f0-9]{64}$/.test(scope.binding) && administratorScopeValue(scope) === administratorElement('scope')?.value);
}

function administratorCandidates(scope) {
  if (scope?.platform !== 'qq') return [];
  const now = Math.floor(Date.now() / 1000);
  return (state.administrators.view?.candidates || []).filter(candidate => candidate && /^ac_[a-f0-9]{64}$/.test(candidate.id) && candidate.scope_binding === scope.binding && Number.isSafeInteger(candidate.observed_at) && Number.isSafeInteger(candidate.expires_at) && candidate.observed_at > 0 && candidate.expires_at > candidate.observed_at && candidate.expires_at > now);
}

function administratorCandidateLabel(candidate) {
  const time = new Date(candidate.observed_at * 1000).toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false });
  return `${candidate.label || '最近发言成员'} · ${time} · #${candidate.id.slice(-6)}`;
}

function paintAdministrators() {
  if (!administratorElement('panel')) return;
  const admin = state.administrators;
  const loaded = admin.view;
  const blocked = state.busy || admin.busy || !state.writer.writable || !sameSharedBinding(loaded,state.view) || !Number.isSafeInteger(loaded?.revision) || Boolean(admin.pending) || admin.conflict || admin.stale;
  const list = administratorElement('list');
  const grants = loaded?.grants || [];
  const signature = JSON.stringify([grants, blocked]);
  if (list && list.dataset.signature !== signature) {
    list.dataset.signature = signature;
    list.replaceChildren(...grants.map(grant => {
      const row = document.createElement('li');
      const content = document.createElement('div');
      const name = document.createElement('strong');name.textContent = grant.label || '未填写备注名';
      const scope = document.createElement('small');scope.textContent = grant.resolved && grant.scope ? grant.scope.label : '原授权范围已不可识别';
      const status = document.createElement('span');status.textContent = !grant.resolved ? '历史授权，可直接撤销' : grant.scope?.available === false ? '当前不在可授权范围，可撤销原授权' : '已授权';
      content.append(name, scope, status);
      const revoke = document.createElement('button');revoke.type = 'button';revoke.className = 'btn-ghost btn-danger compact-btn';revoke.textContent = '撤销';revoke.disabled = blocked;
      revoke.setAttribute('aria-label', `撤销「${name.textContent}」在${scope.textContent}的授权`);
      revoke.addEventListener('click', () => revokeAdministrator(grant));
      row.append(content, revoke);return row;
    }));
  }
  setText(administratorElement('count'), loaded ? `· ${grants.length} 项授权` : '');
  setHidden(administratorElement('empty'), Boolean(grants.length));
  setText(administratorElement('empty'), loaded ? '尚未添加管理员。' : admin.busy ? '正在读取授权…' : '展开后读取当前授权，也可点击「重新读取授权」。');
  const implicit = administratorElement('implicit');
  setHidden(implicit, !loaded?.implicit_broadcaster);
  setText(implicit, loaded?.implicit_broadcaster ? '直播间主播拥有本房间的管理权限，无需重复添加；列表中的撤销仅移除额外授权。' : '');
  const scope = administratorElement('scope');
  const scopes = (loaded?.scopes || []).filter(item => item.available !== false && /^[a-f0-9]{64}$/.test(item.binding));
  if (scope) {
    const selected = scope.value;
    const choices = [['', '请选择 QQ 群或 B站直播间'], ...scopes.map(item => [administratorScopeValue(item), item.label])];
    if (selected && !choices.some(([value]) => value === selected)) choices.push([selected, '原选择已失效，请重新选择']);
    const nextSignature = JSON.stringify(choices);
    if (scope.dataset.options !== nextSignature) {
      scope.replaceChildren(...choices.map(([value, label]) => {
        const option = document.createElement('option');option.value = value;option.textContent = label;
        option.disabled = Boolean(value) && !scopes.some(item => administratorScopeValue(item) === value);return option;
      }));
      scope.dataset.options = nextSignature;scope.value = selected || '';
    }
  }
  const selected = selectedAdministratorScope();
  const manual = administratorElement('manual');
  const manualMode = selected?.platform === 'bilibili' || Boolean(manual?.open);
  const candidates = administratorCandidates(selected);
  const candidate = administratorElement('candidate');
  setHidden(administratorElement('candidate-field'), selected?.platform !== 'qq' || manualMode);
  setHidden(administratorElement('candidate-help'), selected?.platform !== 'qq' || manualMode);
  if (candidate) {
    const choices = [['', candidates.length ? '请选择要授权的成员' : '尚未收到本群的发言'], ...candidates.map(item => [item.id, administratorCandidateLabel(item)])];
    const nextSignature = JSON.stringify(choices);
    if (candidate.dataset.options !== nextSignature) {
      const previous = candidate.value;
      candidate.replaceChildren(...choices.map(([value, label]) => {
        const option = document.createElement('option');option.value = value;option.textContent = label;return option;
      }));
      candidate.dataset.options = nextSignature;
      candidate.value = candidates.some(item => item.id === previous) ? previous : '';
    }
    candidate.disabled = blocked || selected?.platform !== 'qq' || manualMode;
  }
  setText(administratorElement('candidate-help'), candidates.length ? '让要授权的人 @机器人发送消息后立即重新读取，按刚才的发言时间和成员尾码选择。昵称只用于展示；确认成员后再添加，发消息不会自动获得权限。' : '让要授权的人在这个群 @机器人发送一条消息，然后点击「重新读取授权」。发消息不会自动获得权限。');
  setHidden(manual, !selected);
  if (manual && selected?.platform === 'bilibili') manual.open = true;
  const manualSummary = manual?.querySelector('summary');
  setText(manualSummary, selected?.platform === 'bilibili' ? '填写 B站账号 UID' : '手动填写平台标识（高级）');
  const actor = administratorElement('actor');
  setText(administratorElement('actor-title'), selected?.platform === 'qq' ? '群成员 member_openid' : selected?.platform === 'bilibili' ? 'B站账号 UID' : '平台账号标识');
  if (actor) {actor.inputMode = selected?.platform === 'bilibili' ? 'numeric' : 'text';actor.placeholder = selected?.platform === 'qq' ? '填写本群消息中的 member_openid' : selected?.platform === 'bilibili' ? '填写数字 UID' : '先选择授权范围';}
  const help = selected?.platform === 'qq' ? manualMode ? '仅在已知本群 member_openid 时使用手动填写。不是 QQ 号、昵称或私聊 openid；标识只提交，不回填。收起此项可改用最近发言成员。' : '选择本群最近发言成员即可，无需获取或填写 QQ 标识；授权只对这个群有效。'
    : selected?.platform === 'bilibili' ? '填写 B站个人主页中的数字 UID，不是昵称或直播间号。此授权仅作用于所选直播间。'
      : scope?.value ? '原先选择的授权范围已不可用，请明确选择新的群或直播间。填写内容已保留。' : '先选择授权范围；QQ 群与 B站直播间使用不同的账号标识。';
  setText(administratorElement('help'), !state.writer.writable ? `${help} ${state.writer.text}` : help);
  for (const id of ['scope', 'actor', 'label']) {const control=administratorElement(id);if(control)control.disabled=blocked;}
  const save = administratorElement('save');if(save)save.disabled=blocked || !selected;
  const remove = administratorElement('remove');if(remove)remove.disabled=blocked || !selected || !manualMode;
  const reload=administratorElement('reload');if(reload)reload.disabled=admin.busy;
  setText(administratorElement('save'), admin.writing ? '正在保存…' : '添加管理员');
  setText(administratorElement('message'), admin.message);
  publishNotifyScope({id:'trusted-administrators',label:'可信管理员',target:'notify-learning-admin-panel',state:admin.pending?'pending':admin.writing?'saving':admin.conflict?'conflict':loaded?'clean':'unloaded',detail:admin.pending?'请重新读取授权列表并核对结果，不会重复提交。':admin.conflict?'授权或范围已变化，请重新读取后操作。':''});
}

async function readAdministrators({ afterWrite = false } = {}) {
  const admin = state.administrators;
  if (admin.busy) return;
  const changed = admin.pending && !sameSharedBinding(admin.pending.binding,state.view);
  if (changed && !window.confirm('保存节点已变化。读取当前节点的权威授权并结束原操作核对？填写内容保留，不会重复提交。')) return;
  admin.busy = true;paintAdministrators();
  try{
    const result = await sharedRead('administrators', {}, changed ? null : admin.pending?.binding ?? null);
    const view = result?.data;
    if (!view || !Array.isArray(view.scopes) || !Array.isArray(view.grants) || !Array.isArray(view.candidates) || view.revision !== null && !Number.isSafeInteger(view.revision)) throw new Error('授权列表返回不完整，请重新读取。');
    if (admin.pending && !changed && (!sameSharedBinding(view, admin.pending.binding) || !Number.isSafeInteger(view.revision) || view.revision < admin.pending.revision)) throw new Error('读取来源或版本尚未覆盖本次操作，请稍后重新读取。');
    const pending = admin.pending;
    admin.view = view;admin.conflict = false;admin.stale = false;admin.pending = null;
    admin.message = afterWrite ? '授权已保存，列表已更新。' : pending ? '已重新读取当前授权，请核对本次操作结果后再操作。' : '已重新读取授权列表。';
  }catch(error){admin.stale=true;admin.message=`${afterWrite?'授权已保存，':''}读取未完成：${errorMessage(error)}`;}
  finally{admin.busy=false;paintAdministrators();}
}

async function changeAdministrator(method, body) {
  const admin = state.administrators;
  if (state.busy || admin.busy || admin.pending || admin.conflict || admin.stale || !Number.isSafeInteger(admin.view?.revision) || !writerAllows(administratorElement('message'))) return;
  const revision = admin.view.revision;
  const binding = sharedBinding(admin.view);
  admin.busy=true;admin.writing=true;admin.message='正在保存授权…';paintAdministrators();
  let saved = false;
  try{
    const result=await writeShared(method==='PUT'?'administrator_save':'administrator_delete',{...body,expected_revision:revision},binding);
    const nextRevision=result?.data?.revision;
    if(!Number.isSafeInteger(nextRevision))throw new Error('保存结果未返回版本，请重新读取授权并核对。');
    acceptIndependentRevision(revision,nextRevision,binding);
    advanceOtherVersions({revision,binding},{revision:nextRevision,binding},'administrators');
    admin.pending={revision:nextRevision,binding};saved=true;
    if(method==='PUT'){const actor=administratorElement('actor');if(actor)actor.value='';const candidate=administratorElement('candidate');if(candidate)candidate.value='';const label=administratorElement('label');if(label&&label.value===admin.autoLabel)label.value='';admin.autoLabel=null;}
  }catch(error){
    if(sharedOutcomeUnknown(error))admin.pending={revision,binding};
    else if(error.status===409)admin.conflict=true;
    admin.message=admin.pending?'授权操作结果待确认，请重新读取列表并核对；不会重复提交。':admin.conflict?'授权或范围已变化，填写内容已保留。请重新读取后操作。':errorMessage(error);
  }finally{admin.busy=false;admin.writing=false;paintAdministrators();}
  if(saved){
    try{await reloadPanel();}catch{admin.message='授权已保存，共用设置读取未完成；原草稿已保留。';}
    await readAdministrators({afterWrite:true});
  }
}

async function saveAdministrator(remove) {
  const admin=state.administrators;
  if(state.busy||admin.busy||admin.pending||admin.conflict||admin.stale||!writerAllows(administratorElement('message')))return;
  const selected=selectedAdministratorScope();
  const manualMode=selected?.platform==='bilibili'||Boolean(administratorElement('manual')?.open);
  const candidate=administratorCandidates(selected).find(item=>item.id===administratorElement('candidate')?.value);
  let actor=String(administratorElement('actor')?.value||'').trim();
  const label=String(administratorElement('label')?.value||'').trim();
  let problem='';
  let problemField=selected?manualMode?'actor':'candidate':'scope';
  if(!selected)problem='请选择当前有效的 QQ 群或 B站直播间。';
  else if(selected.platform==='qq'&&!manualMode&&!candidate)problem='请选择本群最近发言成员；尚未看到时，让对方 @机器人发消息后重新读取。';
  else if(remove&&!manualMode)problem='通常直接在授权列表中撤销；按账号撤销时，请先展开手动填写。';
  else if(selected.platform==='qq'&&manualMode&&!/^[A-Za-z0-9]{1,128}$/.test(actor))problem='请填写本群消息中的 member_openid（字母和数字），不是 QQ 号或昵称。';
  else if(selected.platform==='bilibili'&&(!/^\d{1,20}$/.test(actor)||BigInt(actor)===0n||BigInt(actor)>18446744073709551615n))problem='请填写有效的 B站数字 UID。';
  else if(!remove){
    problemField='label';
    if(!label)problem='请填写备注名，便于在授权列表中辨认这位管理员。';
    else if(Array.from(label).length>64)problem='备注名最多 64 个字。';
    else if(/[\u0000-\u001f\u007f-\u009f]/.test(label))problem='备注名不能包含换行或控制字符。';
  }
  if(problem){admin.message=problem;paintAdministrators();administratorElement(problemField)?.focus?.();return;}
  if(selected.platform==='bilibili')actor=BigInt(actor).toString();
  if(selected.platform==='qq'&&!manualMode&&!globalThis.window?.confirm?.(`确认授权「${administratorCandidateLabel(candidate)}」在「${selected.label}」的管理权限？备注为「${label}」，仅对这个群有效。`))return;
  if(remove&&!globalThis.window?.confirm?.(`撤销填写账号在「${selected.label}」的额外管理授权？`))return;
  const identity=selected.platform==='qq'&&!manualMode?{candidate_id:candidate.id}:{actor};
  await changeAdministrator('PUT',{platform:selected.platform,local_id:selected.local_id??null,room_id:selected.room_id??null,expected_binding:selected.binding,...identity,label,remove});
}

async function revokeAdministrator(grant) {
  const admin=state.administrators;
  if(state.busy||admin.busy||admin.pending||admin.conflict||admin.stale||!writerAllows(administratorElement('message')))return;
  if(!admin.view?.grants.some(current=>current.id===grant.id))return;
  const scope=grant.resolved&&grant.scope?grant.scope.label:'原授权范围（当前无法识别）';
  if(!globalThis.window?.confirm?.(`撤销「${grant.label||'未填写备注名'}」在${scope}的额外管理授权？`))return;
  await changeAdministrator('DELETE',{id:grant.id});
}


function wire() {
  document.getElementById('notify-learning-admin-save')?.addEventListener('click',()=>saveAdministrator(false));
  document.getElementById('notify-learning-admin-remove')?.addEventListener('click',()=>saveAdministrator(true));
  administratorElement('reload')?.addEventListener('click',()=>readAdministrators());
  administratorElement('panel')?.addEventListener('toggle',()=>{if(administratorElement('panel')?.open&&!state.administrators.view)return readAdministrators();});
  administratorElement('scope')?.addEventListener('change',()=>{
    state.administrators.message='';
    const candidate=administratorElement('candidate');if(candidate)candidate.value='';
    const label=administratorElement('label');if(label&&label.value===state.administrators.autoLabel)label.value='';state.administrators.autoLabel=null;
    const manual=administratorElement('manual');if(manual)manual.open=selectedAdministratorScope()?.platform==='bilibili';
    paintAdministrators();
  });
  administratorElement('manual')?.addEventListener('toggle',()=>{const candidate=administratorElement('candidate');if(candidate)candidate.value='';state.administrators.message='';paintAdministrators();});
  administratorElement('candidate')?.addEventListener('change',()=>{
    const candidate=administratorCandidates(selectedAdministratorScope()).find(item=>item.id===administratorElement('candidate')?.value);
    const label=administratorElement('label');
    if(candidate&&label&&(!label.value.trim()||label.value===state.administrators.autoLabel)){label.value=candidate.label||'最近发言成员';state.administrators.autoLabel=label.value;}
    state.administrators.message='';paintAdministrators();
  });
  for(const id of ['actor','label'])administratorElement(id)?.addEventListener('input',()=>{if(id==='label')state.administrators.autoLabel=null;if(!state.administrators.busy&&!state.administrators.pending){state.administrators.message='';setText(administratorElement('message'),'');}});
}

  return { paintAdministrators, readAdministrators, wire };
}
