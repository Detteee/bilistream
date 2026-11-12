import test from 'node:test';
import assert from 'node:assert/strict';
globalThis.document ??= { addEventListener() {} };
const { changeDiff, filterChanges, createReviewState, createLearningReview, audienceLabel, changeText, expressionSample, batchView, batchLine, batchUsageTarget, batchDebugContext, agreedBatchDebugContext, learningDiagnosticLine, LEARNING_STATUS } = await import('../src/js/notify-llm-learning.js');
const { normalizeLearning, learningProblem, llmPatch, llmPatchMatches, memoryRows } = await import('../src/js/notify-llm-view.js');
import { createBiliDraft, policyMode, memoryLinkLine, biliMemoryRows } from '../src/js/notify-bili-state.js';
const {historyChange,learningGroups,learningRowView,learningStateLine} = await import('../src/js/notify-learning-view.js');
import {learningHistoryFixture} from '../mock/learning-history-fixture.mjs';
import { usageNavigationTarget } from '../src/js/analytics-loader.js';

function reviewHarness(read, write = async () => ({ success: true }), historyItems = null) {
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
  if(historyItems)for(const id of ['history-select','filter-summary','clear-preview'])nodes.set(`notify-learning-${id}`,new Element('div'));
  let overview;
  const managedRead=async(operation,...args)=>{
    if(operation==='learning_history')return ok({items:historyItems || (overview?.changes || []).map(row=>({change:detail(row.id,row.kind).change,digest:'a'.repeat(64)})),total:historyItems?.length || overview?.changes?.length || 0,next_sequence:null,history_stamp:'fixture',operation_epoch:1});
    const response=await read(operation,...args);if(operation==='learning_list')overview=response.data;return response;
  };
  const controller=createLearningReview({doc,read:managedRead,write,getView:()=>({shared_edit:metadata}),canWrite:()=>true,confirm:()=>true});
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

test('history groups only proven targets or projection processes and retains each exact change',()=>{
  const {items}=learningHistoryFixture();const changes=items.map(historyChange);const groups=learningGroups(changes);
  assert.equal(groups.length,5);assert.equal(groups.flatMap(group=>group.changes).length,7);
  assert.equal(groups.find(group=>group.kind==='projection').changes.length,3);
  assert.equal(groups.filter(group=>group.changes.some(change=>change.topic==='示例别名')).length,3);
  assert.equal(learningGroups(changes.map(change=>({...change,group_key:null}))).length,7);
  assert.equal(learningGroups(changes.map(change=>({...change,group_key:'same',group_kind:'unsupported'}))).length,7);
  const member=learningRowView(changes.find(change=>change.id==='lc_member_note'));
  assert.equal(member.title,'示例观众001');assert.match(member.preview,/周末/);assert.match(member.meta,/成员备注.*B站弹幕/);
  assert.match(learningStateLine(changes.find(change=>change.id==='lc_projection_pending')),/当时：待核对 → 当前：已撤销/);
  assert.equal(learningStateLine(changes.find(change=>change.id==='lc_projection_retired')),'当次：待核对 → 已撤销');
  assert.match(learningStateLine({...changes[0],current_target:null}),/当前状态未读取/);
  assert.match(learningStateLine({...changes[0],current_target:{exists:false}}),/当前对象已不存在/);
  assert.equal(filterChanges(changes,{query:'示例观众001'}).length,1);
  assert.equal(filterChanges(changes,{query:'周末看合作游戏'}).length,1);
});

test('group expansion keeps exact detail selection and selected history digests',async()=>{
  const {items,entries}=learningHistoryFixture();const reads=[];const writes=[];
  const env=reviewHarness(async(operation,payload)=>{reads.push({operation,payload});if(operation==='learning_list')return ok({changes:[],publication:'current'});const item=items.find(row=>row.change.id===payload.id);return ok({...item,current:entries.find(entry=>entry.id===item.change.target_id),evidence:[],can_revert:false});},async(operation,payload,bound)=>{writes.push({operation,payload,bound});return ok({receipt:{epoch:payload.operation.epoch,operation_id:payload.operation.id,result:{kind:'history_cleared',removed_count:1}}});},items);
  await env.controller.refresh();assert.equal(env.get('list').children.length,5);assert.match(env.get('filter-summary').textContent,/5 组 \/ 7 条变化/);
  const group=env.get('list').children.find(node=>node.tagName==='DETAILS');assert.equal(group.children[1].children.length,3);
  group.open=true;const child=group.children[1].children[1];const checkbox=child.children[0];checkbox.checked=true;checkbox.listeners.change();
  await child.children[1].listeners.click();assert.equal(env.controller.state.selected,'lc_projection_retired');
  assert.equal(reads.at(-1).payload.id,'lc_projection_retired');
  await env.controller.previewHistory(false);
  assert.match(env.get('clear-preview').children[1].textContent,/1 条/);
  assert.deepEqual([...env.controller.state.history.selected],['lc_projection_retired']);
  assert.equal(env.controller.state.history.items.find(item=>item.change.id==='lc_projection_retired').digest,items.find(item=>item.change.id==='lc_projection_retired').digest);
  assert.equal(group.open,true);
  await env.controller.clearHistory();
  assert.equal(writes.length,1);assert.equal(writes[0].operation,'learning_history_clear');
  assert.deepEqual(writes[0].payload.selection,{mode:'selected',changes:[{id:'lc_projection_retired',digest:items.find(item=>item.change.id==='lc_projection_retired').digest}]});
  assert.deepEqual(writes[0].bound,binding);
});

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

test('unchanged learning refresh keeps detail identity and scroll',async()=>{
  const env=reviewHarness(async operation=>ok(operation==='learning_list'?{changes:[change()]}:detail()));
  await env.controller.refresh();await env.controller.open('first');
  const host=env.get('detail');const heading=host.children[0];host.scrollTop=91;
  await env.controller.refresh();
  assert.equal(host.children[0],heading);assert.equal(host.scrollTop,91);
});

test('evidence cards keep observed and occurred dates distinct without fetching on expansion',async()=>{
  const evidence=[
    {label:'群内消息',observed_at:1700000000,occurred_at:null,excerpt:'原始群消息'},
    {label:'公开来源',observed_at:1700000100,occurred_at:1700000000,excerpt:'已取得的来源正文',query:'公开术语',provider:'fixture',page:true,url:'https://example.org/source'},
  ];
  const reads=[];const writes=[];
  const env=reviewHarness(async operation=>{reads.push(operation);return ok(operation==='learning_list'?{changes:[change()]}:{...detail(),evidence});},async(...args)=>{writes.push(args);return ok({});});
  await env.controller.refresh();await env.controller.open('first');
  const sources=env.get('detail').children.find(node=>node.tagName==='DETAILS'&&node.dataset.learningSection==='evidence');
  const timeline=sources.children[1];assert.equal(timeline.tagName,'OL');assert.equal(timeline.children.length,2);
  const [message,page]=timeline.children;assert.equal(message.tagName,'LI');
  assert.equal(message.children[0].textContent,'群内消息');
  const facts=message.children[1].children.map(row=>row.children.map(node=>node.textContent));
  assert.equal(facts[0][0],'收录时间');assert.notEqual(facts[0][1],'—');assert.deepEqual(facts[1],['发生时间','未记录']);
  assert.equal(message.children[2].textContent,'原始群消息');
  const pageFacts=Object.fromEntries(page.children[1].children.map(row=>row.children.map(node=>node.textContent)));
  assert.equal(pageFacts['检索词'],'公开术语');assert.equal(pageFacts['检索提供商'],'fixture');assert.equal(pageFacts['采用内容'],'页面正文');
  assert.notEqual(pageFacts['发生时间'],'未记录');assert.equal(page.children.at(-1).href,'https://example.org/source');
  const before=reads.length;sources.open=true;await env.controller.refresh();
  assert.equal(env.get('detail').children.find(node=>node.dataset.learningSection==='evidence'),sources);
  assert.equal(sources.open,true);assert.equal(reads.length,before+2,'only explicit refresh reads overview and selected detail');assert.equal(writes.length,0);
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

test('structured batches preserve zero, unknown, result counts and incomplete outcomes', () => {
  const batch={at:200,finished_at:300,usage_complete:true,usage:{received:20,retained:19,processed:0,lost:1,model_attempts:1,search_requests:0},results:[]};
  const view=batchView(batch);
  assert.equal(view.outcome,'整理未完成，没有有效结果');
  assert.equal(view.tone,'warn');
  assert.equal(view.complete,true);
  assert.deepEqual(view.groups[0].facts,[['已完成',0],['冲突',0],['作废',0]]);
  assert.deepEqual(view.groups[1].facts,[['收到',20],['保留',19],['处理',0],['丢失',1]]);
  assert.deepEqual(view.groups[2].facts,[['模型',1],['搜索',0],['读页','未知'],['缓存','未知']]);
  assert.equal(view.groups[2].unit,'次');
  const partial=batchView({...batch,usage_complete:false,results:[{status:'applied'},{status:'unchanged'},{status:'conflict'},{status:'rejected'}]});
  assert.deepEqual(partial.groups[0].facts,[['已完成',2],['冲突',1],['作废',1]]);
  assert.equal(partial.complete,false);
  assert.equal(partial.tone,'warn');
  assert.equal(batchView({...batch,usage:{processed:2}}).outcome,'本次无新增');
  assert.equal(batchView({at:200}).outcome,'处理中');
});

test('bounded runtime learning explanations remain separate from durable results and drafts',async()=>{
  const held={at:200,scope:'bili_room:370627',batch_id:'lb_shared',reason:'covered',count:2};
  assert.match(learningDiagnosticLine(held),/Bili 直播间 370627.*已有资料覆盖.*2/);
  assert.equal(learningDiagnosticLine({...held,reason:'arbitrary-prompt'}),null);
  assert.equal(learningDiagnosticLine({...held,count:-1}),null);
  let payload={changes:[],diagnostics_scope:'current_process',diagnostics:[held,{...held,reason:'comparison_limited',count:1}],batches:[{id:'lb_shared',at:200,finished_at:201,usage_complete:true,usage:{model_attempts:1,processed:2},results:[{status:'rejected',reason:'comparison_context_changed'}]}]};
  const env=reviewHarness(async()=>ok(payload));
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
  env.controller.state.receive({...payload,diagnostics_scope:'persistent',diagnostics:[held]});
  assert.deepEqual(env.controller.state.diagnostics,[]);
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
  assert.equal(old.to-old.from,730*86400);
  assert.equal(old.to,now+1);
  for(const patch of [{usage_batch_id:'x'.repeat(129)},{usage_batch_id:'batch&scope=local'},{usage_batch_id:'bad\n'},{at:null},{at:'200'},{at:-1},{at:now+1},{at:now-.5}])assert.equal(batchUsageTarget({...batch,...patch},now),null);
});

test('historical learning batch producer and receiver preserve canonical correlation through the 730-day boundary', () => {
  const now=1800000000;
  for(const days of [91,120,365,729,730,731]){
    const batch={id:`local_record_${days}`,usage_batch_id:'canonical_old_batch',at:now-days*86400,finished_at:now-days*86400+60};
    const target=batchUsageTarget(batch,now);
    assert.equal(target.from,Math.max(batch.at,now+1-730*86400));
    assert.equal(target.to,now+1);
    assert.deepEqual(usageNavigationTarget(target,now),{batch_id:batch.usage_batch_id,from:target.from,to:target.to,scope:'cluster'});
    assert.deepEqual(batchUsageTarget({...batch,id:`review_record_${days}`,finished_at:now-30},now),target);
    if(days<730)assert.equal(target.from,batch.at,'retained historical stages are no longer clipped to90days');
    else assert.equal(target.to-target.from,730*86400);
  }
});

test('read-only learning review can open canonical usage without writes', async () => {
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
  const review=createLearningReview({doc,canWrite:()=>false,write:()=>{throw new Error('navigation must not save');},read:async operation=>ok(operation==='learning_history'?{items:[],total:0,operation_epoch:1}:{batches:[{id:'local_record',usage_batch_id:'canonical_001',at:now-120*86400},{id:'review_record',usage_batch_id:'canonical_001',at:now-120*86400},{id:'legacy_record',usage_batch_id:null,at:now-100},{id:'expired_record',usage_batch_id:'canonical_expired',at:now-731*86400}]})});
  await review.refresh();
  const content=ids.get('notify-learning-batches').children;
  const rows=content[0].children;
  const descendants=element=>element.children.flatMap(child=>[child,...descendants(child)]);
  const buttons=descendants(content[0]).filter(child=>child.tagName==='button'&&child.dataset.learningUsage);
  assert.equal(buttons.length,3);
  assert.equal(buttons[0].disabled,undefined);
  buttons[0].click();buttons[1].click();
  const usageEvents=events.filter(event=>event.type==='bilistream:open-ai-usage');
  assert.equal(usageEvents.length,2);
  assert.ok(usageEvents.every(event=>event.detail.batchId==='canonical_001'));
  assert.deepEqual(usageEvents[0].detail,usageEvents[1].detail);
  assert.equal(usageEvents[0].detail.from,now-120*86400);
  assert.equal(usageNavigationTarget(usageEvents[0].detail,now+1).batch_id,'canonical_001');
  assert.equal(descendants(rows[2]).some(child=>child.tagName==='button'),false);
  assert.ok(rows[3].children.some(child=>/仅查看最近 730 天/.test(child.textContent)));
  assert.match(content[1].textContent,/多个入口不会重复计数/);
});

test('zero-result batches and explicitly correlated changes offer a lazy debug disclosure without guessing IDs',async()=>{
  const calls=[];
  const env=reviewHarness(async(operation,payload)=>{
    calls.push({operation,payload});
    if(operation==='learning_list')return ok({changes:[change()],batches:[{id:'local',usage_batch_id:'canonical_debug',at:1,usage_complete:true,usage:{model_attempts:1,processed:1},results:[]},{id:'legacy',usage_batch_id:null,at:1,results:[]}]});
    if(operation==='learning_detail')return ok({...detail(),debug_batch_id:'canonical_debug'});
    return ok({id:payload.id,availability:'not_recorded',server_node:'ny'});
  });
  await env.controller.refresh();
  const rows=env.get('batches').children[0].children;
  const input=rows[0].children.find(node=>node.dataset.learningDebug==='canonical_debug');
  assert.ok(input);assert.equal(rows[1].children.some(node=>node.dataset.learningDebug),false);
  assert.equal(calls.some(call=>call.operation==='learning_debug'),false);
  await env.controller.open('first');
  assert.ok(env.get('detail').children.some(node=>node.dataset.learningDebug==='canonical_debug'));
  assert.equal(calls.some(call=>call.operation==='learning_debug'),false);
  input.open=true;await input.listeners.toggle();
  assert.deepEqual(calls.at(-1),{operation:'learning_debug',payload:{id:'canonical_debug'}});
  await env.controller.refresh();
  const refreshed=env.get('batches').children[0].children[0].children.find(node=>node.dataset.learningDebug);
  assert.equal(refreshed,input);assert.equal(refreshed.open,true);
});

test('history delegates current editing to the shared Entry reader',async()=>{
  let active=metadata;const writes=[];
  const env=reviewHarness(async operation=>ok(operation==='learning_list'?{changes:[change()],publication:'current'}:detail(),active),
    async(...args)=>{writes.push(args);return ok({});});
  await env.controller.refresh();await env.controller.open('first');
  active={version:1,writable:true,writer:'jp',binding:{writer:'jp',namespace:'b'.repeat(64)}};
  await env.controller.refresh();
  const save=env.get('detail').querySelectorAll('[data-learning-mutation]').find(button=>button.dataset.learningMutation==='edit');
  assert.equal(save,undefined,'history delegates current editing to the shared Entry reader');
  assert.equal(writes.length,0);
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

test('Bili learned-only member headers use the server display sidecar without rewriting old topic',()=>{
  const entry={id:'learned-member',member_display:'示例观众001',value:{kind:'member_note',topic:'member-tag',text:'喜欢周末观看',status:'observed',audience:{kind:'member',origin:{kind:'bili_room',room_id:77},key:'opaque'}}};
  const rows=biliMemoryRows({learned:[entry]});
  assert.equal(rows[0].title,'示例观众001');assert.equal(entry.value.topic,'member-tag');
  assert.equal(biliMemoryRows({learned:[{...entry,member_display:null} ]})[0].title,'观众备注');
});


test('batch debug context joins by usage_batch_id and drops absent or conflicting rows', () => {
  const usage={received:20,retained:18,processed:0,lost:0,model_attempts:1,search_requests:0,page_requests:0,cache_hits:0};
  const results=[{status:'applied',reason:'should-not-appear',text:'body hidden'}];
  const local={id:'local_record',usage_batch_id:'canonical_001',finished_at:300,usage_complete:true,usage,results};
  const snapshot=batchDebugContext(local);
  assert.equal(snapshot.usage_batch_id,'canonical_001');
  assert.equal(snapshot.finished_at,300);
  assert.equal(snapshot.usage_complete,true);
  assert.equal(snapshot.usage.processed,0);
  assert.deepEqual(snapshot.results,{total:1,applied:1,unchanged:0,conflict:0,rejected:0});
  assert.equal(JSON.stringify(snapshot).includes('body hidden'),false);
  assert.equal(JSON.stringify(snapshot).includes('should-not-appear'),false);
  assert.equal(batchDebugContext({id:'legacy',usage_batch_id:null,finished_at:300}),null);
  const review={id:'review_record',usage_batch_id:'canonical_001',finished_at:300,usage_complete:true,usage,results};
  assert.deepEqual(agreedBatchDebugContext([local,review],'canonical_001'),snapshot);
  assert.equal(agreedBatchDebugContext([local,{...review,finished_at:301}],'canonical_001'),null);
  assert.equal(agreedBatchDebugContext([local,{...review,usage:{...usage,processed:1}}],'canonical_001'),null);
  assert.equal(agreedBatchDebugContext([local,{...review,results:undefined}],'canonical_001'),null);
  assert.equal(agreedBatchDebugContext([local],'missing_id'),null);
  assert.equal(agreedBatchDebugContext([],'canonical_001'),null);
});

test('list and detail debug disclosures use agreed same-id completion and ignore conflicting rows',async()=>{
  const usage={received:20,retained:18,processed:0,model_attempts:1};
  const agreeing=[
    {id:'local',usage_batch_id:'canonical_debug',at:1,finished_at:20,usage_complete:true,usage,results:[]},
    {id:'review',usage_batch_id:'canonical_debug',at:1,finished_at:20,usage_complete:true,usage,results:[]},
  ];
  const conflicting=[agreeing[0],{...agreeing[1],finished_at:21}];
  let batches=agreeing;
  const env=reviewHarness(async(operation,payload)=>{
    if(operation==='learning_list')return ok({changes:[change()],batches});
    if(operation==='learning_detail')return ok({...detail(),debug_batch_id:'canonical_debug'});
    if(operation==='learning_debug')return ok({id:payload.id,availability:'available',execution_node:'ny',server_node:'ny',revision:1,expires_at:Math.floor(Date.now()/1000)+86400,outcome:'extracting',counts:{received:20,retained:18,selected:3},rows:[]});
    return ok({});
  });
  const flatten=element=>[element==null?'':String(element.textContent ?? ''),...(element?.children || []).map(flatten)].join(' ');
  await env.controller.refresh();
  const listInput=env.get('batches').children[0].children[0].children.find(node=>node.dataset.learningDebug==='canonical_debug');
  listInput.open=true;await listInput.listeners.toggle();
  assert.match(flatten(listInput),/批次已完成，但诊断记录不完整/);
  assert.match(flatten(listInput),/处理\s*0/);
  await env.controller.open('first');
  const detailInput=env.get('detail').children.find(node=>node.dataset.learningDebug==='canonical_debug');
  detailInput.open=true;await detailInput.listeners.toggle();
  assert.match(flatten(detailInput),/批次已完成，但诊断记录不完整/);
  batches=conflicting;
  await env.controller.refresh();
  const conflictDetail=env.get('detail').children.find(node=>node.dataset.learningDebug==='canonical_debug');
  if(!conflictDetail.open){conflictDetail.open=true;await conflictDetail.listeners.toggle();}
  assert.match(flatten(conflictDetail),/提取中/);
  assert.doesNotMatch(flatten(conflictDetail),/批次已完成，但诊断记录不完整/);
  const conflictList=env.get('batches').children[0].children[0].children.find(node=>node.dataset.learningDebug==='canonical_debug');
  if(!conflictList.open){conflictList.open=true;await conflictList.listeners.toggle();}
  assert.match(flatten(conflictList),/批次已完成，但诊断记录不完整/,'list row still uses its explicit snapshot');
});
