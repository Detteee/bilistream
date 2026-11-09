import test from 'node:test';
import assert from 'node:assert/strict';
if (!globalThis.document) globalThis.document = { addEventListener() {} };
const { modelEditorTarget, presetChoices, providerHost, providerSummary, rolePickerRows } = await import('../src/js/notify-llm-provider-browser.js');
const { LLM_PRESETS, modelPairValue, normalizeProvider } = await import('../src/js/notify-llm-view.js');

const pair = modelPairValue;
const catalog = [
  { id: 'first', name: 'Direct', base_url: 'https://first.example/v1', set: true, models: [{ id: 'same', name: 'Shared name', context_window: 32000, vision: false }] },
  { id: 'second', name: 'Relay', base_url: 'https://second.example/v1', set: false, models: [{ id: 'same', name: 'Shared name', context_window: 0, vision: true }] },
  { id: '', name: 'Unsaved', models: [{ id: 'unsaved', vision: true }] },
];

test('provider summaries expose only host, configured credential and exact assigned roles', () => {
  assert.equal(providerHost('https://user:secret@api.example:444/v1?key=private#private'), 'api.example:444');
  assert.equal(providerHost('not-a-url'), '地址未填写');
  assert.equal(providerHost('javascript:alert(1)'), '地址未填写');
  const summary = providerSummary(catalog[1], { reply: pair('first', 'same'), vision: pair('second', 'same') });
  assert.deepEqual(summary.roles, ['Image View']);
  assert.equal(summary.models, 1);
  assert.equal(summary.credential, '未配置密钥');
  assert.equal(summary.host, 'second.example');
  assert.equal(JSON.stringify(summary).includes('在线'), false);
  assert.deepEqual(providerSummary(catalog[1], {
    reply: pair('first', 'same'), vision: pair('second', 'same'),
    replyRoutes: [{ provider_id: 'second', model_id: 'same' }],
    plannerRoutes: [{ provider_id: 'second', model_id: 'same' }],
  }).roles, ['回话', '生图规划', 'Image View']);
  assert.deepEqual(providerSummary(catalog[0], { reply: pair('first', 'same'), replyRoutes: [] }).roles, []);
});

test('all presets and custom are searchable without inventing model capacity', () => {
  assert.equal(presetChoices().length, LLM_PRESETS.length + 1);
  assert.deepEqual(presetChoices('GENERATIVELANGUAGE').map(item => item.key), ['google-gemini']);
  assert.deepEqual(presetChoices('自定义').map(item => item.key), ['custom']);
  assert.equal(presetChoices('no-such-provider').length, 0);
  assert.ok(LLM_PRESETS.every(preset => preset.models.every(model => model.context_window === 0)));
  const saved = normalizeProvider({ ...catalog[0], models: [{ id: 'same', context_window: 1000000 }] });
  assert.equal(saved.models[0].context_window, 1000000);
});

test('searchable role rows preserve duplicate exact pairs, current stale selection and vision restrictions', () => {
  const rows = rolePickerRows(catalog, pair('second', 'same'));
  assert.deepEqual(rows.filter(row => row.modelId === 'same').map(row => row.value), [pair('first', 'same'), pair('second', 'same')]);
  assert.equal(rows.find(row => row.value === pair('second', 'same')).selected, true);
  assert.match(rows.find(row => row.value === pair('first', 'same')).details, /32k 配置窗口/);
  assert.match(rows.find(row => row.value === pair('second', 'same')).details, /窗口未知.*未配置密钥/);
  assert.deepEqual(rolePickerRows(catalog, '', true).map(row => row.value), ['', pair('second', 'same')]);
  assert.deepEqual(rolePickerRows(catalog, '', false, 'relay').map(row => row.value), [pair('second', 'same')]);
  const stale = rolePickerRows(catalog, pair('removed', 'same')).find(row => row.selected);
  assert.equal(stale.stale, true);
  assert.equal(stale.group, '当前设置');
  assert.match(stale.details, /选择已失效/);
});

test('model editor target never falls back to another provider with the same model id', () => {
  assert.equal(modelEditorTarget(catalog, 'second', 'same').provider.id, 'second');
  assert.equal(modelEditorTarget(catalog, 'removed', 'same'), null);
  assert.equal(modelEditorTarget(catalog, '', 'unsaved'), null);
  assert.equal(modelEditorTarget(catalog, 'first', 'removed'), null);
});
