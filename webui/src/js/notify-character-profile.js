export function characterStatus(row) {
  if (!row) return '资料暂未读取';
  if (row.status === 'missing') return '资料不存在';
  if (row.status === 'retracted') return '已删除';
  if (row.status === 'disabled') return '已停用';
  return row.usable ? '可用' : '暂不可用';
}

export function characterUrl(value) {
  try {
    const url = new URL(value);
    return ['http:', 'https:'].includes(url.protocol) && !url.username && !url['pass' + 'word'] ? url.href : null;
  } catch { return null; }
}

export function emptyCharacterProfile() {
  return { id:'', name:'', aliases:[], context_aliases:[], description:'', sources:[], variants:[] };
}

export function validateCharacterProfile(profile) {
  if (!profile.id.trim() || !profile.name.trim() || !profile.description.trim()) throw new Error('请填写角色 ID、名称和资料正文。');
  const validId = value => /^[A-Za-z0-9._:-]{1,128}$/.test(value);
  if (!validId(profile.id)) throw new Error('角色 ID 请使用字母、数字、点、冒号、下划线或短横线。');
  if (new TextEncoder().encode(JSON.stringify(profile)).length > 8192) throw new Error('角色资料超过 8 KiB，请精简正文或来源；内容尚未保存。');
  if (profile.aliases.length > 32 || profile.context_aliases.length > 8) throw new Error('别名最多 32 个，语境别名最多 8 个。');
  if ([...profile.aliases, ...profile.context_aliases].some(alias => [...alias].length > 64)) throw new Error('每个别名最多 64 字。');
  if (!profile.sources.length || profile.sources.length > 8 || new Set(profile.sources.map(source => source.id)).size !== profile.sources.length
    || profile.sources.some(source => !validId(source.id) || !characterUrl(source.url) || [...source.version].length > 256)) throw new Error('请至少添加一项来源，使用独立的来源 ID、HTTP(S) 地址和不超过 256 字的版本说明。');
  if (profile.variants.length > 8 || new Set(profile.variants.map(variant => variant.id)).size !== profile.variants.length || profile.variants.some(variant => !validId(variant.id) || !variant.name.trim()
    || !variant.source_ids.length || variant.source_ids.some(id => !profile.sources.some(source => source.id === id))
    || variant.reference && (!characterUrl(variant.reference.url) || !/^[a-f0-9]{64}$/.test(variant.reference.sha256)))) throw new Error('外观版本需独立 ID、名称和至少一项来源；参考图需 HTTP(S) 地址和小写 SHA256。');
  return profile;
}

export function renderCharacterProfileForm({doc,host,draft,changed}) {
  const make = (tag, text) => { const node = doc.createElement(tag); if (text != null) node.textContent = text; return node; };
  const button = (text, action) => { const node = make('button',text); node.type = 'button'; node.className = 'btn-secondary'; node.addEventListener('click',action); return node; };
  const edit = (owner,key,label,{multiline=false,max=0,readonly=false,list=false} = {}) => {
    const holder = make('label',label); const input = make(multiline ? 'textarea' : 'input');
    input.value = list ? owner[key].join('\n') : owner[key]; input.readOnly = readonly;
    if (multiline) input.rows = key === 'description' ? 6 : 3; else input.type = 'text';
    if (max) input.maxLength = max;
    input.dataset.characterField = key;
    input.addEventListener('input',() => {
      if (input.disabled) return;
      owner[key] = list ? input.value.split('\n').map(value => value.trim()).filter(Boolean) : input.value;
      changed();
    });
    holder.append(input); return holder;
  };
  const profile = draft.profile;
  host.replaceChildren(edit(profile,'id','稳定角色 ID',{readonly:draft.revision > 0,max:128}), edit(profile,'name','名称',{max:128}),
    edit(profile,'aliases','别名（每行一个）',{multiline:true,list:true}), edit(profile,'context_aliases','需要角色语境的别名（每行一个）',{multiline:true,list:true}),
    edit(profile,'description','资料正文：保留身份边界、不同作者和不确定之处',{multiline:true}));
  const sources = make('div'); sources.className = 'notify-character-profile-rows';
  const paintSources = () => {
    sources.replaceChildren(make('h4','来源与版本'));
    profile.sources.forEach((source,index) => {
      const row = make('fieldset'); row.append(make('legend',`来源 ${index + 1}`),edit(source,'id','来源 ID（字母、数字、._:-）',{max:128}),
        edit(source,'url','来源地址（HTTP(S)）'),edit(source,'version','版本 / 日期 / 提交说明',{max:256}),
        button('移除此来源',() => { profile.sources.splice(index,1); changed(); paintSources(); paintVariants(); })); sources.append(row);
      row.querySelector('[data-character-field="id"]').addEventListener('change',paintVariants);
    });
    const add = button('添加来源',() => { if (profile.sources.length >= 8) return; profile.sources.push({id:'',url:'',version:''}); changed(); paintSources(); });
    add.disabled = profile.sources.length >= 8; add.dataset.limit = String(add.disabled); sources.append(add);
  };
  const variants = make('div'); variants.className = 'notify-character-profile-rows';
  const paintVariants = () => {
    variants.replaceChildren(make('h4','外观版本'));
    profile.variants.forEach((variant,index) => {
      const row = make('fieldset'); row.append(make('legend',`外观 ${index + 1}`),edit(variant,'id','版本 ID',{max:128}),
        edit(variant,'name','版本名称',{max:128}),edit(variant,'description','外观说明',{multiline:true}));
      const selected = new Set(variant.source_ids);
      for (const sourceId of new Set([...profile.sources.map(source => source.id).filter(Boolean),...selected])) {
        const label = make('label',sourceId); label.className = 'notify-llm-check-row';
        const check = make('input'); check.type = 'checkbox'; check.checked = selected.has(sourceId);
        check.addEventListener('change',() => { if (check.checked) selected.add(sourceId); else selected.delete(sourceId); variant.source_ids = [...selected]; changed(); });
        label.prepend(check); row.append(label);
      }
      const reference = variant.reference || {url:'',sha256:''};
      const refFields = make('div'); refFields.append(edit(reference,'url','参考图地址（可选）'),edit(reference,'sha256','参考图 SHA256（与地址一起填写）',{max:64}));
      refFields.addEventListener('input',() => { variant.reference = reference.url || reference.sha256 ? reference : null; });
      row.append(refFields,button('移除此外观版本',() => { profile.variants.splice(index,1); changed(); paintVariants(); })); variants.append(row);
    });
    const add = button('添加外观版本',() => { if (profile.variants.length >= 8) return; profile.variants.push({id:'',name:'',description:'',source_ids:[],reference:null}); changed(); paintVariants(); });
    add.disabled = profile.variants.length >= 8; add.dataset.limit = String(add.disabled); variants.append(add);
  };
  paintSources(); paintVariants(); host.append(sources,variants);
}
