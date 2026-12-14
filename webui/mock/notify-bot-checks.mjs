import assert from 'node:assert/strict';
import { join } from 'node:path';
import { openNotifyPage } from './notify-navigation-tools.mjs';

// Compiled UI: preference/current owner, incomplete sync, and a refused editor
// save. Synthetic data only; mock status carries no identities or credentials.
export async function checkNotifyBot({ base, context, command, evaluate, waitFor, capture, captureDir }) {
  const el = id => `document.getElementById(${JSON.stringify(id)})`;
  const open = async mode => {
    assert.ok((await fetch(`${base}/mock/notify-mode?mode=${mode}`)).ok);
    await command('browsingContext.reload', { context, wait: 'complete' });
    await waitFor("document.documentElement.classList.contains('app-ready')");
    await evaluate(`${el('tab-notify')}.click()`);
    await waitFor(`${el('notify-status')}.textContent.includes('版本 14')`);
    await openNotifyPage({ evaluate, waitFor }, 'notifications/account');
  };
  try {
    for (const mode of ['bot-takeover', 'bot-pending']) {
      await open(mode);
      assert.equal(await evaluate(`${el('notify-node-select')}.value`), 'example-primary');
      const text = await evaluate(`${el('notify-status')}.textContent`);
      assert.equal(await evaluate(`${el('notify-bot-readiness')}.open`), false);
      assert.match(text, /设置保存节点/);
      assert.match(text, /凭据就绪节点/);
      assert.doesNotMatch(text, /可发送节点/);
      assert.match(text, /example-old：尚未确认助手同步能力/);
      if (mode === 'bot-takeover') {
        assert.match(text, /发送节点example-backup（本节点）/);
        assert.match(text, /模型、知识与记忆已就绪/);
      } else {
        assert.match(text, /等待版本 15/);
        assert.match(text, /@ 与引用回复暂缓/);
      }
      await evaluate(`${el('notify-bot-readiness')}.querySelector('summary').click()`);
      assert.equal(await evaluate(`${el('notify-bot-readiness')}.open`), true);
      for (const theme of ['dark', 'light']) {
        await evaluate(`document.documentElement.classList.toggle('light-theme', ${theme === 'light'})`);
        for (const width of [375, 1440]) {
          await command('browsingContext.setViewport', { context, viewport: { width, height: 1000 }, devicePixelRatio: 1 });
          await evaluate(`${el('notify-node-title')}.scrollIntoView({block:'start'})`);
          assert.equal(await evaluate('document.documentElement.scrollWidth <= innerWidth'), true,
            `bot readiness overflow ${mode}/${theme}/${width}`);
          assert.equal(await evaluate(`[...${el('notify-status')}.children].every(row => {
            const value = row.querySelector('.cluster-node-meta-value');
            return !value || value.scrollWidth <= value.clientWidth + 1;
          })`), true, `bot status text wraps ${mode}/${theme}/${width}`);
          await capture(join(captureDir, `${mode}-${theme}-${width}.png`));
        }
      }
    }
    await open('bot-not-owner');
    await openNotifyPage({ evaluate, waitFor }, 'resources/models');
    await waitFor(`${el('notify-llm-management-text')}.textContent.includes('example-primary')`);
    assert.equal(await evaluate(`${el('notify-llm-decide-save')}.disabled`), true);
    await open('bot-takeover');
    await openNotifyPage({ evaluate, waitFor }, 'resources/models');
    await waitFor(`!${el('notify-llm-decide-key')}.disabled`);
    await evaluate(`${el('notify-llm-decide-key')}.value='fixture-judge-draft';
      ${el('notify-llm-decide-key')}.dispatchEvent(new Event('input',{bubbles:true}));
      ${el('notify-llm-decide-threshold')}.value='61';
      ${el('notify-llm-decide-threshold')}.dispatchEvent(new Event('input',{bubbles:true}))`);
    assert.ok((await fetch(`${base}/mock/notify-mode?mode=bot-not-owner`)).ok);
    await evaluate(`${el('notify-llm-decide-save')}.click()`);
    await waitFor(`!${el('notify-llm-decide-error')}.hidden`);
    assert.equal(await evaluate(`${el('notify-llm-decide-key')}.value`), 'fixture-judge-draft');
    assert.equal(await evaluate(`${el('notify-llm-decide-threshold')}.value`), '61');
    assert.match(await evaluate(`${el('notify-llm-decide-error')}.textContent`), /保存节点或成员版本已变化.*草稿已保留.*重新读取/);
    assert.equal(await evaluate(`${el('view-notify')}.textContent.includes('fixture-judge-draft')`), false);
    console.log('Bot failover panel: proactive writer guidance, race refusal with draft retention, and 375/1440 dark/light passed.');
  } finally {
    await fetch(`${base}/mock/notify-mode?mode=ok`);
  }
}
