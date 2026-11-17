import {createHash} from 'node:crypto';
const clone=value=>structuredClone(value);
const digest=value=>createHash('sha256').update(typeof value==='string'?value:JSON.stringify(value)).digest('hex');
const ok=data=>[200,{success:true,data:clone(data)}];
const fail=(status,code,message)=>[status,{success:false,message,data:{code,outcome:'not_sent'}}];
export function createPublicationFixture(learned) {
  const documents=new Map(),previews=new Map(),receipts=new Map();
  const record=(operation,result,kind)=>{const receipt={epoch:operation.epoch,operation_id:operation.id,operation_kind:kind,result};receipts.set(operation.id,receipt);return receipt;};
  function route(operation,payload={}) {
    if(operation==='publication_operation')return receipts.has(payload.id)?ok({receipt:receipts.get(payload.id)}):fail(404,'missing','原发布回执不存在');
    if(operation==='publication_prepare'){
      const selected=payload.entries.map(reference=>learned.item(reference.id));
      if(selected.some((item,index)=>!item||item.revision!==payload.entries[index].revision||item.audience.kind!=='global'||item.state!=='enabled'||!['fact','term'].includes(item.kind)))return fail(409,'source_changed','材料已变化或不可公开');
      return ok({operation_epoch:1,identity_digest:digest('identity'),model_called:false,limited:false,suggestions:[],materials:selected.map(item=>{
        const topic=item.kind==='fact'?item.content.subject:item.content.term;
        const text=item.kind==='fact'?item.content.statement:item.content.meaning;
        const context=item.kind==='fact'?item.content.qualifiers.join('；'):item.content.context;
        return {entry:{id:item.id,revision:item.revision},kind:item.kind,predicate:item.kind,topic,text,context,draft:`- ${text}\n  限定：${context}\n`,subject_key:`topic:${topic}`,valid_from:null,valid_until:null};
      })});
    }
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
    if(operation==='publication_commit') {const held=previews.get(payload.preview_digest);if(!held||digest(payload.preview)!==payload.preview_digest)return fail(409,'preview_changed','审阅已变化');const request=held.payload;const old=documents.get(held.preview.document_id);const saved={document:old?{...old.document,revision:old.document.revision+1}:{id:held.preview.document_id,revision:1,title:request.target.title,filename:request.target.filename,kind:'document',scope:{all_assistant_groups:true}},body:held.preview.after,publication:{blocks:held.blocks,body_sha256:digest(held.preview.after),operation_epoch:1,identity_digest:digest('identity')}};documents.set(saved.document.id,saved);return ok({receipt:record(request.operation,{kind:'publication',document_id:saved.document.id,revision:saved.document.revision,body_sha256:digest(saved.body),block_ids:held.blocks.map(block=>block.id)},'knowledge_publication'),model_called:false});}
    if(operation==='publication_export') {if(!payload.public_confirmed)return fail(400,'publication_confirmation','需要确认公开');return ok({filename:`${payload.id}.zip`,content_type:'application/zip',base64:Buffer.from([0x50,0x4b,0x05,0x06,...new Array(18).fill(0)]).toString('base64')});}
    if(operation==='knowledge_document'&&documents.has(payload.id))return ok(documents.get(payload.id));
    return null;
  }
  return {route,documents:()=>[...documents.values()].map(item=>item.document)};
}
