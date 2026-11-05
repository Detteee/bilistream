import assert from 'node:assert/strict';
import test from 'node:test';
import { normalizeStickerGallery, normalizeStickerRules, stickerRuleSelection, stickerRuleChange,
  stickerRuleMove, stickerBrowseItems, stickerUploadTo, stickerGithubSource, stickerImageProblem,
  filterStickerCommunity, stickerUiState, STICKER_IDS, STICKER_ARCHIVE_BYTES } from '../src/js/notify-llm-sticker-view.js';

test('group rules distinguish inheritance from a deliberately empty selection',()=>{
  const rules=normalizeStickerRules({default_packs:['second','first','second'],groups:{1:['first'],2:[]}});
  assert.deepEqual(rules.default_packs,['second','first']);
  assert.deepEqual(stickerRuleSelection(rules,'2'),{inherit:false,ids:[]});
  assert.deepEqual(stickerRuleSelection(rules,'3'),{inherit:true,ids:['second','first']});
  assert.deepEqual(stickerRuleSelection(stickerRuleChange(rules,'2',[],true),'2'),{inherit:true,ids:['second','first']});
  assert.deepEqual(rules.groups[2],[],'editing a draft does not mutate the server baseline');
});
test('primary-pack order survives toggles and bounded reordering',()=>{
  const rules=stickerRuleChange(normalizeStickerRules(), 'default',['first','second','third']);
  assert.deepEqual(stickerRuleMove(rules.default_packs,'second',-1),['second','first','third']);
  assert.deepEqual(stickerRuleMove(rules.default_packs,'first',-1),rules.default_packs);
  assert.deepEqual(stickerRuleMove(rules.default_packs,'missing',1),rules.default_packs);
});
test('browsing and filtering never alter conversation usage rules',()=>{
  const gallery=normalizeStickerGallery({packs:[{id:'first',categories:{happy:{description:'喜悦'}}},{id:'second',categories:{happy:{description:'另一包'}}}],
    items:[{id:'a',file:'a.png',pack_id:'first',category:'happy',name:'开心',tags:['庆祝']},{id:'b',file:'b.png',pack_id:'second',category:'happy',name:'开心'}],rules:{default_packs:['second'],groups:{1:[]}}});
  assert.deepEqual(stickerBrowseItems(gallery,'first','happy','庆祝').map(item=>item.id),['a']);
  assert.deepEqual(stickerBrowseItems(gallery,'first','sad'),[]);
  assert.deepEqual(gallery.rules,{default_packs:['second'],groups:{1:[]}});
});
test('upload requests carry the chosen pack/category and encode names and tags',()=>{
  const url=new URL(stickerUploadTo('my-pack','happy','猫 & 人',['庆祝','开心']),'http://localhost');
  assert.equal(url.searchParams.get('pack_id'),'my-pack');assert.equal(url.searchParams.get('category'),'happy');
  assert.equal(url.searchParams.get('name'),'猫 & 人');assert.equal(url.searchParams.get('tags'),'庆祝,开心');
});
test('GitHub sources normalize public repo URLs and reject outside paths',()=>{
  assert.deepEqual(stickerGithubSource('https://github.com/owner/repo.git/','release/chat','packs/reactions'),{type:'github',repo:'owner/repo',ref:'release/chat',subpath:'packs/reactions'});
  assert.deepEqual(stickerGithubSource('owner/repo','main','packs/v1..2'),{type:'github',repo:'owner/repo',ref:'main',subpath:'packs/v1..2'});
  for(const repo of ['https://example.com/owner/repo','../repo','owner/repo/tree/main'])assert.throws(()=>stickerGithubSource(repo));
  for(const subpath of ['../other','packs/../other','packs/./other','packs//other','/absolute','packs\\other'])assert.throws(()=>stickerGithubSource('owner/repo','main',subpath));
});
test('image limits are checked before issuing an upload request',()=>{
  assert.equal(stickerImageProblem({name:'one.gif',type:'image/gif',size:8_246_539}),'');
  assert.equal(stickerImageProblem({name:'one.png',type:'image/png',size:8*1024*1024}),'');
  assert.match(stickerImageProblem({name:'one.png',type:'image/png',size:8*1024*1024+1}),/8 MiB/);
  assert.match(stickerImageProblem({name:'program.exe',type:'application/octet-stream',size:10}),/PNG/);
});
test('resource search finds names, authors and tags and handles an empty query',()=>{
  const packs=[{id:'a',name:'猫猫',description:'日常',maintainer:'Alice',tags:['happy']},{id:'b',name:'狗狗',description:'伤心',maintainer:'Bob'}];
  assert.deepEqual(filterStickerCommunity(packs,'ALICE').map(pack=>pack.id),['a']);
  assert.deepEqual(filterStickerCommunity(packs,'伤心').map(pack=>pack.id),['b']);
  assert.equal(filterStickerCommunity(packs,'').length,2);
});
test('each panel has its own browsing/draft state and malformed rules remain empty',()=>{
  const a={},b={};stickerUiState(a).selected.add('a');
  assert.equal(stickerUiState(b).selected.size,0);
  assert.deepEqual(normalizeStickerRules(null),{default_packs:[],groups:{}});
  assert.deepEqual(normalizeStickerRules({default_packs:[],groups:{0:['a'],bad:['a'],2:[]}}),{default_packs:[],groups:{2:[]}});
});

