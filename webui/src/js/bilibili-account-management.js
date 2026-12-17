import { managementRequest, postJson } from './api.js';

const endpoint = '/api/manage/bilibili-accounts';
const roleDefinitions = [
  {
    id: 'restream',
    label: '转播',
    icon: 'i-restart',
    description: '直播推流与互动',
    defaultLabel: '使用本节点现有直播账号',
    defaultDescription: '使用本节点已保存的直播账号。',
  },
  {
    id: 'upload',
    label: '录像投稿',
    icon: 'i-upload',
    description: '录像稿件与封面',
    defaultLabel: '保留投稿队列当前登录',
    defaultDescription: '使用投稿队列已保存的登录信息。',
  },
  {
    id: 'bot',
    label: '直播间助手',
    icon: 'i-bell',
    description: '专用账号须与转播 UID 不同',
    defaultLabel: '解除专用账号绑定',
    defaultDescription: '使用直播间助手的默认账号。',
  },
];

const accountState = {
  loaded: false,
  loading: false,
  revision: null,
  accounts: [],
  roles: { restream: null, upload: null, bot: null },
  roleDrafts: {},
  loadError: '',
  roleStatus: { message: '', state: '' },
  busy: '',
  loadGeneration: 0,
  scanGeneration: 0,
  attempt: null,
  pendingCancelId: '',
  pollTimer: null,
  authorized: true,
  authGeneration: 0,
  initialized: false,
};

function mutate(path, payload) {
  return postJson(`${endpoint}${path}`, payload, { replayAfterLogin: false });
}

function element(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text) node.textContent = text;
  return node;
}

function setStatus(id, message, state = '') {
  const target = document.getElementById(id);
  if (!target) return;
  target.textContent = message;
  target.dataset.state = state;
  target.classList.toggle('sr-only', id === 'bili-accounts-status' && state === 'ready' && Boolean(message));
}

function setRoleStatus(message, state = '') {
  accountState.roleStatus = { message, state };
  setStatus('bili-account-role-status', message, state);
}

function roleAccountId(role) {
  const value = accountState.roles?.[role];
  return value == null ? '' : String(value);
}

function roleDraftId(role) {
  return Object.hasOwn(accountState.roleDrafts, role)
    ? accountState.roleDrafts[role] : roleAccountId(role);
}

function accountForId(id) {
  if (id == null || id === '') return null;
  return accountState.accounts.find(account => String(account.id) === String(id)) || null;
}

function roleAccount(role) {
  return accountForId(roleAccountId(role));
}

function accountLabel(account) {
  return `${account.name || 'Bilibili 账号'} · UID ${account.uid}`;
}

function healthLabel(health) {
  return {
    valid: '已验证',
    invalid: '登录失效',
    unknown: '登录状态未检查',
  }[health] || '登录状态未检查';
}

function roleLabelsForAccount(accountId) {
  return roleDefinitions
    .filter(role => roleAccountId(role.id) === String(accountId))
    .map(role => role.label);
}

function distinctFromOtherRole(role, account) {
  if (role !== 'restream' && role !== 'bot') return true;
  const otherRole = role === 'restream' ? 'bot' : 'restream';
  const otherAccount = roleAccount(otherRole);
  if (!otherAccount) return true;
  return String(account.uid) !== String(otherAccount.uid);
}

function roleCanUse(role, account) {
  return account.capabilities?.[role] === true && distinctFromOtherRole(role, account);
}

