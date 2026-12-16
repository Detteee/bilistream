import assert from 'node:assert/strict';
import { join } from 'node:path';

const widths = [320, 375, 768, 1440];
const themes = ['dark', 'light'];

export async function checkBilibiliAccounts({ base, context, command, evaluate, waitFor, capture, captureDir }) {
  const stats = async () => JSON.parse(await evaluate(
    "fetch('/mock/bilibili-accounts-stats').then(response=>response.json()).then(value=>JSON.stringify(value))",
  ));
  const fixtureMode = async mode => {
    const response = await fetch(`${base}/mock/bilibili-accounts-mode?mode=${mode}`);
    assert.equal(response.ok, true, `set account fixture mode to ${mode}`);
    await command('browsingContext.reload', { context, wait: 'complete' });
    await waitFor("document.documentElement.classList.contains('app-ready')");
    await evaluate("document.getElementById('tab-manage').click()");
  };
  const choose = async (role, value) => evaluate(`(()=>{
    const select=document.getElementById('bili-account-role-${role}');
    select.value=${JSON.stringify(value)};
    select.dispatchEvent(new Event('change',{bubbles:true}));
  })()`);
  const click = async id => {
    const point = JSON.parse(await evaluate(`JSON.stringify((()=>{
      const target=document.getElementById(${JSON.stringify(id)});
      target.scrollIntoView({block:'center',behavior:'instant'});
      const rect=target.getBoundingClientRect();
      return {x:Math.round(rect.left+rect.width/2),y:Math.round(rect.top+rect.height/2)};
    })())`));
    await command('input.performActions', {
      context,
      actions: [{ type: 'pointer', id: 'account-pointer', parameters: { pointerType: 'mouse' }, actions: [
        { type: 'pointerMove', x: point.x, y: point.y, duration: 0 },
        { type: 'pointerDown', button: 0 },
        { type: 'pointerUp', button: 0 },
      ] }],
    });
  };
  const screenshot = async (name, width = 1440, theme = 'dark', target = 'bili-accounts-panel') => {
    await command('browsingContext.setViewport', {
      context, viewport: { width, height: 1100 }, devicePixelRatio: 1,
    });
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme === 'light'});
      (()=>{
        const target=document.getElementById(${JSON.stringify(target)});
        const sticky=[...document.querySelectorAll('.appbar,.tabbar')].reduce((height,node)=>height+node.getBoundingClientRect().height,0);
        window.scrollTo({top:Math.max(0,window.scrollY+target.getBoundingClientRect().top-sticky-12),behavior:'instant'});
      })()`);
    await capture(join(captureDir, name));
  };
  const focusStates = {};

  await fixtureMode('empty');
  await waitFor("document.getElementById('bili-accounts-status').dataset.state==='ready'");
  assert.match(await evaluate("document.getElementById('bili-accounts-list').textContent"), /还没有保存/);
  assert.equal(await evaluate("document.querySelectorAll('#bili-account-roles select').length"), 3);

  await fixtureMode('single-sg');
  await waitFor("document.getElementById('bili-accounts-list').querySelectorAll('.bili-account-card').length===1");
  assert.match(await evaluate("document.getElementById('bili-accounts-list').textContent"), /新加坡投稿节点账号/);
  assert.equal(await evaluate("document.getElementById('bili-account-role-upload').value"), 'sg-account-10');
  assert.equal(await evaluate("document.getElementById('bili-account-role-upload').selectedOptions[0].disabled"), false);
  await screenshot('accounts-single-sg-1440-dark.png');

  await fixtureMode('error');
  await waitFor("document.getElementById('bili-accounts-status').dataset.state==='error'");
  assert.match(await evaluate("document.getElementById('bili-accounts-list').textContent"), /暂时不可用/);
  assert.equal(await evaluate("[...document.querySelectorAll('.bili-account-role-save')].every(button=>button.disabled && button.textContent==='保存')"), true,
    'an initial read failure shows disabled save controls before any role assignment is known');

  await fixtureMode('populated');
  await waitFor("document.getElementById('bili-accounts-list').querySelectorAll('.bili-account-card').length===3");
  assert.equal(await evaluate("document.querySelectorAll('#bili-account-roles select').length"), 3);
  assert.match(await evaluate("document.getElementById('bili-accounts-list').textContent"), /登录失效/);
  assert.equal(await evaluate("document.getElementById('bili-account-role-restream').value"), 'account-10');
  assert.equal(await evaluate("document.getElementById('bili-account-role-upload').value"), 'account-10');
  assert.equal(await evaluate("document.getElementById('bili-account-role-bot').value"), 'account-20');

  // Keep independent role drafts while a fresh server snapshot re-renders the controls.
  await choose('upload', 'account-20');
  await choose('restream', '');
  await click('bili-accounts-refresh');
  await waitFor("!document.getElementById('bili-accounts-refresh').disabled && !document.getElementById('bili-account-role-upload').disabled");
  assert.equal(await evaluate(`(()=>{
    const status=document.getElementById('bili-accounts-status');
    const style=getComputedStyle(status);
    return status.dataset.state==='ready' && status.textContent.includes('已刷新')
      && status.classList.contains('sr-only') && style.display!=='none' && style.visibility==='visible';
  })()`), true, 'ready success status stays available to assistive technology while visually hidden');
  assert.equal(await evaluate('document.activeElement.id'), 'bili-accounts-refresh', 'refresh retains focus on its activating control');
  assert.equal(await evaluate("document.getElementById('bili-account-role-upload').value"), 'account-20', 'upload draft survives refresh');
  assert.equal(await evaluate("document.getElementById('bili-account-role-restream').value"), '', 'restream draft survives refresh');

  await evaluate("document.getElementById('bili-account-role-save-upload').focus();document.getElementById('bili-accounts-refresh').click()");
  await waitFor("!document.getElementById('bili-accounts-refresh').disabled && !document.getElementById('bili-account-role-save-upload').disabled");
  assert.equal(await evaluate('document.activeElement.id'), 'bili-account-role-save-upload', 'readback restores focus to the enabled role save control');

  await click('bili-account-role-save-upload');
  await waitFor("document.getElementById('bili-account-role-status').textContent.includes('用途分配已保存')");
  focusStates.uploadSave = await evaluate('document.activeElement.id || document.activeElement.tagName');
  assert.equal(focusStates.uploadSave, 'bili-account-role-upload', 'saved upload role returns focus to its selector');
  let state = await stats();
  assert.deepEqual(state.data.assignments.at(-1), {
    role: 'upload', account_id: 'account-20', expected_revision: 7,
  });
  assert.equal(await evaluate("document.getElementById('bili-account-role-restream').value"), '', 'saving upload keeps the restream draft');
  assert.equal(await evaluate("document.getElementById('bili-account-role-save-restream').disabled"), false);

  await click('bili-account-role-save-restream');
  await waitFor("document.getElementById('bili-account-role-status').textContent.includes('用途分配已保存') && document.getElementById('bili-account-role-save-restream').disabled");
  focusStates.restreamSave = await evaluate('document.activeElement.id || document.activeElement.tagName');
  assert.equal(focusStates.restreamSave, 'bili-account-role-restream', 'saved restream role returns focus to its selector');
  state = await stats();
  assert.deepEqual(state.data.assignments.at(-1), {
    role: 'restream', account_id: null, expected_revision: 8,
  });
  assert.equal(await evaluate("document.getElementById('bili-account-role-restream').value"), '');
  assert.equal(await evaluate("document.getElementById('bili-account-role-upload').value"), 'account-20');

  // Exercise a cancelled QR attempt and a second attempt that reaches ready and saves.
  await click('bili-account-add');
  await waitFor("document.getElementById('bili-account-login-panel').hidden===false && document.getElementById('bili-account-login-qr').src.startsWith('data:image/svg+xml;base64,') && document.getElementById('bili-account-login-status').dataset.state==='waiting'");
  assert.equal(await evaluate("document.getElementById('bili-account-add').getAttribute('aria-expanded')"), 'true');
  assert.equal(await evaluate("document.getElementById('bili-account-login-qr').hidden"), false);
  await click('bili-account-login-cancel');
  await waitFor("document.getElementById('bili-account-login-panel').hidden===true");
  focusStates.qrCancel = await evaluate('document.activeElement.id || document.activeElement.tagName');
  assert.equal(focusStates.qrCancel, 'bili-account-add', 'QR cancellation returns focus to Add account');
  assert.deepEqual((await stats()).data.cancellations, ['mock-login-1']);

  assert.equal((await fetch(`${base}/mock/bilibili-accounts-login-hold?held=true`)).ok, true);
  await click('bili-account-add');
  await waitFor("document.getElementById('bili-account-login-panel').hidden===false && document.getElementById('bili-account-login-qr').src.startsWith('data:image/svg+xml;base64,') && document.getElementById('bili-account-login-status').dataset.state==='waiting'");
  await screenshot('accounts-qr-waiting-1440-dark.png');
  await screenshot('accounts-qr-waiting-320-light.png', 320, 'light', 'bili-account-login-panel');
  assert.equal((await fetch(`${base}/mock/bilibili-accounts-login-hold?held=false`)).ok, true);
  await waitFor("document.getElementById('bili-account-login-status').dataset.state==='ready'", 7000);
  assert.match(await evaluate("document.getElementById('bili-account-login-identity').textContent"), /扫码示例账号.*UID 40/);
  assert.equal(await evaluate("document.getElementById('bili-account-login-save').hidden"), false);
  await screenshot('accounts-qr-ready-1440-dark.png');
  await screenshot('accounts-qr-ready-320-light.png', 320, 'light', 'bili-account-login-panel');
  await click('bili-account-login-save');
  await waitFor("document.getElementById('bili-account-login-panel').hidden && document.getElementById('bili-accounts-list').textContent.includes('扫码示例账号')");
  focusStates.qrSave = await evaluate('document.activeElement.id || document.activeElement.tagName');
  assert.equal(focusStates.qrSave, 'bili-account-add', 'QR save returns focus to Add account');
  state = await stats();
  assert.deepEqual(state.data.saves.at(-1), { attempt_id: 'mock-login-2', uid: 40 });
  assert.equal(await evaluate("document.getElementById('bili-account-login-qr').hidden"), true);

  await fixtureMode('populated');
  await waitFor("document.getElementById('bili-accounts-list').querySelectorAll('.bili-account-card').length===3");
  const measurements = [];
  for (const width of widths) {
    for (const theme of themes) {
      await command('browsingContext.setViewport', {
        context, viewport: { width, height: 1100 }, devicePixelRatio: 1,
      });
      await evaluate(`document.documentElement.classList.toggle('light-theme',${theme === 'light'});
        (()=>{
          const panel=document.getElementById('bili-accounts-panel');
          const sticky=[...document.querySelectorAll('.appbar,.tabbar')].reduce((height,node)=>height+node.getBoundingClientRect().height,0);
          window.scrollTo({top:Math.max(0,window.scrollY+panel.getBoundingClientRect().top-sticky-12),behavior:'instant'});
        })()`);
      await new Promise(resolve => setTimeout(resolve, 150));
      const layout = JSON.parse(await evaluate(`JSON.stringify((()=>{
        const panel=document.getElementById('bili-accounts-panel');
        const roles=document.querySelector('.bili-account-roles-section').getBoundingClientRect();
        const accounts=document.querySelector('.bili-account-list-section').getBoundingClientRect();
        const targets=[...panel.querySelectorAll('button,select')].filter(node=>node.checkVisibility());
        return {
          pageFits:document.documentElement.scrollWidth<=document.documentElement.clientWidth+1,
          panelFits:panel.scrollWidth<=panel.clientWidth+1,
          allRoles:[...document.querySelectorAll('#bili-account-roles select')].every(node=>node.checkVisibility()),
          targetCount:targets.length,
          minTargetHeight:Math.min(...targets.map(node=>node.getBoundingClientRect().height)),
          minTargetWidth:Math.min(...targets.map(node=>node.getBoundingClientRect().width)),
          undersizedTargets:targets.filter(node=>node.getBoundingClientRect().width<44||node.getBoundingClientRect().height<44).map(node=>({
            id:node.id||node.dataset.accountId,
            width:node.getBoundingClientRect().width,
            height:node.getBoundingClientRect().height,
          })),
          desktopColumns:Math.abs(roles.top-accounts.top)<3,
          mobileStack:roles.top>=accounts.bottom-1,
          panelLeft:panel.getBoundingClientRect().left,
          panelRight:panel.getBoundingClientRect().right,
        };
      })())`));
      assert.equal(layout.pageFits, true, `${width}px ${theme}: page has no horizontal overflow`);
      assert.equal(layout.panelFits, true, `${width}px ${theme}: account panel has no horizontal overflow`);
      assert.equal(layout.allRoles, true, `${width}px ${theme}: all role selectors are visible`);
      assert.ok(layout.targetCount >= 11, `${width}px ${theme}: role, account and header controls are present`);
      assert.ok(layout.minTargetHeight >= 44, `${width}px ${theme}: all visible buttons and selectors meet the 44px target`);
      assert.ok(layout.minTargetWidth >= 44, `${width}px ${theme}: all visible buttons and selectors have a 44px-wide target ${JSON.stringify(layout.undersizedTargets)}`);
      assert.equal(width > 900 ? layout.desktopColumns : layout.mobileStack, true,
        `${width}px ${theme}: account list and role assignments use the responsive layout`);
      measurements.push({ width, theme, ...layout });
      await capture(join(captureDir, `accounts-${width}-${theme}.png`));
    }
  }

  console.log(`Bilibili account keyboard focus after actions: ${JSON.stringify(focusStates)}`);
  console.log('Bilibili account management passed empty/single/error states, role draft refresh and saves, QR cancel/save, and responsive checks at 320, 375, 768 and 1440 px in both themes.');
  return { measurements, focusStates };
}
