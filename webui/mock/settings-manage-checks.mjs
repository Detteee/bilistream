import assert from 'node:assert/strict';

export async function verifySettingsManagement(evaluate) {
  const result = JSON.parse(await evaluate(`(async () => {
    const pause = milliseconds => new Promise(resolve => setTimeout(resolve, milliseconds));
    const until = async condition => {
      const deadline = performance.now() + 4000;
      while (performance.now() < deadline) { if (condition()) return; await pause(20); }
      throw new Error('Settings or management control did not settle');
    };
    const element = id => document.getElementById(id);
    const fill = (id, value) => { element(id).value = value; element(id).dispatchEvent(new Event('input', { bubbles: true })); };
    const originalFetch = window.fetch;
    const originalConfirm = window.confirm;
    const config = await (await originalFetch('/api/config')).json();
    let keywords = await (await originalFetch('/api/banned-keywords')).json();
    const channels = [{ name: 'Fixture Alpha', aliases: ['alpha'], platforms: { youtube: 'UCfixturealpha' } }, { name: 'Fixture Beta', aliases: ['beta'], platforms: { twitch: 'fixture_beta' } }];
    const writes = [];
    let configReads = 0;
    let managementReads = 0;
    let holdConfig = false;
    let configRelease;
    let holdChannel = false;
    const channelReleases = [];
    let keywordFailure = false;
    let channelFailure = false;
    const response = body => new Response(JSON.stringify(body), { headers: { 'Content-Type': 'application/json' } });
    window.confirm = () => true;
    window.fetch = async (path, options = {}) => {
      const pathname = new URL(typeof path === 'string' ? path : path.url, location.href).pathname;
      const method = options.method || 'GET';
      if (pathname === '/api/config') {
        if (method === 'GET') {
          configReads++;
          if (holdConfig) { holdConfig = false; return new Promise(resolve => { configRelease = () => resolve(response(config)); }); }
          return response(config);
        }
        const patch = JSON.parse(options.body);
        writes.push({ pathname, method, patch });
        for (const [field, value] of Object.entries(patch)) if (!field.startsWith('expected')) config[field] = value;
        return response({ success: true });
      }
      if (pathname === '/api/banned-keywords') {
        if (method === 'GET') return response(keywords);
        const patch = JSON.parse(options.body);
        writes.push({ pathname, method, patch });
        if (keywordFailure) return response({ success: false, message: 'fixture keyword conflict' });
        for (const [field, value] of Object.entries(patch)) if (field !== 'expected') keywords[field] = value;
        return response({ success: true });
      }
      if (pathname === '/api/manage/channels') {
        if (method === 'GET') {
          managementReads++;
          if (holdChannel) { holdChannel = false; return new Promise(resolve => channelReleases.push(() => resolve(response({ success: true, data: { channels } })))); }
          return response(channelFailure ? { success: false, message: 'fixture read failure' } : { success: true, data: { channels } });
        }
        writes.push({ pathname, method, patch: JSON.parse(options.body) });
        return response({ success: true });
      }
      if (pathname.startsWith('/api/manage/channels/') && method === 'DELETE') {
        writes.push({ pathname, method });
        return response({ success: true });
      }
      return originalFetch(path, options);
    };
    try {
      element('tab-settings').click();
      element('reload-system-config-btn').click();
      await until(() => element('system-config-feedback')?.dataset.state === 'ready');
      const originalInterval = Number(element('config-interval').value);
      fill('config-interval', String(originalInterval + 7));
      fill('streaming-banned-keywords', 'fixture unsaved keyword');
      const readCount = configReads;
      window.confirm = () => false;
      element('reload-system-config-btn').click();
      await pause(30);
      const cancelledReload = configReads === readCount && element('config-interval').value === String(originalInterval + 7);
      window.confirm = () => true;
      holdConfig = true;
      element('reload-system-config-btn').click();
      await until(() => Boolean(configRelease));
      fill('config-interval', String(originalInterval + 8));
      configRelease();
      await until(() => element('system-config-feedback').dataset.state === 'retained');
      const lateReloadRetainsDraft = element('config-interval').value === String(originalInterval + 8);
      keywordFailure = true;
      element('save-system-config-btn').click();
      await until(() => !element('save-system-config-btn').disabled && element('system-config-feedback').dataset.state === 'partial');
      const mainWrite = writes.find(row => row.pathname === '/api/config');
      const partialSave = mainWrite?.patch.expected.interval === originalInterval && element('streaming-banned-keywords').value === 'fixture unsaved keyword';
      const mainWritesBeforeRetry = writes.filter(row => row.pathname === '/api/config').length;
      keywordFailure = false;
      element('save-system-config-btn').click();
      await until(() => !element('save-system-config-btn').disabled && element('system-config-feedback').dataset.state === 'saved');
      const partialRetryOnlyKeywords = writes.filter(row => row.pathname === '/api/config').length === mainWritesBeforeRetry;
      element('tab-manage').click();
      element('refreshChannelsBtn').click();
      await until(() => element('channels-content').textContent.includes('Fixture Alpha') && !element('refreshChannelsBtn').disabled);
      const action = (verb, name) => [...element('channels-content').querySelectorAll('button')].find(button => button.getAttribute('aria-label') === verb + '频道 ' + name);
      action('编辑', 'Fixture Alpha').click();
      await until(() => element('channel-name').value === 'Fixture Alpha');
      fill('channel-aliases', 'draft alpha');
      window.confirm = () => false;
      const managementBeforeCancel = managementReads;
      action('编辑', 'Fixture Beta').click();
      element('channel-clear-btn').click();
      const cancelledEditor = managementReads === managementBeforeCancel && element('channel-name').value === 'Fixture Alpha' && element('channel-aliases').value === 'draft alpha';
      window.confirm = () => true;
      holdChannel = true;
      action('编辑', 'Fixture Beta').click();
      await until(() => channelReleases.length === 1);
      fill('channel-aliases', 'typed while waiting');
      channelReleases.shift()();
      await pause(50);
      const pendingEditorRetainsDraft = element('channel-name').value === 'Fixture Alpha' && element('channel-aliases').value === 'typed while waiting';
      action('编辑', 'Fixture Beta').click();
      await until(() => element('channel-name').value === 'Fixture Beta');
      const readOnlyIdentity = element('channel-name').readOnly;
      fill('channel-aliases', 'submitted beta');
      element('channel-submit-btn').click();
      await until(() => writes.some(row => row.pathname === '/api/manage/channels' && row.method === 'PUT'));
      await until(() => element('channel-name').value === '');
      const objectWrite = writes.find(row => row.pathname === '/api/manage/channels' && row.method === 'PUT');
      const singleObjectWrite = objectWrite.patch.name === 'Fixture Beta' && objectWrite.patch.aliases[0] === 'submitted beta' && !('expected_revision' in objectWrite.patch);
      window.confirm = () => false;
      const beforeDelete = writes.length;
      action('删除', 'Fixture Alpha').click();
      const cancelledDelete = writes.length === beforeDelete;
      channelFailure = true;
      const previousList = element('channels-content').firstElementChild;
      element('refreshChannelsBtn').click();
      await until(() => element('channels-status').dataset.state === 'error' && !element('refreshChannelsBtn').disabled);
      const failedRefreshRetainsList = element('channels-content').firstElementChild === previousList;
      return JSON.stringify({ cancelledReload, lateReloadRetainsDraft, partialSave, partialRetryOnlyKeywords, cancelledEditor, pendingEditorRetainsDraft, readOnlyIdentity, singleObjectWrite, cancelledDelete, failedRefreshRetainsList });
    } finally {
      window.fetch = originalFetch;
      window.confirm = originalConfirm;
    }
  })()`));
  assert.deepEqual(result, {
    cancelledReload: true, lateReloadRetainsDraft: true, partialSave: true, partialRetryOnlyKeywords: true,
    cancelledEditor: true, pendingEditorRetainsDraft: true, readOnlyIdentity: true, singleObjectWrite: true,
    cancelledDelete: true, failedRefreshRetainsList: true,
  });
  return result;
}
