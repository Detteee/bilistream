import { formatCount, HISTORY_MAX_DAYS } from './analytics-format.js';

const DAY = 86400;
const FIELDS = ['total_tokens', 'attempts', 'known_total_attempts', 'unknown_total_attempts', 'pending_attempts', 'failed_attempts'];
const safeCount = value => Number.isSafeInteger(value) && value >= 0;
const blankTotals = () => Object.fromEntries([...FIELDS.map(field => [field, 0]), ['overflow', false]]);
const unavailable = reason => ({ available: false, reason, days: [], maxTokens: null });
const clock = (at, offset) => new Date((at + offset) * 1000).toISOString().slice(11, 19);

export function dailyUsage(summary) {
  if (!summary) return unavailable('尚未读取用量记录。');
  const { from, to, tz_offset_min: offsetMinutes } = summary.query || {};
  if (!safeCount(from) || !safeCount(to) || from >= to || to - from > HISTORY_MAX_DAYS * DAY
    || !Number.isInteger(offsetMinutes) || offsetMinutes < -720 || offsetMinutes > 840) return unavailable('查询区间或时区不可用，暂不能按日展示。');
  const offset = offsetMinutes * 60;
  if (!Number.isFinite(new Date((to + offset) * 1000).getTime())) return unavailable('查询日期超出可显示范围。');
  const { step, buckets } = summary;
  if (![3600, 21600, DAY].includes(step)) return unavailable('当前分桶不能按日展示，仍可查看用量趋势与请求明细。');
  const gridStart = Math.floor((from + offset) / step) * step - offset;
  const bucketCount = Math.ceil((to - gridStart) / step);
  if (!Array.isArray(buckets) || buckets.length !== bucketCount
    || buckets.some((bucket, index) => bucket.at !== gridStart + index * step)) return unavailable('当前分桶不能按日展示，时间边界或分桶记录不完整。');
  const firstDay = Math.floor((from + offset) / DAY) * DAY - offset;
  const days = [];
  for (let at = firstDay; at < to; at += DAY) {
    const date = new Date((at + offset) * 1000);
    const start = Math.max(at, from);
    const end = Math.min(at + DAY, to);
    days.push({
      at, from: start, to: end, date: date.toISOString().slice(0, 10),
      weekday: (date.getUTCDay() + 6) % 7,
      interval: `[${clock(start, offset)}, ${end === at + DAY ? '24:00:00' : clock(end, offset)})`,
      partial: end - start < DAY, totals: blankTotals(),
    });
  }
  for (const bucket of buckets) {
    const dayStart = Math.floor((bucket.at + offset) / DAY) * DAY - offset;
    const target = days[(dayStart - firstDay) / DAY].totals;
    const source = bucket.totals || {};
    target.overflow ||= Boolean(source.overflow);
    for (const field of FIELDS) {
      const value = safeCount(source[field]) && safeCount(target[field]) ? target[field] + source[field] : null;
      target[field] = safeCount(value) ? value : null;
      if (target[field] === null) target.overflow = true;
    }
  }
  const overflow = Boolean(summary.totals?.overflow) || FIELDS.some(field => !safeCount(summary.totals?.[field])) || days.some(day => day.totals.overflow);
  const maxTokens = overflow ? null : Math.max(0, ...days.filter(day => day.totals.known_total_attempts > 0).map(day => day.totals.total_tokens));
  for (const day of days) {
    const totals = day.totals;
    day.state = totals.overflow ? 'overflow' : !totals.attempts ? 'empty' : !totals.known_total_attempts ? 'unknown' : !totals.total_tokens ? 'zero' : 'known';
    day.level = day.state === 'known' && maxTokens > 0 ? Math.max(1, Math.ceil(totals.total_tokens / maxTokens * 4)) : null;
  }
  const absoluteOffset = Math.abs(offsetMinutes);
  const timezone = `UTC${offsetMinutes < 0 ? '−' : '+'}${String(Math.floor(absoluteOffset / 60)).padStart(2, '0')}:${String(absoluteOffset % 60).padStart(2, '0')}`;
  return { available: true, days, maxTokens, overflow, timezone };
}

export function dailyUsageText(day) {
  if (day.state === 'overflow') return '计数超出可靠显示范围';
  if (day.state === 'empty') return '未记录请求';
  if (day.state === 'unknown') return '总量未知';
  return `已知 ${formatCount(day.totals.total_tokens)} Token`;
}

export function dailyUsageDescription(day) {
  const parts = [day.date, day.interval, dailyUsageText(day)];
  if (day.state !== 'overflow') {
    const totals = day.totals;
    parts.push(`${formatCount(totals.attempts)} 次请求`);
    if (totals.unknown_total_attempts) parts.push(`${formatCount(totals.unknown_total_attempts)} 次总量未知`);
    if (totals.pending_attempts) parts.push(`${formatCount(totals.pending_attempts)} 次进行中`);
    if (totals.failed_attempts) parts.push(`${formatCount(totals.failed_attempts)} 次未成功`);
  }
  if (day.partial) parts.push('部分日，仅含查询区间');
  return parts.join(' · ');
}
