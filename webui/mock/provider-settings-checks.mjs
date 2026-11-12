import assert from 'node:assert/strict';
import { join } from 'node:path';
import { openNotifyPage } from './notify-navigation-tools.mjs';

export async function checkProviderSettings({ base, context, command, evaluate, waitFor, capture, captureDir }) {
  const element = id => `document.getElementById(${JSON.stringify(id)})`;
  const pair = (provider, model) => JSON.stringify([provider, model]);
  const settings = async () => (await (await fetch(`${base}/api/notify`)).json()).data;
  const writes = async () => (await (await fetch(`${base}/mock/writes`)).json());
  const plugins = async () => (await (await fetch(`${base}/mock/shared-stats`)).json()).data.plugins;
  const put = async (path, body) => {
    const response = await fetch(`${base}${path}`, { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
    assert.ok(response.ok, `fixture ${path}`);
  };
  const input = (id, value) => evaluate(`${element(id)}.value=${JSON.stringify(value)};${element(id)}.dispatchEvent(new Event('input',{bubbles:true}))`);
  const key = value => command('input.performActions', { context, actions: [{ type: 'key', id: 'provider-keyboard', actions: [{ type: 'keyDown', value }, { type: 'keyUp', value }] }] });
  const selectRole = async (role, provider, model, append = false) => {
    const opener = element(role === 'vision' ? 'notify-llm-vision-choose' : role === 'planner'
      ? 'notify-llm-planner-choose' : append ? 'notify-llm-model-choose' : 'notify-llm-reply-route-0-choose');
    await evaluate(`${opener}.focus();${opener}.click()`);
    await waitFor(`!${element('notify-llm-provider-browser')}.hidden`);
    await evaluate(`[...${element('notify-llm-provider-browser-list')}.querySelectorAll('button')].find(button=>button.dataset.pair===${JSON.stringify(pair(provider, model))}).click()`);
    await waitFor(`${element('notify-llm-provider-browser')}.hidden`);
  };
  const original = await settings();
  const roles = ['model_provider', 'model', 'vision_provider', 'vision_model', 'reply_routes', 'planner_routes', 'image_generation'];
  try {
    assert.ok((await fetch(`${base}/mock/notify-mode?mode=bot-takeover`)).ok);
    await put('/api/notify/llm/providers', {
      expected_revision: original.revision, expected_secret_revision: original.secret_revision,
      providers: [
        { id: 'p1', name: '直接提供商 · 用于检验长名称的模型目录', base_url: 'https://direct.example/v1', api_key: 'synthetic-media-key',
          protocol: 'chat_completions', auth: 'bearer', thinking_format: 'openai',
          models: [{ id: 'same-model', name: '共用模型名称', context_window: 32000, max_tokens: 8192, vision: true }, { id: 'second-model', name: '第二模型', context_window: 0, max_tokens: 4096 }] },
        { id: 'p2', name: '中转提供商 · 相同模型名与独立身份', base_url: 'https://relay.example/v1', api_key: 'synthetic-media-key',
          protocol: 'responses', auth: 'bearer', thinking_format: 'openai',
          models: [{ id: 'same-model', name: '共用模型名称', context_window: 0, max_tokens: 8192, vision: true }] },
      ],
    });
    let saved = await settings();
    await put('/api/notify', { expected_revision: saved.revision, config: { llm: { model_provider: 'p1', model: 'same-model', vision_provider: 'p2', vision_model: 'same-model', reply_routes: null, planner_routes: [] } } });
    await command('browsingContext.reload', { context, wait: 'complete' });
    await waitFor("document.documentElement.classList.contains('app-ready')");
    await evaluate(`${element('tab-notify')}.click()`);
    await waitFor(`Boolean(${element('notify-llm-provider-edit-p2')}) && !${element('notify-llm-model-choose')}.disabled`);
    await openNotifyPage({evaluate,waitFor},'resources/models');
    assert.equal(await evaluate(`${element('notify-llm-model')}.hidden && ${element('notify-llm-vision-model')}.hidden`), true);
    assert.equal(await evaluate(`${element('notify-llm-provider-list')}.textContent.includes('relay.example') && !${element('notify-llm-provider-list')}.textContent.includes('https://')`), true);

    const initialWrites = (await writes()).length;
    await evaluate(`${element('notify-llm-model-choose')}.focus();${element('notify-llm-model-choose')}.click()`);
    await waitFor(`document.activeElement.id==='notify-llm-provider-browser-search'`);
    await input('notify-llm-provider-browser-search', '中转');
    assert.equal(await evaluate(`${element('notify-llm-provider-browser-list')}.querySelectorAll('[role="option"]').length`), 1);
    await key('\uE00C');
    await waitFor(`${element('notify-llm-provider-browser')}.hidden`);
    await waitFor(`document.activeElement.id==='notify-llm-model-choose'`);
    assert.equal(await evaluate('document.activeElement.id'), 'notify-llm-model-choose');
    await selectRole('reply', 'p2', 'same-model');
    assert.equal((await writes()).length, initialWrites);
    await evaluate(`${element('notify-llm-save-config')}.click()`);
    await waitFor(`${element('notify-llm-save-config')}.disabled && !${element('notify-llm-model-choose')}.disabled`);
    saved = await settings();
    assert.equal(saved.config.llm.model_provider, 'p2');
    assert.equal(saved.config.llm.model, 'same-model');
    assert.deepEqual(saved.config.llm.reply_routes, [{ provider_id: 'p2', model_id: 'same-model' }]);

    await selectRole('reply', 'p1', 'same-model');
    await evaluate(`${element('notify-llm-provider-edit-p1')}.click()`);
    assert.equal(await evaluate("document.querySelector('#notify-llm-provider-card-p1 .notify-llm-provider-details').open"), false);
    assert.equal(await evaluate(`${element('notify-llm-model-row-p1-0')}.open`), true);
    await evaluate(`${element('notify-llm-model-row-p1-1')}.querySelector('summary').click()`);
    await waitFor(`${element('notify-llm-model-row-p1-1')}.open && !${element('notify-llm-model-row-p1-0')}.open`);
    await input('notify-llm-model-ctx-p1-1', 'wrong');
    const beforeInvalid = (await writes()).length;
    await evaluate(`${element('notify-llm-provider-save-p1')}.click()`);
    assert.equal((await writes()).length, beforeInvalid);
    assert.equal(await evaluate(`${element('notify-llm-model-ctx-p1-1')}.value`), 'wrong');
    assert.equal(await evaluate('document.activeElement.id'), 'notify-llm-model-ctx-p1-1');
    await input('notify-llm-model-ctx-p1-1', '64k');
    await input('notify-llm-provider-name-p1', '直接提供商 · 保存后的目录');

    saved = await settings();
    await put('/api/notify', { expected_revision: saved.revision, config: { llm: { comment_live: !saved.config.llm.comment_live } } });
    await evaluate(`${element('notify-llm-provider-save-p1')}.click()`);
    await waitFor(`${element('notify-llm-provider-result')}.textContent.includes('另一个页签')`);
    assert.equal(await evaluate(`${element('notify-llm-model-ctx-p1-1')}.value`), '64k');
    assert.equal(await evaluate(`${element('notify-llm-provider-name-p1')}.value`), '直接提供商 · 保存后的目录');
    await waitFor(`${element('notify-llm-conflict-current')} && !${element('notify-llm-conflict-current')}.hidden`);
    saved = await settings();
    const comparison = JSON.parse(await evaluate(`${element('notify-llm-conflict-current')}.querySelector('pre').textContent`));
    assert.deepEqual(comparison['回话路由组'], saved.config.llm.reply_routes);
    assert.equal(Object.hasOwn(comparison,'生图规划路由组'),false);
    assert.equal(Object.hasOwn(comparison,'图片生成'),false);
    assert.equal(await evaluate(`${element('notify-llm-model')}.value`), pair('p1', 'same-model'));
    const beforeRetry=(await writes()).length;
    await evaluate(`window.confirm=()=>false;${element('notify-llm-provider-save-p1')}.click()`);
    assert.equal((await writes()).length,beforeRetry,'conflict confirmation cancellation never writes');
    await evaluate('window.confirm=()=>true');
    await evaluate(`${element('notify-llm-provider-save-p1')}.click()`);
    await waitFor(`${element('notify-llm-provider-result')}.textContent.includes('已保存')`);
    assert.equal(await evaluate(`${element('notify-llm-model')}.value`), pair('p1', 'same-model'));
    saved = await settings();
    assert.equal(saved.config.llm.model_provider, 'p2');
    assert.equal(saved.llm.providers.find(provider => provider.id === 'p1').models[1].context_window, 64000);

    const beforePreset = (await writes()).length;
    await evaluate(`${element('notify-llm-provider-add')}.click()`);
    await input('notify-llm-provider-browser-search', 'Google');
    await evaluate(`${element('notify-llm-provider-google-preset')}.click()`);
    assert.equal(await evaluate(`${element('notify-llm-model-ctx-__new__-0')}.value`), '');
    assert.equal((await writes()).length, beforePreset);
    await evaluate('window.confirm=()=>false');
    await evaluate(`${element('notify-llm-provider-cancel-__new__')}.click()`);
    assert.equal(await evaluate(`Boolean(${element('notify-llm-provider-name-__new__')})`), true);
    await evaluate('window.confirm=()=>true');
    await evaluate(`${element('notify-llm-provider-cancel-__new__')}.click()`);

    const beforeRoutes = (await writes()).length;
    await selectRole('reply', 'p1', 'second-model', true);
    await selectRole('reply', 'p2', 'same-model', true);
    await evaluate(`${element('notify-llm-reply-route-2-up')}.click();${element('notify-llm-reply-route-1-up')}.click()`);
    assert.equal(await evaluate('document.activeElement.id'), 'notify-llm-reply-route-0-choose');
    await evaluate(`${element('notify-llm-reply-route-1-remove')}.click()`);
    assert.equal((await writes()).length, beforeRoutes, 'route draft editing never writes');
    await evaluate(`${element('notify-llm-save-config')}.click()`);
    await waitFor(`${element('notify-llm-save-config')}.disabled && !${element('notify-llm-model-choose')}.disabled`);
    saved = await settings();
    const replyRoutes = [{ provider_id: 'p2', model_id: 'same-model' }, { provider_id: 'p1', model_id: 'second-model' }];
    const plannerRoutes = [{ provider_id: 'p1', model_id: 'second-model' }, { provider_id: 'p1', model_id: 'same-model' }];
    assert.deepEqual(saved.config.llm.reply_routes, replyRoutes);
    assert.deepEqual(saved.config.llm.planner_routes, []);
    assert.equal(saved.config.llm.vision_provider, 'p2');
    await command('browsingContext.reload', { context, wait: 'complete' });
    await waitFor("document.documentElement.classList.contains('app-ready')");
    await evaluate(`${element('tab-notify')}.click()`);
    await waitFor(`Boolean(${element('notify-llm-reply-route-1-choose')})`);
    await openNotifyPage({evaluate,waitFor},'resources/models');
    for (const [role, routes] of [['reply', replyRoutes]]) {
      const values = JSON.parse(await evaluate(`JSON.stringify([...${element(`notify-llm-${role}-routes`)}.children].map(row=>JSON.parse(row.dataset.routePair)))`));
      assert.deepEqual(values, routes.map(route => [route.provider_id, route.model_id]));
    }
    await evaluate("document.querySelector('[data-plugin-open=\"image-generation\"]').click()");
    await waitFor(`!${element('notify-plugin-image-config')}.hidden`);
    for(const model of ['same-model','second-model'])await evaluate(`${element('notify-plugin-image-route-choice')}.value=${JSON.stringify(pair('p1',model))};${element('notify-plugin-image-route-add')}.click()`);
    await evaluate(`${element('notify-plugin-image-routes')}.querySelector('[data-action="down"]').click()`);
    await evaluate(`${element('notify-plugin-image-provider')}.value='p2';${element('notify-plugin-image-provider')}.dispatchEvent(new Event('change',{bubbles:true}))`);
    await input('notify-plugin-image-model', 'example-image-model');
    await input('notify-plugin-image-hourly', '5');
    const beforeImage = (await writes()).length;
    await evaluate(`${element('notify-plugin-image-save')}.click()`);
    await waitFor(`${element('notify-plugin-image-message')}.textContent.includes('设置已保存')`);
    assert.equal((await writes()).length, beforeImage + 1, 'image setup only saves config and never calls an image model');
    saved = await settings();
    assert.deepEqual((await plugins()).plugins.find(plugin=>plugin.id==='image-generation').settings, { planner_routes:plannerRoutes,provider_id: 'p2', model_id: 'example-image-model', per_group_hourly: 5 });
    assert.deepEqual(saved.config.llm.reply_routes, replyRoutes);
    assert.deepEqual(saved.config.llm.planner_routes, []);
    assert.equal(saved.llm.providers.some(provider => provider.models.some(model => model.id === 'example-image-model')), false);

    for (const width of [1440, 375]) for (const theme of ['dark', 'light']) {
      await command('browsingContext.setViewport', { context, viewport: { width, height: 1100 }, devicePixelRatio: 1 });
      await openNotifyPage({evaluate,waitFor},'resources/models');
      await evaluate(`document.documentElement.classList.toggle('light-theme',${theme === 'light'});${element('notify-llm-model-title')}.scrollIntoView({block:'start'});window.scrollBy(0,-110)`);
      assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'), true);
      await capture(join(captureDir, `provider-roles-${width}-${theme}.png`));
      await openNotifyPage({evaluate,waitFor},'resources/plugins');
      await evaluate(`${element('notify-plugin-image-config')}.scrollIntoView({block:'start'});window.scrollBy(0,-110)`);
      assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'), true);
      await capture(join(captureDir, `provider-image-${width}-${theme}.png`));
      await openNotifyPage({evaluate,waitFor},'resources/models');
      await evaluate(`${element('notify-llm-provider-title')}.scrollIntoView({block:'start'});window.scrollBy(0,-110)`);
      await capture(join(captureDir, `provider-directory-${width}-${theme}.png`));
      await evaluate(`${element('notify-llm-model-choose')}.focus();${element('notify-llm-model-choose')}.click()`);
      await waitFor(`!${element('notify-llm-provider-browser')}.hidden`);
      assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'), true);
      await capture(join(captureDir, `provider-picker-${width}-${theme}.png`));
      await evaluate(`${element('notify-llm-provider-browser-close')}.click()`);
      await evaluate(`${element('notify-llm-provider-edit-p1')}.click();${element('notify-llm-model-row-p1-0')}.scrollIntoView({block:'center'})`);
      assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'), true);
      await capture(join(captureDir, `provider-editor-${width}-${theme}.png`));
      await evaluate(`${element('notify-llm-provider-cancel-p1')}.click()`);
    }
    console.log('Compiled provider settings: ordered reply routes, independent image plugin routes/settings, exact pairs/search/Escape, independent saves, strict capacity, conflict draft retention and 375/1440 light/dark passed.');
  } finally {
    const current = await settings();
    await put('/api/notify/llm/providers', { expected_revision: current.revision, expected_secret_revision: current.secret_revision, providers: original.llm.providers });
    const restored = await settings();
    await put('/api/notify', { expected_revision: restored.revision, config: { llm: Object.fromEntries(roles.map(role => [role,
      original.config.llm[role] ?? (role === 'reply_routes' ? null : role === 'planner_routes' ? [] : '')])) } });
    assert.ok((await fetch(`${base}/mock/notify-mode?mode=ok`)).ok);
  }
}
