// Synthetic account/room contract for compiled UI checks; no platform calls.
export function createBiliState() {
  const policy={enabled:false,live_view:false,talk:50,task_limit:null,judge_limit:60,episodic:true,members:true,knowledge_docs:{}};
  const data={account:{revision:1,generation:0,configured:false,identity:null,health:'unknown',room_id:777,broadcaster_uid:111,effective_sender:'main',ai_account_ready:false,sync_ready:true,writer_local:true,takeover_ready:true},policy,policy_revision:1,memory_link:{candidates:[{group_local_id:1,group_binding:'a'.repeat(64),name:'示例共享群',available:true,memory_ready:true}]},mechanical_node:'jp',ai_owner:{selected:'ny'},transport:{length:{units:40,confirmed:true},last_send:{state:'api_accepted'}},assistant:{ready:false,holder_ready:true}};
  let current=null; let sequence=0; let conflict=false;
  let sourceFailure=false;
  let cleanupPending=false;
  let documents=[{id:'vspo',title:'VSPO relationships',filename:'vspo-relationships.md',scope:{all_assistant_groups:true}},{id:'qqprivate',title:'QQ 私有知识',scope:{local_ids:[1]}}];
  let memories={episodes:[{text:'本直播间聊过 OreApo'}],members:[],revision:1,knowledge_receipt:'c'.repeat(64),domain:{kind:'bili_room',room_id:777},link_generation:0,shared_with_qq:false};
  const counts={get:0,poll:0,begin:0,commit:0,cancel:0,sources:0,save:0,preview:0,memory_read:0,memory_clear:0,name_saves:[],clear_requests:[]};
  const ok=value=>[200,{success:true,data:structuredClone(value)}];
  const refused=()=>[409,{success:false,message:'状态已变化，请刷新后重试',data:{code:'bili_state_changed'}}];
  return {route(method,path,body={}) {
    if(path==='/mock/bili-stats')return ok(counts);
    if(path==='/mock/bili-conflict'){conflict=true;return ok(null);}
    if(path==='/mock/bili-control'){
      if(body.account)Object.assign(data.account,body.account);
      if(body.assistant)Object.assign(data.assistant,body.assistant);
      if(body.transport)Object.assign(data.transport,structuredClone(body.transport));
      if(Object.hasOwn(body,'mechanical_node'))data.mechanical_node=body.mechanical_node;
      if(Object.hasOwn(body,'source_failure'))sourceFailure=body.source_failure;
      if(body.documents)documents=structuredClone(body.documents);
      if(body.memories)memories={knowledge_receipt:'c'.repeat(64),...structuredClone(body.memories)};
      if(body.memory_link)Object.assign(data.memory_link,structuredClone(body.memory_link));
      if(Object.hasOwn(body,'cleanup_pending')){cleanupPending=body.cleanup_pending;memories.cleanup_pending=body.cleanup_pending;}
      if(body.next_clear_pending)cleanupPending=true;
      if(body.policy){data.policy={...data.policy,...structuredClone(body.policy)};data.policy_revision++;}
      return ok(data);
    }
    if(!path.startsWith('/api/danmaku-bot'))return null;
    if(method==='GET'&&path==='/api/danmaku-bot'){counts.get++;return ok(data);}
    if(method==='GET'&&path.endsWith('/memory')){counts.memory_read++;return ok(memories);}
    if(method==='POST'&&path.endsWith('/memory/member-name')){
      counts.name_saves.push(structuredClone(body));
      const member=memories.members.find(member=>member.key===body.key);
      if(!data.assistant.holder_ready||!member||body.expected_revision!==(member.names?.revision||0)||JSON.stringify(body.expected_domain)!==JSON.stringify(memories.domain)||body.expected_link_generation!==memories.link_generation)return refused();
      member.names={...member.names,revision:body.expected_revision+1,preferred:body.name?{value:body.name,source:'manual',at:200}:null};member.display_name=body.name||member.label;return ok({revision:member.names.revision});
    }
    if(method==='DELETE'&&path.endsWith('/memory')){
      counts.memory_clear++;counts.clear_requests.push(structuredClone(body));
      if(!data.assistant.holder_ready||body.expected_revision!==memories.revision||body.expected_knowledge_receipt!==memories.knowledge_receipt||JSON.stringify(body.expected_domain)!==JSON.stringify(memories.domain)||body.expected_link_generation!==memories.link_generation)return refused();
      if(body.origin){
        if(JSON.stringify(body.origin)!==JSON.stringify(memories.origin))return refused();
        memories={...memories,members:memories.members.filter(member=>JSON.stringify(member.origin)!==JSON.stringify(body.origin)),revision:memories.revision+1};
      }else memories={...memories,episodes:[],members:[],learned:[],revision:memories.revision+1};
      if(cleanupPending){memories.cleanup_pending=true;return [503,{success:false,message:'记忆已清除，关联知识清理待完成',data:{code:'memory_cleanup_pending',outcome:'committed'}}];}
      return ok(memories);
    }
    if(method==='GET'&&path.endsWith('/sources')){counts.sources++;return sourceFailure?[503,{success:false,message:'知识来源读取失败'}]:ok({documents});}
    if(method==='PUT'&&path==='/api/danmaku-bot'){
      counts.save++;
      if(!data.account.writer_local||!data.account.sync_ready||((body.policy.mode&&body.policy.mode!=='off')||body.policy.enabled||body.policy.live_view||body.policy.memory_link)&&!data.account.takeover_ready)return refused();
      if(conflict){conflict=false;data.policy_revision++;return refused();}
      if(body.expected_revision!==data.policy_revision)return refused();
      if(JSON.stringify(data.policy.memory_link||null)!==JSON.stringify(body.policy.memory_link||null)){
        const link=body.policy.memory_link;memories={...memories,domain:link?{kind:'qq_group',local_id:link.group_local_id,binding:link.group_binding}:{kind:'bili_room',room_id:777},shared_with_qq:Boolean(link),link_generation:memories.link_generation+1};
      }
      data.policy=structuredClone(body.policy);data.policy_revision++;return ok(data);
    }
    if(method==='POST'&&path.endsWith('/login')){
      if(!data.account.writer_local||!data.account.sync_ready||!data.account.takeover_ready)return refused();
      counts.begin++;current=`attempt-${++sequence}`;
      return ok({attempt_id:current,state:'waiting',qr_image:'data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHdpZHRoPSIyMjQiIGhlaWdodD0iMjI0Ij48cmVjdCB3aWR0aD0iMjI0IiBoZWlnaHQ9IjIyNCIgZmlsbD0id2hpdGUiLz48dGV4dCB4PSIyMCIgeT0iMTEyIj5TWU5USEVUSUMgUVI8L3RleHQ+PC9zdmc+'});
    }
    if(method==='POST'&&path.endsWith('/login/poll')){
      counts.poll++;if(body.attempt_id!==current)return refused();
      return ok({state:'ready',identity:{uid:222,name:'弹幕专用号'}});
    }
    if(method==='POST'&&path.endsWith('/login/cancel')){counts.cancel++;if(body.attempt_id===current)current=null;return ok(null);}
    if(method==='POST'&&path.endsWith('/login/commit')){
      counts.commit++;if(!data.account.writer_local||!data.account.sync_ready||!data.account.takeover_ready||body.attempt_id!==current||body.expected_revision!==data.account.revision)return refused();
      current=null;Object.assign(data.account,{revision:data.account.revision+1,generation:1,configured:true,identity:{uid:222,name:'弹幕专用号'},health:'valid',effective_sender:'bot',ai_account_ready:true});return ok(data);
    }
    if(method==='POST'&&path.endsWith('/account/check'))return ok({state:'valid'});
    if(method==='DELETE'&&path.endsWith('/account')){
      if(body.expected_revision!==data.account.revision)return refused();
      Object.assign(data.account,{revision:data.account.revision+1,configured:false,identity:null,health:'unknown',effective_sender:'main',ai_account_ready:false});return ok(data);
    }
    if(method==='POST'&&path.endsWith('/preview')){counts.preview++;return ok({hits:['OreApo：胡桃のあ与橘ひなの的组合资料'],memory:[],rendered:['YT 与 TW 的话题'],model_called:false});}
    return [404,{success:false,message:'unknown Bili test route'}];
  }};
}
