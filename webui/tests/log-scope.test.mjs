// 日志按页分开：系统日志只问 scope=system，通知页的 QQ 日志只问 scope=notify。
// 两个视图是同一个 `createLogView` 的两个实例，所以这里验证的是「各问各的」，
// 而不是渲染细节（那部分由 logs.test.mjs / log-shapes.test.mjs 覆盖）。
import test from 'node:test';
import assert from 'node:assert/strict';

// dom.js -> dialog.js 在模块顶层就会登记 document 监听；render 在没有表格节点
// 时会安全返回，所以这里只需要最小的桩。
if (!globalThis.document) {
  globalThis.document = { addEventListener() {}, getElementById() { return null; } };
}
if (!globalThis.window) globalThis.window = {};

const { refreshLogs, clearLogs, parseLogLine } = await import('../src/js/logs.js');
const { refreshNotifyLogs, clearNotifyLogs } = await import('../src/js/notify-logs.js');

function withLogs(logs, run) {
  const original = globalThis.fetch;
  const paths = [];
  globalThis.fetch = async path => {
    paths.push(String(path));
    return new Response(JSON.stringify({ success: true, logs }), {
      status: 200,
      headers: { 'Content-Type': 'application/json' },
    });
  };
  return Promise.resolve()
    .then(run)
    .finally(() => {
      globalThis.fetch = original;
    })
    .then(() => paths);
}

test('系统日志只要系统那一半，QQ 日志只要通知那一半', async () => {
  const paths = await withLogs('', async () => {
    await refreshLogs();
    await refreshNotifyLogs();
  });
  assert.deepEqual(paths, ['/api/logs?scope=system', '/api/logs?scope=notify']);
});

test('刷新与清空都走同一个 scope，页面上不会互相串行', async () => {
  const paths = await withLogs('', async () => {
    clearNotifyLogs();
    await refreshNotifyLogs();
    clearLogs();
    await refreshLogs();
  });
  assert.deepEqual(paths, ['/api/logs?scope=notify', '/api/logs?scope=system']);
});

test('服务端回空串或失败时两边都不抛错', async () => {
  const original = globalThis.fetch;
  const responses = [
    () => new Response(JSON.stringify({ success: true, logs: '' }), { status: 200 }),
    () => new Response('', { status: 500 }),
    () => {
      throw new Error('offline');
    },
  ];
  const ran = [];
  const quiet = console.debug;
  // 读不到日志时视图只打一行 debug；测试里不必把它当输出。
  console.debug = () => {};
  try {
    for (const respond of responses) {
      globalThis.fetch = async () => respond();
      await refreshLogs();
      await refreshNotifyLogs();
      ran.push('ok');
    }
  } finally {
    globalThis.fetch = original;
    console.debug = quiet;
  }
  assert.deepEqual(ran, ['ok', 'ok', 'ok'], '日志读不到只是空表，不影响页面');
});

test('解析器仍是纯函数，拆分模块没有改变记录形状', () => {
  const parsed = parseLogLine('2026-10-27 19:14:03+0800 INFO [notify] 群 7 收到 @机器人');
  assert.equal(parsed.level, 'info');
  assert.equal(parsed.component, 'notify');
  assert.equal(parsed.message, '群 7 收到 @机器人');
});
