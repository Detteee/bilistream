import {createHash} from 'node:crypto';
import {learningHistoryFixture} from './learning-history-fixture.mjs';

const clone = value => structuredClone(value);
const digest = value => createHash('sha256').update(typeof value === 'string' ? value : JSON.stringify(value)).digest('hex');
const globalAudience = {kind:'global'};
const linkedDomain = {kind:'qq_group',local_id:1,binding:'a'.repeat(64)};
const ok = data => [200,{success:true,data:clone(data)}];
const fail = (status,code,message) => [status,{success:false,message,data:{code,outcome:'not_sent'}}];

export function createContentFixture() {
  let entries = new Map(); let changes = []; let sequence = 0; let revision = 1; let cutoff = 0;
  const receipts = new Map(); const documents = new Map(); const previews = new Map();
  let lost = ''; let conflict = false; let addAfterPreview = false; let mergeCandidate = false;
  let historyReview = null;
  const entry = (index,kind='knowledge') => ({id:`le_content_${index}`,revision:1,change_id:`lc_content_${index}`,created_at:1794000000-index*10,updated_at:1794001000-index*10,
    value:{kind,topic:`示例主题 ${String(index).padStart(3,'0')}`,predicate:kind==='episode'?'活动':'术语解释',text:`示例条目 ${index} 的当前内容，保留主体、范围与时间限定。`,context:'示例讨论场景',status:index%9===0?'candidate':'observed',audience:kind==='episode'?{kind:'community',domain:linkedDomain}:globalAudience,evidence_ids:[`ls_content_${index}`],valid_from:null,expires_at:null}});
  const add = value => {entries.set(value.id,value);sequence++;changes.unshift({id:value.change_id,target_id:value.id,sequence,at:value.updated_at,author:'learning',before:null,after:clone(value),reverts:null,reviewed_at:null});};
  const qualification = entry => ({usable:['observed','user_confirmed','public_source'].includes(entry.value.status),reason:entry.value.status==='candidate'?'candidate':entry.value.status==='disabled'?'disabled':'eligible',consumers:entry.value.kind==='episode'?['event_recall']:['reply_knowledge','knowledge_tool','learning_comparison'],age_decay:entry.value.kind==='episode'});
  const evidence = value => value.value.evidence_ids.map(id=>({id,label:'收到的消息',excerpt:'合成的原始来源片段；不是线上记录。',observed_at:1794000000,occurred_at:1793999000,source_scope:{kind:'bili_room',room_id:370627}}));
  const scoped = entry => entry.value.audience.kind==='global'?{kind:'global'}:{kind:'active',source:{kind:'qq_group',local_id:1,binding:'a'.repeat(64)},domain:linkedDomain,link_generation:3};
  function reset(bulk=false) {entries=new Map();changes=[];sequence=0;revision++;cutoff=0;receipts.clear();documents.clear();previews.clear();for(let index=1;index<=(bulk?130:3);index++)add(entry(index,index%5===0?'episode':'knowledge'));const first=entry(1);first.id='le_example';first.change_id='lc_change';first.revision=2;first.value.topic='示例公开话题';first.value.text='示例术语的修订解释';add(first);const body='# 示例资料\n\n## 示例公开话题\n\n人工正文逐字保留。\n';documents.set('doc_content',{document:{id:'doc_content',title:'示例关系资料',filename:'示例资料.md',kind:'document',scope:{all_assistant_groups:true},revision:2},body,publication:null});}
  reset();
  const record = (operation,result,kind) => {const receipt={epoch:operation.epoch,operation_id:operation.id,request_digest:digest(result),operation_kind:kind,at:1794100000,result};receipts.set(operation.id,receipt);return receipt;};
  const historyStamp = () => digest(changes.map(change=>[change.id,change.sequence,change.reviewed_at]));

  function route(operation,payload={}) {
    if(operation==='learning_lifecycle')return ok({active:true,supported_profile:4,active_profile:4,all_members_ready:true,members:[{node:'ny',ready:true},{node:'ca',ready:true},{node:'jp',ready:true}]});
    if(operation==='learning_catalogue') {
      if(payload.cursor&&!payload.cursor.startsWith(`${revision}:`))return fail(409,'catalogue_changed','当前目录已变化');
      let items=[...entries.values()].filter(value=>!payload.domain||JSON.stringify(value.value.audience.domain)===JSON.stringify(payload.domain))
        .filter(value=>!payload.audience||JSON.stringify(value.value.audience)===JSON.stringify(payload.audience))
        .filter(value=>!payload.kinds?.length||payload.kinds.includes(value.value.kind))
        .filter(value=>payload.statuses?.length?payload.statuses.includes(value.value.status):!['disabled','retracted'].includes(value.value.status))
        .filter(value=>!payload.q||`${value.value.topic} ${value.value.text}`.includes(payload.q))
        .filter(value=>payload.usable==null||qualification(value).usable===payload.usable);
      items.sort((left,right)=>right.updated_at-left.updated_at||right.id.localeCompare(left.id));
      const offset=payload.cursor?Number(payload.cursor.split(':')[1]):0;const limit=payload.limit||25;const total=items.length;
      return ok({items:items.slice(offset,offset+limit).map(value=>({...value,qualification:qualification(value)})),total,next_cursor:offset+limit<total?`${revision}:${offset+limit}`:null,catalogue_stamp:String(revision),operation_epoch:1,evaluated_at:1794100000,limit,scopes:[{domain:linkedDomain,label:'示例群 001 社区（关联直播间）',active:true}]});
    }
    if(operation==='learning_entry') {const value=entries.get(payload.id);return value?ok({entry:value,evidence:evidence(value),qualification:qualification(value),operation_epoch:1,evaluated_at:1794100000,change_available:changes.some(change=>change.target_id===value.id),retired:null,management_binding:scoped(value),merge_candidates:mergeCandidate&&value.id==='le_content_5'?[{entry:entries.get('le_content_10'),reasons:['same_subject','shared_source','shared_occurrence'],shared_sources:1,shared_occurred_at:[1793999000]}]:[]}):fail(404,'not_found','条目已不存在');}
    if(operation==='learning_history') {
      if(payload.before_sequence&&payload.history_stamp!==historyStamp())return fail(409,'catalogue_changed','历史已变化，请刷新');
      const filtered=changes.filter(change=>!payload.target_id||change.target_id===payload.target_id);const selected=filtered.filter(change=>!payload.before_sequence||change.sequence<payload.before_sequence);const limit=payload.limit||25;const page=selected.slice(0,limit);
      return ok({items:page.map(change=>({...historyReview?.get(change.id),change,digest:digest(change)})),total:filtered.length,next_sequence:selected.length>limit?page.at(-1).sequence:null,operation_epoch:1,history_stamp:historyStamp(),cleared_through:cutoff});
    }
    if(operation==='learning_detail'&&historyReview) {
      const change=changes.find(item=>item.id===payload.id);if(!change)return fail(410,'history_pruned','历史已清理');
      const current=entries.get(change.target_id)||null;
      return ok({...historyReview.get(change.id),change,current,can_revert:current?.revision===change.after.revision&&current?.value.status!=='retracted',reversible_fields:[],conflicting_fields:[],evidence:[{id:'fixture-source',label:'B站弹幕',source_kind:'message',source_scope:{kind:'bili_room',room_id:77},excerpt:'示例观众001提供的合成讨论材料。',observed_at:1794100000,occurred_at:1794100000}]});
    }
    if(operation==='learning_operation')return receipts.has(payload.id)?ok(receipts.get(payload.id)):fail(404,'not_found','尚未找到原操作回执');
    if(operation==='learning_history_preview') {const preview={operation_epoch:1,cutoff:sequence,preview_count:changes.length,expires_at:Math.floor(Date.now()/1000)+300,clear_token:`clear:${sequence}`,writer_namespace:'fixture'};if(addAfterPreview){addAfterPreview=false;add(entry(999));}return ok(preview);}
    if(operation==='learning_history_clear') {const before=changes.length;if(payload.selection.mode==='all'){cutoff=payload.selection.cutoff;changes=changes.filter(change=>change.sequence>cutoff);}else{const ids=new Set(payload.selection.changes.map(item=>item.id));changes=changes.filter(change=>!ids.has(change.id));}return ok({receipt:record(payload.operation,{kind:'history_cleared',through_sequence:payload.selection.cutoff??null,removed_count:before-changes.length},'history_clear')});}
    if(operation==='learning_delete_preview')return ok({targets:payload.targets,dependents:[],document_blocks:[],shared_source_preserved:1,impact_digest:digest(payload.targets),operation_epoch:1});
    if(operation==='learning_entry_delete') {for(const target of payload.request.targets){if(entries.get(target.id)?.revision!==target.expected_revision)return fail(409,'revision_conflict','条目已变化');}for(const target of payload.request.targets)entries.delete(target.id);revision++;return ok({receipt:record(payload.request.operation,{kind:'entries',entries:payload.request.targets.map(target=>({id:target.id,revision:target.expected_revision+1}))},'entry_delete')});}
    if(operation==='learning_entry_edit') {const value=entries.get(payload.id);if(!value)return fail(404,'not_found','条目已删除');if(conflict||value.revision!==payload.expected_revision){conflict=false;value.revision++;return fail(409,'revision_conflict','条目已被修改');}value.revision++;for(const key of ['text','context','status','valid_from','expires_at'])value.value[key]=payload[key];revision++;return ok({receipt:record(payload.operation,{kind:'entries',entries:[{id:value.id,revision:value.revision}]},'entry_edit')});}
    if(operation==='learning_entry_merge') {const request=payload.request;const target=entries.get(request.target.id);if(!target||target.revision!==request.target.expected_revision)return fail(409,'revision_conflict','条目已变化');target.revision++;target.value.text=request.text;target.value.context=request.context;target.value.evidence_ids=request.evidence_ids;for(const donor of request.donors)entries.delete(donor.id);revision++;return ok({receipt:record(request.operation,{kind:'entries',entries:[{id:target.id,revision:target.revision}]},'entry_merge')});}
    if(operation==='learning_change_review') {const change=changes.find(change=>change.id===payload.change_id);if(!change)return fail(410,'history_pruned','历史已清理');change.reviewed_at=1794100000;return ok({receipt:record(payload.operation,{kind:'reviewed',change_id:change.id},'change_review')});}
    if(operation==='learning_change_revert'&&historyReview) {
      const request=payload.request||payload;const change=changes.find(item=>item.id===request.change_id);const current=entries.get(change?.target_id);
      if(!change||!current||current.revision!==request.expected_revision)return fail(409,'revision_conflict','当前内容已变化');
      current.revision++;current.value=change.before?clone(change.before.value):{...current.value,status:'retracted'};
      return ok({receipt:record(request.operation,{kind:'entries',entries:[{id:current.id,revision:current.revision}]},'change_revert')});
    }
    if(operation==='publication_prepare') {const selected=payload.entries.map(item=>entries.get(item.id));if(selected.some((value,index)=>!value||value.revision!==payload.entries[index].revision||value.value.audience.kind!=='global'||!qualification(value).usable))return fail(409,'source_changed','材料已变化或不可公开');const document=documents.get('doc_content');const start=Buffer.byteLength('# 示例资料\n\n');const end=Buffer.byteLength(document.body);return ok({operation_epoch:1,retirement_epoch:1,identity_digest:digest('identity'),model_called:false,limited:false,materials:selected.map(value=>({entry:{id:value.id,revision:value.revision},...value.value,draft:`- ${value.value.text}\n  语境：${value.value.context}\n`,subject_key:`topic:${value.value.topic}`,valid_until:value.value.expires_at})),suggestions:[{document_id:'doc_content',document_revision:document.document.revision,body_sha256:digest(document.body),title:document.document.title,heading:'示例公开话题',occurrence:0,section:{start,end,sha256:digest(Buffer.from(document.body).subarray(start,end))},reason:'heading_match'}]});}
    if(operation==='publication_preview') {
      const current=payload.target.kind==='existing'?documents.get(payload.target.id):null;
      if(current&&current.document.revision!==payload.target.revision)return fail(409,'revision_conflict','目标已变化');
      const before=current?.body||'';let after=before;const blocks=clone(current?.publication?.blocks||[]);
      for(const blockId of payload.remove_blocks||[]) {const index=blocks.findIndex(block=>block.id===blockId);if(index<0)return fail(409,'block_changed','资料段已变化');const block=blocks[index];const bytes=Buffer.from(after);after=Buffer.concat([bytes.subarray(0,block.start),bytes.subarray(block.end)]).toString();blocks.splice(index,1);}
      for(const [index,edit] of payload.edits.entries()) {
        const replaced=edit.replace_block?blocks.find(block=>block.id===edit.replace_block):null;
        const start=replaced?.start??Buffer.byteLength(after);const end=start+Buffer.byteLength(edit.text);
        if(replaced){const bytes=Buffer.from(after);after=Buffer.concat([bytes.subarray(0,start),Buffer.from(edit.text),bytes.subarray(replaced.end)]).toString();blocks.splice(blocks.indexOf(replaced),1);}else after+=edit.text;
        blocks.push({id:`block_fixture_${index}`,start,end,origin:{kind:'local',entries:edit.entries},usable:true,public_reviewed:true});
      }
      const preview={preview_digest:digest(payload),document_id:current?.document.id||'doc_published',before_revision:current?.document.revision||null,before,after,sources:[],covered:0,model_called:false};
      previews.set(preview.preview_digest,{payload:clone(payload),preview,blocks});return ok(preview);
    }
    if(operation==='publication_commit') {const held=previews.get(payload.preview_digest);if(!held||digest(payload.preview)!==payload.preview_digest)return fail(409,'preview_changed','审阅已变化');const request=held.payload;const old=documents.get(held.preview.document_id);const saved={document:old?{...old.document,revision:old.document.revision+1}:{id:held.preview.document_id,revision:1,title:request.target.title,filename:request.target.filename,kind:'document',scope:{all_assistant_groups:true}},body:held.preview.after,publication:{blocks:held.blocks,body_sha256:digest(held.preview.after),operation_epoch:1,retirement_epoch:1,identity_digest:digest('identity')}};documents.set(saved.document.id,saved);return ok({receipt:record(request.operation,{kind:'publication',document_id:saved.document.id,revision:saved.document.revision,body_sha256:digest(saved.body),block_ids:held.blocks.map(block=>block.id)},'publication'),model_called:false});}
    if(operation==='publication_export') {if(!payload.public_confirmed)return fail(400,'publication_confirmation','需要确认公开');return ok({filename:`${payload.id}.zip`,content_type:'application/zip',base64:Buffer.from([0x50,0x4b,0x05,0x06,...new Array(18).fill(0)]).toString('base64')});}
    if(operation==='knowledge_document'&&documents.has(payload.id))return ok(documents.get(payload.id));
    return null;
  }
  return {route,documents:()=>[...documents.values()].map(item=>item.document),control(body={}){if(body.bulk){historyReview=null;reset(true);}if(body.conflict)conflict=true;if(body.add_after_preview)addAfterPreview=true;if(body.loss_next)lost=body.loss_next;
    if(body.history_review){const fixture=learningHistoryFixture();entries=new Map(fixture.entries.map(value=>[value.id,value]));changes=fixture.items.map(item=>item.change);historyReview=new Map(fixture.items.map(item=>[item.change.id,item]));sequence=7;cutoff=0;revision++;receipts.clear();}
    if(body.merge_candidate){mergeCandidate=true;const value=entries.get('le_content_10');value.value.topic=entries.get('le_content_5').value.topic;value.value.text='相同来源中的另一段讨论，尚不能判定为同一事件。';value.value.evidence_ids=['ls_content_5'];}
    if(body.expression){const value=entry(998,'style');value.id='le_expression';value.value={...value.value,topic:'示例表达方式',predicate:'expression_sample',status:'candidate',text:JSON.stringify({cue:'今天有点累',response:'先歇一会儿吧'}),context:'当人说累时',audience:{kind:'conversation',origin:{kind:'qq_group',local_id:1,binding:'a'.repeat(64)}}};add(value);revision++;}
    return {entries:entries.size,changes:changes.length,sequence,cutoff};},after(operation,answer){if(answer?.[1]?.success&&operation===lost){lost='';return [503,{success:false,message:'模拟响应丢失',data:{code:'shared_outcome_unknown',outcome:'unknown'}}];}return answer;}};
}
