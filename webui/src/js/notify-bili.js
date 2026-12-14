import { getJson, jsonRequest } from './api.js';
import { isViewActive } from './state.js';
import { formatUtc8 } from './notify-state.js';
import { nodeManagementUrl } from './notify-management.js';
import { publishNotifyScope } from './notify-scope-status.js';
import { openLearned } from './notify-learned.js';
import { referencePreviewText, validReferencePreview } from './notify-reference-preview.js';
import {
  createBiliDraft, accountLine, lengthLine, nodeLine, sourceRows, deliveryLine, deliveryDetails, deliveryScope,
  assistantLine, biliManagementView, policySummary, liveViewLine, policyMode, modeLabel, policyAccountError, memoryLinkLine, biliMemoryRows, biliMemoryPage, biliMemoryScope,
} from './notify-bili-state.js';

const PATH = '/api/danmaku-bot';

export function createBiliController({
  doc = document, read = getJson, write = jsonRequest, config = () => window.configData,
  confirm = text => window.confirm(text), active = () => isViewActive('notify'),
  timers = globalThis,
} = {}) {
  const $ = id => doc.getElementById(`notify-bili-${id}`);
  const draft = createBiliDraft();
  const sourceControls = new Map();
  const nameDrafts = new Map();
  const sourceNotice = doc.createElement('p');
  let status = null;
  let documents = null;
  let sourceError = '';
  let sourcesLoading = false;
  let memory = null;
  let memoryBinding = null;
  let memoryPending = false;
  let memoryError = '';
  let memoryPage = 0;
  let memorySelection = null;
  let memoryRead = 0;
  let nameEditor = null;
  let memoryRecovery = null;
  let busy = false;
  let refreshing = null;
  let refreshSourcesRequested = false;
  let attempt = null;
  let sequence = 0;
  let pollTimer = null;
  let polling = false;
  let interval = null;
  let initialized = false;
  let policyError = '';
  let preview = null;

  const visible = () => active() && !doc.hidden && Boolean($('panel')?.open)
    && !$('panel')?.closest?.('[data-notify-hidden="true"]');
  const onOverview = () => active() && !doc.hidden && doc.getElementById('notify-settings')?.dataset.notifyPage === 'overview';
  const management = () => biliManagementView(status, config());
  const savedMemoryBinding = () => JSON.stringify([status?.account?.room_id, status?.policy?.memory_link, status?.memory_link?.generation]);
  const staleMemory = () => memory && memoryBinding !== savedMemoryBinding();
  const text = (id, value) => { if ($(id)) $(id).textContent = value; };
  function message(value, failed = false) {
    text('message', value);
    $('message')?.classList.toggle('is-invalid', failed);
  }
  function policyMessage(value) {
    policyError = value;
    text('policy-error', value);
    if ($('policy-error')) $('policy-error').hidden = !value;
  }
  function paintPreview() {
    if (!preview) return;
    const { request, data } = preview;
    const changed = $('preview-input')?.value !== request.text;
    const lines = [
      `预览请求：${request.text || '未填写问题'}`,
      `请求时房间：${request.room || '未读取'} · 返回房间：${data.room_id || '未回传'}`,
      '按已保存的直播间设置读取；没有调用模型或发送弹幕。',
      ...(preview.failed ? ['重新读取失败，以下保留上次成功预览。'] : []),
      ...(changed ? ['输入已修改，以下仍是上次请求的结果。'] : []),
      referencePreviewText(data.preview,data.sources),
    ];
    if (Array.isArray(data.sources)) {
      lines.push(`资料目录（${data.sources.length} 项保存规则，不代表本次命中）`);
      for (const source of data.sources) lines.push(`${source.title || '未命名文档'}${source.eligible === false ? ' · 不适用于本房间' : ''}`);
    }
    text('preview-output', lines.join('\n'));
  }
  function admission(kind = 'policy') {
    const view = management();
    if (kind === 'memory') {
      if (!view.memoryWritable) throw new Error(`请在当前聊天节点 ${nodeLine(status?.ai_owner)} 清理直播间记忆。`);
    } else if (!(kind === 'bind' ? view.bind : view.writable)) {
      throw new Error(view.text);
    }
  }
  async function request(method, path, body) {
    const result = await write(method, `${PATH}${path}`, body, { replayAfterLogin: false });
    if (!result?.success) throw new Error(result?.message || '操作未完成');
    return result.data;
  }
  async function readStatus() {
    const response = await read(PATH);
    if (!response?.success || !response.data?.policy) throw new Error(response?.message || '读取直播间助手失败');
    return response.data;
  }
  async function action(fn, scope = 'general') {
    if (busy) return;
    const pendingRefresh = refreshing;
    busy = true;
    if (scope === 'policy') policyMessage('');
    message('');
    paint();
    let focusAfter = null;
    try { if (pendingRefresh) await pendingRefresh; await fn(); }
    catch (error) {
      focusAfter = error.field;
      const conflict = scope === 'policy' && error.status === 409;
      if (conflict) draft.markConflict();
      const value = conflict ? `${error.message}；当前草稿已保留，请读取最新版本后确认重试。` : error.message;
      if (scope === 'policy') policyMessage(value);
      message(value, true);
    } finally { busy = false; paint(); if (focusAfter) $(focusAfter)?.focus(); }
  }
  function edited() {
    policyMessage('');
    message('');
    paintPolicy();
  }
  function paintSources() {
    const list = $('sources');
    if (!list) return;
    const rows = sourceRows(documents, draft.value?.knowledge_docs || {});
    const controls = [];
    if (sourceError || sourcesLoading || !rows.length) {
      sourceNotice.className = sourceError ? 'settings-help-text is-invalid' : 'settings-help-text';
      sourceNotice.textContent = sourceError ? `${sourceError}；点击“刷新状态”重试。`
        : sourcesLoading ? '正在读取共用知识来源…'
          : documents ? '知识库暂无文件。请在共用“知识与梗”中导入文件，再刷新来源。' : '展开后读取共用知识库。';
      controls.push(sourceNotice);
    }
    for (const row of rows) {
      let control = sourceControls.get(row.id);
      if (!control) {
        const label = doc.createElement('label'); label.className = 'notify-bili-source';
        const title = doc.createElement('span');
        const select = doc.createElement('select');
        select.dataset.documentId = row.id;
        for (const [value, title] of [['off', '不使用'], ['on_demand', '按需查找'], ['priority_excerpt', '优先摘录']]) {
          const option = doc.createElement('option'); option.value = value; option.textContent = title; select.append(option);
        }
        select.addEventListener('change', () => {
          if (select.disabled || !management().writable || !draft.value) return;
          const grants = draft.value.knowledge_docs || {};
          const caption = Boolean(grants[row.id]?.caption);
          if (select.value === 'off') delete grants[row.id];
          else grants[row.id] = { reply: select.value, caption };
          draft.edit({ knowledge_docs: grants });
          edited();
        });
        label.append(title, select);
        control = { label, title, select };
        sourceControls.set(row.id, control);
      }
      control.title.textContent = row.title + (row.eligible ? '' : '（仅限原 QQ 群）');
      control.select.setAttribute('aria-label', `${row.title} · 直播间使用方式`);
      const selected = row.eligible ? row.reply : 'off';
      if (control.select.value !== selected) control.select.value = selected;
      control.select.disabled = busy || !management().writable || !row.eligible;
      controls.push(control.label);
    }
    const current = Array.from(list.children);
    if (current.length !== controls.length || current.some((node, index) => node !== controls[index])) list.replaceChildren(...controls);
    const ids = new Set(rows.map(row => row.id));
    for (const id of sourceControls.keys()) if (!ids.has(id)) sourceControls.delete(id);
  }
  function paintPolicy() {
    const view = management();
    const policy = draft.value;
    const errors = draft.errors;
    const inputs = draft.inputs;
    for (const id of ['members']) {
      if (policy) $(id).checked = Boolean(policy[id]);
      $(id).disabled = busy || !view.writable || !policy;
    }
    if ($('mode')) {
      $('mode').value = policyMode(policy);
      $('mode').disabled = busy || !view.writable || !policy;
      for (const option of $('mode').options || []) {
        option.disabled = Boolean(policyAccountError({ mode: option.value }, status?.account));
      }
    }
    if ($('enabled')) {
      $('enabled').checked = policyMode(policy) === 'participate';
      $('enabled').disabled = busy || !view.writable || !policy
        || (!$('enabled').checked && Boolean(policyAccountError({ mode: 'participate' }, status?.account)));
    }
    const selector = $('memory-link');
    if (selector) {
      const candidates = status?.memory_link?.candidates || [];
      const key = link => link ? `${link.group_local_id}:${link.group_binding}` : '';
      const options = [{value:'',label:'本直播间（独立）',disabled:false}, ...candidates.map(candidate => ({
        value:key(candidate),label:`${candidate.name} · 群 ${candidate.group_local_id}${candidate.memory_ready ? '' : '（待就绪）'}`,disabled:!candidate.available,
      }))];
      const selected = key(policy?.memory_link);
      if (selected && !options.some(option => option.value === selected)) options.push({value:selected,label:'当前关联不可用，请重新选择',disabled:true});
      const signature = JSON.stringify(options);
      if (selector.dataset.options !== signature) {
        selector.replaceChildren(...options.map(row => { const option=doc.createElement('option'); option.value=row.value; option.textContent=row.label; option.disabled=row.disabled; return option; }));
        selector.dataset.options = signature;
      }
      selector.value = selected;
      selector.disabled = busy || !view.writable || !policy;
      text('memory-link-status', memoryLinkLine(status, policy?.memory_link));
    }
    $('live-view').checked = Boolean(policy?.live_view);
    $('live-view').disabled = busy || !view.writable || !policy;
    for (const id of ['talk', 'talk-value']) {
      const raw = inputs.talk;
      if ((id !== 'talk' || !errors.talk) && $(id).value !== raw) $(id).value = raw;
      $(id).disabled = busy || !view.writable || !policy;
      $(id).setAttribute('aria-invalid', errors.talk ? 'true' : 'false');
    }
    for (const kind of ['task', 'judge']) {
      const field = `${kind}_limit`;
      const enabled = policy?.[field] != null;
      $(`${kind}-limit-enabled`).checked = enabled;
      $(`${kind}-limit-enabled`).disabled = busy || !view.writable || !policy;
      if ($(`${kind}-limit`).value !== inputs[field]) $(`${kind}-limit`).value = inputs[field];
      $(`${kind}-limit`).disabled = busy || !view.writable || !enabled;
      $(`${kind}-limit`).setAttribute('aria-invalid', errors[field] ? 'true' : 'false');
    }
    const policyBlocked = (policyMode(policy) !== 'off' || policy?.live_view || policy?.memory_link) && status?.account?.takeover_ready !== true;
    const accountError = policyAccountError(policy, status?.account);
    $('save').disabled = busy || !view.writable || !draft.dirty || draft.conflict || Boolean(policyBlocked) || Boolean(accountError);
    $('reload').disabled = busy || Boolean(refreshing);
    if ($('policy-retry')) {
      $('policy-retry').hidden = !draft.conflict;
      $('policy-retry').disabled = busy || Boolean(refreshing);
    }
    text('draft', draft.dirty ? '有未保存的直播间设置' : policy ? '与已保存设置一致' : '正在读取直播间设置');
    const feedback = policyError || Object.values(errors)[0] || (draft.conflict ? '保存版本已变化。请先读取最新版本，确认后再保存草稿。' : '')
      || (policyBlocked ? '候选节点能力尚未就绪；可先关闭学习、聊天和画面观看并保存其他设置。' : '')
      || accountError
      || (view.writable ? '' : view.text + (draft.dirty ? '当前草稿已保留在本页。' : ''));
    text('policy-error', feedback);
    if ($('policy-error')) $('policy-error').hidden = !feedback;
    publishNotifyScope({id:'bili',label:'直播间设置',target:'notify-bili-save',
      state:draft.conflict?'conflict':draft.dirty?'dirty':policy?'clean':'unloaded',
      detail:draft.dirty||draft.conflict?feedback:''},doc);
    paintSources();
  }
  function paintLogin() {
    $('commit').disabled = busy || !management().bind || attempt?.retired || attempt?.state !== 'ready';
    $('cancel').disabled = busy || !attempt;
    if (!attempt) return;
    if (attempt.retired || !management().bind) {
      text('login-state', `${management().text}本次扫码的节点或账号状态已变化，请取消后重新扫码。`);
    } else if (attempt.state === 'ready') {
      text('login-state', `将使用 ${attempt.identity?.name || '此账号'}（UID ${attempt.identity?.uid || '待确认'}）在主账号直播间收发弹幕。`);
    } else if (attempt.state === 'expired') {
      text('login-state', '二维码已过期，请取消后重新扫码。');
    } else if (attempt.error) {
      text('login-state', attempt.error);
    } else {
      text('login-state', '使用专用机器人账号扫描二维码，确认后再绑定。');
    }
  }
  function paint() {
    const account = status?.account || {};
    const view = management();
    const names=[...nameDrafts.values()];
    publishNotifyScope({id:'bili-memory',label:'直播间记忆与称呼',target:'notify-bili-memory-panel',
      state:memoryPending||names.some(value=>value.pending)?'pending':names.some(value=>value.dirty)?'dirty':'clean'},doc);
    const overview = doc.getElementById('notify-overview-bili-state');
    const badge = doc.getElementById('notify-overview-bili-badge');
    if (overview && badge) {
      const mode = policyMode(status?.policy);
      const ready = mode === 'learn' ? status?.assistant?.learning_ready : status?.assistant?.ready;
      badge.textContent = status ? modeLabel(mode) : refreshing ? '读取中' : '未读取';
      badge.className = `cluster-badge${!status || mode === 'off' ? '' : ready ? ' active' : ' sync-warning'}`;
      const line = status ? assistantLine(status.assistant, status.policy, account) : refreshing ? '正在读取直播间状态…' : '暂时无法读取，请刷新状态。';
      if (overview.textContent !== line) overview.textContent = line;
    }
    for (const button of $('panel').querySelectorAll('button[data-bili-action]')) button.disabled = busy;
    $('refresh').disabled = busy || Boolean(refreshing);
    text('management-text', view.text);
    if ($('management')) $('management').dataset.state = view.kind;
    const link = $('management-link');
    if (link) {
      const url = view.kind === 'remote' ? nodeManagementUrl(config(), view.owner) : null;
      link.hidden = !url;
      if (url) { link.href = url; link.textContent = `打开 ${view.owner} 管理`; }
      else link.removeAttribute('href');
    }
    if (status) {
      const line = accountLine(account);
      text('identity', line.name); text('health', line.state); text('effective', line.effective);
      text('room', account.room_id > 0 ? `直播间 ${account.room_id} · 主账号 UID ${account.broadcaster_uid || '待确认'}` : '主账号直播间尚未配置');
      text('nodes', `通知与指令：${nodeLine(status.mechanical_node)} · 聊天：${nodeLine(status.ai_owner)}`);
      text('length', lengthLine(status.transport?.length));
      text('delivery', deliveryLine(status.transport?.last_send));
      text('delivery-scope', deliveryScope(status.transport));
      const deliveryDetail = deliveryDetails(status.transport?.last_send);
      text('delivery-detail', deliveryDetail);
      if ($('delivery-details')) $('delivery-details').hidden = !deliveryDetail;
      text('sync', account.sync_ready ? '账号与设置同步就绪' : '等待账号与设置同步完成');
      text('assistant', assistantLine(status.assistant, status.policy, account));
      text('view-status', liveViewLine(status.assistant?.view, status.policy));
    }
    for (const id of ['bind', 'check', 'unbind']) $(id).disabled = busy || !view.writable || (id === 'bind' ? !view.bind : !account.configured);
    $('memory-clear').disabled = busy || !view.memoryWritable || Boolean(memoryPending) || Boolean(memoryError) || staleMemory();
    if($('memory-clear-origin')){$('memory-clear-origin').hidden=!memory?.shared_with_qq;$('memory-clear-origin').disabled=busy||!view.memoryWritable||Boolean(memoryPending)||Boolean(memoryError)||staleMemory()||!memory?.origin;}
    if (nameEditor) {
      nameEditor.save.disabled = busy || !view.memoryWritable || nameEditor.blocked || Boolean(memoryPending) || Boolean(memoryError) || staleMemory();
      nameEditor.input.readOnly = busy || !view.memoryWritable || nameEditor.blocked || Boolean(memoryPending) || Boolean(memoryError) || staleMemory();
    }
    const sharedMemory = memory?.shared_with_qq ?? Boolean(status?.policy?.memory_link);
    text('memory-clear', sharedMemory ? '清空关联群成员资料' : '清空本直播间成员资料');
    if (memoryRecovery) paintMemoryRecovery();
    text('memory-access', staleMemory() ? '记忆来源已变化；当前保留之前读取的内容与草稿，请刷新记忆后再编辑或清理。'
      : view.memoryWritable ? (sharedMemory ? '清理会影响所选 QQ 群及关联直播间使用的称呼与人工备注。' : '本节点可清理直播间的称呼与人工备注。') : `可在此查阅；清理记忆由当前聊天节点 ${nodeLine(status?.ai_owner)} 管理。`);
    paintPolicy();
    paintLogin();
  }
  async function loadSources() {
    sourcesLoading = true; sourceError = ''; paintSources();
    try {
      const response = await read(`${PATH}/sources`);
      if (!response?.success || !Array.isArray(response.data?.documents)) throw new Error(response?.message || '读取知识来源失败');
      documents = response.data.documents;
    } catch (error) { sourceError = error.message || '读取知识来源失败'; }
    finally { sourcesLoading = false; paintSources(); }
  }
  async function refresh({ sources = false, overview = false } = {}) {
    if ((!visible() && !(overview && onOverview())) || busy) return;
    refreshSourcesRequested ||= sources;
    if (refreshing) return refreshing;
    refreshing = (async () => {
      try {
        const data = await readStatus();
        if (!visible() && !onOverview()) return;
        status = data; draft.receive(data);
        if (attempt && (!management().bind || status.account.revision !== attempt.base)) attempt.retired = true;
        paint(); schedulePoll();
        if (visible() && (documents === null || refreshSourcesRequested)) {
          refreshSourcesRequested = false;
          await loadSources();
        }
      } catch (error) {
        refreshSourcesRequested = false;
        if (visible() || onOverview()) { status = null; message(error.message, true); paint(); }
      }
    })();
    try { await refreshing; }
    finally {
      refreshing = null; paint();
      if (refreshSourcesRequested && visible()) return refresh();
    }
  }
  function stopPoll() { if (pollTimer) timers.clearTimeout(pollTimer); pollTimer = null; }
  function schedulePoll() {
    stopPoll();
    if (!visible() || polling || !management().bind || attempt?.retired || attempt?.state !== 'waiting') return;
    pollTimer = timers.setTimeout(pollLogin, 2000);
  }
  async function pollLogin() {
    if (!visible() || polling || !management().bind || attempt?.retired || attempt?.state !== 'waiting') return;
    const current = sequence;
    const id = attempt.id;
    polling = true;
    try {
      const result = await request('POST', '/account/login/poll', { attempt_id: id });
      if (sequence !== current || attempt?.id !== id) return;
      Object.assign(attempt, { state: result.state, identity: result.identity, error: '' });
      paintLogin();
      if (result.state === 'ready' && !$('commit').disabled && visible()) $('commit').focus();
    } catch (error) {
      if (sequence === current && attempt) { attempt.error = error.message; paintLogin(); }
    } finally { polling = false; if (sequence === current) schedulePoll(); }
  }
  async function cancelAttempt() {
    const previous = attempt;
    sequence += 1; stopPoll(); attempt = null;
    $('login').hidden = true; $('qr').removeAttribute('src');
    if (previous) await request('POST', '/account/login/cancel', { attempt_id: previous.id });
  }
  async function loadMemory() {
    const requestId = ++memoryRead;
    const binding = savedMemoryBinding();
    try {
      const response = await read(`${PATH}/memory`);
      if (requestId !== memoryRead || binding !== savedMemoryBinding()) return;
      if (!response?.success || !response.data) throw new Error(response?.message || '记忆读取未完成');
      if (memory && biliMemoryScope(memory) !== biliMemoryScope(response.data)) {
        memoryPage = 0;
        memorySelection = null;
      }
      memory = response.data;
      memoryBinding = binding;
      memoryError = '';
      if (memoryPending) {
        memoryPending.checkedScope = biliMemoryScope(memory);
        memoryPending.checkedBinding = memoryBinding;
        if (memoryPending.committed && memoryPending.scope === biliMemoryScope(memory)
          && memoryPending.binding === memoryBinding && memory.revision > memoryPending.revision) memoryPending = false;
      }
      paintMemory();
    } catch (error) {
      if (requestId !== memoryRead || binding !== savedMemoryBinding()) return;
      memoryError = error.message || '记忆读取未完成';
      paintMemory();
      throw error;
    }
  }
  function paintMemory() {
    const all = biliMemoryRows(memory);
    const kind = $('memory-kind')?.value || 'notes';
    const query = $('memory-query')?.value || '';
    const page = biliMemoryPage(biliMemoryRows(memory, query), { kind, page: memoryPage });
    memoryPage = page.page;
    const notes = all.filter(row => row.kind === 'member').reduce((total, row) => total + row.notes.length, 0);
    const location = memory?.shared_with_qq ? `与群 ${memory.domain?.local_id} 共享` : '本直播间';
    const noteLabel = memory?.shared_with_qq ? '成员备注' : '观众备注';
    text('memory-summary', memory ? `${location} · 称呼记录 ${all.filter(row => row.member).length} 份 · ${noteLabel} ${notes} 条` : '尚未读取记忆。');
    const hints = [memoryError ? `${memoryError}；${memory ? '当前保留上次读取内容，请刷新后再编辑。' : '请刷新记忆重试。'}` : '',
      memoryPending ? '清理结果待核对，请重新读取；不会重复清理。' : memory?.memory_ready === false ? '目标记忆等待同步。' : '',
      memory?.names_limited ? '称呼记录已达到容量限制；这里只显示已保留记录，并非完整观众名单。' : '',
      [...nameDrafts.values()].some(value => value.dirty || value.pending) ? '称呼草稿保留在本页；切回原记录可继续处理。' : ''];
    text('memory-hint', hints.filter(Boolean).join(' '));
    if ($('memory-hint')) $('memory-hint').hidden = !hints.some(Boolean);
    paintMemoryRecovery();
    const empty = !page.count;
    text('memory-empty', query.trim() ? '没有匹配记录，可修改搜索词或切换类型。'
      : kind === 'notes' ? `还没有${noteLabel}。已识别的称呼可在“仅称呼”或“全部记录”中查看。`
        : '当前没有这类记录。');
    if ($('memory-empty')) $('memory-empty').hidden = !memory || !empty;
    if ($('memory-show-all')) $('memory-show-all').hidden = !empty || !memory?.members?.length;
    text('memory-page', memory ? `第 ${page.page + 1} / ${page.pages} 页 · ${page.count} 条匹配记录` : '尚未读取记录');
    if ($('memory-prev')) $('memory-prev').disabled = page.page === 0;
    if ($('memory-next')) $('memory-next').disabled = page.page + 1 >= page.pages;
    $('memory-list').replaceChildren(...page.rows.map(row => {
      const item = doc.createElement('li');
      const button = doc.createElement('button'); button.type = 'button'; button.className = 'notify-bili-memory-row';
      button.dataset.memoryRow = row.id; button.setAttribute('aria-pressed', String(row.id === memorySelection));
      const title = doc.createElement('strong'); title.textContent = row.title;
      const meta = doc.createElement('small'); meta.textContent = `${row.source} · ${row.notes.length ? `${row.notes.length} 条人工备注` : '仅称呼'}`;
      const summary = doc.createElement('span'); summary.textContent = row.notes.length ? row.notes[0].text : '查看已记录称呼与偏好称呼';
      button.append(title, meta, summary);
      button.addEventListener('click', () => { memorySelection = row.id; paintMemory(); $('memory-detail')?.focus({ preventScroll: true }); });
      item.append(button); return item;
    }));
    paintMemoryDetail(page.rows.find(row => row.id === memorySelection));
  }
  function paintMemoryRecovery() {
    let accept = memoryRecovery;
    if (!accept) {
      accept = memoryRecovery = doc.createElement('button'); accept.id = 'notify-bili-memory-recovery';
      accept.type = 'button'; accept.className = 'btn-ghost compact-btn';
      accept.textContent = '采用读取内容，结束核对';
      accept.addEventListener('click', () => {
        if (busy || !memoryPending || memoryPending.checkedScope !== biliMemoryScope(memory)
          || memoryPending.checkedBinding !== savedMemoryBinding()) return;
        if (!confirm('采用刚读取的称呼与人工备注并结束核对？不会重新提交清理操作。')) return;
        memoryPending = false; paintMemory(); paint();
      });
      ($('memory-hint')?.parentElement || $('memory-hint')?.parentNode || $('memory-panel')).append(accept);
    }
    accept.hidden = !memoryPending;
    accept.disabled = busy || !memoryPending || memoryPending.checkedScope !== biliMemoryScope(memory)
      || memoryPending.checkedBinding !== savedMemoryBinding();
  }
  function paintMemoryDetail(row) {
    const detail = $('memory-detail');
    if (!detail) return;
    const previousFocus = nameEditor?.input === doc.activeElement;
    nameEditor = null;
    detail.replaceChildren();
    detail.hidden = !row;
    const heading = doc.createElement('h4'); heading.textContent = row?.title || '选择一条记录';
    detail.append(heading);
    const source = doc.createElement('p'); source.className = 'settings-help-text';
    source.textContent = row ? row.source : '从列表中查看完整内容；称呼编辑只在选中的记录内展开。';
    detail.append(source);
    if (!row) return;
    for (const note of row.notes) {
      const content = doc.createElement('p'); content.textContent = note.text;
      const statusLine = doc.createElement('p'); statusLine.className = 'settings-help-text';
      statusLine.textContent = `人工备注 · ${note.enabled?'启用':'已停用'}${note.at?` · ${formatUtc8(note.at)}`:''}${note.valid_from?` · ${formatUtc8(note.valid_from)} 起`:''}${note.expires_at?` · ${formatUtc8(note.expires_at)} 到期`:''}`;
      detail.append(statusLine, content);
    }
    if (!row.member) {
      if (row.kind === 'member') {
        const unmatched = doc.createElement('p'); unmatched.className = 'settings-help-text';
        unmatched.textContent = '这条备注尚无可确认关联的称呼记录，不能在此修改称呼。'; detail.append(unmatched);
      }
      return;
    }
    const member = row.member;
    const scope = biliMemoryScope(memory);
    const key = `${scope}:${row.id}`;
    let names = nameDrafts.get(key);
    if (!names || !names.dirty && !names.pending && !names.conflict) names = { name: member.names?.preferred?.value || '', revision: member.names?.revision || 0, dirty: false, pending: false };
    if (names.pending && (member.names?.revision || 0) > names.revision && (member.names?.preferred?.value || '') === names.name) names = { name: names.name, revision: member.names.revision, dirty: false, pending: false };
    nameDrafts.set(key, names);
    const blocked = names.pending || names.conflict || names.revision !== (member.names?.revision || 0);
    const observed = doc.createElement('p'); observed.className = 'settings-help-text';
    observed.textContent = row.names.length ? `已记录称呼：${[...new Set(row.names)].join('、')}` : '没有额外称呼记录。'; detail.append(observed);
    const editor = doc.createElement('details'); editor.className = 'notify-bili-memory-name-editor disclosure-panel disclosure-panel--editor'; editor.open = names.dirty || blocked || previousFocus;
    const summary = doc.createElement('summary'); summary.textContent = '改称呼';
    const input = doc.createElement('input'); input.type = 'text'; input.maxLength = 64; input.value = names.name;
    input.setAttribute('aria-label', `${row.title} 的偏好称呼`);
    input.addEventListener('input', () => { names.name = input.value; names.dirty = true; paint(); });
    const save = doc.createElement('button'); save.type = 'button'; save.className = 'btn-secondary compact-btn'; save.textContent = '保存称呼'; save.dataset.biliNameSave = '';
    const expected = { key: member.key, expected_revision: names.revision, expected_domain: memory.domain, expected_link_generation: memory.link_generation };
    save.addEventListener('click', () => action(async () => {
      admission('memory');
      if (blocked || names.pending || names.conflict || memoryError || Boolean(memoryPending) || staleMemory() || nameEditor?.save !== save || memorySelection !== row.id || biliMemoryScope(memory) !== scope) return;
      try { await request('POST', '/memory/member-name', { ...expected, name: names.name }); names.pending = true; await loadMemory(); message('称呼已保存'); }
      catch (error) {
        if (error?.body?.data?.outcome === 'committed' || !error.status) names.pending = true;
        if (error.status === 409) names.conflict = true;
        paintMemory(); throw error;
      }
    }));
    editor.append(summary, input, save);
    if (blocked) {
      const hint = doc.createElement('p'); hint.className = 'settings-help-text';
      hint.textContent = names.pending ? '保存结果待确认，请刷新记忆；不会重复提交。' : `称呼版本已变化，草稿保留。请刷新并核对已保存称呼：${row.title}`; editor.append(hint);
    }
    const discard = doc.createElement('button'); discard.type = 'button'; discard.className = 'btn-ghost compact-btn'; discard.textContent = '载入已保存称呼';
    discard.addEventListener('click', () => { if (!names.pending && confirm('放弃此成员未保存的称呼并载入已保存值？')) { nameDrafts.delete(key); paintMemory(); paint(); } });
    discard.disabled = names.pending; editor.append(discard); detail.append(editor);
    nameEditor = { input, save, blocked };
    paint();
    if (previousFocus) input.focus({ preventScroll: true });
  }
  const onVisibility = () => {
    if (visible() || onOverview()) refresh({ overview: true });
    if (visible()) schedulePoll(); else stopPoll();
  };
  function init() {
    if (initialized || !$('panel')) return;
    initialized = true;
    $('memory-current')?.addEventListener('click',async()=>{if(!memory)await loadMemory();if(memory?.domain&&!staleMemory())openLearned({domain:memory.domain},doc);});
    $('panel').addEventListener('toggle', onVisibility);
    doc.addEventListener('visibilitychange', onVisibility);
    doc.addEventListener('bilistream:notify-page-change', onVisibility);
    interval = timers.setInterval(() => { if (visible()) refresh(); }, 15000);
    $('memory-panel').addEventListener('toggle', () => { if ($('memory-panel').open && visible()) return action(loadMemory); });
    $('memory-refresh').addEventListener('click', () => action(loadMemory));
    const clearMemory=onlyOrigin=>action(async()=>{
      admission('memory');
      if(memoryPending||memoryError||staleMemory())return;
      if (!memory) await loadMemory();
      if (!memory || staleMemory()) return;
      if(onlyOrigin&&(!memory.shared_with_qq||!memory.origin))return;
      if (!confirm(onlyOrigin ? `清除本直播间在群 ${memory.domain?.local_id} 中的称呼与人工备注？` : memory.shared_with_qq ? `清空群 ${memory.domain?.local_id} 的称呼与人工备注？也会影响使用这些资料的关联直播间。` : '清空本直播间的称呼与人工备注？')) return;
      admission('memory');
      const pending = { scope:biliMemoryScope(memory), binding:memoryBinding, revision:memory.revision, committed:false };
      try{
        await request('DELETE', '/memory', { expected_revision: memory.revision,
          expected_domain:memory.domain,expected_link_generation:memory.link_generation,
          ...(onlyOrigin?{origin:memory.origin}:{}) });
        memoryPending = { ...pending, committed:true };
        await loadMemory(); message(onlyOrigin?'本直播间的称呼与人工备注已清除':'所选范围的称呼与人工备注已清空');
      }catch(error){if(['committed','unknown'].includes(error?.body?.data?.outcome)||!error.status)memoryPending ||= { ...pending, committed:error?.body?.data?.outcome==='committed' };paintMemory();throw error;}
    });
    $('memory-clear').addEventListener('click',()=>clearMemory(false));
    $('memory-clear-origin')?.addEventListener('click',()=>clearMemory(true));
    $('memory-query')?.addEventListener('input',()=>{memoryPage=0;if(memory)paintMemory();});
    $('memory-kind')?.addEventListener('change',()=>{memoryPage=0;if(memory)paintMemory();});
    $('memory-prev')?.addEventListener('click',()=>{memoryPage-=1;if(memory)paintMemory();});
    $('memory-next')?.addEventListener('click',()=>{memoryPage+=1;if(memory)paintMemory();});
    $('memory-show-all')?.addEventListener('click',()=>{if($('memory-kind'))$('memory-kind').value='all';if($('memory-query'))$('memory-query').value='';memoryPage=0;paintMemory();});
    $('refresh').addEventListener('click', () => refresh({ sources: true }));
    for (const id of ['enabled', 'members']) $(id)?.addEventListener('change', () => {
      if ($(id).disabled || !management().writable) return;
      draft.edit(id === 'enabled' ? {mode:$(id).checked ? 'participate' : 'off',enabled:$(id).checked} : { [id]: $(id).checked }); edited();
    });
    $('mode')?.addEventListener('change', () => {
      if ($('mode').disabled || !management().writable) return;
      draft.edit({ mode:$('mode').value, enabled:$('mode').value === 'participate' }); edited();
    });
    $('memory-link')?.addEventListener('change', () => {
      if ($('memory-link').disabled || !management().writable) return;
      const selected = (status?.memory_link?.candidates || []).find(row => `${row.group_local_id}:${row.group_binding}` === $('memory-link').value);
      if ($('memory-link').value && !selected?.available) return;
      draft.edit({memory_link:selected ? {room_id:status.account.room_id,group_local_id:selected.group_local_id,group_binding:selected.group_binding} : null}); edited();
    });
    $('live-view').addEventListener('change', () => {
      if ($('live-view').disabled || !management().writable) return;
      draft.edit({ live_view: $('live-view').checked }); edited();
    });
    for (const id of ['talk', 'talk-value']) $(id).addEventListener('input', () => {
      if ($(id).disabled || !management().writable) return;
      draft.editNumber('talk', $(id).value); edited();
    });
    for (const kind of ['task', 'judge']) {
      $(`${kind}-limit`).addEventListener('input', () => {
        if ($(`${kind}-limit`).disabled || !management().writable) return;
        draft.editNumber(`${kind}_limit`, $(`${kind}-limit`).value); edited();
      });
      $(`${kind}-limit-enabled`).addEventListener('change', () => {
        if ($(`${kind}-limit-enabled`).disabled || !management().writable) return;
        draft.setLimit(`${kind}_limit`, $(`${kind}-limit-enabled`).checked); edited();
      });
    }
    $('save').addEventListener('click', () => action(async () => {
      admission();
      const errors = draft.errors;
      if (Object.keys(errors).length) {
        const field = Object.keys(errors)[0];
        throw Object.assign(new Error(errors[field]), { field: field === 'talk' ? 'talk-value' : field.replace('_', '-') });
      }
      if ((policyMode(draft.value) !== 'off' || draft.value.live_view || draft.value.memory_link) && status.account.takeover_ready !== true) throw new Error('候选节点能力尚未就绪，暂不能启用学习、聊天或画面观看。');
      const accountError = policyAccountError(draft.value, status.account);
      if (accountError) throw new Error(accountError);
      const data = await request('PUT', '', draft.payload());
      status = data; draft.replace(data); message('直播间设置已保存');
    }, 'policy'));
    $('reload').addEventListener('click', () => action(async () => {
      if ((draft.dirty || draft.conflict) && !confirm('放弃本页未保存的直播间设置，并读取最新设置？')) return;
      status = await readStatus(); draft.replace(status);
      await loadSources(); message('已读取最新设置');
    }, 'policy'));
    $('policy-retry')?.addEventListener('click', () => action(async () => {
      const latest = await readStatus();
      status = latest;
      if (!confirm(`服务器当前设置：${policySummary(latest.policy)}\n保留本页草稿，以此版本为基线？再次保存会替换服务器的直播间设置。`)) return;
      draft.rebase(latest); policyMessage('已读取最新版本并保留草稿，请检查后再次保存。');
      await loadSources();
    }, 'policy'));
    $('bind').addEventListener('click', () => action(async () => {
      admission('bind'); await cancelAttempt(); admission('bind');
      const current = ++sequence;
      const base = status.account.revision;
      const data = await request('POST', '/account/login', { expected_revision: base });
      if (sequence !== current) return;
      attempt = { id: data.attempt_id, state: 'waiting', base };
      $('login').hidden = false; $('qr').src = data.qr_image;
      schedulePoll(); message('二维码已生成');
    }));
    $('cancel').addEventListener('click', () => action(cancelAttempt));
    $('commit').addEventListener('click', () => action(async () => {
      admission('bind');
      if (attempt?.retired || attempt?.state !== 'ready') return;
      const data = await request('POST', '/account/login/commit', { attempt_id: attempt.id, expected_revision: attempt.base });
      sequence += 1; stopPoll(); attempt = null; $('login').hidden = true; $('qr').removeAttribute('src');
      status = data; draft.receive(data); message('专用账号已绑定，主账号直播设置保持原样');
    }));
    $('check').addEventListener('click', () => action(async () => {
      admission();
      const data = await request('POST', '/account/check', { expected_revision: status.account.revision });
      message(data.state === 'unavailable' ? '暂时无法确认登录状态，稍后再检查' : '账号检查完成');
      status = await readStatus(); draft.receive(status);
    }));
    $('unbind').addEventListener('click', () => action(async () => {
      admission();
      if (!status?.account?.configured) return;
      if (!confirm(`解绑专用账号「${accountLine(status.account).name}」？主账号继续发送通知与指令，可继续只学习；AI 聊天回复将暂停。`)) return;
      admission();
      const data = await request('DELETE', '/account', { expected_revision: status.account.revision });
      await cancelAttempt(); status = data; draft.receive(data); message('已解绑，主账号继续发送通知与指令，聊天回复暂停');
    }));
    $('preview').addEventListener('click', () => action(async () => {
      const captured = { text: $('preview-input').value, room: status?.account?.room_id };
      try {
        const data = await request('POST', '/preview', { text: captured.text });
        if(captured.room!==status?.account?.room_id||captured.text!==$('preview-input').value)return;
        if(!validReferencePreview(data.preview))throw new Error('预览结果未读取完整。');
        preview = { request: captured, data, failed: false };
        paintPreview();
        message('已按保存的直播间设置预览；没有调用模型或发送弹幕');
      } catch (error) {
        if (preview) { preview.failed = true; paintPreview(); }
        throw error;
      }
    }));
    $('preview-input')?.addEventListener('input', paintPreview);
    paint();
    if (onOverview()) refresh({ overview: true });
  }
  function destroy() {
    memoryRead += 1;
    stopPoll();
    if (interval) timers.clearInterval(interval);
    doc.removeEventListener('visibilitychange', onVisibility);
    doc.removeEventListener('bilistream:notify-page-change', onVisibility);
    $('panel')?.removeEventListener('toggle', onVisibility);
  }
  return { init, refresh, destroy };
}

let controller;
export function initBili() {
  controller ||= createBiliController();
  controller.init();
}
export async function refreshBili(options) { await controller?.refresh(options); }
