// Synthetic account/room contract for compiled UI checks; no platform calls.
export function createBiliState() {
  const policy={enabled:false,talk:50,task_limit:null,judge_limit:60,episodic:true,members:true,knowledge_docs:{}};
  const data={account:{revision:1,generation:0,configured:false,identity:null,health:'unknown',room_id:777,broadcaster_uid:111,effective_sender:'main',ai_account_ready:false,sync_ready:true,writer_local:true},policy,policy_revision:1,mechanical_node:'jp',ai_owner:{selected:'ny'},transport:{length:{units:40,confirmed:true},last_send:{state:'api_accepted'}},assistant:{ready:false,holder_ready:true}};
  let current=null; let sequence=0; let conflict=false;
  let memories={episodes:[{text:'本直播间聊过 OreApo'}],members:[],revision:1};
  const counts={get:0,poll:0,begin:0,commit:0,cancel:0};
  const ok=value=>[200,{success:true,data:structuredClone(value)}];
  const refused=()=>[409,{success:false,message:'状态已变化，请刷新后重试',data:{code:'bili_state_changed'}}];
  return {route(method,path,body={}) {
    if(path==='/mock/bili-stats')return ok(counts);
    if(path==='/mock/bili-conflict'){conflict=true;return ok(null);}
    if(!path.startsWith('/api/danmaku-bot'))return null;
    if(method==='GET'&&path==='/api/danmaku-bot'){counts.get++;return ok(data);}
    if(method==='GET'&&path.endsWith('/memory'))return ok(memories);
    if(method==='DELETE'&&path.endsWith('/memory')){if(body.expected_revision!==memories.revision)return refused();memories={episodes:[],members:[],revision:memories.revision+1};return ok(memories);}
    if(method==='GET'&&path.endsWith('/sources'))return ok({documents:[{id:'vspo',title:'VSPO relationships',filename:'vspo-relationships.md',scope:{all_assistant_groups:true}},{id:'qqprivate',title:'QQ 私有知识',scope:{local_ids:[1]}}]});
    if(method==='PUT'&&path==='/api/danmaku-bot'){
      if(conflict){conflict=false;data.policy_revision++;return refused();}
      if(body.expected_revision!==data.policy_revision)return refused();
      data.policy=structuredClone(body.policy);data.policy_revision++;return ok(data);
    }
    if(method==='POST'&&path.endsWith('/login')){
      counts.begin++;current=`attempt-${++sequence}`;
      return ok({attempt_id:current,state:'waiting',qr_image:'data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHdpZHRoPSIyMjQiIGhlaWdodD0iMjI0Ij48cmVjdCB3aWR0aD0iMjI0IiBoZWlnaHQ9IjIyNCIgZmlsbD0id2hpdGUiLz48dGV4dCB4PSIyMCIgeT0iMTEyIj5TWU5USEVUSUMgUVI8L3RleHQ+PC9zdmc+'});
    }
    if(method==='POST'&&path.endsWith('/login/poll')){
      counts.poll++;if(body.attempt_id!==current)return refused();
      return ok({state:'ready',identity:{uid:222,name:'弹幕专用号'}});
    }
    if(method==='POST'&&path.endsWith('/login/cancel')){counts.cancel++;if(body.attempt_id===current)current=null;return ok(null);}
    if(method==='POST'&&path.endsWith('/login/commit')){
      counts.commit++;if(body.attempt_id!==current||body.expected_revision!==data.account.revision)return refused();
      current=null;Object.assign(data.account,{revision:data.account.revision+1,generation:1,configured:true,identity:{uid:222,name:'弹幕专用号'},health:'valid',effective_sender:'bot',ai_account_ready:true});return ok(data);
    }
    if(method==='POST'&&path.endsWith('/account/check'))return ok({state:'valid'});
    if(method==='DELETE'&&path.endsWith('/account')){
      if(body.expected_revision!==data.account.revision)return refused();
      Object.assign(data.account,{revision:data.account.revision+1,configured:false,identity:null,health:'unknown',effective_sender:'main',ai_account_ready:false});return ok(data);
    }
    if(method==='POST'&&path.endsWith('/preview'))return ok({hits:['OreApo：胡桃のあ与橘ひなの的组合资料'],memory:[],rendered:['YT 与 TW 的话题'],model_called:false});
    return [404,{success:false,message:'unknown Bili test route'}];
  }};
}
