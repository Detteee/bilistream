const success = data => ({ success: true, data });
const failure = message => ({ success: false, message });

function account(id, uid, name, health, capabilities) {
  return { id, uid, name, health, capabilities };
}

function populatedAccounts() {
  return [
    account('account-10', 10, '转播与投稿账号', 'valid', {
      restream: true, upload: true, bot: false,
    }),
    account('account-20', 20, '直播间助手账号', 'valid', {
      restream: true, upload: true, bot: true,
    }),
    account('account-30', 30, '已失效的旧账号', 'invalid', {
      restream: false, upload: false, bot: false,
    }),
  ];
}

function snapshotFor(mode, revision) {
  if (mode === 'empty') {
    return { revision, accounts: [], roles: { restream: null, upload: null, bot: null } };
  }
  if (mode === 'single-sg') {
    const only = account('sg-account-10', 10, '新加坡投稿节点账号', 'valid', {
      restream: true, upload: true, bot: false,
    });
    return {
      revision,
      accounts: [only],
      roles: { restream: null, upload: only.id, bot: null },
    };
  }
  return {
    revision,
    accounts: populatedAccounts(),
    roles: { restream: 'account-10', upload: 'account-10', bot: 'account-20' },
  };
}

function qrImage() {
  const svg = '<svg xmlns="http://www.w3.org/2000/svg" width="180" height="180" viewBox="0 0 180 180"><rect width="180" height="180" fill="#fff"/><path fill="#17212f" d="M12 12h48v48H12zm8 8v32h32V20zm100-8h48v48h-48zm8 8v32h32V20zM12 120h48v48H12zm8 8v32h32v-32zm52-52h16v16H72zm24 0h16v16H96zm24 0h16v16h-16zM72 96h16v16H72zm40 0h16v16h-16zm24 0h16v16h-16zM72 120h16v16H72zm24 0h16v16H96zm24 24h16v16h-16zm24-24h16v16h-16z"/></svg>';
  return `data:image/svg+xml;base64,${Buffer.from(svg).toString('base64')}`;
}

export function createBilibiliAccountFixture() {
  let mode = 'populated';
  let revision = 7;
  let snapshot = snapshotFor(mode, revision);
  let attemptSequence = 0;
  let attempt = null;
  let holdLoginReady = false;
  const assignments = [];
  const saves = [];
  const cancellations = [];

  function setMode(nextMode) {
    if (!['populated', 'single-sg', 'empty', 'error'].includes(nextMode)) return false;
    mode = nextMode;
    revision = 7;
    snapshot = snapshotFor(mode, revision);
    attempt = null;
    holdLoginReady = false;
    assignments.length = 0;
    saves.length = 0;
    cancellations.length = 0;
    return true;
  }

  function currentSnapshot() {
    snapshot.revision = revision;
    return snapshot;
  }

  function accountById(id) {
    return currentSnapshot().accounts.find(row => row.id === id);
  }

  function route(method, path, body = {}) {
    if (method === 'GET' && path === '/api/manage/bilibili-accounts') {
      if (mode === 'error') return [503, failure('示例账号列表暂不可用')];
      return [200, success(currentSnapshot())];
    }

    if (method !== 'POST') return [405, failure('此账号管理操作不受支持')];

    if (path.endsWith('/login')) {
      if (body.expected_revision !== revision) return [409, failure('账号列表已更新')];
      attemptSequence++;
      attempt = {
        id: `mock-login-${attemptSequence}`,
        polls: 0,
        state: 'waiting',
        identity: { uid: 40, name: '扫码示例账号' },
      };
      return [200, success({
        attempt_id: attempt.id,
        qr_image: qrImage(),
        expires_at: Math.floor(Date.now() / 1000) + 300,
      })];
    }

    if (path.endsWith('/poll')) {
      if (!attempt || body.attempt_id !== attempt.id) return [409, failure('登录尝试已失效')];
      attempt.polls++;
      if (attempt.polls >= 2 && !holdLoginReady) attempt.state = 'ready';
      return [200, success(attempt.state === 'ready'
        ? { state: 'ready', identity: attempt.identity }
        : { state: 'waiting' })];
    }

    if (path.endsWith('/login/cancel')) {
      if (attempt && body.attempt_id === attempt.id) {
        cancellations.push(body.attempt_id);
        attempt.state = 'cancelled';
        attempt = null;
      }
      return [200, success({})];
    }

    if (path.endsWith('/save')) {
      if (!attempt || body.attempt_id !== attempt.id || attempt.state !== 'ready') {
        return [409, failure('登录尝试尚未准备好')];
      }
      if (body.expected_revision !== revision) return [409, failure('账号列表已更新')];
      const saved = account('account-40', 40, attempt.identity.name, 'valid', {
        restream: true, upload: true, bot: true,
      });
      const snapshot = currentSnapshot();
      const existingIndex = snapshot.accounts.findIndex(row => row.uid === saved.uid);
      if (existingIndex === -1) snapshot.accounts.push(saved);
      else snapshot.accounts[existingIndex] = saved;
      saves.push({ attempt_id: attempt.id, uid: saved.uid });
      revision++;
      snapshot.revision = revision;
      attempt = null;
      return [200, success({ revision })];
    }

    if (path.endsWith('/assign')) {
      const { role, account_id: accountId, expected_revision: expectedRevision } = body;
      if (expectedRevision !== revision) return [409, failure('账号列表已更新')];
      if (!['restream', 'upload', 'bot'].includes(role)) return [400, failure('未知账号用途')];
      const target = accountId == null ? null : accountById(accountId);
      if (accountId != null && (!target || target.capabilities[role] !== true)) {
        return [400, failure('此账号不能用于所选用途')];
      }
      const snapshot = currentSnapshot();
      if (role === 'restream' && target && snapshot.roles.bot) {
        const bot = accountById(snapshot.roles.bot);
        if (bot && String(bot.uid) === String(target.uid)) return [400, failure('助手账号须与转播账号区分')];
      }
      if (role === 'bot' && target && snapshot.roles.restream) {
        const restream = accountById(snapshot.roles.restream);
        if (restream && String(restream.uid) === String(target.uid)) return [400, failure('助手账号须与转播账号区分')];
      }
      snapshot.roles[role] = accountId == null ? null : String(accountId);
      assignments.push({ role, account_id: snapshot.roles[role], expected_revision: revision });
      revision++;
      snapshot.revision = revision;
      return [200, success({ revision })];
    }

    if (path.endsWith('/remove')) {
      if (body.expected_revision !== revision) return [409, failure('账号列表已更新')];
      const snapshot = currentSnapshot();
      if (Object.values(snapshot.roles).includes(body.account_id)) {
        return [409, failure('请先解除账号用途')];
      }
      snapshot.accounts = snapshot.accounts.filter(row => row.id !== body.account_id);
      revision++;
      snapshot.revision = revision;
      return [200, success({ revision })];
    }

    return [404, failure('未知 Bilibili 账号操作')];
  }

  return {
    route,
    setMode,
    setLoginHold(held) {
      holdLoginReady = held;
    },
    stats() {
      return {
        mode,
        revision,
        assignments: structuredClone(assignments),
        saves: structuredClone(saves),
        cancellations: [...cancellations],
        attempt: attempt ? { id: attempt.id, state: attempt.state, polls: attempt.polls } : null,
      };
    },
  };
}
