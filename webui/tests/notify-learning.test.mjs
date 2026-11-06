import test from 'node:test';
import assert from 'node:assert/strict';
globalThis.document ??= { addEventListener() {} };
const { changeDiff, filterChanges, createReviewState, createLearningReview, audienceLabel, changeText, expressionSample, batchLine, batchUsageTarget, pendingCompleted, LEARNING_STATUS } = await import('../src/js/notify-llm-learning.js');
const { normalizeLearning, learningProblem, llmPatch, llmPatchMatches, memoryRows } = await import('../src/js/notify-llm-view.js');
import { createBiliDraft, policyMode, memoryLinkLine, biliMemoryRows } from '../src/js/notify-bili-state.js';

test('diff keeps context and shows exact removed and added lines independently', () => {
  assert.deepEqual(changeDiff('主题\n45\n结束','主题\n50\n结束'),[
    {kind:'same',text:'主题'},{kind:'removed',text:'45'},{kind:'added',text:'50'},{kind:'same',text:'结束'},
  ]);
  assert.deepEqual(changeDiff('<img onerror=bad>','safe').map(row=>row.text),['<img onerror=bad>','safe']);
});

test('expression samples preserve exact human lines and display only their scoped conversation',()=>{
  const value={kind:'style',predicate:'expression_sample',topic:'回应方式',text:JSON.stringify({cue:'<img onerror=bad>今天好累',response:'先歇一会儿吧'}),context:'当人说累时',audience:{kind:'conversation',origin:{kind:'qq_group',local_id:7,binding:'private-binding'}},status:'candidate'};
  assert.deepEqual(expressionSample(value),{cue:'<img onerror=bad>今天好累',response:'先歇一会儿吧'});
  assert.equal(expressionSample({...value,text:'broken'}),null);
  assert.equal(expressionSample({...value,text:'{"cue":"", "response":"ok"}'}),null);
  assert.equal(expressionSample({...value,text:'{"cue":"cue", "response":"ok","system":"override"}'}),null);
  const text=changeText({value});
  assert.match(text,/用途：表达样本/);assert.match(text,/场景：<img onerror=bad>今天好累\n回应：先歇一会儿吧/);
  assert.match(text,/仅 QQ 群 7 的互动/);assert.ok(!text.includes('private-binding'));assert.ok(!text.includes('"cue"'));
  assert.equal(audienceLabel({kind:'conversation',origin:{kind:'bili_room',room_id:9}}),'仅 Bili 直播间 9 的互动');
});

test('reading state and adopted state remain independent through filtering and publication', () => {
  const changes=[{id:'1',kind:'knowledge',status:'observed',reviewed_at:null,topic:'APEX'},
    {id:'2',kind:'style',status:'candidate',reviewed_at:10,topic:'句长'}];
  assert.equal(filterChanges(changes,{state:'unread'})[0].id,'1');
  assert.equal(filterChanges(changes,{state:'candidate'})[0].id,'2');
  assert.deepEqual(filterChanges(changes,{kind:'style',query:'APEX'}),[]);
  const state=createReviewState();state.receive({changes,publication:'pending'});
  assert.equal(state.changes[0].status,'observed');assert.equal(state.publication,'pending');
  state.markPending('1','same-operation');assert.equal(state.mutationAllowed(true),false);
  state.receive({changes,publication:'current'});assert.equal(state.mutationAllowed(true),false,'readback alone cannot replay uncertain operation');
});

test('candidate state uses the API enum and batch outcomes retain partial failures and unknown usage', () => {
  assert.deepEqual(Object.keys(LEARNING_STATUS).sort(),['candidate','disabled','observed','public_source','retracted','user_confirmed']);
  const line=batchLine({at:200,finished_at:300,usage:{model_attempts:3},draft:{usage:{model_attempts:1}},results:[{status:'applied'},{status:'conflict'},{status:'rejected'}]});
  assert.match(line,/已完成 1 \/ 冲突 1 \/ 作废 1/);
  assert.match(line,/模型 3 次/);
  assert.match(line,/收到 未知/);
  assert.match(line,/用量尚未完成核对/);
  assert.match(batchLine({at:200,finished_at:201,usage_complete:true,usage:{model_attempts:1,processed:0,received:20,retained:20},results:[]}),/整理未完成，没有有效结果/);
});

