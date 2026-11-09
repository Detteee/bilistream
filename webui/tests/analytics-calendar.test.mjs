import test from 'node:test';
import assert from 'node:assert/strict';
import { calendarDate, calendarRangeLabel, rangeInputValues, calendarWindow, calendarNavigation, calendarFocusIndex, bindCalendarKeys } from '../src/js/analytics-calendar.js';
import { controllerDocument } from './helpers/controller-dom.mjs';

const DAY = 86400;
const start = Date.parse('2024-11-09T00:00:00Z') / 1000;
const days = Array.from({ length: 730 }, (_, index) => ({ at: start + index * DAY, date: calendarDate(start + index * DAY, 0), value: index }));

test('calendar windows bound two years to one month, then support explicit year and month navigation', () => {
  const window = calendarWindow(days);
  assert.deepEqual(window.years, ['2024', '2025', '2026']);
  assert.equal(window.year, '2026');
  assert.equal(window.month, '2026-11');
  assert.ok(window.days.length <= 31);
  const year = calendarWindow(days, { year: '2025', month: '' });
  assert.equal(year.days.length, 365);
  assert.equal(year.months.length, 12);
  const month = calendarWindow(days, { year: '2025', month: '2025-02' });
  assert.equal(month.days.length, 28);
  assert.ok(month.days.every(day => days.includes(day)), 'navigation retains exact daily facts');
  assert.equal(calendarWindow(days, { year: '2000', month: '2000-01' }).year, '2026');
});

test('short cross-year windows retain their full dates and selected months never spill across years', () => {
  const crossing = days.filter(day => day.date >= '2024-12-28' && day.date <= '2025-01-03');
  assert.deepEqual(calendarWindow(crossing).days, crossing);
  const january = calendarWindow(crossing, { month: '2025-01', year: '' });
  assert.deepEqual(january.days.map(day => day.date), ['2025-01-01', '2025-01-02', '2025-01-03']);
  assert.deepEqual(calendarWindow([]).days, []);
});

test('date input restoration uses the inclusive last date of an exclusive upper bound', () => {
  const from = new Date(2025, 1, 1).getTime() / 1000;
  const to = new Date(2025, 1, 3).getTime() / 1000;
  assert.deepEqual(rangeInputValues({ from, to }), { from: '2025-02-01', to: '2025-02-02' });
  assert.deepEqual(rangeInputValues(null), { from: '', to: '' });
  assert.equal(calendarDate(Date.parse('2024-12-31T23:00:00Z') / 1000, 345), '2025-01-01');
  assert.match(calendarRangeLabel(from, to), /^2025-02-01 00:00 ～ 2025-02-03 00:00$/);
});

test('calendar native controls change only the selected window and keyboard movement stays bounded', async () => {
  const doc = controllerDocument();
  const changes = [];
  const navigation = calendarNavigation(days, {}, (...args) => changes.push(args), { doc, prefix: 'usage-calendar' });
  const year = navigation.node.children[0].children[1];
  const month = navigation.node.children[1].children[1];
  assert.equal(year.value, '2026');
  assert.equal(month.value, '2026-11');
  year.value = '2025';
  await year.dispatch('change');
  assert.deepEqual(changes[0], [{ year: '2025', month: '' }, 'usage-calendar-year']);
  month.value = '2026-01';
  await month.dispatch('change');
  assert.deepEqual(changes[1], [{ year: '2026', month: '2026-01' }, 'usage-calendar-month']);
  assert.equal(calendarFocusIndex(0, 'ArrowLeft', 31), 0);
  assert.equal(calendarFocusIndex(30, 'ArrowRight', 31), 30);
  assert.equal(calendarFocusIndex(10, 'ArrowUp', 31), 9);
  assert.equal(calendarFocusIndex(10, 'ArrowDown', 31), 11);
  assert.equal(calendarFocusIndex(10, 'Home', 31), 0);
  assert.equal(calendarFocusIndex(10, 'End', 31), 30);
  assert.equal(calendarFocusIndex(10, 'Enter', 31), null);
  const grid = doc.createElement('div');
  const buttons = Array.from({ length: 31 }, () => doc.createElement('button'));
  grid.querySelectorAll = () => buttons;
  bindCalendarKeys(grid);
  await grid.dispatch('keydown', { target: buttons[10], key: 'ArrowRight' });
  assert.equal(doc.activeElement, buttons[17]);
});
