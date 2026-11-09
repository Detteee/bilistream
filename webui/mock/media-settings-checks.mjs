import assert from 'node:assert/strict';
import { readFile, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { openNotifyPage } from './notify-navigation-tools.mjs';

export async function checkMediaSettings({ base, context, command, evaluate, waitFor, capture, captureDir }) {
  const element = id => `document.getElementById(${JSON.stringify(id)})`;
  const choose = (id, value) => evaluate(`${element(id)}.value=${JSON.stringify(value)};${element(id)}.dispatchEvent(new Event('change',{bubbles:true}))`);
  const pair = (provider, model) => JSON.stringify([provider, model]);
  const key = value => command('input.performActions', { context, actions: [{ type: 'key', id: 'media-keyboard',
    actions: [{ type: 'keyDown', value }, { type: 'keyUp', value }] }] });
  const settings = async () => (await (await fetch(`${base}/api/notify`)).json()).data;
  const writes = async () => (await (await fetch(`${base}/mock/writes`)).json());
  const put = async (path, body) => {
    const response = await fetch(`${base}${path}`, { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
    assert.ok(response.ok, `mock fixture update ${path}`);
  };
  const roleFields = ['model_provider', 'model', 'vision_provider', 'vision_model', 'reply_routes', 'planner_routes'];
  const original = await settings();
  const evidence = [];
  try {
    assert.ok((await fetch(`${base}/mock/notify-mode?mode=bot-takeover`)).ok);
    await put('/api/notify/llm/providers', { expected_revision: original.revision, expected_secret_revision: original.secret_revision,
      providers: [
        { id: 'p1', name: '示例回话提供商 001（用于核对较长名称的换行与完整显示）', base_url: 'https://text.example/v1',
          api_key: 'synthetic-media-key', protocol: 'chat_completions', auth: 'bearer', thinking_format: 'openai',
          models: [{ id: 'media-text', name: '示例文字型号 001', vision: false }] },
        { id: 'media-vision', name: '示例图片提供商 002（用于核对较长名称的换行与完整显示）', base_url: 'https://vision.example/v1',
          api_key: 'synthetic-media-key', protocol: 'chat_completions', auth: 'bearer', thinking_format: 'openai',
          models: [{ id: 'media-image', name: '示例看图型号 002', vision: true }] },
      ] });
    const seeded = await settings();
    await put('/api/notify', { expected_revision: seeded.revision, config: { llm: {
      model_provider: 'p1', model: 'media-text', vision_provider: 'media-vision', vision_model: 'media-image',
      reply_routes: null, planner_routes: [],
    } } });
    await command('browsingContext.reload', { context, wait: 'complete' });
    await waitFor("document.documentElement.classList.contains('app-ready')");
    await evaluate(`${element('tab-notify')}.click()`);
    await waitFor(`!${element('notify-llm-model')}.disabled`);
    await openNotifyPage({ evaluate, waitFor }, 'resources/models');
    const before = (await writes()).length;
    const help = () => evaluate(`${element('notify-llm-model-roles-help')}.textContent`);
    assert.match(await help(), /视频抽帧先由 Image View 模型理解/);
    await choose('notify-llm-model', pair('media-vision', 'media-image'));
    assert.match(await help(), /视频抽帧会直接交给它/);
    await choose('notify-llm-model', pair('p1', 'media-text'));
    await choose('notify-llm-vision-model', '');
    assert.match(await help(), /不读取图片或视频画面.*现有字幕/);
    await choose('notify-llm-vision-model', pair('media-vision', 'media-image'));
    assert.equal((await writes()).length, before, 'role guidance does not send a test or save request');
    assert.equal(await evaluate("document.querySelectorAll('.notify-llm-media-capabilities dt').length"), 3);
    assert.equal(await evaluate(`${element('notify-llm-media-details')}.open`), false);
    await evaluate(`${element('notify-llm-media-details')}.querySelector('summary').focus()`);
    await key('\uE007');
    assert.equal(await evaluate(`${element('notify-llm-media-details')}.open`), true);
    assert.equal(await evaluate(`getComputedStyle(${element('notify-llm-media-details')}.querySelector('summary')).outlineStyle !== 'none'`), true);
    await key('\uE007');
    assert.equal(await evaluate(`${element('notify-llm-media-details')}.open`), false);
    await key('\uE004');
    assert.equal(await evaluate('document.activeElement.id'), 'notify-llm-vision-file');
    assert.equal(await evaluate(`${element('notify-llm-vision-file')}.accept`), 'image/png,image/jpeg,image/gif,image/webp');

    for (const width of [375, 1440]) for (const theme of ['dark', 'light']) {
      await command('browsingContext.setViewport', { context, viewport: { width, height: 1100 }, devicePixelRatio: 1 });
      await evaluate(`document.documentElement.classList.toggle('light-theme',${theme === 'light'});${element('notify-llm-media-details')}.open=false;${element('notify-llm-model-title')}.scrollIntoView({block:'start'});window.scrollBy(0,-110)`);
      await capture(join(captureDir, `media-models-${width}-${theme}.png`));
      assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'), true);
      assert.equal(await evaluate("[...document.querySelectorAll('.notify-llm-role-selected,.notify-llm-media-capabilities dd')].every(node=>node.scrollWidth<=node.clientWidth+1)"), true);
      await evaluate(`${element('notify-llm-media-details')}.querySelector('summary').click();${element('notify-llm-media-title')}.scrollIntoView({block:'start'});window.scrollBy(0,-110)`);
      await capture(join(captureDir, `media-details-${width}-${theme}.png`));
      const measured = JSON.parse(await evaluate(`JSON.stringify((() => {
        const guide = document.querySelector('.notify-llm-media-guide');
        const luminance = color => {
          const channels = color.match(/[\\d.]+/g).slice(0,3).map(Number).map(channel => {
            const value = channel / 255;
            return value <= .04045 ? value / 12.92 : ((value + .055) / 1.055) ** 2.4;
          });
          return channels[0] * .2126 + channels[1] * .7152 + channels[2] * .0722;
        };
        const background = luminance(getComputedStyle(guide).backgroundColor);
        const contrast = selector => {
          const foreground = luminance(getComputedStyle(guide.querySelector(selector)).color);
          return (Math.max(foreground,background)+.05)/(Math.min(foreground,background)+.05);
        };
        return { overflow: document.documentElement.scrollWidth > innerWidth + 1,
          guideContrast: contrast('dd'), detailContrast: contrast('.notify-media-limit p'), summaryContrast: contrast('summary'),
          open: ${element('notify-llm-media-details')}.open };
      })())`));
      assert.equal(measured.overflow, false);
      assert.equal(measured.open, true);
      assert.ok(Math.min(measured.guideContrast, measured.detailContrast, measured.summaryContrast) >= 4.5, `${width}/${theme} media text contrast`);
      evidence.push({ width, theme, ...measured });
    }

    const remoteInput = await command('script.evaluate', { expression: element('notify-llm-vision-file'), target: { context }, awaitPromise: false });
    const sharedId = remoteInput.result.sharedId;
    for (const extension of ['gif', 'webp']) {
      const path = fileURLToPath(new URL(`../../src/notify/llm/picture/fixtures/uniform6.${extension}`, import.meta.url));
      await command('input.setFiles', { context, element: { sharedId }, files: [path] });
      await waitFor(`!${element('notify-llm-vision-test')}.disabled`);
      assert.equal(await evaluate(`${element('notify-llm-vision-result')}.textContent`), '');
      const beforeTest = (await writes()).length;
      await evaluate(`${element('notify-llm-vision-test')}.click()`);
      await waitFor(`${element('notify-llm-vision-result')}.textContent.includes('本地测试夹具')`);
      const submitted = (await writes()).slice(beforeTest);
      assert.equal(submitted.length, 1);
      assert.equal(submitted[0].path, '/api/notify/llm/vision/test');
      assert.deepEqual(submitted[0].patch, { provider_id: 'media-vision', model_id: 'media-image', image_base64: (await readFile(path)).toString('base64') });
      await evaluate(`${element('notify-llm-vision-test')}.scrollIntoView({block:'center'})`);
      await capture(join(captureDir, `media-image-test-${extension}.png`));
    }
    const beforeVideo = (await writes()).length;
    await command('input.setFiles', { context, element: { sharedId }, files: [fileURLToPath(new URL('../../src/notify/llm/video/fixtures/colors.mp4', import.meta.url))] });
    assert.equal(await evaluate(`${element('notify-llm-vision-test')}.disabled`), true);
    assert.equal(await evaluate(`${element('notify-llm-vision-result')}.textContent`), '');
    assert.equal((await writes()).length, beforeVideo, 'video selection cannot invoke the uploaded-image probe');
    assert.equal((await writes()).length, before + 2, 'only the two explicit mock image probes were sent');
    await writeFile(join(captureDir, 'media-result.json'), JSON.stringify({ passed: true, evidence,
      keyboardDisclosure: true, probeFiles: ['gif', 'webp'], videoProbeBlocked: true, automaticWrites: 0 }, null, 2));
    console.log('Compiled media settings: role guidance, keyboard disclosure, native GIF/WebP probes, video exclusion and 375/1440 dark/light geometry/contrast passed.');
  } finally {
    const current = await settings();
    await put('/api/notify/llm/providers', { expected_revision: current.revision, expected_secret_revision: current.secret_revision, providers: original.llm.providers });
    const restored = await settings();
    await put('/api/notify', { expected_revision: restored.revision, config: { llm: Object.fromEntries(roleFields.map(field => [field,
      original.config.llm[field] ?? (field === 'reply_routes' ? null : field === 'planner_routes' ? [] : '')])) } });
    await fetch(`${base}/mock/notify-mode?mode=ok`);
  }
}
