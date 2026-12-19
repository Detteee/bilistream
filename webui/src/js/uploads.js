import { getJson, managementRequest, postJson } from './api.js';
import { createStreamThumbnail, reconcileChildren, showNotification } from './dom.js';
import { formatClock } from './format.js';
import { state } from './state.js';
import { uploadNetwork } from './upload-network.js';
import { cancelNumberAnimation, markDone, setBusy, smoothNumber } from './ui-feedback.js';

const labels = {
  sample: '样片', ready: '待下载', downloading: '下载中', review: '待确认', queued: '待投稿',
  uploading: '投稿中', submitting: '投稿中', submitted: '已投稿', failed: '失败', uncertain: '待核对',
};

export function percentage(parts) {
  if (!parts.length || parts.some(part => !(part.size > 0))) return null;
  const total = parts.reduce((sum, part) => sum + part.size, 0);
  const sent = parts.reduce((sum, part) => sum + part.sent, 0);
  return Math.min(100, Math.floor(100 * sent / total));
}

export function uploadProgress(job) {
  const completed = job.phase === 'submitting';
  const percent = completed ? 100 : percentage(job.parts);
  const amount = percent == null ? '' : ` · ${percent}%`;
  const current = `第 ${job.current} / ${job.parts.length} P`;
  const label = job.phase === 'uploading' ? `正在上传${current}` : current;
  return { percent, label: completed ? '上传完成，正在提交' : label + amount };
}

function element(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text) node.textContent = text;
  return node;
}

function bar(name, percent, failed, kind = 'upload') {
  const progress = element('progress', 'upload-progress');
  progress.setAttribute('role', 'progressbar');
  progress.setAttribute('aria-label', name);
  progress.dataset.kind = kind;
  progress.max = 100;
  if (percent != null) {
    progress.value = percent;
    progress.setAttribute('aria-valuenow', String(percent));
    progress.setAttribute('aria-valuemin', '0');
    progress.setAttribute('aria-valuemax', '100');
  }
  progress.classList.toggle('is-failed', failed);
  return progress;
}

function updateProgress(progress, percent, failed) {
  if (!progress) return;
  progress.classList.toggle('is-failed', failed);
  if (percent == null) {
    progress.removeAttribute('value');
    progress.removeAttribute('aria-valuenow');
    progress.removeAttribute('aria-valuemin');
    progress.removeAttribute('aria-valuemax');
    return;
  }
  progress.max = 100;
  progress.value = percent;
  progress.setAttribute('aria-valuenow', String(percent));
  progress.setAttribute('aria-valuemin', '0');
  progress.setAttribute('aria-valuemax', '100');
}

function time(seconds) {
  return new Date(seconds * 1000).toLocaleString('zh-CN', { hour12: false });
}

