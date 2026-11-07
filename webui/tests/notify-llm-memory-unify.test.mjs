import test from 'node:test';
import assert from 'node:assert/strict';
import { SHARED_METADATA } from './shared-settings-fixture.mjs';

if (!globalThis.document) globalThis.document = { addEventListener() {} };

const {
  IDS, LLM_MEMORY_DEFAULTS, llmView, memoryRows, memoryDeletePath, memoryClearPath,
  memoryKnobsPatch, memoryStatusLine, normalizeMemoryKnobs,
  memoryDeletePrecondition, memoryPage, memoryRowKey,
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
const members = [{ key: 'opaque-key', local_id: 1, group: '茶馆', label: '阿茶', facts: '喜欢喝茶', at: 20 }];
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
  assert.equal(patch.importance_default, 4);
  const view = llmView({ config: { llm: { memory: raw } }, llm: { memory_summary_stats: { ok: 99 } } });
  assert.equal(view.memoryKnobs.room_lines, 22);
  assert.equal(view.memorySummaryStats, undefined);
});

test('one list filters both kinds by group, type, text and member nickname', () => {
  assert.deepEqual(memoryRows(facts, members).map(row => row.kind), ['episode', 'member', 'episode']);
  assert.equal(memoryRows(facts, members, { group: '1' }).length, 2);
  assert.equal(memoryRows(facts, members, { kind: 'member' })[0].text, '喜欢喝茶');
  assert.equal(memoryRows(facts, members, { query: '阿茶' })[0].kind, 'member');
  assert.equal(memoryRows(facts, members, { query: ' 夜聊 ' })[0].local_id, 2);
  assert.equal(memoryRows(facts, members, { group: '2', query: '茶' }).length, 0);
  assert.equal(memoryRows(facts, members, { kind: 'episode', query: '联动' })[0].id, facts[0].id);
});

test('row deletion and explicit full-memory clearing use distinct typed URLs', () => {
  assert.equal(memoryDeletePath(1, facts[0].id), '/api/notify/llm/memory?local_id=1&id=1111111111111111');
  assert.equal(memoryClearPath(1), '/api/notify/llm/memory?local_id=1&all=true');
  assert.equal(memoryClearPath(null), '/api/notify/llm/memory?all=true');
  assert.equal(memoryDeletePath(1), '/api/notify/llm/memory?local_id=1');
});