function renderRoleControls() {
  const container = document.getElementById('bili-account-roles');
  if (!container) return;
  const active = document.activeElement;
  const focusedId = container.contains(active) && active.id ? active.id : null;

  const rows = roleDefinitions.map(role => {
    const row = element('div', 'bili-account-role');
    row.setAttribute('role', 'listitem');
    const identity = element('div', 'bili-account-role-identity');
    const mark = element('span', 'bili-account-role-mark');
    const icon = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    const use = document.createElementNS('http://www.w3.org/2000/svg', 'use');
    if (role.icon === 'i-upload') icon.classList.add('is-outline');
    icon.setAttribute('aria-hidden', 'true');
    use.setAttribute('href', `#${role.icon}`);
    icon.appendChild(use);
    mark.append(icon);
    const copy = element('div', 'bili-account-role-copy');
    const title = element('strong', 'bili-account-role-title', role.label);
    title.id = `bili-account-role-title-${role.id}`;
    row.setAttribute('aria-labelledby', title.id);
    copy.append(title,
      element('small', 'bili-account-role-description', role.description));
    identity.append(mark, copy);

    const label = element('label', 'sr-only', `${role.label}账号`);
    const select = document.createElement('select');
    const selectId = `bili-account-role-${role.id}`;
    select.id = selectId;
    select.name = role.id;
    label.htmlFor = selectId;

    const defaultOption = document.createElement('option');
    defaultOption.value = '';
    defaultOption.textContent = role.defaultLabel;
    select.appendChild(defaultOption);

    const currentId = roleAccountId(role.id);
    const selectedId = roleDraftId(role.id);
    select.setAttribute('aria-describedby', `bili-account-role-help-${role.id}`);
    for (const account of accountState.accounts) {
      const option = document.createElement('option');
      option.value = String(account.id);
      option.textContent = accountLabel(account);
      option.disabled = !roleCanUse(role.id, account) && option.value !== currentId;
      if (option.disabled && role.id === 'bot'
          && !distinctFromOtherRole(role.id, account)) {
        option.textContent += ' · 须与转播账号区分';
      } else if (option.disabled) {
        option.textContent += ' · 暂不可用于此用途';
      }
      select.appendChild(option);
    }
    if (selectedId && !accountForId(selectedId)) {
      const missing = document.createElement('option');
      missing.value = selectedId;
      missing.textContent = '此前选择的账号已不可用，请重新选择';
      missing.disabled = true;
      select.appendChild(missing);
    }
    select.value = selectedId;
    select.disabled = accountState.loading || Boolean(accountState.busy) || !accountState.authorized
      || accountState.revision == null;

    const save = element('button', 'btn-secondary bili-account-role-save', '已保存');
    save.type = 'button';
    save.id = `bili-account-role-save-${role.id}`;
    save.dataset.role = role.id;
    save.setAttribute('aria-label', `保存${role.label}账号用途`);
    const changed = select.value !== currentId;
    save.textContent = accountState.busy === `assign-${role.id}` ? '保存中…'
      : changed || accountState.revision == null ? '保存' : '已保存';
    save.disabled = accountState.loading || Boolean(accountState.busy) || !accountState.authorized || accountState.revision == null || !changed;
    save.classList.toggle('has-changes', changed);

    const actions = element('div', 'bili-account-role-actions');
    actions.append(save);
    const help = element('small', 'bili-account-role-help', role.defaultDescription);
    help.id = `bili-account-role-help-${role.id}`;
    help.hidden = Boolean(selectedId);
    row.append(identity, label, select, actions, help);
    return row;
  });
  container.replaceChildren(...rows);
  if (focusedId) document.getElementById(focusedId)?.focus({ preventScroll: true });

  const restream = roleAccount('restream');
  const bot = roleAccount('bot');
  if (restream && bot && String(restream.uid) === String(bot.uid)) {
    setStatus('bili-account-role-status', '直播间助手账号须与转播账号使用不同的 Bilibili UID。', 'error');
  } else {
    setStatus('bili-account-role-status', accountState.roleStatus.message, accountState.roleStatus.state);
  }
}

