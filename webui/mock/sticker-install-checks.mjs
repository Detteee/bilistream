import assert from 'node:assert/strict';
import { join } from 'node:path';
import { writeFile } from 'node:fs/promises';
import { openNotifyPage } from './notify-navigation-tools.mjs';

export async function checkStickerInstall({ base, context, command, evaluate, waitFor, capture, captureDir,
  holdNextStickerInstall, stickerInstallHeld, resumeStickerInstall }) {
  const element = id => `document.getElementById(${JSON.stringify(id)})`;
  const gallery = async () => (await (await fetch(`${base}/api/notify/llm/stickers`)).json()).data;
  const writes = async () => (await (await fetch(`${base}/mock/writes`)).json()).filter(row => row.path === '/api/notify/llm/stickers/install');
  await fetch(`${base}/mock/notify-mode?mode=bot-takeover`);
  await command('browsingContext.reload', { context, wait: 'complete' });
  await waitFor("document.documentElement.classList.contains('app-ready')");
  await evaluate(`${element('tab-notify')}.click()`);
  await waitFor(`!${element('notify-llm-model')}.disabled`);
  await openNotifyPage({ evaluate, waitFor }, 'resources/stickers');
  await evaluate("document.querySelector('[data-sticker-tab=\"market\"]').click()");
  await evaluate(`${element('notify-sticker-community-refresh')}.click()`);
  await waitFor(`${element('notify-sticker-community-list')}.querySelector('button') !== null`);
  const before = await gallery();
  const beforeWrites = (await writes()).length;
  assert.match(await evaluate(`${element('notify-sticker-market')}.textContent`), /512 MiB/);
  assert.match(await evaluate(`${element('notify-sticker-market')}.textContent`), /128 MiB/);
  holdNextStickerInstall();
  await evaluate(`${element('notify-sticker-community-list')}.querySelector('button').click()`);
  await waitFor(`${element('notify-sticker-result')}.textContent.includes('正在下载')`);
  assert.equal(await evaluate(`${element('notify-sticker-result')}.getBoundingClientRect().height>0`), true);
  for (let index = 0; !stickerInstallHeld() && index < 100; index++) await new Promise(resolve => setTimeout(resolve, 20));
  assert.equal(stickerInstallHeld(), true);
  assert.equal(await evaluate(`${element('notify-sticker-community-list')}.querySelector('button').disabled`), true);
  await evaluate(`${element('notify-sticker-community-list')}.querySelector('button').click()`);
  assert.equal((await writes()).length, beforeWrites);
  for (const width of [375, 1440]) for (const theme of ['dark', 'light']) {
    await command('browsingContext.setViewport', { context, viewport: { width, height: 1100 }, devicePixelRatio: 1 });
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme === 'light'});${element('notify-sticker-result')}.scrollIntoView({block:'center'})`);
    await capture(join(captureDir, `sticker-install-pending-${width}-${theme}.png`));
    assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'), true);
    assert.equal(await evaluate(`(() => {const box=${element('notify-sticker-result')}.getBoundingClientRect();return box.height>0&&box.top>=110&&box.bottom<innerHeight-100;})()`), true);
  }
  await resumeStickerInstall();
  await waitFor(`${element('notify-sticker-result')}.textContent.includes('安装完成')`);
  const after = await gallery();
  assert.equal((await writes()).length, beforeWrites + 1);
  assert.deepEqual(after.rules, before.rules);
  assert.ok(after.packs.some(pack => pack.id === 'community-reactions'));
  assert.equal(await evaluate(`${element('notify-sticker-error')}.hidden`), true);
  await evaluate("document.querySelector('[data-sticker-tab=\"market\"]').click()");
  await evaluate(`${element('notify-sticker-github-repo')}.value='example/reactions';${element('notify-sticker-github-ref')}.value='main';${element('notify-sticker-github-subpath')}.value='.';${element('notify-sticker-github-install')}.click()`);
  await waitFor(`${element('notify-sticker-result')}.textContent.includes('安装完成')`);
  await evaluate("document.querySelector('[data-sticker-tab=\"market\"]').click()");
  await evaluate(`${element('notify-sticker-github-install')}.click()`);
  await waitFor(`!${element('notify-sticker-error')}.hidden`);
  assert.equal(await evaluate(`${element('notify-sticker-result')}.textContent`), '');
  assert.match(await evaluate(`${element('notify-sticker-error')}.textContent`), /已存在/);
  assert.equal(await evaluate(`${element('notify-sticker-github-repo')}.value`), 'example/reactions');
  assert.deepEqual((await gallery()).rules, before.rules);
  await writeFile(join(captureDir, 'sticker-install-result.json'), JSON.stringify({ passed: true, pendingVisible: true,
    duplicateClickBlocked: true, rulesPreserved: true, staleSuccessCleared: true, themes: ['dark', 'light'], widths: [375, 1440] }, null, 2));
  console.log('Compiled sticker install: pending/busy, successful readback, unchanged rules, conflict feedback and 375/1440 themes passed.');
}
