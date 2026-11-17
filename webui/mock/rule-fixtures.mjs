export function createRuleFixture() {
  const now=()=>Math.floor(Date.now()/1000);
  const scopes=[{label:'全部会话',audience:{kind:'global'}},{label:'示例群 001',audience:{kind:'conversation',origin:{kind:'qq_group',local_id:1,binding:'a'.repeat(64)}}}];
  const items=[{id:'rule_demo',revision:1,audience:{kind:'global'},kind:'instruction',text:'回答不确定的问题时说明依据。',enabled:true,deleted:false,available:true,principal:'webui_operator',updated_at:now()}];
  const receipts=new Map();
  const ok=data=>[200,{success:true,data}];
  const fail=(code,message)=>[409,{success:false,message,data:{code}}];
  function route(operation,payload={}) {
    if(operation==='rules')return ok({items:structuredClone(items),scopes,operation_epoch:1});
    if(operation==='rule_operation')return receipts.has(payload.id)?ok({receipt:receipts.get(payload.id)}):fail('receipt_expired','原操作回执不存在');
    if(!['rule_save','rule_delete'].includes(operation))return null;
    if(!payload.operation?.id||payload.operation.epoch!==1)return fail('operation_epoch_changed','请重新读取');
    if(receipts.has(payload.operation.id))return ok({receipt:receipts.get(payload.operation.id)});
    let index=items.findIndex(item=>item.id===payload.id);const current=items[index];
    if((current?.revision||0)!==payload.expected_revision||payload.id&&!current)return fail('revision_conflict','规则已变化');
    let item;
    if(operation==='rule_delete')items.splice(index,1);
    else {
      item={id:payload.id||`rule_${items.length+1}`,revision:(current?.revision||0)+1,audience:payload.audience,kind:payload.kind,text:payload.text,enabled:payload.enabled,deleted:false,available:true,principal:'webui_operator',updated_at:now()};
      if(index<0)items.push(item);else items[index]=item;
    }
    const receipt={epoch:1,operation_id:payload.operation.id,operation_kind:operation,result:{kind:'entries',entries:[{id:item?.id||payload.id,revision:item?.revision||payload.expected_revision+1}]}};
    receipts.set(payload.operation.id,receipt);return ok({receipt});
  }
  return {route};
}
