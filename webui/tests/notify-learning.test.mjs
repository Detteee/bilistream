import test from 'node:test';
import assert from 'node:assert/strict';
globalThis.document ??= { addEventListener() {} };
const { changeDiff, filterChanges, createReviewState, createLearningReview, audienceLabel, changeText, expressionSample, batchLine, batchUsageTarget, pendingCompleted, learningDiagnosticLine, LEARNING_STATUS } = await import('../src/js/notify-llm-learning.js');
const { normalizeLearning, learningProblem, llmPatch, llmPatchMatches, memoryRows } = await import('../src/js/notify-llm-view.js');
import { createBiliDraft, policyMode, memoryLinkLine, biliMemoryRows } from '../src/js/notify-bili-state.js';

function reviewHarness(read, write = async () => ({ success: true })) {
  const nodes=new Map();
  const created=[];
  class Element {
    constructor(tag){this.tagName=tag.toUpperCase();this.children=[];this.dataset={};this.listeners={};this.classList={toggle(){}};this.textContent='';this.value='';this.scrollTop=0;}
    append(...children){for(const child of children){if(child&&typeof child==='object')child.parentElement=this;this.children.push(child);}}
    replaceChildren(...children){this.children=[];this.append(...children);}
    setAttribute(key,value){this[key]=value;}
    addEventListener(name,handler){this.listeners[name]=handler;}
    querySelector(selector){return this.querySelectorAll(selector)[0] || null;}
    querySelectorAll(selector){return this.children.filter(child=>typeof child==='object').flatMap(child=>[(selector==='h4'&&child.tagName==='H4'||selector==='details'&&child.tagName==='DETAILS'||selector==='details[open]'&&child.tagName==='DETAILS'&&child.open||selector==='[data-learning-mutation]'&&child.dataset.learningMutation||selector==='[data-learning-access]'&&Object.hasOwn(child.dataset,'learningAccess')||selector==='[data-learning-resume]'&&Object.hasOwn(child.dataset,'learningResume'))?child:null,...child.querySelectorAll(selector)]).filter(Boolean);}
    focus(){doc.activeElement=this;}
    contains(other){return other===this||this.children.some(child=>child?.contains?.(other));}
  }
  const doc={activeElement:null,getElementById:id=>nodes.get(id)||created.find(item=>item.id===id),createElement:tag=>{const item=new Element(tag);created.push(item);return item;},querySelectorAll:()=>[],addEventListener(){},dispatchEvent(){}};
  for(const id of ['list','empty','summary','overview','batches','detail','message','kind','state','query','refresh','panel'])nodes.set(`notify-learning-${id}`,new Element('div'));
  const controller=createLearningReview({doc,read,write,canWrite:()=>true,confirm:()=>true});
  return {controller,doc,get:id=>nodes.get(`notify-learning-${id}`)};
}
const later=()=>{let resolve;const promise=new Promise(done=>{resolve=done;});return {promise,resolve};};
const change = (id='first',kind='knowledge') => ({id,kind,author:'learning',topic:id,predicate:'meaning',context:'context',status:'observed',at:1});
const detail = (id='first',kind='knowledge') => {
  const value={...change(id,kind),text:'原始内容',audience:{kind:'global'}};
  const current={id:`entry-${id}`,revision:1,value};
  return {change:{...change(id,kind),after:current,before:null},current,evidence:[],can_revert:true};
};
const binding={writer:'ny',namespace:'a'.repeat(64)};
const metadata={version:1,writable:true,writer:'ny',binding};
const ok = (data,shared_edit=metadata) => ({success:true,shared_edit,data:{...data,shared_edit}});

test('learning initial error, confirmed empty and filtered no-match use different states',async()=>{
  let payload=null;
  const env=reviewHarness(async()=>{if(!payload)throw new Error('offline');return ok(payload);});
  env.controller.wire();
  assert.match(env.get('empty').textContent,/尚未读取/);
  await env.controller.refresh();
  assert.match(env.get('empty').textContent,/读取失败/);
  assert.equal(env.controller.state.loaded,false);
  payload={changes:[],publication:'current'};
  await env.controller.refresh();
  assert.match(env.get('empty').textContent,/没有学习变化/);
  payload={changes:[change()]};
  await env.controller.refresh();env.controller.changeFilter('query','不会匹配');
  assert.match(env.get('empty').textContent,/没有匹配项/);
});

