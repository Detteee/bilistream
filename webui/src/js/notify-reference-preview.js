export const PREVIEW_OMISSIONS = {budget:'超出本轮参考容量',oversize:'完整内容单元超过容量',index_pending:'来源索引待就绪',no_complete_unit:'没有符合本次查询的完整内容单元'};
export function validReferencePreview(value) {
  return value && Array.isArray(value.selected) && Array.isArray(value.omitted) && typeof value.query_limited==='boolean'
    && value.selected.every(item=>typeof item.source_key==='string'&&typeof item.text==='string'&&typeof item.attribution==='string')
    && value.omitted.every(item=>typeof item.source_key==='string'&&typeof item.reason==='string');
}
export function referenceSourceLabel(key,sources=[]) {
  const source=sources.find(source=>source.id===key||source.source_key===key);
  if(source)return source.title||source.filename||'未命名文档';
  return key.startsWith('learned:')?'已确认知识':key.startsWith('static:')?'配置的频道资料':'文档来源';
}
export function referencePreviewText(preview,sources=[]) {
  if(!validReferencePreview(preview))return '参考内容未读取完整。';
  return [
    `选入 ${preview.selected.length} 个完整内容单元`,
    ...preview.selected.flatMap(item=>[`${item.attribution||referenceSourceLabel(item.source_key,sources)}${item.revision?` · 修订 ${item.revision}`:''}`,item.text]),
    ...preview.omitted.map(item=>`${referenceSourceLabel(item.source_key,sources)}：${PREVIEW_OMISSIONS[item.reason]||'本次未选入'}`),
    ...(preview.query_limited?['此次检索覆盖有限，未选入不代表资料中没有相关内容。']:[]),
  ].join('\n');
}
export function renderReferencePreview(doc,host,preview,sources=[]) {
  if(!host)return;
  const node=(tag,text,css)=>{const value=doc.createElement(tag);value.textContent=text;if(css)value.className=css;return value;};
  host.replaceChildren();
  if(!validReferencePreview(preview)){host.append(node('p','参考内容未读取完整。','settings-help-text'));return;}
  host.append(node('p',`本次选入 ${preview.selected.length} 个完整内容单元。优先摘录也受总容量限制。`,'settings-help-text'));
  for(const item of preview.selected){const section=node('section','', 'notify-llm-reference-preview');section.append(node('strong',`${item.attribution||referenceSourceLabel(item.source_key,sources)}${item.revision?` · 修订 ${item.revision}`:''}`),node('p',item.text,'notify-learned-text'));host.append(section);}
  if(preview.omitted.length){const details=node('details','', 'disclosure-panel disclosure-panel--detail');details.append(node('summary',`${preview.omitted.length} 项未选入`));const list=node('ul','');for(const item of preview.omitted)list.append(node('li',`${referenceSourceLabel(item.source_key,sources)}：${PREVIEW_OMISSIONS[item.reason]||'本次未选入'}`));details.append(list);host.append(details);}
  if(preview.query_limited)host.append(node('p','此次检索覆盖有限，未选入不代表资料中没有相关内容。','settings-help-text'));
}