function renderAccountCards() {
  const list = document.getElementById('bili-accounts-list');
  const count = document.getElementById('bili-account-count');
  if (!list) return;
  if (count) count.textContent = accountState.loaded ? `${accountState.accounts.length} 个` : '';

  if (!accountState.accounts.length) {
    const message = accountState.loadError
      ? '账号列表暂时不可用，请刷新重试。'
      : accountState.loading ? '正在读取账号…'
      : '还没有保存的 Bilibili 账号。添加账号后即可分配用途。';
    const empty = element('div', accountState.loadError ? 'bili-account-empty is-error' : 'bili-account-empty');
    const mark = element('span', 'bili-account-empty-mark');
    const icon = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    const use = document.createElementNS('http://www.w3.org/2000/svg', 'use');
    icon.setAttribute('aria-hidden', 'true');
    use.setAttribute('href', '#i-bilibili');
    icon.appendChild(use);
    mark.append(icon);
    empty.append(mark, element('p', '', message));
    list.replaceChildren(empty);
    return;
  }

  const cards = accountState.accounts.map(account => {
    const card = element('article', 'bili-account-card');
    card.setAttribute('role', 'listitem');
    const header = element('div', 'bili-account-card-header');
    const identity = element('div', 'bili-account-identity');
    const mark = element('span', 'bili-account-mark');
    const icon = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    const use = document.createElementNS('http://www.w3.org/2000/svg', 'use');
    icon.setAttribute('aria-hidden', 'true');
    use.setAttribute('href', '#i-bilibili');
    icon.appendChild(use);
    mark.append(icon);
    const copy = element('div', 'bili-account-identity-copy');
    const title = element('strong', 'bili-account-name', account.name || 'Bilibili 账号');
    const uid = element('span', 'bili-account-uid', `UID ${account.uid}`);
    copy.append(title, uid);
    identity.append(mark, copy);

    const health = element('span', 'bili-account-health', healthLabel(account.health));
    health.dataset.health = ['valid', 'invalid', 'unknown'].includes(account.health) ? account.health : 'unknown';
    if (health.dataset.health === 'unknown') health.title = '账号登录状态尚未检查；当前转播状态请看总览。';
    header.append(identity, health);

    const assignedRoles = roleLabelsForAccount(account.id);
    const assigned = element('div', 'bili-account-roles-line');
    assigned.setAttribute('aria-label', assignedRoles.length ? `当前用途：${assignedRoles.join('、')}` : '尚未分配用途');
    if (assignedRoles.length) {
      assigned.append(element('span', 'bili-account-assignment-label', '已分配'));
      assigned.append(...assignedRoles.map(role => element('span', 'bili-account-role-chip', role)));
    } else {
      assigned.append(element('span', 'bili-account-unassigned', '尚未分配用途'));
    }

    const capabilityLabels = roleDefinitions
      .filter(role => account.capabilities?.[role.id] === true)
      .map(role => role.label);
    const capabilities = element('div', 'bili-account-capabilities');
    capabilities.append(element('span', 'bili-account-capability-label', '可用于'));
    if (capabilityLabels.length) {
      capabilities.append(...capabilityLabels.map(label => element('span', 'bili-account-capability', label)));
    } else {
      capabilities.append(element('span', 'bili-account-note', '暂不可用于已知用途'));
    }

    const actions = element('div', 'bili-account-card-actions');
    const remove = element('button', 'btn-ghost bili-account-remove', '移除');
    remove.type = 'button';
    remove.dataset.accountId = String(account.id);
    remove.setAttribute('aria-label', `移除 ${accountLabel(account)}`);
    const inUse = assignedRoles.length > 0;
    remove.disabled = inUse || Boolean(accountState.busy) || accountState.loading;
    if (inUse) remove.title = '请先解除此账号的所有用途，再移除账号';
    actions.append(remove);

    card.append(header, assigned, capabilities, actions);
    return card;
  });
  list.replaceChildren(...cards);
}

function paintLoginAttempt() {
  const panel = document.getElementById('bili-account-login-panel');
  const button = document.getElementById('bili-account-add');
  const qr = document.getElementById('bili-account-login-qr');
  const status = document.getElementById('bili-account-login-status');
  const identity = document.getElementById('bili-account-login-identity');
  const save = document.getElementById('bili-account-login-save');
  const cancel = document.getElementById('bili-account-login-cancel');
  const attempt = accountState.attempt;
  if (!panel || !button || !qr || !status || !identity || !save || !cancel) return;

  const open = Boolean(attempt);
  panel.hidden = !open;
  button.setAttribute('aria-expanded', String(open));
  button.disabled = accountState.loading || Boolean(accountState.busy) || !accountState.authorized
    || (open && attempt.state !== 'expired');
  save.hidden = !attempt || attempt.state !== 'ready';
  save.disabled = !attempt || attempt.state !== 'ready' || Boolean(accountState.busy);
  cancel.disabled = !attempt || attempt.state === 'cancelling' || Boolean(accountState.busy && accountState.busy !== 'cancel');
  identity.hidden = !attempt || attempt.state !== 'ready';

  if (!attempt) {
    qr.hidden = true;
    qr.removeAttribute('src');
    return;
  }

  qr.hidden = attempt.state === 'expired' || attempt.state === 'cancelling';
  if (qr.hidden) {
    qr.removeAttribute('src');
  } else if (qr.getAttribute('src') !== attempt.qrImage) {
    qr.src = attempt.qrImage;
  }
  status.dataset.state = attempt.error ? 'error' : attempt.state;
  if (attempt.error) {
    status.textContent = attempt.error;
  } else if (attempt.state === 'waiting') {
    const expires = new Date(attempt.expiresAt * 1000).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' });
    status.textContent = `使用哔哩哔哩客户端扫码，有效至 ${expires}。`;
  } else if (attempt.state === 'ready') {
    status.textContent = '扫码已确认，保存后可分配用途。';
  } else if (attempt.state === 'expired') {
    status.textContent = '二维码已过期，请重新添加账号。';
  } else if (attempt.state === 'cancelling') {
    status.textContent = '正在取消登录…';
  }

  if (attempt.state === 'ready') {
    identity.textContent = `${attempt.identity?.name || 'Bilibili 账号'} · UID ${attempt.identity?.uid || '待确认'}`;
  } else {
    identity.textContent = '';
  }
}