test('filtered rendering keeps the shared list and delegates the correct row kind', () => {
  const state = createCardsState();
  const deleted = [];
  state.memoryFilters = { group: '1', kind: 'member', query: '茶' };
  const cards = bindCards(state, { deleteMember: (...args) => deleted.push(args) });
  const els = elements();
  cards.renderMemoryInto(doc, els, { sharedEdit:SHARED_METADATA, memory: facts, memberProfiles: members, participation: { groups: [{ local_id: 1, label: '茶馆', memory: { outcome: 'ok', episodes: 1, members: 1 } }] } });
  assert.equal(els.memoryGroups.children.length, 1);
  assert.match(els.memoryDetail.textContent, /群友备注茶馆 · 阿茶删除改称呼保存称呼喜欢喝茶/);
  assert.ok(!els.memoryGroups.textContent.includes('opaque-key'));
  assert.equal(els.memoryClear.textContent, '清空这个群');
  assert.equal(els.memoryCount.textContent, '2 条内容');
  assert.equal(els.memoryPageLabel.textContent, '1 条匹配 · 第 1 / 1 页');
  assert.match(els.memoryStatus.textContent, /已整理 1 条群里的事 · 1 份群友备注/);
  els.memoryDetail.children[0].children[0].children[2].listeners.get('click')();
  assert.deepEqual(deleted, [[1, 'opaque-key', '阿茶', undefined, SHARED_METADATA.binding]]);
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
  assert.equal(memoryStatusLine({ outcome: 'running' }), '正在整理群聊');
  assert.match(memoryStatusLine({ outcome: 'failed' }), /自动重试/);
  assert.equal(memoryStatusLine({ pending: 6 }), '已积累 6 条新消息');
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

test('pending memory cleanup remains visible after settings readback without inventing a completed clear', () => {
  const state=createCardsState();const cards=bindCards(state);const els=elements();
  const view=llmView({config:{llm:{}},llm:{memory:[],members:[],memory_cleanup_pending:true}});
  assert.equal(view.memoryCleanupPending,true);
  cards.renderMemoryInto(doc,els,view);
  assert.equal(els.memoryStatus.hidden,false);
  assert.match(els.memoryStatus.textContent,/关联知识清理待完成/);
});

test('learned memory rows preserve typed deletion id and captured revision through normalization and filters', () => {
  const learned={local_id:1,id:`le_${'a'.repeat(64)}`,text:'新学习事件',memory_revision:8,memory_generation:3,status:'candidate'};
  const row=memoryRows([learned],[],{query:'新学习'})[0];
  assert.equal(row.memory_revision,8);assert.equal(row.memory_generation,3);assert.equal(row.status,'candidate');
  assert.equal(memoryDeletePrecondition(memoryDeletePath(1,row.id),row),`/api/notify/llm/memory?local_id=1&id=${learned.id}&expected_revision=8&expected_generation=3`);
  const legacy=memoryRows([{local_id:1,id:'1111111111111111',text:'旧事件',memory_revision:null,memory_generation:null}],[])[0];
  const repeated=memoryRows([legacy],[])[0];
  assert.equal(repeated.memory_revision,null);assert.equal(repeated.memory_generation,null);
  assert.equal(memoryDeletePrecondition(memoryDeletePath(1,repeated.id),repeated),'/api/notify/llm/memory?local_id=1&id=1111111111111111');
  const selection={legacy:false,legacy_origin:null,audience:{kind:'member',domain:{kind:'qq_group',local_id:1,binding:'binding'},origin:{kind:'bili_room',room_id:7,binding:'room'},key:'same-key'},include_learned:true};
  const selected=memoryRows([],[{local_id:1,key:'same-key',facts:'选中的备注',name_editable:false,memory_revision:9,memory_generation:4,knowledge_receipt:'c'.repeat(64),learned_ids:Array.from({length:4096},(_,index)=>`le_${String(index).padStart(64,'0')}`),selection}])[0];
  const path=memoryDeletePrecondition('/api/notify/llm/members?local_id=1&key=same-key',selected);
  assert.deepEqual(JSON.parse(new URL(path,'http://localhost').searchParams.get('selection')),selection);
  assert.ok(path.length<1500);assert.ok(!path.includes('learned_ids'));
  assert.equal(new URL(path,'http://localhost').searchParams.get('expected_knowledge_receipt'),'c'.repeat(64));
  const view=llmView({config:{llm:{}},llm:{memory_stamp:{memory_revision:9,memory_generation:4,knowledge_receipt:'c'.repeat(64)}}});
  assert.equal(new URL(memoryDeletePrecondition(memoryClearPath(null),view.memoryStamp),'http://localhost').searchParams.get('expected_knowledge_receipt'),'c'.repeat(64));
  const cards=bindCards(createCardsState(),{});const els=elements();
  cards.renderMemoryInto(doc,els,{memory:[],memberProfiles:[selected]});
  assert.ok(!els.memoryDetail.textContent.includes('改称呼'));
});

test('nickname-only identities stay out of the default content list and remain discoverable', () => {
  const state=createCardsState();const cards=bindCards(state);const els=elements();
  const profiles=Array.from({length:6},(_,index)=>({...members[0],key:`member-${index}`,label:`示例成员 ${index+1}`,facts:''}));
  const current={memory:[],memberProfiles:profiles};
  cards.renderMemoryInto(doc,els,current);
  assert.equal(els.memoryGroups.children.length,0);
  assert.equal(els.memorySummary.textContent,'称呼记录 6 份 · 含备注 0 份 · 事件 0 条');
  assert.equal(els.memoryCount.textContent,'0 条内容');
  assert.equal(els.memoryShowAll.hidden,false);
  assert.match(els.memoryEmpty.textContent,/已有称呼记录/);
  assert.ok(!els.memoryGroups.textContent.includes('暂无备注'));
  state.memoryFilters.kind='names';
  cards.renderMemoryInto(doc,els,current);
  assert.equal(els.memoryGroups.children.length,6);
  assert.equal(els.memoryDetail.children.length,1);
  assert.match(els.memoryDetail.textContent,/这里只记录了称呼/);
  assert.equal(memoryRows([],profiles,{kind:'member'}).length,0);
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
  const page=memoryPage([],profiles,{query:'示例成员 200'},99);
  assert.equal(page.page,0);assert.equal(page.pages,1);assert.equal(page.rows[0].key,'member-199');
});

test('same-key source rows stay separate and deletion uses only the selected audience', () => {
  const first={...members[0],facts:'QQ 来源备注',memory_revision:8,memory_generation:2,name_editable:false,
    origin:{kind:'qq_group',local_id:1,binding:'first'},selection:{legacy:false,audience:{kind:'member',key:'opaque-key',origin:{kind:'qq_group',local_id:1,binding:'first'}}}};
  const second={...first,facts:'Bili 来源备注',origin:{kind:'bili_room',room_id:10,binding:'second'},selection:{legacy:false,audience:{kind:'member',key:'opaque-key',origin:{kind:'bili_room',room_id:10,binding:'second'}}}};
  const state=createCardsState();const deleted=[];const cards=bindCards(state,{deleteMember:(...args)=>deleted.push(args)});const els=elements();
  const rows=memoryRows([],[first,second]);assert.notEqual(memoryRowKey(rows[0]),memoryRowKey(rows[1]));
  cards.renderMemoryInto(doc,els,{memory:[],memberProfiles:[first,second]});
  assert.equal(els.memoryGroups.children.length,2);
  els.memoryGroups.children[1].listeners.get('click')();
  assert.match(els.memoryDetail.textContent,/Bili 来源备注/);
  els.memoryDetail.children[0].children[0].children[2].listeners.get('click')();
  assert.deepEqual(deleted[0][3].selection,second.selection);
  assert.equal(els.memorySummary.textContent,'称呼记录 0 份 · 含备注 2 份 · 事件 0 条');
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
  cards.renderMemoryInto(doc,els,{memory:facts,memberProfiles:members});
  assert.equal(els.memoryClear.textContent,'清空这个群');assert.equal(els.memoryClear.disabled,false);
  cards.renderMemoryInto(doc,els,{memory:facts.filter(row=>row.local_id===1),memberProfiles:members});
  assert.equal(state.memoryFilters.group,'2');assert.equal(els.memoryFilterGroup.value,'2');
  assert.equal(els.memoryClear.textContent,'清空这个群');assert.equal(els.memoryClear.disabled,true);
  assert.equal(els.memoryGroups.children.length,0);
});
