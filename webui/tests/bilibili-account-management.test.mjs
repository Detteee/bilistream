import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import vm from 'node:vm';
import { deferred, panelDocument } from './helpers/controller-dom.mjs';

const source = await readFile(new URL('../src/js/bilibili-account-management.js', import.meta.url), 'utf8');
const endpoint = '/api/manage/bilibili-accounts';
const ids = [
  'view-manage', 'bili-account-add', 'bili-accounts-refresh', 'bili-accounts-refresh-icon',
  'bili-accounts-status', 'bili-account-roles', 'bili-account-role-status', 'bili-accounts-list',
  'bili-account-count', 'bili-account-login-panel', 'bili-account-login-qr',
  'bili-account-login-status', 'bili-account-login-identity', 'bili-account-login-save',
  'bili-account-login-cancel', 'webui-logout',
];

function snapshot() {
  return {
    revision: 1,
    accounts: [10, 20, 30].map(uid => ({
      id: String(uid), uid, name: `Account ${uid}`, health: 'valid',
      capabilities: { restream: true, upload: true, bot: uid !== 10 },
    })),
    roles: { restream: '10', upload: '10', bot: '20' },
  };
}

function mount(initial = snapshot()) {
  const doc = panelDocument(Object.fromEntries(ids.map(id => [id, id])));
  doc.hidden = false;
  doc.getElementById('view-manage').classList.add('is-active');
  const createElement = doc.createElement;
  doc.createElement = tag => {
    const node = createElement(tag);
    node.closest = function (selector) {
      let current = this;
      while (current) {
        if (selector === '.bili-account-role-save' && current.className?.split(' ').includes('bili-account-role-save')) return current;
        if (selector === 'button[data-account-id]' && current.tagName === 'BUTTON' && current.dataset.accountId) return current;
        current = current.parentElement;
      }
      return null;
    };
    return node;
  };
  const qr = doc.getElementById('bili-account-login-qr');
  Object.defineProperty(qr, 'src', {
    get() { return this.getAttribute('src') || ''; },
    set(value) { this.setAttribute('src', value); },
  });

  let saved = structuredClone(initial);
  let getHandler = () => ({ success: true, data: structuredClone(saved) });
  let postHandler = (path, body) => {
    if (path === `${endpoint}/assign`) {
      saved.roles[body.role] = body.account_id;
      saved.revision++;
    }
    if (path === `${endpoint}/login`) {
      return {
        success: true,
        data: { attempt_id: 'scan-1', qr_image: 'data:image/svg+xml;base64,PHN2Zy8+', expires_at: Math.floor(Date.now() / 1000) + 180 },
      };
    }
    if (path === `${endpoint}/poll`) return { success: true, data: { state: 'waiting' } };
    return { success: true, data: {} };
  };
  const requests = [];
  const timers = new Map();
  const observers = [];
  let nextTimer = 1;
  const context = vm.createContext({
    document: doc,
    Date,
    MutationObserver: class {
      constructor(callback) { observers.push(callback); }
      observe() {}
    },
    confirm: () => true,
    setInterval(callback) { const id = nextTimer++; timers.set(id, callback); return id; },
    clearInterval(id) { timers.delete(id); },
    managementRequest: async (path, options) => {
      requests.push({ path, method: 'GET', options });
      return getHandler(path, options);
    },
    postJson: async (path, body, options) => {
      requests.push({ path, method: 'POST', body, options });
      return postHandler(path, body, options);
    },
  });
  vm.runInContext(source
    .replace(/^import .*;\n/m, '')
    .replace(/export \{ ([^}]+) \};\s*$/, 'globalThis.accountManager = { $1 };'), context);
  context.accountManager.initBilibiliAccountManagement();

  return {
    doc,
    requests,
    timers,
    get: id => doc.getElementById(id),
    load: () => context.accountManager.loadBilibiliAccountsOnce(),
    onGet(handler) { getHandler = handler; },
    onPost(handler) { postHandler = handler; },
    async select(role, accountId) {
      const select = doc.getElementById(`bili-account-role-${role}`);
      select.value = accountId;
      await doc.getElementById('bili-account-roles').dispatch('change', { target: select });
    },
    saveRole(role) {
      const button = doc.getElementById(`bili-account-role-save-${role}`);
      return doc.getElementById('bili-account-roles').dispatch('click', { target: button });
    },
    refresh: () => doc.getElementById('bili-accounts-refresh').click(),
    async tick() {
      await Promise.all([...timers.values()].map(callback => callback()));
    },
    hideView() {
      doc.getElementById('view-manage').classList.remove('is-active');
      for (const callback of observers) callback();
    },
    hideDocument() {
      doc.hidden = true;
      doc.dispatch('visibilitychange');
    },
    revokeAuth() {
      doc.dispatch('webui-auth-changed', { detail: { required: true, authenticated: false } });
    },
    authorize() {
      doc.dispatch('webui-auth-changed', { detail: { required: true, authenticated: true } });
    },
  };
}

const settle = () => new Promise(resolve => setImmediate(resolve));
const fail = (message, status) => Object.assign(new Error(message), { status });

