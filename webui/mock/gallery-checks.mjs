import assert from 'node:assert/strict';
import { join } from 'node:path';
import { openNotifyPage } from './notify-navigation-tools.mjs';

export async function checkGallery({ base, context, command, evaluate, waitFor, capture, captureDir }) {
  await fetch(`${base}/mock/notify-mode?mode=bot-takeover`);
  await command('browsingContext.reload', { context, wait: 'complete' });
  await waitFor("document.documentElement.classList.contains('app-ready')");
  await evaluate("document.getElementById('tab-notify').click()");
  await waitFor("!document.getElementById('notify-llm-model').disabled");
  await openNotifyPage({ evaluate, waitFor }, 'resources/stickers');
  await waitFor("document.querySelector('.notify-sticker-image-button') !== null");
  assert.equal(await evaluate("document.getElementById('notify-sticker-bulk').hidden"), true);
  assert.equal(await evaluate("document.getElementById('notify-sticker-category-list').textContent.includes('legacy')"), false);
  await evaluate("document.getElementById('notify-sticker-upload-open').click()");
  assert.equal(await evaluate("document.getElementById('notify-sticker-upload-panel').open"), true);
  assert.match(await evaluate("document.getElementById('notify-sticker-upload-destination').textContent"), /常用/);
  await evaluate("document.querySelector('.notify-resource-image-select input').click()");
  await waitFor("!document.getElementById('notify-sticker-bulk').hidden");
  assert.match(await evaluate("document.getElementById('notify-sticker-selected-count').textContent"), /已选 1 张/);
  assert.equal(await evaluate("document.getElementById('notify-sticker-target-category').selectedOptions[0].textContent"), '常用');
  for (const width of [375, 768, 1440]) for (const theme of ['dark', 'light']) {
    await command('browsingContext.setViewport', { context, viewport: { width, height: 1100 }, devicePixelRatio: 1 });
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme === 'light'});document.getElementById('notify-sticker-pack-title').scrollIntoView({block:'start'})`);
    assert.equal(await evaluate('document.documentElement.scrollWidth <= innerWidth + 1'), true);
    await capture(join(captureDir, `gallery-${width}-${theme}.png`));
    await evaluate("document.getElementById('notify-sticker-bulk').scrollIntoView({block:'center'})");
    await capture(join(captureDir, `gallery-upload-${width}-${theme}.png`));
  }
  await evaluate("document.getElementById('notify-sticker-clear-selection').click()");
  assert.equal(await evaluate("document.getElementById('notify-sticker-bulk').hidden"), true);
  assert.equal(await evaluate("document.activeElement.id"), 'notify-sticker-select-page');
  console.log('Gallery browser checks passed: current categories, contextual selection, upload entry, keyboard return, responsive dark/light layouts.');
}
