import test from 'node:test';
import assert from 'node:assert/strict';
import {controllerDocument,deferred} from './helpers/controller-dom.mjs';
globalThis.document??={addEventListener(){}};
const {learningRunGroups,createLearningActivity,learningRunTrace,validLearningRun,reviewQueue}=await import('../src/js/notify-learning-runs.js');
const {formatUtc8Seconds}=await import('../src/js/notify-state.js');
const {changeDiff}=await import('../src/js/notify-text-diff.js');
const binding = {writer:'first', namespace:'a'.repeat(64)};
const replacement = {writer:'second', namespace:'b'.repeat(64)};
const metadata = binding => ({version:1, writable:true, writer:binding.writer, binding});
const ok = (data, owner = binding) => ({success:true, data, shared_edit:metadata(owner)});
const origin={kind:'qq_group',local_id:1,binding:'a'.repeat(64)};
const base={id:'run1',origin,domain:origin,audience:{kind:'community',domain:origin},started_at:100,finished_at:120,outcome:'empty',pending_ids:[],accepted_ids:[],received:20,admitted:12,dropped:8,model_attempts:1,search_requests:0,page_requests:0};
const diagnostic={candidates:0,validated:0,rejected:{},lookup:'not_requested',skipped:{},proposed:0};
const queue = {facts: 3, terms: 1, expressions: 0, historical: 4, reserved: 0, limit: 8, shared_limit: false};

test('review capacity separates historical items, reservations and mixed peers', () => {
  const summary = values => reviewQueue({available: true, queue: {...queue, ...values}});
  assert.equal(summary({}).pending, 4);
  assert.equal(summary({}).full, false);
  assert.match(summary({shared_limit: true}).reason, /节点/);
  assert.match(summary({reserved: 4}).reason, /预留/);
  assert.match(summary({facts: 7}).reason, /审核/);
  assert.throws(() => summary({terms: -1}));
  assert.throws(() => summary({facts: 9}));
  assert.equal(reviewQueue({available:true}), null);
});

test('overview keeps the last run time outside the current week and never replaces a page in flight', async () => {
  const held = deferred();
  const snapshot = {available:true, items:[], queue, latest_at:1700000000};
  const env = harness(async (_, query) => query.limit === 1 ? held.promise : ok(snapshot));
  env.doc.node('notify-settings').dataset.notifyPage = 'overview';
  const badge = env.doc.node('notify-overview-learning-badge');
  const line = env.doc.node('notify-overview-learning-state');
  const action = env.doc.node('notify-overview-review');
  const preview = env.controller.syncPage();
  await env.controller.refresh();
  held.resolve(ok({...snapshot, queue:{...queue, terms:0}}));
  await preview;
  assert.equal(badge.textContent, '4 项待确认');
  assert.match(line.textContent, /最近整理 11-15/);
  assert.equal(action.hidden, false);
  assert.match(env.doc.getElementById('notify-learning-empty').textContent, /7 天没有学习活动/);
  env.move();
  assert.equal(action.hidden, true);
  assert.equal(badge.textContent, '需刷新');
});

test('a knowledge change refreshes the overview and ignores its older response', async () => {
  const older = deferred();
  const fresh = deferred();
  const snapshot = {available:true, items:[], queue, latest_at:1700000000};
  let reads = 0;
  const env = harness(async () => (++reads === 1 ? older.promise : fresh.promise));
  env.doc.node('notify-settings').dataset.notifyPage = 'overview';
  const badge = env.doc.node('notify-overview-learning-badge');
  const first = env.controller.syncPage();
  env.doc.dispatch('bilistream:learned-changed');
  const updated = env.controller.syncPage();
  assert.equal(reads, 2);
  fresh.resolve(ok(snapshot));
  await updated;
  older.resolve(ok({...snapshot, queue:{...queue, facts:1, terms:0}}));
  await first;
  assert.equal(badge.textContent, '4 项待确认');
});

test('a new writer can refresh immediately while the old overview request is outstanding', async () => {
  const previous = deferred();
  const snapshot = { available:true, queue, items:[] };
  const env = harness(() => env.calls.length === 1 ? previous.promise : ok(snapshot, replacement));
  env.doc.node('notify-settings').dataset.notifyPage = 'overview';
  const badge = env.doc.node('notify-overview-learning-badge');
  const old = env.controller.syncPage();
  env.move();
  await env.controller.syncPage();
  assert.equal(badge.textContent, '4 项待确认');
  previous.resolve(ok({...snapshot, queue:{...queue, facts:0}}));
  await old;
  assert.equal(badge.textContent, '4 项待确认');
  assert.equal(env.calls.length, 2);
});

