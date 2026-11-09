import { formatClockShort } from './analytics-format.js';

export function calendarDate(seconds, offsetMinutes = null) {
  if (!Number.isFinite(seconds)) return '';
  const date = new Date(seconds * 1000);
  const offset = offsetMinutes ?? -date.getTimezoneOffset();
  return new Date((seconds + offset * 60) * 1000).toISOString().slice(0, 10);
}

export function calendarRangeLabel(from, to) {
  return `${calendarDate(from)} ${formatClockShort(from)} ～ ${calendarDate(to)} ${formatClockShort(to)}`;
}

export function rangeInputValues(range) {
  return { from: calendarDate(range?.from), to: calendarDate(Number.isFinite(range?.to) ? Math.max(range.from, range.to - 1) : null) };
}

export function calendarWindow(days, selection = {}) {
  const rows = Array.isArray(days) ? days : [];
  const years = [...new Set(rows.map(day => day.date.slice(0, 4)))].sort();
  const long = rows.length > 93;
  const year = years.includes(selection.year) ? selection.year : long ? years.at(-1) || '' : '';
  const inYear = year ? rows.filter(day => day.date.startsWith(`${year}-`)) : rows;
  const months = [...new Set(inYear.map(day => day.date.slice(0, 7)))].sort();
  const month = selection.month === '' ? '' : months.includes(selection.month) ? selection.month : long ? months.at(-1) || '' : '';
  return { years, months, year, month, long, days: month ? inYear.filter(day => day.date.startsWith(`${month}-`)) : inYear };
}

export function calendarNavigation(days, selection, onChange, { doc = document, prefix = 'calendar' } = {}) {
  const window = calendarWindow(days, selection);
  const node = doc.createElement('div');
  node.className = 'usage-filters analytics-calendar-navigation';
  const select = (part, title, entries, value) => {
    const label = doc.createElement('label');
    const text = doc.createElement('span');
    text.className = 'sr-only';
    text.textContent = title;
    const input = doc.createElement('select');
    input.id = `${prefix}-${part}`;
    input.className = 'analytics-scope';
    for (const [key, name] of entries) {
      const option = doc.createElement('option');
      option.value = key;
      option.textContent = name;
      input.append(option);
    }
    input.value = value;
    label.append(text, input);
    node.append(label);
    return input;
  };
  const year = select('year', '日历年份', [...(window.long ? [] : [['', '全部年份']]), ...window.years.map(value => [value, `${value} 年`])], window.year);
  const month = select('month', '日历月份', [['', '全部月份'], ...window.months.map(value => [value, `${value.slice(0, 4)} 年 ${Number(value.slice(5))} 月`])], window.month);
  year.addEventListener('change', () => onChange({ year: year.value, month: '' }, year.id));
  month.addEventListener('change', () => onChange({ year: window.year, month: month.value }, month.id));
  return { node, window };
}

export function calendarFocusIndex(index, key, length) {
  if (!length || !['ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(key)) return null;
  if (key === 'Home') return 0;
  if (key === 'End') return length - 1;
  const delta = { ArrowUp: -1, ArrowDown: 1, ArrowLeft: -7, ArrowRight: 7 }[key];
  return Math.max(0, Math.min(length - 1, index + delta));
}

export function bindCalendarKeys(grid) {
  grid.addEventListener('keydown', event => {
    const buttons = [...grid.querySelectorAll('button[data-day]')];
    const index = buttons.indexOf(event.target);
    const next = index < 0 ? null : calendarFocusIndex(index, event.key, buttons.length);
    if (next === null) return;
    event.preventDefault();
    buttons[next].focus();
  });
}
