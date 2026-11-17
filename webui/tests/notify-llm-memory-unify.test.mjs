import test from 'node:test';
import assert from 'node:assert/strict';
import { SHARED_METADATA } from './shared-settings-fixture.mjs';

if (!globalThis.document) globalThis.document = { addEventListener() {} };

const {
  IDS, LLM_MEMORY_DEFAULTS, llmView, memoryRows, memoryClearPath,
  memoryKnobsPatch, normalizeMemoryKnobs,
  memoryDeletePrecondition, memoryClearPrecondition, memoryPage, memoryRowKey,
} = await import('../src/js/notify-llm-view.js');
const { bindCards, createCardsState, renderMemoryKnobsInto } = await import('../src/js/notify-llm-cards.js');

class Element {
  constructor() { this.children = []; this.dataset = {}; this.listeners = new Map(); this.value = ''; this.disabled = false; this._text = ''; }
  set textContent(value) { this._text = String(value); this.children = []; }
  get textContent() { return this._text + this.children.map(child => child.textContent).join(''); }
  append(...children) { this.children.push(...children); }
  replaceChildren(...children) { this.children = children; this._text = ''; }
  setAttribute() {}
  addEventListener(event, callback) { this.listeners.set(event, callback); }
}
const doc = { createElement: () => new Element() };
const elements = () => Object.fromEntries(Object.keys(IDS).filter(key => key.startsWith('memory')).map(key => [key, new Element()]));
const facts = [
  { id: '1111111111111111', local_id: 1, group: '茶馆', text: '周五看联动', at: 30 },
  { id: '2222222222222222', local_id: 2, group: '夜聊', text: '下周见', at: 10 },
];
const members = [{ key: 'opaque-key', local_id: 1, group: '茶馆', label: '测试成员甲', notes:[{id:'note',revision:1,text:'喜欢喝茶',enabled:true,at:20}],memory_revision:2,memory_generation:1,selection:{domain:null,origin:null},at:20 }];
const memoryEditor = els => els.memoryDetail.children[0].children[0].children[3];

test('old writer keys are ignored and real context values survive a partial patch', () => {
  const raw = { room_lines: 22, room_chars: 3000, short_turns: 8, window_summary: { enabled: true }, extract: { enabled: true } };
  const normalized = normalizeMemoryKnobs(raw);
  assert.deepEqual(Object.keys(normalized), Object.keys(LLM_MEMORY_DEFAULTS));
  assert.equal(normalized.room_lines, 22);
  assert.equal(normalized.window_summary, undefined);
  assert.equal(normalized.extract, undefined);
  const patch = memoryKnobsPatch({ importance_default: 4 }, raw);
  assert.equal(patch.room_chars, 3000);
  assert.equal(patch.short_turns, 8);
  assert.equal(patch.importance_default, undefined);
  const view = llmView({ config: { llm: { memory: raw } }, llm: { memory_summary_stats: { ok: 99 } } });
  assert.equal(view.memoryKnobs.room_lines, 22);
  assert.equal(view.memorySummaryStats, undefined);
});

test('member list filters explicit notes by group, text and observed names while ignoring retired events',()=>{
  assert.deepEqual(memoryRows(members).map(row=>row.kind),['member']);assert.equal(memoryRows(members,{group:'1'}).length,1);assert.equal(memoryRows(members,{kind:'member'})[0].text,'喜欢喝茶');assert.equal(memoryRows(members,{query:'测试成员甲'})[0].kind,'member');assert.equal(memoryRows(members,{group:'2'}).length,0);
  assert.equal(memoryRows([{local_id:1,key:'old',facts:'旧自动内容'}],{kind:'content'}).length,0);
});