function renderAccountManagement() {
  const refresh = document.getElementById('bili-accounts-refresh');
  if (refresh) refresh.disabled = accountState.loading || Boolean(accountState.busy) || !accountState.authorized;
  renderRoleControls();
  renderAccountCards();
  paintLoginAttempt();
}

function restoreAccountFocus(id, fallbackId) {
  if (!id || document.activeElement !== document.body || !loginViewVisible()) return;
  const control = document.getElementById(id);
  const target = control && !control.disabled && !control.hidden
    ? control : document.getElementById(fallbackId);
  target?.focus({ preventScroll: true });
}

function validateSnapshot(data) {
  if (!data || !Number.isSafeInteger(data.revision) || !Array.isArray(data.accounts)) {
    throw new Error('账号列表响应格式无效');
  }
  return {
    revision: data.revision,
    accounts: data.accounts.filter(account => account && account.id != null && account.uid != null),
    roles: {
      restream: data.roles?.restream == null ? null : String(data.roles.restream),
      upload: data.roles?.upload == null ? null : String(data.roles.upload),
      bot: data.roles?.bot == null ? null : String(data.roles.bot),
    },
  };
}

async function loadBilibiliAccounts({ quiet = false } = {}) {
  if (accountState.loading || !accountState.authorized) return false;
  const focusedId = document.activeElement?.id;
  accountState.loading = true;
  const generation = ++accountState.loadGeneration;
  if (!quiet) setStatus('bili-accounts-status', '正在读取账号…', 'loading');
  renderAccountManagement();

  try {
    const response = await managementRequest(`${endpoint}`, { cache: 'no-store' });
    if (generation !== accountState.loadGeneration) return false;
    if (!response.success) throw new Error(response.message || '账号列表不可用');
    const snapshot = validateSnapshot(response.data);
    accountState.revision = snapshot.revision;
    accountState.accounts = snapshot.accounts;
    accountState.roles = snapshot.roles;
    for (const role of roleDefinitions) {
      if (accountState.roleDrafts[role.id] === roleAccountId(role.id)) {
        delete accountState.roleDrafts[role.id];
      }
    }
    accountState.loadError = '';
    accountState.loaded = true;
    const list = document.getElementById('bili-accounts-list');
    if (list) list.dataset.loaded = 'true';
    setStatus('bili-accounts-status', `已读取 ${snapshot.accounts.length} 个账号。`, 'ready');
    renderAccountManagement();
    return true;
  } catch (error) {
    if (generation !== accountState.loadGeneration) return false;
    setStatus('bili-accounts-status', `读取失败：${error.message}`, 'error');
    accountState.loadError = error.message;
    if (!accountState.loaded) {
      renderAccountCards();
    }
    return false;
  } finally {
    if (generation === accountState.loadGeneration) {
      accountState.loading = false;
      renderAccountManagement();
      restoreAccountFocus(focusedId);
    }
  }
}

function loadBilibiliAccountsOnce() {
  const list = document.getElementById('bili-accounts-list');
  if (list && list.dataset.loaded !== 'true') return loadBilibiliAccounts();
  return Promise.resolve(accountState.loaded);
}

function loginViewVisible() {
  const view = document.getElementById('view-manage');
  return accountState.authorized && !document.hidden && (!view || view.classList.contains('is-active'));
}

