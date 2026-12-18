import test from 'node:test';
import assert from 'node:assert/strict';
import {controllerDocument,deferred} from './helpers/controller-dom.mjs';
globalThis.document ??= {addEventListener(){}};
const {createLearnedBrowser,createKnowledgeHub}=await import('../src/js/notify-learned.js');
const {learnedItem,learnedQuery,learnedMarkdown,learnedSourceReady}=await import('../src/js/notify-learned-model.js');
const {learnedEvidence,learnedHistory,learnedSourceRecord}=await import('../src/js/notify-learned-detail.js');
const binding={writer:'ny',namespace:'a'.repeat(64)};
const shared_edit={version:1,writable:true,writer:'ny',binding};
const ok=data=>({success:true,data:{...data,shared_edit},shared_edit});
const fact={id:'fact1',revision:2,kind:'fact',content:{subject:'示例话题',statement:'仅在周末安排活动。',qualifiers:['依据本周公告'],retrieval_phrases:['活动何时举办']},audience:{kind:'global'},state:'pending',seen_at:null,evidence:[{source:{kind:'web',label:'公开公告'},observed_at:1,excerpt:'本周活动在周末安排。'}]};
const page=(items=[fact])=>({available:true,operation_epoch:3,items,total:items.length,next_cursor:null,scopes:[{label:'相关公共话题',audience:{kind:'global'}}]});
const receiptFor=(payload,id=payload.id||fact.id,revision=3)=>({epoch:payload.operation.epoch,
  operation_id:payload.operation.id,result:{kind:'entries',entries:[{id,revision}]}});
function quotedFact(id = 'quoted_fact') {
  const text = '可能还没确认。\n只讨论本次活动。';
  return {...structuredClone(fact),id,
    content:{...structuredClone(fact.content),source_record:{version:1,window_id:'sw_'+ 'a'.repeat(64),cited_message_ids:['message']}},
    evidence:[{source:{kind:'message'},excerpt:text,observed_at:1795437967}],
    source_review:{kind:'quoted_window',accept_allowed:true,text,
      window:{contexts:[],messages:[{message_id:'message',speaker:'群友#001',display_name:null,text,observed_at:1795437967,role:'new',context:null,reply_to:null}]},
      capacity:{reply:{chars:4200,limit:3600,fits:false},tool:{chars:4220,limit:3600,fits:false},comparison:{chars:4500,limit:3600,fits:false}}}};
}
function harness({read,write,hub=false}={}){
  const doc=controllerDocument();const descendants=node=>node.children.flatMap(child=>[child,...descendants(child)]);
  for(const id of ['panel','scope','state','query','refresh','new','copy','summary','message','recover','end-wait','list','empty','prev','next','detail']){const node=doc.node(`notify-learned-${id}`);doc.body.append(node);}
  const original=doc.getElementById;doc.getElementById=id=>original(id)||descendants(doc.body).find(node=>node.id===id)||null;
  let view={shared_edit};const calls=[];const copies=[];
  const controller=(hub?createKnowledgeHub:createLearnedBrowser)({doc,getView:()=>view,canWrite:()=>true,confirm:()=>true,copy:async text=>copies.push(text),
    read:async(operation,payload,bound)=>{calls.push({read:operation,payload,bound});return read?read(operation,payload,bound):ok(operation==='learned_item'?{...page(),item:fact}:page());},
    write:async(operation,payload,bound)=>{calls.push({write:operation,payload,bound});return write?write(operation,payload,bound):ok({receipt:receiptFor(payload)});}});
  controller.wire();return {controller,doc,calls,copies,find:text=>descendants(doc.getElementById('notify-learned-detail')).find(node=>node.tagName==='BUTTON'&&node.textContent===text),move:()=>{view={shared_edit:{...shared_edit,writer:'jp',binding:{writer:'jp',namespace:'b'.repeat(64)}}};}};
}

test('queue shortcuts reset previous search constraints and keep the filter on later pages', async () => {
  const env = harness({hub:true});
  env.controller.state.filters = {state:'enabled', q:'old', audience:fact.audience};
  env.doc.dispatch('bilistream:open-learned', {detail:{kind:'fact',state:'pending',filter:'review'}});
  assert.deepEqual(env.calls.map(call=>call.payload), [{kind:'fact',q:'',limit:25,state:'pending',historical:false}]);
  assert.equal(learnedQuery({kind:'fact',state:'historical'}, 'next').historical, true);
  assert.throws(() => learnedQuery({kind:'term',state:'historical'}));
});