test('member deletion requires captured revision/generation and uses only the selected origin',()=>{
  const origin={kind:'bili_room',room_id:7,binding:'room'};const domain={kind:'qq_group',local_id:1,binding:'a'.repeat(64)};const row=memoryRows([{...members[0],domain,selection:{domain,origin,legacy:true,include_learned:true},origin}])[0];
  const url=new URL(memoryDeletePrecondition('/api/notify/llm/members?local_id=1&key=member',row),'http://localhost');
  assert.deepEqual(JSON.parse(url.searchParams.get('selection')),{domain,origin});assert.equal(url.searchParams.get('expected_revision'),'2');assert.equal(url.searchParams.get('expected_generation'),'1');assert.equal(url.searchParams.has('expected_knowledge_receipt'),false);assert.throws(()=>memoryDeletePrecondition('/api/notify/llm/members',{}),/重新读取/);
  assert.deepEqual(Object.fromEntries(new URL(memoryClearPrecondition(memoryClearPath(1),{memory_revision:2}),'http://localhost').searchParams),{local_id:'1',all:'true',expected_revision:'2'});
  assert.throws(()=>memoryClearPrecondition(memoryClearPath(null),{}),/重新读取/);
  assert.equal(memoryClearPath(1),'/api/notify/llm/memory?local_id=1&all=true');assert.equal(memoryClearPath(null),'/api/notify/llm/memory?all=true');
});

test('filtered rendering keeps the shared list and delegates the correct row kind', () => {
  const state = createCardsState();
  const deleted = [];
  state.memoryFilters = { group: '1', kind: 'member', query: '茶' };
  const cards = bindCards(state, { deleteMember: (...args) => deleted.push(args) });
  const els = elements();
  cards.renderMemoryInto(doc, els, { sharedEdit:SHARED_METADATA, memory: facts, memberProfiles: members, participation: { groups: [{ local_id: 1, label: '茶馆', memory: { outcome: 'ok', episodes: 1, members: 1 } }] } });
  assert.equal(els.memoryGroups.children.length, 1);
  assert.match(els.memoryDetail.textContent, /人工备注茶馆 · 测试成员甲删除成员资料改称呼保存称呼喜欢喝茶/);
  assert.ok(!els.memoryGroups.textContent.includes('opaque-key'));
  assert.equal(els.memoryClear.textContent, '清空这个群');
  assert.equal(els.memoryCount.textContent, '1 条备注');
  assert.equal(els.memoryPageLabel.textContent, '1 条匹配 · 第 1 / 1 页');
  els.memoryDetail.children[0].children[0].children[2].listeners.get('click')();
  assert.equal(deleted[0][0],1);assert.deepEqual(deleted[0][3].selection,{domain:null,origin:null});assert.deepEqual(deleted[0][4],SHARED_METADATA.binding);
  state.memoryFilters.query = '不存在';
  cards.renderMemoryInto(doc, els, { memory: facts, memberProfiles: members });
  assert.equal(els.memoryEmpty.hidden, false);
  assert.match(els.memoryEmpty.textContent, /没有匹配/);
  assert.equal(els.memoryClear.disabled, false, 'group clear covers the whole group regardless of the text filter');
});

test('short context controls render saved budgets and background status uses plain copy', () => {
  const els = elements();
  renderMemoryKnobsInto(doc, els, { ready: true, memoryKnobs: { room_lines: 20, room_chars: 2800, short_turns: 4 } });
  assert.equal(els.memoryRoomLines.value, '20');
  assert.equal(els.memoryRoomChars.value, '2800');
  assert.equal(els.memoryShortTurns.value, '4');
  assert.equal(els.memoryRoomLines.disabled, false);
});

test('member name drafts keep their own CAS through filtering and later platform names', async () => {
  const state=createCardsState();const submitted=[];
  const cards=bindCards(state,{editMemberName:async(...args)=>{submitted.push(args);return false;}});
  const els=elements();
  const current={sharedEdit:SHARED_METADATA,memory:[],memberProfiles:[{...members[0],names:{revision:4,preferred:{value:'已保存称呼'}}}]};
  cards.renderMemoryInto(doc,els,current);
  const editor=memoryEditor(els);
  const input=editor.children[1];input.value='未保存称呼';input.listeners.get('input')();
  cards.renderMemoryInto(doc,els,current);
  const retained=memoryEditor(els);
  assert.equal(retained.children[1].value,'未保存称呼');
  await retained.children[2].listeners.get('click')();
  assert.deepEqual(submitted,[[1,'opaque-key','未保存称呼',4]]);
  current.memberProfiles[0].names={revision:5,preferred:{value:'后续人工改名'}};
  cards.renderMemoryInto(doc,els,current);
  const conflicted=memoryEditor(els);
  assert.equal(conflicted.children[1].value,'未保存称呼');
  assert.equal(conflicted.children[2].disabled,true);
  assert.match(conflicted.textContent,/后续人工改名/);
  assert.equal(state.memberNameDrafts.get('1:opaque-key').revision,4);
});

