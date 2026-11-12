import { pluginUrl } from './notify-plugin-state.js';

export function pluginDom(doc) {
  const make = (tag, text, className) => {
    const node = doc.createElement(tag);
    if (text != null) node.textContent = text;
    if (className) node.className = className;
    return node;
  };
  const button = (text, action, className = 'btn-secondary') => {
    const node = make('button',text,className); node.type = 'button';
    node.addEventListener('click',action); return node;
  };
  const link = (url, text = '查看来源') => {
    const href = pluginUrl(url);
    if (!href) return make('span','来源未标注','settings-help-text');
    const node = make('a',text,'notify-plugin-link'); node.href = href;
    node.target = '_blank'; node.rel = 'noopener noreferrer'; return node;
  };
  const field = (label, control) => {
    const holder = make('label',null,'notify-plugin-field'); holder.append(make('span',label),control); return holder;
  };
  const input = (value = '', type = 'text') => { const node = make('input'); node.type = type; node.value = value; return node; };
  const select = (choices, value = '') => {
    const node = make('select');
    for (const [key,label] of choices) { const option = make('option',label); option.value = key; option.selected = key === value; node.append(option); }
    node.value = value; return node;
  };
  const image = (url, alt, className = 'notify-plugin-artwork-image') => {
    const node = make('img',null,className); node.src = url; node.alt = alt;
    node.loading = 'lazy'; node.referrerPolicy = 'no-referrer';
    node.addEventListener('error',() => { node.hidden = true; node.parentElement?.classList?.add('preview-unavailable'); },{once:true});
    return node;
  };
  return {make,button,link,field,input,select,image};
}