test('pending edits require the original target and exact saved content rather than an unrelated newer revision', () => {
  const body={expected_revision:2,text:'我的修订',context:'指定语境',status:'candidate'};
  const pending={id:'change_a',request:{kind:'edit',body}};
  const detail={change:{id:'change_a'},current:{revision:3,value:{text:body.text,context:body.context,status:body.status}}};
  assert.equal(pendingCompleted(pending,detail,[]),true);
  assert.equal(pendingCompleted(pending,{...detail,change:{id:'change_b'}},[]),false);
  assert.equal(pendingCompleted(pending,{...detail,current:{...detail.current,revision:4}},[]),false);
  assert.equal(pendingCompleted(pending,{...detail,current:{revision:3,value:{...detail.current.value,text:'其他管理员的修订'}}},[]),false);
  assert.equal(pendingCompleted(pending,{...detail,current:null},[]),false);
});

test('learning usage links use persisted canonical identity and include later public review', () => {
  const now=1800000000;
  const local={id:'local_record',usage_batch_id:'canonical_001',at:now-3600,finished_at:now-3000};
  const review={...local,id:'review_record',finished_at:now-30};
  assert.deepEqual(batchUsageTarget(local,now),{batchId:'canonical_001',from:now-3600,to:now+1,scope:'cluster'});
  assert.deepEqual(batchUsageTarget(review,now),batchUsageTarget(local,now));
  assert.ok(batchUsageTarget(local,now).to>review.finished_at);
  assert.equal(batchUsageTarget({...local,usage_batch_id:null},now),null);
  assert.equal(batchUsageTarget({id:'legacy_batch',at:now-100},now),null);
});

test('learning usage links bound old ranges and reject malformed IDs or timestamps', () => {
  const now=1800000000;
  const batch={id:'record',usage_batch_id:`lb_${'a'.repeat(64)}`,at:now-100};
  const old=batchUsageTarget({...batch,at:1},now);
  assert.equal(old.to-old.from,90*86400);
  assert.equal(old.to,now+1);
  for(const patch of [{usage_batch_id:'x'.repeat(129)},{usage_batch_id:'batch&scope=local'},{usage_batch_id:'bad\n'},{at:null},{at:'200'},{at:-1},{at:now+1},{at:now-.5}])assert.equal(batchUsageTarget({...batch,...patch},now),null);
});

test('read-only learning review can open canonical usage without writes or losing drafts', async () => {
  class Element {
    constructor(tag){this.tagName=tag;this.children=[];this.dataset={};this.listeners={};this.classList={toggle(){}};this.textContent='';}
    append(...children){this.children.push(...children);}
    replaceChildren(...children){this.children=children;}
    setAttribute(){}
    addEventListener(name,handler){this.listeners[name]=handler;}
    click(){this.listeners.click?.();}
  }
  const ids=new Map(['list','empty','summary','overview','batches','detail','message'].map(id=>[`notify-learning-${id}`,new Element('div')]));
  const events=[];
  const doc={getElementById:id=>ids.get(id),createElement:tag=>new Element(tag),dispatchEvent:event=>events.push(event)};
  const now=Math.floor(Date.now()/1000);
  const review=createLearningReview({doc,canWrite:()=>false,write:()=>{throw new Error('navigation must not save');},read:async()=>({success:true,data:{batches:[{id:'local_record',usage_batch_id:'canonical_001',at:now-100},{id:'review_record',usage_batch_id:'canonical_001',at:now-100},{id:'legacy_record',usage_batch_id:null,at:now-100}]}})});
  review.state.drafts.set('entry',{text:'未保存草稿',dirty:true,expected_revision:3});
  await review.refresh();
  const rows=ids.get('notify-learning-batches').children;
  const buttons=rows.flatMap(row=>row.children).filter(child=>child.tagName==='button');
  assert.equal(buttons.length,2);
  assert.equal(buttons[0].disabled,undefined);
  buttons[0].click();buttons[1].click();
  assert.ok(events.every(event=>event.type==='bilistream:open-ai-usage'&&event.detail.batchId==='canonical_001'));
  assert.deepEqual(events[0].detail,events[1].detail);
  assert.equal(review.state.drafts.get('entry').text,'未保存草稿');
  assert.equal(rows[2].children.some(child=>child.tagName==='button'),false);
  assert.match(rows[3].textContent,/多个入口不会重复计数/);
});