test('member pending scopes retain distinct identities through filtering without repainting input', () => {
  const state=createCardsState();const cards=bindCards(state);const els=elements();const events=[];
  for(const [key,element] of Object.entries(els))element.id=IDS[key];
  const find=(element,id)=>element.id===id?element:element.children.map(child=>find(child,id)).find(Boolean);
  const memoryDoc={...doc,dispatchEvent:event=>events.push(event),getElementById:id=>Object.values(els).map(element=>find(element,id)).find(Boolean)};
  const current={sharedEdit:SHARED_METADATA,memory:[],memberProfiles:[1,2].map(local_id=>({...members[0],local_id,group:'同名群',names:{revision:4,preferred:{value:'同名成员'}}}))};
  const scope=id=>events.findLast(event=>event.detail.id===id)?.detail;
  cards.renderMemoryInto(memoryDoc,els,current);
  const input=memoryDoc.getElementById('notify-llm-member-name-1%3Aopaque-key');
  memoryDoc.activeElement=input;input.value='private first draft';input.listeners.get('input')();
  assert.equal(memoryDoc.getElementById(input.id),input);assert.equal(memoryDoc.activeElement,input);
  assert.equal(scope('qq-name-1%3Aopaque-key').state,'dirty');
  assert.equal(scope('qq-name-1%3Aopaque-key').target,input.id);
  els.memoryGroups.children[1].listeners.get('click')();
  const second=memoryDoc.getElementById('notify-llm-member-name-2%3Aopaque-key');
  second.value='private second draft';second.listeners.get('input')();
  assert.equal(scope('qq-name-2%3Aopaque-key').state,'dirty');
  assert.ok(!JSON.stringify(events).includes('private first draft'));
  assert.ok(!JSON.stringify(events).includes('private second draft'));
  state.memoryFilters.query='no match';cards.renderMemoryInto(memoryDoc,els,current);
  assert.equal(els.memoryGroups.children.length,0);
  assert.equal(scope('qq-name-1%3Aopaque-key').state,'dirty');
  assert.equal(scope('qq-name-1%3Aopaque-key').target,IDS.memoryFilterGroup);
  assert.match(scope('qq-name-1%3Aopaque-key').detail,/筛选/);
  state.memberNameDrafts.get('1:opaque-key').pending=true;
  cards.publishMemoryScopes(memoryDoc,current);
  assert.equal(scope('qq-name-1%3Aopaque-key').state,'pending');
  state.memoryFilters.query='';
  current.memberProfiles[0].names={revision:5,preferred:{value:'different server name'}};
  cards.renderMemoryInto(memoryDoc,els,current);
  assert.equal(scope('qq-name-1%3Aopaque-key').state,'pending');
  assert.equal(state.memberNameDrafts.get('1:opaque-key').revision,4);
  current.memberProfiles[0].names.preferred.value='private first draft';
  cards.renderMemoryInto(memoryDoc,els,current);
  assert.equal(scope('qq-name-1%3Aopaque-key').state,'clean');
  assert.equal(scope('qq-name-2%3Aopaque-key').state,'dirty');
  const originalConfirm=globalThis.confirm;globalThis.confirm=()=>true;
  try{
    const editor=memoryEditor(els);
    editor.children.find(child=>child.textContent==='载入已保存称呼').listeners.get('click')();
    assert.equal(scope('qq-name-2%3Aopaque-key').state,'clean');
  }finally{if(originalConfirm===undefined)delete globalThis.confirm;else globalThis.confirm=originalConfirm;}
});