test('assigning one role preserves another role draft across save and refresh', async () => {
  const panel = mount();
  await panel.load();
  await panel.select('restream', '30');
  await panel.select('upload', '20');
  await panel.saveRole('upload');

  const request = panel.requests.find(entry => entry.path.endsWith('/assign'));
  assert.equal(request.body.expected_revision, 1);
  assert.equal(request.body.role, 'upload');
  assert.equal(request.body.account_id, '20');
  assert.equal(request.options.replayAfterLogin, false);
  assert.equal(panel.get('bili-account-role-upload').value, '20');
  assert.equal(panel.get('bili-account-role-restream').value, '30');
  assert.equal(panel.get('bili-account-role-save-restream').disabled, false);
  assert.equal(panel.get('bili-account-role-save-upload').disabled, true);
  assert.equal(panel.get('bili-account-role-status').dataset.state, 'ready');

  await panel.refresh();
  assert.equal(panel.get('bili-account-role-restream').value, '30');
});

test('assignment failures retain the selected account and the failure reason', async () => {
  const panel = mount();
  await panel.load();
  await panel.select('upload', '30');
  panel.onPost(() => { throw fail('SG unavailable', 503); });
  await panel.saveRole('upload');

  assert.equal(panel.get('bili-account-role-upload').value, '30');
  assert.equal(panel.get('bili-account-role-save-upload').disabled, false);
  assert.equal(panel.get('bili-account-role-status').dataset.state, 'error');
  assert.match(panel.get('bili-account-role-status').textContent, /SG unavailable/);
});

test('the bot cannot be assigned to the current restream UID', async () => {
  const panel = mount();
  await panel.load();
  await panel.select('bot', '10');
  await panel.saveRole('bot');

  assert.equal(panel.requests.some(entry => entry.path.endsWith('/assign')), false);
  assert.equal(panel.get('bili-account-role-status').dataset.state, 'error');
  assert.match(panel.get('bili-account-role-status').textContent, /不同的 Bilibili UID/);
});

test('an initial read failure stays visible and can recover on refresh', async () => {
  const panel = mount();
  panel.onGet(() => { throw fail('offline', 503); });
  await panel.load();
  assert.match(panel.get('bili-accounts-list').textContent, /暂时不可用/);
  assert.match(panel.get('bili-accounts-status').textContent, /offline/);
  assert.equal(panel.get('bili-account-role-upload').disabled, true);
  for (const role of ['restream', 'upload', 'bot']) {
    assert.equal(panel.get(`bili-account-role-save-${role}`).textContent, '保存');
    assert.equal(panel.get(`bili-account-role-save-${role}`).disabled, true);
  }

  panel.onGet(() => ({ success: true, data: snapshot() }));
  await panel.refresh();
  assert.match(panel.get('bili-accounts-list').textContent, /Account 10/);
  assert.equal(panel.get('bili-account-role-upload').disabled, false);
});

test('a failed re-login save for an existing UID does not claim success', async () => {
  const panel = mount();
  await panel.load();
  panel.onPost(path => {
    if (path.endsWith('/login')) return {
      success: true,
      data: { attempt_id: 'existing-account', qr_image: 'data:image/svg+xml;base64,PHN2Zy8+', expires_at: Math.floor(Date.now() / 1000) + 180 },
    };
    if (path.endsWith('/poll')) return { success: true, data: { state: 'ready', identity: { uid: 10, name: 'Account 10' } } };
    if (path.endsWith('/save')) throw fail('revision changed', 409);
    return { success: true, data: {} };
  });
  await panel.get('bili-account-add').click();
  await settle();
  assert.equal(panel.get('bili-account-login-save').hidden, false);
  await panel.get('bili-account-login-save').click();

  assert.equal(panel.get('bili-accounts-status').dataset.state, 'error');
  assert.match(panel.get('bili-accounts-status').textContent, /保存未确认.*revision changed/);
  assert.doesNotMatch(panel.get('bili-accounts-status').textContent, /账号已保存/);
  assert.equal(panel.get('bili-account-login-qr').getAttribute('src'), null);
  assert.equal(panel.get('bili-account-add').disabled, false);
});

test('QR polling preserves drafts, recovers from network failure and stops on conflict', async () => {
  const panel = mount();
  await panel.load();
  await panel.get('bili-account-add').click();
  await settle();
  await panel.select('upload', '30');

  panel.onPost(path => {
    if (path.endsWith('/poll')) throw fail('network unavailable', 503);
    return { success: true, data: {} };
  });
  await panel.tick();
  assert.match(panel.get('bili-account-login-status').textContent, /network unavailable/);
  assert.equal(panel.get('bili-account-role-upload').value, '30');
  assert.equal(panel.timers.size, 1);

  panel.onPost(() => ({ success: true, data: { state: 'waiting' } }));
  await panel.tick();
  assert.doesNotMatch(panel.get('bili-account-login-status').textContent, /network unavailable/);

  panel.onPost(() => { throw fail('account settings changed', 409); });
  await panel.tick();
  assert.equal(panel.timers.size, 0);
  assert.equal(panel.get('bili-account-login-qr').getAttribute('src'), null);
  assert.equal(panel.get('bili-account-add').disabled, false);
  assert.match(panel.get('bili-account-login-status').textContent, /重新添加账号/);
});

