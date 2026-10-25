// The account control and the four permission rows. The pure copy lives in
// src/js/account-diagnostics.js; everything else is a source contract, because
// the audit found the old markup and painter drifting apart (hidden rows, a
// dead inline onerror, a badge that was not interactive).

import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { lineState, diagnosticRows, diagnosticSummary, TRAFFIC_NOTE } from '../src/js/account-diagnostics.js';
import { compactFollower } from '../src/js/format.js';
import { validatePublicModules } from '../build.mjs';

const html = await readFile(new URL('../src/index.html', import.meta.url), 'utf8');
const cards = await readFile(new URL('../src/js/status-cards.js', import.meta.url), 'utf8');
const main = await readFile(new URL('../src/js/main.js', import.meta.url), 'utf8');
const menuJs = await readFile(new URL('../src/js/account-menu.js', import.meta.url), 'utf8');
const css = await readFile(new URL('../src/styles.css', import.meta.url), 'utf8');
const responsive = await readFile(new URL('../src/responsive.css', import.meta.url), 'utf8');

const line = (status, recover = 0) => ({ status, recover_time: recover });
const allNormal = { traffic_permission: line(0), live_permission: line(0), cover_permission: line(0), room_ban: line(0) };

test('lineState: only status 0 is 正常, an absent line is never 正常', () => {
  assert.equal(lineState(line(0)), 'normal');
  assert.equal(lineState(line(1)), 'restricted');
  assert.equal(lineState(line(7)), 'restricted');
  assert.equal(lineState(null), 'missing');
  assert.equal(lineState(undefined), 'missing');
  assert.equal(lineState({}), 'missing');
  assert.equal(lineState({ status: null }), 'missing');
  assert.equal(lineState({ status: '0' }), 'missing', 'a string status must not be read as normal');
  assert.equal(lineState({ status: Number.NaN }), 'missing');
});

test('diagnosticRows: four stable rows with explicit states', () => {
  const rows = diagnosticRows(
    { traffic_permission: line(1, 1_760_000_000), live_permission: line(0), cover_permission: null },
    'ok'
  );
  assert.deepEqual(rows.map(row => row.key), ['traffic', 'live-perm', 'cover-perm', 'room-ban']);
  assert.equal(rows[0].state, 'restricted');
  assert.match(rows[0].text, /^受限至 \d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/);
  assert.equal(rows[0].note, TRAFFIC_NOTE);
  assert.equal(rows[1].state, 'normal');
  assert.equal(rows[1].text, '正常');
  assert.equal(rows[1].note, '');
  assert.equal(rows[2].state, 'missing');
  assert.equal(rows[2].text, '未获取');
  assert.equal(rows[3].state, 'missing', 'a field the answer omitted is not normal');
  assert.equal(rows[3].text, '未获取');

  const noTime = diagnosticRows({ traffic_permission: line(1) }, 'ok');
  assert.equal(noTime[0].text, '受限', 'no recovery time still reads as restricted');
  assert.equal(noTime[0].until, '', 'no recovery time leaves the until line empty');
  assert.equal(noTime[0].note, TRAFFIC_NOTE);
  assert.equal(rows[0].until.length > 0, true, 'a recover_time becomes an until stamp');
  assert.equal(rows[1].until, '');
});

test('diagnosticRows: a refresh that never reached Bilibili never reads as 正常', () => {
  for (const [source, text] of [['request-failed', '请求失败'], ['unavailable', '未配置登录信息']]) {
    const rows = diagnosticRows(allNormal, source);
    assert.ok(rows.every(row => row.text === text), source);
    assert.ok(rows.every(row => row.state === source), source);
    assert.equal(rows[0].note, '', 'the traffic note explains a restriction, not an outage');
  }
  assert.ok(diagnosticRows(null).every(row => row.text === '未配置登录信息'), 'default source is unavailable');
  assert.equal(diagnosticRows(null, 'ok')[0].text, '未获取', 'ok with no payload is 未获取, not 正常');
});

