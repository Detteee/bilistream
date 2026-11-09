import test from 'node:test';
import assert from 'node:assert/strict';
import { normalizeImageGeneration, imageGenerationPatch, imageGenerationIssues,
  imageGenerationMatches, imageGenerationStatus } from '../src/js/notify-image-generation.js';

const image = { enabled: true, provider_id: 'relay', model_id: 'example-image-model', per_group_hourly: 3 };

test('图片服务默认关闭，独立型号无需出现在文字模型目录', () => {
  assert.deepEqual(normalizeImageGeneration(), { enabled: false, provider_id: '', model_id: '', per_group_hourly: 3 });
  assert.deepEqual(imageGenerationIssues(image), []);
  const providers = [{ id: 'relay', set: true, base_url: 'https://images.example', models: [] }];
  assert.match(imageGenerationStatus(image, providers, true), /已配置/);
  assert.match(imageGenerationStatus(image, providers, false), /生图规划路由组/);
  assert.match(imageGenerationStatus(image, [], true), /提供商不可用/);
  assert.match(imageGenerationStatus(image, [{ ...providers[0], set: false }], true), /尚未配置密钥/);
  assert.match(imageGenerationStatus({ ...image, enabled: false }, [], false), /已关闭/);
});

test('图片额度严格按整数解析，字段不完整或超限可定位修复', () => {
  for (const value of ['', '1.5', '1e1', '2x', '0', '31']) {
    const patch = imageGenerationPatch({ ...image, per_group_hourly: value });
    assert.equal(imageGenerationIssues(patch)[0].field, 'image_generation.per_group_hourly', value);
  }
  assert.equal(imageGenerationPatch({ ...image, per_group_hourly: ' 30 ' }).per_group_hourly, 30);
  assert.equal(imageGenerationIssues({ ...image, provider_id: '' })[0].field, 'image_generation.provider_id');
  assert.equal(imageGenerationIssues({ ...image, model_id: 'x'.repeat(121) })[0].field, 'image_generation.model_id');
  assert.equal(imageGenerationIssues({ ...image, model_id: 'image\nmodel' })[0].field, 'image_generation.model_id');
  assert.equal(imageGenerationIssues({ ...image, enabled: false, model_id: '' })[0].field, 'image_generation.model_id');
});

test('图片设置需要完整同值回读，不以默认值替补缺失确认', () => {
  assert.equal(imageGenerationMatches(image, { model_id: image.model_id, per_group_hourly: 3, enabled: true, provider_id: 'relay' }), true);
  for (const saved of [null, {}, { ...image, model_id: 'other' }, { ...image, per_group_hourly: undefined }, { ...image, enabled: false }]) {
    assert.equal(imageGenerationMatches(image, saved), false);
  }
});
