import test from 'node:test';
import assert from 'node:assert/strict';
import {controllerDocument,deferred} from './helpers/controller-dom.mjs';
import {createContentFixture} from '../mock/content-fixtures.mjs';

globalThis.document ??= {addEventListener(){}};
const {createContentState,contentQuery,contentRetention,contentAudience,contentTitle,contentExcerpt,sourceScope,entryPublishable,receiptMatches} = await import('../src/js/notify-content-state.js');
const {createContentManager} = await import('../src/js/notify-content.js');
const {publicationRequest,publicationZip,createKnowledgePublication} = await import('../src/js/notify-knowledge-publish.js');
const binding={writer:'ny',namespace:'a'.repeat(64)};
const shared_edit={version:1,writable:true,writer:'ny',binding};
const ok=data=>({success:true,data:{...data,shared_edit},shared_edit});
const entry={id:'le_one',revision:2,value:{kind:'knowledge',status:'observed',topic:'主题',text:'当前事实',context:'限定',audience:{kind:'global'},evidence_ids:['ls_one'],valid_from:null,expires_at:null},qualification:{usable:true,reason:'eligible',consumers:['reply_knowledge']}};

test('member content titles use a trusted display label while ordinary topics remain unchanged',()=>{
  const value={kind:'member_note',topic:'Bili观众'};
  assert.equal(contentTitle(value,'示例观众001'),'示例观众001');assert.equal(value.topic,'Bili观众');
  assert.equal(contentTitle(value,null),'成员备注');assert.equal(contentTitle(entry.value,'不适用'),'主题');
});

test('catalogue query sends only bounded typed server filters and preserves exact domain',()=>{
  const domain={kind:'qq_group',local_id:7,binding:'b'.repeat(64)};
  assert.deepEqual(contentQuery({q:'  主体 限定 ',kind:'episode',status:'usable',domain},'cursor'),{q:'主体 限定',kinds:['episode'],statuses:[],usable:true,domain,limit:25,cursor:'cursor'});
  assert.throws(()=>contentQuery({q:'字'.repeat(129)}));
  assert.throws(()=>contentQuery({q:'a b c d e f g h i'}));
  assert.equal(contentQuery({status:'all'}).statuses.length,6);
  assert.equal(contentQuery({status:'unusable'}).usable,false);
  assert.equal(contentQuery({status:'unusable'}).statuses.length,6);
});

test('current catalogue clears page selection but preserves original dirty draft and binding',()=>{
  const state=createContentState();state.receive({items:[entry],total:81,next_cursor:'next',operation_epoch:2},0,binding);
  const detail={entry,management_binding:{kind:'global'},operation_epoch:2,shared_edit};
  const draft=state.draft(detail);draft.dirty=true;draft.text='D'.repeat(65536);state.selected.add(entry.id);
  state.receive({items:[],total:81,next_cursor:null,operation_epoch:3},1,{writer:'jp',namespace:'b'.repeat(64)});
  assert.equal(state.selected.size,0);assert.equal(state.draft(detail),draft);assert.equal(draft.expected_revision,2);assert.equal(draft.epoch,2);assert.equal(draft.text.length,65536);
  assert.equal(state.draftCurrent(draft,{...detail,shared_edit:{...shared_edit,binding:state.binding}}),false);
});

test('publication eligibility and actual consumers do not promote candidate or community facts',()=>{
  assert.equal(entryPublishable(entry),true);
  assert.equal(entryPublishable({...entry,value:{...entry.value,audience:{kind:'community',domain:{kind:'bili_room',room_id:7}}}}),false);
  assert.equal(entryPublishable({...entry,qualification:{usable:false,reason:'candidate'}}),false);
  assert.match(contentRetention({...entry,value:{kind:'episode'}},14),/半衰期.*不是自动删除/);
  assert.match(contentRetention(entry),/没有按年龄或使用次数自动遗忘/);
  assert.equal(sourceScope({source_scope:{kind:'bili_room',room_id:7}}),'Bili 直播间 7');
  assert.equal(sourceScope({audience:{kind:'community',domain:{kind:'bili_room',room_id:7}}}),'');
  assert.equal(contentAudience({kind:'global'}),'相关公共话题');
});