test('typed items reject generic Entry/profile JSON and preserve fact qualifiers in Markdown',()=>{
  assert.equal(learnedItem(fact),fact);assert.equal(learnedItem({id:'old',revision:1,value:{kind:'knowledge',text:'old'}}),null);
  assert.equal(learnedItem({...fact,kind:'character_profile'}),null);
  assert.match(learnedMarkdown([fact]),/仅在周末.*\n依据本周公告/);assert.match(learnedMarkdown([fact]),/> 本周活动/);
  assert.deepEqual(learnedQuery({kind:'term',q:'  术语 ',state:'pending',audience:fact.audience},'next'),{kind:'term',q:'术语',state:'pending',audience:{kind:'global'},cursor:'next',limit:25});
});

test('historical chat cannot be accepted or exported as an authoritative summary',async()=>{
  const historical={...fact,evidence:[{...fact.evidence[0],source:{kind:'message'}}]};
  const env=harness({read:async operation=>ok(operation==='learned_item'?{...page(),item:historical}:page([historical]))});
  await env.controller.refresh();await env.controller.open(historical.id);
  assert.match(env.doc.getElementById('notify-learned-detail').textContent,/历史聊天提案未保存完整原文/);
  assert.equal(env.find('允许引用原文').disabled,true);
  assert.equal(env.find('编辑').disabled,true);
  await env.find('编辑').dispatch('click');
  assert.equal(env.controller.state.draft,null);
  await env.controller.command('accept');
  assert.equal(env.calls.filter(call=>call.write).length,0);
  const markdown=learnedMarkdown([historical]);
  assert.ok(!markdown.includes(historical.content.statement));
  assert.match(markdown,/历史材料/);
});

test('chat acceptance requires nonempty original text and a complete window, independently of capacity',()=>{
  const item=quotedFact();
  assert.equal(learnedSourceReady(item),true);
  for(const replace of [
    review=>({...review,text:null}),
    review=>({...review,text:' \n\t'}),
    review=>({...review,window:null}),
    review=>({...review,window:{...review.window,messages:[]}}),
    review=>({...review,window:{...review.window,messages:[{...review.window.messages[0],text:''}]}}),
    review=>({...review,accept_allowed:false}),
  ]) {
    assert.equal(learnedSourceReady({...item,source_review:replace(item.source_review)}),false);
  }
});

test('source detail reads cannot replace another selection or leave catalogue loading stuck',async()=>{
  const item=quotedFact();const summary={...item,source_review:undefined};
  const catalogue=deferred();const detail=deferred();let calls=0;
  const env=harness({read:async operation=>operation==='learned_item'?detail.promise:++calls===1?ok(page([summary,fact])):catalogue.promise});
  await env.controller.refresh();
  const refreshing=env.controller.refresh();
  const opening=env.controller.open(summary.id);
  catalogue.resolve(ok(page([summary,fact])));
  detail.resolve(ok({...page(),item}));
  await Promise.all([refreshing,opening]);
  assert.equal(env.controller.state.loading,false);
  assert.equal(env.find('允许引用原文').disabled,false);

  const delayed=deferred();
  const other=harness({read:async operation=>operation==='learned_item'?delayed.promise:ok(page([summary,fact]))});
  await other.controller.refresh();
  const reading=other.controller.open(summary.id);
  assert.equal(other.find('编辑').disabled,true);
  await other.controller.open(fact.id);
  await other.find('编辑').dispatch('click');
  const draft=other.controller.state.draft;draft.content.statement='保留草稿';draft.dirty=true;
  delayed.reject(new Error('旧来源失败'));
  await reading;
  assert.equal(other.controller.state.draft,draft);
  assert.equal(draft.content.statement,'保留草稿');
  assert.equal(other.doc.getElementById('notify-learned-message').textContent.includes('旧来源失败'),false);
});

