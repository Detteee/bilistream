import { createHash } from 'node:crypto';

const digest = value => createHash('sha256').update(JSON.stringify(value)).digest('hex');
const imageId = 'image-generation';
const sourceId = 'bluedafeiyu';
const packageId = 'bluedafeiyu-characters';
const sourceProfile = (id,name) => ({id,name,aliases:[],context_aliases:[],description:`${name}的公开角色资料，外观版本与作品可分别采用。`,sources:[],variants:[]});

export function createPluginFixture() {
  let initialized = true;
  let revision = 3;
  let galleryRevision = 7;
  let galleryPacks = [];
  let assetBase = '';
  let sourceFailure = false;
  let publication = 'current';
  let readyMembers = ['ny','jp','ca'].map(node=>({node,ready:true,supported_profile:7,active_profile:7,bili_protocol:5}));
  const profiles = [sourceProfile('deepseek.whale','DeepSeek'),sourceProfile('gemini.cat','Gemini'),...Array.from({length:22},(_,index)=>sourceProfile(`source-role-${index+3}`,`角色 ${index+3}`))];
  const source = {plugin_id:packageId,descriptor:{id:sourceId}};
  const plugins = new Map();
  const artworks = new Map();
  const designs = new Map();
  const defaults = new Map();
  const receipts = new Map();
  const imports = new Map();
  const works = Array.from({length:78},(_,index)=>({id:`work-${index+1}`,slug:`work-${index+1}`,title:index===77?'末页星河猫娘':'星河作品 '+(index+1),
    description:`第 ${index+1} 件作品的完整说明。角色自身右眼为粉红色，左眼为金色；动作按本次要求。`,character_ids:index%4?['deepseek.whale']:['gemini.cat','deepseek.whale'],types:['meme'],tags:['星空'],author:index%2?'原作者乙':'原作者甲',submission_credit:'投稿署名',
    work_url:'https://example.org/work/'+(index+1),original_source_url:'https://example.org/artist',original_url:'https://example.org/original.png',preview_url:'',rights:{creator:'原作者甲',license:'CC BY 4.0'},license_label:'CC BY 4.0',work_digest:digest(index)}));
  function reset() {
    plugins.clear();artworks.clear();designs.clear();defaults.clear();receipts.clear();imports.clear();revision=3;galleryRevision=7;initialized=true;
    galleryPacks=[{id:'writer-pack',name:'保存节点的梗图',categories:{daily:{description:'日常'}}}];
    plugins.set(imageId,{id:imageId,name:'图片生成',kind:'image_generation',origin:'system',version:'1',installed:true,enabled:false,revision:1,generation:1,characters:{},description:'按本次要求、角色外观和参考图片生成图片。',author:'bilistream',homepage:'',settings:{planner_routes:[],provider_id:'',model_id:'',per_group_hourly:3}});
    plugins.set(packageId,{id:packageId,name:'蓝色大肥鱼角色资料',kind:'characters',origin:'external',version:'1.0.0',installed:true,enabled:true,revision:1,generation:1,characters:{'gemini.cat':{character_id:'gemini.cat',enabled:true,deleted:false},'deepseek.whale':{character_id:'deepseek.whale',enabled:true,deleted:false}},description:'浏览完整作品库，自由保存角色外观与梗图。',author:'来源资料整理',homepage:'https://example.org/characters',settings:null});
  }
  reset();
  const ok = data => [200,{success:true,data:structuredClone(data)}];
  const fail = (status,message,code='plugin_invalid') => [status,{success:false,message,data:{code,outcome:'not_sent'}}];
  const page = (items,offset=0,limit=25) => ({items:items.slice(offset,offset+limit),total:items.length,offset,next:offset+limit<items.length?offset+limit:null});
  const impact = id => {
    const plugin=plugins.get(id);
    const members=[...Object.values(plugin.characters).filter(member=>!member.deleted).map(member=>({kind:'character',id:member.character_id,revision:1,enabled:member.enabled,modified:false})),
      ...[...artworks.values()].filter(work=>work.plugin_id===id&&!work.deleted).map(work=>({kind:'artwork',id:work.id,revision:work.revision,enabled:work.enabled})),
      ...[...designs.values()].filter(design=>design.plugin_id===id&&!design.deleted).map(design=>({kind:'design',id:design.id,revision:design.revision,enabled:design.enabled}))];
    return {plugin_id:id,expected_revision:plugin.revision,impact_hash:digest({plugin,members}),affected_count:members.length,members,references:[]};
  };
  const decorate = data => ({...data,operation_epoch:1,publication});
  function selected(payload) {
    const id=`artwork_${digest([sourceId,payload.work_id])}`;
    const existing=artworks.get(payload.artwork_id||id);
    if(existing)return existing;
    const work=works.find(item=>item.id===payload.work_id);if(!work)return null;
    return {...work,id,work_id:work.id,name:work.title,preview_url:assetBase?`${assetBase}/icon.png`:'',source_id:sourceId,catalogue_stamp:'catalogue-1',content_digest:work.work_digest,revision:0,generation:0,plugin_id:packageId,enabled:true,deleted:false,roles:payload.roles||work.character_ids.map(character_id=>({character_id,variant:''})),reference:null};
  }
  function route(operation,payload={}) {
    if(!['plugin_read','plugin_write'].includes(operation))return null;
    const plugin=plugins.get(payload.plugin_id);
    if(operation==='plugin_read'){
      switch(payload.action){
        case 'overview':case 'registry':case 'initialize_preview':return ok(decorate({initialized,revision,plugins:[...plugins.values()].filter(item=>item.installed),expected_config_revision:51,readiness:{all_members_ready:readyMembers.every(member=>member.ready),members:readyMembers}}));
        case 'market':return ok(decorate({revision,plugins:[...plugins.values()].filter(item=>item.installed),market:[],source_health:{configured:!!payload.url,ok:!sourceFailure,note:payload.url?'此测试索引尚无新包。':'尚未配置外部市场，可导入 ZIP 或填写已有 HTTPS 包地址。'}}));
        case 'detail':return plugin?.installed?ok(decorate({plugin,characters:plugin.kind==='characters'?profiles:[],source:plugin.kind==='characters'?source:null})):fail(404,'插件已卸载');
        case 'impact':return plugin?.installed?ok(decorate(impact(plugin.id))):fail(404,'插件不存在');
        case 'operation':return receipts.has(payload.operation?.id)?ok(decorate({receipt:receipts.get(payload.operation.id),...(imports.get(payload.operation.id)||{})})):fail(410,'原操作回执未保留','receipt_expired');
        case 'catalogue':case 'refresh':{
          if(sourceFailure)return fail(502,'来源目录暂不可用，已有选择保留');
          const filtered=works.filter(work=>(!payload.character_id||work.character_ids.includes(payload.character_id))&&(!payload.query||[work.title,work.description,work.id].join(' ').includes(payload.query))&&(!payload.types?.length||payload.types.every(type=>work.types.includes(type)))&&(!payload.author||work.author.includes(payload.author))&&(!payload.tags?.length||payload.tags.every(tag=>work.tags.includes(tag))));
          if(payload.sort==='oldest')filtered.reverse();
          const offset=Number(payload.cursor||0),limit=payload.limit||25;
          return ok(decorate({...page(filtered.map(work=>({...work,preview_url:assetBase?`${assetBase}/icon.png`:''})),offset,limit),next_cursor:offset+limit<filtered.length?String(offset+limit):null,catalogue_stamp:'catalogue-1',source_health:{ok:true,cached:true,fetched_at:1794373200}}));
        }
        case 'work':return works.some(work=>work.id===payload.work_id)?ok(decorate({work:{...works.find(work=>work.id===payload.work_id),preview_url:assetBase?`${assetBase}/icon.png`:''}})):fail(404,'作品不存在');
        case 'selected':return ok(decorate(page([...artworks.values()].filter(work=>!work.deleted&&(!payload.character_id||work.roles.some(role=>role.character_id===payload.character_id))),payload.offset,payload.limit)));
        case 'artwork':return artworks.has(payload.id)?ok(decorate({artwork:artworks.get(payload.id)})):fail(404,'作品不存在');
        case 'designs':return ok(decorate({...page([...designs.values()].filter(design=>design.character_id===payload.character_id&&!design.deleted),payload.offset,payload.limit),default:defaults.get(payload.character_id)||null}));
        case 'design':return designs.has(payload.id)?ok(decorate({design:designs.get(payload.id)})):fail(404,'外观不存在');
        case 'design_preview':return ok(decorate({prompt:`本次要求：${payload.request}\n角色外观：\n${payload.design?.description||''}\n参考图仅用于保持同一角色形象。`,preview_only:true}));
        case 'gallery_targets':return ok(decorate({packs:galleryPacks,revision:galleryRevision,saving_node:'ny'}));
        default:return fail(400,'未知插件读取动作');
      }
    }
    if(!payload.operation?.id||payload.operation.epoch!==1)return fail(409,'原操作格式无效');
    if(receipts.has(payload.operation.id))return ok(decorate({receipt:receipts.get(payload.operation.id)}));
    let extra={};
    const objectRevision=['activate','initialize','install'].includes(payload.action)?revision
      :['image_settings','reset_image_settings'].includes(payload.action)?plugins.get(imageId).revision
      :payload.action==='design_save'?designs.get(payload.design?.id)?.revision||0
      :payload.action==='design_default'?defaults.get(payload.character_id)?.revision||0
      :payload.action==='design_delete'?designs.get(payload.id)?.revision||0
      :payload.action==='selection_save'||payload.action==='sticker_import'?selected(payload)?.revision||0
      :payload.action==='reference_bind'?artworks.get(payload.artwork_id)?.revision||0
      :payload.action==='selection_delete'?artworks.get(payload.id)?.revision||0:plugin?.revision;
    if(payload.expected_revision!==objectRevision)return fail(409,'版本已变化，草稿保留','revision_conflict');
    if(!initialized&&!['activate','initialize'].includes(payload.action))return fail(409,'插件管理尚未初始化');
    switch(payload.action){
      case 'activate':case 'initialize':initialized=true;break;
      case 'install':plugins.get(packageId).installed=true;plugins.get(packageId).enabled=false;break;
      case 'toggle':if(plugin.enabled&&payload.impact_hash!==impact(plugin.id).impact_hash)return fail(409,'影响已变化');plugin.enabled=payload.enabled;plugin.revision++;plugin.generation++;break;
      case 'image_settings':plugins.get(imageId).settings=structuredClone(payload.settings);plugins.get(imageId).revision++;break;
      case 'reset_image_settings':plugins.get(imageId).settings={planner_routes:[],provider_id:'',model_id:'',per_group_hourly:3};plugins.get(imageId).enabled=false;plugins.get(imageId).revision++;break;
      case 'adopt':for(const choice of payload.characters)plugin.characters[choice.character_id]={character_id:choice.character_id,enabled:choice.enabled,deleted:false};plugin.revision++;break;
      case 'uninstall':if(!['keep','delete'].includes(payload.mode)||Array.isArray(payload.dispositions))return fail(400,'卸载处理格式无效');if(payload.impact_hash!==impact(plugin.id).impact_hash)return fail(409,'影响已变化');plugin.installed=false;plugin.enabled=false;plugin.revision++;break;
      case 'selection_save':case 'sticker_import':{
        const work=selected(payload);if(!work)return fail(404,'作品不存在');
        if(payload.action==='sticker_import'){
          if(payload.expected_gallery_revision!==galleryRevision)return fail(409,'图库修订已变化');
          if(!galleryPacks.some(pack=>pack.id===payload.pack_id&&Object.hasOwn(pack.categories,payload.category)))return fail(404,'目标包或分类不存在');
          extra={gallery_revision:++galleryRevision,local_import:{phase:'ready',available:true,item:{id:`import-${galleryRevision}`}},saving_node:'ny'};imports.set(payload.operation.id,extra);
        }
        work.revision++;work.generation++;artworks.set(work.id,work);break;
      }
      case 'selection_delete':artworks.get(payload.id).deleted=true;artworks.get(payload.id).revision++;break;
      case 'reference_bind':{const work=artworks.get(payload.artwork_id);work.revision++;work.reference={entry_id:'reference-one',revision:1,sha256:'a'.repeat(64),audience:{kind:'global'},characters:[payload.character_id]};break;}
      case 'design_save':designs.set(payload.design.id,{...structuredClone(payload.design),revision:payload.expected_revision+1,generation:payload.expected_revision+1});break;
      case 'design_delete':designs.get(payload.id).deleted=true;designs.get(payload.id).revision++;break;
      case 'design_default':defaults.set(payload.character_id,{character_id:payload.character_id,design_id:payload.design_id,revision:payload.expected_revision+1,generation:payload.expected_revision+1});break;
      default:return fail(400,'未知插件写入动作');
    }
    revision++;
    const receipt={epoch:1,operation_id:payload.operation.id,request_digest:digest(payload),operation_kind:payload.action,at:1794373200,result:{kind:'plugin_changed',revision}};
    receipts.set(payload.operation.id,receipt);return ok(decorate({receipt,...extra}));
  }
  return {route,control(value){if(value.reset){reset();publication='current';readyMembers=['ny','jp','ca'].map(node=>({node,ready:true,supported_profile:7,active_profile:7,bili_protocol:5}));}if(value.publication)publication=value.publication;if(value.members)readyMembers=structuredClone(value.members);if(value.initialized!=null)initialized=value.initialized;if(value.installed===false)plugins.get(packageId).installed=false;if(value.asset_base)assetBase=value.asset_base;if(value.source_failure!=null)sourceFailure=value.source_failure;if(value.gallery_packs)galleryPacks=structuredClone(value.gallery_packs);if(value.gallery_revision!=null)galleryRevision=value.gallery_revision;},snapshot:()=>({initialized,revision,plugins:[...plugins.values()],artworks:[...artworks.values()],designs:[...designs.values()],defaults:[...defaults.values()],gallery_revision:galleryRevision})};
}
