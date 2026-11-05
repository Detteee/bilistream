import { getJson, jsonRequest } from './api.js';
import { isViewActive } from './state.js';
import { createBiliDraft, accountLine, lengthLine, nodeLine, sourceRows, deliveryLine, assistantLine } from './notify-bili-state.js';

const PATH = '/api/danmaku-bot';
const $ = id => document.getElementById(`notify-bili-${id}`);
const draft = createBiliDraft();
let status = null;
let documents = null;
let memory = null;
let busy = false;
let refreshing = false;
let attempt = null;
let sequence = 0;
let pollTimer = null;
let polling = false;
let initialized = false;

function visible() { return isViewActive('notify') && !document.hidden && Boolean($('panel')?.open); }
function message(text, failed = false) {
  $('message').textContent = text;
  $('message').classList.toggle('is-invalid', failed);
}
function setBusy(value) {
  busy = value;
  for (const button of $('panel').querySelectorAll('button[data-bili-action]')) button.disabled = value;
  if (!value) paint();
}
async function request(method, path, body) {
  const result = await jsonRequest(method, `${PATH}${path}`, body, { replayAfterLogin: false });
  if (!result?.success) throw new Error(result?.message || '操作未完成');
  return result.data;
}
async function action(fn) {
  if (busy) return;
  setBusy(true);
  try { await fn(); }
  catch (error) { message(error.status === 409 ? `${error.message}；当前草稿已保留。` : error.message, true); }
  finally { setBusy(false); }
}

function paintSources() {
  const selected = draft.value?.knowledge_docs || {};
  const list = $('sources');
  const rows = sourceRows(documents, selected);
  if (!rows.length) {
    list.replaceChildren();
    const empty = document.createElement('p');
    empty.className = 'settings-help-text';
    empty.textContent = documents ? '知识库暂无文件。请在共用“知识与梗”中导入文件，再选择允许本直播间使用的来源。' : '展开后读取共用知识库。';
    list.append(empty);
    return;
  }
  // Rebuild only when rows actually change; status polls retain focused selects.
  const signature = JSON.stringify(rows);
  if (list.dataset.signature === signature) return;
  list.dataset.signature = signature;
  const nodes = rows.map(row => {
    const label = document.createElement('label'); label.className = 'notify-bili-source';
    const title = document.createElement('span'); title.textContent = row.title;
    const select = document.createElement('select');
    select.setAttribute('aria-label', `${row.title} · 直播间使用方式`);
    for (const [value,text] of [['off','不使用'],['search','相关时检索'],['always','优先参考']]) {
      const option = document.createElement('option'); option.value = value; option.textContent = text; select.append(option);
    }
    select.value = row.eligible ? row.reply : 'off';
    select.disabled = !row.eligible;
    if (!row.eligible) title.textContent += '（仅限原 QQ 群）';
    select.addEventListener('change', () => {
      const grants = draft.value.knowledge_docs;
      if (select.value === 'off') delete grants[row.id];
      else grants[row.id] = { reply: select.value, caption: row.caption };
      draft.edit({ knowledge_docs: grants });
      list.dataset.signature = JSON.stringify(sourceRows(documents,grants));
      paintDirty();
    });
    label.append(title,select); return label;
  });
  list.replaceChildren(...nodes);
}
function paintDirty() {
  $('save').disabled = busy || !status?.account?.writer_local || !status?.account?.sync_ready || !draft.dirty;
  $('draft').textContent = draft.dirty ? '有未保存的直播间设置' : '直播间设置已保存';
}
function paint() {
  if (!status) return;
  const account = status.account || {};
  const line = accountLine(account);
  $('identity').textContent = line.name;
  $('health').textContent = line.state;
  $('effective').textContent = line.effective;
  $('room').textContent = account.room_id > 0 ? `直播间 ${account.room_id} · 主账号 UID ${account.broadcaster_uid || '待确认'}` : '主账号直播间尚未配置';
  $('nodes').textContent = `通知与指令：${nodeLine(status.mechanical_node)} · 聊天：${nodeLine(status.ai_owner)}`;
  $('length').textContent = lengthLine(status.transport?.length);
  $('delivery').textContent = deliveryLine(status.transport?.last_send);
  $('sync').textContent = account.sync_ready ? '账号与设置同步就绪' : '等待节点升级或同步完成';
  $('assistant').textContent = assistantLine(status.assistant,status.policy);
  const policy = draft.value;
  if (policy) {
    $('enabled').checked = policy.enabled;
    $('talk').value = policy.talk;
    $('talk-value').value = policy.talk;
    $('episodic').checked = policy.episodic;
    $('members').checked = policy.members;
    $('task-limit-enabled').checked = policy.task_limit != null;
    $('task-limit').value = policy.task_limit ?? 60;
    $('judge-limit-enabled').checked = policy.judge_limit != null;
    $('judge-limit').value = policy.judge_limit ?? 60;
  }
  for (const id of ['bind','check','unbind']) $(id).disabled = busy || !account.writer_local || !account.sync_ready || (id !== 'bind' && !account.configured);
  if (account.takeover_ready === false) $('bind').disabled = true;
  $('commit').disabled = busy || attempt?.state !== 'ready';
  $('memory-clear').disabled = busy || !status.assistant?.holder_ready;
  paintDirty();
}

