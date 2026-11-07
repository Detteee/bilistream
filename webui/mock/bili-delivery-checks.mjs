import assert from 'node:assert/strict';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';

export async function checkBiliDelivery({ context, command, evaluate, waitFor, control, statsNow, refresh, input, out }) {
  const element = id => `document.getElementById('notify-bili-${id}')`;
  const saved = (await statsNow()).save;
  await input('talk-value', '91');
  const cases = [
    ['content_filtered', '平台提示内容被过滤'], ['duplicate', '平台提示重复弹幕'],
    ['rate_limited', '限制发送频率'], ['too_long', '弹幕长度限制'], ['account_not_logged_in', '账号未登录'],
    ['csrf_rejected', '发送校验失败'], ['invalid_request', '拒绝了发送请求'], ['other_refusal', '具体原因未识别'],
    ['http_error', '未确认'], ['transport_error', '未确认'], ['timeout', '未确认'], ['invalid_response', '未确认'],
    ['local_payload', '未发送'], ['busy', '未发送'], ['context_changed', '后续发送取消'],
    ['deadline_expired', '时限已过'], ['cancelled_in_flight', '在途请求结果未确认'], ['echo_unconfirmed', '回显未确认'],
    ['newer_unknown_cause', '原因未识别'],
  ];
  for (const [cause, label] of cases) {
    await control({ transport: { node_id: 'jp', last_send: { state: 'rejected', accepted: 0, observed: 0, http_attempts: 1,
      room_id: 777, current_binding: 'current', diagnostic: { cause, basis: 'api_msg', api_code: 0 } } } });
    await refresh();
    assert.ok((await evaluate(`${element('delivery')}.textContent`)).includes(label), cause);
    assert.equal(await evaluate(`${element('talk-value')}.value`), '91');
  }
  for (const [state, label] of [['api_accepted', '接口已接受，回显待确认'], ['room_observed', '已观察到房间回显'], ['unconfirmed', '发送结果未确认']]) {
    await control({ transport: { last_send: { state } } });
    await refresh();
    assert.equal(await evaluate(`${element('delivery')}.textContent`), label);
  }
  await control({ transport: { node_id: 'jp', last_send: { state: 'rejected', accepted: 1, observed: 1, http_attempts: 2,
    room_id: 777, current_binding: 'previous_account', cancelled: true,
    diagnostic: { cause: 'rate_limited', basis: 'api_code', api_code: 10031 } } } });
  await refresh();
  assert.match(await evaluate(`${element('delivery')}.textContent`), /此前账号.*已接受 1 条.*限制发送频率.*后续发送已取消/);
  assert.match(await evaluate(`${element('delivery-scope')}.textContent`), /本节点 jp.*其他节点/);
  assert.match(await evaluate(`${element('delivery-detail')}.textContent`), /实际请求 2 次.*接口接受 1 条.*房间回显 1 条.*API 10031/);
  await evaluate(`${element('delivery-details')}.querySelector('summary').focus()`);
  await command('input.performActions', { context, actions: [{ type: 'key', id: 'delivery-keyboard', actions: [
    { type: 'keyDown', value: '\uE007' }, { type: 'keyUp', value: '\uE007' },
  ] }] });
  await waitFor(`${element('delivery-details')}.open`);
  const layouts = [];
  for (const width of [1440, 375]) for (const theme of ['dark', 'light']) {
    await command('browsingContext.setViewport', { context, viewport: { width, height: 1100 }, devicePixelRatio: 1 });
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme === 'light'});${element('delivery')}.scrollIntoView({block:'center'})`);
    await new Promise(resolve => setTimeout(resolve, 100));
    const fits = await evaluate(`document.documentElement.scrollWidth<=document.documentElement.clientWidth+1&&${element('panel')}.scrollWidth<=${element('panel')}.clientWidth+1`);
    assert.equal(fits, true, `${width} ${theme}: delivery layout overflows`);
    const { data } = await command('browsingContext.captureScreenshot', { context, origin: 'viewport' });
    await writeFile(join(out, `delivery-${theme}-${width}.png`), Buffer.from(data, 'base64'));
    layouts.push({ width, theme, fits });
  }
  assert.equal((await statsNow()).save, saved, 'delivery reads never submit policy drafts');
  assert.equal(await evaluate(`${element('talk-value')}.value`), '91');
  return { categories: cases.length, layouts, draftPreserved: true, writes: 0 };
}
