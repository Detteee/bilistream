import assert from 'node:assert/strict';
import { test } from 'node:test';
import { liveStatusLabel, premiereThumbMarkClass, showPremiereThumbMark, updateViewerCount, watchUrl } from '../src/js/stream-card.js';
import { formatScheduledStart } from '../src/js/format.js';
import { placeholderKind, toCardModel } from '../src/js/stream-model.js';

test('placeholderKind is Niconico first, then Twitch, else radio', () => {
  assert.equal(placeholderKind(toCardModel({
    link: 'https://www.nicovideo.jp/watch/lv1',
    placeholder_type: 'twitch',
  })), 'niconico');
  assert.equal(placeholderKind(toCardModel({
    link: 'https://www.twitch.tv/example_channel_001',
  })), 'twitch');
  assert.equal(placeholderKind(toCardModel({
    is_placeholder: true,
    placeholder_type: 'twitch',
  })), 'twitch');
  assert.equal(placeholderKind(toCardModel({ link: '' })), 'radio');
});

test('watchUrl prefers the platform link and skips YouTube ids on placeholders', () => {
  assert.equal(
    watchUrl(toCardModel({ link: 'https://www.twitch.tv/example_channel_001' })),
    'https://www.twitch.tv/example_channel_001',
  );
  assert.equal(
    watchUrl(toCardModel({ id: 'vid1', is_placeholder: false })),
    'https://www.youtube.com/watch?v=vid1',
  );
  assert.equal(
    watchUrl(toCardModel({ id: 'lv1', is_placeholder: true })),
    '',
  );
});

function viewersHost() {
  const classes = new Set();
  const element = {
    textContent: '',
    classList: {
      toggle(name, force) {
        if (force) classes.add(name);
        else classes.delete(name);
      },
      contains: (name) => classes.has(name),
    },
  };
  return {
    card: { querySelector: () => element },
    element,
    hidden: () => classes.has('hidden'),
  };
}

test('liveStatusLabel is Premiere or 直播中', () => {
  assert.equal(liveStatusLabel(true), 'Premiere');
  assert.equal(liveStatusLabel(false), '直播中');
});

test('showPremiereThumbMark is live and upcoming Premieres, not true live or placeholders', () => {
  assert.equal(showPremiereThumbMark(toCardModel({ status: 'live', is_premiere: true })), true);
  assert.equal(showPremiereThumbMark(toCardModel({ status: 'upcoming', is_premiere: true })), true);
  assert.equal(showPremiereThumbMark(toCardModel({ status: 'live' })), false);
  assert.equal(showPremiereThumbMark(toCardModel({ status: 'upcoming' })), false);
  assert.equal(showPremiereThumbMark(toCardModel({
    status: 'live',
    is_premiere: true,
    is_placeholder: true,
  })), false);
});

test('premiereThumbMarkClass is live red vs upcoming dark', () => {
  assert.equal(
    premiereThumbMarkClass(toCardModel({ status: 'live', is_premiere: true })),
    'stream-premiere',
  );
  assert.equal(
    premiereThumbMarkClass(toCardModel({ status: 'upcoming', is_premiere: true })),
    'stream-premiere stream-premiere-upcoming',
  );
});

function cssBlock(css, selector) {
  const escaped = selector
    .replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
    .replace(/,\s*/g, ',\\s*');
  const match = css.match(new RegExp(`${escaped}\\s*\\{[^}]+\\}`));
  assert.ok(match, `shared.css must declare ${selector}`);
  return match[0];
}

