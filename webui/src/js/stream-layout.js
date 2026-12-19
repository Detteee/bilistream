// stream-layout.js — shared 直播与预告 display preference for both pages.

const STREAM_LAYOUTS = new Set(['grid', 'rows', 'compact']);
const STREAM_LAYOUT_STORAGE_KEY = 'stream-layout';

export function initStreamLayoutControls() {
  const container = document.getElementById('streams-list');
  const buttons = [...document.querySelectorAll('[data-stream-layout-option]')];
  if (!container || buttons.length === 0) return;

  let currentLayout = 'grid';
  try {
    const savedLayout = window.localStorage.getItem(STREAM_LAYOUT_STORAGE_KEY);
    if (STREAM_LAYOUTS.has(savedLayout)) currentLayout = savedLayout;
  } catch (error) {
    // The layout controls still work when browser storage is unavailable.
  }

  function applyLayout(layout, persist) {
    if (!STREAM_LAYOUTS.has(layout)) return;
    container.dataset.streamLayout = layout;
    buttons.forEach((button) => {
      button.setAttribute('aria-pressed', String(button.dataset.streamLayoutOption === layout));
    });
    if (!persist) return;
    try {
      window.localStorage.setItem(STREAM_LAYOUT_STORAGE_KEY, layout);
    } catch (error) {
      // The selected layout remains active until the page is closed.
    }
  }

  applyLayout(currentLayout, false);
  buttons.forEach((button) => {
    button.addEventListener('click', () => applyLayout(button.dataset.streamLayoutOption, true));
  });
}
