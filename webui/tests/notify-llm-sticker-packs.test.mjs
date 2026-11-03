import assert from 'node:assert/strict';
import test from 'node:test';
import { normalizeStickerGallery, normalizeStickerRules, stickerRuleSelection, stickerRuleChange,
  stickerRuleMove, stickerBrowseItems, stickerUploadTo, stickerGithubSource, stickerImageProblem,
  filterStickerCommunity, stickerUiState } from '../src/js/notify-llm-sticker-view.js';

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
  for(const repo of ['https://example.com/owner/repo','../repo','owner/repo/tree/main'])assert.throws(()=>stickerGithubSource(repo));
  for(const subpath of ['../other','/absolute','packs\\other'])assert.throws(()=>stickerGithubSource('owner/repo','main',subpath));
});
test('image limits are checked before issuing an upload request',()=>{
  assert.equal(stickerImageProblem({name:'one.png',type:'image/png',size:4*1024*1024}),'');
  assert.match(stickerImageProblem({name:'one.png',type:'image/png',size:4*1024*1024+1}),/4 MiB/);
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
