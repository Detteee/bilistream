import { readFileSync } from 'node:fs';
import { createHash } from 'node:crypto';

const seeds = JSON.parse(readFileSync(new URL('../../src/notify/llm/characters/catalog.json',import.meta.url),'utf8')).map(card => ({
  id:card.id,name:card.name,aliases:card.aliases,context_aliases:card.context_aliases,description:card.description,
  sources:[{id:'original',url:card.source,version:card.version}],
  variants:card.reference?[{id:'original',name:card.version,description:'',source_ids:['original'],reference:card.reference}]:[],
}));

export function createCharacterFixture(associations) {
  let initialized = true;
  let stamp = 1;
  let conflict = false;
  let publication = null;
  const receipts = new Map();
  const referenceUploads = new Map();
  let profiles = seeds.map(profile => ({profile:structuredClone(profile),revision:1,status:'user_confirmed',usable:true}));
  const ok = data => [200,{success:true,data:structuredClone(data)}];
  const fail = (status,message) => [status,{success:false,message,data:{outcome:'not_sent'}}];
  const active = () => initialized ? profiles : seeds.map(profile => ({profile,revision:0,status:'user_confirmed',usable:true}));
  const summary = row => ({id:row.profile.id,entry_id:`profile:${row.profile.id}`,revision:row.revision,name:row.profile.name,
    aliases:row.profile.aliases.slice(0,2),alias_count:row.profile.aliases.length,summary:row.profile.description.slice(0,120),
    status:row.status,usable:row.usable,source_count:row.profile.sources.length,variant_count:row.profile.variants.length});
  const references = id => associations().associations.filter(row => row.association.type === 'persona' ? row.association.character_id === id : row.association.depicted.some(person => person.character_id === id))
    .map((row,index) => ({entry_id:`association:${index}`,revision:row.entry.revision,status:row.entry.value.status,association:row.association}));
  const impactHash = id => createHash('sha256').update(JSON.stringify(references(id))).digest('hex');
  const record = operation => {
    const receipt = {epoch:operation.epoch,operation_id:operation.id,result:{kind:'entries'}};
    receipts.set(operation.id,receipt); stamp++; return ok({receipt});
  };
  return {
    overlay(data) {
      const ids = new Set(data.associations.flatMap(row => row.association.type === 'persona' ? [row.association.character_id] : row.association.depicted.map(person => person.character_id)));
      if (data.identity) ids.add(data.identity);
      return {...data,cards:undefined,initialized,publication:publication || data.publication || 'current',references:[...ids].map(id => {
        const row = active().find(item => item.profile.id === id);
        return row ? summary(row) : {id,name:id,status:'missing',usable:false,revision:0,entry_id:null};
      })};
    },
    control(body) {
      if (body.count != null) {
        profiles = body.count === 9 ? seeds.map(profile => ({profile:structuredClone(profile),revision:1,status:'user_confirmed',usable:true}))
          : Array.from({length:body.count},(_,index) => ({profile:{id:`fixture.role.${index+1}`,name:`示例角色 ${String(index+1).padStart(3,'0')}`,aliases:[`远页别名${index+1}`,'第二别名','第三别名'],context_aliases:[],
            description:`示例角色 ${index+1} 的固定资料。外观不能单独证明身份；动作不成为机器人经历。`,sources:[{id:'fixture',url:'https://example.com/character',version:'fixture-v1'}],variants:[]},revision:1,status:'user_confirmed',usable:true}));
        initialized = true; associations().associations = []; stamp++;
      }
      if (body.initialized != null) initialized = body.initialized;
      if (body.conflict != null) conflict = body.conflict;
      if (body.publication) publication = body.publication;
      if (body.selected) associations().associations = [{association:{type:'persona',persona_id:'builtin',character_id:body.selected},entry:{revision:7,value:{status:'user_confirmed'}}}];
    },
    route(action,payload) {
      if (action === 'learning_operation') return receipts.has(payload.id) ? ok(receipts.get(payload.id)) : null;
      if (action === 'character_reference_upload') {
        const bytes = Buffer.from(payload.base64 || '', 'base64');
        const sha256 = createHash('sha256').update(bytes).digest('hex');
        if (!bytes.length || bytes.length > 3 * 1024 * 1024 - 4096 || payload.sha256 !== sha256 || payload.operation_id !== `r${sha256}`) return fail(400, '参考图或上传标识无效');
        if (!referenceUploads.has(payload.operation_id)) {
          const format = bytes.subarray(0, 3).toString() === 'GIF' ? 'gif' : bytes.subarray(8, 12).toString() === 'WEBP' ? 'webp' : 'png';
          const asset = { id: `ref-${sha256.slice(0, 16)}`, file: `${sha256.slice(0, 32)}.${format}`, sha256,
            bytes: bytes.length, name: payload.name, reference_only: true };
          referenceUploads.set(payload.operation_id, { asset, base64: payload.base64, content_type: `image/${format}` });
          associations().assets.push(asset);
        }
        return ok({ operation_id: payload.operation_id, asset: referenceUploads.get(payload.operation_id).asset, associated: false });
      }
      if (action === 'character_reference_upload_status') {
        const upload = referenceUploads.get(payload.operation_id);
        return upload ? ok({ operation_id: payload.operation_id, asset: upload.asset, associated: false })
          : [404, { success: false, message: '尚未找到上传结果', data: { code: 'reference_upload_missing' } }];
      }
      if (action === 'character_asset') {
        const upload = [...referenceUploads.values()].find(value => value.asset.file === payload.file);
        if (upload) return ok({ content_type: upload.content_type, base64: upload.base64 });
      }
      if (!action.startsWith('character_') || ['character_asset','character_save'].includes(action)) return null;
      if (action === 'character_catalogue') {
        const query = (payload.query || '').toLowerCase();
        const rows = active().filter(row => (!payload.status || payload.status === 'usable' ? row.usable : payload.status === 'all' || row.status === payload.status)
          && (!query || [row.profile.id,row.profile.name,...row.profile.aliases,...row.profile.context_aliases].some(value => value.toLowerCase().includes(query))));
        const [version,offset] = payload.cursor ? payload.cursor.split(':').map(Number) : [stamp,0];
        if (version !== stamp) return fail(409,'目录版本已变化');
        const limit = Math.min(50,payload.limit || 25);
        return ok({initialized,items:rows.slice(offset,offset+limit).map(summary),total:rows.length,next_cursor:offset+limit<rows.length?`${stamp}:${offset+limit}`:null,operation_epoch:1,stamp:String(stamp)});
      }
      if (action === 'character_initialize_preview') return ok({initialized,profiles:seeds,implicit_persona_id:'builtin',all_members_ready:true,members:[],operation_epoch:1,lifecycle_active:true});
      if (action === 'character_initialize') {
        if (!initialized) { initialized = true; profiles = seeds.map(profile => ({profile:structuredClone(profile),revision:1,status:'user_confirmed',usable:true})); }
        return record(payload.operation);
      }
      const id = payload.profile?.id || payload.id; const row = active().find(item => item.profile.id === id);
      if (action === 'character_detail') return row ? ok({...row,initialized,entry_id:`profile:${id}`,operation_epoch:1,publication:publication || 'current'}) : fail(404,'角色资料不存在');
      if (action === 'character_profile_delete_preview') return row && row.revision === payload.expected_revision ? ok({id,expected_revision:row.revision,impact_hash:impactHash(id),references:references(id)}) : fail(409,'资料版本已变化');
      if (!initialized) return fail(409,'角色资料尚未初始化');
      if (conflict || (row?.revision || 0) !== payload.expected_revision) { conflict = false; return fail(409,'资料版本已变化'); }
      if (payload.operation?.epoch !== 1) return fail(409,'管理版本已变化');
      if (action === 'character_profile_delete' || row?.usable && payload.enabled === false) {
        if (payload.impact_hash !== impactHash(id)) return fail(409,'关联影响已变化');
      }
      if (action === 'character_profile_save') {
        if (row?.status === 'retracted') return fail(409,'已删除的资料不可复活');
        const saved = {profile:structuredClone(payload.profile),revision:payload.expected_revision+1,status:payload.enabled?'user_confirmed':'disabled',usable:payload.enabled};
        if (row) profiles.splice(profiles.indexOf(row),1,saved); else profiles.push(saved);
        return record(payload.operation);
      }
      if (action === 'character_profile_delete' && row) { row.status = 'retracted'; row.usable = false; row.revision++; return record(payload.operation); }
      return fail(400,'未知角色操作');
    },
  };
}
