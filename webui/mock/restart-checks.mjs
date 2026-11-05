import assert from 'node:assert/strict';

// Drive the packaged page, with synthetic API replies only. No source-module
// imports or application-state writes can substitute for the actual controls.
export async function checkRestartFlows({ context, command, evaluate, waitFor }) {
  await evaluate(`{
    window.restartFixture = {
      originalFetch: window.fetch, originalConfirm: window.confirm,
      boot: 'before', state: 'idle', stale: false, preserve: true,
      legacy: false, requests: [], reads: 0, configReads: 0,
    };
    window.confirm = text => { window.restartFixture.confirmation = text; return true; };
    window.fetch = async (path, options) => {
      const f = window.restartFixture;
      const restart = { boot_id: f.boot, state: f.state, stream_preserved: f.preserve };
      let body;
      if (path === '/api/config') {
        f.configReads++;
        body = await (await f.originalFetch.call(window, path, options)).json();
        body.cluster.enabled = true;
      } else if (path === '/api/cluster/status') {
        f.reads++;
        body = { success: true, data: { enabled: true, auto_failover: true,
          local_node_id: 'local', active_owner: 'local', config_version: 'fixture', nodes: [
          { node_id: 'local', name: 'Restart fixture', is_local: true, role: 'active',
            health: { healthy: true, stale: f.stale }, last_seen: Math.floor(Date.now()/1000),
            ffmpeg_running: true, config_version: 'fixture', ...(f.legacy ? {} : { restart }) },
        ] } };
      } else if (path === '/api/cluster/restart-node') {
        f.requests.push(JSON.parse(options.body));
        f.state = 'accepted';
        body = { success: true, data: null, message: '已接受程序重启请求，正在等待新程序接管' };
      } else return f.originalFetch.call(window, path, options);
      return new Response(JSON.stringify(body), { headers: { 'Content-Type': 'application/json' } });
    };
    document.getElementById('tab-settings').click();
    document.getElementById('reload-system-config-btn').click();
  }`);
  const restartButton = `document.querySelector('[data-node-id="local"] [data-cluster-action="restart"]')`;
  const notification = text => `[...document.querySelectorAll('.notification')].some(n => n.textContent.includes(${JSON.stringify(text)}))`;
  const refresh = async change => {
    const reads = await evaluate('window.restartFixture.reads');
    await evaluate(`${change}; document.getElementById('clusterRefreshBtn').click()`);
    await waitFor(`window.restartFixture.reads > ${reads}`);
    // Fetch resolution schedules the renderer before this evaluate runs.
  };
  try {
    try { await waitFor("window.configData?.cluster?.enabled === true"); }
    catch (error) {
      throw new Error(`${error.message}: ${await evaluate("JSON.stringify({config:window.configData?.cluster, reads:window.restartFixture.configReads, notices:[...document.querySelectorAll('.notification')].map(n=>n.textContent)})")}`);
    }
    await evaluate("document.getElementById('tab-overview').click(); document.getElementById('clusterRefreshBtn').click()");
    await waitFor(`${restartButton}?.checkVisibility()`);
    assert.match(await evaluate(`${restartButton}.title`), /保留推流/);
    await evaluate(`document.querySelectorAll('.notification').forEach(n => n.remove()); ${restartButton}.click()`);
    await waitFor('window.restartFixture.requests.length === 1');
    await waitFor(notification('已接受程序重启请求'));
    assert.equal(await evaluate(notification('程序已重启')), false, 'accepted is not completed');
    assert.equal(await evaluate(`${restartButton}.disabled`), true, 'pending restart cannot be submitted twice');
    assert.deepEqual(JSON.parse(await evaluate('JSON.stringify(window.restartFixture.requests)')), [{ node_id: 'local' }]);
    await refresh("window.restartFixture.state = 'resumed'");
    assert.equal(await evaluate(notification('程序已重启')), false, 'same boot is not completed');
    await refresh("window.restartFixture.boot = 'after'; window.restartFixture.state = 'accepted'");
    assert.equal(await evaluate(notification('程序已重启')), false, 'new image still adopting');
    await refresh("window.restartFixture.state = 'resumed'; window.restartFixture.stale = true");
    assert.equal(await evaluate(notification('程序已重启')), false, 'stale completion is not confirmed');
    await refresh('window.restartFixture.stale = false');
    await waitFor(notification('程序已重启，推流已接续'));
    assert.equal(await evaluate(`${restartButton}.disabled`), false);

    await evaluate(`document.querySelectorAll('.notification').forEach(n => n.remove()); ${restartButton}.click()`);
    await waitFor('window.restartFixture.requests.length === 2');
    await refresh("window.restartFixture.state = 'failed'");
    await waitFor(notification('重启未完成'));
    assert.equal(await evaluate(notification('程序已重启')), false, 'failed image is not success');

    await refresh('window.restartFixture.legacy = true');
    assert.equal(await evaluate(`${restartButton}.title`), '重启节点程序');
    await evaluate(`${restartButton}.click()`);
    await waitFor('window.restartFixture.requests.length === 3');
    assert.match(await evaluate('window.restartFixture.confirmation'), /未报告保流重启能力/);
  } finally {
    await evaluate('window.fetch = window.restartFixture.originalFetch; window.confirm = window.restartFixture.originalConfirm; delete window.restartFixture');
  }

  // Same release version must wait for a different completed program image.
  await evaluate(`{
    window.updateFixture = { originalFetch: window.fetch, boot: 'update-before', state: 'failed', phase: 'downloading', polls: 0, requests: 0 };
    window.fetch = async (path, options) => {
      const f = window.updateFixture;
      let body;
      if (path === '/api/update/check') body = { success:true, data:{ has_update:true, current_version:'0.7.0', latest_version:'0.7.0', download_url:'https://example.invalid/update.tar.gz' } };
      else if (path === '/api/update/download') { f.requests++; body = {success:true}; }
      else if (path === '/api/update/status') { f.polls++; body = {phase:f.phase, message:'等待新程序接管'}; }
      else if (path === '/api/version') body = {success:true, data:{version:'0.7.0', restart:{boot_id:f.boot, state:f.state, stream_preserved:true}}};
      else return f.originalFetch.call(window, path, options);
      return new Response(JSON.stringify(body), {headers:{'Content-Type':'application/json'}});
    };
    document.getElementById('check-updates-btn').click();
  }`);
  try {
    await waitFor("!document.getElementById('update-notification').classList.contains('hidden')");
    await evaluate("document.getElementById('auto-update-btn').click()");
    await waitFor('window.updateFixture?.polls >= 1');
    assert.equal(await evaluate("document.getElementById('auto-update-btn').disabled"), true, 'previous restart failure cannot fail a new download');
    const beforeRetry = await evaluate('window.updateFixture.polls');
    await evaluate("window.updateFixture.state = 'resumed'; window.updateFixture.phase = 'idle'");
    await waitFor(`window.updateFixture?.polls > ${beforeRetry}`);
    assert.equal(await evaluate("document.getElementById('auto-update-btn').disabled"), true, 'same version/boot/idle cannot complete');
    await evaluate("window.updateFixture.boot = 'update-after'; window.updateFixture.state = 'accepted'");
    const polls = await evaluate('window.updateFixture.polls');
    await waitFor(`window.updateFixture?.polls > ${polls}`);
    assert.equal(await evaluate('window.updateFixture.requests'), 1);
    assert.equal(await evaluate("document.getElementById('auto-update-btn').disabled"), true, 'new boot still adopting cannot complete');
    await evaluate("window.updateFixture.state = 'resumed'");
    // Completion follows the actual location.reload path. A new document has
    // neither the injected fixture nor the old disabled update button.
    await waitFor("!window.updateFixture && document.documentElement.classList.contains('app-ready')", 15000);
  } finally {
    await evaluate('if (window.updateFixture) { window.fetch = window.updateFixture.originalFetch; delete window.updateFixture; }');
  }
  console.log('Compiled restart UI passed: accepted/same boot/adopting/stale/resumed/failure/legacy; same-version update waits for new completed image and reloads.');
}
