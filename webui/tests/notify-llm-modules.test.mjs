import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const read = name => readFileSync(new URL(`../src/js/${name}`, import.meta.url), 'utf8');

// 面板拆成三层后，「状态放哪」是它最容易退化的地方：一旦有人再写一个模块级
// `let busy`，两个页签就会各改各的。这里用源码把那条线钉住。
test('面板模块里没有模块级的可变状态（除了装配面的那一个实例句柄）', () => {
  const offenders = [];
  for (const name of ['notify-llm-cards.js', 'notify-llm-forms.js']) {
    const source = read(name);
    for (const line of source.split('\n')) {
      if (/^(let|var)\s/.test(line)) offenders.push(`${name}: ${line.trim()}`);
      if (/^const\s+(providerKeys|expandedModels|providerDraft|editingProvider|personaEditor|personaDraftDefault)\b/.test(line)) {
        offenders.push(`${name}: ${line.trim()}`);
      }
    }
  }
  assert.deepEqual(offenders, [], '状态应该待在 createLlmPanel() 的闭包里');
});

test('装配面只留「实例」与「还没初始化时接住的数据」两个句柄', () => {
  const lets = read('notify-llm.js')
    .split('\n')
    .filter(line => /^let\s/.test(line))
    .map(line => line.trim().split(' ')[1].replace(/[=;].*$/, ''));
  assert.deepEqual(lets, ['panel', 'pending']);
});

test('渲染层不反过来依赖交互层（否则两层就锁死了）', () => {
  const cards = read('notify-llm-cards.js');
  assert.equal(/from '\.\/notify-llm-forms\.js'/.test(cards), false);
  assert.equal(/from '\.\/notify-llm\.js'/.test(cards), false);
});