test('ZIP import keeps its manual size and request deadline bounds',async context=>{
  const prior={document:globalThis.document,fetch:globalThis.fetch};
  const timeouts=[],schedule=globalThis.setTimeout;
  context.mock.method(globalThis,'setTimeout',(callback,delay,...args)=>{timeouts.push(delay);return schedule(callback,delay,...args);});
  const nodes=new Map(Object.values(STICKER_IDS).map(id=>[id,{listeners:new Map(),textContent:'',hidden:false,addEventListener(event,fn){this.listeners.set(event,fn);},scrollIntoView(){}}]));
  const doc={getElementById:id=>nodes.get(id),querySelectorAll:()=>[],addEventListener(){}};
  globalThis.document=doc;
  const calls=[];
  globalThis.fetch=async(path,options)=>{
    calls.push({path,options});
    return Response.json({success:true,data:{installed:'synthetic-pack'}});
  };
  try {
    const {bindStickerManager}=await import('../src/js/notify-llm-sticker-forms.js');
    const state={busy:false};
    const manager=bindStickerManager({doc,state,getView:()=>({ready:true,stickerGallery:normalizeStickerGallery({})}),render(){},setBusy:value=>{state.busy=value;},reload:async()=>{}});
    manager.wire();
    const input=nodes.get(STICKER_IDS['import-file']),button=nodes.get(STICKER_IDS.import),error=nodes.get(STICKER_IDS.error);
    for(const size of [70_510_084,STICKER_ARCHIVE_BYTES]) {
      input.files=[{name:'community.zip',size}];
      button.listeners.get('click')();
      await new Promise(resolve=>setImmediate(resolve));
    }
    assert.equal(calls.length,2);
    assert.ok(calls.every(call=>call.path.endsWith('/stickers/import') && call.options.method==='POST'));
    assert.deepEqual(timeouts,[60000,60000]);
    input.files=[{name:'oversized.zip',size:STICKER_ARCHIVE_BYTES+1}];
    button.listeners.get('click')();
    assert.equal(calls.length,2);
    assert.match(error.textContent,/128 MiB/);
    const failed=[];
    globalThis.fetch=async(path,options)=>{
      failed.push({path,options});
      return Response.json({success:false},{status:401});
    };
    input.files=[{name:'retry.zip',size:70_510_084}];input.value='retry.zip';
    button.listeners.get('click')();
    await new Promise(resolve=>setImmediate(resolve));
    assert.equal(failed.length,1);
    assert.equal(input.value,'retry.zip','an expired session preserves the selected file for explicit retry');
    assert.match(error.textContent,/登录已失效.*确认状态/);
    await manager.handlers.stickerInstallCommunity('synthetic-pack');
    assert.equal(failed.length,2);
    nodes.get(STICKER_IDS['github-repo']).value='synthetic/pack';
    nodes.get(STICKER_IDS['github-ref']).value='main';
    nodes.get(STICKER_IDS['github-subpath']).value='.';
    nodes.get(STICKER_IDS['github-install']).listeners.get('click')();
    await new Promise(resolve=>setImmediate(resolve));
    assert.equal(failed.length,3);
    assert.ok(failed.every(call=>call.options.method==='POST'),'session expiry never opens a login retry for installs');
    assert.equal(nodes.get(STICKER_IDS['github-repo']).value,'synthetic/pack');
  } finally {globalThis.document=prior.document;globalThis.fetch=prior.fetch;}
});