test('slow learning detail cannot return after filter, close, or a newer selection',async()=>{
  const pending=[];
  const env=reviewHarness(operation=>{if(operation==='learning_list')return Promise.resolve(ok({changes:[change(),change('second','style')]}));const wait=later();pending.push({operation,wait});return wait.promise;});
  await env.controller.refresh();
  const first=env.controller.open('first');
  env.controller.changeFilter('kind','style');
  pending[0].wait.resolve(ok(detail()));await first;
  assert.equal(env.controller.state.selected,null);assert.equal(env.controller.state.detail,null);assert.equal(env.get('detail').hidden,true);
  const closed=env.controller.open('second');env.controller.close();pending[1].wait.resolve(ok(detail('second','style')));await closed;
  assert.equal(env.controller.state.detail,null);
  env.controller.changeFilter('kind','');
  const older=env.controller.open('first');const newer=env.controller.open('second');
  pending[3].wait.resolve(ok(detail('second','style')));await newer;
  pending[2].wait.resolve(ok(detail()));await older;
  assert.equal(env.controller.state.selected,'second');assert.equal(env.controller.state.detail.change.id,'second');
});

test('refresh detail is guarded by selection while stale retained content cannot mutate',async()=>{
  let slow=false;let failed=false;const wait=later();
  const env=reviewHarness(async operation=>{if(failed)throw new Error('offline');if(operation==='learning_list')return ok({changes:[change()]});return slow?wait.promise:ok(detail());});
  await env.controller.refresh();await env.controller.open('first');
  const retained=env.controller.state.detail;
  failed=true;await env.controller.refresh();
  assert.equal(env.controller.state.detail,retained);assert.equal(env.controller.state.stale,true);assert.equal(env.controller.state.mutationAllowed(true),false);
  assert.match(env.get('summary').textContent,/上次读取.*内容陈旧/);
  failed=false;slow=true;
  const refresh=env.controller.refresh();await Promise.resolve();await Promise.resolve();
  env.controller.close();wait.resolve(ok(detail()));await refresh;
  assert.equal(env.controller.state.selected,null);assert.equal(env.controller.state.detail,null);
});

test('unchanged learning refresh keeps detail identity, scroll, and dirty revision',async()=>{
  const env=reviewHarness(async operation=>ok(operation==='learning_list'?{changes:[change()]}:detail()));
  await env.controller.refresh();await env.controller.open('first');
  const host=env.get('detail');const heading=host.children[0];host.scrollTop=91;
  const draft=env.controller.state.editDraft(detail().current);draft.text='保留编辑';draft.dirty=true;
  await env.controller.refresh();
  assert.equal(host.children[0],heading);assert.equal(host.scrollTop,91);
  assert.equal(env.controller.state.drafts.get('entry-first').text,'保留编辑');
  assert.equal(env.controller.state.drafts.get('entry-first').expected_revision,1);
});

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
  assert.match(batchLine({at:200,finished_at:201,usage_complete:true,usage:{model_attempts:1,processed:2,received:20,retained:20},results:[]}),/本次无新增/);
});

test('bounded runtime learning explanations remain separate from durable results and drafts',async()=>{
  const held={at:200,scope:'bili_room:370627',batch_id:'lb_shared',reason:'covered',count:2};
  assert.match(learningDiagnosticLine(held),/Bili 直播间 370627.*已有资料覆盖.*2/);
  assert.equal(learningDiagnosticLine({...held,reason:'arbitrary-prompt'}),null);
  assert.equal(learningDiagnosticLine({...held,count:-1}),null);
  let payload={changes:[],diagnostics_scope:'current_process',diagnostics:[held,{...held,reason:'comparison_limited',count:1}],batches:[{id:'lb_shared',at:200,finished_at:201,usage_complete:true,usage:{model_attempts:1,processed:2},results:[{status:'rejected',reason:'comparison_context_changed'}]}]};
  const env=reviewHarness(async()=>ok(payload));
  env.controller.state.drafts.set('old',{dirty:true,text:'未提交内容',expected_revision:7});
  await env.controller.refresh();
  const flatten=element=>[element.textContent,...element.children.map(flatten)].join(' ');
  const initial=flatten(env.get('batches'));
  assert.match(initial,/已保存的步骤结果：资料或授权已变化/);
  assert.match(initial,/来源节点 ny本次运行/);
  assert.match(initial,/本轮资料覆盖有限/);
  payload={...payload,diagnostics:[]};
  await env.controller.refresh();
  const restarted=flatten(env.get('batches'));
  assert.match(restarted,/本次原因未记录/);
  assert.match(restarted,/已保存的步骤结果：资料或授权已变化/);
  assert.ok(!restarted.includes('已有资料覆盖，省略重复提案'));
  assert.equal(env.controller.state.drafts.get('old').text,'未提交内容');
  assert.equal(env.controller.state.drafts.get('old').expected_revision,7);
  env.controller.state.receive({...payload,diagnostics_scope:'persistent',diagnostics:[held]});
  assert.deepEqual(env.controller.state.diagnostics,[]);
});

