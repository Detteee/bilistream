import test from 'node:test';
import assert from 'node:assert/strict';
import { binding } from './notify-plugin-fixture.mjs';
import { createPluginFixture } from '../mock/plugin-fixtures.mjs';
import { createArtworkState, catalogueArtwork, savedArtwork, galleryImportTargets, artworkQuery, validateDesign, emptyCharacterDesign, pluginFromResponse, pluginOrigin, pluginPackageProblem, pluginUrl, imagePluginSettingsPatch } from '../src/js/notify-plugin-state.js';

test('安装包验证与外部链接只接受当前安全输入',()=>{
  assert.equal(pluginPackageProblem({name:'source.zip',size:3*1024*1024-4096}),'');
  assert.match(pluginPackageProblem({name:'source.zip',size:3*1024*1024-4095}),/不超过/);
  assert.match(pluginPackageProblem({name:'source.tar',size:100}),/ZIP/);
  assert.equal(pluginUrl('https://user@example.org/package.zip'),null);
  assert.equal(pluginUrl('ftp://example.org/package.zip'),null);
  assert.equal(pluginUrl('https://example.org/package.zip'),'https://example.org/package.zip');
});

test('图片设置一次校验规划线路和原始额度，错误输入不变成有效保存',()=>{
  const route={provider_id:'p1',model_id:'text'};
  const raw={provider_id:'p1',model_id:'image',per_group_hourly:' 7 ',planner_routes:[route]};
  assert.deepEqual(imagePluginSettingsPatch(raw),{...raw,per_group_hourly:7});
  for(const [changes,problem] of [
    [{per_group_hourly:'1.5'},/1–30/],
    [{planner_routes:[route,route]},/不能重复/],
    [{planner_routes:[{provider_id:'p1',model_id:''}]},/完整选择/],
    [{planner_routes:Array(9).fill(route)},/最多 8/],
  ])assert.throws(()=>imagePluginSettingsPatch({...raw,...changes}),problem);
  assert.equal(raw.per_group_hourly,' 7 ');
});

test('完整作品分页与目录更新保留跨页第4、第9、第26项及末页选择',()=>{
  const state=createArtworkState();state.source_id='source';state.plugin_id='pack';
  const rows=Array.from({length:80},(_,index)=>catalogueArtwork({id:`work-${index}`,title:`作品 ${index}`}));
  state.receive({items:rows.slice(0,25),total:80,catalogue_stamp:'one',next_cursor:'25'},0,binding);
  state.select(rows[3],true);state.select(rows[8],true);
  state.receive({items:rows.slice(25,50),total:80,catalogue_stamp:'one',next_cursor:'50'},1,binding);state.select(rows[25],true);
  state.receive({items:rows.slice(75),total:80,catalogue_stamp:'one',next_cursor:null},3,binding);state.select(rows[79],true);
  assert.deepEqual([...state.selected.values()].map(item=>item.work.id),['work-3','work-8','work-25','work-79']);
  assert.throws(()=>state.receive({items:[],total:0,catalogue_stamp:'two'},4,binding),/目录已更新/);
  assert.equal(state.selected.size,4);assert.equal(state.items.at(-1).id,'work-79');
  assert.equal(artworkQuery({...state,query:'末页星河猫娘'}).query,'末页星河猫娘');
});

test('已采用作品保留独立ID、源作品ID和完整UTF8外观原文',()=>{
  const work=savedArtwork({id:'adopted-one',work_id:'source-work',revision:5,name:'作品',roles:[]});
  assert.equal(work.id,'adopted-one');assert.equal(work.work_id,'source-work');assert.equal(work.revision,5);
  const design={...emptyCharacterDesign('gemini.cat'),id:'my-design',name:'星河版',description:'角色右眼粉红；角色左眼金色。\n三视图仅固定形象，按本次要求绘制单个角色。'};
  assert.equal(validateDesign(design).description,design.description);
  design.description='星'.repeat(2731);assert.throws(()=>validateDesign(design),/8192/);
  assert.equal(pluginOrigin(pluginFromResponse(createPluginFixture().snapshot().plugins[0])),'随程序提供');
});

test('作品目录和已保存作品分别解码，缺少目录版本时保留原页和选择',()=>{
  const state=createArtworkState();state.source_id='source';state.plugin_id='pack';
  const work={id:'work',title:'来源作品',character_ids:['gemini.cat'],work_digest:'digest'};
  state.receive({items:[work],total:1,catalogue_stamp:'current',next_cursor:null},0,binding);
  state.select(state.items[0],true);
  assert.throws(()=>state.receive({items:[work],total:1,stamp:'old-alias',next_cursor:null},0,binding),/缺少版本/);
  assert.equal(state.stamp,'current');assert.equal(state.selected.size,1);
  state.mode='selected';
  state.receive({items:[{id:'adopted',work_id:'work',name:'保存的作品',roles:[{character_id:'gemini.cat',variant:''}],revision:2,content_digest:'digest',original_source_url:'https://example.org/source'}],total:1,next:null},0,binding);
  assert.equal(state.items[0].id,'adopted');assert.equal(state.items[0].work_id,'work');assert.equal(state.items[0].title,'保存的作品');
  assert.deepEqual(state.items[0].character_ids,['gemini.cat']);assert.equal(state.items[0].work_digest,'digest');
  state.select({...state.items[0],plugin_id:null},true);
  assert.equal([...state.selected.values()].at(-1).plugin_id,'','detached saved artwork cannot inherit the plugin currently being browsed');
  assert.throws(()=>state.receive({items:[work],total:1,next:null},0,binding),/已保存作品响应不完整/);
  assert.equal(state.items[0].id,'adopted');assert.equal(state.selected.size,1);
});

test('图库目标只接受当前包分类与修订，缺失字段不被解释为成功空列表',()=>{
  const valid={revision:0,saving_node:'ny',packs:[{id:'local',name:'本地收藏',categories:{legacy:{description:'原分类'}}}]};
  assert.equal(galleryImportTargets(valid),valid);
  assert.deepEqual(galleryImportTargets({...valid,packs:[]}).packs,[]);
  for(const invalid of [{...valid,packs:null},{...valid,revision:null},{...valid,saving_node:''},{...valid,packs:[...valid.packs,...valid.packs]},{...valid,packs:[{id:'local',name:'包',categories:[]}]}])assert.throws(()=>galleryImportTargets(invalid),/响应不完整/);
});
