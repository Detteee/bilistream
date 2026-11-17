import { sameSharedBinding } from './notify-shared.js';
import { pluginIsImage, pluginMatches, pluginOrigin, pluginStateLine } from './notify-plugin-state.js';
import { pluginDom } from './notify-plugin-dom.js';

// Presentation only. The manager retains authority, drafts and original operations.
export function createPluginView({ doc, state, getView, canWrite, onDetail, onToggle }) {
  const element = key => doc.getElementById(`notify-plugin-${key}`);
  const { make, button } = pluginDom(doc);

  function layout() {
    const listing = state.screen === 'list';
    if (element('browse')) element('browse').hidden = !listing;
    if (element('add')) element('add').hidden = !listing || state.tab !== 'market';
    if (element('detail')) element('detail').hidden = listing;
    if (element('confirmation')) element('confirmation').hidden = !state.confirmation || state.screen !== 'detail';
    if (element('source-info')) element('source-info').hidden = state.screen !== 'detail' || !state.detail?.plugin;
    for (const [key, selected] of [['tab-installed', listing && state.tab === 'installed'], ['tab-market', listing && state.tab === 'market'], ['saved-works', state.screen === 'saved']]) {
      element(key)?.setAttribute('aria-pressed', String(selected));
    }
    if (element('detail-back')) element('detail-back').textContent = state.tab === 'market' ? '返回添加插件' : '返回已安装插件';
    const characterPlugin = state.screen === 'detail' && state.detail?.plugin?.kind === 'characters' && !state.detailLoading;
    if (element('content-nav')) element('content-nav').hidden = !characterPlugin;
    if (element('image-config')) element('image-config').hidden = state.screen !== 'detail' || !state.detail?.plugin || !pluginIsImage(state.detail.plugin) || state.detailLoading;
    if (element('characters')) element('characters').hidden = !characterPlugin || state.content !== 'characters';
    if (element('artwork-panel')) element('artwork-panel').hidden = state.screen !== 'saved' && !(characterPlugin && state.content === 'artworks');
    if (element('design-panel')) element('design-panel').hidden = state.screen !== 'design' && !(characterPlugin && state.content === 'design');
    if (characterPlugin) {
      for (const key of ['characters','artworks','design']) element(`content-${key}`)?.setAttribute('aria-pressed',String(state.content===key));
    }
  }

  function availability(available) {
    const changed = state.binding && !sameSharedBinding(state.binding, getView());
    const text = !state.loaded ? '正在确认插件保存节点…'
      : changed ? '保存节点已变化，请重新读取；原草稿和操作保留。'
      : state.stale ? '状态读取失败，保留上次内容；重新读取后可修改。'
      : !canWrite() ? '共用设置暂不可写，已有内容仍可查看。'
      : `由 ${state.binding.writer} 保存插件与资料。启停立即提交，设置分别保存。`;
    if (element('access')) element('access').textContent = text;
    const sync = element('sync-state');
    if (sync) {
      const reason = !state.loaded ? '尚未读取' : changed || state.stale ? '需要重新读取'
        : state.pending ? '原操作待核对' : state.publication === 'pending' ? '正在发布'
        : state.readiness?.all_members_ready === true ? '各节点已就绪' : '节点就绪待核对';
      sync.textContent = reason;
      sync.dataset.state = reason === '各节点已就绪' ? 'current' : 'waiting';
    }
    const members = element('sync-members');
    if (members) {
      const rows = state.readiness?.members || [];
      members.replaceChildren(...rows.map(member => {
        const row = make('li'); row.append(make('strong', member.node), make('span', member.ready ? '已就绪' : '待同步或暂不可用'));
        row.dataset.ready = String(member.ready === true); return row;
      }));
      if (!rows.length) members.append(make('li', '尚无各节点的就绪明细，请重新读取。', 'settings-help-text'));
    }
    for (const host of ['list', 'detail-actions', 'character-list', 'confirmation']) {
      for (const control of element(host)?.querySelectorAll('[data-plugin-mutation]') || []) control.disabled = !available;
    }
  }

  function list(plugins) {
    const values = plugins.filter(plugin => pluginMatches(plugin, state.query, state.kind));
    const host = element('list'); if (!host) return;
    host.replaceChildren(...values.map(plugin => {
      const card = make('article', null, 'notify-plugin-card notify-resource-plugin-card'); card.dataset.pluginId = plugin.id;
      card.dataset.enabled = String(plugin.enabled);card.dataset.kind = pluginIsImage(plugin) ? 'image' : 'characters';
      const icon = make('span', pluginIsImage(plugin) ? '图' : '角', 'notify-plugin-card-icon'); icon.setAttribute('aria-hidden', 'true');
      const heading = make('div', null, 'notify-resource-plugin-heading');heading.append(make('span', pluginOrigin(plugin), 'notify-plugin-origin'),make('h3', plugin.name));
      const head = make('div', null, 'notify-plugin-card-head'); head.append(icon, heading);
      const status = make('p', pluginStateLine(plugin), 'notify-plugin-card-state'); status.dataset.enabled = String(plugin.enabled);
      const description = make('p', plugin.description || (pluginIsImage(plugin) ? '配置图片生成线路、服务和额度。' : '选择角色资料与作品，编辑自己的外观版本。'), 'notify-plugin-card-description');
      const footer = make('div', null, 'notify-plugin-card-footer');
      const actions = make('div', null, 'notify-plugin-actions');
      const open = button(pluginIsImage(plugin) ? '打开配置' : '查看内容', () => onDetail(plugin.id), 'btn-secondary'); open.dataset.pluginDetail = plugin.id;
      if (plugin.installed) {
        const toggle = button(plugin.enabled ? '停用插件' : '启用插件', () => onToggle(plugin), 'btn-ghost');
        toggle.dataset.pluginMutation = ''; toggle.setAttribute('aria-label', `${plugin.enabled ? '停用' : '启用'}「${plugin.name}」`); actions.append(toggle);
      }
      actions.append(open);
      const metadata = make('div', null, 'notify-resource-plugin-metadata');
      if(plugin.installed&&!pluginIsImage(plugin)){
        const adopted=plugin.members.filter(member=>!member.deleted).length;
        metadata.append(make('span',`${adopted} 项已采用角色资料`));
      }
      metadata.append(make('span', plugin.available_version ? `可审阅 v${plugin.available_version}` : plugin.origin === 'system' ? '随程序更新' : plugin.author || '外部资料'));
      footer.append(actions);
      card.append(head, status, description, metadata, footer); return card;
    }));
    const empty = element('empty');
    if (empty) {
      empty.hidden = values.length > 0;
      empty.textContent = state.loading ? '正在读取插件…' : state.query || state.kind ? '没有匹配的插件，可调整查找条件。'
        : state.tab === 'market' ? '索引中没有可添加的插件，可以导入资料 ZIP。' : '尚无已安装插件，请重新读取或添加资料插件。';
    }
    if (element('count')) element('count').textContent = state.loaded ? `${values.length} 个${state.tab === 'market' ? '来源' : '已安装插件'}${state.stale ? ' · 上次读取' : ''}` : '尚未读取';
    layout();
  }
  return { layout, availability, list };
}
