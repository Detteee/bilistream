import { getJson, jsonRequest } from './api.js';
import { STICKER_PERSPECTIVES } from './notify-llm-sticker-view.js';
import { publishNotifyScope } from './notify-scope-status.js';
import { BILI_EMOTE_PATH, BILI_EMOTE_IDS, BILI_EMOTE_PAGE_SIZE, biliEmoteState, normalizeBiliEmotes,
  biliEmoteDraft, acceptBiliEmotes, biliEmoteProblem, biliEmotePayload, biliEmoteError,
  biliEmoteStatus, biliEmotePermission, biliEmoteRows, biliEmoteImage } from './notify-llm-bili-sticker-state.js';

const elements=doc=>Object.fromEntries(Object.entries(BILI_EMOTE_IDS).map(([key,id])=>[key,doc.getElementById(id)]));

function publishBiliEmoteScope(doc,state) {
  const ui=biliEmoteState(state),draft=ui.draft;
  const dirty=Boolean(draft && (draft.usage!==draft.item.usage || draft.perspective!==draft.item.perspective
    || draft.enabled!==(draft.item.enabled!==false)));
  publishNotifyScope({id:'bili-emotes',label:'B站房间表情',target:BILI_EMOTE_IDS.panel,
    state:ui.scopeFailure==='pending'?'pending':ui.scopeSaving?'saving':ui.scopeFailure || (ui.stale?'error':dirty?'dirty':ui.data?'clean':'unloaded'),
    detail:ui.scopeFailure||ui.stale?ui.error:'用途、视角与开关独立保存到当前房间。'},doc);
}

export function renderBiliStickers(doc,state,handlers,disabled=false) {
  const els=elements(doc);if(!els.panel)return;
  const ui=biliEmoteState(state),data=ui.data,draft=ui.draft;
  publishBiliEmoteScope(doc,state);
  els.panel.hidden=state.stickersUI?.tab!=='bilibili';
  const node=(tag,text='',className='')=>{const el=doc.createElement(tag);el.textContent=text;el.className=className;return el;};
  const image=item=>{
    const img=node('img');const url=biliEmoteImage(item.url);
    if(url)img.src=url;img.alt=item.name;img.loading='lazy';img.decoding='async';img.referrerPolicy='no-referrer';
    return img;
  };
  const set=(key,text)=>{if(els[key].textContent!==text)els[key].textContent=text;};
  const fresh=Boolean(data&&!ui.stale),canAnalyze=fresh&&data.available&&data.image_view_ready&&!data.working;
  set('room',data?.room_id ? `直播间 ${data.room_id}` : '主账号直播间尚未确认');
  set('status',!data?'读取已保存的目录与理解，查看当前状态。':[
    data.available?'当前账号的房间权限已确认':'目录或账号权限待刷新',
    data.working?'正在逐张理解，可稍后重新读取结果':data.image_view_ready?'Image View 已就绪':'未配置 Image View，可手动填写用途',
  ].join(' · '));
  for(const key of ['read','refresh','filter','cancel'])els[key].disabled=disabled;
  els.refresh.disabled=disabled||ui.stale;
  els.recognize.disabled=disabled||!canAnalyze||!data.entries.some(row=>row.state==='pending'||row.state==='failed');
  set('error',ui.error);els.error.hidden=!ui.error;set('result',ui.result);
  const rows=biliEmoteRows(ui),pages=Math.max(1,Math.ceil(rows.length/BILI_EMOTE_PAGE_SIZE));
  ui.page=Math.min(ui.page,pages-1);
  set('count',data?`${rows.length} 张${ui.filter?'符合筛选':''} · 已理解 ${data.entries.filter(row=>['ready','manual'].includes(row.state)).length} / ${data.entries.length} 张`:'');
  set('empty',data?'当前筛选下没有房间表情。':'打开面板后读取目录；也可以点击「重新读取」。');
  els.empty.hidden=rows.length>0;
  els.grid.replaceChildren(...rows.slice(ui.page*BILI_EMOTE_PAGE_SIZE,(ui.page+1)*BILI_EMOTE_PAGE_SIZE).map(item=>{
    const card=node('button','','btn-ghost compact-btn notify-sticker-review-tile notify-bili-emote-tile');
    card.type='button';card.disabled=disabled;card.dataset.emoteId=item.emoticon_unique;
    card.setAttribute('aria-pressed',String(draft?.item.emoticon_unique===item.emoticon_unique&&draft.room_id===data.room_id));
    card.setAttribute('aria-label',`编辑 ${item.name} 的房间用途`);
    card.append(image(item),node('strong',item.name),node('small',item.package||'房间表情'),
      node('small',biliEmoteStatus(item)),node('small',biliEmotePermission(item,data),'settings-help-text'),
      node('small',item.enabled?'参与选择':'已停用','settings-help-text'));
    card.addEventListener('click',()=>handlers.biliEmoteSelect?.(item));return card;
  }));
  set('page',`${ui.page+1} / ${pages}`);
  els.prev.disabled=disabled||ui.page===0;els.next.disabled=disabled||ui.page>=pages-1;
  els.editor.hidden=!draft;
  if(!draft)return;
  const facts=draft.item.facts,list=node('dl'),text=node('div');
  for(const [label,value] of [
    ['表情',draft.item.name],['适用房间',String(draft.room_id)],['理解状态',biliEmoteStatus(draft.item)],
    ['发送权限',biliEmotePermission(draft.item,data)],
    ['图中文字',facts?.visible_text||'尚无已保存的文字识别'],['画面事实',facts?.visual||'尚无已保存的画面理解'],
    ['初步用途',facts?.suggested_usage||'尚无自动建议'],['初步视角',STICKER_PERSPECTIVES[facts?.perspective]||'不确定'],
  ])list.append(node('dt',label),node('dd',value));
  text.append(list);els.context.replaceChildren(image(draft.item),text);
  if(els.usage.value!==draft.usage)els.usage.value=draft.usage;
  if(!els.perspective.options?.length)els.perspective.replaceChildren(...Object.entries(STICKER_PERSPECTIVES).map(([value,label])=>{const option=node('option',label);option.value=value;return option;}));
  els.perspective.value=draft.perspective;els.enabled.checked=draft.enabled;
  for(const key of ['usage','perspective','enabled'])els[key].disabled=disabled;
  const writable=fresh&&Number.isSafeInteger(draft.expected_revision);
  els.save.disabled=disabled||!writable;
  els.reanalyze.disabled=disabled||!writable||!canAnalyze;
}