test('nickname-only identities stay out of the default content list and remain discoverable', () => {
  const state=createCardsState();const cards=bindCards(state);const els=elements();
  const profiles=Array.from({length:6},(_,index)=>({...members[0],key:`member-${index}`,label:`示例成员 ${index+1}`,facts:'',notes:[]}));
  const current={memory:[],memberProfiles:profiles};
  cards.renderMemoryInto(doc,els,current);
  assert.equal(els.memoryGroups.children.length,0);
  assert.equal(els.memorySummary.textContent,'称呼记录 6 份 · 人工备注 0 条');
  assert.equal(els.memoryCount.textContent,'0 条备注');
  assert.equal(els.memoryShowAll.hidden,false);
  assert.match(els.memoryEmpty.textContent,/已有称呼记录/);
  assert.ok(!els.memoryGroups.textContent.includes('暂无备注'));
  state.memoryFilters.kind='names';
  cards.renderMemoryInto(doc,els,current);
  assert.equal(els.memoryGroups.children.length,6);
  assert.equal(els.memoryDetail.children.length,1);
  assert.match(els.memoryDetail.textContent,/这里只记录了称呼/);
  assert.equal(memoryRows(profiles,{kind:'member'}).length,0);
});

test('200-member browsing is bounded, searchable and preserves the original selected name draft across pages', () => {
  const state=createCardsState();const cards=bindCards(state);const els=elements();
  const profiles=Array.from({length:200},(_,index)=>({...members[0],key:`member-${index}`,label:`示例成员 ${index+1}`,at:200-index,names:{revision:7}}));
  const current={memory:[],memberProfiles:profiles};
  cards.renderMemoryInto(doc,els,current);
  assert.equal(els.memoryGroups.children.length,25);
  assert.equal(els.memoryDetail.children.length,1);
  assert.equal(els.memoryPageLabel.textContent,'200 条匹配 · 第 1 / 8 页');
  const input=memoryEditor(els).children[1];input.value='保留的称呼草稿';input.listeners.get('input')();
  state.memoryPage=7;cards.renderMemoryInto(doc,els,current);
  assert.equal(els.memoryGroups.children.length,25);
  assert.match(els.memoryGroups.textContent,/示例成员 200/);
  assert.match(els.memoryDetail.textContent,/选择一条记录/);
  state.memoryPage=0;cards.renderMemoryInto(doc,els,current);
  assert.equal(memoryEditor(els).children[1].value,'保留的称呼草稿');
  assert.equal(state.memberNameDrafts.get('1:member-0').revision,7);
  const page=memoryPage(profiles,{query:'示例成员 200'},99);
  assert.equal(page.page,0);assert.equal(page.pages,1);assert.equal(page.rows[0].key,'member-199');
});

test('same-key source rows stay separate and deletion uses only the selected origin',()=>{
  const first={...members[0],notes:[{text:'QQ 来源备注',enabled:true}],name_editable:false,origin:{kind:'qq_group',local_id:1,binding:'first'}};first.selection={domain:null,origin:first.origin};
  const second={...first,notes:[{text:'Bili 来源备注',enabled:true}],origin:{kind:'bili_room',room_id:10,binding:'second'}};second.selection={domain:null,origin:second.origin};
  const rows=memoryRows([first,second]);assert.notEqual(memoryRowKey(rows[0]),memoryRowKey(rows[1]));
  const state=createCardsState();const deleted=[];const cards=bindCards(state,{deleteMember:(...args)=>deleted.push(args)});const els=elements();cards.renderMemoryInto(doc,els,{memberProfiles:[first,second]});
  assert.equal(els.memoryGroups.children.length,2);els.memoryGroups.children[1].listeners.get('click')();assert.match(els.memoryDetail.textContent,/Bili 来源备注/);els.memoryDetail.children[0].children[0].children[2].listeners.get('click')();assert.deepEqual(deleted[0][3].selection,{domain:null,origin:second.origin});assert.equal(els.memorySummary.textContent,'称呼记录 0 份 · 人工备注 2 条');
});