test('opening activity before shared settings arrive loads one full page when ready', async () => {
  const env = harness(undefined, null);
  const page = 'assistants/learning';
  env.doc.node('notify-settings').dataset.notifyPage = page;
  env.doc.dispatch('bilistream:notify-page-change', {detail:{page}});
  assert.equal(env.calls.length, 0);
  env.move(binding);
  await Promise.all([env.controller.syncPage(), env.controller.syncPage()]);
  assert.deepEqual(env.calls, [['learning_runs', {limit:25}, null]]);
  assert.equal(env.controller.state.loaded, true);
  assert.equal(env.doc.getElementById('notify-learning-message').textContent, '');
});

test('changing namespace on the same writer disables old links until the page is read again', async () => {
  const item = {...base, outcome:'proposed', pending_ids:['entry']};
  const owner = {...binding, namespace:replacement.namespace};
  const env = harness(() => ok({available:true, items:[item]}, env.calls.length === 1 ? binding : owner));
  const list = env.doc.getElementById('notify-learning-list');
  const link = () => list.children[0].children.find(node => node.className === 'notify-content-actions').children[0];
  await env.controller.refresh();
  assert.equal(link().disabled, false);
  env.move(owner);
  assert.equal(link().disabled, true);
  await env.controller.refresh();
  assert.equal(link().disabled, false);
});

function harness(read = async () => ok({available:true, items:[base], next_cursor:null}), initial = binding) {
  const doc = controllerDocument();
  for (const id of ['panel','list','message','summary','empty','refresh','prev','next','candidates']) {
    doc.node(`notify-learning-${id}`);
  }
  let view = initial && {shared_edit:metadata(initial)};
  const calls = [];
  const controller = createLearningActivity({doc, getView:() => view, read(...args) {
    calls.push(args);
    return read(...args);
  }});
  controller.wire();
  return {controller, doc, calls, move(owner = replacement) {
    view = {shared_edit:metadata(owner)};
    controller.availabilityChanged();
  }};
}
test('consecutive empty runs group only when exact origin/domain/audience all match',()=>{
  const rows=[base,{...base,id:'run2'},{...base,id:'run3',origin:{...origin,binding:'b'.repeat(64)}},{...base,id:'run4',origin:null},{...base,id:'run5',origin:null}];
  assert.deepEqual(learningRunGroups(rows).map(group=>group.items.length),[2,1,1,1]);
});
test('activity is read-only, keeps actual counters and exact-ID links and preserves disclosures',async()=>{
  const env=harness(async()=>ok({available:true,items:[{...base,outcome:'proposed',pending_ids:['fact-other-page']}],next_cursor:'more'}));await env.controller.refresh();
  assert.deepEqual(env.calls[0],['learning_runs',{limit:25},null]);const row=env.doc.getElementById('notify-learning-list').children[0];assert.match(row.textContent,/QQ 群 1/);assert.match(row.textContent,/模型调用1/);
  const detail=row.children.at(-1);assert.equal(detail.tagName,'DETAILS');detail.open=true;await env.controller.refresh();assert.equal(env.doc.getElementById('notify-learning-list').children[0].children.at(-1),detail);assert.equal(detail.open,true);
  await env.controller.refresh(1);assert.deepEqual(env.calls.at(-1),['learning_runs',{limit:25,cursor:'more'},binding]);
});
test('late run list and writer movement cannot replace newer activity',async()=>{
  const held=deferred();let slow=true;const env=harness(()=>slow?held.promise:ok({available:true,items:[base],next_cursor:null}));const old=env.controller.refresh();slow=false;await env.controller.refresh();held.resolve(ok({available:true,items:[],next_cursor:null}));await old;assert.equal(env.controller.state.items.length,1);env.move();assert.equal(env.controller.state.stale,true);
});
test('unavailable activity is different from a successful empty list and malformed data preserves prior result',async()=>{
  let data={available:false,items:[],next_cursor:null};const env=harness(async()=>ok(data));await env.controller.refresh();assert.match(env.doc.getElementById('notify-learning-empty').textContent,/不可读取/);data={available:true,items:[],next_cursor:null};await env.controller.refresh();assert.match(env.doc.getElementById('notify-learning-empty').textContent,/没有学习活动/);data={available:true,items:[base],next_cursor:null};await env.controller.refresh();data={available:true,items:[{...base,model_attempts:'1'}]};await env.controller.refresh();assert.equal(env.controller.state.items.length,1);assert.equal(env.controller.state.stale,true);
});
test('publication diff preserves exact added/removed text and bounds comparisons',()=>{
  assert.deepEqual(changeDiff('旧行\n相同','新行\n相同'),[{kind:'removed',text:'旧行'},{kind:'added',text:'新行'},{kind:'same',text:'相同'}]);assert.match(changeDiff('a\n'.repeat(300),'b').at(-1).text,/256/);
});

