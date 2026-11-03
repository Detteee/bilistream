// Shared copy for the three resource lanes. No DOM and no requests.
// Install stays a different action from 使用规则 / 设为默认 / 导入到知识库.

const REPORT_ACTION = {
  mapped: '已映射',
  folded: '已折入正文',
  dropped: '未安装',
};

export function formatIndexTime(iso) {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return '';
  return new Intl.DateTimeFormat('sv-SE', {
    timeZone: 'Asia/Singapore',
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    hourCycle: 'h23',
  }).format(date);
}

// Success names the count, source, and local refresh time.
// A failed fetch must not read as 「已加载 0 个」.
// A locked empty public index (G3) uses the server note instead of a zero count.
export function indexHealthLine(meta) {
  const source = Array.isArray(meta?.sources) ? meta.sources[0] : null;
  if (!source) return '';
  const label = String(source.label || '索引');
  if (source.ok === false) {
    const why = String(source.error_zh || '请重试');
    return `索引不可用 · 来源 ${label} · 刷新失败：${why}`;
  }
  if (meta.public_index === null || label === '暂无公开索引') {
    return String(meta.note_zh || '暂无公开索引');
  }
  const count = Number.isFinite(meta.total) ? meta.total : Number(source.pack_count) || 0;
  const when = formatIndexTime(source.refreshed_at);
  return when
    ? `已加载 ${count} 个 · 来源 ${label} · 刷新于 ${when}`
    : `已加载 ${count} 个 · 来源 ${label}`;
}

export function conversionReportLine(item) {
  const action = REPORT_ACTION[item?.action] || '未安装';
  const note = String(item?.note_zh || '').trim();
  return note ? `${action} · ${note}` : action;
}

export function presetMatches(entry, query) {
  const needle = String(query || '').trim().toLowerCase();
  if (!needle) return true;
  const haystack = [entry?.name, entry?.description, ...(entry?.keywords || []), ...(entry?.tags || [])]
    .join('\n')
    .toLowerCase();
  return haystack.includes(needle);
}