test('receipts require exact operation identity and epoch',()=>{
  const key={epoch:2,id:'operation'};const receipt={epoch:2,operation_id:'operation',result:{kind:'entries'}};
  assert.equal(receiptMatches(receipt,key),true);
  assert.equal(receiptMatches({...receipt,epoch:3},key),false);
  assert.equal(receiptMatches({...receipt,operation_id:'other'},key),false);
});

test('publication keeps source and target revisions and never selects an ambiguous suggestion automatically',()=>{
  const draft={prepared:{operation_epoch:2,retirement_epoch:3,identity_digest:'d'.repeat(64),materials:[{entry:{id:'le_one',revision:2}}]},operation:{epoch:2,id:'op'},target:'existing',suggestion:null,texts:['- 事实\n  语境：限定'],title:'资料',filename:'资料.md'};
  assert.throws(()=>publicationRequest(draft),/明确选择/);
  draft.suggestion={document_id:'doc',document_revision:7,body_sha256:'b'.repeat(64),section:{start:10,end:88,sha256:'c'.repeat(64)}};
  const request=publicationRequest(draft);
  assert.deepEqual(request.target,{kind:'existing',id:'doc',revision:7,body_sha256:'b'.repeat(64)});
  assert.deepEqual(request.edits[0].entries,[{id:'le_one',revision:2}]);
  assert.equal(request.edits[0].section,draft.suggestion.section);
  assert.equal(request.operation,draft.operation);
  assert.throws(()=>publicationRequest({...draft,texts:['x'.repeat(4001)]}),/4000/);
});

test('ZIP download requires actual zip bytes and a bounded safe filename',()=>{
  const data={filename:'public.zip',content_type:'application/zip',base64:Buffer.from([0x50,0x4b,0x05,0x06]).toString('base64')};
  assert.equal(publicationZip(data).blob.size,4);
  assert.throws(()=>publicationZip({...data,filename:'../outside.zip'}));
  assert.throws(()=>publicationZip({...data,base64:Buffer.from('plain text').toString('base64')}));
});

test('saved publication route is explicit and keeps the exact authoritative heading occurrence',()=>{
  const material={entry:{id:'le_one',revision:2},subject_key:'yt:example',kind:'knowledge',predicate:'所属'};
  const draft={prepared:{operation_epoch:2,retirement_epoch:3,identity_digest:'d'.repeat(64),materials:[material,{...material,entry:{id:'le_two',revision:1}}]},operation:{epoch:2,id:'op'},target:'existing',
    suggestion:{document_id:'doc',document_revision:7,body_sha256:'b'.repeat(64),heading:'同名标题',occurrence:2,section:{start:10,end:88,sha256:'c'.repeat(64)}},texts:['- 事实','- 补充事实']};
  assert.deepEqual(publicationRequest(draft).routes,[]);
  draft.rememberTarget=true;
  assert.deepEqual(publicationRequest(draft).routes,[{subject_key:'yt:example',claim_kind:'knowledge',predicate:'所属',heading:{heading:'同名标题',occurrence:2,section_sha256:'c'.repeat(64)}}]);
  assert.deepEqual(publicationRequest({...draft,target:'new',title:'新资料',filename:'新资料.md'}).routes,[]);
  assert.throws(()=>publicationRequest({...draft,suggestion:{...draft.suggestion,occurrence:null}}),/定位不完整/);
});

