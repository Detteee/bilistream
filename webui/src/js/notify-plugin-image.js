import { modelPair, modelPairValue, modelRouteRows, modelRoleOptions } from './notify-llm-view.js';
import { imageGenerationStatus } from './notify-image-generation.js';
import { sharedBinding, sameSharedBinding } from './notify-shared.js';
import { publishNotifyScope } from './notify-scope-status.js';
import { imagePluginSettingsPatch, pluginImageSettings } from './notify-plugin-state.js';
import { pluginDom } from './notify-plugin-dom.js';

export function createPluginImageEditor({doc,getView,canWrite,commit,onProviders}) {
  const element = key => doc.getElementById(`notify-plugin-image-${key}`);
  const {make,button} = pluginDom(doc);
  const state = {plugin:null,binding:null,latestBinding:null,draft:null,dirty:false,conflict:false,version:0};
  const providers = () => getView()?.providers || [];
  const editable = () => canWrite() && Boolean(state.plugin) && !state.conflict && sameSharedBinding(state.binding,getView());
  const message = text => { if(element('message')) element('message').textContent = text; };

  function changed() {
    state.dirty = true; state.version++; message('图片生成设置有未保存修改。'); paintStatus(); availabilityChanged();
  }

  function paintRoutes() {
    const host = element('routes'); if(!host || !state.draft)return;
    const rows = modelRouteRows(providers(),state.draft.planner_routes);
    host.replaceChildren(...rows.map((row,index) => {
      const item = make('li',null,'notify-llm-route-row');
      const ordinal = make('span',String(index+1),'notify-llm-route-number'); ordinal.setAttribute('aria-hidden','true');
      const main = make('div',null,'notify-llm-route-main');
      main.append(make('strong',row.label),make('small',row.problem || '已配置','settings-help-text'));
      const controls = make('div',null,'notify-llm-route-actions');
      for(const [action,label] of [['up','↑'],['down','↓'],['remove','移除']]){
        const control = button(label,() => {
          if(!editable())return;
          const routes = state.draft.planner_routes;
          if(action==='remove')routes.splice(index,1);
          else { const target=index+(action==='up'?-1:1);if(target<0||target>=routes.length)return;[routes[index],routes[target]]=[routes[target],routes[index]]; }
          changed();paintRoutes();
        },'btn-ghost compact-btn');
        control.dataset.action=action;
        control.disabled = !editable() || action==='up'&&index===0 || action==='down'&&index===rows.length-1;
        control.setAttribute('aria-label',`${action==='up'?'上移':action==='down'?'下移':'移除'}生图规划线路 ${index+1}：${row.label}`);
        controls.append(control);
      }
      item.append(ordinal,main,controls);return item;
    }));
    const options = modelRoleOptions(providers(),'').filter(row => row.value && !state.draft.planner_routes.some(route => modelPairValue(route.provider_id,route.model_id)===row.value));
    const picker = element('route-choice');
    if(picker){
      picker.replaceChildren(...[['','选择已保存的文字模型'],...options.map(row=>[row.value,row.label])].map(([value,label])=>{const option=make('option',label);option.value=value;return option;}));
      picker.disabled = !editable() || state.draft.planner_routes.length>=8;
    }
    if(element('route-add'))element('route-add').disabled = !editable() || state.draft.planner_routes.length>=8 || !options.length;
    if(element('routes-summary'))element('routes-summary').textContent = rows.length ? `${rows.length} / 8 条 · 按顺序尝试，只有已配置的线路参与。` : '尚未选择生图规划线路；普通回话不受影响。';
  }

  function paintStatus() {
    if(!state.draft)return;
    const ready = modelRouteRows(providers(),state.draft.planner_routes).some(row=>row.available);
    if(element('status'))element('status').textContent = state.conflict ? '已保存设置或保存节点发生变化，原草稿保留，请重新读取后核对。'
      : imageGenerationStatus({...state.draft,enabled:state.plugin?.enabled===true},providers(),ready).replace('下方提供商目录','共用提供商目录').replace('上方生图规划路由组','生图规划线路');
    if(element('dirty'))element('dirty').textContent = state.dirty ? '未保存' : '已保存';
    publishNotifyScope({id:'plugin-image',label:'图片生成设置',target:'notify-plugin-image-config',state:state.conflict?'conflict':state.dirty?'dirty':'clean',detail:state.conflict?'图片生成草稿保留，请重新读取核对。':''},doc);
  }

  function availabilityChanged() {
    if(state.binding&&!sameSharedBinding(state.binding,getView()))state.conflict=true;
    for(const key of ['provider','model','hourly'])if(element(key))element(key).disabled=!editable();
    if(element('save'))element('save').disabled = !editable() || !state.dirty;
    if(element('discard'))element('discard').disabled = !state.dirty;
    if(element('rebase')){element('rebase').hidden=!state.conflict;element('rebase').disabled=!sameSharedBinding(state.latestBinding,getView());}
    for(const [index,row] of [...(element('routes')?.children||[])].entries())for(const control of row.querySelectorAll?.('button')||[])control.disabled=!editable()||control.dataset.action==='up'&&index===0||control.dataset.action==='down'&&index===state.draft.planner_routes.length-1;
    if(element('route-add'))element('route-add').disabled=!editable()||!element('route-choice')?.children.length||state.draft?.planner_routes.length>=8;
    if(element('route-choice'))element('route-choice').disabled=!editable();
    paintStatus();
  }

  function show(plugin,binding) {
    const changedRevision = state.plugin && (state.plugin.revision!==plugin.revision || !sameSharedBinding(state.binding,binding));
    state.plugin = plugin;state.latestBinding=sharedBinding(binding);
    if(state.dirty){if(changedRevision)state.conflict=true;availabilityChanged();return;}
    state.binding = sharedBinding(binding);state.draft=pluginImageSettings(plugin.settings || {});state.conflict=false;state.dirty=false;
    const provider = element('provider');
    if(provider){
      const choices = [['','选择已保存的提供商'],...providers().filter(item=>item.id&&item.id!=='__new__').map(item=>[item.id,`${item.name||item.id}${item.set?'':' · 未配置密钥'}`])];
      if(state.draft.provider_id&&!choices.some(([id])=>id===state.draft.provider_id))choices.push([state.draft.provider_id,`${state.draft.provider_id} · 已移除`]);
      provider.replaceChildren(...choices.map(([id,label])=>{const option=make('option',label);option.value=id;return option;}));provider.value=state.draft.provider_id;
    }
    if(element('model'))element('model').value=state.draft.model_id;
    if(element('hourly'))element('hourly').value=String(state.draft.per_group_hourly);
    message('');paintRoutes();availabilityChanged();
  }

  async function save() {
    if(!editable()||!state.dirty)return;
    try {
      const settings = imagePluginSettingsPatch(state.draft);const version=state.version;
      const saved = await commit('image_settings',{plugin_id:state.plugin.id,settings},state.plugin.revision,state.binding);
      if(saved&&version===state.version){state.dirty=false;state.conflict=false;message('图片生成设置已保存；启停由插件开关控制。');}
      availabilityChanged();
    } catch(error){if(error?.status===409)state.conflict=true;message(error.message);availabilityChanged();}
  }

  function wire() {
    for(const [key,fieldName] of [['provider','provider_id'],['model','model_id'],['hourly','per_group_hourly']])element(key)?.addEventListener(key==='provider'?'change':'input',()=>{if(!editable())return;state.draft[fieldName]=element(key).value;changed();});
    element('route-add')?.addEventListener('click',()=>{
      if(!editable()||state.draft.planner_routes.length>=8)return;
      const pair=modelPair(element('route-choice')?.value);if(!pair.providerId||!pair.modelId)return;
      state.draft.planner_routes.push({provider_id:pair.providerId,model_id:pair.modelId});changed();paintRoutes();
    });
    element('save')?.addEventListener('click',save);
    element('providers')?.addEventListener('click',()=>onProviders?.());
    element('discard')?.addEventListener('click',()=>{if(state.dirty&&!globalThis.confirm?.('放弃未保存的图片生成设置？'))return;state.dirty=false;state.conflict=false;if(state.plugin)show(state.plugin,state.latestBinding);});
    element('rebase')?.addEventListener('click',()=>{if(!state.conflict||!sameSharedBinding(state.latestBinding,getView())||!globalThis.confirm?.('保留图片生成草稿，并采用刚读取的插件修订作为保存基线？'))return;state.binding=state.latestBinding;state.conflict=false;availabilityChanged();});
  }
  return {wire,show,save,availabilityChanged,state};
}