test('unchanged readiness and activity reads preserve the exact focused content link',async()=>{
  const env=harness(async()=>ok({available:true,items:[{...base,outcome:'proposed',pending_ids:['li_candidate']}],next_cursor:null}));
  await env.controller.refresh();
  const list=env.doc.getElementById('notify-learning-list');
  const link=list.children[0].children.find(node=>node.className==='notify-content-actions').children[0];
  link.focus();env.controller.availabilityChanged();
  assert.equal(env.doc.activeElement,link);assert.equal(list.contains(link),true);
  await env.controller.refresh();assert.equal(env.doc.activeElement,link);assert.equal(list.contains(link),true);
});

test('grouped empty runs distinguish unknown, zero candidates, validation rejection and writeback skips',async()=>{
  const items=[base,{...base,id:'zero',diagnostics:diagnostic},{...base,id:'rejected',diagnostics:{...diagnostic,candidates:2,rejected:{shape:1,quote:1}}},{...base,id:'skipped',diagnostics:{...diagnostic,candidates:4,validated:4,skipped:{existing:1,duplicate:1,denied:1,expired:1},lookup:'disabled'}}];
  const env=harness(async()=>ok({available:true,items,next_cursor:null}));await env.controller.refresh();
  const rows=env.doc.getElementById('notify-learning-list').children;assert.equal(rows.length,1);
  const sections=rows[0].children.at(-1).children[1].children;assert.equal(sections.length,4);
  assert.match(sections[0].textContent,/候选与落库诊断：未知/);assert.doesNotMatch(sections[0].textContent,/模型候选0/);
  assert.match(sections[1].textContent,/模型候选0校验通过0校验拒绝0落库跳过0新增提案0/);assert.match(sections[1].textContent,/未请求查词/);
  assert.match(sections[2].textContent,/模型候选2校验通过0校验拒绝2/);assert.match(sections[2].textContent,/候选格式不符1引文无法核验1/);
  assert.match(sections[3].textContent,/落库跳过4/);for(const label of ['相同提案已存在','同范围事实重复','该提案已被拒绝','提交时已到期','查词已关闭'])assert.ok(sections[3].textContent.includes(label));
  for(const section of sections)assert.match(section.textContent,/未纳入的输入消息8/);
});

test('lookup candidates from cached search and immutable proposal counts remain distinct from review links',async()=>{
  const item={...base,outcome:'proposed',pending_ids:['new'],accepted_ids:['reviewed'],model_attempts:2,search_requests:0,diagnostics:{...diagnostic,lookup:'proposed',proposed:1}};
  const env=harness(async()=>ok({available:true,items:[item],next_cursor:null}));await env.controller.refresh();
  const text=env.doc.getElementById('notify-learning-list').textContent;assert.match(text,/模型候选0校验通过0校验拒绝0落库跳过0新增提案1/);assert.match(text,/已形成查词候选/);assert.equal(env.controller.state.stale,false);
});

test('invalid or incomplete diagnostics cannot replace a previously valid activity page',async()=>{
  let item={...base,diagnostics:diagnostic};const env=harness(async()=>ok({available:true,items:[item],next_cursor:null}));await env.controller.refresh();
  const mutations=[{candidates:9},{candidates:1},{rejected:{shape:0}},{rejected:{invented:1}},{skipped:{duplicate:-1}},{skipped:{denied:'1'}},{lookup:'invented'},{lookup:'proposed'},{proposed:1},{validated:undefined},{unexpected:1}];
  for(const change of mutations){item={...base,diagnostics:{...diagnostic,...change}};await env.controller.refresh();assert.equal(env.controller.state.stale,true,JSON.stringify(change));assert.deepEqual(env.controller.state.items[0].diagnostics,diagnostic);}
  item={...base,outcome:'failed',diagnostics:diagnostic};await env.controller.refresh();assert.equal(env.controller.state.stale,true);
});

test('learning run details show current config ownership and recorded outcomes',()=>{
  const failed={...base,outcome:'failed',reserved_slots:0,reserved_bytes:0};
  const trace=learningRunTrace(failed,{configWriter:'jp'});
  assert.equal(trace.reservation,'运行时预约已释放。');
  assert.equal(trace.configWriter,'当前配置写入节点：jp');
  assert.match(trace.failure,/失败原因：未知（未记录）/);
});

