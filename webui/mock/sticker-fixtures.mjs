// Mutable sticker API fixture for compiled controls; Rust tests own validation.
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { inflateRawSync } from 'node:zlib';

const PREFIX='/api/notify/llm/stickers';
function zipFiles(files) {
  const local=[],central=[];let offset=0;
  const crc=bytes=>{let value=0xffffffff;for(const byte of bytes){value^=byte;for(let bit=0;bit<8;bit++)value=(value>>>1)^(value&1?0xedb88320:0);}return(value^0xffffffff)>>>0;};
  for(const [name,bytes] of files) {
    const encoded=Buffer.from(name), checksum=crc(bytes), header=Buffer.alloc(30),entry=Buffer.alloc(46);
    header.writeUInt32LE(0x04034b50);header.writeUInt16LE(20,4);header.writeUInt32LE(checksum,14);header.writeUInt32LE(bytes.length,18);header.writeUInt32LE(bytes.length,22);header.writeUInt16LE(encoded.length,26);
    entry.writeUInt32LE(0x02014b50);entry.writeUInt16LE(20,4);entry.writeUInt16LE(20,6);entry.writeUInt32LE(checksum,16);entry.writeUInt32LE(bytes.length,20);entry.writeUInt32LE(bytes.length,24);entry.writeUInt16LE(encoded.length,28);entry.writeUInt32LE(offset,42);
    local.push(header,encoded,bytes);central.push(entry,encoded);offset+=30+encoded.length+bytes.length;
  }
  const directory=Buffer.concat(central),end=Buffer.alloc(22);end.writeUInt32LE(0x06054b50);end.writeUInt16LE(files.length,8);end.writeUInt16LE(files.length,10);end.writeUInt32LE(directory.length,12);end.writeUInt32LE(offset,16);
  return Buffer.concat([...local,directory,end]);
}
function unzipFiles(bytes) {
  const end=bytes.lastIndexOf(Buffer.from('504b0506','hex'));if(end<0)throw new Error('ZIP 无法读取');
  let cursor=bytes.readUInt32LE(end+16);const out=[];
  for(let i=0;i<bytes.readUInt16LE(end+10);i++) {
    if(bytes.readUInt32LE(cursor)!==0x02014b50)throw new Error('ZIP 无法读取');
    const size=bytes.readUInt32LE(cursor+20),method=bytes.readUInt16LE(cursor+10),nameSize=bytes.readUInt16LE(cursor+28),extra=bytes.readUInt16LE(cursor+30),comment=bytes.readUInt16LE(cursor+32),offset=bytes.readUInt32LE(cursor+42);
    const name=bytes.subarray(cursor+46,cursor+46+nameSize).toString();
    if(name.includes('..') || name.startsWith('/') || name.includes('\\'))throw new Error('ZIP 路径无效');
    const start=offset+30+bytes.readUInt16LE(offset+26)+bytes.readUInt16LE(offset+28),data=bytes.subarray(start,start+size);
    out.push([name,method===8?inflateRawSync(data):data]);cursor+=46+nameSize+extra+comment;
  }
  return out;
}