async function cancelDismissedLogin(id) {
  if (!id) return;
  accountState.pendingCancelId = id;
  if (!accountState.authorized) return;
  try {
    await mutate('/login/cancel', { attempt_id: id });
    if (accountState.pendingCancelId === id) accountState.pendingCancelId = '';
  } catch {
    // A later authenticated visit can retry this expired or cancelled attempt.
  }
}

function dismissLoginAttempt({ cancelRemote = true } = {}) {
  const attempt = accountState.attempt;
  if (!attempt && accountState.busy !== 'login') return;
  stopLoginPolling();
  ++accountState.scanGeneration;
  accountState.attempt = null;
  paintLoginAttempt();
  if (attempt) {
    accountState.pendingCancelId = attempt.id;
    if (cancelRemote && accountState.busy !== 'save-login') cancelDismissedLogin(attempt.id);
  }
}

function expireLoginAttempt(attempt, message = '') {
  stopLoginPolling();
  attempt.state = 'expired';
  attempt.error = message;
  attempt.qrImage = '';
  paintLoginAttempt();
}

async function startAccountLogin() {
  if (!loginViewVisible()) return;
  const focusedId = document.activeElement?.id;
  if (accountState.attempt?.state === 'expired') {
    accountState.attempt = null;
    ++accountState.scanGeneration;
  }
  if (accountState.attempt || accountState.busy) return;
  if (accountState.revision == null && !await loadBilibiliAccounts()) return;
  if (!loginViewVisible() || accountState.busy) return;

  const generation = ++accountState.scanGeneration;
  const authGeneration = accountState.authGeneration;
  accountState.busy = 'login';
  setStatus('bili-accounts-status', '正在准备登录二维码…', 'loading');
  renderAccountManagement();
  try {
    if (accountState.pendingCancelId) await cancelDismissedLogin(accountState.pendingCancelId);
    if (generation !== accountState.scanGeneration || !loginViewVisible()) return;
    const response = await mutate('/login', {
      expected_revision: accountState.revision,
    });
    if (!response.success) throw new Error(response.message || '获取登录二维码失败');
    const { attempt_id: attemptId, qr_image: qrImage, expires_at: expiresAt } = response.data || {};
    if (typeof attemptId !== 'string' || !attemptId || typeof qrImage !== 'string'
        || !qrImage.startsWith('data:image/svg+xml;base64,') || !Number.isFinite(expiresAt)) {
      throw new Error('登录二维码响应格式无效');
    }
    if (generation !== accountState.scanGeneration || !loginViewVisible()) {
      cancelDismissedLogin(attemptId);
      return;
    }
    accountState.attempt = {
      id: attemptId,
      qrImage,
      expiresAt,
      state: 'waiting',
      identity: null,
      error: '',
      polling: false,
    };
    const qr = document.getElementById('bili-account-login-qr');
    if (qr) {
      qr.src = qrImage;
      qr.hidden = false;
    }
    setStatus('bili-accounts-status', '', 'ready');
    startLoginPolling();
  } catch (error) {
    if (generation === accountState.scanGeneration) {
      setStatus('bili-accounts-status', `无法开始登录：${error.message}`, 'error');
    }
  } finally {
    if (authGeneration === accountState.authGeneration) {
      accountState.busy = '';
      renderAccountManagement();
      restoreAccountFocus(focusedId, 'bili-account-login-cancel');
    }
  }
}

function startLoginPolling() {
  stopLoginPolling();
  const generation = accountState.scanGeneration;
  accountState.pollTimer = setInterval(() => pollAccountLogin(generation), 2000);
  pollAccountLogin(generation);
}

function stopLoginPolling() {
  if (accountState.pollTimer) clearInterval(accountState.pollTimer);
  accountState.pollTimer = null;
}

