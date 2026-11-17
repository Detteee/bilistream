import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';

export function createCharacterAssociationFixture() {
  let conflict=false;const calls=[],receipts=new Map();
  const characters={publication:'current',operation_epoch:1,cards:[
    {id:'deepseek.whale',name:'DeepSeek 鲸鱼',aliases:['鲸鱼'],description:'示例审核资料中的角色形象',source:'示例来源',version:'1'},
    {id:'vspo:kurumi_noah',name:'胡桃のあ',aliases:['胡桃诺娅'],description:'示例第三方角色',source:'示例人物资料',version:'1'},
  ],identity:'deepseek.whale',assets:[{file:`${createHash('sha256').update(readFileSync(new URL('../src/icon.png',import.meta.url))).digest('hex').slice(0,32)}.png`,name:'示例角色素材'}],associations:[]};
  const ok=data=>[200,{success:true,data:structuredClone(data)}];
  const fail=message=>[409,{success:false,message,data:{outcome:'not_sent'}}];
  return {characters:()=>characters,operation:id=>receipts.has(id)?ok({receipt:receipts.get(id)}):[404,{success:false,message:'原操作不存在'}],route(method,path,body={}){
    if(path==='/mock/learning-stats')return ok(calls);
    if(path==='/mock/learning-control'){conflict=body.character_conflict===true;if(body.publication)characters.publication=body.publication;return ok(null);}
    if(path!=='/api/notify/llm/characters')return null;
    calls.push({method,path,body});
    if(method==='GET')return ok(characters);
    if(method!=='PUT')return null;
    if(body.operation_epoch!==characters.operation_epoch||body.type!=='asset')return fail('角色管理版本或类型已变化');
    const existing=characters.associations.find(row=>row.file===body.file);
    if(conflict||body.expected_revision!==(existing?.revision||0)){conflict=false;return fail('角色关联已变化');}
    const association={type:'asset',sha256:'a'.repeat(64),depicted:body.depicted,variant:body.variant,source:body.source,reference:body.reference};
    const saved={association,file:body.file,id:'character_asset_fixture',revision:(existing?.revision||0)+1,status:body.enabled?'user_confirmed':'disabled'};
    if(existing)characters.associations.splice(characters.associations.indexOf(existing),1,saved);else characters.associations.push(saved);
    receipts.set(body.operation_id,{epoch:body.operation_epoch,operation_id:body.operation_id,operation_kind:'character_association',result:{kind:'entries'}});return ok({entry:saved});
  }};
}