test('a saving name locks only its own editor and cannot be changed by a stale input event', () => {
  const state=createCardsState();const cards=bindCards(state);const els=elements();
  const current={memory:[],memberProfiles:[{...members[0],names:{revision:4}}]};
  cards.renderMemoryInto(doc,els,current);
  const draft=state.memberNameDrafts.get('1:opaque-key');draft.name='正在保存的称呼';draft.dirty=true;draft.saving=true;
  cards.renderMemoryInto(doc,els,current);
  const editor=memoryEditor(els);assert.equal(editor.children[1].readOnly,true);assert.equal(editor.children[2].disabled,true);
  editor.children[1].value='迟到的输入';editor.children[1].listeners.get('input')();
  assert.equal(draft.name,'正在保存的称呼');
  assert.equal(els.memorySearch.disabled,false);
});

test('a disappearing QQ group never silently widens the memory clear scope', () => {
  const state=createCardsState();const cards=bindCards(state);const els=elements();
  state.memoryFilters={group:'2',kind:'content',query:''};
  cards.renderMemoryInto(doc,els,{memberProfiles:[...members,{...members[0],local_id:2}]});
  assert.equal(els.memoryClear.textContent,'清空这个群');assert.equal(els.memoryClear.disabled,false);
  cards.renderMemoryInto(doc,els,{memberProfiles:members});
  assert.equal(state.memoryFilters.group,'2');assert.equal(els.memoryFilterGroup.value,'2');
  assert.equal(els.memoryClear.textContent,'清空这个群');assert.equal(els.memoryClear.disabled,true);
  assert.equal(els.memoryGroups.children.length,0);
});

test('missing member deletion scope is never reconstructed from display origin, and explicit null stays null',()=>{
  const origin={kind:'qq_group',local_id:1,binding:'fixture'};
  const [missing]=memoryRows([{...members[0],origin,selection:undefined}]);assert.equal(missing.selection,null);
  for(const selection of [{origin:null},{domain:null},{},{domain:undefined,origin:null},{domain:null,origin:undefined}])assert.equal(memoryRows([{...members[0],selection}])[0].selection,null);
  const [explicit]=memoryRows([{...members[0],origin,selection:{domain:null,origin:null}}]);assert.deepEqual(explicit.selection,{domain:null,origin:null});
  const els=elements();const cards=bindCards(createCardsState());cards.renderMemoryInto(doc,els,{memberProfiles:[missing]});assert.equal(els.memoryDetail.children[0].children[0].children[2].disabled,true);
});


test('same member and origin in different QQ domains stay separate and delete only the selected full scope',()=>{
  const origin={kind:'bili_room',room_id:10,binding:'room'};
  const entry=(binding,text,current_domain)=>{const domain={kind:'qq_group',local_id:1,binding};return {...members[0],domain,origin,current_domain,name_editable:false,notes:[{text,enabled:true}],selection:{domain,origin}};};
  const profiles=[entry('a'.repeat(64),'当前关联备注',true),entry('b'.repeat(64),'原关联备注',false)];
  const rows=memoryRows(profiles);assert.notEqual(memoryRowKey(rows[0]),memoryRowKey(rows[1]));
  const deleted=[];const els=elements();const cards=bindCards(createCardsState(),{deleteMember:(...args)=>deleted.push(args)});
  cards.renderMemoryInto(doc,els,{sharedEdit:SHARED_METADATA,memberProfiles:profiles});
  assert.equal(els.memoryGroups.children.length,2);els.memoryGroups.children[1].listeners.get('click')();
  assert.match(els.memoryDetail.textContent,/原群关联.*原关联备注/);
  els.memoryDetail.children[0].children[0].children[2].listeners.get('click')();
  const url=new URL(memoryDeletePrecondition('/api/notify/llm/members?local_id=1&key=member',deleted[0][3]),'http://localhost');
  assert.deepEqual(JSON.parse(url.searchParams.get('selection')),profiles[1].selection);
});
