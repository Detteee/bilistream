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
  assert.equal(noTime[0].note, TRAFFIC_NOTE);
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

test('header: the account control is a button with a name and no inline onerror', () => {
  assert.match(html, /<button id="account-badge" class="account-badge hidden" type="button" aria-label="打开账号诊断">/);
  assert.ok(!html.includes('onerror='), 'the CSP-dead inline handler is gone');
  assert.match(html, /<img id="account-avatar" class="account-badge__avatar" src="" alt="" width="28" height="28">/);
  assert.ok(!/id="account-badge"[^>]*role="status"/.test(html), 'an interactive control is not a status region');
  assert.ok(html.indexOf('id="account-badge"') > html.indexOf('id="theme-toggle"'), 'the account control is the far-right one');
  assert.match(html, /<button type="button" id="bili-diag-link" class="btn-ghost compact-btn">查看诊断<\/button>/);
  assert.match(css, /button\.account-badge \{ min-height: 0; padding: 0 var\(--sp-2\); cursor: pointer; \}/);
  assert.match(css, /button\.account-badge:focus-visible/);
  assert.match(css, /#settings-bili-account \{\s*scroll-margin-top: calc\(var\(--appbar-h\) \+ var\(--tabbar-h\)/);
  assert.match(responsive, /@media \(max-width: 640px\) \{\s*\.account-badge__follower \{ display: none; \}/);
  assert.match(responsive, /@media \(max-width: 480px\) \{\s*\.account-badge__name \{ max-width: 9ch/);
});

test('settings: the four diagnostics rows live in 平台设置, not in the overview card', () => {
  const start = html.indexOf('id="settings-bili-account"');
  const section = html.slice(start, html.indexOf('</section>', start));
  assert.match(section, /aria-labelledby="bili-account-heading"/);
  assert.match(section, /<h3 class="settings-subheading" id="bili-account-heading" tabindex="-1">Bilibili · 账号权限<\/h3>/);
  for (const id of [
    'bili-diag-row', 'bili-diag-summary',
    'bili-diag-traffic-row', 'bili-diag-traffic-end', 'bili-diag-traffic-note',
    'bili-diag-live-perm-row', 'bili-diag-live-perm-end',
    'bili-diag-cover-perm-row', 'bili-diag-cover-perm-end',
    'bili-diag-room-ban-row', 'bili-diag-room-ban-end',
  ]) {
    assert.ok(section.includes(`id="${id}"`), id);
  }
  assert.equal((section.match(/data-state="unavailable"/g) || []).length, 4, 'every row starts in a named state');
  assert.ok(!/class="info-row hidden" id="bili-diag/.test(section), 'no diagnostics row starts hidden');
  assert.ok(html.indexOf('平台设置') < start, 'the account section sits in 平台设置');
  assert.ok(start < html.indexOf('API 密钥'), 'and before the API key panel');
  const overview = html.slice(0, html.indexOf('id="view-settings"'));
  assert.equal(overview.includes('bili-diag-row'), false, 'the overview card keeps only the room lock row');
  assert.ok(overview.includes('id="bili-lock-row"'), 'the existing lock visual is untouched');
});

test('styles: one readable tone per diagnostics state', () => {
  assert.match(css, /#settings-bili-account \.info-row\[data-state="restricted"\] \.info-value \{ color: var\(--warn\); \}/);
  assert.match(css, /data-state="request-failed"\] \.info-value \{ color: var\(--text-mute\); \}/);
  assert.match(css, /\.settings-subheading:focus-visible/);
  assert.match(css, /#bili-diag-traffic-note \{ margin: 0; \}/);
});

test('status-cards: the badge and the rows follow the diagnostics contract', () => {
  assert.match(cards, /import \{ diagnosticRows, diagnosticSummary \} from '\.\/account-diagnostics\.js';/);
  assert.match(cards, /compactFollower/);

  const badge = cards.slice(cards.indexOf('function paintAccountBadge'), cards.indexOf('function paintAccountAvatar'));
  assert.match(badge, /badge\.setAttribute\('aria-label', label\)/);
  assert.match(badge, /compactFollower\(identity\.follower\)/);
  assert.match(badge, /identity\.face \|\| bili\.account_diagnostics\?\.head_img \|\| ''/);
  assert.ok(!badge.includes('onerror='), 'no inline handler in the painter');

  const avatar = cards.slice(cards.indexOf('function paintAccountAvatar'), cards.indexOf('function paintBiliDiagnostics'));
  assert.match(avatar, /avatar\.dataset\.fallbackBound/);
  assert.match(avatar, /avatar\.addEventListener\('error', showFallback\)/);
  assert.match(avatar, /fallback\.classList\.remove\('hidden'\)/);
  assert.match(avatar, /avatar\.style\.display = 'none';/);

  const diag = cards.slice(cards.indexOf('function paintBiliDiagnostics'), cards.indexOf('export function renderYouTubeCard'));
  assert.match(diag, /const source = bili\.account_diagnostics_state \|\| 'unavailable';/);
  assert.match(diag, /el\.dataset\.state = row\.state;/);
  assert.match(diag, /setElementText\(row\.value, row\.text\)/);
  assert.match(diag, /classList\.toggle\('hidden', !note\)/);
  assert.equal(/diagRow\.classList\.add\('hidden'\)/.test(diag), false, 'the section never hides itself');
});

test('main.js: activating the badge opens and focuses the account section', () => {
  const open = main.slice(main.indexOf('function openAccountSettings'), main.indexOf('function initAccountBadge'));
  assert.match(open, /activateView\('settings'\)/);
  assert.match(open, /getElementById\('settings-bili-account'\)\?\.scrollIntoView/);
  assert.match(open, /getElementById\('bili-account-heading'\)\?\.focus\(\{ preventScroll: true \}\)/);
  assert.match(main, /function initAccountBadge\(\) \{\s*document\.getElementById\('account-badge'\)\?\.addEventListener\('click', openAccountSettings\);/);
  assert.match(main, /initAccountBadge\(\);/);
  validatePublicModules(['public-src/js/main.js', 'src/js/status-cards.js', 'src/js/account-diagnostics.js']);
});