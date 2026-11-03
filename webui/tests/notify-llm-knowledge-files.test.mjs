import test from 'node:test';
import assert from 'node:assert/strict';
import { knowledgeSourceRules, knowledgeSourceRows, sourceUsage, knowledgeDraft, knowledgeDraftBody,
  knowledgeDraftFromResponse, knowledgeDraftDirty, knowledgeDraftProblem, sourceMapsMatch,
  knowledgeDownloadPath } from '../src/js/notify-llm-knowledge-view.js';

test('old pack/doc preferences become independent per-source reply and caption rules',()=>{
  const view={packs:[{id:'p1',title:'包一'},{id:'p2',title:'包二'}],knowledge:[{id:'uploaded',source_pack:'',kind:'document'},{id:'imported',source_pack:'p2',kind:'document'}],
    knowledgeSources:null,knowledgePreferPacks:['p1','missing-pack'],knowledgePreferDocs:['uploaded'],captionPreferPacks:['p2'],captionPreferDocs:['missing-doc']};
  const rules=knowledgeSourceRules(view);
  assert.deepEqual(rules['pack:p1'],{reply:'always',caption:false});
  assert.deepEqual(rules['pack:p2'],{reply:'off',caption:true});
  assert.deepEqual(rules.uploaded,{reply:'always',caption:false});
  assert.deepEqual(sourceUsage(rules,'imported','p2'),{reply:'off',caption:true});
  assert.equal(rules['pack:missing-pack'].reply,'always');assert.equal(rules['missing-doc'].caption,true);
});

test('source rows distinguish a pack rule, inherited file and explicit file override',()=>{
  const view={packs:[{id:'p1',title:'常用说明'}],knowledge:[{id:'d1',title:'FAQ',filename:'faq.md',source_pack:'p1',kind:'document',scope_summary:'全部助手群'},{id:'d2',filename:'梗词.md',source_pack:'',kind:'glossary'}]};
  let rules={'pack:p1':{reply:'always',caption:true},d2:{reply:'search',caption:false}};
  const rows=knowledgeSourceRows(view,rules);
  assert.equal(rows.find(row=>row.key==='d1').inherited,true);
  assert.equal(rows.find(row=>row.key==='d1').usage.caption,true);
  rules={...rules,d1:{reply:'off',caption:false}};
  const overridden=knowledgeSourceRows(view,rules).find(row=>row.key==='d1');
  assert.equal(overridden.inherited,false);assert.equal(overridden.usage.reply,'off');
  assert.equal(rows.find(row=>row.key==='d2').kind,'梗词文档');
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