test('diagnosticSummary: readable in every state, never blank', () => {
  assert.equal(diagnosticSummary(allNormal, 'ok'), '全部正常');
  const one = { ...allNormal, traffic_permission: line(1, 1_760_000_000) };
  assert.equal(diagnosticSummary(one, 'ok'), '流量推荐 受限');
  const two = { ...one, cover_permission: null };
  assert.equal(diagnosticSummary(two, 'ok'), '流量推荐 受限 · 部分字段未获取');
  // The panel hides a summary that merely repeats the restricted row labels,
  // but keeps the mixed case where 部分字段未获取 adds information.
  assert.ok(diagnosticSummary(one, 'ok').endsWith('受限'));
  assert.ok(!diagnosticSummary(two, 'ok').endsWith('受限'));
  assert.equal(diagnosticSummary({}, 'ok'), '本次未获取到诊断');
  assert.equal(diagnosticSummary(null, 'request-failed'), '请求失败');
  assert.equal(diagnosticSummary(null, 'unavailable'), '未配置登录信息');
  assert.equal(diagnosticSummary(null), '未配置登录信息');
  for (const [payload, source] of [[allNormal, 'ok'], [one, 'ok'], [{}, 'ok'], [null, 'unavailable'], [null, 'request-failed'], [null, undefined]]) {
    assert.ok(diagnosticSummary(payload, source).length > 0);
  }
});

test('compactFollower: exact below 万, one decimal above, never 10000 万', () => {
  assert.equal(compactFollower(0), '0');
  assert.equal(compactFollower(9_999), '9,999');
  assert.equal(compactFollower(10_000), '1 万');
  assert.equal(compactFollower(12_345), '1.2 万');
  assert.equal(compactFollower(999_400), '99.9 万');
  assert.equal(compactFollower(99_994_000), '9999 万');
  assert.equal(compactFollower(99_995_000), '1 亿');
  assert.equal(compactFollower(100_000_000), '1 亿');
  assert.equal(compactFollower(123_456_789), '1.2 亿');
  assert.equal(compactFollower(12_345_678_901), '123 亿');
  assert.equal(compactFollower('12345'), '1.2 万', 'numeric strings are accepted');
  for (const bad of [null, undefined, '', -1, Number.NaN, 'nope']) {
    assert.equal(compactFollower(bad), '', String(bad));
  }
});

