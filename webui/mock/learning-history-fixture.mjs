export function learningHistoryFixture() {
  const audience = {kind:'community',domain:{kind:'bili_room',room_id:77}};
  const make = (id, target, kind, text, status, sequence, extra={}) => {
    const value = {kind,topic:'示例别名',predicate:'meaning',text,context:'示例直播讨论',audience,status,evidence_ids:['fixture-source'],valid_from:null,expires_at:null,...extra};
    const after = {id:target,revision:1,change_id:id,batch_id:'fixture-window',created_at:1794100000,updated_at:1794100000+sequence,value};
    return {change:{id,target_id:target,sequence,at:after.updated_at,author:'learning',before:null,after,reverts:null,reviewed_at:null},digest:String(sequence).repeat(64),
      member_display:null,group_key:target,group_kind:'target',source_labels:['B站弹幕'],stage:'local',
      current_target:{exists:true,revision:1,status,usable:status==='observed',reason:status==='observed'?'eligible':'candidate'}};
  };
  const pending=make('lc_projection_pending','le_projection','glossary','示例别名在这次直播话题里指示例频道001。','candidate',1);
  const retired=make('lc_projection_retired','le_projection','glossary',pending.change.after.value.text,'retracted',2);
  retired.change.before=structuredClone(pending.change.after);retired.change.after.revision=2;
  const reviewed=make('lc_projection_reviewed','le_public','glossary',pending.change.after.value.text,'observed',3,{audience:{kind:'global'}});
  for(const item of [pending,retired,reviewed]){item.group_key='proven-projection-process';item.group_kind='projection';}
  for(const item of [pending,retired])item.current_target={exists:true,revision:2,status:'retracted',usable:false,reason:'retracted'};
  reviewed.stage='public_review';reviewed.source_labels=['B站弹幕','公开内容整理（已复核）'];
  const local=make('lc_alias_local','le_alias_local','glossary','示例别名在本直播间的另一段原话中指示例频道001。','observed',4);
  const unproven=make('lc_alias_unproven','le_alias_unproven','glossary','同名词在另一段独立材料中的解释，尚无同一来源证明。','candidate',5);
  const member=make('lc_member_note','le_member_note','member_note','这位观众明确说自己更喜欢周末看合作游戏。','observed',6,{topic:'Bili观众',predicate:'preference',audience:{kind:'member',domain:audience.domain,origin:{kind:'bili_room',room_id:77},key:'fixture-member'}});
  member.member_display='示例观众001';
  const episode=make('lc_episode','le_episode','episode','本场大家讨论了一次临时换游戏的安排。','observed',7,{topic:'示例临时安排'});
  const items=[episode,member,unproven,local,reviewed,retired,pending];
  const entries=[episode,member,unproven,local,reviewed,retired].map(item=>({...structuredClone(item.change.after),member_display:item.member_display}));
  return {items,entries};
}
