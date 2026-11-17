import test from 'node:test';
import assert from 'node:assert/strict';
import {controllerDocument,deferred} from './helpers/controller-dom.mjs';

globalThis.document ??= {addEventListener(){}};
const {contentAudience,receiptMatches} = await import('../src/js/notify-assistant-common.js');
const {publicationRequest,publicationZip,createKnowledgePublication} = await import('../src/js/notify-knowledge-publish.js');
const binding={writer:'ny',namespace:'a'.repeat(64)};
const shared_edit={version:1,writable:true,writer:'ny',binding};
const ok=data=>({success:true,data:{...data,shared_edit},shared_edit});
const entry={id:'le_one',revision:2,value:{kind:'knowledge',status:'observed',topic:'主题',text:'当前事实',context:'限定',audience:{kind:'global'},evidence_ids:['ls_one'],valid_from:null,expires_at:null},qualification:{usable:true,reason:'eligible',consumers:['reply_knowledge']}};

test('receipts require exact operation identity and epoch',()=>{
  const key={epoch:2,id:'operation'};const receipt={epoch:2,operation_id:'operation',result:{kind:'entries'}};
  assert.equal(receiptMatches(receipt,key),true);
  assert.equal(receiptMatches({...receipt,epoch:3},key),false);
  assert.equal(receiptMatches({...receipt,operation_id:'other'},key),false);
});

test('publication keeps source and target revisions and never selects an ambiguous suggestion automatically',()=>{
  const draft={prepared:{operation_epoch:2,identity_digest:'d'.repeat(64),materials:[{entry:{id:'le_one',revision:2}}]},operation:{epoch:2,id:'op'},target:'existing',suggestion:null,texts:['- 事实\n  语境：限定'],title:'资料',filename:'资料.md'};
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
  const material={entry:{id:'le_one',revision:2},subject_key:'yt:example',kind:'fact',predicate:'fact'};
  const draft={prepared:{operation_epoch:2,identity_digest:'d'.repeat(64),materials:[material,{...material,entry:{id:'le_two',revision:1}}]},operation:{epoch:2,id:'op'},target:'existing',
    suggestion:{document_id:'doc',document_revision:7,body_sha256:'b'.repeat(64),heading:'同名标题',occurrence:2,section:{start:10,end:88,sha256:'c'.repeat(64)}},texts:['- 事实','- 补充事实']};
  assert.deepEqual(publicationRequest(draft).routes,[]);
  draft.rememberTarget=true;
  assert.deepEqual(publicationRequest(draft).routes,[{subject_key:'yt:example',claim_kind:'fact',predicate:'fact',heading:{heading:'同名标题',occurrence:2,section_sha256:'c'.repeat(64)}}]);
  assert.deepEqual(publicationRequest({...draft,target:'new',title:'新资料',filename:'新资料.md'}).routes,[]);
  assert.throws(()=>publicationRequest({...draft,suggestion:{...draft.suggestion,occurrence:null}}),/定位不完整/);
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
const prepared=()=>({operation_epoch:1,identity_digest:'a'.repeat(64),model_called:false,materials:[{entry:{id:'le_one',revision:2},topic:'主题',text:'事实',context:'语境',draft:'- 事实\n  语境：语境',subject_key:'topic:主题'}],suggestions:['doc_a','doc_b'].map(document_id=>({document_id,document_revision:2,body_sha256:'b'.repeat(64),title:document_id,heading:'主题',section:{start:0,end:4,sha256:'c'.repeat(64)},reason:'heading_match'}))});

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
  const {controller,doc,find}=publicationHarness(async operation=>operation==='publication_prepare'?ok(prepared()):preparing?held.promise:ok({item:entry}));
  await controller.prepare([{id:'le_one',revision:2}],binding);preparing=true;
  const refresh=find('重新核对材料，保留正文').dispatch('click');
  assert.equal(find('放弃资料草稿').disabled,true);
  assert.equal(doc.getElementById('notify-publication-text-0').disabled,true);
  await find('放弃资料草稿').dispatch('click');assert.ok(controller.draft);
  held.resolve(ok({item:entry}));await refresh;assert.ok(controller.draft);assert.equal(controller.draft.target,'');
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
  held.resolve(ok({receipt:{epoch:operation.epoch,operation_id:operation.id,operation_kind:'knowledge_publication',result:{kind:'publication',document_id:'doc',revision:1}}}));await commit;assert.equal(controller.draft,null);
});