test('pending edits require the original target and exact saved content rather than an unrelated newer revision', () => {
  const body={expected_revision:2,text:'我的修订',context:'指定语境',status:'candidate'};
  const pending={id:'change_a',binding,request:{kind:'edit',body}};
  const detail={shared_edit:metadata,change:{id:'change_a'},current:{revision:3,value:{text:body.text,context:body.context,status:body.status}}};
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
  const usageEvents=events.filter(event=>event.type==='bilistream:open-ai-usage');
  assert.equal(usageEvents.length,2);
  assert.ok(usageEvents.every(event=>event.detail.batchId==='canonical_001'));
  assert.deepEqual(usageEvents[0].detail,usageEvents[1].detail);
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

test('equal numbered learning revisions from another writer retain and block the original dirty draft',async()=>{
  let active=metadata;const writes=[];
  const env=reviewHarness(async operation=>ok(operation==='learning_list'?{changes:[change()],publication:'current'}:detail(),active),
    async(...args)=>{writes.push(args);return ok({});});
  await env.controller.refresh();await env.controller.open('first');
  const draft=env.controller.state.editDraft(detail().current);
  draft.text='D'.repeat(65536);draft.dirty=true;
  active={version:1,writable:true,writer:'jp',binding:{writer:'jp',namespace:'b'.repeat(64)}};
  await env.controller.refresh();
  const save=env.get('detail').querySelectorAll('[data-learning-mutation]').find(button=>button.dataset.learningMutation==='edit');
  assert.equal(save.disabled,true);
  await save.listeners.click();
  assert.equal(writes.length,0);
  assert.equal(env.controller.state.drafts.get('entry-first'),draft);
  assert.equal(draft.text.length,65536);
  assert.deepEqual(draft.binding,binding);
  assert.equal(draft.expected_revision,1);
});

test('unknown learning write rereads the same namespace without an automatic second mutation',async()=>{
  const reads=[];const writes=[];
  const env=reviewHarness(async(operation,payload,bound)=>{reads.push({operation,payload,binding:bound});return ok(operation==='learning_list'?{changes:[change()],publication:'current'}:detail());},
    async(operation,payload,bound)=>{writes.push({operation,payload,binding:bound});throw Object.assign(new Error('unknown'),{status:503,body:{data:{outcome:'unknown'}}});});
  await env.controller.refresh();await env.controller.open('first');
  const review=env.get('detail').querySelectorAll('[data-learning-mutation]').find(button=>button.dataset.learningMutation==='review');
  await review.listeners.click();
  assert.equal(writes.length,1);assert.deepEqual(writes[0].binding,binding);
  assert.deepEqual(env.controller.state.pending.binding,binding);
  await env.controller.refresh();
  assert.equal(writes.length,1);
  assert.ok(reads.slice(-2).every(call=>call.binding.namespace===binding.namespace));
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

test('Bili memory includes sealed learned rows without borrowing an unproven identity name', () => {
  const memory={members:[{key:'qq-member',display_name:'同名',names:{aliases:[{value:'旧昵称'}]},facts:''},{key:'bili-member',display_name:'同名',facts:''}],
    learned:[{value:{kind:'member_note',text:'Bili 观众的备注',audience:{kind:'member',key:'bili-member',origin:{kind:'bili_room',room_id:77}},status:'observed'}},
      {value:{kind:'episode',text:'已删除的旧事件',status:'retracted'}},{value:{kind:'episode',text:'新事件',status:'candidate'}}]};
  assert.equal(biliMemoryRows(memory,'旧昵称').length,1);
  assert.equal(biliMemoryRows(memory,'同名').length,2);
  assert.equal(biliMemoryRows(memory,'已删除').length,0);
  assert.match(biliMemoryRows(memory,'Bili 观众')[0].text,/Bili 直播间 77/);
  assert.equal(biliMemoryRows(memory,'Bili 观众')[0].member,undefined);
  assert.equal(biliMemoryRows(memory,'Bili 观众')[0].title,'观众备注');
  assert.match(biliMemoryRows(memory,'新事件')[0].text,/待核对/);
});
