import assert from 'node:assert/strict';
import { join } from 'node:path';

export async function checkSettingsEditors({ base, context, command, evaluate, waitFor, capture, captureDir, failNextKnowledgeRead }) {
  const element = id => `document.getElementById(${JSON.stringify(id)})`;
  const mode = async value => assert.ok((await fetch(`${base}/mock/notify-mode?mode=${value}`)).ok);
  const input = async (id, value) => evaluate(`${element(id)}.value=${JSON.stringify(value)};${element(id)}.dispatchEvent(new Event('input',{bubbles:true}))`);
  const open = async value => {
    await mode(value);
    await command('browsingContext.reload', { context, wait: 'complete' });
    await waitFor("document.documentElement.classList.contains('app-ready')");
    await evaluate(`${element('tab-notify')}.click()`);
    await waitFor(`${element('notify-llm-management-text')}.textContent.includes(${JSON.stringify(value === 'bot-no-writer' ? '等待' : value === 'bot-not-owner' ? 'example-primary' : '本节点')})`);
    await evaluate(`${element('notify-llm-tab-knowledge')}.click()`);
  };
  const writes = async () => (await (await fetch(`${base}/mock/writes`)).json());
  const knowledgeWrites = async () => (await writes()).filter(item => item.path?.startsWith('/api/notify/llm/knowledge'));
  const clickFirst = async () => evaluate("[...document.querySelectorAll('#notify-llm-knowledge-list button')].find(button=>button.textContent==='打开').click()");
  const openFirst = async () => {
    await clickFirst();
    await waitFor(`!${element('notify-llm-knowledge-editor')}.hidden && ${element('notify-llm-knowledge-editor-body')}.value.length>0`);
  };
  const refreshStatus = async () => {
    await evaluate(`${element('notify-refresh-btn')}.click()`);
    await waitFor(`!${element('notify-refresh-btn')}.disabled`);
  };
  try {
    await open('bot-takeover');
    const beforeFailedRead = (await writes()).length;
    assert.equal(await evaluate(`${element('notify-llm-knowledge-editor')}.hidden`), true);
    failNextKnowledgeRead();
    await clickFirst();
    await waitFor(`!${element('notify-llm-knowledge-operation-error')}.hidden`);
    assert.equal(await evaluate(`${element('notify-llm-knowledge-editor')}.hidden`), true);
    assert.equal(await evaluate(`${element('notify-llm-knowledge-operation-error')}.textContent`), '文档读取失败，请稍后重试。');
    assert.equal(await evaluate(`${element('notify-llm-knowledge-operation-error')}.getBoundingClientRect().height>0`), true);
    assert.equal((await writes()).length, beforeFailedRead);
    await command('browsingContext.setViewport', { context, viewport: { width: 1440, height: 1100 }, devicePixelRatio: 1 });
    await evaluate(`${element('notify-llm-knowledge-operation-error')}.scrollIntoView({block:'center'})`);
    await capture(join(captureDir, 'knowledge-initial-read-error.png'));
    await openFirst();
    assert.equal(await evaluate(`${element('notify-llm-knowledge-operation-error')}.hidden`), true);
    assert.equal(await evaluate(`${element('notify-llm-knowledge-operation-error')}.textContent`), '');
    assert.equal((await writes()).length, beforeFailedRead);
    console.log('Compiled initial knowledge Open: one-shot GET 503 displayed outside the hidden editor; retry cleared the error and loaded the document; no write requests.');

    await open('bot-not-owner');
    const beforeRead = (await knowledgeWrites()).length;
    assert.equal(await evaluate(`${element('notify-llm-knowledge-new')}.disabled`), true);
    assert.equal(await evaluate(`${element('notify-llm-knowledge-filter')}.disabled`), false);
    await openFirst();
    assert.equal(await evaluate(`${element('notify-llm-knowledge-editor-save')}.disabled`), true);
    assert.equal(await evaluate(`${element('notify-llm-knowledge-editor-body')}.readOnly`), true);
    assert.equal(await evaluate("[...document.querySelectorAll('#notify-llm-knowledge-list a')].some(link=>link.hasAttribute('download'))"), true);
    assert.equal((await knowledgeWrites()).length, beforeRead);
    await open('bot-no-writer');
    assert.equal(await evaluate(`${element('notify-llm-knowledge-new')}.disabled`), true);
    await openFirst();
    assert.equal(await evaluate(`${element('notify-llm-knowledge-editor-save')}.disabled`), true);

    await open('bot-takeover');
    await openFirst();
    const original = await evaluate(`${element('notify-llm-knowledge-editor-body')}.value`);
    const draft = `${original}\n保留这段尚未保存的修改。`;
    await input('notify-llm-knowledge-editor-body', draft);
    await mode('bot-not-owner');
    await refreshStatus();
    await waitFor(`${element('notify-llm-management-text')}.textContent.includes('example-primary')`);
    assert.equal(await evaluate(`${element('notify-llm-knowledge-editor-body')}.value`), draft);
    assert.equal(await evaluate(`${element('notify-llm-knowledge-editor-save')}.disabled`), true);
    await mode('bot-takeover');
    await refreshStatus();
    await waitFor(`!${element('notify-llm-knowledge-editor-save')}.disabled`);
    await evaluate(`${element('notify-llm-knowledge-editor-save')}.click()`);
    await waitFor(`${element('notify-llm-knowledge-editor-result')}.textContent.includes('已保存')`);
    await input('notify-llm-knowledge-editor-body', `${draft}\n第二次修改。`);
    assert.equal(await evaluate(`${element('notify-llm-knowledge-editor-result')}.textContent`), '');
    const savedRequest = (await knowledgeWrites()).filter(item => item.method === 'PUT').at(-1);
    assert.ok(savedRequest?.path);
    const loaded = (await (await fetch(`${base}${savedRequest.path}`)).json()).data;
    const serverBody = { ...savedRequest.patch, expected_revision: loaded.document.revision, body: `${loaded.body}\n另一个窗口的更新。` };
    assert.ok((await fetch(`${base}${savedRequest.path}`, { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(serverBody) })).ok);
    await evaluate(`${element('notify-llm-knowledge-editor-save')}.click()`);
    await waitFor(`!${element('notify-llm-knowledge-editor-error')}.hidden`);
    assert.equal(await evaluate(`${element('notify-llm-knowledge-editor-body')}.value`), `${draft}\n第二次修改。`);
    assert.equal(await evaluate(`${element('notify-llm-knowledge-editor-result')}.textContent`), '');
    await evaluate('window.confirm=()=>false');
    await evaluate(`${element('notify-llm-knowledge-editor-reload')}.click()`);
    assert.equal(await evaluate(`${element('notify-llm-knowledge-editor-body')}.value`), `${draft}\n第二次修改。`);
    await evaluate('window.confirm=()=>true');
    await evaluate(`${element('notify-llm-knowledge-editor-reload')}.click()`);
    await waitFor(`${element('notify-llm-knowledge-editor-body')}.value.includes('另一个窗口的更新')`);

    await open('bot-publication-pending');
    await evaluate(`${element('notify-llm-knowledge-new')}.click()`);
    await input('notify-llm-knowledge-editor-title', '等待发布的文档');
    await input('notify-llm-knowledge-editor-filename', 'pending-publication.md');
    await input('notify-llm-knowledge-editor-body', '已提交的内容需要等待发布完成。');
    const beforePending = (await knowledgeWrites()).filter(item => item.method === 'POST').length;
    await evaluate(`${element('notify-llm-knowledge-editor-save')}.click()`);
    await waitFor(`${element('notify-llm-knowledge-editor-error')}.textContent.includes('已保存')`);
    assert.equal(await evaluate(`${element('notify-llm-knowledge-editor-save')}.disabled`), true);
    await evaluate(`${element('notify-llm-knowledge-editor-save')}.click()`);
    assert.equal((await knowledgeWrites()).filter(item => item.method === 'POST').length, beforePending + 1);
    assert.equal(await evaluate(`${element('notify-llm-knowledge-editor-body')}.value`), '已提交的内容需要等待发布完成。');

    for (const width of [375, 1440]) for (const theme of ['dark', 'light']) {
      await command('browsingContext.setViewport', { context, viewport: { width, height: 1100 }, devicePixelRatio: 1 });
      await evaluate(`document.documentElement.classList.toggle('light-theme',${theme === 'light'});${element('notify-llm-knowledge-editor-save')}.scrollIntoView({block:'center'})`);
      assert.equal(await evaluate('document.documentElement.scrollWidth<=innerWidth+1'), true);
      assert.equal(await evaluate(`(() => {const save=${element('notify-llm-knowledge-editor-save')}.getBoundingClientRect();const error=${element('notify-llm-knowledge-editor-error')}.getBoundingClientRect();return Math.abs(save.bottom-error.top)<180 && error.bottom<innerHeight;})()`), true);
      await capture(join(captureDir, `knowledge-pending-${width}-${theme}.png`));
    }
    await evaluate(`${element('notify-llm-knowledge-editor-cancel')}.click()`);
    assert.equal(await evaluate(`${element('notify-llm-knowledge-editor')}.hidden`), false);
    await evaluate(`${element('notify-llm-knowledge-editor-reload')}.click()`);
    await waitFor(`${element('notify-llm-knowledge-editor-result')}.textContent.includes('核对')`);
    assert.equal(await evaluate(`${element('notify-llm-knowledge-editor-body')}.value`), '已提交的内容需要等待发布完成。');
    assert.equal((await knowledgeWrites()).filter(item => item.method === 'POST').length, beforePending + 1);
    assert.equal(await evaluate(`${element('notify-llm-knowledge-editor-save')}.disabled`), true);
    await input('notify-llm-knowledge-editor-body', '重新读取后可继续编辑。');
    await waitFor(`!${element('notify-llm-knowledge-editor-save')}.disabled`);
    console.log('Compiled settings controls: read-only browsing, writer changes, draft retention, save/conflict recovery and committed-pending duplicate prevention passed.');
  } finally {
    await mode('ok');
  }
}