async function pollAccountLogin(generation) {
  const attempt = accountState.attempt;
  if (!attempt || generation !== accountState.scanGeneration || attempt.state !== 'waiting' || attempt.polling) return;
  if (!loginViewVisible()) {
    dismissLoginAttempt();
    return;
  }
  if (Date.now() >= attempt.expiresAt * 1000) {
    expireLoginAttempt(attempt);
    return;
  }
  attempt.polling = true;
  try {
    const response = await mutate('/poll', { attempt_id: attempt.id });
    if (generation !== accountState.scanGeneration || attempt !== accountState.attempt) return;
    if (!response.success) throw new Error(response.message || '读取扫码状态失败');
    const result = response.data || {};
    if (result.state === 'waiting') {
      attempt.error = '';
    } else if (result.state === 'ready' && result.identity
        && result.identity.uid != null && typeof result.identity.name === 'string') {
      stopLoginPolling();
      attempt.state = 'ready';
      attempt.identity = { uid: result.identity.uid, name: result.identity.name };
      attempt.error = '';
    } else if (result.state === 'expired') {
      expireLoginAttempt(attempt);
    } else {
      throw new Error('扫码状态响应格式无效');
    }
    paintLoginAttempt();
  } catch (error) {
    if (generation === accountState.scanGeneration && attempt === accountState.attempt) {
      attempt.error = `暂时无法确认扫码状态：${error.message}`;
      if (error.status === 409 || error.status === 401) {
        expireLoginAttempt(attempt, `登录尝试已失效，请重新添加账号。${error.message}`);
      } else {
        paintLoginAttempt();
      }
    }
  } finally {
    attempt.polling = false;
  }
}

async function cancelAccountLogin() {
  const attempt = accountState.attempt;
  if (!attempt || accountState.busy) return;
  const focusedId = document.activeElement?.id;
  stopLoginPolling();
  ++accountState.scanGeneration;
  const previousState = attempt.state;
  attempt.state = 'cancelling';
  attempt.error = '';
  accountState.busy = 'cancel';
  const authGeneration = accountState.authGeneration;
  renderAccountManagement();
  try {
    const response = await mutate('/login/cancel', { attempt_id: attempt.id });
    if (authGeneration !== accountState.authGeneration || attempt !== accountState.attempt) return;
    if (!response.success) throw new Error(response.message || '取消登录失败');
    accountState.attempt = null;
    setStatus('bili-accounts-status', '登录已取消。', 'ready');
  } catch (error) {
    if (authGeneration !== accountState.authGeneration || attempt !== accountState.attempt) return;
    attempt.state = previousState;
    attempt.error = `无法确认取消结果：${error.message}`;
    setStatus('bili-accounts-status', attempt.error, 'error');
    if (attempt.state === 'waiting') startLoginPolling();
  } finally {
    if (authGeneration === accountState.authGeneration) {
      accountState.busy = '';
      renderAccountManagement();
      if (focusedId === 'bili-account-login-cancel') {
        restoreAccountFocus(accountState.attempt ? focusedId : 'bili-account-add');
      }
    }
  }
}

async function saveAccountLogin() {
  const attempt = accountState.attempt;
  if (!attempt || attempt.state !== 'ready' || accountState.busy) return;
  const focusedId = document.activeElement?.id;
  accountState.busy = 'save-login';
  const authGeneration = accountState.authGeneration;
  attempt.error = '';
  renderAccountManagement();
  try {
    const response = await mutate('/save', {
      attempt_id: attempt.id,
      expected_revision: accountState.revision,
    });
    if (authGeneration !== accountState.authGeneration) return;
    if (!response.success) throw new Error(response.message || '保存账号失败');
    ++accountState.scanGeneration;
    accountState.attempt = null;
    const loaded = await loadBilibiliAccounts({ quiet: true });
    if (authGeneration !== accountState.authGeneration) return;
    setStatus('bili-accounts-status', loaded ? 'Bilibili 账号已保存。' : '账号已提交保存，请刷新确认账号列表。', loaded ? 'ready' : 'error');
  } catch (error) {
    if (authGeneration !== accountState.authGeneration) return;
    const loaded = await loadBilibiliAccounts({ quiet: true });
    if (authGeneration !== accountState.authGeneration) return;
    attempt.error = `保存未确认：${error.message}${loaded ? '；请刷新列表并确认账号状态。' : ''}`;
    if (error.status === 409 && attempt === accountState.attempt) {
      expireLoginAttempt(attempt, attempt.error);
    }
    setStatus('bili-accounts-status', attempt.error, 'error');
  } finally {
    if (authGeneration === accountState.authGeneration) {
      accountState.busy = '';
      renderAccountManagement();
      if (focusedId === 'bili-account-login-save') {
        restoreAccountFocus(accountState.attempt ? focusedId : 'bili-account-add', 'bili-account-login-cancel');
      }
    }
  }
}