function sizeLabel(bytes) {
  if (bytes == null) return '大小未知';
  if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(2)} GiB`;
  return `${(bytes / 1024 ** 2).toFixed(1)} MiB`;
}

export function downloadProgress(job) {
  const downloaded = Math.max(0, Number(job.downloaded_bytes) || 0);
  const total = Number(job.download_total_bytes);
  const hasTotal = Number.isFinite(total) && total > 0;
  return {
    percent: hasTotal ? Math.min(100, Math.floor(100 * downloaded / total)) : null,
    label: hasTotal
      ? `已下载 ${sizeLabel(downloaded)} / ${sizeLabel(total)}`
      : `已下载 ${sizeLabel(downloaded)}`,
  };
}

function metadata(job, preview) {
  const fields = [job.platform];
  if (job.parts.length) {
    const size = job.parts.every(part => part.size > 0)
      ? job.parts.reduce((total, part) => total + part.size, 0) : null;
    fields.push(`${job.parts.length} P`, sizeLabel(size));
    if (job.platform === 'Twitch') fields.push('无封面 · 自动选帧');
  }
  if (job.upload_line) fields.push(`${job.upload_line} · 并发 ${job.chunk_limit}`);
  return fields.map(field => element('span', '', field));
}

function externalLink(url, name) {
  const link = element('a', '', name);
  link.href = url;
  link.target = '_blank';
  link.rel = 'noopener noreferrer';
  link.title = url;
  return link;
}

function detail(name, ...content) {
  const line = element('div', 'upload-field');
  const value = element('div', 'upload-value');
  value.append(...content);
  line.append(element('span', 'upload-note', name), value);
  return line;
}

const uploadStages = [
  ['discover', '发现'],
  ['wait', '待下载'],
  ['download', '下载'],
  ['review', '待确认'],
  ['submit', '投稿'],
];

function stageIndex(phase, job = {}) {
  if (phase === 'sample') return 0;
  if (['ready', 'waiting'].includes(phase)) return 1;
  if (phase === 'downloading') return 2;
  if (phase === 'review') return 3;
  if (phase === 'failed') return job.parts?.length && job.current > 0 ? 4 : 2;
  if (phase === 'submitted') return 5;
  return 4;
}

function stageTrace() {
  const trace = element('ol', 'upload-stage-trace');
  trace.setAttribute('aria-label', '投稿阶段');
  for (const [key, label] of uploadStages) {
    const item = element('li', 'upload-stage', label);
    item.dataset.stage = key;
    item.dataset.state = 'pending';
    trace.append(item);
  }
  return trace;
}

function updateStageTrace(row, phase, job = {}) {
  const active = stageIndex(phase, job);
  const uncertain = phase === 'uncertain';
  for (const [index, item] of [...row.querySelectorAll('.upload-stage')].entries()) {
    const state = phase === 'failed' && index === active
      ? 'error'
      : uncertain && index === active
        ? 'unknown'
        : index < active ? 'done' : index === active ? 'current' : 'pending';
    item.dataset.state = state;
    if (state === 'current' || state === 'unknown' || state === 'error') item.setAttribute('aria-current', 'step');
    else item.removeAttribute('aria-current');
  }
}

function description(text) {
  const content = element('p', 'upload-desc');
  // Shorten the three SG template links in the preview only.
  const links = element('span', 'upload-links');
  const body = text.replace(/(YouTube|Twitter|Twitch)\s*➡\s*(https:\/\/[^\s]+)/g, (_, site, url) => {
    links.append(externalLink(url, site));
    return '';
  });
  content.append(body.trim());
  if (links.childElementCount) {
    content.append(links);
  }
  return content;
}

function titleEditor(title) {
  const field = element('label', 'upload-title-editor');
  const input = element('input', 'management-field-input');
  input.type = 'text';
  input.value = title;
  input.required = true;
  const count = element('span', 'upload-note num');
  function update() {
    const length = Array.from(input.value.trim()).length;
    count.textContent = `${length} / 80`;
    input.setCustomValidity(length < 1 || length > 80 ? '投稿标题须为 1 至 80 个字符' : '');
    count.classList.toggle('upload-error', !input.validity.valid);
  }
  input.addEventListener('input', update);
  update();
  field.append('投稿标题', count, input);
  return field;
}

function renderDetails(row, job, submission, preview) {
  const cover = row.querySelector('.upload-cover');
  const details = row.querySelector('.upload-details');
  const autoFrame = job.platform === 'Twitch';
  if (!autoFrame && job.cover && !cover.querySelector('img')) {
    const image = createStreamThumbnail(`/api/uploads/${encodeURIComponent(job.key)}/cover`);
    image.alt = 'yt-dlp 下载的 YouTube 原视频缩略图';
    cover.replaceChildren(image);
  }
  cover.hidden = autoFrame ? !job.parts.length : !job.cover;
  const info = row.querySelector('.upload-info');
  const review = job.phase === 'review' && !preview;
  const source = externalLink(submission.source, submission.source.replace(/^https:\/\/(www\.)?/, ''));
  const parts = element('div', 'upload-parts');
  const decision = review ? 'review' : job.phase === 'uncertain' ? 'uncertain' : '';
  const actions = element('div', `upload-controls${decision ? ' upload-decision-strip' : ''}`);
  if (decision) {
    actions.dataset.decision = decision;
    actions.append(element('span', 'upload-decision-label', decision === 'review' ? '确认信息' : '核对结果'));
  }
  function action(operation, caption, style = 'btn-secondary') {
    const button = element('button', style, caption);
    button.type = 'button';
    button.dataset.operation = operation;
    actions.append(button);
  }
  details.querySelector('.upload-stage-trace')?.remove();
  details.insertBefore(stageTrace(), cover);
  info.replaceChildren();
  if (review) {
    info.append(titleEditor(job.title));
    if (autoFrame) actions.append(element('span', 'upload-cover-note', '自动选帧'));
    action('confirm', '确认投稿', 'btn-primary');
  }
  info.append(detail('来源', source), detail('分区', `${submission.tid} · 标签 ${submission.tag}`),
    detail('简介', description(submission.desc)), parts);
  if (job.phase === 'waiting') action('check', '现在检查');
  if (job.phase === 'failed') action('retry', '重试');
  if (job.phase === 'uncertain') {
    action('verified', '确认已投稿');
    action('missing', '确认未投稿');
  }
  if (actions.childElementCount) info.append(actions);
}

function patchStatus(status, job, phase) {
  const failed = phase === 'failed' || phase === 'uncertain';
  const downloading = phase === 'downloading';
  const showUploadBars = job.current > 0 && (failed || ['uploading', 'submitting'].includes(phase));
  const showBars = downloading || showUploadBars;
  let badge = status.querySelector('.upload-badge');
  if (!badge) {
    badge = element('span', 'upload-badge');
    status.prepend(badge);
  }
  badge.textContent = labels[phase] || (job.platform === 'YouTube' ? '等待回放' : '等待处理');

  let progress = status.querySelector('.upload-progress');
  let label = status.querySelector('.upload-status-label');
  if (showBars) {
    const { percent, label: progressLabel } = downloading ? downloadProgress(job) : uploadProgress(job);
    if (!progress) {
      progress = bar(
        downloading ? '录像下载进度' : '总上传进度',
        percent,
        failed,
        downloading ? 'download' : 'upload',
      );
      status.append(progress);
    }
    progress.dataset.kind = downloading ? 'download' : 'upload';
    progress.setAttribute('aria-label', downloading ? '录像下载进度' : '总上传进度');
    updateProgress(progress, percent, failed);
    if (!label) {
      label = element('span', 'upload-note num upload-status-label');
      status.append(label);
    }
    patchStatusLabel(label, job, phase, percent, progressLabel);
  } else {
    progress?.remove();
    label?.remove();
  }

  let reason = status.querySelector('.upload-reason');
  if (job.reason) {
    if (!reason) {
      reason = element('span', failed ? 'upload-error upload-reason' : 'upload-note upload-reason');
      status.append(reason);
    }
    reason.className = failed ? 'upload-error upload-reason' : 'upload-note upload-reason';
    reason.textContent = job.reason;
  } else {
    reason?.remove();
  }

  let nextCheck = status.querySelector('.upload-next-check');
  if (phase === 'waiting' && job.next_check_at) {
    if (!nextCheck) {
      nextCheck = element('span', 'upload-note num upload-next-check');
      status.append(nextCheck);
    }
    nextCheck.textContent = `下次检查 ${time(job.next_check_at)}`;
  } else {
    nextCheck?.remove();
  }
}

function patchStatusLabel(label, job, phase, percent, fallback) {
  if (phase === 'downloading') {
    label.dataset.mode = 'downloading';
    label.textContent = fallback;
    return;
  }
  if (phase === 'submitting') {
    if (label.dataset.mode !== 'submitting') {
      for (const number of label.querySelectorAll('.upload-live-number')) cancelNumberAnimation(number);
      label.dataset.mode = 'submitting';
      label.textContent = fallback;
    }
    return;
  }
  const hasPercent = percent != null;
  const uploading = phase === 'uploading';
  const mode = `${uploading ? 'uploading' : 'status'}-${hasPercent ? 'percent' : 'plain'}`;
  let rebuilt = false;
  if (label.dataset.mode !== mode) {
    for (const number of label.querySelectorAll('.upload-live-number')) cancelNumberAnimation(number);
    label.dataset.mode = mode;
    label.replaceChildren();
    rebuilt = true;
    label.append(uploading ? '正在上传第 ' : '第 ');
    const current = element('span', 'upload-live-number');
    const total = element('span', 'upload-live-number');
    label.append(current, ' / ', total, ' P');
    if (hasPercent) label.append(' · ', element('span', 'upload-live-number upload-total-percent'));
  }
  const numbers = label.querySelectorAll('.upload-live-number');
  const values = [job.current, job.parts.length, ...(hasPercent ? [percent] : [])];
  values.forEach((value, index) => {
    if (rebuilt) {
      numbers[index].textContent = index === 2 ? `${value}%` : String(value);
      numbers[index].dataset.feedbackNumber = String(value);
      return;
    }
    smoothNumber(numbers[index], value, { formatter: index === 2 ? number => `${Math.round(number)}%` : undefined });
  });
}

function patchPartItem(item, part, index, phase, failed, current) {
  const percent = phase === 'submitting' ? 100 : percentage([part]);
  const label = `第 ${index + 1} P`;
  const spans = item.querySelectorAll(':scope > span');
  spans[0].textContent = label;
  spans[1].textContent = sizeLabel(part.size);
  const progress = item.querySelector('.upload-progress');
  const percentLabel = item.querySelector('.upload-part-percent');
  const showBars = failed || ['uploading', 'submitting'].includes(phase);
  if (!showBars) {
    if (percentLabel) cancelNumberAnimation(percentLabel);
    progress?.remove();
    percentLabel?.remove();
    return;
  }
  const isFailedPart = failed && index + 1 === current;
  const nextProgress = progress || item.appendChild(bar(`${label} 上传进度`, percent, isFailedPart));
  updateProgress(nextProgress, percent, isFailedPart);
  const nextLabel = percentLabel || item.appendChild(element('span', 'upload-part-percent'));
  if (percent == null) {
    cancelNumberAnimation(nextLabel);
    nextLabel.textContent = '';
    delete nextLabel.dataset.feedbackNumber;
  } else {
    if (!percentLabel) {
      nextLabel.textContent = `${percent}%`;
      nextLabel.dataset.feedbackNumber = String(percent);
    } else {
      smoothNumber(nextLabel, percent, { formatter: value => `${Math.round(value)}%` });
    }
  }
}

export function patchUploadParts(container, job, phase = job.phase, failed = false) {
  while (container.children.length > job.parts.length) container.lastElementChild.remove();
  while (container.children.length < job.parts.length) {
    const index = container.children.length;
    const item = element('div', 'upload-part num');
    item.append(element('span', '', `第 ${index + 1} P`), element('span', 'upload-note', sizeLabel(job.parts[index].size)));
    container.append(item);
  }
  for (const [index, part] of job.parts.entries()) {
    patchPartItem(container.children[index], part, index, phase, failed, job.current);
  }
  container.dataset.partCount = String(job.parts.length);
}

export function renderHistory(container, count, history = []) {
  const rows = Array.isArray(history) ? history : [];
  count.textContent = '近 7 天 · ' + rows.length + ' 条';
  if (!rows.length) {
    container.replaceChildren();
    container.textContent = '近 7 天没有投稿记录';
    return;
  }
  container.replaceChildren(...rows.map(entry => {
    const row = element('div', 'upload-history-row');
    const platform = entry.platform === 'Twitch' ? 'Twitch' : 'YouTube';
    const link = element('a', 'upload-history-title', entry.title || entry.video || '无标题');
    link.href = platform === 'Twitch'
      ? 'https://www.twitch.tv/videos/' + encodeURIComponent(entry.video)
      : 'https://www.youtube.com/watch?v=' + encodeURIComponent(entry.video);
    link.target = '_blank';
    link.rel = 'noopener noreferrer';
    const submitted = element('time', 'upload-note', time(Number(entry.submitted_at)));
    submitted.dateTime = new Date(Number(entry.submitted_at) * 1000).toISOString();
    row.append(link, submitted);
    return row;
  }));
}

export function renderRow(row, { job, submission }, preview) {
  const phase = preview && job.phase === 'review' ? 'sample' : job.phase;
  if (row.dataset.phase === phase && row.dataset.revision === String(job.revision)) return;
  if (row.dataset.phase !== phase) {
    const hadFocus = row.querySelector('.upload-info').contains(document.activeElement);
    renderDetails(row, job, submission, preview);
    if (hadFocus) row.querySelector('summary').focus({ preventScroll: true });
  }
  row.dataset.phase = phase;
  row.dataset.revision = job.revision;
  row.querySelector('.upload-title').textContent = job.title;
  row.querySelector('.upload-meta').replaceChildren(...metadata(job, preview));
  const status = row.querySelector('.upload-state');
  const failed = phase === 'failed' || phase === 'uncertain';
  patchStatus(status, job, phase);
  updateStageTrace(row, phase, job);
  patchUploadParts(row.querySelector('.upload-parts'), job, phase, failed);
}

function controller(panel) {
  const renderNetwork = uploadNetwork(panel);
  const form = panel.querySelector('#uploads-settings');
  const list = panel.querySelector('#uploads-list');
  const history = panel.querySelector('#uploads-history');
  const historyCount = panel.querySelector('#uploads-history-count');
  const status = panel.querySelector('#uploads-status');
  const errors = panel.querySelector('#uploads-error');
  const qr = panel.querySelector('#uploads-qr');
  const loginPanel = panel.querySelector('#uploads-login-panel');
  const loginButton = panel.querySelector('#uploads-login');
  const refreshButton = panel.querySelector('#uploads-refresh');
  const template = panel.querySelector('#upload-row-template');
  const customSource = '__upload_custom_source__';
  const sources = ['youtube', 'twitch'].map(platform => ({
    platform,
    name: platform === 'youtube' ? 'YouTube' : 'Twitch',
    select: form.querySelector(`[data-upload-source="${platform}"]`),
    custom: form.querySelector(`[data-upload-source-custom="${platform}"]`),
    help: form.querySelector(`#uploads-${platform}-source-help`),
  }));
  let channels = [];
  let catalogState = 'loading';
  let catalogRequest = 0;
  let revision;
  let dirty = false;
  let editVersion = 0;
  let active = false;
  let version = 0;
  let refreshTimer;
  let manualBusyRequest = 0;
  let loginTimer;
  let loginAttempt = 0;

  function sourceValue(source) {
    return source.select.value === customSource ? source.custom.value.trim() : source.select.value;
  }

  function renderSource(source, value = sourceValue(source)) {
    const manual = source.select.value === customSource;
    const options = [new Option('未设置', '')];
    const identities = new Set();
    for (const channel of channels) {
      if (!channel || typeof channel !== 'object') continue;
      const id = channel.platforms?.[source.platform];
      if (typeof id !== 'string' || !id || identities.has(id)) continue;
      identities.add(id);
      const name = typeof channel.name === 'string' && channel.name.trim() ? channel.name.trim() : id;
      options.push(new Option(`${name} · ${source.name} 频道 · ${id}`, id));
    }
    if (!manual && value && !identities.has(value)) {
      options.push(new Option(`当前值 · ${source.name} · ${value}`, value));
    }
    options.push(new Option(source.platform === 'youtube' ? '手动输入频道 ID' : '手动输入频道名', customSource));
    source.select.replaceChildren(...options);
    source.select.value = manual ? customSource : value;
    source.custom.hidden = !manual;
    if (!manual) source.custom.value = value;
    const currentIsMissing = !manual && value && !identities.has(value);
    let helpText;
    if (catalogState === 'loading') {
      helpText = '正在读取本节点频道列表。';
    } else if (catalogState === 'unavailable') {
      helpText = value
        ? '暂时无法读取本节点频道列表，当前值仍可使用，也可手动输入。'
        : '暂时无法读取本节点频道列表，可手动输入频道。';
    } else if (currentIsMissing) {
      helpText = `当前值不在本节点频道列表中，仍会保留；也可选择其他 ${source.name} 频道。`;
    } else if (identities.size) {
      helpText = `从本节点 ${source.name} 频道中按名称选择，选项会显示频道 ID。`;
    } else {
      helpText = `本节点尚未配置 ${source.name} 频道，可手动输入。`;
    }
    source.help.textContent = helpText;
  }

  async function refreshSources() {
    const request = ++catalogRequest;
    try {
      const result = await managementRequest('/api/manage/channels');
      if (request !== catalogRequest) return;
      if (!result.success || !Array.isArray(result.data?.channels)) throw new Error('频道列表不可用');
      channels = result.data.channels;
      catalogState = 'ready';
    } catch {
      if (request !== catalogRequest) return;
      catalogState = 'unavailable';
    }
    for (const source of sources) renderSource(source);
  }

  function render({ settings, entries, history: submitted = [], login, status: health, preview, media_path_available: mediaAvailable }) {
    form.elements.automatic.disabled = Boolean(preview);
    panel.querySelector('#uploads-mode').hidden = !preview;
    panel.querySelector('#uploads-caption').hidden = !preview;
    if (!dirty && revision !== settings.revision) {
      if (revision == null) panel.querySelector('#uploads-options').open = !settings.enabled;
      revision = settings.revision;
      for (const source of sources) {
        source.select.value = '';
        renderSource(source, settings[source.platform]);
      }
      form.elements.storage_path.value = settings.storage_path || '';
      for (const field of ['enabled', 'automatic']) form.elements[field].checked = settings[field];
    }
    const storageStatus = panel.querySelector('#uploads-storage-status');
    const storageUnavailable = mediaAvailable === false;
    storageStatus.hidden = !storageUnavailable;
    storageStatus.textContent = storageUnavailable ? '录像目录不可用，下载和投稿已暂停。请检查本节点挂载目录后重新保存设置。' : '';
    const account = { true: '已登录', false: '登录失效' }[health.login_valid] || '待验证';
    panel.querySelector('#uploads-account').textContent = login ? account : '未登录';
    loginButton.querySelector('span').textContent = login ? '重新扫码' : '扫码登录';
    panel.querySelector('#uploads-count').textContent = `${entries.length} 条`;
    panel.querySelector('#uploads-switch').textContent = settings.enabled ? '启用' : '暂停';
    renderHistory(history, historyCount, submitted);
    const lastScan = new Date(health.last_scan * 1000);
    const sameDay = lastScan.toDateString() === new Date().toDateString();
    const scanLabel = sameDay ? formatClock(lastScan) : lastScan.toLocaleDateString('zh-CN');
    status.textContent = health.last_scan ? `检查 ${scanLabel}` : '未检查';
    status.title = health.last_scan ? time(health.last_scan) : '';
    errors.textContent = [
      storageUnavailable ? '录像目录不可用，下载和投稿已暂停' : '',
      health.yt_dlp === false ? 'yt-dlp 不可用' : '',
      health.ffmpeg === false ? 'FFmpeg / ffprobe 不可用' : '',
      ...Object.values(health.errors),
    ].filter(Boolean).join(' · ');
    if (!entries.length) {
      list.textContent = settings.enabled ? '暂无待处理录像' : '开启投稿后显示待处理录像。';
      return;
    }
    const existing = new Map(Array.from(list.children, row => [row.dataset.key, row]));
    const initial = !existing.size;
    const rows = entries.map((entry, index) => {
      const { key, platform } = entry.job;
      let row = existing.get(key);
      if (!row) {
        row = template.content.firstElementChild.cloneNode(true);
        row.dataset.key = key;
        row.dataset.platform = platform.toLowerCase();
        row.querySelector('.upload-platform use').setAttribute('href', `#i-${row.dataset.platform}`);
        row.open = Boolean(preview && initial && index === 0);
      }
      renderRow(row, entry, preview);
      return row;
    });
    if (initial) list.replaceChildren();
    reconcileChildren(list, rows);
  }

  async function refresh({ manual = false } = {}) {
    clearTimeout(refreshTimer);
    if (!active) return;
    const request = ++version;
    if (manual) {
      manualBusyRequest = request;
      setBusy(refreshButton, true);
    }
    let delay = 10000;
    let completed = false;
    try {
      const { data } = await getJson('/api/uploads');
      if (request !== version) return;
      if (!data?.available) {
        list.replaceChildren();
        renderHistory(history, historyCount, []);
        state.hooks.setUploadAvailability?.(false);
        if (!state.hooks.setUploadAvailability) errors.textContent = '录像投稿暂时不可用';
        return;
      }
      render(data);
      renderNetwork(data);
      completed = true;
      if (data.entries.some(({ job }) => ['uploading', 'submitting', 'queued'].includes(job.phase))) delay = 1000;
    } catch (error) {
      if (request !== version) return;
      errors.textContent = error.message;
      if (revision == null) list.textContent = '读取队列失败，请刷新重试。';
    } finally {
      if (request === version) {
        if (manualBusyRequest) {
          manualBusyRequest = 0;
          setBusy(refreshButton, false);
          if (completed) markDone(refreshButton);
        }
        refreshTimer = setTimeout(refresh, delay);
      }
    }
  }

  async function recoverSettingsConflict() {
    try {
      const { data } = await getJson('/api/uploads');
      const latest = data?.settings;
      if (!data?.available || !Number.isSafeInteger(latest?.revision) || latest.revision <= revision) {
        throw new Error('读取到的投稿设置版本没有更新');
      }

      const draft = {
        enabled: form.elements.enabled.checked,
        automatic: form.elements.automatic.checked,
        storage_path: form.elements.storage_path.value.trim(),
        ...Object.fromEntries(sources.map(source => [source.platform, sourceValue(source)])),
      };
      const describe = settings => [
        `录像投稿：${settings.enabled ? '启用' : '暂停'}`,
        `自动投稿：${settings.automatic ? '启用' : '关闭'}`,
        `YouTube：${settings.youtube || '未设置'}`,
        `Twitch：${settings.twitch || '未设置'}`,
        `录像目录：${settings.storage_path || 'Bilistream 数据目录'}`,
      ].join('\n');
      const message = [
        `投稿设置已在其他操作中更新，当前版本为 ${latest.revision}。`,
        '',
        '服务器当前设置',
        describe(latest),
        '',
        '你正在编辑的草稿',
        describe(draft),
        '',
        '采用当前版本作为下一次保存的基准并保留草稿吗？再次保存时，草稿会覆盖服务器当前设置。',
      ].join('\n');

      if (window.confirm(message)) {
        revision = latest.revision;
        showNotification('已采用最新设置版本，草稿已保留。请再次保存以应用草稿。', 'success');
      } else {
        showNotification('草稿已保留。核对服务器设置后，可再次尝试保存。', 'error');
      }
    } catch (error) {
      showNotification(`设置冲突，草稿已保留，但无法读取最新设置：${error.message}`, 'error');
    }
  }

  async function change(button, payload) {
    const submittedEdit = editVersion;
    setBusy(button, true);
    let changed = false;
    try {
      await postJson('/api/uploads', payload, { replayAfterLogin: false });
      changed = true;
      if (payload.action === 'settings') {
        dirty = submittedEdit !== editVersion;
        if (dirty) revision = payload.settings.revision + 1;
        showNotification('投稿设置已保存', 'success');
      }
    } catch (error) {
      if (payload.action === 'settings' && error.status === 409) {
        await recoverSettingsConflict();
      } else {
        showNotification(error.message, 'error');
      }
    } finally {
      setBusy(button, false);
      if (changed) markDone(button);
      refresh();
    }
  }

  function clearLogin() {
    clearTimeout(loginTimer);
    loginPanel.hidden = true;
    loginButton.setAttribute('aria-expanded', 'false');
    qr.removeAttribute('src');
    setBusy(loginButton, false);
  }

  async function login(action, attempt) {
    try {
      const { data } = await postJson('/api/uploads', { action }, { replayAfterLogin: false });
      if (attempt !== loginAttempt) return;
      if (data.image) {
        qr.src = data.image;
        loginPanel.hidden = false;
        loginButton.setAttribute('aria-expanded', 'true');
      }
      if (data.waiting || data.image) {
        loginTimer = setTimeout(() => login('poll', attempt), 2500);
        return;
      }
      clearLogin();
      refresh();
    } catch (error) {
      if (attempt !== loginAttempt) return;
      clearLogin();
      showNotification(error.message, 'error');
    }
  }

  panel.querySelector('#uploads-cancel-login').addEventListener('click', () => {
    loginAttempt++;
    clearLogin();
    loginButton.focus();
  });
  loginButton.addEventListener('click', () => {
    clearLogin();
    setBusy(loginButton, true);
    login('login', ++loginAttempt);
  });
  refreshButton.addEventListener('click', () => {
    refresh({ manual: true });
    refreshSources();
  });
  function editSettings() {
    editVersion++;
    dirty = true;
  }
  for (const source of sources) {
    source.select.addEventListener('change', () => {
      source.custom.hidden = source.select.value !== customSource;
      if (source.custom.hidden) source.custom.value = source.select.value;
      else source.custom.focus();
      editSettings();
    });
  }
  form.addEventListener('input', event => {
    if (!event.target.matches('[data-upload-source]')) editSettings();
  });
  form.addEventListener('submit', event => {
    event.preventDefault();
    const fields = form.elements;
    change(form.querySelector('button'), { action: 'settings', settings: {
      revision, enabled: fields.enabled.checked, automatic: fields.automatic.checked,
      storage_path: fields.storage_path.value.trim(),
      ...Object.fromEntries(sources.map(source => [source.platform, sourceValue(source)])),
    } });
  });
  list.addEventListener('click', event => {
    const button = event.target.closest('[data-operation]');
    if (!button) return;
    const row = button.closest('details');
    if (button.dataset.operation === 'confirm' && !row.querySelector('input').reportValidity()) return;
    change(button, { action: 'job', operation: button.dataset.operation,
      key: row.dataset.key, revision: Number(row.dataset.revision), title: row.querySelector('input')?.value });
  });
  return visible => {
    active = visible;
    version++;
    clearTimeout(refreshTimer);
    if (active) {
      refresh();
      refreshSources();
    }
    else {
      loginAttempt++;
      clearLogin();
      manualBusyRequest = 0;
      setBusy(refreshButton, false);
    }
  };
}

let updateView;
export function showUploads(active) {
  if (!active && !updateView) return;
  const panel = document.getElementById('recording-uploads');
  if (!panel) return;
  updateView ??= controller(panel);
  updateView(active);
}