function harness(customRead) {
  const doc=controllerDocument();
  for(const name of ['panel','query','scope','kind','status','list','empty','summary','message','prev','next','select-page','selected','delete','merge','publish','recover','end-wait','detail','browser','confirmation'])doc.node(`notify-content-${name}`);
  const fixture=createContentFixture();fixture.control({bulk:true});const calls=[];
  const read=async(operation,payload={})=>{calls.push({operation,payload});if(customRead)return customRead(operation,payload);const result=fixture.route(operation,payload);return ok(result[1].data);};
  const manager=createContentManager({doc,read,getView:()=>({shared_edit}),canWrite:()=>true});
  return {manager,doc,calls};
}

test('controller reads a server page and searches old content without loading all entries',async()=>{
  const {manager,calls}=harness();await manager.refresh();assert.equal(manager.state.items.length,25);assert.equal(manager.state.total,131);
  await manager.refresh(1);assert.equal(calls.at(-1).payload.cursor,'3:25');
  manager.state.filters.q='示例主题 120';await manager.refresh();assert.equal(manager.state.items.length,1);assert.equal(manager.state.items[0].id,'le_content_120');
});

test('typed character profiles open their exact dedicated detail and refuse generic management',async()=>{
  const profile={...entry,value:{...entry.value,kind:'character_profile',topic:'角色资料',text:JSON.stringify({id:'fixture.role.173',description:'固定身份边界'})}};
  const {manager,doc,calls}=harness(async action=>ok(action==='learning_lifecycle'?{active:true}:action==='learning_entry'
    ?{entry:profile,management_binding:{kind:'global'},operation_epoch:2,qualification:profile.qualification}
    :{items:[profile],total:1,operation_epoch:2}));
  const events=[];doc.dispatchEvent=event=>events.push(event);
  await manager.refresh();await manager.openEntry(profile.id);
  const host=doc.getElementById('notify-content-detail');
  assert.equal(contentExcerpt(profile.value),'固定身份边界');assert.ok(!host.textContent.includes('"id"'));
  assert.equal(entryPublishable(profile),false);
  assert.ok(!host.textContent.includes('删除当前内容'));assert.ok(!host.textContent.includes('保存当前修订'));
  const open=host.children.find(node=>node.tagName==='BUTTON'&&node.textContent==='打开此角色资料');await open.dispatch('click');
  assert.deepEqual(events.find(event=>event.type==='bilistream:open-character').detail,{id:'fixture.role.173'});
  const before=calls.length;await manager.prepareTargets('delete',[profile]);await manager.prepareTargets('merge',[profile,entry]);
  assert.equal(calls.length,before);assert.match(doc.getElementById('notify-content-message').textContent,/角色资料目录/);
});

test('late catalogue response cannot replace the latest filter and failed refresh retains readable content',async()=>{
  const held=deferred();let slow=false;let fail=false;
  const {manager}=harness(async(operation,payload)=>{if(operation==='learning_lifecycle')return ok({active:true});if(fail)throw new Error('offline');if(slow)return held.promise;return ok({items:[entry],total:1,operation_epoch:2,next_cursor:null});});
  await manager.refresh();slow=true;const older=manager.refresh();manager.state.readVersion++;slow=false;manager.state.filters.q='current';await manager.refresh();held.resolve(ok({items:[],total:0,operation_epoch:2}));await older;assert.equal(manager.state.items[0].id,'le_one');
  fail=true;await manager.refresh();assert.equal(manager.state.items[0].id,'le_one');assert.equal(manager.state.stale,true);assert.equal(manager.state.writable(true,binding),false);
});