export function createStickerFixture(now) {
  const picture=readFileSync(new URL('../src/icon.png',import.meta.url));
  const blobs=new Map();let nextId=1;
  const gallery={revision:1,packs:[
    {id:'local',name:'本地收藏',version:'1.0.0',enabled:true,categories:{legacy:{description:'按原来的名字或标签选择表情'}}},
    {id:'reactions',name:'日常反应',version:'1.0.0',enabled:true,license:'MIT',categories:{happy:{description:'开心、庆祝或积极回应'},sad:{description:'遗憾或安慰'}}},
  ],items:[],rules:{default_packs:['local'],groups:{}},groups:[{local_id:1,label:'示例群 001'},{local_id:2,label:'示例群 002'}]};
  const add=(pack,category,name,bytes=picture,tags=[])=>{
    const file=`${createHash('sha256').update(bytes).digest('hex').slice(0,32)}.png`;blobs.set(file,bytes);
    const existing=gallery.items.find(item=>item.pack_id===pack&&item.category===category&&item.name===name&&item.file===file);
    if(existing){if(tags.length)existing.tags=tags;return existing;}
    const item={id:`mock-image-${nextId++}`,pack_id:pack,category,name,file,bytes:bytes.length,tags,at:now()};gallery.items.push(item);return item;
  };
  add('local','legacy','开心',picture,['庆祝']);add('local','legacy','猫猫');add('reactions','happy','点赞');add('reactions','sad','抱抱');
  let pending=Array.from({length:27},(_,index)=>({id:`mock-review-${index+1}`,local_id:index===26?3:index%2+1,group_label:index===26?'示例群 003（已解绑）':`示例群 00${index%2+1}`,group_bound:index!==26,
    file:gallery.items[0].file,bytes:picture.length,first_seen_at:now()-index*60,expires_at:now()+7*86400,
    facts:{visible_text:index%2?'你又熬夜了':'我先睡了',visual:'示例图片中的困倦表情',suggested_usage:'熬夜后的困倦表达',perspective:index%2?'other':'self'},
    source:{kind:['current','quote','previous'][index%3],text:'示例来源文字：今晚又熬夜了'},suggested_name:`示例待审图片 ${String(index+1).padStart(3,'0')}`}));
  let writing=false;
  const view=()=>JSON.parse(JSON.stringify({...gallery,packs:gallery.packs.map(pack=>({...pack,count:gallery.items.filter(item=>item.pack_id===pack.id).length,export_skipped:gallery.items.filter(item=>item.pack_id===pack.id&&item.understanding).length}))}));
  const ok=data=>{
    if(writing){gallery.revision++;if(data&&Object.hasOwn(data,'revision'))data.revision=gallery.revision;if(data?.gallery)data.gallery.revision=gallery.revision;if(data?.review)data.review.revision=gallery.revision;}
    return [200,{success:true,data}];
  },failure=(message,status=400,code='invalid_field')=>[status,{success:false,message,data:{code}}];
  const review=(query=new URLSearchParams())=>{
    const group=Number(query.get('local_id'))||null,filtered=pending.filter(item=>!group||item.local_id===group),pages=Math.max(1,Math.ceil(filtered.length/24));
    const page=Math.max(1,Math.min(pages,Number(query.get('page'))||1));
    return {revision:gallery.revision,items:JSON.parse(JSON.stringify(filtered.slice((page-1)*24,page*24))),page,pages,total:filtered.length,groups:gallery.groups,
      counts:{total:pending.length,bytes:pending.length?picture.length:0,groups:Object.fromEntries([1,2,3].map(id=>[id,pending.filter(item=>item.local_id===id).length]))},limits:{pending:128,per_group:16,bytes:33554432,ttl_secs:604800,page_size:24}};
  };
  const installed=(id,name,source)=>{
    if(gallery.packs.some(pack=>pack.id===id))return failure('这个表情包已存在，不会覆盖已有修改',409);
    gallery.packs.push({id,name,version:'1.0.0',enabled:true,source,categories:{general:{description:'日常聊天中的自然反应'}}});add(id,'general','新表情');
    return ok({installed:id,gallery:view()});
  };
  return {view,route(method,path,body={},query=new URLSearchParams()) {
    if(!path.startsWith(PREFIX))return null;
    writing=['POST','PUT','DELETE'].includes(method);
    if(path===`${PREFIX}/review`&&method==='GET')return ok(review(query));
    const reviewMatch=path.match(/\/review\/([^/]+)$/),meaningMatch=path.match(/\/items\/([^/]+)\/meaning$/);
    if(reviewMatch||meaningMatch) {
      if(body.expected_revision!==gallery.revision)return failure('图库已更新',409,'revision_conflict');
      if(meaningMatch&&method==='PUT') {
        const item=gallery.items.find(item=>item.id===decodeURIComponent(meaningMatch[1])&&item.understanding);
        if(!item)return failure('图片不存在',404,'sticker_missing');
        if(!body.usage?.trim()||Array.from(body.usage).length>160||!['self','other','neutral','unknown'].includes(body.perspective))return failure('群内用途无效');
        item.understanding={...item.understanding,usage:body.usage.trim(),perspective:body.perspective};return ok(view());
      }
      const item=pending.find(item=>item.id===decodeURIComponent(reviewMatch[1]));
      if(!item)return failure('图片不存在',404,'sticker_missing');
      if(method==='PUT') {
        if(body.action!=='approve'||!item.group_bound||!gallery.packs.some(pack=>pack.id===body.pack_id&&pack.categories[body.category])||!body.name?.trim()||Array.from(body.name).length>64||!body.usage?.trim()||Array.from(body.usage).length>160||!['self','other','neutral','unknown'].includes(body.perspective))return failure('审核参数无效');
        const saved=add(body.pack_id,body.category,body.name,picture,body.tags||[]);
        saved.understanding={local_id:item.local_id,facts:item.facts,usage:body.usage,perspective:body.perspective};
      } else if(method!=='DELETE')return failure('审核方法无效');
      pending=pending.filter(row=>row.id!==item.id);return ok({gallery:view(),review:review()});
    }
    if(path===PREFIX) {
      if(method==='GET')return ok(view());
      if(method==='POST') {
        const pack=query.get('pack_id') || 'local',category=query.get('category') || 'legacy',name=query.get('name') || '';
        if(!gallery.packs.some(held=>held.id===pack&&held.categories[category]) || !name.trim())return failure('选择表情包、分类和图片名字');
        return ok({sticker:add(pack,category,name,Buffer.isBuffer(body)?body:picture,String(query.get('tags') || '').split(',').filter(Boolean))});
      }
    }
    if(path===`${PREFIX}/packs`&&method==='POST') {
      if(gallery.packs.some(pack=>pack.id===body.id))return failure('这个表情包已存在，不会覆盖已有修改',409);
      if(!/^[a-z0-9][a-z0-9._-]{1,63}$/.test(body.id || '') || !body.name?.trim())return failure('填写有效的包标识和名称');
      gallery.packs.push({id:body.id,name:body.name,version:'1.0.0',enabled:true,categories:{general:{description:'适合日常聊天'}}});return ok(view());
    }
    if(path===`${PREFIX}/tags`&&method==='PUT') {
      const item=gallery.items.find(item=>body.id ? item.id===body.id : item.file===body.file && item.pack_id==='local');
      if(!item)return failure('图片不存在',404);item.tags=body.tags || [];return ok({sticker:item});
    }
    if(path===`${PREFIX}/rules`&&method==='PUT') {gallery.rules=JSON.parse(JSON.stringify(body));return ok(view());}
    if(path===`${PREFIX}/community`&&method==='GET')return ok({
      packs:[{id:'community-reactions',name:'社区反应包',description:'按情绪分类的社区表情。',maintainer:'示例作者',license:'MIT',verified:true,tags:['日常','happy'],previews:[`${PREFIX}/${gallery.items[0]?.file}`],source:{type:'github',repo:'example/reactions',ref:'main',subpath:'.'}}],
      meta:{sources:[{id:'astrbot-community',label:'AstrBot 表情包社区索引',url_host:'raw.githubusercontent.com',pack_count:1,refreshed_at:'2026-11-03T04:22:43Z',ok:true}],total:1},
    });
    if(path===`${PREFIX}/install`&&method==='POST')return installed(body.community_id || 'from-github',body.community_id?'社区反应包':'GitHub 收藏',body.source || {type:'github',repo:'example/reactions',ref:'main',subpath:'.'});
    if(path===`${PREFIX}/import`&&method==='POST') {
      try {
        const files=unzipFiles(body),manifestFile=files.find(([name])=>name.endsWith('manifest.json'));if(!manifestFile)throw new Error('ZIP 缺少 manifest.json');
        const manifest=JSON.parse(manifestFile[1].toString()),root=manifestFile[0].replace(/manifest.json$/,'');
        if(!manifest.id || !manifest.categories)throw new Error('表情包清单不完整');
        if(gallery.packs.some(pack=>pack.id===manifest.id))return failure('这个表情包已存在，不会覆盖已有修改',409);
        const images=files.filter(([path])=>path.startsWith(`${root}memes/`)&&!path.endsWith('/'));
        if(!images.length)throw new Error('表情包缺少图片');
        gallery.packs.push({...manifest,enabled:true});
        for(const [path,bytes] of images)add(manifest.id,path.slice(root.length).split('/')[1],path.split('/').at(-1).replace(/\.[^.]+$/,''),bytes);
        return ok({installed:manifest.id,gallery:view()});
      }catch(error){return failure(error.message);}
    }
    if(path===`${PREFIX}/items/bulk`&&method==='POST') {
      const selected=body.ids || [],items=selected.map(id=>gallery.items.find(item=>item.id===id&&item.pack_id===body.pack_id));
      if(!selected.length || items.some(item=>!item))return failure('图片已不存在',404);
      if(body.action==='move') {
        if(!gallery.packs.some(pack=>pack.id===body.target_pack&&pack.categories[body.category]))return failure('目标分类不存在');
        for(const item of items){item.pack_id=body.target_pack;item.category=body.category;}
      }else gallery.items=gallery.items.filter(item=>!selected.includes(item.id));
      return ok({...view(),changed:items.length});
    }
    const match=path.slice(PREFIX.length).match(/^\/packs\/([^/]+)(?:\/categories(?:\/([^/]+))?|\/(export))?$/);
    if(match) {
      const id=decodeURIComponent(match[1]),pack=gallery.packs.find(pack=>pack.id===id);if(!pack)return failure('表情包不存在',404);
      if(match[3]&&method==='GET') {
        const manifest={schema_version:1,id:pack.id,name:pack.name,version:pack.version,categories:pack.categories};
        const files=[[`${id}/manifest.json`,Buffer.from(JSON.stringify(manifest))],...gallery.items.filter(item=>item.pack_id===id&&!item.understanding).map(item=>[`${id}/memes/${item.category}/${item.id}.png`,blobs.get(item.file)])];
        return [200,zipFiles(files),{'Content-Type':'application/zip','Content-Disposition':`attachment; filename="${id}.zip"`}];
      }
      if(path.includes('/categories')) {
        const category=match[2]?decodeURIComponent(match[2]):null;
        if(method==='DELETE') {
          if(Object.keys(pack.categories).length===1)return failure('每个表情包至少保留一个分类');
          delete pack.categories[category];gallery.items=gallery.items.filter(item=>item.pack_id!==id||item.category!==category);
        }else {
          if(!body.name?.trim() || !body.description?.trim())return failure('分类名和用途说明都要填写');
          if(body.name!==category&&pack.categories[body.name])return failure('分类已存在');
          if(category){delete pack.categories[category];for(const item of gallery.items)if(item.pack_id===id&&item.category===category)item.category=body.name;}
          pack.categories[body.name]={description:body.description};
        }
      }else if(method==='DELETE') {
        gallery.packs=gallery.packs.filter(pack=>pack.id!==id);gallery.items=gallery.items.filter(item=>item.pack_id!==id);
        gallery.rules.default_packs=gallery.rules.default_packs.filter(held=>held!==id);for(const ids of Object.values(gallery.rules.groups))ids.splice(0,ids.length,...ids.filter(held=>held!==id));
      }else {pack.name=body.name;pack.enabled=body.enabled!==false;}
      return ok(view());
    }
    if(method==='GET') {const file=decodeURIComponent(path.slice(PREFIX.length+1));if((gallery.items.some(item=>item.file===file)||pending.some(item=>item.file===file))&&blobs.has(file))return [200,blobs.get(file),{'Content-Type':'image/png'}];}
    return failure('图库接口不存在',404);
  }};
}