function selectedRoleValue(role) {
  return document.getElementById(`bili-account-role-${role}`)?.value || '';
}

function updateRoleButtons() {
  for (const role of roleDefinitions) {
    const select = document.getElementById(`bili-account-role-${role.id}`);
    const button = document.getElementById(`bili-account-role-save-${role.id}`);
    if (!select || !button) continue;
    const changed = select.value !== roleAccountId(role.id);
    button.disabled = accountState.loading || Boolean(accountState.busy) || !accountState.authorized || accountState.revision == null || !changed;
    button.textContent = accountState.busy === `assign-${role.id}` ? '保存中…'
      : changed || accountState.revision == null ? '保存' : '已保存';
    button.classList.toggle('has-changes', changed);
    const help = document.getElementById(`bili-account-role-help-${role.id}`);
    if (help) help.hidden = Boolean(select.value);
  }
}

function changeRoleSelection(event) {
  const role = roleDefinitions.find(item => `bili-account-role-${item.id}` === event.target?.id);
  if (!role) return;
  const value = event.target.value;
  if (value === roleAccountId(role.id)) delete accountState.roleDrafts[role.id];
  else accountState.roleDrafts[role.id] = value;
  setRoleStatus('', '');
  updateRoleButtons();
}

async function assignRole(role) {
  if (accountState.busy || accountState.revision == null || !accountState.authorized) return;
  const focusedId = document.activeElement?.id;
  const selectedId = selectedRoleValue(role);
  const account = accountForId(selectedId);
  if (selectedId && (!account || !roleCanUse(role, account))) {
    setRoleStatus(
      account && role === 'bot' && !distinctFromOtherRole(role, account)
        ? '直播间助手账号须与转播账号使用不同的 Bilibili UID。'
        : '此账号目前不能用于所选用途。',
      'error',
    );
    updateRoleButtons();
    return;
  }
  accountState.roleDrafts[role] = selectedId;
  accountState.busy = `assign-${role}`;
  const authGeneration = accountState.authGeneration;
  setRoleStatus('正在保存用途分配…', 'loading');
  renderAccountManagement();
  try {
    const response = await mutate('/assign', {
      expected_revision: accountState.revision,
      role,
      account_id: selectedId || null,
    });
    if (authGeneration !== accountState.authGeneration) return;
    if (!response.success) throw new Error(response.message || '保存用途失败');
    const loaded = await loadBilibiliAccounts({ quiet: true });
    if (authGeneration !== accountState.authGeneration) return;
    setRoleStatus(loaded ? '用途分配已保存。' : '用途已提交保存，请刷新确认。', loaded ? 'ready' : 'error');
  } catch (error) {
    if (authGeneration !== accountState.authGeneration) return;
    if (error.status === 409) {
      await loadBilibiliAccounts({ quiet: true });
      if (authGeneration !== accountState.authGeneration) return;
      setRoleStatus('账号设置已被更新，列表已刷新，请重新确认用途。', 'error');
    } else {
      setRoleStatus(`保存用途失败：${error.message}`, 'error');
    }
  } finally {
    if (authGeneration === accountState.authGeneration) {
      accountState.busy = '';
      renderAccountManagement();
      restoreAccountFocus(focusedId, `bili-account-role-${role}`);
    }
  }
}

