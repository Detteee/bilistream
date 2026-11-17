import test from 'node:test';
import assert from 'node:assert/strict';
import { knowledgeSourceRules, knowledgeSourceRows, sourceUsage, knowledgeDraft, knowledgeDraftBody,
  knowledgeDraftFromResponse, knowledgeDraftDirty, knowledgeDraftProblem, sourceMapsMatch,
  knowledgeDownloadPath, filterKnowledgeSources } from '../src/js/notify-llm-knowledge-view.js';
import { llmView, llmPatch, llmPatchMatches } from '../src/js/notify-llm-view.js';

test('explicit current source modes round trip without old preference synthesis',()=>{
  const rules={'pack:p1':{reply:'priority_excerpt',caption:true},doc:{reply:'off',caption:false}};
  const view=llmView({revision:7,config:{llm:{knowledge_sources:rules}}});
  assert.deepEqual(knowledgeSourceRules(view),rules);
  const patch=llmPatch({knowledgeSources:rules});assert.equal(llmPatchMatches(patch,{...patch}),true);
  assert.deepEqual(knowledgeSourceRules({knowledgeSources:null,knowledgePreferPacks:['old']}),{});
  assert.deepEqual(sourceUsage(rules,'imported','p1'),{reply:'priority_excerpt',caption:true});
  assert.deepEqual(knowledgeSourceRules({...view,knowledgeSources:{}}),{});
});

test('source rows distinguish a pack rule, inherited file and explicit file override',()=>{
  const view={packs:[{id:'p1',title:'常用说明'}],knowledge:[{id:'d1',title:'FAQ',filename:'faq.md',source_pack:'p1',kind:'document',scope_summary:'全部助手群'},{id:'d2',filename:'梗词.md',source_pack:'',kind:'glossary'}]};
  let rules={'pack:p1':{reply:'priority_excerpt',caption:true},d2:{reply:'on_demand',caption:false}};
  const rows=knowledgeSourceRows(view,rules);
  assert.equal(rows.find(row=>row.key==='d1').inherited,true);
  assert.equal(rows.find(row=>row.key==='d1').usage.caption,true);
  rules={...rules,d1:{reply:'off',caption:false}};
  const overridden=knowledgeSourceRows(view,rules).find(row=>row.key==='d1');
  assert.equal(overridden.inherited,false);assert.equal(overridden.usage.reply,'off');
  assert.equal(rows.find(row=>row.key==='d2').kind,'梗词文档');
});

test('missing sources remain visible until explicitly removed and recover when their content returns',()=>{
  const view={packs:[],knowledge:[]};
  const rules={removed:{reply:'off',caption:false},'pack:waiting':{reply:'priority_excerpt',caption:true}};
  const rows=knowledgeSourceRows(view,rules);
  assert.deepEqual(rows.map(row=>row.key),['removed','pack:waiting']);
  assert.ok(rows.every(row=>row.missing));
  assert.deepEqual(rows[0].usage,{reply:'off',caption:false});
  assert.deepEqual(rows[1].usage,{reply:'priority_excerpt',caption:true});
  view.packs=[{id:'waiting',title:'同步完成的知识包'}];
  view.knowledge=[{id:'removed',title:'同步完成的文档',kind:'document'}];
  const recovered=knowledgeSourceRows(view,rules);
  assert.ok(recovered.every(row=>!row.missing));
  assert.equal(recovered.find(row=>row.key==='removed').usage.reply,'off');
  assert.equal(recovered.find(row=>row.key==='pack:waiting').usage.caption,true);
  assert.equal(Object.keys(rules).length,2);
});

test('source catalogue search combines type with filename, scope and unavailable identifiers',()=>{
  const view={packs:[{id:'p1',title:'活动资料'}],knowledge:[
    {id:'d1',title:'活动安排',filename:'schedule.MD',kind:'document',scope_summary:'测试群'},
    {id:'d2',title:'群聊词语',filename:'词语.md',kind:'glossary',scope_summary:'全部助手群'},
  ]};
  const rules={missing:{reply:'off',caption:false}};
  const rows=knowledgeSourceRows(view,rules);
  assert.deepEqual(filterKnowledgeSources(rows,'documents','SCHEDULE').map(row=>row.key),['d1']);
  assert.deepEqual(filterKnowledgeSources(rows,'documents','测试群').map(row=>row.key),['d1']);
  assert.deepEqual(filterKnowledgeSources(rows,'glossary','活动'),[]);
  assert.deepEqual(filterKnowledgeSources(rows,'all','missing').map(row=>row.key),['missing']);
  assert.equal(Object.keys(rules).length,1);
});

test('full text is preserved in drafts and a changed revision is sent only for existing files',()=>{
  const text='# 梗词\n\nOTBN = 原文\n';
  const draft=knowledgeDraftFromResponse({data:{document:{id:'k1',revision:4,title:'梗词',filename:'梗词.md',kind:'glossary',scope:{local_ids:[3]}},body:text}});
  assert.equal(knowledgeDraftDirty(draft),false);
  assert.equal(knowledgeDraftBody(draft).body,text);assert.equal(knowledgeDraftBody(draft).expected_revision,4);
  draft.body+='新词 = 新含义\n';assert.equal(knowledgeDraftDirty(draft),true);
  const fresh=knowledgeDraft('glossary');assert.equal('expected_revision' in knowledgeDraftBody(fresh),false);
  assert.equal(knowledgeDraftProblem(fresh),'');assert.ok(fresh.body.split('\n').filter(Boolean).every(line=>line.startsWith('#')),'template must not introduce placeholder facts');
  assert.equal(knowledgeDraftFromResponse({data:{document:{id:'k1'}}}),null);
});

test('UTF-8 file quota, empty scopes and opaque download paths use the document contract',()=>{
  const draft=knowledgeDraft();draft.body='说明';
  assert.equal(knowledgeDraftProblem(draft),'');
  draft.scope='';assert.match(knowledgeDraftProblem(draft),/选择/);
  draft.scope='all';draft.body='汉'.repeat(180000);assert.match(knowledgeDraftProblem(draft),/512 KiB/);
  assert.equal(knowledgeDownloadPath('id with /'),'\/api/notify/llm/knowledge/id%20with%20%2F/file');
  assert.equal(sourceMapsMatch({k:{reply:'off',caption:false}},{k:{reply:'off'}}),true);
});
