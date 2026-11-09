export function normalizeImageGeneration(value) {
  return {
    enabled: value?.enabled === true,
    provider_id: String(value?.provider_id ?? ''),
    model_id: String(value?.model_id ?? ''),
    per_group_hourly: value?.per_group_hourly ?? 3,
  };
}

export function imageGenerationPatch(value) {
  const config = normalizeImageGeneration(value);
  const limit = String(config.per_group_hourly).trim();
  return { ...config, provider_id: config.provider_id.trim(), model_id: config.model_id.trim(),
    per_group_hourly: /^\d+$/.test(limit) ? Number(limit) : null };
}

export function imageGenerationIssues(value) {
  const issues = [];
  const add = (field, message) => issues.push({ field: `image_generation.${field}`, message });
  if (!Number.isInteger(value?.per_group_hourly) || value.per_group_hourly < 1 || value.per_group_hourly > 30) {
    add('per_group_hourly', '图片生成额度请填写每群每小时 1–30 次。');
  }
  if (value?.enabled || value?.provider_id || value?.model_id) {
    for (const [field, limit, label] of [['provider_id', 16, '已保存的提供商'], ['model_id', 120, '图片生成型号']]) {
      const text = value?.[field];
      if (typeof text !== 'string' || !text || text !== text.trim() || Array.from(text).length > limit
        || /[\u0000-\u001f\u007f-\u009f]/u.test(text)) add(field, `请填写完整的${label}，最多 ${limit} 字且不能含控制字符。`);
    }
  }
  return issues;
}

export function imageGenerationMatches(expected, saved) {
  return Boolean(saved && typeof saved === 'object'
    && ['enabled', 'provider_id', 'model_id', 'per_group_hourly'].every(field => expected[field] === saved[field]));
}

export function imageGenerationStatus(config, providers, plannerReady) {
  if (!config.enabled) return '图片生成已关闭。';
  const provider = providers.find(item => item.id === config.provider_id);
  if (!provider) return '所选图片提供商不可用，请保存或重新选择提供商。';
  if (!provider.set) return '图片提供商尚未配置密钥，请在下方提供商目录中保存。';
  if (!provider.base_url?.trim()) return '图片提供商地址尚未填写，请在下方提供商目录中保存。';
  if (!config.model_id.trim()) return '请填写图片生成服务支持的型号。';
  if (!plannerReady) return '请先配置上方生图规划路由组；普通回话不受影响。';
  return '已配置图片服务和生图规划线路，仅在群内明确请求时生成。';
}

export function renderImageGeneration(doc, els, config, providers, plannerReady, disabled) {
  if (els.imageEnabled) { els.imageEnabled.checked = config.enabled; els.imageEnabled.disabled = disabled; }
  if (els.imageProvider) {
    const choices = [['', '选择已保存的提供商'], ...providers.filter(item => item.id && item.id !== '__new__')
      .map(item => [item.id, `${item.name || item.id}${item.set ? '' : '（未配置密钥）'}`])];
    if (config.provider_id && !choices.some(([value]) => value === config.provider_id)) {
      choices.push([config.provider_id, `${config.provider_id}（提供商已移除）`]);
    }
    els.imageProvider.replaceChildren(...choices.map(([value, label]) => {
      const option = doc.createElement('option');
      option.value = value; option.textContent = label; option.selected = value === config.provider_id;
      return option;
    }));
    els.imageProvider.value = config.provider_id;
    els.imageProvider.disabled = disabled;
  }
  if (els.imageModel) { els.imageModel.value = config.model_id; els.imageModel.disabled = disabled; }
  if (els.imageHourly) { els.imageHourly.value = String(config.per_group_hourly); els.imageHourly.disabled = disabled; }
  if (els.imageStatus) els.imageStatus.textContent = imageGenerationStatus(config, providers, plannerReady);
}
