import { getJson, managementRequest, postJson } from './api.js';
import { createStreamThumbnail, reconcileChildren, showNotification } from './dom.js';
import { formatClock } from './format.js';
import { state } from './state.js';
import { uploadNetwork } from './upload-network.js';

const labels = {
  sample: '样片已就绪', ready: '等待下载', downloading: '下载中', review: '待确认', queued: '等待投稿',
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

function bar(name, percent, failed) {
  const progress = element('progress', 'upload-progress');
  progress.setAttribute('role', 'progressbar');
  progress.setAttribute('aria-label', name);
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

function time(seconds) {
  return new Date(seconds * 1000).toLocaleString('zh-CN', { hour12: false });
}

function sizeLabel(bytes) {
  if (bytes == null) return '大小未知';
  if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(2)} GiB`;
  return `${(bytes / 1024 ** 2).toFixed(1)} MiB`;
}

function metadata(job, preview) {
  const fields = [job.platform];
  if (job.parts.length) {
    const size = job.parts.every(part => part.size > 0)
      ? job.parts.reduce((total, part) => total + part.size, 0) : null;
    fields.push(`${job.parts.length} P`, sizeLabel(size));
    if (job.platform === 'Twitch') fields.push('无封面 · B 站自动选帧');
  }
  if (job.upload_line) fields.push(`${job.upload_line} · 并发上限 ${job.chunk_limit}`);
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
  const actions = element('div', 'upload-controls');
  function action(operation, caption, style = 'btn-secondary') {
    const button = element('button', style, caption);
    button.type = 'button';
    button.dataset.operation = operation;
    actions.append(button);
  }
  info.replaceChildren();
  if (review) {
    info.append(titleEditor(job.title));
    if (autoFrame) actions.append(element('span', 'upload-cover-note', '确认后由 B 站自动选帧'));
    action('confirm', '确认投稿', 'btn-primary');
  }
  info.append(detail('转载来源', source), detail('投稿信息', `分区 ${submission.tid} · 标签 ${submission.tag}`),
    detail('投稿简介', description(submission.desc)), parts);
  if (job.phase === 'waiting') action('check', '现在检查');
  if (job.phase === 'failed') action('retry', '重试');
  if (job.phase === 'uncertain') {
    action('verified', '已核实 B 站已接收');
    action('missing', '已核实未投稿，返回待确认');
  }
  if (actions.childElementCount) info.append(actions);
}

function renderRow(row, { job, submission }, preview) {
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
  const showBars = job.current > 0 && (failed || ['uploading', 'submitting'].includes(phase));
  const waiting = job.platform === 'YouTube' ? '等待回放' : '等待处理';
  status.replaceChildren(element('span', 'upload-badge', labels[phase] || waiting));
  if (showBars) {
    const { percent, label } = uploadProgress(job);
    status.append(bar('总上传进度', percent, failed), element('span', 'upload-note num', label));
  }
  if (job.reason) status.append(element('span', failed ? 'upload-error' : 'upload-note', job.reason));
  if (phase === 'waiting' && job.next_check_at) {
    status.append(element('span', 'upload-note num', `下次检查 ${time(job.next_check_at)}`));
  }
  const parts = row.querySelector('.upload-parts');
  parts.replaceChildren();
  for (const [index, part] of job.parts.entries()) {
    const percent = phase === 'submitting' ? 100 : percentage([part]);
    const label = `第 ${index + 1} P`;
    const item = element('div', 'upload-part num');
    item.append(element('span', '', label), element('span', 'upload-note', sizeLabel(part.size)));
    if (showBars) {
      item.append(bar(`${label} 上传进度`, percent, failed && index + 1 === job.current));
      if (percent != null) item.append(element('span', 'upload-part-percent', `${percent}%`));
    }
    parts.append(item);
  }
}

function controller(panel) {
  const renderNetwork = uploadNetwork(panel);
  const form = panel.querySelector('#uploads-settings');
  const list = panel.querySelector('#uploads-list');
  const status = panel.querySelector('#uploads-status');
  const errors = panel.querySelector('#uploads-error');
  const qr = panel.querySelector('#uploads-qr');
  const loginPanel = panel.querySelector('#uploads-login-panel');
  const loginButton = panel.querySelector('#uploads-login');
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

  function render({ settings, entries, login, status: health, preview, media_path_available: mediaAvailable }) {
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
    const tool = ok => ok == null ? '检查中' : ok ? '可用' : '不可用';
    const storageStatus = panel.querySelector('#uploads-storage-status');
    const storageUnavailable = mediaAvailable === false;
    storageStatus.hidden = !storageUnavailable;
    storageStatus.textContent = storageUnavailable ? '录像目录不可用，下载和投稿已暂停。请检查本节点挂载目录后重新保存设置。' : '';
    const account = { true: '投稿已登录', false: '登录已失效' }[health.login_valid] || '登录待验证';
    panel.querySelector('#uploads-account').textContent = login ? account : '投稿未登录';
    loginButton.querySelector('span').textContent = login ? '重新扫码' : '扫码登录';
    panel.querySelector('#uploads-count').textContent = `${entries.length} 条`;
    panel.querySelector('#uploads-switch').textContent = settings.enabled ? '已启用' : '已暂停';
    const tools = panel.querySelector('#uploads-health');
    const failed = health.yt_dlp === false || health.ffmpeg === false || storageUnavailable;
    tools.textContent = storageUnavailable ? '录像目录不可用' : failed ? '工具不可用' : health.yt_dlp && health.ffmpeg ? '正常' : '检查中';
    tools.classList.toggle('upload-error', failed);
    panel.querySelector('#uploads-tools-status').textContent = `yt-dlp ${tool(health.yt_dlp)} · FFmpeg / ffprobe ${tool(health.ffmpeg)}`;
    const lastScan = new Date(health.last_scan * 1000);
    const sameDay = lastScan.toDateString() === new Date().toDateString();
    const scanLabel = sameDay ? formatClock(lastScan) : lastScan.toLocaleDateString('zh-CN');
    status.textContent = health.last_scan ? `上次检查 ${scanLabel}` : '尚未检查';
    status.title = health.last_scan ? time(health.last_scan) : '';
    errors.textContent = [storageUnavailable ? '录像目录不可用，下载和投稿已暂停' : '', ...Object.values(health.errors)].filter(Boolean).join(' · ');
    if (!entries.length) {
      list.textContent = settings.enabled ? '暂无录像' : '在投稿设置中启用录像投稿后，录像将显示在这里。';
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

  async function refresh() {
    clearTimeout(refreshTimer);
    if (!active) return;
    const request = ++version;
    let delay = 10000;
    try {
      const { data } = await getJson('/api/uploads');
      if (request !== version) return;
      if (!data?.available) {
        list.replaceChildren();
        state.hooks.setUploadAvailability?.(false);
        if (!state.hooks.setUploadAvailability) errors.textContent = '录像投稿暂时不可用';
        return;
      }
      render(data);
      renderNetwork(data);
      if (data.entries.some(({ job }) => ['uploading', 'submitting', 'queued'].includes(job.phase))) delay = 1000;
    } catch (error) {
      if (request !== version) return;
      errors.textContent = error.message;
      if (revision == null) list.textContent = '读取队列失败，请刷新重试。';
    }
    refreshTimer = setTimeout(refresh, delay);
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
        `投稿队列：${settings.enabled ? '启用' : '暂停'}`,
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
    button.disabled = true;
    try {
      await postJson('/api/uploads', payload, { replayAfterLogin: false });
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
      button.disabled = false;
      refresh();
    }
  }

  function clearLogin() {
    clearTimeout(loginTimer);
    loginPanel.hidden = true;
    loginButton.setAttribute('aria-expanded', 'false');
    qr.removeAttribute('src');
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
    login('login', ++loginAttempt);
  });
  panel.querySelector('#uploads-refresh').addEventListener('click', () => {
    refresh();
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
