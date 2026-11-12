import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';

test('settings markup exposes independent management, recovery and save scopes once', async () => {
  const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
  for (const id of ['notify-bili-management', 'notify-bili-management-text', 'notify-bili-management-link',
    'notify-bili-policy-error', 'notify-bili-policy-retry', 'notify-bili-memory-access', 'notify-llm-management',
    'notify-llm-management-text', 'notify-llm-management-link', 'notify-llm-knowledge-access',
    'notify-llm-knowledge-editor-error', 'notify-llm-knowledge-operation-error', 'notify-llm-knowledge-editor-reload']) {
    assert.equal(html.split(`id="${id}"`).length - 1, 1, `static controller target ${id}`);
  }
  assert.match(html, /data-notify-target="notify-bili-emote-panel"/);
  assert.match(html, /开关 · 使用规则 · 上下文/);
  assert.doesNotMatch(html, /接话 · 人格 · 判定/);
  assert.equal((html.match(/data-mode="dock"[^>]*>保存后生效/g) || []).length, 2, 'main settings markers describe their save action');
  assert.match(html, /data-mode="apply"[^>]*>应用后生效/, 'font selection retains its separate apply action');
  const editor = html.indexOf('id="notify-llm-knowledge-editor"');
  const editorEnd = html.indexOf('</section>', editor);
  assert.ok(html.indexOf('id="notify-llm-knowledge-editor-error"', editor) < editorEnd, 'editor error belongs to the editor region');
});
