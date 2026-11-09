import assert from 'node:assert/strict';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { openNotifyPage, refreshNotifyFromEvent } from './notify-navigation-tools.mjs';

function disclosureMetrics(selector) {
  const disclosure = document.querySelector(selector);
  const summary = disclosure?.querySelector(':scope > summary');
  if (!summary) return null;
  const style = getComputedStyle(summary);
  const indicator = getComputedStyle(summary, '::after');
  const hierarchy = ['section', 'editor', 'detail'].find(kind => disclosure.classList.contains(`disclosure-panel--${kind}`)) || 'specialized';
  const bounds = summary.getBoundingClientRect();
  const parentStyle = getComputedStyle(disclosure);
  const canvas = document.createElement('canvas');
  canvas.width = 1;
  canvas.height = 1;
  const context = canvas.getContext('2d', { willReadFrequently: true });
  const color = value => {
    context.clearRect(0, 0, 1, 1);
    context.fillStyle = value;
    context.fillRect(0, 0, 1, 1);
    return [...context.getImageData(0, 0, 1, 1).data].map((channel, index) => index === 3 ? channel / 255 : channel);
  };
  const blend = (front, back) => front.slice(0, 3).map((channel, index) => channel * front[3] + back[index] * (1 - front[3]));
  const background = node => {
    const ancestors = [];
    for (let current = node; current; current = current.parentElement) ancestors.push(current);
    return ancestors.reverse().reduce((value, current) => blend(color(getComputedStyle(current).backgroundColor), value), [255, 255, 255]);
  };
  const luminance = value => {
    const channels = value.slice(0, 3).map(channel => {
      const linear = channel / 255;
      return linear <= .04045 ? linear / 12.92 : ((linear + .055) / 1.055) ** 2.4;
    });
    return channels[0] * .2126 + channels[1] * .7152 + channels[2] * .0722;
  };
  const contrast = (foreground, backdrop) => {
    const first = luminance(foreground);
    const second = luminance(backdrop);
    return (Math.max(first, second) + .05) / (Math.min(first, second) + .05);
  };
  const backdrop = background(summary);
  const indicatorBackdrop = blend(color(indicator.backgroundColor), backdrop);
  const cueBorders = ['borderTopWidth', 'borderRightWidth', 'borderBottomWidth', 'borderLeftWidth'].map(key => parseFloat(indicator[key]));
  const textCue = !['none', 'normal', '""', "''"].includes(indicator.content);
  const graphicCue = parseFloat(indicator.width) > 0 && parseFloat(indicator.height) > 0 && cueBorders.some(width => width > 0);
  const bodyText = [...disclosure.querySelectorAll(':scope > :not(summary) :is(p,dd,dt,small,strong,h4,h5)')]
    .filter(node => node.checkVisibility() && node.textContent.trim());
  return {
    open: disclosure.open,
    hierarchy,
    height: bounds.height,
    width: bounds.width,
    availableWidth: disclosure.clientWidth - parseFloat(parentStyle.paddingLeft) - parseFloat(parentStyle.paddingRight),
    title: summary.textContent.trim(),
    summaryBorders: ['borderTopWidth', 'borderRightWidth', 'borderBottomWidth', 'borderLeftWidth'].map(key => parseFloat(style[key])),
    summaryBackgroundAlpha: color(style.backgroundColor)[3],
    textDecoration: style.textDecorationLine,
    indicator: indicator.content,
    indicatorVisible: indicator.display !== 'none' && Number(indicator.opacity) > 0 && (textCue || graphicCue),
    indicatorTransform: indicator.transform,
    indicatorWidth: parseFloat(indicator.width),
    indicatorHeight: parseFloat(indicator.height),
    indicatorBorders: cueBorders,
    indicatorPadding: ['paddingTop', 'paddingRight', 'paddingBottom', 'paddingLeft'].map(key => parseFloat(indicator[key])),
    indicatorBackgroundAlpha: color(indicator.backgroundColor)[3],
    marker: getComputedStyle(summary, '::marker').content,
    overflow: document.documentElement.scrollWidth > innerWidth + 1,
    summaryOverflow: summary.scrollWidth > summary.clientWidth + 1,
    focusVisible: summary.matches(':focus-visible') && style.outlineStyle !== 'none' && parseFloat(style.outlineWidth) > 0,
    summaryContrast: contrast(blend(color(style.color), backdrop), backdrop),
    indicatorContrast: contrast(blend(color(indicator.color), indicatorBackdrop), indicatorBackdrop),
    minimumBodyContrast: bodyText.length ? Math.min(...bodyText.map(node => {
      const backdrop = background(node);
      return contrast(blend(color(getComputedStyle(node).color), backdrop), backdrop);
    })) : null,
  };
}