export function bindBiliStickers({doc,state,getView,render,setBusy,notify}) {
  const ui=biliEmoteState(state),els=elements(doc);
  let epoch=0,ownsBusy=false;
  const ready=()=>Boolean(els.panel&&getView()?.ready&&!state.busy);
  const confirm=text=>typeof window==='undefined'||window.confirm(text);
  const request=async(method,suffix='',body)=>{
    const result=method==='GET'?await getJson(BILI_EMOTE_PATH):await jsonRequest(method,`${BILI_EMOTE_PATH}${suffix}`,body,{replayAfterLogin:false});
    if(result?.success!==true)throw new Error('unconfirmed emote operation');
    return result.data;
  };
  async function run(action,mutation=false) {
    if(!ready())return;
    const token=++epoch;ui.error='';ui.result='';ownsBusy=true;ui.scopeSaving=mutation;setBusy(true);render();
    try {const apply=await action();if(token===epoch){apply();ui.scopeFailure=null;}}
    catch(error){if(token===epoch){ui.error=biliEmoteError(error);if(error?.status!==400)ui.stale=true;
      if(mutation)ui.scopeFailure=error?.status===409?'conflict':!error?.status||error.status>=500?'pending':'error';
      else ui.scopeFailure ||= 'error';}}
    finally{if(token===epoch){ownsBusy=false;ui.scopeSaving=false;setBusy(false);render();}}
  }
  const read=()=>run(async()=>{const raw=await request('GET');return()=>{
    acceptBiliEmotes(ui,raw);if(!ui.error)ui.result=ui.draft?'已重新读取，编辑草稿已保留。确认后可保存。':'已读取保存的目录与理解。';
  };});
  const refresh=()=>{if(ui.stale)return;return run(async()=>{const raw=await request('POST','/refresh',{});return()=>{
    acceptBiliEmotes(ui,raw);if(!ui.error)ui.result='房间目录已刷新；已有理解和编辑草稿已保留。';
  };},true);};
  function select(item) {
    if(!ready()||!ui.data)return;
    if(ui.draft?.item.emoticon_unique===item.emoticon_unique&&ui.draft.room_id===ui.data.room_id){els.usage.focus();return;}
    if(ui.draft&&!confirm('放弃当前表情的未保存编辑，查看另一张？'))return;
    ui.draft=biliEmoteDraft(item,ui.data);ui.result='';render();els.usage.focus();
  }
  const save=()=>{
    const draft=ui.draft;
    if(!ready()||!draft||ui.stale||!Number.isSafeInteger(draft.expected_revision))return;
    const problem=biliEmoteProblem(draft);if(problem){ui.error=problem;render();return;}
    const payload=biliEmotePayload(draft);
    return run(async()=>{
      const raw=await request('PUT','',payload),data=normalizeBiliEmotes(raw);
      const item=data?.entries.find(row=>row.emoticon_unique===payload.emoticon_unique);
      if(!data||data.revision<=payload.expected_revision||data.room_id!==draft.room_id||!item
        ||item.enabled!==payload.enabled||item.perspective!==payload.perspective
        ||biliEmoteProblem({enabled:item.enabled,usage:item.usage,perspective:item.perspective}))throw new Error('unconfirmed emote edit');
      return()=>{acceptBiliEmotes(ui,data,{saved:true});ui.result='房间表情的用途与开关已保存。';notify?.(ui.result,'success');};
    },true);
  };
  function recognize(selected) {
    if(!ready()||!ui.data||ui.stale||!ui.data.available||!ui.data.image_view_ready||ui.data.working)return;
    if(selected&&!ui.draft)return;
    if(!confirm(selected?'重新理解这张表情会调用 Image View，并检查图片是否更新。继续？':'理解尚未完成的表情会逐张调用 Image View，已缓存的成功理解将复用。继续？'))return;
    const payload={expected_revision:ui.data.revision,emoticon_unique:selected?ui.draft.item.emoticon_unique:null};
    return run(async()=>{const raw=await request('POST','/recognize',payload);return()=>{
      acceptBiliEmotes(ui,raw);if(!ui.error)ui.result='已提交理解任务；可稍后重新读取结果。';
    };},true);
  }
  function wire() {
    if(!els.panel)return;
    const on=(key,event,fn)=>els[key]?.addEventListener(event,fn);
    on('read','click',read);on('refresh','click',refresh);on('recognize','click',()=>recognize(false));
    on('save','click',save);on('reanalyze','click',()=>recognize(true));
    on('cancel','click',()=>{if(ready()&&(!ui.draft||confirm('关闭编辑并放弃未保存的改动？'))){ui.draft=null;render();}});
    for(const key of ['usage','perspective','enabled'])on(key,key==='usage'?'input':'change',()=>{if(ui.draft){
      ui.draft[key]=key==='enabled'?els[key].checked:els[key].value;
      if(!ui.stale)ui.scopeFailure=null;
      publishBiliEmoteScope(doc,state);
    }});
    on('filter','input',()=>{ui.filter=els.filter.value;ui.page=0;render();});
    on('prev','click',()=>{if(ready()){ui.page=Math.max(0,ui.page-1);render();}});
    on('next','click',()=>{if(ready()){ui.page++;render();}});
    doc.addEventListener('webui-auth-changed',()=>{
      epoch++;ui.stale=true;ui.error='登录状态已变化，草稿已保留，请重新读取。';
      if(ui.scopeSaving)ui.scopeFailure='pending';
      ui.scopeSaving=false;
      if(ownsBusy){ownsBusy=false;setBusy(false);}render();
    });
  }
  return {wire,open:()=>{if(!ui.data)return read();},handlers:{biliEmoteSelect:select}};
}
