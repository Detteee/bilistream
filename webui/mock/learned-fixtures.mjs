// Isolated typed assistant content fixture; never reads runtime data.
export function createLearnedFixture() {
  const now=()=>Math.floor(Date.now()/1000);
  const audience={kind:'community',domain:{kind:'qq_group',local_id:1,binding:'a'.repeat(64)}};
  const scopes=[{label:'相关公共话题',audience:{kind:'global'}},{label:'示例群 001',audience}];
  const items=[
    {id:'fact_demo',revision:1,kind:'fact',content:{subject:'示例活动安排',statement:'本周活动安排在周六晚间。',qualifiers:['仅适用于本周公布的安排'],retrieval_phrases:['活动什么时候开始']},audience,state:'pending',evidence:[{source:{kind:'message',label:'示例群 001 · 公告'},observed_at:now()-300,excerpt:'本周活动改为周六晚间，之后的安排另行通知。'}]},
    {id:'term_demo',revision:1,kind:'term',content:{term:'示例简称',aliases:['示例叫法'],meaning:'本群对示例活动的简短称呼。',context:'仅在讨论本群活动时使用。'},audience,state:'enabled',evidence:[{source:{kind:'operator',label:'人工编写'},observed_at:now()-600,excerpt:'示例简称指本群活动。'}]},
    {id:'expression_demo',revision:1,kind:'expression',content:{cue:'今天终于做完了。',reply:'可以好好休息一下了。',scene:'对方分享完成任务的轻松时刻'},audience,state:'pending',evidence:[{source:{kind:'message',label:'实际回复'},observed_at:now()-500,excerpt:'今天终于做完了。 → 可以好好休息一下了。'}]},
  ].map(item=>({...item,seen_at:null,created_at:now()-600,updated_at:now()-300,replaces:null}));
  const fact=items[0];
  const observed=now()-300;
  const context={room_id:1001,source:{node_id:'fixture',platform:'YT',channel_id:'example_001',stream_id:'example_session'},title:'示例频道 001 · 活动安排讨论',observed_at:observed-10};
  const sourceWindow={version:1,domain:audience.domain,origin:{kind:'bili_room',room_id:1001,binding:'b'.repeat(64)},audience,epoch:1,generation:0,link_generation:1,
    contexts:[context],messages:[
      {message_id:'earlier_demo',speaker:'群友#001',display_name:'示例昵称 A',role:'earlier',observed_at:observed-5,text:'本周活动确定改时间了吗？',reply_to:null,context:0},
      {message_id:'source_demo',speaker:'群友#002',display_name:'示例昵称 B',role:'new',observed_at:observed,text:'本周活动好像改到周六晚间，尚未确认；之后的安排另行通知。',reply_to:'earlier_demo',context:0},
    ]};
  fact.content.source_record={version:1,window_id:'sw_'+'a'.repeat(64),cited_message_ids:['source_demo']};
  fact.source_review={kind:'quoted_window',window:sourceWindow,text:sourceWindow.messages.map(message=>message.text).join('\n'),accept_allowed:true};
  fact.source_review.capacity={reply:{chars:700,limit:3600,fits:true},tool:{chars:720,limit:3600,fits:true},comparison:{chars:900,limit:3600,fits:true}};
  fact.evidence[0].excerpt=sourceWindow.messages[1].text;
  if(process.env.MOCK_CHECKS==='learned-sources')items.push({...structuredClone(fact),id:'fact_historical',content:{...structuredClone(fact.content),source_record:undefined},source_review:{kind:'historical_chat',window:null,text:null,accept_allowed:false}});
  if(process.env.MOCK_CHECKS==='learned-sources'){
    const oversized=structuredClone(fact);oversized.id='fact_oversized';oversized.content.subject='完整长窗口';
    oversized.source_review.window.messages[1].text='可能还没确认。'.repeat(600)+'但乙没有参加，不能删掉末尾纠正。';
    oversized.source_review.text=oversized.source_review.window.messages.map(message=>message.text).join('\n');
    oversized.source_review.capacity={reply:{chars:4900,limit:3600,fits:false},tool:{chars:4920,limit:3600,fits:false},comparison:{chars:5100,limit:3600,fits:false}};
    items.push(oversized);
  }
  const receipts=new Map();
  const ok=data=>[200,{success:true,data}];
  const fail=(code,message)=>[409,{success:false,message,data:{code}}];
  const summary=item=>{if(!item)return null;const {source_review,...value}=item;return structuredClone(value);};
  function route(operation,payload={}) {
    if(operation==='learned_item'){
      const item=items.find(item=>item.id===payload.id);
      return item?ok({available:true,operation_epoch:1,item:structuredClone(item),scopes}):[404,{success:false,message:'所引用的内容已不存在'}];
    }
    if(operation==='learned_catalogue'){
      let selected=items.filter(item=>item.kind===payload.kind&&(!payload.state||item.state===payload.state)&&(!payload.audience||JSON.stringify(item.audience)===JSON.stringify(payload.audience)));
      if (typeof payload.historical === 'boolean') selected = selected.filter(item => (item.source_review?.kind === 'historical_chat') === payload.historical);
      if(payload.q)selected=selected.filter(item=>JSON.stringify(item.content).includes(payload.q));
      const offset=Number(payload.cursor)||0;const limit=Math.min(25,payload.limit||25);
      return ok({available:true,operation_epoch:1,items:selected.slice(offset,offset+limit).map(summary),total:selected.length,next_cursor:offset+limit<selected.length?String(offset+limit):null,scopes});
    }
    if(operation==='learned_operation')return receipts.has(payload.id)?ok({receipt:receipts.get(payload.id)}):fail('receipt_expired','原操作回执不存在');
    if(!['learned_create','learned_command'].includes(operation))return null;
    if(!payload.operation?.id||payload.operation.epoch!==1)return fail('operation_epoch_changed','请重新读取');
    if(receipts.has(payload.operation.id))return ok({receipt:receipts.get(payload.operation.id)});
    let item;
    if(operation==='learned_create'){
      item={id:`learned_${items.length+1}`,revision:1,kind:payload.kind,content:structuredClone(payload.content),audience:structuredClone(payload.audience),state:'enabled',seen_at:now(),created_at:now(),updated_at:now(),evidence:[{source:{kind:'operator',principal:'webui_operator',operation_id:payload.operation.id},audience:structuredClone(payload.audience),observed_at:now(),excerpt:'管理员编写此内容；该署名不构成事实核验'}],replaces:null};items.push(item);
    }else{
      const index=items.findIndex(item=>item.id===payload.id);item=items[index];
      if(!item||item.revision!==payload.expected_revision)return fail('revision_conflict','内容已经变化');
      if(['accept','edit'].includes(payload.action)&&item.kind==='fact'&&item.evidence.some(evidence=>evidence.source.kind==='message')&&!item.content.source_record)return fail('learned_source_review_required','完整来源须重新审查');
      if(payload.action==='accept'){
        if(item.expires_at!=null&&item.expires_at<=now())return fail('assistant_revoked','已过召回截止时间');
        item.state='enabled';
      }
      else if(payload.action==='disable')item.state='disabled';
      else if(payload.action==='mark_seen')item.seen_at=now();
      else if(payload.action==='edit'){
        item.content={...structuredClone(payload.content),...(item.content.source_record?{source_record:item.content.source_record}:{})};
        if(item.kind==='fact'&&item.evidence.some(evidence=>evidence.source.kind==='message'))item.state='pending';
      }
      else if(payload.action==='set_expiry'){
        const expiry=payload.content?.expires_at;
        if(item.kind!=='fact'||expiry!==null&&(!Number.isSafeInteger(expiry)||expiry<=now())){
          return [400,{success:false,message:'召回截止时间无效'}];
        }
        item.expires_at=expiry;
      }
      else if(payload.action==='reject'){items.splice(index,1);item=null;}
      else return fail('invalid_action','不支持此操作');
      if(item){item.revision++;item.updated_at=now();}
    }
    const receipt={epoch:1,operation_id:payload.operation.id,operation_kind:operation,
      result:{kind:'entries',entries:[{id:item?.id||payload.id,revision:item?.revision||payload.expected_revision+1}]}};
    receipts.set(payload.operation.id,receipt);return ok({receipt,item:summary(item)});
  }
  function queue() {
    const pending = items.filter(item => item.state === 'pending');
    const count = kind => pending.filter(item => item.kind === kind).length;
    const historical = pending.filter(item => item.source_review?.kind === 'historical_chat').length;
    return {facts: count('fact') - historical, terms: count('term'), expressions: count('expression'),
      historical, reserved: 0, limit: 128, shared_limit: false};
  }
  return {route,queue,item:id=>structuredClone(items.find(item=>item.id===id))};
}