export async function checkDisclosures({ base, context, command, evaluate, waitFor, capture, captureDir }) {
  const element = id => `document.getElementById(${JSON.stringify(id)})`;
  const select = selector => `document.querySelector(${JSON.stringify(selector)})`;
  const key = value => command('input.performActions', { context, actions: [{ type: 'key', id: 'disclosure-keyboard',
    actions: [{ type: 'keyDown', value }, { type: 'keyUp', value }] }] });
  const page = name => openNotifyPage({ evaluate, waitFor }, name);
  const idle = () => evaluate('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))');
  const metrics = async selector => JSON.parse(await evaluate(`JSON.stringify((${disclosureMetrics})(${JSON.stringify(selector)}))`));
  const evidence = [];
  const localWrites = async () => (await (await fetch(`${base}/mock/writes`)).json()).length;
  const sharedWrites = async () => (await (await fetch(`${base}/mock/shared-stats`)).json()).data.calls.filter(call => call.kind === 'write').length;
  const presentationOnly = async (name, action) => {
    await idle();
    await evaluate(`window.disclosureFetchOriginal=window.fetch;window.disclosureRequests=[];
      window.fetch=function(input,options){const path=new URL(typeof input==='string'?input:input.url,location.href).pathname;
        if(path.startsWith('/api/'))window.disclosureRequests.push({path,method:options?.method||input?.method||'GET'});
        return window.disclosureFetchOriginal.call(this,input,options);}`);
    try {
      await action();
      await idle();
      const requests = JSON.parse(await evaluate('JSON.stringify(window.disclosureRequests)'));
      assert.deepEqual(requests, [], `${name} is a presentation-only action`);
    } finally {
      await evaluate('window.fetch=window.disclosureFetchOriginal;delete window.disclosureFetchOriginal;delete window.disclosureRequests');
    }
  };
  const ensureOpen = async (selector, open) => {
    if (await evaluate(`${select(selector)}.open`) !== open) await evaluate(`${select(selector)}.querySelector(':scope > summary').click()`);
    await waitFor(`${select(selector)}.open===${open}`);
  };
  const exercise = async (selector, name, hierarchy) => {
    await ensureOpen(selector, false);
    await presentationOnly(name, async () => {
      const closedBefore = await metrics(selector);
      if (hierarchy) assert.equal(closedBefore.hierarchy, hierarchy, `${name} has its intended content hierarchy`);
      await evaluate(`${select(selector)}.querySelector(':scope > summary').focus()`);
      await key('\uE007');
      await waitFor(`${select(selector)}.open`);
      const opened = await metrics(selector);
      assert.equal(opened.focusVisible, true, `${name} keyboard focus remains visible`);
      assert.equal(opened.indicatorVisible, true, `${name} has a visible open-state cue`);
      assert.notEqual(`${opened.indicator}|${opened.indicatorTransform}`, `${closedBefore.indicator}|${closedBefore.indicatorTransform}`, `${name} cue changes with native expanded state`);
      await key(' ');
      await waitFor(`!${select(selector)}.open`);
      const closed = await metrics(selector);
      assert.equal(closed.indicatorVisible, true, `${name} has a visible closed-state cue`);
      assert.equal(`${closed.indicator}|${closed.indicatorTransform}`, `${closedBefore.indicator}|${closedBefore.indicatorTransform}`, `${name} cue returns to its closed state`);
      await evaluate(`${select(selector)}.querySelector(':scope > summary').scrollIntoView({block:'center',behavior:'instant'})`);
      const point = JSON.parse(await evaluate(`JSON.stringify((()=>{const node=${select(selector)}.querySelector(':scope > summary');const box=node.getBoundingClientRect();
        const pointerX=Math.round(box.left+box.width*.82),pointerY=Math.round(box.top+box.height/2);
        return {x:pointerX,y:pointerY,inside:document.elementFromPoint(pointerX,pointerY)?.closest('summary')===node};})())`));
      assert.equal(point.inside, true, `${name} header area is clickable beyond the title`);
      await command('input.performActions', { context, actions: [{ type: 'pointer', id: 'disclosure-pointer', parameters: { pointerType: 'mouse' }, actions: [
        { type: 'pointerMove', x: point.x, y: point.y, origin: 'viewport' },
        { type: 'pointerDown', button: 0 }, { type: 'pointerUp', button: 0 },
      ] }] });
      await waitFor(`${select(selector)}.open`);
    });
  };
  const captureStates = async (selector, name, { closed = true, bodySelector, gridSelector, columns, hierarchy, contextSelector } = {}) => {
    for (const width of [375, 1440]) for (const theme of ['dark', 'light']) {
      await command('browsingContext.setViewport', { context, viewport: { width, height: 1100 }, devicePixelRatio: 1 });
      await evaluate(`document.documentElement.classList.toggle('light-theme',${theme === 'light'})`);
      for (const open of closed ? [false, true] : [true]) {
        await ensureOpen(selector, open);
        await evaluate(`${contextSelector ? select(contextSelector) : `${select(selector)}.querySelector(':scope > summary')`}.scrollIntoView({block:'start',behavior:'instant'});window.scrollBy(0,-110)`);
        await capture(join(captureDir, `${name}-${open ? 'open' : 'closed'}-${width}-${theme}.png`));
        const measured = await metrics(selector);
        assert.equal(measured.hierarchy, hierarchy, `${name} uses its intended hierarchy`);
        assert.ok(measured.height >= 44, `${name} ${width}/${theme} has a44px header`);
        if (hierarchy === 'detail') {
          assert.deepEqual(measured.summaryBorders, [0, 0, 0, 0], `${name} compact help does not have a panel outline`);
          assert.equal(measured.summaryBackgroundAlpha, 0, `${name} compact help has no filled header`);
          assert.match(measured.textDecoration, /underline/, `${name} descriptive text remains visibly actionable`);
          if (measured.title.length <= 20 && measured.availableWidth >= 220) {
            assert.ok(measured.width < measured.availableWidth - 24, `${name} short help remains intrinsic-width rather than a full-width panel`);
          }
          assert.doesNotMatch(measured.indicator, /展开|收起/, `${name} avoids a duplicate generic action label`);
        } else {
          assert.ok(measured.width >= measured.availableWidth - 2, `${name} uses its section or form-group width`);
        }
        assert.equal(measured.indicatorBackgroundAlpha, 0, `${name} has no nested filled cue button`);
        assert.deepEqual(measured.indicatorPadding, [0, 0, 0, 0], `${name} has no padded cue badge`);
        if (hierarchy === 'section') {
          assert.deepEqual(measured.indicatorBorders, [0, 0, 0, 0], `${name} section action is unboxed`);
          assert.match(measured.indicator, open ? /收起/ : /展开/);
        } else {
          assert.ok(measured.indicatorWidth <= 12 && measured.indicatorHeight <= 12, `${name} uses an unboxed chevron`);
          assert.equal(measured.indicatorBorders.filter(value => value > 0).length, 2, `${name} cue is a chevron, not a bordered button`);
        }
        assert.equal(measured.overflow, false, `${name} page does not overflow`);
        assert.equal(measured.summaryOverflow, false, `${name} title and action fit`);
        assert.equal(measured.indicatorVisible, true, `${name} indicator remains visible`);
        assert.ok(measured.summaryContrast >= 4.5, `${name} ${width}/${theme} header contrast ${measured.summaryContrast}`);
        assert.ok(measured.indicatorContrast >= 4.5, `${name} ${width}/${theme} action contrast ${measured.indicatorContrast}`);
        if (open && measured.minimumBodyContrast != null) assert.ok(measured.minimumBodyContrast >= 4.5,
          `${name} ${width}/${theme} body contrast ${measured.minimumBodyContrast}`);
        if (open && bodySelector) assert.equal(await evaluate(`${select(bodySelector)}?.checkVisibility()`), true, `${name} expanded content is visible`);
        if (open && gridSelector) {
          const layouts = JSON.parse(await evaluate(`JSON.stringify([...document.querySelectorAll(${JSON.stringify(gridSelector)})].map(grid=>{
            const rows=[];const bounds=grid.getBoundingClientRect();
            for(const child of grid.children){if(!child.checkVisibility())continue;const box=child.getBoundingClientRect();
              let row=rows.find(candidate=>Math.abs(candidate.top-box.top)<2);
              if(!row){row={top:box.top,cells:[]};rows.push(row);}
              row.cells.push({left:box.left,right:box.right,width:box.width});}
            return {left:bounds.left,right:bounds.right,rows};}))`));
          const expectedColumns = width <= 560 ? columns.mobile : columns.desktop;
          assert.ok(layouts.length > 0, `${name} exposes a measured content grid`);
          for (const layout of layouts) {
            const count = layout.rows.reduce((total, row) => total + row.cells.length, 0);
            const expectedRows = Array.from({ length: Math.ceil(count / expectedColumns) }, (_, index) => Math.min(expectedColumns, count - index * expectedColumns));
            assert.deepEqual(layout.rows.map(row => row.cells.length), expectedRows, `${name} ${width}/${theme} card rows use ${expectedColumns} columns`);
            for (const row of layout.rows) for (const [index, cell] of row.cells.entries()) {
              assert.ok(cell.width > 0 && cell.left >= layout.left - 1 && cell.right <= layout.right + 1, `${name} cards remain inside their content grid`);
              if (index) assert.ok(cell.left >= row.cells[index - 1].right - 1, `${name} adjacent cards do not overlap`);
              assert.ok(Math.abs(cell.width - layout.rows[0].cells[0].width) < 2, `${name} cards retain equal column widths`);
            }
          }
          measured.contentLayout = { columns: expectedColumns, layouts };
        }
        evidence.push({ name, width, theme, ...measured });
      }
    }
  };
  const captureResting = async (selector, name, contextSelector = selector) => {
    const previouslyOpen = await evaluate(`${select(selector)}.open`);
    for (const width of [375, 1440]) for (const theme of ['dark', 'light']) {
      await command('browsingContext.setViewport', { context, viewport: { width, height: 1100 }, devicePixelRatio: 1 });
      await evaluate(`document.documentElement.classList.toggle('light-theme',${theme === 'light'})`);
      await ensureOpen(selector, false);
      await evaluate(`document.activeElement?.blur();${select(contextSelector)}.scrollIntoView({block:'start',behavior:'instant'});window.scrollBy(0,-150)`);
      await command('input.performActions', { context, actions: [{ type: 'pointer', id: 'disclosure-pointer', parameters: { pointerType: 'mouse' },
        actions: [{ type: 'pointerMove', x: 0, y: 0, origin: 'viewport' }] }] });
      await capture(join(captureDir, `hierarchy-resting-${name}-closed-${width}-${theme}.png`));
      const measured = await metrics(selector);
      assert.equal(measured.open, false, `${name} resting screenshot remains collapsed`);
      assert.equal(measured.focusVisible, false, `${name} resting screenshot excludes keyboard focus decoration`);
      evidence.push({ name: `hierarchy-resting-${name}`, width, theme, ...measured });
    }
    await ensureOpen(selector, previouslyOpen);
  };

  await fetch(`${base}/mock/notify-mode?mode=bot-takeover`);
  await fetch(`${base}/mock/shared-control`, { method: 'POST', headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ reset: true, writer: 'ny', characters: { count: 9, publication: 'current' } }) });
  await command('browsingContext.reload', { context, wait: 'complete' });
  await waitFor("document.documentElement.classList.contains('app-ready')");
  await page('resources/persona');
  await waitFor(`${element('notify-llm-management-text')}.textContent.includes('本页') && !${element('notify-llm-pins')}.readOnly && Boolean(${element('notify-llm-provider-edit-p1')})`);
  const draft = '折叠布局验证：保留这份尚未保存的置顶草稿。';
  await evaluate(`${element('notify-llm-pins')}.value=${JSON.stringify(draft)};${element('notify-llm-pins')}.dispatchEvent(new Event('input',{bubbles:true}))`);
  const writesBefore = { local: await localWrites(), shared: await sharedWrites() };

  await page('overview');
  await waitFor("document.querySelectorAll('.notify-llm-context-row').length===2");
  assert.equal(await evaluate(`${element('notify-llm-context')}.open`), false);
  await exercise('#notify-llm-context', 'latest-context', 'section');
  const contextRows = JSON.parse(await evaluate(`JSON.stringify([...document.querySelectorAll('.notify-llm-context-row')].map(row=>({
    group:row.dataset.localId,total:row.querySelector('.notify-llm-context-total').textContent,
    facts:row.querySelector('.notify-llm-context-facts').textContent,
    bar:row.querySelector('.notify-llm-context-bar')?.getAttribute('aria-label'),
    segments:[...row.querySelectorAll('.notify-llm-context-segment')].map(segment=>Number(segment.style.flexGrow)),
    segmentColors:[...row.querySelectorAll('.notify-llm-context-segment')].map(segment=>({key:segment.dataset.section,color:segment.dataset.color})),
    sources:[...row.querySelectorAll('.notify-llm-context-source')].map(source=>({key:source.dataset.section,color:source.dataset.color,
      label:source.querySelector('.notify-llm-context-source-label').textContent,
      count:source.querySelector('.notify-llm-context-source-count').textContent,
      size:source.querySelector('.notify-llm-context-source-size').textContent,
      share:source.querySelector('.notify-llm-context-source-share').textContent})),
    note:row.querySelector('.notify-llm-context-composition-note').textContent})))`));
  assert.deepEqual(contextRows.map(row => row.group), ['1', '2']);
  assert.equal(contextRows[0].sources.length, 6);
  assert.equal(contextRows[1].sources.length, 3);
  assert.deepEqual(contextRows[0].segments, [260, 1430, 210, 120, 840, 260]);
  assert.deepEqual(contextRows[1].segments, [880, 360, 740]);
  assert.match(contextRows[0].total, /字/);
  assert.doesNotMatch(contextRows[0].total, /token/i);
  assert.match(contextRows[0].facts, /@|点名/);
  assert.ok(contextRows.every(row => row.bar && /分节|来源|参考/.test(row.note)));
  assert.match(contextRows[0].sources.find(row => row.key === 'transcript').count, /14\s*行/);
  assert.match(contextRows[0].sources.find(row => row.key === 'transcript').size, /字/);
  assert.equal(contextRows[0].sources.find(row => row.key === 'knowledge'), undefined);
  const sourceColors = new Map();
  let repeatedColors = 0;
  for (const row of contextRows) for (const source of row.sources) {
    assert.match(source.color, /^\d+$/, 'each context source has an explicit palette identity');
    assert.equal(row.segmentColors.find(segment => segment.key === source.key)?.color, source.color, 'source card and composition segment share a color');
    if (sourceColors.has(source.key)) {
      assert.equal(source.color, sourceColors.get(source.key), 'the same source keeps its color across groups and ordering');
      repeatedColors++;
    }
    sourceColors.set(source.key, source.color);
  }
  assert.ok(repeatedColors >= 2, 'the fixture exercises repeated sources in different group positions');
  await captureStates('#notify-llm-context', 'disclosure-context', { hierarchy: 'section', bodySelector: '.notify-llm-context-sources',
    gridSelector: '.notify-llm-context-sources', columns: { mobile: 2, desktop: 3 } });
  await captureResting('#notify-llm-context', 'main-context');
  await refreshNotifyFromEvent({ base, evaluate, waitFor });
  assert.equal(await evaluate(`${element('notify-llm-context')}.open`), true, 'status refresh preserves expanded context');
  assert.equal(await evaluate(`${element('notify-llm-pins')}.value`), draft);

  await page('resources/models');
  await exercise('#notify-llm-media-details', 'media-guide', 'detail');
  assert.equal(await evaluate("document.querySelectorAll('#notify-llm-media-details .notify-media-limit').length"), 4);
  assert.deepEqual(JSON.parse(await evaluate("JSON.stringify([...document.querySelectorAll('#notify-llm-media-details .notify-media-samples')].map(row=>row.children.length))")), [4, 6]);
  const media = await evaluate(`${element('notify-llm-media-details')}.textContent`);
  assert.match(media, /4\s*帧/); assert.match(media, /6\s*帧/); assert.match(media, /5\s*分钟/);
  assert.match(media, /不做语音转写/); assert.match(media, /缺失正文不会补抓/);
  await captureStates('#notify-llm-media-details', 'disclosure-media', { hierarchy: 'detail', contextSelector: '.notify-llm-media-guide', bodySelector: '.notify-media-limits',
    gridSelector: '.notify-media-limits', columns: { mobile: 1, desktop: 2 } });
  await captureResting('#notify-llm-media-details', 'media-help', '.notify-llm-media-guide');

  await evaluate(`${element('notify-llm-provider-edit-p1')}.click()`);
  await waitFor(`Boolean(${element('notify-llm-model-row-p1-0')})`);
  const model = '#notify-llm-model-row-p1-0';
  await ensureOpen(model, true);
  await evaluate(`${element('notify-llm-model-ctx-p1-0')}.value='64k';${element('notify-llm-model-ctx-p1-0')}.dispatchEvent(new Event('input',{bubbles:true}))`);
  const modelName = '示例模型：用于验证手机上较长名称仍能完整换行，并保留清晰可见的展开入口与独立参数草稿';
  await evaluate(`${element('notify-llm-model-name-p1-0')}.value=${JSON.stringify(modelName)};${element('notify-llm-model-name-p1-0')}.dispatchEvent(new Event('input',{bubbles:true}));${element('notify-llm-model-efforts-p1-0')}.click();${element('notify-llm-model-efforts-p1-0')}.click()`);
  assert.match(await evaluate(`${select(model)}.querySelector('summary').textContent`), /示例模型：用于验证手机上较长名称/);
  await exercise('#notify-llm-provider-card-p1 .notify-llm-provider-details', 'provider-advanced', 'editor');
  await captureStates('#notify-llm-provider-card-p1 .notify-llm-provider-details', 'disclosure-provider-advanced', {
    hierarchy: 'editor', contextSelector: '#notify-llm-provider-card-p1',
  });
  await captureResting('#notify-llm-provider-card-p1 .notify-llm-provider-details', 'provider-advanced');
  for (const width of [375, 1440]) for (const theme of ['dark', 'light']) {
    await command('browsingContext.setViewport', { context, viewport: { width, height: 1100 }, devicePixelRatio: 1 });
    await evaluate(`document.documentElement.classList.toggle('light-theme',${theme === 'light'})`);
    await presentationOnly('model editor fold', async () => {
      await ensureOpen(model, false);
      await evaluate(`${select(model)}.querySelector('summary').focus()`);
      await key('\uE007');
      await waitFor(`${select(model)}.open`);
    });
    await evaluate(`${select(model)}.scrollIntoView({block:'start',behavior:'instant'});window.scrollBy(0,-110)`);
    await capture(join(captureDir, `disclosure-model-open-${width}-${theme}.png`));
    const measured = await metrics(model);
    assert.equal(measured.indicatorVisible, true, 'model affordance is not removed on mobile');
    assert.ok(measured.height >= 44); assert.equal(measured.summaryOverflow, false); assert.equal(measured.overflow, false);
    assert.equal(await evaluate(`${element('notify-llm-model-ctx-p1-0')}.value`), '64k');
    assert.equal(await evaluate(`${element('notify-llm-model-name-p1-0')}.value`), modelName);
    evidence.push({ name: 'model', width, theme, ...measured });
  }

  await exercise('.notify-save-legend', 'save-scopes', 'detail');
  assert.equal(await evaluate("document.querySelectorAll('.notify-save-scopes .notify-save-scope-guide').length"), 4);
  assert.equal(await evaluate("document.querySelectorAll('.notify-save-scopes .notify-save-flow').length"), 4);
  await captureStates('.notify-save-legend', 'disclosure-save-scopes', { hierarchy: 'detail', contextSelector: '#notify-save-dock', bodySelector: '.notify-save-scopes',
    gridSelector: '.notify-save-scopes', columns: { mobile: 1, desktop: 2 } });
  await captureResting('.notify-save-legend', 'save-help', '#notify-save-dock');
  await ensureOpen('.notify-save-legend', false);

  await page('resources/stickers');
  await evaluate("document.querySelector('[data-sticker-tab=library]').click()");
  await waitFor("Boolean(document.querySelector('.notify-sticker-detail'))");
  await exercise('.notify-sticker-detail', 'gallery-detail', 'detail');
  assert.equal(await evaluate("document.querySelector('.notify-sticker-tile input').checked"), false, 'opening detail does not select an image');
  assert.equal(await evaluate("getComputedStyle(document.querySelector('.notify-sticker-detail-body img')).objectFit"), 'contain');
  await captureStates('.notify-sticker-detail', 'disclosure-gallery', { hierarchy: 'detail', closed: false, bodySelector: '.notify-sticker-detail-body' });
  await evaluate("document.querySelector('.notify-sticker-detail > summary').focus()");
  await key('\uE00C');
  assert.equal(await evaluate("document.querySelector('.notify-sticker-detail').open"), false);
  assert.equal(await evaluate("document.activeElement===document.querySelector('.notify-sticker-detail > summary')"), true);

  await page('resources/persona');
  assert.equal(await evaluate(`${element('notify-llm-pins')}.value`), draft);
  await ensureOpen('#notify-character-panel', true);
  await evaluate(`${element('notify-character-browse')}.click()`);
  await waitFor(`${element('notify-character-list')}.children.length===9`);
  await evaluate("document.querySelector('[data-character-id=\"gemini.cat\"]').click()");
  await waitFor(`${element('notify-character-detail-body')}.textContent.includes('gemini.cat')`);
  await exercise('#notify-character-detail-body details:first-of-type', 'character-sources', 'detail');
  assert.ok(await evaluate("document.querySelectorAll('#notify-character-detail-body .disclosure-timeline .disclosure-source-card').length"));
  await captureStates('#notify-character-detail-body details:first-of-type', 'disclosure-character-sources', { hierarchy: 'detail', closed: false });
  await exercise('#notify-character-detail-body details:last-of-type', 'character-variants', 'detail');
  await captureStates('#notify-character-detail-body details:last-of-type', 'disclosure-character-variants', { hierarchy: 'detail', closed: false });
  await evaluate(`${element('notify-character-browser-close')}.click()`);
  assert.equal(await evaluate(`${element('notify-llm-pins')}.value`), draft);
  assert.equal(await localWrites(), writesBefore.local, 'disclosure suite performs no local writes');
  assert.equal(await sharedWrites(), writesBefore.shared, 'disclosure suite performs no shared writes');

  await page('assistants/learning');
  await waitFor(`Boolean(${element('notify-learning-change-lc_change')})`);
  await evaluate(`${element('notify-learning-change-lc_change')}.click()`);
  await waitFor("Boolean(document.querySelector('[data-learning-section=evidence] .disclosure-source-card'))");
  await exercise('[data-learning-section=evidence]', 'learning-evidence', 'detail');
  assert.match(await evaluate("document.querySelector('[data-learning-section=evidence] .disclosure-source-meta').textContent"), /收录时间.*发生时间.*未记录/);
  assert.match(await evaluate("document.querySelector('[data-learning-section=evidence] blockquote').textContent"), /示例词语的修订信息/);
  await captureStates('[data-learning-section=evidence]', 'disclosure-evidence-timeline', { hierarchy: 'detail', closed: false });

  await evaluate(`${element('tab-analytics')}.click()`);
  await waitFor(`Boolean(${element('usage-purposes')}) && ${element('view-analytics')}.classList.contains('is-active')`);
  await evaluate(`${element('analytics-tab-usage')}.click()`);
  await waitFor(`${element('analytics-usage')}.getAttribute('aria-busy')==='false' && !${element('usage-refresh')}.disabled && Boolean(${element('usage-trend-data')})`);
  await exercise('#usage-trend-data', 'usage-data', 'detail');
  await captureStates('#usage-trend-data', 'disclosure-usage-data', { hierarchy: 'detail', closed: false, bodySelector: '#usage-trend-data table' });

  await fetch(`${base}/mock/setup-mode`);
  await command('browsingContext.reload', { context, wait: 'complete' });
  await waitFor(`${element('setup-page')}.classList.contains('active')`);
  await evaluate(`${element('setup-step-1-next-btn')}.click();${element('setup-room')}.value='10000';${element('setup-step-2-next-btn')}.click()`);
  await waitFor(`!${element('setup-step-3')}.classList.contains('hidden')`);
  await exercise('#setup-favorites-panel', 'setup-favorites', 'editor');
  await captureStates('#setup-favorites-panel', 'disclosure-setup', { hierarchy: 'editor', closed: false });
  assert.equal(await localWrites(), writesBefore.local);
  assert.equal(await sharedWrites(), writesBefore.shared);
  await writeFile(join(captureDir, 'disclosure-validation.json'), JSON.stringify({ passed: true, widths: [375, 1440], themes: ['dark', 'light'],
    keyboard: ['Enter', 'Space', 'Escape'], fullHeaderPointer: true, presentationApiRequests: 0, localWrites: 0, sharedWrites: 0,
    pinsDraftPreserved: true, providerDraftPreserved: true, context: contextRows, evidence }, null, 2));
  console.log('Compiled disclosures: primary sections, quiet editor rows and compact contextual details, preserved visual content/native keyboard/drafts, no presentation API requests or writes, and375/1440light/dark passed.');
}
