import { bindYoutubeResolver } from './channel-resolver.js';
import { initBilibiliAccountManagement, loadBilibiliAccountsOnce } from './bilibili-account-management.js';
// manage.js — extracted from app.js

import { loadAreaCatalog, fillAreaCatalog } from './area-catalog.js';
import { appendAntiCollisionRemoveIcon, appendEditIcon, readInputValue, parseCommaSeparatedInput, readIntegerInput, setInputValue, setElementText, showNotification, setButtonLoading } from './dom.js';
import { managementRequest, managementJsonRequest, deleteManagementResource } from './api.js';
import { state, invalidateManagedData } from './state.js';

let editingAreaId = null;
let editingChannelName = null;
const areaFields = ['area-id', 'area-name', 'area-keywords', 'area-aliases'];
const channelFields = ['channel-name', 'channel-aliases', 'channel-youtube', 'channel-twitch', 'channel-niconico', 'channel-niconico-name', 'channel-riot'];
let areaBaseline = areaFields.map(() => '');
let channelBaseline = channelFields.map(() => '');
let areaEditorGeneration = 0;
let channelEditorGeneration = 0;
let areaListGeneration = 0;
let channelListGeneration = 0;

function fieldValues(fields) {
  return fields.map(id => document.getElementById(id)?.value || '');
}
function sameValues(values, other) {
  return values.every((value, index) => value === other[index]);
}
function canDiscard(fields, baseline, label) {
  return sameValues(fieldValues(fields), baseline) || confirm(`放弃当前${label}的未保存修改？`);
}
function listStatus(kind, message, status) {
  const target = document.getElementById(`${kind}-status`);
  if (target) {
    target.textContent = message;
    target.dataset.state = status;
  }
}
function submitAreaForm() {
  if (editingAreaId !== null) {
    return updateArea(editingAreaId);
  }
  return addArea();
}
function submitChannelForm() {
  if (editingChannelName !== null) {
    return updateChannel();
  }
  return addChannel();
}
let officialAreaChoices = [];
async function loadManagedAreaCatalog() {
  const button = document.getElementById('area-catalog-load'); button.disabled = true;
  try {
    officialAreaChoices = await loadAreaCatalog();
    const select = document.getElementById('area-catalog-select');
    fillAreaCatalog(select, officialAreaChoices); select.value = ''; select.disabled = false;
    document.getElementById('area-catalog-hint').textContent = '选择分区后自动填入 ID 和名称。';
  } catch (error) { document.getElementById('area-catalog-hint').textContent = `加载失败：${error.message}。仍可手动填写。`; }
  finally { button.disabled = false; }
}
function initManagementControls() {
  initBilibiliAccountManagement();
  bindYoutubeResolver('channel-youtube', 'manage-resolve-youtube');
  document.getElementById('area-catalog-load')?.addEventListener('click', loadManagedAreaCatalog);
  document.getElementById('area-catalog-select')?.addEventListener('change', event => {
    const area = officialAreaChoices.find(area => String(area.id) === event.target.value);
    if (!area) return;
    if (editingAreaId !== null && editingAreaId !== area.id) {
      showNotification('编辑已有分区时不能替换 ID，请先清空表单再添加', 'error'); return;
    }
    setInputValue('area-id', area.id); setInputValue('area-name', area.name);
  });
  document
    .getElementById('area-submit-btn')
    ?.addEventListener('click', submitAreaForm);
  document
    .getElementById('area-clear-btn')
    ?.addEventListener('click', clearAreaForm);
  document
    .getElementById('channel-submit-btn')
    ?.addEventListener('click', submitChannelForm);
  document
    .getElementById('channel-clear-btn')
    ?.addEventListener('click', clearChannelForm);
  document
    .getElementById('refreshAreasBtn')
    ?.addEventListener('click', refreshAreas);
  document
    .getElementById('refreshChannelsBtn')
    ?.addEventListener('click', refreshChannels);
}
function createManagementMessage(message, className) {
  const paragraph = document.createElement('p');
  paragraph.className = className;
  paragraph.textContent = message;
  return paragraph;
}
function createManagementActionButton(title, onClick, appendIcon) {
  const button = document.createElement('button');
  button.type = 'button';
  button.className = 'management-item-action-btn';
  button.title = title;
  button.setAttribute('aria-label', title);
  button.addEventListener('click', onClick);
  appendIcon(button);
  return button;
}
function createManagementMeta(label, values, extraClass = '') {
  const small = document.createElement('small');
  small.className = extraClass
    ? `management-item-meta ${extraClass}`
    : 'management-item-meta';
  const normalized = Array.isArray(values) ? values.filter(Boolean).join(', ') : values;
  small.textContent = `${label}: ${normalized || '无'}`;
  return small;
}
// Areas and channels are fetched the first time the management view is
// opened, then only on explicit refresh.
function loadManagementListsOnce() {
  loadBilibiliAccountsOnce();

  const areasContent = document.getElementById('areas-content');
  if (areasContent && areasContent.dataset.loaded !== 'true') {
    loadAreas();
  }

  const channelsContent = document.getElementById('channels-content');
  if (channelsContent && channelsContent.dataset.loaded !== 'true') {
    loadChannels();
  }
}
// Area management functions
async function loadAreas() {
  const generation = state.managedDataGeneration;
  const request = ++areaListGeneration;
  listStatus('areas', '正在读取分区…', 'loading');
  try {
    const result = await managementRequest('/api/manage/areas');
    if (request !== areaListGeneration) return false;
    if (generation !== state.managedDataGeneration) return loadAreas();

    if (result.success) {
      state.areasData = result.data;
      const areasContent = document.getElementById('areas-content');
      if (!areasContent) return false;
      areasContent.dataset.loaded = 'true';
      areasContent.dataset.hasSnapshot = 'true';

      if (result.data.areas.length === 0) {
        areasContent.replaceChildren(
          createManagementMessage('暂无分区', 'management-empty-message')
        );
      } else {
        const grid = document.createElement('div');
        grid.className = 'management-item-grid';

        result.data.areas.forEach(area => {
          const card = document.createElement('div');
          card.className = 'management-item-card';

          const header = document.createElement('div');
          header.className = 'management-item-header';

          const title = document.createElement('div');
          title.className = 'management-item-title';

          const id = document.createElement('strong');
          id.textContent = `ID: ${area.id}`;
          title.append(id, document.createTextNode(` - ${area.name}`));

          const actions = document.createElement('div');
          actions.className = 'management-item-actions';
          actions.append(
            createManagementActionButton(`编辑分区 ${area.name}（${area.id}）`, () => editArea(area.id), appendEditIcon),
            createManagementActionButton(`删除分区 ${area.name}（${area.id}）`, () => deleteArea(area.id), appendAntiCollisionRemoveIcon)
          );

          const divider = document.createElement('hr');
          divider.className = 'management-item-divider';

          header.append(title, actions);
          card.append(
            header,
            divider,
            createManagementMeta('关键词', area.title_keywords),
            createManagementMeta('别名', area.aliases)
          );
          grid.appendChild(card);
        });

        areasContent.replaceChildren(grid);
      }
      listStatus('areas', `已读取 ${result.data.areas.length} 个分区`, 'ready');
      return true;
    } else {
      throw new Error(result.message || '分区列表不可用');
    }
  } catch (error) {
    if (request !== areaListGeneration) return false;
    console.error('Load areas error:', error);
    const areasContent = document.getElementById('areas-content');
    listStatus('areas', `读取失败：${error.message}${areasContent?.dataset.hasSnapshot === 'true' ? '；保留上次读取的列表' : ''}`, 'error');
    if (areasContent && areasContent.dataset.hasSnapshot !== 'true') {
      areasContent.replaceChildren(
        createManagementMessage(`加载失败：${error.message}`, 'management-error-message')
      );
    }
    return false;
  }
}
async function addArea() {
  const area = readAreaForm();
  const fields = fieldValues(areaFields);
  const generation = areaEditorGeneration;

  if (!area.id || !area.name) {
    showNotification('请填写分区ID和名称', 'error');
    return;
  }

  try {
    const result = await managementJsonRequest('/api/manage/areas', 'POST', area);
    if (result.success) {
      showManagementSuccess(result, '分区添加成功');
      if (generation === areaEditorGeneration) {
        if (sameValues(fieldValues(areaFields), fields)) clearAreaForm(true);
        else if (readAreaForm().id === area.id) {
          areaBaseline = fields;
          editingAreaId = area.id;
          document.getElementById('area-id').readOnly = true;
          setElementText('area-form-title', '编辑分区');
          setElementText('area-submit-btn', '更新分区');
        }
      }
      loadAreas();
    } else {
      showNotification(`添加失败：${result.message}`, 'error');
    }
  } catch (error) {
    console.error('Add area error:', error);
    showNotification(`添加失败：${error.message}`, 'error');
  }
}
function showManagementSuccess(result, fallbackMessage) {
  invalidateManagedData();
  showNotification(result.message || fallbackMessage, 'success');
}
function readAreaForm() {
  return {
    id: readIntegerInput('area-id', 0),
    name: readInputValue('area-name'),
    title_keywords: parseCommaSeparatedInput('area-keywords'),
    aliases: parseCommaSeparatedInput('area-aliases')
  };
}
// Channel management functions
async function loadChannels() {
  const generation = state.managedDataGeneration;
  const request = ++channelListGeneration;
  listStatus('channels', '正在读取频道…', 'loading');
  try {
    const result = await managementRequest('/api/manage/channels');
    if (request !== channelListGeneration) return false;
    if (generation !== state.managedDataGeneration) return loadChannels();

    if (result.success) {
      state.channelsData = result.data;
      const channelsContent = document.getElementById('channels-content');
      if (!channelsContent) return false;
      channelsContent.dataset.loaded = 'true';
      channelsContent.dataset.hasSnapshot = 'true';

      if (result.data.channels.length === 0) {
        channelsContent.replaceChildren(
          createManagementMessage('暂无频道', 'management-empty-message')
        );
      } else {
        const grid = document.createElement('div');
        grid.className = 'management-item-grid';

        result.data.channels.forEach(channel => {
          const platforms = channel.platforms || {};
          const card = document.createElement('div');
          card.className = 'management-item-card';

          const header = document.createElement('div');
          header.className = 'management-item-header';

          const title = document.createElement('div');
          title.className = 'management-item-title';
          const name = document.createElement('strong');
          name.textContent = channel.name;
          title.appendChild(name);

          const actions = document.createElement('div');
          actions.className = 'management-item-actions';
          actions.append(
            createManagementActionButton(`编辑频道 ${channel.name}`, () => editChannel(channel.name), appendEditIcon),
            createManagementActionButton(`删除频道 ${channel.name}`, () => deleteChannel(channel.name), appendAntiCollisionRemoveIcon)
          );

          const divider = document.createElement('hr');
          divider.className = 'management-item-divider';

          header.append(title, actions);
          card.append(
            header,
            divider,
            createManagementMeta('别名', channel.aliases),
            createManagementMeta('YouTube', platforms.youtube),
            createManagementMeta('Twitch', platforms.twitch),
            createManagementMeta('Niconico', platforms.niconico)
          );

          if (channel.niconico_name) {
            card.appendChild(createManagementMeta('Niconico 转播标题', channel.niconico_name));
          }

          if (channel.riot_puuid) {
            card.appendChild(createManagementMeta('Riot PUUID', channel.riot_puuid));
          }

          grid.appendChild(card);
        });

        channelsContent.replaceChildren(grid);
      }
      listStatus('channels', `已读取 ${result.data.channels.length} 个频道`, 'ready');
      return true;
    } else {
      throw new Error(result.message || '频道列表不可用');
    }
  } catch (error) {
    if (request !== channelListGeneration) return false;
    console.error('Load channels error:', error);
    const channelsContent = document.getElementById('channels-content');
    listStatus('channels', `读取失败：${error.message}${channelsContent?.dataset.hasSnapshot === 'true' ? '；保留上次读取的列表' : ''}`, 'error');
    if (channelsContent && channelsContent.dataset.hasSnapshot !== 'true') {
      channelsContent.replaceChildren(
        createManagementMessage(`加载失败：${error.message}`, 'management-error-message')
      );
    }
    return false;
  }
}
async function addChannel() {
  const payload = readChannelForm();
  const fields = fieldValues(channelFields);
  const generation = channelEditorGeneration;

  if (!payload.name) {
    showNotification('请填写频道名称', 'error');
    return;
  }

  if (Object.keys(payload.platforms).length === 0) {
    showNotification('请至少填写一个平台的频道ID（YouTube、Twitch 或 Niconico）', 'error');
    return;
  }

  try {
    const result = await managementJsonRequest('/api/manage/channels', 'POST', payload);
    if (result.success) {
      showManagementSuccess(result, '频道添加成功');
      if (generation === channelEditorGeneration) {
        if (sameValues(fieldValues(channelFields), fields)) clearChannelForm(true);
        else if (readChannelForm().name === payload.name) {
          channelBaseline = fields;
          editingChannelName = payload.name;
          document.getElementById('channel-name').readOnly = true;
          setElementText('channel-form-title', '编辑频道');
          setElementText('channel-submit-btn', '更新频道');
        }
      }
      loadChannels();
    } else {
      showNotification(`添加失败：${result.message}`, 'error');
    }
  } catch (error) {
    console.error('Add channel error:', error);
    showNotification(`添加失败：${error.message}`, 'error');
  }
}
async function updateChannel() {
  const payload = readChannelForm();
  const fields = fieldValues(channelFields);
  const generation = channelEditorGeneration;

  if (payload.name !== editingChannelName) {
    showNotification('频道名称是配置标识，编辑时不能更改；请另行添加频道', 'error');
    return;
  }

  if (!payload.name) {
    showNotification('请填写频道名称', 'error');
    return;
  }

  if (Object.keys(payload.platforms).length === 0) {
    showNotification('请至少填写一个平台的频道ID（YouTube、Twitch 或 Niconico）', 'error');
    return;
  }

  try {
    const result = await managementJsonRequest('/api/manage/channels', 'PUT', payload);
    if (result.success) {
      showManagementSuccess(result, '频道更新成功');
      if (generation === channelEditorGeneration) {
        channelBaseline = fields;
        if (sameValues(fieldValues(channelFields), fields)) clearChannelForm(true);
      }
      loadChannels();
    } else {
      showNotification(`更新失败：${result.message}`, 'error');
    }
  } catch (error) {
    showNotification(`更新失败：${error.message}`, 'error');
  }
}
function readChannelForm() {
  const youtube = readInputValue('channel-youtube');
  const twitch = readInputValue('channel-twitch');
  const niconico = readInputValue('channel-niconico');
  const platforms = {};
  if (youtube) platforms.youtube = youtube;
  if (twitch) platforms.twitch = twitch;
  if (niconico) platforms.niconico = niconico;

  return {
    name: readInputValue('channel-name'),
    niconico_name: readInputValue('channel-niconico-name') || null,
    aliases: parseCommaSeparatedInput('channel-aliases'),
    platforms,
    riot_puuid: readInputValue('channel-riot') || null
  };
}
async function editChannel(channelName) {
  if (!canDiscard(channelFields, channelBaseline, '频道')) return false;
  const generation = ++channelEditorGeneration;
  const fields = fieldValues(channelFields);
  try {
    const result = await managementRequest('/api/manage/channels');
    if (generation !== channelEditorGeneration || !sameValues(fields, fieldValues(channelFields))) return false;
    if (!result.success) {
      showNotification(`加载失败：${result.message}`, 'error');
      return;
    }

    const channel = result.data.channels.find(c => c.name === channelName);
    if (!channel) {
      showNotification('未找到频道配置', 'error');
      return;
    }

    const platforms = channel.platforms || {};
    setInputValue('channel-name', channel.name);
    setInputValue('channel-aliases', (channel.aliases || []).join(', '));
    setInputValue('channel-youtube', platforms.youtube || '');
    setInputValue('channel-twitch', platforms.twitch || '');
    setInputValue('channel-niconico', platforms.niconico || '');
    setInputValue('channel-niconico-name', channel.niconico_name || '');
    setInputValue('channel-riot', channel.riot_puuid || '');

    editingChannelName = channel.name;
    channelBaseline = fieldValues(channelFields);
    document.getElementById('channel-name').readOnly = true;
    setElementText('channel-form-title', '编辑频道');
    setElementText('channel-submit-btn', '更新频道');
    document.getElementById('channel-name').scrollIntoView({ behavior: 'smooth' });
    document.getElementById('channel-aliases')?.focus({ preventScroll: true });
    return true;
  } catch (error) {
    if (generation === channelEditorGeneration) showNotification(`加载失败：${error.message}`, 'error');
    return false;
  }
}
function clearChannelForm(force = false) {
  if (force !== true && !canDiscard(channelFields, channelBaseline, '频道')) return false;
  ++channelEditorGeneration;
  setInputValue('channel-name', '');
  setInputValue('channel-aliases', '');
  setInputValue('channel-youtube', '');
  setInputValue('channel-twitch', '');
  setInputValue('channel-niconico', '');
  setInputValue('channel-niconico-name', '');
  setInputValue('channel-riot', '');

  editingChannelName = null;
  document.getElementById('channel-name').readOnly = false;
  setElementText('channel-form-title', '添加频道');
  setElementText('channel-submit-btn', '添加频道');
  channelBaseline = fieldValues(channelFields);
  return true;
}
async function editArea(areaId) {
  if (!canDiscard(areaFields, areaBaseline, '分区')) return false;
  const generation = ++areaEditorGeneration;
  const fields = fieldValues(areaFields);
  try {
    const result = await managementRequest('/api/manage/areas');
    if (generation !== areaEditorGeneration || !sameValues(fields, fieldValues(areaFields))) return false;
    if (!result.success) {
      showNotification(`加载失败：${result.message}`, 'error');
      return;
    }

    const area = result.data.areas.find(item => item.id === areaId);
    if (!area) {
      showNotification('未找到分区配置', 'error');
      return;
    }

    setInputValue('area-id', area.id);
    setInputValue('area-name', area.name);
    setInputValue('area-keywords', (area.title_keywords || []).join(', '));
    setInputValue('area-aliases', (area.aliases || []).join(', '));

    editingAreaId = areaId;
    areaBaseline = fieldValues(areaFields);
    document.getElementById('area-id').readOnly = true;
    setElementText('area-form-title', '编辑分区');
    setElementText('area-submit-btn', '更新分区');
    document.getElementById('area-id').scrollIntoView({ behavior: 'smooth' });
    document.getElementById('area-name')?.focus({ preventScroll: true });
    return true;
  } catch (error) {
    if (generation === areaEditorGeneration) showNotification(`加载失败：${error.message}`, 'error');
    return false;
  }
}
function clearAreaForm(force = false) {
  if (force !== true && !canDiscard(areaFields, areaBaseline, '分区')) return false;
  ++areaEditorGeneration;
  setInputValue('area-id', '');
  setInputValue('area-name', '');
  setInputValue('area-keywords', '');
  setInputValue('area-aliases', '');

  editingAreaId = null;
  document.getElementById('area-id').readOnly = false;
  setElementText('area-form-title', '添加新分区');
  setElementText('area-submit-btn', '添加分区');
  areaBaseline = fieldValues(areaFields);
  return true;
}
async function updateArea(originalId) {
  const area = readAreaForm();
  const fields = fieldValues(areaFields);
  const generation = areaEditorGeneration;

  if (area.id !== originalId) {
    showNotification('分区 ID 是配置标识，编辑时不能更改；请另行添加分区', 'error');
    return;
  }

  if (!area.id || !area.name) {
    showNotification('请填写分区ID和名称', 'error');
    return;
  }

  try {
    const result = await managementJsonRequest('/api/manage/areas', 'PUT', area);
    if (result.success) {
      showManagementSuccess(result, '分区更新成功');
      if (generation === areaEditorGeneration) {
        areaBaseline = fields;
        if (sameValues(fieldValues(areaFields), fields)) clearAreaForm(true);
      }
      loadAreas();
    } else {
      showNotification(`更新失败：${result.message}`, 'error');
    }
  } catch (error) {
    console.error('Update area error:', error);
    showNotification(`更新失败：${error.message}`, 'error');
  }
}
// Delete functions
async function deleteArea(areaId) {
  if (!confirm(`确定要删除分区 ID ${areaId} 吗？此操作不可撤销。`)) {
    return;
  }

  try {
    const result = await deleteManagementResource(`/api/manage/areas/${areaId}`);
    if (result.success) {
      showManagementSuccess(result, '分区删除成功');
      loadAreas();
    } else {
      showNotification(`删除失败：${result.message}`, 'error');
    }
  } catch (error) {
    showNotification(`删除失败：${error.message}`, 'error');
  }
}
async function deleteChannel(channelName) {
  if (!confirm(`确定要删除频道 "${channelName}" 吗？此操作不可撤销。`)) {
    return;
  }

  try {
    const result = await deleteManagementResource(`/api/manage/channels/${encodeURIComponent(channelName)}`);
    if (result.success) {
      showManagementSuccess(result, '频道删除成功');
      loadChannels();
    } else {
      showNotification(`删除失败：${result.message}`, 'error');
    }
  } catch (error) {
    showNotification(`删除失败：${error.message}`, 'error');
  }
}
// Animated refresh functions
async function refreshAreas() {
  const btn = document.getElementById('refreshAreasBtn');
  const icon = document.getElementById('refreshAreasIcon');

  // Disable button and start spinning animation
  setButtonLoading(btn, icon, true);

  try {
    const loaded = await loadAreas();
    showNotification(loaded ? '分区列表已刷新' : '刷新分区列表失败', loaded ? 'success' : 'error');
  } catch (error) {
    console.error('Error refreshing areas:', error);
    showNotification('刷新分区列表失败', 'error');
  } finally {
    // Re-enable button and stop spinning
    setButtonLoading(btn, icon, false);
  }
}
async function refreshChannels() {
  const btn = document.getElementById('refreshChannelsBtn');
  const icon = document.getElementById('refreshChannelsIcon');

  // Disable button and start spinning animation
  setButtonLoading(btn, icon, true);

  try {
    const loaded = await loadChannels();
    showNotification(loaded ? '频道列表已刷新' : '刷新频道列表失败', loaded ? 'success' : 'error');
  } catch (error) {
    console.error('Error refreshing channels:', error);
    showNotification('刷新频道列表失败', 'error');
  } finally {
    // Re-enable button and stop spinning
    setButtonLoading(btn, icon, false);
  }
}

export {
  submitAreaForm,
  submitChannelForm,
  initManagementControls,
  createManagementMessage,
  createManagementActionButton,
  createManagementMeta,
  loadManagementListsOnce,
  loadAreas,
  addArea,
  showManagementSuccess,
  readAreaForm,
  loadChannels,
  addChannel,
  updateChannel,
  readChannelForm,
  editChannel,
  clearChannelForm,
  editArea,
  clearAreaForm,
  updateArea,
  deleteArea,
  deleteChannel,
  refreshAreas,
  refreshChannels,
  editingAreaId,
  editingChannelName,
};
