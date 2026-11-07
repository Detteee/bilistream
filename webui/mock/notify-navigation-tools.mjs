import assert from 'node:assert/strict';

export async function openNotifyPage({ evaluate, waitFor }, page) {
  const workspace = page.includes('/') ? page.split('/')[0] : 'overview';
  await evaluate(`document.getElementById('tab-notify').click()`);
  await waitFor("document.getElementById('notify-settings')?.dataset.navigationBound === 'true'");
  await evaluate(`document.querySelector('#notify-workspace-nav [data-notify-workspace="${workspace}"]').click()`);
  const selector = `[data-notify-menu="${workspace}"] [data-notify-page-link="${page}"]`;
  assert.equal(await evaluate(`document.querySelector(${JSON.stringify(selector)}).checkVisibility()`), true, `${page} navigation is visible`);
  await evaluate(`document.querySelector(${JSON.stringify(selector)}).click()`);
  await waitFor(`document.getElementById('notify-settings').dataset.notifyPage === ${JSON.stringify(page)}`);
}

export async function refreshNotifyFromEvent({ base, evaluate, waitFor }) {
  await evaluate(`window.notifyStatusProbeFetch = window.fetch;window.notifyStatusProbeFinished = false;
    window.fetch = async (path, options) => {
      const response = await window.notifyStatusProbeFetch(path, options);
      if (new URL(typeof path==='string'?path:path.url,location.href).pathname==='/api/notify/status') window.notifyStatusProbeFinished=true;
      return response;
    }`);
  try {
    const pushed = await (await fetch(`${base}/__test/status`)).json();
    assert.ok(pushed.pushed > 0, 'compiled page has an active status event stream');
    await waitFor('window.notifyStatusProbeFinished');
    await evaluate('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))');
  } finally {
    await evaluate('window.fetch=window.notifyStatusProbeFetch;delete window.notifyStatusProbeFetch;delete window.notifyStatusProbeFinished');
  }
}