test('mismatched source readbacks and blank originals cannot authorize acceptance or Markdown copying',async()=>{
  const item=quotedFact();const summary={...item,source_review:undefined};
  for(const detailed of [{...item,id:'another_item'},{...item,source_review:{...item.source_review,text:'  '}}]) {
    const env=harness({read:async operation=>ok(operation==='learned_item'?{...page(),item:detailed}:page([summary]))});
    await env.controller.refresh();await env.controller.open(item.id);
    assert.equal(env.find('允许引用原文').disabled,true);
    await env.controller.command('accept');
    await env.doc.getElementById('notify-learned-copy').dispatch('click');
    assert.equal(env.calls.some(call=>call.write),false);
    assert.equal(env.copies.length,0);
  }
});

test('source records retain speaker identity, replies and captured titles outside the original quote',()=>{
  const doc=controllerDocument();const item=quotedFact();
  const first=item.source_review.window.messages[0];
  first.role='earlier';first.display_name='观察昵称';first.context=0;
  item.source_review.window.contexts=[{title:'当时的示例标题',observed_at:1795437967,room_id:1}];
  item.source_review.window.messages.push({...first,message_id:'next',speaker:'群友#002',display_name:null,role:'new',reply_to:'message',text:'尚未证实的回复',context:null});
  const view=learnedSourceRecord(doc,item);
  const disclosure=view.children.find(child=>child.tagName==='DETAILS');
  assert.equal(disclosure.open,false);
  assert.match(disclosure.children[0].textContent,/完整聊天原文（2 条）/);
  assert.match(view.textContent,/群友#001/);
  assert.match(view.textContent,/观察昵称/);
  assert.match(view.textContent,/回复第 1 条消息/);
  assert.match(view.textContent,/当时的示例标题/);
  const descendants=node=>node.children.flatMap(child=>[child,...descendants(child)]);
  const quotes=descendants(view).filter(child=>child.tagName==='BLOCKQUOTE');
  assert.ok(quotes.length);
  assert.equal(quotes.some(quote=>quote.textContent.includes('当时的示例标题')),false);
  const markdown=learnedMarkdown([item]);
  assert.match(markdown,/群友#001/);assert.match(markdown,/回复第 1 条消息/);
  assert.equal(markdown.split(first.text.split('\n')[0]).length-1,1);
});

test('chat review shows the model suggestion and cited excerpts before expandable full source',async()=>{
  const item=quotedFact();
  item.evidence[0].excerpt='可能还没确认。';
  const env=harness({read:async operation=>ok(operation==='learned_item'?{...page(),item}:page([item]))});
  await env.controller.refresh();
  await env.controller.open(item.id);
  const detail=env.doc.getElementById('notify-learned-detail');
  const descendants=node=>node.children.flatMap(child=>[child,...descendants(child)]);
  const nodes=descendants(detail);
  const suggestion=nodes.findIndex(node=>node.tagName==='H5'&&node.textContent.includes('模型建议'));
  const citation=nodes.findIndex(node=>node.className==='notify-learned-sources'&&node.textContent.includes('模型引用的原句'));
  const source=nodes.findIndex(node=>node.dataset.learnedDisclosure==='source');
  const action=nodes.findIndex(node=>node.tagName==='BUTTON'&&node.textContent==='允许引用原文');
  assert.ok(suggestion>=0&&suggestion<citation&&citation<source&&source<action);
  assert.equal(nodes[source].open,false);
  assert.match(nodes[source].textContent,/群友#001/);
});

test('source-backed acceptance reads full provenance and editing submits only suggestion fields',async()=>{
  const source={...fact,content:{...fact.content,source_record:{version:1,window_id:'sw_'+ 'a'.repeat(64),cited_message_ids:['message']}},evidence:[{...fact.evidence[0],source:{kind:'message'}}]};
  const detailed={...source,source_review:{kind:'quoted_window',accept_allowed:true,text:'可能未见过',window:{contexts:[],messages:[{message_id:'message',speaker:'群友',text:'可能未见过',observed_at:1795437967,role:'new',context:null,reply_to:null}]}}};
  const env=harness({read:async operation=>ok(operation==='learned_item'?{...page(),item:detailed}:page([source]))});
  await env.controller.refresh();await env.controller.open(source.id);
  assert.equal(env.find('允许引用原文').disabled,false);
  const markdown=learnedMarkdown([detailed]);
  assert.match(markdown,/可能未见过/);
  assert.ok(!markdown.includes(source.content.statement));
  await env.find('编辑').dispatch('click');
  assert.equal('source_record' in env.controller.state.draft.content,false);
});

test('source review reports backend capacity without promising adoption or hiding full text',()=>{
  const doc=controllerDocument();
  const row=(chars,fits)=>({chars,limit:3600,fits});
  const item=quotedFact();
  item.source_review.window.messages[0].text='甲可能没有参加。\n但是乙没有来，尚未确认。';
  item.source_review.text=item.source_review.window.messages[0].text;
  const oversize=learnedSourceRecord(doc,item).textContent;
  assert.match(oversize,/完整原文已保存；当前过长，不会自动用于回答/);
  assert.match(oversize,/回答 4200 \/ 3600 字符（超出）/);
  assert.match(oversize,/但是乙没有来，尚未确认/);
  item.source_review.capacity={reply:row(2700,true),tool:row(2720,true),comparison:row(3100,true)};
  const fitting=learnedSourceRecord(doc,item).textContent;
  assert.match(fitting,/采用后仍按来源权限和本次检索选择/);
  assert.match(fitting,/同一窗口多条修订合并后仍按完整材料计算/);
  assert.doesNotMatch(fitting,/当前过长/);
});

test('catalogue uses bounded server query and renders content/source without JSON',async()=>{
  const env=harness();await env.controller.refresh();env.controller.open('fact1');
  assert.deepEqual(env.calls[0].payload,{kind:'fact',q:'',limit:25});
  const text=env.doc.getElementById('notify-learned-detail').textContent;
  assert.match(text,/仅在周末/);assert.match(text,/本周公告/);assert.match(text,/公开公告/);assert.equal(text.includes('retrieval_phrases'),false);
});

test('captured relay context stays outside the original quotation and renders titles as plain text',()=>{
  const doc=controllerDocument();
  const createElement=doc.createElement;
  doc.createElement=tag=>{
    const element=createElement(tag);
    Object.defineProperty(element,'innerHTML',{set(){throw new Error('Evidence must render as text.');}});
    return element;
  };
  const title='<img src=x onerror=alert(1)> LTK 正赛';
  const evidence={source:{kind:'message'},excerpt:'正赛在周末',observed_at:1794904740,
    context:{room_id:370627,source:{node_id:'private-node',platform:'youtube',channel_id:'private-channel',stream_id:'private-stream'},title,observed_at:1794904680}};
  const section=learnedEvidence(doc,[evidence]);
  const quote=section.children.find(child=>child.tagName==='BLOCKQUOTE');
  const background=section.children.find(child=>child.tagName==='ASIDE');
  assert.match(quote.textContent,/^正赛在周末原会话消息 · 11-17 16:39$/);
  assert.equal(quote.textContent.includes(title),false);
  assert.equal(background.children[0].textContent,'当时转播（理解背景） · 直播间 370627 · 11-17 16:38');
  assert.equal(background.children[1].textContent,title);
  assert.equal(background.children[1].children.length,0);
  assert.doesNotMatch(section.textContent,/private-node|private-channel|private-stream/);
});

test('Markdown keeps relay background separate from human evidence and escapes title markup',()=>{
  const evidence={source:{kind:'message'},excerpt:'正赛在周末\n尚未确定具体日期',observed_at:1794904740,
    context:{room_id:370627,source:{node_id:'private-node',platform:'youtube',channel_id:'private-channel',stream_id:'private-stream'},title:'LTK [正赛](https://example.test) <直播>',observed_at:1794904680}};
  const markdown=learnedMarkdown([{...fact,evidence:[evidence]}]);
  assert.ok(markdown.includes('> 正赛在周末\n> 尚未确定具体日期\n\n当时转播（理解背景） · 直播间 370627 · 11-17 16:38\n\nLTK \\[正赛\\]\\(https://example\\.test\\) \\<直播\\>'));
  assert.doesNotMatch(markdown,/private-node|private-channel|private-stream/);
  for(const context of [undefined,null,{title:''},{title:'  '}]){
    const withoutContext={...evidence,context};
    assert.equal(learnedEvidence(controllerDocument(),[withoutContext]).children.length,2);
    assert.equal(learnedMarkdown([{...fact,evidence:[withoutContext]}]).includes('当时转播'),false);
  }
});

test('historical evidence uses its captured relay title instead of the current revision background',()=>{
  const evidence=title=>[{source:{kind:'message'},excerpt:'正赛在周末',observed_at:1794904740,
    context:{room_id:370627,title,observed_at:1794904680}}];
  const item={...fact,evidence:evidence('LTK 新场次'),prior:[{revision:1,updated_at:1794904740,
    content:{kind:'fact',content:fact.content},evidence:evidence('LTK 当时的正赛')}]};
  const history=learnedHistory(controllerDocument(),item);
  assert.match(history.textContent,/当时转播（理解背景） · 直播间 370627 · 11-17 16:38LTK 当时的正赛/);
  assert.equal(history.textContent.includes('LTK 新场次'),false);
});

test('accept and seen actions send exact current revision separately without widening audience',async()=>{
  const env=harness();await env.controller.refresh();env.controller.open('fact1');await env.controller.command('accept');
  let call=env.calls.find(call=>call.write);assert.equal(call.write,'learned_command');assert.equal(call.payload.expected_revision,2);
  assert.equal(call.payload.action,'accept');assert.equal(Object.hasOwn(call.payload,'audience'),false);assert.deepEqual(call.bound,binding);
  env.controller.open('fact1');await env.controller.command('mark_seen');call=env.calls.filter(call=>call.write).at(-1);assert.equal(call.payload.action,'mark_seen');
});

test('manual create requires a chosen authoritative scope and never invents source evidence',async()=>{
  const env=harness();await env.controller.refresh();env.controller.create();
  env.controller.state.draft.content={subject:'手写',statement:'人工保存的内容',qualifiers:[],retrieval_phrases:[]};await env.controller.save();assert.equal(env.calls.some(call=>call.write),false);
  env.controller.state.draft.audience={kind:'global'};await env.controller.save();const call=env.calls.find(call=>call.write);assert.equal(call.write,'learned_create');assert.deepEqual(call.payload.audience,{kind:'global'});assert.equal('evidence' in call.payload,false);
});

test('editing retains exact ID and revision, while accepted response alone confirms mutation',async()=>{
  const env=harness();await env.controller.refresh();env.controller.open('fact1');await env.find('编辑').dispatch('click');
  const draft=env.controller.state.draft;draft.content.statement='人工修正';draft.dirty=true;await env.controller.save();
  const call=env.calls.find(call=>call.write);assert.equal(call.payload.action,'edit');assert.equal(call.payload.id,'fact1');assert.equal(call.payload.expected_revision,2);assert.equal(call.payload.content.statement,'人工修正');assert.equal('evidence' in call.payload,false);
});

test('sets and clears the UTC+8 recall deadline through exact revisions', async () => {
  let current = {...fact};
  const env = harness({
    read: async operation => ok(operation === 'learned_item' ? {...page([current]), item:current} : page([current])),
    write: async (_, payload) => {
      current = {...current, revision:current.revision + 1, expires_at:payload.content.expires_at};
      return ok({receipt:receiptFor(payload, current.id, current.revision), item:current});
    },
  });
  await env.controller.refresh();
  await env.controller.open(fact.id);
  await env.find('编辑截止时间').dispatch('click');
  const field = () => env.doc.getElementById('notify-learned-field-expiry');
  assert.equal(env.doc.activeElement, field());
  assert.equal(field().type, 'datetime-local');
  field().value = '2099-11-19T23:25:07';
  await field().dispatch('input');
  await env.find('保存截止时间').dispatch('click');
  const writes = () => env.calls.filter(call => call.write);
  assert.equal(writes()[0].write, 'learned_command');
  assert.equal(writes()[0].payload.action, 'set_expiry');
  assert.equal(writes()[0].payload.id, fact.id);
  assert.equal(writes()[0].payload.expected_revision, 2);
  assert.deepEqual(writes()[0].payload.content, {expires_at:Date.parse('2099-11-19T15:25:07Z') / 1000});
  assert.deepEqual(writes()[0].bound, binding);
  assert.match(env.doc.getElementById('notify-learned-detail').textContent, /召回截止 2099-11-19 23:25:07（UTC\+8）/);

  await env.find('编辑截止时间').dispatch('click');
  assert.equal(field().value, '2099-11-19T23:25:07');
  field().value = '';
  await field().dispatch('input');
  await env.find('保存截止时间').dispatch('click');
  assert.deepEqual(writes()[1].payload.content, {expires_at:null});
  assert.equal(writes()[1].payload.expected_revision, 3);
  assert.doesNotMatch(env.doc.getElementById('notify-learned-detail').textContent, /召回截止 2099/);
  assert.deepEqual(env.controller.state.reference.evidence, fact.evidence);
});

test('deadline editor refuses invalid dates, past dates, and partial input', async () => {
  const env = harness();
  await env.controller.refresh();
  await env.controller.open(fact.id);
  await env.find('编辑截止时间').dispatch('click');
  const field = env.doc.getElementById('notify-learned-field-expiry');
  for (const [value, badInput] of [['2099-02-30T15:25',false], ['2000-01-01T08:00',false], ['',true]]) {
    field.value = value;
    field.validity = {badInput};
    await field.dispatch('input');
    await env.find('保存截止时间').dispatch('click');
    assert.match(env.doc.getElementById('notify-learned-message').textContent, /有效的未来截止时间/);
  }
  assert.equal(env.calls.some(call => call.write), false);
});

test('a deadline revision conflict preserves the draft and blocks a retry', async () => {
  const env = harness({write:async () => {
    throw Object.assign(new Error('内容已变化'), {status:409});
  }});
  await env.controller.refresh();
  await env.controller.open(fact.id);
  await env.find('编辑截止时间').dispatch('click');
  const field = env.doc.getElementById('notify-learned-field-expiry');
  field.value = '2099-11-19T23:25';
  await field.dispatch('input');
  await env.find('保存截止时间').dispatch('click');
  assert.equal(env.controller.state.draft.expiry, '2099-11-19T23:25');
  assert.equal(env.controller.state.draft.conflict, true);
  assert.equal(env.find('保存截止时间').disabled, true);
  await env.controller.save();
  assert.equal(env.calls.filter(call => call.write).length, 1);
});

test('expired proposals show their deadline and cannot send an accept command', async () => {
  const expired = {...fact, expires_at:Date.parse('2000-01-01T00:00:00Z') / 1000};
  const env = harness({read:async operation => ok(operation === 'learned_item' ? {...page([expired]), item:expired} : page([expired]))});
  await env.controller.refresh();
  await env.controller.open(fact.id);
  assert.equal(env.find('确认并使用').disabled, true);
  assert.match(env.doc.getElementById('notify-learned-detail').textContent, /已过召回截止 2000-01-01 08:00:00/);
  await env.controller.command('accept');
  assert.equal(env.calls.some(call => call.write), false);
  assert.match(learnedMarkdown([expired]), /已过召回截止 2000-01-01 08:00:00/);
});

test('late catalogue and failed refresh cannot replace a newer accepted page',async()=>{
  const held=deferred();let mode='normal';const env=harness({read:async()=>mode==='slow'?held.promise:mode==='fail'?Promise.reject(new Error('offline')):ok(page())});
  await env.controller.refresh();mode='slow';const slow=env.controller.refresh();mode='normal';env.controller.state.filters.q='new';await env.controller.refresh();held.resolve(ok(page([])));await slow;assert.equal(env.controller.state.items.length,1);
  mode='fail';await env.controller.refresh();assert.equal(env.controller.state.items.length,1);assert.equal(env.controller.state.stale,true);
});

test('equal-number writer change keeps draft and refuses mutation',async()=>{
  const env=harness();await env.controller.refresh();env.controller.open('fact1');await env.find('编辑').dispatch('click');env.controller.state.draft.content.statement='原草稿';env.controller.state.draft.dirty=true;
  env.move();env.controller.availabilityChanged();await env.controller.save();assert.equal(env.calls.some(call=>call.write),false);assert.equal(env.controller.state.draft.content.statement,'原草稿');assert.equal(env.controller.state.draft.binding.writer,'ny');
});

test('unknown write blocks replay and reads original receipt only',async()=>{
  let receipt;const env=harness({write:async(_,payload)=>{receipt=receiptFor(payload);throw Object.assign(new Error('lost'),{status:503});},read:async(operation)=>ok(operation==='learned_operation'?{receipt}:page())});
  await env.controller.refresh();env.controller.open('fact1');await env.controller.command('accept');const pending=env.controller.state.pending;assert.ok(pending);
  await env.controller.command('accept');assert.equal(env.calls.filter(call=>call.write).length,1);
  await env.controller.recover();const call=env.calls.find(call=>call.read==='learned_operation');assert.deepEqual(call.payload,pending.operation);assert.deepEqual(call.bound,binding);assert.equal(env.controller.state.pending,null);
});

test('missing or expired receipt remains unknown and never retries',async()=>{
  const env=harness({write:async()=>{throw new Error('lost');},read:async(operation)=>operation==='learned_operation'?Promise.reject(Object.assign(new Error('expired'),{status:404})):ok(page())});
  await env.controller.refresh();env.controller.open('fact1');await env.controller.command('accept');await env.controller.recover();assert.ok(env.controller.state.pending);assert.equal(env.controller.state.pending.checked,true);assert.equal(env.calls.filter(call=>call.write).length,1);
});

test('availability false is distinct from empty and cannot enable creation',async()=>{
  const env=harness({read:async()=>ok({available:false})});await env.controller.refresh();assert.equal(env.controller.state.available,false);assert.match(env.doc.getElementById('notify-learned-empty').textContent,/不可读取/);env.controller.create();assert.equal(env.controller.state.draft,null);
});

test('exact-ID read opens content outside the current page and uses its own revision for edits',async()=>{
  const env=harness();await env.controller.refresh();const remote={...fact,id:'fact_outside_page',revision:7,content:{...fact.content,subject:'另一页的事实'}};
  assert.equal(env.controller.showReference(ok({...page(),item:remote})),true);assert.match(env.doc.getElementById('notify-learned-detail').textContent,/另一页的事实/);
  await env.find('编辑').dispatch('click');env.controller.state.draft.content.statement='明确修改';await env.controller.save();const call=env.calls.find(call=>call.write);assert.equal(call.payload.id,'fact_outside_page');assert.equal(call.payload.expected_revision,7);
});

test('opening a referenced item cannot replace a draft while its write outcome is unknown',async()=>{
  const env=harness({write:async()=>{throw new Error('lost');}});await env.controller.refresh();env.controller.open('fact1');await env.find('编辑').dispatch('click');env.controller.state.draft.content.statement='待核对原草稿';env.controller.state.draft.dirty=true;await env.controller.save();
  assert.ok(env.controller.state.pending);assert.equal(env.controller.showReference(ok({...page(),item:{...fact,id:'other'}})),false);assert.equal(env.controller.state.draft.content.statement,'待核对原草稿');
});

test('an in-flight write locks draft replacement until a receipt proves the outcome',async()=>{
  const held=deferred();let payload;const env=harness({write:async(_,body)=>{payload=body;return held.promise;}});await env.controller.refresh();env.controller.open('fact1');await env.find('编辑').dispatch('click');env.controller.state.draft.content.statement='正在保存的草稿';env.controller.state.draft.dirty=true;
  const saving=env.controller.save();const original=env.controller.state.draft;env.controller.close();env.controller.open('different');assert.equal(env.controller.setKind('term'),false);assert.equal(env.controller.showReference(ok({...page(),item:{...fact,id:'other'}})),false);assert.equal(env.controller.state.draft,original);
  held.resolve(ok({receipt:receiptFor(payload)}));await saving;assert.equal(env.controller.state.draft,null);
});

test('replacement acceptance and lost-response recovery adopt the actual target revision without replay',async()=>{
  for(const lost of [false,true]){
    const original={...fact,id:'li_original',state:'enabled'};
    const proposal={...fact,id:'li_correction',revision:1,replaces:{id:original.id,revision:original.revision},
      content:{...fact.content,statement:'活动改为周日下午。'}};
    const accepted={...proposal,id:original.id,revision:3,state:'enabled',replaces:null,
      prior:[{revision:2,updated_at:10,content:{kind:'fact',content:original.content},evidence:original.evidence}]};
    let committed=false;let receipt;
    const env=harness({
      read:async(operation,payload)=>{
        if(operation==='learned_operation')return ok({receipt,item:accepted});
        if(operation==='learned_item'){
          const item=(committed?[accepted]:[original,proposal]).find(item=>item.id===payload.id);
          if(!item)throw Object.assign(new Error('missing old proposal'),{status:404});
          return ok({...page(),item});
        }
        return ok(page(committed?[accepted]:[proposal]));
      },
      write:async(_,payload)=>{
        receipt=receiptFor(payload,accepted.id,accepted.revision);committed=true;
        if(lost)throw new Error('lost response');
        return ok({receipt,item:accepted});
      },
    });
    await env.controller.refresh();await env.controller.open(proposal.id);
    const before=env.doc.getElementById('notify-learned-detail').textContent;
    assert.match(before,/原内容 · 修订 2/);assert.match(before,/仅在周末/);assert.match(before,/活动改为周日下午/);
    await env.controller.command('accept');
    if(lost){assert.ok(env.controller.state.pending);await env.controller.recover();}
    assert.equal(env.calls.filter(call=>call.write).length,1);
    assert.equal(env.controller.state.selected,accepted.id);
    assert.equal(env.controller.state.reference.revision,3);
    assert.equal(env.controller.state.stale,false);
    assert.equal(env.doc.getElementById('notify-learned-new').disabled,false);
    assert.equal(env.calls.some(call=>call.read==='learned_item'&&call.payload.id===proposal.id),false);
    assert.match(env.doc.getElementById('notify-learned-detail').textContent,/历史修订（1）.*仅在周末/s);
  }
});

test('replacement comparison refuses stale targets and ignores late reads after selecting another item',async()=>{
  const proposal={...fact,id:'li_correction',replaces:{id:'li_original',revision:2}};
  const held=deferred();let delayed=false;
  const env=harness({read:async(operation)=>operation==='learned_item'
    ? delayed?held.promise:ok({...page(),item:{...fact,id:'li_original',revision:3}})
    :ok(page([proposal,fact]))});
  await env.controller.refresh();await env.controller.open(proposal.id);
  assert.match(env.doc.getElementById('notify-learned-detail').textContent,/原修订已变化/);
  assert.equal(env.find('确认并使用').disabled,true);
  await env.controller.command('accept');assert.equal(env.calls.some(call=>call.write),false);
  delayed=true;const opening=env.controller.open(proposal.id);
  await env.controller.open(fact.id);await env.find('编辑').dispatch('click');
  const draft=env.controller.state.draft;draft.content.statement='保留正在编辑的内容';draft.dirty=true;
  held.resolve(ok({...page(),item:{...fact,id:'li_original',revision:2}}));await opening;
  assert.equal(env.controller.state.selected,fact.id);assert.equal(env.controller.state.draft,draft);
  assert.equal(draft.content.statement,'保留正在编辑的内容');assert.equal(env.controller.state.replacement,null);
});

test('confirmed save preserves a failed readback message instead of displaying a generic success',async()=>{
  let committed=false;
  const env=harness({read:async()=>{if(committed)throw new Error('Readback is unavailable');return ok(page());},
    write:async(_,payload)=>{committed=true;return ok({receipt:receiptFor(payload)});}});
  await env.controller.refresh();await env.controller.open(fact.id);await env.controller.command('accept');
  assert.equal(env.controller.state.pending,null);assert.equal(env.controller.state.stale,true);
  assert.equal(env.doc.getElementById('notify-learned-message').textContent,'Readback is unavailable');
});

test('detail entry and dismissal keep keyboard navigation near the selected content',async()=>{
  const env=harness();await env.controller.refresh();
  env.doc.getElementById(`notify-learned-item-${fact.id}`).focus();await env.controller.open(fact.id);
  assert.equal(env.doc.activeElement.id,'notify-learned-detail-heading');
  await env.find('编辑').dispatch('click');assert.equal(env.doc.activeElement.id,'notify-learned-field-subject');
  env.controller.close();assert.equal(env.doc.activeElement.id,`notify-learned-item-${fact.id}`);
  env.controller.create();assert.equal(env.doc.activeElement.id,'notify-learned-field-subject');
  env.controller.close();assert.equal(env.doc.activeElement.id,'notify-learned-new');
});

test('pending shortcut reconciles the visible filter with the requested catalogue',async()=>{
  const env=harness({hub:true});await env.controller.refresh();
  const select=env.doc.getElementById('notify-learned-state');select.value='enabled';
  await select.dispatch('change');assert.equal(env.controller.state.filters.state,'enabled');
  env.doc.dispatch('bilistream:open-learned',{detail:{state:'pending'}});
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(select.value,'pending');
  assert.equal(env.calls.filter(call=>call.read==='learned_catalogue').at(-1).payload.state,'pending');
});