test('activity rows link proposal and adopted content and preserve run identity',async()=>{
  const item={...base,id:'lr_'+'ab'.repeat(32),outcome:'proposed',pending_ids:['fact-adopted','fact-pending'],accepted_ids:['fact-adopted'],reserved_slots:0,reserved_bytes:0,started_at:1_700_000_000,finished_at:1_700_000_030};
  const env=harness(async()=>ok({available:true,items:[item],next_cursor:null}));
  await env.controller.refresh();
  const row=env.doc.getElementById('notify-learning-list').children[0];
  const text=row.textContent;
  assert.equal(text.includes(item.id),true);
  assert.match(text,/批次 ID/);
  assert.match(text,/复制批次 ID/);
  assert.equal(text.includes(formatUtc8Seconds(item.started_at)),true);
  assert.equal(text.includes(formatUtc8Seconds(item.finished_at)),true);
  assert.match(text,/本批生成 2 项提案 · 后来采纳 1 项/);
  const links=env.doc.getElementById('notify-learning-list').children[0].children.find(child=>child.className==='notify-content-actions').children;
  assert.deepEqual(links.map(link=>link.textContent),['打开提案','打开已保存内容']);
  env.move();
  const moved=env.doc.getElementById('notify-learning-list').textContent;
  assert.ok(moved.includes(`当前配置写入节点：${replacement.writer}`));
});

test('running reservation can be shown; finished zero reservation is not treated as history',async()=>{
  const running={...base,id:'run-running',outcome:'running',finished_at:null,reserved_slots:8,reserved_bytes:67584};
  const finished={...base,id:'run-finished',outcome:'failed',reserved_slots:0,reserved_bytes:0};
  const env=harness(async()=>ok({available:true,items:[running,finished],next_cursor:null}));
  await env.controller.refresh();
  const [runRow,failRow]=[...env.doc.getElementById('notify-learning-list').children];
  assert.match(runRow.textContent,/当前预约：8 槽 \/ 67584 字节/);
  assert.match(failRow.textContent,/运行时预约已释放/);
  assert.match(failRow.textContent,/失败原因：未知（未记录）/);
});

test('typed failure codes have Chinese labels while missing history remains unknown',()=>{
  const labels={cancelled:'整理任务已取消',binding_changed:'来源绑定已变化',already_consumed:'本批输入已处理',timeout:'整理超时',
    revoked:'范围或授权已变化',input_budget:'输入超过本轮容量',response_size:'模型响应过长',response_json:'模型响应不是有效 JSON',
    store:'存储操作未完成',capacity:'可用容量不足',commit:'结果写入未完成',model:'模型请求未完成',source_capacity:'原文窗口超过存储容量',other:'其他未分类原因'};
  for(const [failure_reason,label] of Object.entries(labels)){
    const run={...base,outcome:'failed',failure_reason};
    assert.equal(validLearningRun(run),true);
    assert.equal(learningRunTrace(run).failure,`失败原因：${label}。`);
  }
  for(const failure_reason of [undefined,null]){
    const run={...base,outcome:'failed',failure_reason,error:{message:'provider-secret https://example.invalid/model-output'}};
    assert.equal(validLearningRun(run),true);
    assert.equal(learningRunTrace(run).failure,'失败原因：未知（未记录）。');
  }
  assert.equal(learningRunTrace({...base,outcome:'revoked',failure_reason:'revoked'}).failure,'终止原因：范围或授权已变化。');
  for(const failure_reason of ['invented','',{},'https://example.invalid/?key=secret']){
    assert.equal(validLearningRun({...base,outcome:'failed',failure_reason}),false);
    assert.equal(learningRunTrace({...base,outcome:'failed',failure_reason}).failure,'失败原因：未知（未记录）。');
  }
  for(const outcome of ['running','empty','proposed','capacity'])assert.equal(validLearningRun({...base,outcome,failure_reason:'model'}),false);
});

test('document-authority and source-window rejections render without invalidating activity',async()=>{
  const labels={doc_authority:'与授权文档冲突',source_window_empty:'原文窗口为空',source_window_kind:'原文来源类型无效',
    source_window_binding:'原文来源绑定不一致',source_window_invalid:'原文窗口未通过校验'};
  const items=Object.keys(labels).map((reason,index)=>({...base,id:`reject_${index}`,diagnostics:{...diagnostic,candidates:1,rejected:{[reason]:1}}}));
  const env=harness(async()=>ok({available:true,items,next_cursor:null}));await env.controller.refresh();
  assert.equal(env.controller.state.stale,false);
  assert.equal(env.controller.state.items.length,items.length);
  const text=env.doc.getElementById('notify-learning-list').textContent;
  for(const label of Object.values(labels))assert.ok(text.includes(`${label}1`),label);
  assert.doesNotMatch(text,/失败原因/);
});

test('malformed failure causes preserve the last activity page without showing raw errors',async()=>{
  let item={...base,outcome:'failed',failure_reason:'timeout'};
  const env=harness(async()=>ok({available:true,items:[item],next_cursor:null}));await env.controller.refresh();
  item={...item,failure_reason:'secret-provider-body'};await env.controller.refresh();
  assert.equal(env.controller.state.stale,true);
  assert.equal(env.controller.state.items[0].failure_reason,'timeout');
  const text=env.doc.getElementById('notify-learning-list').textContent;
  assert.match(text,/失败原因：整理超时/);assert.doesNotMatch(text,/secret-provider-body/);
});