async function removeAccount(accountId) {
  if (!accountState.authorized) return;
  const assigned = roleLabelsForAccount(accountId);
  if (assigned.length) {
    setStatus('bili-accounts-status', `请先解除 ${assigned.join('、')} 用途，再移除账号。`, 'error');
    return;
  }
  const account = accountForId(accountId);
  if (!account || accountState.busy || accountState.revision == null) return;
  if (!confirm(`确定移除 ${accountLabel(account)}？此账号保存的登录信息将不再用于任何用途。`)) return;

  accountState.busy = `remove-${accountId}`;
  const authGeneration = accountState.authGeneration;
  renderAccountManagement();
  try {
    const response = await mutate('/remove', {
      expected_revision: accountState.revision,
      account_id: accountId,
    });
    if (authGeneration !== accountState.authGeneration) return;
    if (!response.success) throw new Error(response.message || '移除账号失败');
    const loaded = await loadBilibiliAccounts({ quiet: true });
    if (authGeneration !== accountState.authGeneration) return;
    setStatus('bili-accounts-status', loaded ? '账号已移除。' : '账号移除已提交，请刷新确认。', loaded ? 'ready' : 'error');
  } catch (error) {
    if (authGeneration !== accountState.authGeneration) return;
    if (error.status === 409) {
      await loadBilibiliAccounts({ quiet: true });
      if (authGeneration !== accountState.authGeneration) return;
      setStatus('bili-accounts-status', '账号设置已被更新，列表已刷新，请重新确认移除操作。', 'error');
    } else {
      setStatus('bili-accounts-status', `移除账号失败：${error.message}`, 'error');
    }
  } finally {
    if (authGeneration === accountState.authGeneration) {
      accountState.busy = '';
      renderAccountManagement();
    }
  }
}

function onAccountViewVisibility() {
  if (!loginViewVisible()) dismissLoginAttempt();
}

async function onAccountAuthChanged(event) {
  const authorized = !event.detail?.required || event.detail.authenticated === true;
  if (authorized === accountState.authorized) return;
  accountState.authorized = authorized;
  if (!authorized) {
    dismissLoginAttempt({ cancelRemote: false });
    ++accountState.authGeneration;
    ++accountState.loadGeneration;
    accountState.loading = false;
    accountState.loaded = false;
    accountState.busy = '';
    accountState.revision = null;
    accountState.accounts = [];
    accountState.roles = { restream: null, upload: null, bot: null };
    accountState.roleDrafts = {};
    accountState.roleStatus = { message: '', state: '' };
    const list = document.getElementById('bili-accounts-list');
    if (list) list.dataset.loaded = 'false';
    setStatus('bili-accounts-status', '登录已失效，请重新登录后刷新账号列表。', 'error');
    renderAccountManagement();
  } else {
    const generation = accountState.authGeneration;
    accountState.busy = 'cancel';
    renderAccountManagement();
    await cancelDismissedLogin(accountState.pendingCancelId);
    if (generation !== accountState.authGeneration) return;
    accountState.busy = '';
    if (loginViewVisible()) loadBilibiliAccounts();
    else renderAccountManagement();
  }
}

function initBilibiliAccountManagement() {
  if (accountState.initialized) return;
  accountState.initialized = true;
  document.getElementById('bili-account-add')?.addEventListener('click', startAccountLogin);
  document.getElementById('bili-accounts-refresh')?.addEventListener('click', async () => {
    const button = document.getElementById('bili-accounts-refresh');
    const icon = document.getElementById('bili-accounts-refresh-icon');
    if (button) button.disabled = true;
    icon?.classList.add('is-spinning');
    const loaded = await loadBilibiliAccounts();
    if (loaded) setStatus('bili-accounts-status', '账号列表已刷新。', 'ready');
    icon?.classList.remove('is-spinning');
    renderAccountManagement();
  });
  document.getElementById('bili-account-roles')?.addEventListener('change', changeRoleSelection);
  document.getElementById('bili-account-roles')?.addEventListener('click', event => {
    const button = event.target.closest('.bili-account-role-save');
    if (button?.dataset.role) return assignRole(button.dataset.role);
  });
  document.getElementById('bili-accounts-list')?.addEventListener('click', event => {
    const button = event.target.closest('button[data-account-id]');
    if (button?.dataset.accountId) return removeAccount(button.dataset.accountId);
  });
  document.getElementById('bili-account-login-save')?.addEventListener('click', saveAccountLogin);
  document.getElementById('bili-account-login-cancel')?.addEventListener('click', cancelAccountLogin);
  document.addEventListener('visibilitychange', onAccountViewVisibility);
  document.addEventListener('webui-auth-changed', onAccountAuthChanged);
  document.getElementById('webui-logout')?.addEventListener('click', () => dismissLoginAttempt({ cancelRemote: false }));
  const view = document.getElementById('view-manage');
  if (view && typeof MutationObserver === 'function') {
    new MutationObserver(onAccountViewVisibility).observe(view, { attributes: true, attributeFilter: ['class'] });
  }
  renderAccountManagement();
}

export { initBilibiliAccountManagement, loadBilibiliAccountsOnce };