test('Premiere cover overlay is wired in shared CSS and createThumb', async () => {
  const { readFileSync } = await import('node:fs');
  const css = readFileSync(new URL('../src/shared.css', import.meta.url), 'utf8');
  const js = readFileSync(new URL('../src/js/stream-card.js', import.meta.url), 'utf8');
  assert.match(css, /\.stream-thumb-premiere \{/,
    'shared.css owns the left-bottom Premiere overlay (public page loads this file)');
  assert.match(css, /\.stream-thumb-premiere \{[\s\S]*?left: 0;[\s\S]*?bottom: 0;/,
    'the overlay sits at left-bottom, not over duration or 正在转播');
  assert.match(js, /stream-thumb-premiere/,
    'createThumb paints the Premiere overlay class');
  assert.match(js, /showPremiereThumbMark/,
    'createThumb uses the overlay helper');
  assert.match(js, /premiereThumbMarkClass/,
    'createThumb uses the live/upcoming class helper');
});

test('upcoming Premiere cover pill is dark, not --live', async () => {
  const { readFileSync } = await import('node:fs');
  const css = readFileSync(new URL('../src/shared.css', import.meta.url), 'utf8');
  const sharedShape = cssBlock(css, '.stream-on-air,\n.stream-premiere');
  assert.doesNotMatch(sharedShape, /var\(--live\)/,
    '.stream-on-air, .stream-premiere must not force live red onto upcoming');
  const livePremiere = cssBlock(css, '.stream-on-air,\n.stream-premiere:not(.stream-premiere-upcoming)');
  assert.match(livePremiere, /var\(--live\)/,
    'live Premiere keeps the same --live red as 正在转播');
  const upcoming = cssBlock(css, '.stream-premiere-upcoming');
  const duration = cssBlock(css, '.stream-duration');
  const background = (block) => {
    const match = block.match(/background:\s*([^;]+);/);
    assert.ok(match, `expected a background in ${block}`);
    return match[1].trim();
  };
  assert.equal(
    background(upcoming),
    background(duration),
    'upcoming Premiere uses the .stream-duration dark overlay',
  );
  assert.doesNotMatch(upcoming, /var\(--live\)/,
    'upcoming Premiere must not use --live');
  assert.doesNotMatch(background(upcoming), /var\(--live\)/,
    'upcoming Premiere background must not use --live');
});

test('stream thumbnails crop letterboxing in every layout and keep the public switcher right-aligned', async () => {
  const { readFileSync } = await import('node:fs');
  const shared = readFileSync(new URL('../src/shared.css', import.meta.url), 'utf8');
  const publicCss = readFileSync(new URL('../public-src/public.css', import.meta.url), 'utf8');
  const frameBase = cssBlock(shared, '.stream-thumb');
  assert.match(frameBase, /overflow:\s*hidden;/);
  const imageBase = cssBlock(shared, '.stream-thumb img');
  assert.match(imageBase, /transform:\s*scale\(1\.14\);/);
  const frame = cssBlock(shared, '.streams-grid[data-stream-layout="rows"] .stream-thumb');
  assert.match(frame, /aspect-ratio:\s*16\s*\/\s*9;/);
  assert.match(frame, /overflow:\s*hidden;/);
  const image = cssBlock(
    shared,
    '.streams-grid[data-stream-layout="rows"] .stream-thumb img,\n.streams-grid[data-stream-layout="rows"] .stream-thumb-placeholder',
  );
  assert.match(image, /aspect-ratio:\s*16\s*\/\s*9;/);
  assert.match(image, /object-fit:\s*cover;/);
  assert.match(
    shared,
    /@media \(max-width: 560px\) \{[\s\S]*?.streams-grid\[data-stream-layout="rows"\] .stream-card \{[^}]*flex-direction: column;/,
  );
  assert.match(
    shared,
    /@media \(max-width: 560px\) \{[\s\S]*?.streams-grid\[data-stream-layout="rows"\] .stream-thumb \{[^}]*aspect-ratio: 16 \/ 9;/,
  );
  assert.match(publicCss, /#public-streams \.stream-layout-switcher\s*\{\s*margin-left:\s*auto;/);
});

test('formatScheduledStart uses 开播 or 首映 in every template', () => {
  const past = new Date(Date.now() - 60_000).toISOString();
  const minutes = new Date(Date.now() + 25 * 60_000).toISOString();
  const hours = new Date(Date.now() + 6 * 3600_000).toISOString();
  const days = new Date(Date.now() + 3 * 24 * 3600_000).toISOString();
  assert.match(formatScheduledStart(past), /^即将开播 \(/);
  assert.match(formatScheduledStart(past, true), /^即将首映 \(/);
  assert.match(formatScheduledStart(minutes), /分钟内开播 \(/);
  assert.match(formatScheduledStart(minutes, true), /分钟内首映 \(/);
  assert.match(formatScheduledStart(hours), /小时内开播 \(/);
  assert.match(formatScheduledStart(hours, true), /小时内首映 \(/);
  assert.match(formatScheduledStart(days), /开播 \(/);
  assert.match(formatScheduledStart(days, true), /首映 \(/);
  assert.equal(formatScheduledStart(days, true).includes('开播'), false);
});

test('updateViewerCount paints a finite count and hides empties', () => {
  const { card, element, hidden } = viewersHost();
  updateViewerCount(card, 1234);
  assert.equal(element.textContent, `• ${Number(1234).toLocaleString()} 观看`);
  assert.equal(hidden(), false);
  updateViewerCount(card, null);
  assert.equal(element.textContent, '');
  assert.equal(hidden(), true);
});