test('leaving the management view retires a QR response that is still pending', async () => {
  const panel = mount();
  await panel.load();
  const pending = deferred();
  panel.onPost(path => path.endsWith('/login') ? pending.promise : { success: true, data: {} });
  const starting = panel.get('bili-account-add').click();
  panel.hideView();
  pending.resolve({
    success: true,
    data: { attempt_id: 'late-scan', qr_image: 'data:image/svg+xml;base64,PHN2Zy8+', expires_at: Math.floor(Date.now() / 1000) + 180 },
  });
  await starting;
  await settle();

  assert.equal(panel.get('bili-account-login-panel').hidden, true);
  assert.equal(panel.get('bili-account-login-qr').getAttribute('src'), null);
  assert.equal(panel.timers.size, 0);
  assert.equal(panel.requests.some(entry => entry.path.endsWith('/login/cancel') && entry.body.attempt_id === 'late-scan'), true);
  assert.equal(panel.requests.some(entry => entry.path.endsWith('/poll')), false);
});

test('hiding the page removes the QR and cancels the pending scan', async () => {
  const panel = mount();
  await panel.load();
  await panel.get('bili-account-add').click();
  await settle();
  assert.ok(panel.get('bili-account-login-qr').getAttribute('src'));
  panel.hideDocument();
  await settle();

  assert.equal(panel.get('bili-account-login-panel').hidden, true);
  assert.equal(panel.get('bili-account-login-qr').getAttribute('src'), null);
  assert.equal(panel.timers.size, 0);
  assert.equal(panel.requests.some(entry => entry.path.endsWith('/login/cancel')), true);
});

test('a failed QR cancellation keeps the attempt available to retry', async () => {
  const panel = mount();
  await panel.load();
  await panel.get('bili-account-add').click();
  await settle();
  panel.onPost(path => {
    if (path.endsWith('/login/cancel')) throw fail('cancel unavailable', 503);
    return { success: true, data: { state: 'waiting' } };
  });
  await panel.get('bili-account-login-cancel').click();
  await settle();

  assert.equal(panel.get('bili-account-login-panel').hidden, false);
  assert.ok(panel.get('bili-account-login-qr').getAttribute('src'));
  assert.equal(panel.get('bili-account-login-cancel').disabled, false);
  assert.equal(panel.timers.size, 1);
  assert.equal(panel.get('bili-accounts-status').dataset.state, 'error');
  assert.match(panel.get('bili-accounts-status').textContent, /取消结果.*cancel unavailable/);
});

test('auth loss removes the QR and ignores an in-flight poll response', async () => {
  const panel = mount();
  await panel.load();
  const pending = deferred();
  panel.onPost(path => {
    if (path.endsWith('/login')) return {
      success: true,
      data: { attempt_id: 'auth-scan', qr_image: 'data:image/svg+xml;base64,PHN2Zy8+', expires_at: Math.floor(Date.now() / 1000) + 180 },
    };
    return pending.promise;
  });
  await panel.get('bili-account-add').click();
  panel.revokeAuth();
  pending.resolve({ success: true, data: { state: 'ready', identity: { uid: 40, name: 'Late account' } } });
  await settle();

  assert.equal(panel.get('bili-account-login-panel').hidden, true);
  assert.equal(panel.get('bili-account-login-qr').getAttribute('src'), null);
  assert.equal(panel.get('bili-account-login-save').hidden, true);
  assert.equal(panel.get('bili-account-add').disabled, true);
  assert.equal(panel.timers.size, 0);
  assert.match(panel.get('bili-accounts-status').textContent, /登录已失效/);
  assert.equal(panel.requests.some(entry => entry.path.endsWith('/login/cancel')), false);
  assert.ok(panel.requests.filter(entry => entry.method === 'POST').every(entry => entry.options.replayAfterLogin === false));
});

test('the hidden attempt id is cancelled once authentication returns', async () => {
  const panel = mount();
  await panel.load();
  await panel.get('bili-account-add').click();
  await settle();
  panel.revokeAuth();
  assert.equal(panel.get('bili-account-login-qr').getAttribute('src'), null);
  assert.equal(panel.requests.some(entry => entry.path.endsWith('/login/cancel')), false);

  panel.authorize();
  await settle();
  const cancellations = panel.requests.filter(entry => entry.path.endsWith('/login/cancel'));
  assert.equal(cancellations.length, 1);
  assert.equal(cancellations[0].body.attempt_id, 'scan-1');
  assert.equal(cancellations[0].options.replayAfterLogin, false);
  assert.equal(panel.get('bili-account-login-panel').hidden, true);
  assert.equal(panel.get('bili-account-add').disabled, false);
  assert.match(panel.get('bili-accounts-list').textContent, /Account 10/);
});