export async function refreshBili() {
  if (!visible() || refreshing || busy) return;
  schedulePoll();
  refreshing = true;
  try {
    const response = await getJson(PATH);
    if (!response.success) throw new Error(response.message || '读取直播间助手失败');
    if (!visible()) return;
    status = response.data; draft.receive(status); paint();
    if (documents === null) {
      const response = await getJson(`${PATH}/sources`);
      if (visible() && response.success) { documents = response.data.documents; paintSources(); }
    }
  } catch (error) { if (visible()) message(error.message,true); }
  finally { refreshing = false; }
}

function stopPoll() { if (pollTimer) clearTimeout(pollTimer); pollTimer = null; }
function schedulePoll() {
  stopPoll();
  if (!visible() || polling || !attempt || attempt.state !== 'waiting') return;
  pollTimer = setTimeout(pollLogin,2000);
}
async function pollLogin() {
  if (!visible() || polling || !attempt || attempt.state !== 'waiting') return;
  const current = sequence;
  const id = attempt.id;
  polling = true;
  try {
    const result = await request('POST','/account/login/poll',{attempt_id:id});
    if (sequence !== current || attempt?.id !== id) return;
    attempt.state = result.state;
    if (result.state === 'ready') {
      $('login-state').textContent = `将使用 ${result.identity.name || '此账号'}（UID ${result.identity.uid}）在主账号直播间收发弹幕。`;
      $('commit').disabled = false;
      $('commit').focus();
    } else if (result.state === 'expired') {
      $('login-state').textContent = '二维码已过期，请重新扫码。';
    }
  } catch (error) { if (sequence === current) $('login-state').textContent = error.message; }
  finally { polling = false; if (sequence === current) schedulePoll(); }
}
async function cancelAttempt() {
  const previous = attempt;
  sequence += 1; stopPoll(); attempt = null;
  $('login').hidden = true; $('qr').removeAttribute('src');
  if (previous) await request('POST','/account/login/cancel',{attempt_id:previous.id});
}


async function loadMemory() {
  const response=await getJson(`${PATH}/memory`);
  if (!response.success) throw new Error(response.message || '记忆读取未完成');
  memory=response.data;
  const episodes=memory.episodes || [];
  const members=memory.members || [];
  $('memory-summary').textContent=`直播间里的事 ${episodes.length} 条 · 观众备注 ${members.length} 条`;
  const rows=[...episodes.map(row=>row.text),...members.map(row=>`${row.label || '观众'}：${row.facts}`)];
  $('memory-list').replaceChildren(...rows.map(text=>{const li=document.createElement('li');li.textContent=text;return li;}));
  if(!rows.length)$('memory-summary').textContent='本直播间还没有长期记忆。';
}

