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

export function imageGenerationStatus(config, providers, plannerReady) {
  if (!config.enabled) return '图片生成已关闭。';
  const provider = providers.find(item => item.id === config.provider_id);
  if (!provider) return '所选图片提供商不可用，请保存或重新选择提供商。';
  if (!provider.set) return '图片提供商尚未配置密钥，请在共用提供商目录中保存。';
  if (!provider.base_url?.trim()) return '图片提供商地址尚未填写，请在共用提供商目录中保存。';
  if (!config.model_id.trim()) return '请填写图片生成服务支持的型号。';
  if (!plannerReady) return '请先配置生图规划线路。';
  return '已配置图片服务和生图规划线路，仅在群内明确请求时生成。';
}
