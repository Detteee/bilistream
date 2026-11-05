// Synthetic native-emote metadata only; never calls a model or sends danmaku.
const PREFIX='/api/notify/llm/stickers/bilibili';
export function createBiliEmoteFixture() {
  const counts={read:0,refresh:0,edit:0,recognize:0};
  const data={revision:4,room_id:777,available:true,image_view_ready:true,working:false,updated_at:1804300000,
    entries:Array.from({length:27},(_,index)=>({emoticon_unique:`room_${index+1}`,name:`房间表情 ${String(index+1).padStart(2,'0')}`,
      package:'直播间专属',url:`https://i0.hdslb.com/bfs/emote/synthetic-${index}.png`,enabled:true,sendable:index!==2,
      locked_reason:index===2?'需要粉丝牌等级 3':'',state:index===1?'pending':'ready',
      facts:index===1?null:{visible_text:'我先躺会儿',visual:'猫咪靠在椅背上休息',suggested_usage:'轻松表达想休息',perspective:'self'},
      usage:index===1?'':'轻松表达想休息',perspective:index===1?'unknown':'self',error:'',content_hash:index===1?null:`mock-${index}`,
    }))};
  const copy=()=>structuredClone(data),ok=()=>[200,{success:true,data:copy()}],failure=(status,message)=>[status,{success:false,message}];
  return {view:copy,counts,change(patch={}){Object.assign(data,patch);data.revision++;},route(method,path,body={}) {
    if(path==='/mock/bili-emotes/stats')return [200,{success:true,data:{...counts}}];
    if(path==='/mock/bili-emotes/conflict'){data.revision++;return [200,{success:true}];}
    if(path==='/mock/bili-emotes/missing-vision'){data.image_view_ready=false;return [200,{success:true}];}
    if(!path.startsWith(PREFIX))return null;
    if(method==='GET'&&path===PREFIX){counts.read++;return ok();}
    if(method==='POST'&&path===`${PREFIX}/refresh`){counts.refresh++;data.revision++;return ok();}
    if(method==='PUT'&&path===PREFIX){
      counts.edit++;
      if(body.expected_revision!==data.revision)return failure(409,'房间表情已更新');
      const item=data.entries.find(row=>row.emoticon_unique===body.emoticon_unique);
      if(!item)return failure(404,'表情已不存在');
      if(typeof body.usage!=='string'||body.usage.length>160||!['self','other','neutral','unknown'].includes(body.perspective))return failure(400,'用途无效');
      Object.assign(item,{usage:body.usage.trim().replace(/\s+/g,' '),perspective:body.perspective,enabled:body.enabled});
      if(!item.facts&&item.usage)item.state='manual';data.revision++;return ok();
    }
    if(method==='POST'&&path===`${PREFIX}/recognize`){
      counts.recognize++;
      if(body.expected_revision!==data.revision)return failure(409,'房间表情已更新');
      if(!data.image_view_ready)return failure(403,'Image View 未就绪');
      data.working=true;data.revision++;return ok();
    }
    return failure(404,'接口不存在');
  }};
}