test('dirty review text keeps its original CAS through refresh and unrelated changes', () => {
  const state=createReviewState();
  const original={id:'entry',revision:2,value:{text:'原内容',context:'原范围',status:'observed'}};
  const draft=state.editDraft(original);draft.text='未保存修订';draft.dirty=true;
  const refreshed={...original,revision:3,value:{...original.value,text:'其他管理员的编辑'}};
  state.receive({changes:[],publication:'current'});
  state.editDraft({id:'another',revision:7,value:original.value});
  assert.equal(state.editDraft(refreshed).text,'未保存修订');
  assert.equal(state.editDraft(refreshed).expected_revision,2);
  state.drafts.delete(original.id);
  assert.equal(state.editDraft(refreshed).text,'其他管理员的编辑');
  assert.equal(state.editDraft(refreshed).expected_revision,3);
});

test('learning settings validate public topics and round trip in existing config patch', () => {
  const learning=normalizeLearning({public_topics:['APEX','胡桃のあ'],search_enabled:true});
  assert.equal(learningProblem(learning),'');
  for(const public_topics of [['APEX','APEX'],['https://example.com'],['x\nsecret'],['字'.repeat(65)]])assert.notEqual(learningProblem({...learning,public_topics}),'');
  const patch=llmPatch({enabled:true,groupModes:{1:'learn'},learning});
  assert.equal(llmPatchMatches(patch,structuredClone(patch)),true);
  assert.equal(llmPatchMatches(patch,{...patch,group_modes:{1:'participate'}}),false);
});

test('Bili mode and stable memory link survive dirty polls and explicit CAS rebases', () => {
  const draft=createBiliDraft();
  const policy={enabled:true,mode:'participate',memory_link:null,talk:50,task_limit:null,judge_limit:60};
  draft.receive({policy,policy_revision:3});
  const link={room_id:77,group_local_id:1,group_binding:'a'.repeat(64)};
  draft.edit({enabled:false,mode:'learn',memory_link:link});
  draft.receive({policy:{...policy,talk:80},policy_revision:4});
  assert.equal(draft.payload().expected_revision,3);
  assert.equal(policyMode(draft.value),'learn');
  assert.deepEqual(draft.payload().policy.memory_link,link);
  draft.markConflict();assert.throws(()=>draft.payload());
  draft.rebase({policy,policy_revision:4});assert.equal(draft.payload().expected_revision,4);
  assert.deepEqual(draft.payload().policy.memory_link,link);
  assert.match(memoryLinkLine({policy,memory_link:{candidates:[]}},link),/→ 群 1/);
});

test('member names are searchable with aliases and duplicate names remain separate keys', () => {
  const members=[{local_id:1,key:'aaaaaaaa',display_name:'小明',facts:'',names:{aliases:[{value:'旧名'}]}},
    {local_id:1,key:'bbbbbbbb',display_name:'小明',facts:''}];
  assert.equal(memoryRows([],members,{query:'旧名'}).length,1);
  assert.equal(memoryRows([],members,{query:'小明'}).length,2);
  assert.notEqual(memoryRows([],members)[0].key,memoryRows([],members)[1].key);
});

test('diff describes actual audience and status without embedding provenance identities', () => {
  const audience={kind:'community',domain:{kind:'qq_group',local_id:4,binding:'opaque'}};
  assert.equal(audienceLabel(audience),'群 4 社区');
  const text=changeText({value:{topic:'术语',predicate:'解释',audience,status:'observed',context:'游戏',text:'内容',valid_from:null,expires_at:null}});
  assert.match(text,/有来源的观察/);assert.ok(!text.includes('opaque'));
});

test('Bili memory includes sealed learned rows and searches platform aliases without merging names', () => {
  const memory={members:[{key:'qq-member',display_name:'同名',names:{aliases:[{value:'旧昵称'}]},facts:''},{key:'bili-member',display_name:'同名',facts:''}],
    learned:[{value:{kind:'member_note',text:'Bili 观众的备注',audience:{kind:'member',key:'bili-member',origin:{kind:'bili_room',room_id:77}},status:'observed'}},
      {value:{kind:'episode',text:'已删除的旧事件',status:'retracted'}},{value:{kind:'episode',text:'新事件',status:'candidate'}}]};
  assert.equal(biliMemoryRows(memory,'旧昵称').length,1);
  assert.equal(biliMemoryRows(memory,'同名').length,3);
  assert.equal(biliMemoryRows(memory,'已删除').length,0);
  assert.match(biliMemoryRows(memory,'Bili 观众')[0].text,/Bili 直播间 77/);
  assert.match(biliMemoryRows(memory,'新事件')[0].text,/待核对/);
});