export function initBili() {
  if (initialized || !$('panel')) return;
  initialized = true;
  $('panel').addEventListener('toggle',()=>{ if (visible()) { refreshBili(); schedulePoll(); } else stopPoll(); });
  document.addEventListener('visibilitychange',()=>{ if (visible()) { refreshBili(); schedulePoll(); } else stopPoll(); });
  setInterval(()=>{ if (visible()) refreshBili(); },15000);
  $('memory-panel').addEventListener('toggle',()=>{if ($('memory-panel').open && visible()) action(loadMemory);});
  $('memory-refresh').addEventListener('click',()=>action(loadMemory));
  $('memory-clear').addEventListener('click',()=>action(async()=>{
    if (!memory) await loadMemory();
    if (!window.confirm('清空本直播间的长期记忆？直播间里的事与观众备注都会删除。')) return;
    await request('DELETE','/memory',{expected_revision:memory.revision});
    await loadMemory();message('本直播间的长期记忆已清空');
  }));
  $('refresh').addEventListener('click',()=>refreshBili());
  for (const id of ['enabled','episodic','members']) $(id).addEventListener('change',()=>{draft.edit({[id]:$(id).checked});paintDirty();});
  for (const id of ['talk','talk-value']) $(id).addEventListener('input',()=>{
    const number = Math.max(0,Math.min(100,Number($(id).value)||0));
    $('talk').value=number; $('talk-value').value=number; draft.edit({talk:number});paintDirty();
  });
  for (const kind of ['task','judge']) {
    for (const suffix of ['limit','limit-enabled']) $(`${kind}-${suffix}`).addEventListener('change',()=>{
      const value = $(`${kind}-limit-enabled`).checked ? Math.max(1,Math.min(1200,Number($(`${kind}-limit`).value)||60)) : null;
      draft.edit({[`${kind}_limit`]:value}); paintDirty();
    });
  }
  $('save').addEventListener('click',()=>action(async()=>{
    const data=await request('PUT','',draft.payload()); status=data;draft.replace(data);paintSources();message('直播间设置已保存');
  }));
  $('reload').addEventListener('click',()=>action(async()=>{
    const response=await getJson(PATH); if (!response.success) throw new Error(response.message);
    status=response.data;draft.replace(status);paintSources();message('已读取最新设置');
  }));
  $('bind').addEventListener('click',()=>action(async()=>{
    await cancelAttempt();
    const current=++sequence;
    const base=status.account.revision;
    const data=await request('POST','/account/login',{expected_revision:base});
    if (sequence!==current) return;
    attempt={id:data.attempt_id,state:'waiting',base};
    $('login').hidden=false; $('qr').src=data.qr_image;
    $('login-state').textContent='使用专用机器人账号扫描二维码，确认后再绑定。';
    schedulePoll(); message('二维码已生成');
  }));
  $('cancel').addEventListener('click',()=>action(cancelAttempt));
  $('commit').addEventListener('click',()=>action(async()=>{
    if (attempt?.state!=='ready') return;
    const data=await request('POST','/account/login/commit',{attempt_id:attempt.id,expected_revision:attempt.base});
    sequence+=1;stopPoll();attempt=null;$('login').hidden=true;$('qr').removeAttribute('src');
    status=data;draft.receive(data);message('专用账号已绑定，主账号直播设置保持原样');
  }));
  $('check').addEventListener('click',()=>action(async()=>{
    const data=await request('POST','/account/check',{expected_revision:status.account.revision});
    message(data.state==='unavailable'?'暂时无法确认登录状态，稍后再检查':'账号检查完成');
    const response=await getJson(PATH);if(response.success){status=response.data;draft.receive(status);}
  }));
  $('unbind').addEventListener('click',()=>action(async()=>{
    const data=await request('DELETE','/account',{expected_revision:status.account.revision});
    await cancelAttempt(); status=data;draft.receive(data);message('已解绑，主账号继续发送通知与指令，聊天回复暂停');
  }));
  $('preview').addEventListener('click',()=>action(async()=>{
    const data=await request('POST','/preview',{text:$('preview-input').value});
    const lines=['知识参考',...(data.hits||[]),'相关记忆',...(data.memory||[])];
    if (data.rendered?.length) lines.push('弹幕输出预览',...data.rendered);
    $('preview-output').textContent=lines.join('\n') || '没有命中已授权的知识或记忆。';
    message('已按保存的直播间设置预览；没有调用模型或发送弹幕');
  }));
}
