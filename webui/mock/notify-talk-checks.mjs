import assert from 'node:assert/strict';
import { join } from 'node:path';
import { openNotifyPage } from './notify-navigation-tools.mjs';

// Real compiled controls over the existing local HTTP fixture. No model calls.
export async function checkNotifyTalk({ base, context, command, evaluate, waitFor, capture, captureDir }) {
  const el = id => `document.getElementById(${JSON.stringify(id)})`;
  const edit = async (id, value) => evaluate(`${el(id)}.value=${JSON.stringify(String(value))};${el(id)}.dispatchEvent(new Event('input',{bubbles:true}))`);
  const key = async value => command('input.performActions', { context, actions: [{ type: 'key', id: 'talk-keyboard', actions: [{ type: 'keyDown', value }, { type: 'keyUp', value }] }] });
  const open = async mode => {
    assert.ok((await fetch(`${base}/mock/notify-mode?mode=${mode}`)).ok);
    await command('browsingContext.reload', { context, wait: 'complete' });
    await waitFor("document.documentElement.classList.contains('app-ready')");
    await evaluate(`${el('tab-notify')}.click()`);
    await waitFor(`${el('notify-llm-talk-value')}.value === '50' || ${el('notify-llm-talk-value')}.value === '73'`);
    await openNotifyPage({ evaluate, waitFor }, 'assistants/qq');
    if (mode === 'bot-not-owner') {
      await waitFor(`${el('notify-llm-management-text')}.textContent.includes('example-primary')`);
      await waitFor(`${el('notify-llm-talk-range')}.disabled`);
    } else {
      await waitFor(`!${el('notify-llm-talk-range')}.disabled`);
    }
  };
  try {
    await open('ok');
    assert.equal(await evaluate(`${el('notify-llm-talk-advanced')}.open`), false);
    assert.equal(await evaluate(`${el('notify-llm-reply-limit-enabled')}.checked`), false);
    assert.equal(await evaluate(`${el('notify-llm-reply-limit')}.disabled`), true);
    await evaluate(`${el('notify-llm-talk-range')}.focus()`);
    await key('\uE010'); // End
    assert.equal(await evaluate(`${el('notify-llm-talk-value')}.value`), '100');
    await key('\uE012'); // ArrowLeft
    assert.equal(await evaluate(`${el('notify-llm-talk-value')}.value`), '99');
    await key('\uE011'); // Home
    assert.equal(await evaluate(`${el('notify-llm-talk-value')}.value`), '0');
    assert.match(await evaluate(`${el('notify-llm-talk-help')}.textContent`), /不主动插话.*仍由 Jev/);
    await edit('notify-llm-talk-value', 73);
    assert.equal(await evaluate(`${el('notify-llm-talk-range')}.value`), '73');
    await evaluate(`${el('notify-llm-switch-auto')}.click()`);
    assert.equal(await evaluate(`${el('notify-llm-talk-value')}.disabled`), true);
    assert.equal(await evaluate(`${el('notify-llm-talk-value')}.value`), '73');
    await evaluate(`${el('notify-llm-switch-auto')}.click()`);
    assert.equal(await evaluate(`${el('notify-llm-talk-value')}.disabled`), false);
    await evaluate(`${el('notify-llm-talk-advanced')}.querySelector('summary').click()`);
    await edit('notify-llm-post-bot-seconds', 180);
    await evaluate(`${el('notify-llm-reply-limit-enabled')}.click()`);
    await edit('notify-llm-reply-limit', 123);
    await evaluate(`${el('notify-llm-reply-limit-enabled')}.click()`);
    assert.equal(await evaluate(`${el('notify-llm-reply-limit')}.value`), '123');
    await evaluate(`${el('notify-llm-reply-limit-enabled')}.click()`);
    await evaluate(`${el('notify-llm-save-config')}.click()`);
    await waitFor(`${el('notify-llm-config-result')}.textContent==='共用AI设置已保存' && ${el('notify-llm-talk-value')}.value==='73'`);
    const saved = await (await fetch(`${base}/api/notify`)).json();
    assert.equal(saved.data.config.llm.talk, 73);
    assert.equal(saved.data.config.llm.post_bot_judge_secs, 180);
    assert.equal(saved.data.config.llm.reply_tasks_per_hour, 123);
    for (const theme of ['dark', 'light']) {
      await evaluate(`document.documentElement.classList.toggle('light-theme', ${theme === 'light'})`);
      for (const width of [375, 1440]) {
        await command('browsingContext.setViewport', { context, viewport: { width, height: 1050 }, devicePixelRatio: 1 });
        await openNotifyPage({ evaluate, waitFor }, 'assistants/qq');
        await evaluate(`${el('notify-llm-gate-title')}.scrollIntoView({block:'start'}); window.scrollBy(0,-120)`);
        assert.equal(await evaluate('document.documentElement.scrollWidth <= innerWidth'), true, `talk layout ${theme}/${width}`);
        assert.equal(await evaluate(`(()=>{const range=${el('notify-llm-talk-range')}.getBoundingClientRect(),number=${el('notify-llm-talk-value')}.getBoundingClientRect();return range.width>90&&range.right<number.left&&number.right<=innerWidth})()`), true);
        await capture(join(captureDir, `talk-${theme}-${width}.png`));
        await openNotifyPage({ evaluate, waitFor }, 'resources/models');
        await evaluate(`${el('notify-llm-decide-title')}.scrollIntoView({block:'start'}); window.scrollBy(0,-120)`);
        assert.equal(await evaluate('document.documentElement.scrollWidth <= innerWidth'), true, `judge layout ${theme}/${width}`);
        await capture(join(captureDir, `talk-judge-${theme}-${width}.png`));
      }
    }
    await openNotifyPage({ evaluate, waitFor }, 'assistants/qq');
    await evaluate(`${el('notify-llm-talk-migration-dismiss')}.click()`);
    assert.equal(await evaluate(`${el('notify-llm-talk-migration')}.hidden`), true);
    await openNotifyPage({ evaluate, waitFor }, 'resources/models');
    await evaluate(`${el('notify-llm-decide-hourly-enabled')}.click()`);
    assert.equal(await evaluate(`${el('notify-llm-decide-per-hour')}.disabled`), true);
    assert.equal(await evaluate(`${el('notify-llm-decide-per-hour')}.value`), '60');
    await evaluate(`${el('notify-llm-decide-save')}.click()`);
    await waitFor(`${el('notify-llm-decide-result')}.textContent==='已保存'`);
    const judge = await (await fetch(`${base}/api/notify`)).json();
    assert.equal(judge.data.llm.decide.hourly_limit_enabled, false);
    assert.equal(judge.data.llm.decide.per_hour, 60);
    await evaluate(`${el('notify-llm-decide-hourly-enabled')}.click()`);
    assert.equal(await evaluate(`${el('notify-llm-decide-per-hour')}.value`), '60');
    await open('bot-not-owner');
    assert.equal(await evaluate(`${el('notify-llm-talk-migration')}.hidden`), true, 'acknowledged version notice stays hidden');
    assert.equal(await evaluate(`${el('notify-llm-talk-value')}.readOnly`), true);
    assert.equal(await evaluate(`${el('notify-llm-save-config')}.disabled`), true);
    const readonlyWrites = (await (await fetch(`${base}/mock/writes`)).json()).length;
    await evaluate(`${el('notify-llm-save-config')}.click()`);
    assert.equal((await (await fetch(`${base}/mock/writes`)).json()).length, readonlyWrites, 'readonly click sends no write');
    await open('bot-takeover');
    await evaluate(`${el('notify-llm-talk-advanced')}.querySelector('summary').click()`);
    await edit('notify-llm-talk-value', 86);
    await edit('notify-llm-post-bot-seconds', 240);
    assert.ok((await fetch(`${base}/mock/notify-mode?mode=bot-not-owner`)).ok);
    const beforeRefusal = (await (await fetch(`${base}/mock/writes`)).json()).length;
    const sharedCalls = async () => (await (await fetch(`${base}/mock/shared-stats`)).json()).data.calls.filter(call => call.kind === 'write');
    const attempts = (await sharedCalls()).length;
    await evaluate(`${el('notify-llm-save-config')}.click()`);
    await waitFor(`!${el('notify-llm-config-error')}.hidden && !${el('notify-llm-save-config')}.disabled`);
    const refused = (await sharedCalls()).slice(attempts);
    assert.equal(refused.length, 1);
    assert.equal(refused[0].operation, 'config');
    assert.equal(refused[0].binding.writer, 'example-backup');
    assert.equal(refused[0].payload.config.llm.talk, 86);
    assert.equal(refused[0].payload.config.llm.post_bot_judge_secs, 240);
    assert.equal((await (await fetch(`${base}/mock/writes`)).json()).length, beforeRefusal);
    assert.equal(await evaluate(`${el('notify-llm-talk-value')}.value`), '86');
    assert.equal(await evaluate(`${el('notify-llm-post-bot-seconds')}.value`), '240');
    assert.match(await evaluate(`${el('notify-llm-config-error')}.textContent`), /草稿已保留/);
    console.log('Continuous participation: keyboard, numeric entry, master/limit draft retention, save/readback, refused-save drafts, 375/1440 dark/light passed.');
  } finally {
    await fetch(`${base}/mock/notify-mode?mode=ok`);
  }
}
