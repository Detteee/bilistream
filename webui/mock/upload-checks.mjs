import assert from 'node:assert/strict';
import { join } from 'node:path';

export async function checkUploads({ context, command, evaluate, waitFor, capture, captureDir, reducedMotion = false }) {
  await evaluate(`{
    const original = window.fetch;
    window.queueFixture = {
      available: true, login: true, media_path_available: true,
      network: {revision:0, line:'alia', limit:8}, max_chunks:32,
      settings: { revision: 1, enabled: true, automatic: false, youtube: '', twitch: 'kamito_jp', storage_path: '/mnt/recordings' },
      status: { errors: {}, login_valid: true, yt_dlp: true, ffmpeg: true },
      entries: [{ job: { key: 'Twitch-12', revision: 1, title: '【12.15】测试录像', platform: 'Twitch',
        phase: 'uploading', cover: false, current: 2,
        parts: [{size:40,sent:40}, {size:50,sent:6}, {size:10,sent:0}] },
        submission: { tid: 65, tag: 'Kamito', source: 'https://www.twitch.tv/kamito_jp', desc: '直播日期' } }],
    };
    window.fetch = (url, options) => {
      if (String(url).endsWith('/api/manage/channels')) {
        const channels = [
          {name:'示例频道 001', platforms:{youtube:'UC1111111111111111111111'}},
          {name:'示例频道 002', platforms:{twitch:'demo_games'}},
        ];
        return Promise.resolve(Response.json({success:true, data:{channels}}));
      }
      if (!String(url).endsWith('/api/uploads')) return original(url, options);
      if (options?.method === 'POST') {
        window.queueAction = JSON.parse(options.body);
        if (window.queueRejectOperation && window.queueRejectOperation === window.queueAction.operation) {
          window.queueRejectOperation = '';
          return Promise.resolve(Response.json({success:false,message:'mock submit failure'}, {status:503}));
        }
        if (window.queueAction.action === 'speed_test') {
          const data = { tested_at: 1797320000, sample_bytes: 1048576, results: [
            {line:'txa', elapsed_ms:125}, {line:'alia', elapsed_ms:250}, {line:'other',error:'测速超时'},
          ] };
          return Promise.resolve(Response.json({ success:true, data }));
        }
        if (window.queueAction.action === 'network') {
          const {line,limit,revision} = window.queueAction;
          window.queueFixture.network = {line,limit,revision:revision+1};
          return Promise.resolve(Response.json({success:true,data:{revision:revision+1}}));
        }
        return Promise.resolve(Response.json({ success: true, data: {} }));
      }
      if (window.queueFixture.readError) {
        window.queueFixture.readError = false;
        return Promise.reject(new Error('mock refresh failure'));
      }
      return Promise.resolve(Response.json({ success: true, data: window.queueFixture }));
    };
    document.getElementById('tab-uploads').click();
  }`);
  await waitFor(`document.querySelector('.upload-row')?.textContent.includes('正在上传第 2 / 3 P · 46%')`);
  assert.equal(await evaluate(`getComputedStyle(document.querySelector('.upload-chevron')).transitionDuration.includes('0.22s')`), !reducedMotion);
  assert.equal(await evaluate(`getComputedStyle(document.querySelector('.upload-row .upload-badge'), '::before').animationName === 'upload-active-pulse'`), !reducedMotion);
  assert.equal(await evaluate(`getComputedStyle(document.querySelector('#tab-uploads'), '::after').transitionDuration.includes('0.22s')`), !reducedMotion);
  assert.equal(await evaluate(`getComputedStyle(document.querySelector('.toggle-slider')).transitionDuration.includes('0.14s')`), !reducedMotion);
  assert.equal(await evaluate(`document.getElementById('uploads-storage-path').value`), '/mnt/recordings');
  assert.equal(await evaluate(`document.querySelector('#uploads-youtube-source option[value="UC1111111111111111111111"]')?.textContent`),
    '示例频道 001 · YouTube 频道 · UC1111111111111111111111');
  assert.equal(await evaluate(`document.querySelector('#uploads-twitch-source option[value="kamito_jp"]')?.textContent`),
    '当前值 · Twitch · kamito_jp');
  const bars = `Array.from(document.querySelectorAll('.upload-row [role="progressbar"]'))`;
  assert.equal(await evaluate(`${bars}.map(p => p.getAttribute('aria-valuenow')).join(',')`), '46,100,12,0');
  assert.equal(await evaluate(`document.getElementById('tab-uploads').getAttribute('aria-selected')`), 'true');
  await evaluate(`document.querySelector('.upload-row summary').click()`);
  await evaluate(`window.uploadRefs = { row: document.querySelector('.upload-row'), summary: document.querySelector('.upload-row summary'), total: document.querySelector('.upload-state .upload-progress'), parts: Array.from(document.querySelectorAll('.upload-parts .upload-part')), partBars: Array.from(document.querySelectorAll('.upload-parts .upload-progress')) }; document.querySelector('.upload-row summary').focus()`);
  await evaluate(`window.queueFixture.entries[0].job.parts[1].sent = 30; window.queueFixture.entries[0].job.revision++; document.getElementById('uploads-refresh').click()`);
  await waitFor(`Number(document.querySelector('.upload-row').dataset.revision) === window.queueFixture.entries[0].job.revision`);
  assert.equal(await evaluate(`document.getElementById('uploads-refresh').dataset.feedback === 'done' && !document.getElementById('uploads-refresh').disabled && !document.getElementById('uploads-refresh').hasAttribute('aria-busy')`), true);
  assert.equal(await evaluate(`window.uploadRefs.row === document.querySelector('.upload-row') && window.uploadRefs.summary === document.querySelector('.upload-row summary') && window.uploadRefs.total === document.querySelector('.upload-state .upload-progress') && window.uploadRefs.parts[0] === document.querySelectorAll('.upload-parts .upload-part')[0] && window.uploadRefs.partBars[1] === document.querySelectorAll('.upload-parts .upload-progress')[1] && document.activeElement === window.uploadRefs.summary`), true);
  await waitFor(`document.querySelectorAll('.upload-parts .upload-part')[1].querySelector('.upload-part-percent').textContent === '60%'`);
  for (const theme of ['light', 'dark']) for (const width of [1440, 1024, 768, 375, 320]) {
    await command('browsingContext.setViewport', { context, viewport: { width, height: 900 } });
    const isLight = await evaluate(`document.documentElement.classList.contains('light-theme')`);
    if (isLight !== (theme === 'light')) await evaluate(`document.getElementById('theme-toggle').click()`);
    await waitFor(`${bars}.every(p => p.offsetWidth > 0 && p.getBoundingClientRect().right <= innerWidth)`);
    assert.equal(await evaluate(`document.documentElement.classList.contains('light-theme') === ${theme === 'light'}`), true);
    assert.equal(await evaluate(`document.body.scrollWidth <= innerWidth`), true);
    if (capture && captureDir && [1440, 320].includes(width)) await capture(join(captureDir, `uploads-${theme}-${width}.png`));
  }
  await evaluate(`window.queueFixture.readError = true; document.getElementById('uploads-refresh').click()`);
  await waitFor(`document.getElementById('uploads-error').textContent.includes('mock refresh failure')`);
  assert.equal(await evaluate(`!document.getElementById('uploads-refresh').disabled && !document.getElementById('uploads-refresh').hasAttribute('aria-busy') && !document.getElementById('uploads-refresh').hasAttribute('data-busy') && !document.getElementById('uploads-refresh').hasAttribute('data-feedback')`), true);
  await evaluate(`document.getElementById('uploads-refresh').click()`);
  await waitFor(`document.getElementById('uploads-error').textContent === ''`);
  async function change(changes) {
    await evaluate(`{
      const job = window.queueFixture.entries[0].job;
      Object.assign(job, ${JSON.stringify(changes)});
      job.revision++;
      document.getElementById('uploads-refresh').click();
    }`);
    await waitFor(`Number(document.querySelector('.upload-row').dataset.revision) === window.queueFixture.entries[0].job.revision`);
    assert.equal(await evaluate(`document.querySelector('.upload-row').open`), true);
  }
  await change({ phase: 'failed', reason: '分片上传失败' });
  assert.equal(await evaluate(`${bars}[0].classList.contains('is-failed') && ${bars}[0].value === 70`), true);
  assert.equal(await evaluate(`document.querySelector('.upload-stage[data-stage="submit"]').dataset.state === 'error'`), true);
  await change({ phase: 'uploading', reason: '', parts: [{size:40,sent:40},{size:null,sent:6}] });
  assert.equal(await evaluate(`${bars}[0].matches(':indeterminate') && !${bars}[0].hasAttribute('aria-valuenow')`), true);
  await change({ phase: 'submitting' });
  assert.equal(await evaluate(`${bars}[0].value === 100 && document.querySelector('.upload-state').textContent.includes('上传完成，正在提交')`), true);
  assert.equal(await evaluate(`document.querySelector('.upload-stage[data-stage="submit"]').dataset.state === 'current'`), true);
  await change({ phase: 'uncertain' });
  assert.equal(await evaluate(`document.querySelector('.upload-stage[data-stage="submit"]').dataset.state === 'unknown' && document.querySelector('.upload-decision-strip[data-decision="uncertain"]') !== null`), true);
  await change({ phase: 'submitted' });
  assert.equal(await evaluate(`${bars}.length`), 0);
  await change({ phase: 'review', current: 0 });
  assert.equal(await evaluate(`document.querySelector('[data-operation="confirm"]').classList.contains('btn-primary')`), true);
  assert.equal(await evaluate(`document.querySelector('.upload-stage[data-stage="review"]').dataset.state === 'current'`), true);
  await evaluate(`window.queueRejectOperation = 'confirm'; const button = document.querySelector('[data-operation="confirm"]'); button.focus(); button.click()`);
  await waitFor(`!document.querySelector('[data-operation="confirm"]').disabled && !document.querySelector('[data-operation="confirm"]').hasAttribute('aria-busy')`);
  assert.equal(await evaluate(`document.activeElement === document.querySelector('[data-operation="confirm"]') && !document.querySelector('[data-operation="confirm"]').hasAttribute('data-busy') && !document.querySelector('[data-operation="confirm"]').hasAttribute('data-feedback')`), true);
  await evaluate(`window.queueAction = null`);
  await evaluate(`document.querySelector('.upload-details input').value = '🎮'.repeat(81);
    document.querySelector('.upload-details input').dispatchEvent(new Event('input'));
    document.querySelector('[data-operation="confirm"]').click()`);
  assert.equal(await evaluate(`document.querySelector('.upload-title-editor .num').textContent`), '81 / 80');
  assert.equal(await evaluate(`!!window.queueAction`), false);
  assert.equal(await evaluate(`document.querySelector('.upload-summary').textContent.includes('无封面')`), true);
  assert.equal(await evaluate(`document.querySelector('.upload-cover').textContent.includes('B 站自动选取视频帧')`), true);
  assert.equal(await evaluate(`document.querySelector('.upload-cover-note').textContent.includes('自动选帧')`), true);
  await evaluate(`document.querySelector('.upload-details input').value = '【12.15】已核对';
    document.querySelector('.upload-details input').dispatchEvent(new Event('input'));
    document.querySelector('.upload-details input').focus();
    document.getElementById('uploads-refresh').click()`);
  await waitFor(`document.querySelector('.upload-details input').value === '【12.15】已核对'`);
  assert.equal(await evaluate(`document.activeElement === document.querySelector('.upload-details input')`), true);
  await evaluate(`document.querySelector('[data-operation="confirm"]').click()`);
  await waitFor(`window.queueAction?.operation === 'confirm'`);
  assert.equal(await evaluate(`window.queueAction.title`), '【12.15】已核对');
  assert.equal(await evaluate(`window.queueAction.key`), 'Twitch-12');
  await evaluate(`document.getElementById('uploads-options').open = true;
    document.querySelector('#uploads-youtube-source').value = 'UC1111111111111111111111';
    document.querySelector('#uploads-youtube-source').dispatchEvent(new Event('change', {bubbles:true}));
    document.querySelector('#uploads-settings [name=enabled]').click();
    document.querySelector('#uploads-settings button').click()`);
  await waitFor(`window.queueAction?.action === 'settings'`);
  assert.equal(await evaluate(`window.queueAction.settings.enabled`), false);
  assert.equal(await evaluate(`window.queueAction.settings.youtube`), 'UC1111111111111111111111');
  assert.equal(await evaluate(`window.queueAction.settings.storage_path`), '/mnt/recordings');
  await evaluate(`window.queueFixture.media_path_available = false;
    document.getElementById('uploads-refresh').click()`);
  await waitFor(`!document.getElementById('uploads-storage-status').hidden`);
  assert.equal(await evaluate(`document.getElementById('uploads-storage-status').textContent.includes('录像目录不可用')`), true);
  assert.equal(await evaluate(`document.getElementById('uploads-error').textContent.includes('下载和投稿已暂停')`), true);
  await evaluate(`window.queueFixture.media_path_available = true`);
  await evaluate(`window.queueFixture.preview = true`);
  await change({ phase: 'review', cover: true });
  assert.equal(await evaluate(`document.querySelector('.upload-cover img') === null`), true);
  assert.equal(await evaluate(`document.querySelector('.upload-state').textContent`), '样片已就绪');
  assert.equal(await evaluate(`!document.querySelector('[data-operation="confirm"]') && document.querySelector('#uploads-settings [name=automatic]').disabled`), true);
  await evaluate(`document.getElementById('uploads-network').open = true;
    document.querySelector('#upload-speed-test').click()`);
  await waitFor(`document.querySelectorAll('.upload-line-result').length===3`);
  assert.equal(await evaluate(`document.querySelector('.upload-line-result').textContent.includes('67.11 Mb/s')`),true);
  assert.equal(await evaluate(`document.querySelector('#upload-network-form [name=line]').value`),'alia');
  await evaluate(`document.querySelector('button[data-line=txa]').click();
    const limit=document.querySelector('#upload-network-form [name=limit]');
    limit.value='12';limit.dispatchEvent(new Event('input',{bubbles:true}));
    document.getElementById('uploads-refresh').click()`);
  await waitFor(`document.querySelector('#upload-network-form [name=line]').value==='txa'`);
  assert.equal(await evaluate(`document.body.scrollWidth<=innerWidth`),true);
  await evaluate(`document.querySelector('#upload-network-form [type=submit]').click()`);
  await waitFor(`document.querySelector('#upload-network-summary').textContent.includes('txa · 12 并发')`);
  assert.equal(await evaluate(`window.queueAction.limit===12 && window.queueAction.revision===0`),true);
  await evaluate(`document.querySelector('#upload-network-form [name=limit]').value='33'`);
  assert.equal(await evaluate(`document.querySelector('#upload-network-form').checkValidity()`),false);
  await evaluate(`window.queueFixture.available = false; document.getElementById('uploads-refresh').click()`);
  await waitFor(`document.getElementById('tab-uploads').hidden && document.getElementById('view-overview').classList.contains('is-active')`);
  await evaluate(`document.getElementById('tab-overview').dispatchEvent(new KeyboardEvent('keydown', {key: 'ArrowRight'}))`);
  assert.equal(await evaluate(`document.activeElement.id`), 'tab-manage');
  console.log('Upload progress, failures, unknown sizes, SG visibility and mobile layout passed');
}