test('header: the account slot is an avatar chip with its own hover panel', () => {
  assert.match(html, /<button id="account-login" class="btn-ghost compact-btn account-login hidden" type="button">登录<\/button>/);
  assert.match(html, /<div class="account-menu hidden" id="account-menu">/);
  assert.match(html, /<button id="account-badge" class="account-badge" type="button" aria-label="账号信息">/);
  // The panel opens on hover/focus, so the chip is not a disclosure button:
  // announcing `aria-controls` would promise an expanded state it never reports.
  assert.ok(!/id="account-badge"[^>]*aria-controls=/.test(html), 'the chip does not claim to control the panel');
  assert.match(html, /<img id="account-avatar" class="account-badge__avatar" src="" alt="" width="28" height="28">/);
  assert.ok(!html.includes('onerror='), 'the CSP-dead inline handler is gone');
  assert.ok(!/id="account-badge"[^>]*role="status"/.test(html), 'an interactive control is not a status region');
  assert.ok(html.indexOf('id="account-badge"') > html.indexOf('id="theme-toggle"'), 'the account control is the far-right one');
  assert.ok(html.indexOf('id="account-menu"') > html.indexOf('id="theme-toggle"'), 'the panel wrapper stays the last action');
  assert.ok(!html.includes('id="bili-diag-link"'), 'the old 查看诊断 row is gone');
  assert.ok(!html.includes('id="account-uname"'), 'the chip no longer carries the inline name');
  assert.ok(!html.includes('id="account-panel-settings"'), '账号设置 left with the settings duplicate');
  assert.ok(!html.includes('打开账号诊断'), 'the chip no longer promises a settings jump');

  const menu = html.slice(html.indexOf('id="account-menu"'), html.indexOf('</header>'));
  for (const id of [
    'account-panel', 'account-panel-avatar', 'account-panel-avatar-fallback',
    'account-panel-uname', 'account-panel-follower', 'account-menu-summary',
    'account-menu-traffic-row', 'account-menu-traffic-end', 'account-menu-traffic-until', 'account-menu-traffic-note',
    'account-menu-live-perm-row', 'account-menu-live-perm-end', 'account-menu-live-perm-until',
    'account-menu-cover-perm-row', 'account-menu-cover-perm-end', 'account-menu-cover-perm-until',
    'account-menu-room-ban-row', 'account-menu-room-ban-end', 'account-menu-room-ban-until',
    'account-panel-logout',
  ]) {
    assert.ok(menu.includes(`id="${id}"`), id);
  }
  assert.match(menu, /class="btn-danger compact-btn btn-block icon-text-btn account-panel__logout hidden"/);
  assert.match(menu, />退出账号<\/span>/);
  assert.equal((menu.match(/data-state="unavailable"/g) || []).length, 4, 'every panel row starts in a named state');
  assert.ok(!html.includes('查看诊断'), 'the overview card no longer links to the diagnostics');

  assert.match(css, /button\.account-badge \{\s*position: relative;\s*z-index: 2;\s*width: 32px;/);
  assert.match(css, /transform: scale\(1\.1\);/);
  assert.match(css, /\.account-panel \{\s*position: absolute;\s*top: calc\(100% - 12px\);\s*right: 50%;/);
  assert.match(css, /max-width: min\(320px, calc\(100vw - 32px\)\)/);
  assert.match(css, /transform: translateY\(-8px\) scale\(0\.95\);/);
  assert.match(css, /transform-origin: top right;/);
  assert.match(css, /\.account-menu:hover \.account-panel,\s*\.account-menu:focus-within \.account-panel/);
  assert.match(css, /\.account-menu\.is-dismissed \.account-panel/);
  assert.match(css, /#account-login:not\(\.hidden\) ~ \.account-menu \{ display: none; \}/);
  assert.match(css, /button\.account-badge:focus-visible/);
  assert.match(responsive, /@media \(max-width: 480px\) \{\s*\.account-panel \{ max-width: calc\(100vw - 48px\); \}/);
});

test('settings: account diagnostics live only on the hover panel', () => {
  assert.equal(html.includes('id="settings-bili-account"'), false, 'the 平台设置 duplicate is gone');
  assert.equal(html.includes('Bilibili · 账号权限'), false);
  assert.equal(html.includes('登录信息只保存在服务端'), false);
  assert.equal(html.includes('id="bili-diag-row"'), false);
  assert.equal(html.includes('id="bili-diag-traffic-note"'), false);
  const overview = html.slice(0, html.indexOf('id="view-settings"'));
  assert.ok(overview.includes('id="bili-lock-row"'), 'the existing lock visual is untouched');
  assert.ok(overview.includes('id="account-menu"'), 'the hover panel sits in the header');
});

test('styles: one readable tone per diagnostics state', () => {
  assert.match(css, /\.account-panel__row\[data-state="restricted"\] \.account-panel__value \{[\s\S]*?color: var\(--warn\);/);
  assert.match(css, /\.account-panel__row\[data-state="request-failed"\] \.account-panel__value \{[\s\S]*?color: var\(--text-mute\);/);
  assert.match(css, /\.account-panel__logout \{ justify-content: center; \}/);
});

test('status-cards: the chip and the hover panel share one contract', () => {
  assert.match(cards, /import \{ diagnosticRows, diagnosticSummary \} from '\.\/account-diagnostics\.js';/);
  assert.match(cards, /compactFollower/);
  assert.match(cards, /let lastAccountIdentity = null;/);
  assert.ok(!cards.includes('paintBiliDiagnostics'), 'settings painter is gone');
  assert.ok(!cards.includes('打开账号诊断'), 'aria-label no longer promises a settings jump');

  const badge = cards.slice(cards.indexOf('function paintAccountBadge'), cards.indexOf('function paintAccountPanelDiagnostics'));
  assert.match(badge, /lastAccountIdentity = \{ \.\.\.lastAccountIdentity, \.\.\.identity \};/);
  assert.match(badge, /if \(!lastAccountIdentity\?\.uname\)/);
  assert.match(badge, /badge\.classList\.add\('hidden'\)/);
  assert.match(badge, /menu\?\.classList\.remove\('hidden'\)/);
  assert.match(badge, /badge\.setAttribute\('aria-label', label\)/);
  assert.ok(!badge.includes('badge.title'), 'the native tooltip would cover the hover panel');
  assert.match(badge, /compactFollower\(current\.follower\)/);
  assert.match(badge, /current\.face \|\| bili\.account_diagnostics\?\.head_img \|\| ''/);
  assert.ok(!badge.includes('onerror='), 'no inline handler in the painter');

  const panel = cards.slice(cards.indexOf('function paintAccountPanelDiagnostics'), cards.indexOf('function paintAccountAvatar'));
  assert.match(panel, /document\.getElementById\(row\.row\)/);
  assert.match(panel, /el\.dataset\.state = row\.state;/);
  assert.match(panel, /setElementText\(row\.value, row\.state === 'restricted' \? '受限' : row\.text\)/);
  assert.match(panel, /setElementText\(row\.untilId, row\.until \? `至 \$\{row\.until\}` : ''\)/);
  assert.match(panel, /const summary = diagnosticSummary\(diagnostics, source\);/);
  assert.match(panel, /const redundant = summary\.endsWith\('受限'\);/);
  assert.match(panel, /setElementText\('account-menu-summary', redundant \? '' : summary\);/);
  assert.match(panel, /summaryEl\?\.classList\.toggle\('hidden', redundant\);/);
  assert.match(panel, /summaryEl\?\.classList\.toggle\('is-ok', summary === '全部正常'\);/);
  for (const id of ['account-menu-traffic-row', 'account-menu-live-perm-row', 'account-menu-cover-perm-row', 'account-menu-room-ban-row']) {
    assert.ok(cards.includes(id) || html.includes(id), id);
  }

  const avatar = cards.slice(cards.indexOf('function paintAccountAvatar'), cards.indexOf('function paintAvatar'));
  assert.match(avatar, /paintAvatar\('account-avatar', 'account-avatar-fallback'/);
  assert.match(avatar, /paintAvatar\('account-panel-avatar', 'account-panel-avatar-fallback'/);

  const image = cards.slice(cards.indexOf('function paintAvatar'), cards.indexOf('export function renderYouTubeCard'));
  assert.match(image, /avatar\.dataset\.fallbackBound/);
  // A failed URL is remembered so the same broken src never re-flashes, while
  // a payload without a URL only hides the image (the face may return).
  assert.match(image, /avatar\.addEventListener\('error', \(\) => showFallback\(true\)\)/);
  assert.match(image, /avatar\.dataset\.broken = 'true'/);
  assert.match(image, /if \(!source\) \{\s*showFallback\(\);\s*return;\s*\}/);
  assert.match(image, /fallback\.classList\.remove\('hidden'\)/);
  assert.match(image, /avatar\.style\.display = 'none';/);
});

test('main.js: the badge no longer jumps into settings', () => {
  assert.ok(!main.includes('openAccountSettings'), 'the settings jump is gone');
  assert.ok(!main.includes('settings-bili-account'), 'no leftover settings heading scroll');
  assert.match(main, /import \{ initAccountMenu \} from '\.\/account-menu\.js';/);
  assert.match(main, /function initAccountBadge\(\) \{\s*initAccountMenu\(\);\s*\}/);
  assert.ok(!main.includes('bili-diag-link'), 'the deleted 查看诊断 button has no listener left behind');
  assert.match(main, /initAccountBadge\(\);/);
  validatePublicModules(['public-src/js/main.js', 'src/js/status-cards.js', 'src/js/account-diagnostics.js']);
});

test('account-menu: auth slot, one logout path and Escape dismissal', () => {
  assert.match(menuJs, /import \{ getWebUiAuth, promptWebUiLogin, refreshWebUiAuth \} from '\.\/api\.js';/);
  assert.match(menuJs, /export function initAccountMenu\(\)/);
  assert.match(menuJs, /classList\.toggle\('hidden', !gated\)/);
  assert.match(menuJs, /const canLogout = Boolean\(auth\?\.required\) && !gated;/);
  assert.match(menuJs, /getElementById\('account-panel-logout'\)\?\.classList\.toggle\('hidden', !canLogout\)/);
  assert.match(menuJs, /getElementById\('account-panel-actions'\)\?\.classList\.toggle\('hidden', !canLogout\)/);
  assert.match(menuJs, /document\.getElementById\('webui-logout'\)\?\.click\(\)/);
  assert.match(menuJs, /promptWebUiLogin\(\)\s*\.then\(\(\) => refreshWebUiAuth\(\)\)/);
  assert.match(menuJs, /addEventListener\('webui-auth-changed'/);
  assert.match(menuJs, /event\.key !== 'Escape'/);
  assert.match(menuJs, /classList\.add\('is-dismissed'\)/);
  assert.ok(!menuJs.includes('openSettings'), 'the chip no longer navigates to settings');
  assert.ok(!menuJs.includes('account-panel-settings'), '账号设置 has no listener left behind');
  assert.ok(!menuJs.includes('innerHTML'), 'CSP: no markup injection');
  assert.ok(!menuJs.includes('fetch('), 'the /api/logout and /api/login calls stay in api.js');
});