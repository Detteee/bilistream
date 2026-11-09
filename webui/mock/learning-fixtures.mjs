import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';

export const LEARNING_USAGE_FIXTURE_ID='lb_usage_canonical_001';
export const LEARNING_USAGE_FIXTURE_AT=Math.floor(Date.now()/60000)*60-7200;

export function createLearningFixture() {
  const value={kind:'knowledge',topic:'示例公开话题',predicate:'术语解释',text:'示例术语的旧解释',context:'示例公开讨论',audience:{kind:'global'},status:'observed',evidence_ids:['ev1'],valid_from:null,expires_at:null};
  const before={id:'le_example',revision:1,change_id:'lc_before',batch_id:'',created_at:100,updated_at:100,value};
  let current={...structuredClone(before),revision:2,change_id:'lc_change',updated_at:200,value:{...value,text:'示例术语的修订解释',context:'示例游戏术语讨论'}};
  const original={id:'lc_change',target_id:current.id,batch_id:'lb_example',at:200,author:'learning',before,after:structuredClone(current),reverts:null,reviewed_at:null};
  let changes=[original];let pending=false;let publication='current';let conflict=false;let characterConflict=false;const calls=[];
  let diagnostics=[{at:LEARNING_USAGE_FIXTURE_AT,scope:'bili_room:370627',batch_id:LEARNING_USAGE_FIXTURE_ID,reason:'covered',count:2},{at:LEARNING_USAGE_FIXTURE_AT,scope:'bili_room:370627',batch_id:LEARNING_USAGE_FIXTURE_ID,reason:'comparison_limited',count:1}];
  const characters={operation_epoch:1,cards:[
    {id:'deepseek.whale',name:'DeepSeek 鲸鱼',aliases:['鲸鱼'],description:'示例审核资料中的角色形象',source:'示例来源',version:'1'},
    {id:'vspo:kurumi_noah',name:'胡桃のあ',aliases:['胡桃诺娅'],description:'示例第三方角色',source:'示例人物资料',version:'1'},
  ],identity:'deepseek.whale',assets:[{file:`${createHash('sha256').update(readFileSync(new URL('../src/icon.png',import.meta.url))).digest('hex').slice(0,32)}.png`,name:'示例角色素材'}],associations:[]};
  const ok=data=>[200,{success:true,data:structuredClone(data)}];
  return {characters:()=>characters,route(method,path,body={}){
    if(path==='/mock/learning-stats')return ok(calls);
    if(path==='/mock/learning-control'){
      pending=body.pending===true;conflict=body.conflict===true;characterConflict=body.character_conflict===true;
      if(body.publication)publication=body.publication;
      if(body.deleted)current=null;
      if(body.diagnostics_reset)diagnostics=[];
      if(body.expression){
        current={id:'le_expression',revision:1,change_id:'lc_expression',batch_id:'',created_at:500,updated_at:500,value:{kind:'style',topic:'示例回应方式',predicate:'expression_sample',text:JSON.stringify({cue:'今天有点累',response:'先歇一会儿吧'}),context:'当人说累时',audience:{kind:'conversation',origin:{kind:'qq_group',local_id:1,binding:'a'.repeat(64)}},status:'candidate',evidence_ids:['ev_expression'],valid_from:null,expires_at:null}};
        changes=[{id:'lc_expression',target_id:current.id,batch_id:'',at:500,author:'learning',before:null,after:structuredClone(current),reverts:null,reviewed_at:null}];
      }
      return ok(null);
    }
    if(!path.startsWith('/api/notify/llm/learning'))return null;
    calls.push({method,path,body});
    if(path==='/api/notify/llm/learning/characters'){
      if(method==='GET')return ok(characters);
      if(method==='PUT'){
        if(body.operation_epoch!==characters.operation_epoch)return [409,{success:false,message:'角色管理版本已变化',data:{code:'operation_epoch_conflict'}}];
        const existing=characters.associations.find(row=>body.type==='persona'?row.association.type==='persona'&&row.association.persona_id===body.persona_id:row.association.type==='asset'&&row.file===body.file);
        if(characterConflict||body.expected_revision!==(existing?.entry.revision||0)){characterConflict=false;return [409,{success:false,message:'角色关联已变化',data:{code:'revision_conflict'}}];}
        const association=body.type==='persona'?{type:'persona',persona_id:body.persona_id,character_id:body.character_id}:{type:'asset',sha256:'a'.repeat(64),depicted:body.depicted,variant:body.variant,source:body.source,reference:body.reference};
        const saved={association,file:body.file,entry:{revision:(existing?.entry.revision||0)+1,value:{status:body.enabled?'user_confirmed':'disabled'}}};
        if(existing)characters.associations.splice(characters.associations.indexOf(existing),1,saved);else characters.associations.push(saved);
        if(body.type==='persona')characters.identity=body.character_id;
        return ok({entry:saved.entry});
      }
    }
    if(method==='GET'&&path==='/api/notify/llm/learning')return ok({changes:changes.map(change=>({...change,...change.after.value,revision:change.after.revision,before:undefined,after:undefined})),publication,diagnostics_scope:'current_process',diagnostics,batches:[
      {id:'lb_public_review_record',usage_batch_id:LEARNING_USAGE_FIXTURE_ID,at:LEARNING_USAGE_FIXTURE_AT,finished_at:LEARNING_USAGE_FIXTURE_AT+5400,usage:{received:20,retained:20,processed:20,lost:0,model_attempts:2,search_requests:1,page_requests:0,cache_hits:0},usage_complete:true,results:[{status:'applied',revision:2}]},
      {id:'lb_example',usage_batch_id:LEARNING_USAGE_FIXTURE_ID,at:LEARNING_USAGE_FIXTURE_AT,finished_at:LEARNING_USAGE_FIXTURE_AT+60,usage:{received:20,retained:20,processed:20,lost:0,model_attempts:2,search_requests:1,page_requests:0,cache_hits:0},usage_complete:true,results:[{status:'applied',revision:2},{status:'conflict',current_revision:3}]},
      {id:'lb_legacy_record',usage_batch_id:null,at:LEARNING_USAGE_FIXTURE_AT-60,finished_at:LEARNING_USAGE_FIXTURE_AT-30,usage:{},usage_complete:false,results:[]},
      {id:'lb_no_increment',usage_batch_id:null,at:LEARNING_USAGE_FIXTURE_AT-20,finished_at:LEARNING_USAGE_FIXTURE_AT-10,usage:{model_attempts:1,processed:2},usage_complete:true,results:[]},
      {id:'lb_changed_context',usage_batch_id:null,at:LEARNING_USAGE_FIXTURE_AT-20,finished_at:LEARNING_USAGE_FIXTURE_AT-10,usage:{model_attempts:1,processed:2},usage_complete:true,results:[{status:'rejected',reason:'comparison_context_changed'}]},
    ]});
    if(method==='GET'&&path.includes('/changes/')){
      const id=path.split('/').pop();const change=changes.find(change=>change.id===id);
      if(!change)return [404,{success:false,message:'记录不存在'}];
      const fields=['text','context','status','valid_from','expires_at'].filter(field=>change.before&&change.before.value[field]!==change.after.value[field]);
      return ok({change,current,can_revert:current?.revision===change.after.revision&&current?.value.status!=='retracted',
        reversible_fields:fields.filter(field=>current&&current.value[field]===change.after.value[field]),
        conflicting_fields:fields.filter(field=>current&&current.value[field]!==change.after.value[field]),
        evidence:[{id:'ev1',label:'收到的消息',excerpt:'示例词语的修订信息',observed_at:199,url:null}]});
    }
    if(method==='POST'&&path.endsWith('/review')){original.reviewed_at=300;return ok(original);}
    if(method==='POST'&&path.endsWith('/revert')){
      if(conflict){conflict=false;current.revision++;current.value.text='后续人工编辑保留';return [409,{success:false,message:'学习条目已变化',data:{code:'revision_conflict',current_revision:current.revision}}];}
      if(body.expected_revision!==current?.revision)return [409,{success:false,message:'学习条目已变化'}];
      if(body.fields){
        const target=changes.find(change=>change.id===path.split('/').at(-2));
        if(!body.fields.length||body.fields.some(field=>!['text','context','status','valid_from','expires_at'].includes(field)||!target?.before||target.before.value[field]===target.after.value[field]||current.value[field]!==target.after.value[field]))return [409,{success:false,message:'所选字段已变化'}];
        const previous=structuredClone(current);
        const value=structuredClone(current.value);for(const field of body.fields)value[field]=target.before.value[field];
        current={...current,revision:current.revision+1,change_id:'lc_partial',value};
        changes.unshift({id:'lc_partial',target_id:current.id,batch_id:'',at:400,author:'operator',before:previous,after:structuredClone(current),reverts:target.id,reviewed_at:null});
        return ok({entry:current});
      }
      current={...current,revision:current.revision+1,change_id:'lc_revert',value:structuredClone(before.value)};
      changes.unshift({id:'lc_revert',target_id:current.id,batch_id:'',at:300,author:'operator',before:original.after,after:structuredClone(current),reverts:original.id,reviewed_at:null});
      if(pending){pending=false;publication='pending';return [503,{success:false,message:'已保存，待发布',data:{code:'text_publication_pending',outcome:'committed'}}];}
      return ok({entry:current});
    }
    if(method==='PUT'&&path.includes('/entries/')){
      if(!['candidate','disabled','observed','public_source','retracted','user_confirmed'].includes(body.status))return [400,{success:false,message:'内容状态无效'}];
      if(conflict){conflict=false;current.revision++;if(current.value.predicate!=='expression_sample')current.value.text='后续人工编辑保留';return [409,{success:false,message:'学习条目已变化'}];}
      if(body.expected_revision!==current?.revision)return [409,{success:false,message:'学习条目已变化'}];
      current={...current,revision:current.revision+1,value:{...current.value,text:body.text,context:body.context,status:body.status}};
      if(pending){pending=false;publication='pending';return [503,{success:false,message:'已保存，待发布',data:{code:'text_publication_pending',outcome:'committed'}}];}
      return ok({entry:current});
    }
    return [404,{success:false,message:'unknown learning fixture route'}];
  }};
}
