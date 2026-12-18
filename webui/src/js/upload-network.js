import { postJson } from './api.js';
import { markDone, setBusy } from './ui-feedback.js';

function resultRow(result, sampleBytes, fastest) {
  const row = document.createElement('div');
  row.className = 'upload-line-result';
  const name = document.createElement('strong');
  name.textContent = result.line;
  const speed = document.createElement('span');
  speed.className = 'num';
  const elapsed = document.createElement('span');
  elapsed.className = 'upload-note num';
  row.append(name, speed, elapsed);
  if (result.error || !(result.elapsed_ms > 0)) {
    speed.classList.add('upload-error');
    speed.textContent = result.error || '测速失败';
    return row;
  }
  if (sampleBytes > 0) {
    const mbps = sampleBytes * 8 / (result.elapsed_ms * 1000);
    speed.textContent = `${mbps.toFixed(2)} Mb/s`;
  }
  elapsed.textContent = `${Math.round(result.elapsed_ms)} ms`;
  const choose = document.createElement('button');
  choose.type = 'button';
  choose.className = 'btn-secondary compact-btn';
  choose.dataset.line = result.line;
  choose.textContent = '选用';
  choose.setAttribute('aria-label', `选用 ${result.line}`);
  row.append(choose);
  if (fastest) {
    const best = document.createElement('span');
    best.className = 'upload-note';
    best.textContent = '最快';
    name.append(best);
  }
  return row;
}

export function uploadNetwork(panel) {
  const section = panel.querySelector('#uploads-network');
  const form = section.querySelector('form');
  const { line, limit } = form.elements;
  const run = section.querySelector('#upload-speed-test');
  const save = form.querySelector('[type=submit]');
  const message = section.querySelector('#upload-network-message');
  const report = section.querySelector('#upload-test-report');
  const results = section.querySelector('#upload-test-results');
  const summary = section.querySelector('#upload-network-summary');
  let saved;
  let testedAt = 0;
  let dirty = false;
  let testing = false;

  function feedback(text, error = false) {
    message.classList.toggle('upload-error', error);
    message.textContent = text;
  }

  function updateChoice() {
    for (const button of results.querySelectorAll('button')) {
      button.disabled = button.dataset.line === line.value;
      button.textContent = button.disabled ? '已选' : '选用';
    }
    const auto = line.value === 'auto' ? '每条录像开始前自动测速，选择最快可用线路。' : '';
    section.querySelector('#upload-limit-help').textContent = `${auto}每个分 P 可并发上传 1–${limit.max} 个分片，缓冲上限 128 MiB。`;
    save.disabled = !dirty || line.disabled || testing;
  }

  function addLine(code) {
    if (![...line.options].some(option => option.value === code)) line.add(new Option(code, code));
  }

  function displayReport(data) {
    testedAt = data.tested_at;
    const when = new Date(testedAt * 1000).toLocaleString('zh-CN', { hour12: false });
    const sample = data.sample_bytes ? `每条线路上传 ${Number((data.sample_bytes / 1048576).toFixed(2))} MiB 测试数据` : '仅测请求耗时';
    section.querySelector('#upload-test-summary').textContent = `SG · ${when} · ${sample}`;
    report.hidden = false;
    const fastest = data.results.find(item => item.elapsed_ms > 0 && !item.error);
    results.replaceChildren(...data.results.map(item => {
      if (!item.error) addLine(item.line);
      return resultRow(item, data.sample_bytes, item === fastest);
    }));
    updateChoice();
    return fastest;
  }

  function renderSaved(network) {
    saved = network;
    const name = saved.line === 'auto' ? '自动选线' : saved.line;
    summary.textContent = `SG · ${name} · ${saved.limit} 并发`;
    addLine(saved.line);
    line.value = saved.line;
    limit.value = saved.limit;
    dirty = false;
    updateChoice();
  }

  function edited() {
    dirty = line.value !== saved.line || limit.valueAsNumber !== saved.limit;
    feedback(dirty ? '保存后从下一条录像生效' : '');
    updateChoice();
  }
  form.addEventListener('input', edited);
  results.addEventListener('click', event => {
    const button = event.target.closest('button[data-line]');
    if (!button) return;
    line.value = button.dataset.line;
    edited();
    save.focus({ preventScroll: true });
  });

  run.addEventListener('click', async () => {
    testing = true;
    save.disabled = true;
    setBusy(run, true);
    run.querySelector('span').textContent = '测速中…';
    feedback('SG 正在逐条测试 B 站上传线路');
    let succeeded = false;
    try {
      const { data } = await postJson('/api/uploads', { action: 'speed_test' }, { replayAfterLogin: false, timeoutMs: 65000 });
      const fastest = displayReport(data);
      if (!fastest) feedback('所有线路测速失败，请稍后重试', true);
      else if (line.value === fastest.line && !dirty) feedback(`当前线路 ${fastest.line} 本次最快`);
      else feedback(`本次最快 ${fastest.line}，选用后请保存`);
      succeeded = Boolean(fastest);
    } catch (error) {
      feedback(error.message, true);
    } finally {
      testing = false;
      setBusy(run, false);
      run.querySelector('span').textContent = '从 SG 测速';
      updateChoice();
      if (succeeded) markDone(run);
    }
  });

  form.addEventListener('submit', async event => {
    event.preventDefault();
    if (!dirty || save.disabled) return;
    const patch = { action: 'network', revision: saved.revision, line: line.value, limit: limit.valueAsNumber };
    line.disabled = limit.disabled = true;
    setBusy(save, true);
    run.disabled = true;
    results.inert = true;
    try {
      const { data } = await postJson('/api/uploads', patch, { replayAfterLogin: false });
      renderSaved({ ...patch, revision: data.revision });
      feedback('上传网络已保存，从下一条录像生效');
      markDone(save);
    } catch (error) {
      if (error.status === 409) dirty = false;
      feedback(error.message, true);
    } finally {
      results.inert = false;
      line.disabled = limit.disabled = false;
      setBusy(save, false);
      run.disabled = false;
      updateChoice();
    }
  });

  return ({ network, max_chunks, status }) => {
    section.hidden = !network;
    if (!network) return;
    limit.max = max_chunks;
    if (!dirty && (!saved || network.revision > saved.revision)) renderSaved(network);
    if (status.speed_test?.tested_at > testedAt) displayReport(status.speed_test);
  };
}