function publicationHarness(read,write=async()=>ok({})) {
  const doc=controllerDocument();
  const originalCreate=doc.createElement;
  const descendants=node=>node.children.flatMap(child=>[child,...descendants(child)]);
  doc.createElement=tag=>{const node=originalCreate(tag);node.querySelectorAll=selector=>descendants(node).filter(child=>selector==='[data-publication-write]'?Object.hasOwn(child.dataset,'publicationWrite'):selector==='input, select, textarea, button'?['INPUT','SELECT','TEXTAREA','BUTTON'].includes(child.tagName):selector==='input, select, textarea'?['INPUT','SELECT','TEXTAREA'].includes(child.tagName):false);return node;};
  for(const name of ['panel','draft','preview','message','recover','end-wait','download','export']){const node=doc.node(`notify-publication-${name}`);if(name!=='panel')doc.nodes.get('notify-publication-panel').append(node);}
  doc.getElementById=id=>doc.nodes.get(id)||descendants(doc.nodes.get('notify-publication-panel')).find(node=>node.id===id)||null;
  const controller=createKnowledgePublication({doc,read,write,getView:()=>({shared_edit}),canWrite:()=>true,confirm:()=>true});
  return {doc,controller,find:text=>descendants(doc.nodes.get('notify-publication-panel')).find(node=>node.tagName==='BUTTON'&&node.textContent===text)};
}
const prepared=()=>({operation_epoch:1,retirement_epoch:1,identity_digest:'a'.repeat(64),model_called:false,materials:[{entry:{id:'le_one',revision:2},topic:'主题',text:'事实',context:'语境',draft:'- 事实\n  语境：语境',subject_key:'topic:主题'}],suggestions:['doc_a','doc_b'].map(document_id=>({document_id,document_revision:2,body_sha256:'b'.repeat(64),title:document_id,heading:'主题',section:{start:0,end:4,sha256:'c'.repeat(64)},reason:'heading_match'}))});

test('late failed target read cannot clear a newer accepted target',async()=>{
  const held=deferred();
  const {controller,doc}=publicationHarness(async(operation,payload)=>operation==='publication_prepare'?ok(prepared()):payload.id==='doc_a'?held.promise:ok({document:{id:'doc_b',revision:2},body:'B正文'}));
  await controller.prepare([{id:'le_one',revision:2}],binding);
  const select=doc.getElementById('notify-publication-target');select.value='existing:0';const first=select.dispatch('change');
  select.value='existing:1';await select.dispatch('change');held.reject(new Error('A offline'));await first;
  assert.equal(controller.draft.suggestion.document_id,'doc_b');assert.equal(controller.draft.targetBody,'B正文');
});

test('refreshing material locks its draft and cannot revive a discarded or replaced selection',async()=>{
  const held=deferred();let preparing=false;
  const {controller,doc,find}=publicationHarness(async operation=>operation==='publication_prepare'?ok(prepared()):preparing?held.promise:ok({entry}));
  await controller.prepare([{id:'le_one',revision:2}],binding);preparing=true;
  const refresh=find('重新核对材料，保留正文').dispatch('click');
  assert.equal(find('放弃资料草稿').disabled,true);
  assert.equal(doc.getElementById('notify-publication-text-0').disabled,true);
  await find('放弃资料草稿').dispatch('click');assert.ok(controller.draft);
  held.resolve(ok({entry}));await refresh;assert.ok(controller.draft);assert.equal(controller.draft.target,'');
});

test('publication commit locks only its captured draft until receipt arrives',async()=>{
  const held=deferred();let operation;
  const {controller,doc,find}=publicationHarness(async(action,payload)=>{
    if(action==='publication_prepare')return ok(prepared());
    operation=payload.operation;return ok({preview_digest:'a'.repeat(64),before:'',after:'- 事实',covered:0,model_called:false});
  },()=>held.promise);
  await controller.prepare([{id:'le_one',revision:2}],binding);
  const target=doc.getElementById('notify-publication-target');target.value='new';await target.dispatch('change');
  await find('核对保存差异').dispatch('click');const commit=find('创建资料文档').dispatch('click');
  const input=doc.getElementById('notify-publication-text-0');assert.equal(input.disabled,true);const original=controller.draft.texts[0];input.value='late typing';await input.dispatch('input');assert.equal(controller.draft.texts[0],original);
  held.resolve(ok({receipt:{epoch:operation.epoch,operation_id:operation.id,result:{kind:'publication',document_id:'doc',revision:1}}}));await commit;assert.equal(controller.draft,null);
});
