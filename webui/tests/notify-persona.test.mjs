// Saved identity behavior through the real panel controller and current API.
import test from 'node:test';
import assert from 'node:assert/strict';
import { installSharedFixture } from './shared-settings-fixture.mjs';
if (!globalThis.document) globalThis.document = { addEventListener() {} };
const { createLlmPanel } = await import('../src/js/notify-llm-forms.js');
const { IDS, llmElements } = await import('../src/js/notify-llm-view.js');
const { normalizePersonas, personaSaveBody, personaTableAfterDelete, validatePersonaCards } = await import('../src/js/notify-persona-model.js');
const { renderPersonaInto } = await import('../src/js/notify-llm-cards.js');
class FakeElement {
  constructor(tagName) {
    this.tagName = String(tagName).toUpperCase();
    this.children = [];
    this.listeners = new Map();
    this.dataset = {};
    this.attributes = {};
    this.className = '';
    this.id = '';
    this.value = '';
    this.hidden = false;
    this.disabled = false;
    this.selected = false;
    this.checked = false;
    this.files = null;
    this.type = '';
    this.title = '';
    this.placeholder = '';
    this._text = '';
  }

  set textContent(value) { this._text = String(value ?? ''); this.children = []; }
  get textContent() { return this._text + this.children.map(child => child.textContent).join(''); }

  get firstChild() { return this.children[0] || null; }
  get lastChild() { return this.children[this.children.length - 1] || null; }

  append(...nodes) {
    for (const node of nodes) {
      if (typeof node === 'string') { this._text += node; continue; }
      if (node) this.children.push(node);
    }
  }

  appendChild(node) { this.children.push(node); return node; }

  replaceChildren(...nodes) { this.children = []; this._text = ''; this.append(...nodes); }

  remove() {
    const parent = this.parentNode;
    if (parent) parent.children = parent.children.filter(child => child !== this);
  }

  setAttribute(name, value) { this.attributes[name] = String(value); }
  getAttribute(name) { return this.attributes[name]; }
  removeAttribute(name) { delete this.attributes[name]; }

  addEventListener(type, listener) { this.listeners.set(type, listener); }
  removeEventListener(type) { this.listeners.delete(type); }
  dispatch(type) { return this.listeners.get(type)?.(); }
  click() { return this.dispatch('click'); }
  focus() {}
  select() {}
  querySelector(selector) {
    for (const child of this.children) {
      if (child.tagName?.toLowerCase() === selector) return child;
      const found = child.querySelector?.(selector);
      if (found) return found;
    }
    return null;
  }
  closest(selector) {
    if (selector.startsWith('.') && this.className.split(/\s+/).includes(selector.slice(1))) return this;
    return this.parentNode?.closest?.(selector) || null;
  }
}

function makeDocument() {
  const nodes = new Map();
  const doc = {
    body: new FakeElement('body'),
    createElement: tag => new FakeElement(tag),
    createTextNode: text => Object.assign(new FakeElement('#text'), { _text: String(text) }),
    getElementById: id => nodes.get(id) || null,
    addEventListener() {},
    removeEventListener() {},
  };
  for (const id of Object.values(IDS)) {
    if (!id) continue;
    const element = new FakeElement('div');
    element.id = id;
    element.parentNode = doc.body;
    nodes.set(id, element);
  }
  doc.body.closest = () => null;
  return doc;
}

function findByClass(root, className) {
  const hits = [];
  const walk = node => {
    if (node.className?.split(/\s+/).includes(className)) hits.push(node);
    for (const child of node.children || []) walk(child);
  };
  walk(root);
  return hits;
}

function jsonResponse(status, payload) {
  return { status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(payload) };
}

function personas() {
  return {available:true,revision:3,default_id:'builtin',cards:[
    {id:'builtin',name:'示例人格',content:'简短自然地接话。',aliases:['小助手'],depiction:null,updated_at:1},
    {id:'p_second',name:'示例人格二',content:'耐心解释。',aliases:['助手二'],depiction:{character_id:'example.actor',enabled:false},updated_at:2},
  ]};
}
async function withPanel(run, respond) {
  const doc=makeDocument(); const old={document:globalThis.document,fetch:globalThis.fetch,window:globalThis.window};
  const calls=[]; let current=personas();
  globalThis.document=doc;globalThis.window={confirm:()=>true};
  globalThis.fetch=async (url,options={})=>{
    const body=options.body?JSON.parse(options.body):null;calls.push({url:String(url),body});
    if(respond)return respond({url,body,current,calls});
    current={available:true,revision:current.revision+1,default_id:body.default_id,cards:body.cards.map((card,index)=>({...card,id:card.id||`p_generated_${index}`,updated_at:5}))};
    return jsonResponse(200,{success:true,data:current});
  };
  const panel=createLlmPanel({onReload:async()=>{}});installSharedFixture(panel);panel.wire();
  panel.status({openid_writer:{node_id:'local',is_local:true}});
  panel.update({config:{llm:{enabled:true}},llm:{personas:current}});
  try {await run({doc,panel,els:llmElements(doc),calls});} finally {Object.assign(globalThis,old);}
}

test('one explicit card shape preserves selection and unavailable states without invented builtin',()=>{
  const source=personas();assert.equal(normalizePersonas(source).cards.length,2);
  assert.equal(normalizePersonas({...source,default_id:'missing'}).available,false);
  assert.equal(normalizePersonas(null).available,false);
  assert.equal(normalizePersonas({revision:1,builtin:{name:'old'},cards:[]}).cards.length,0);
  const body=personaSaveBody(source,source.cards,'builtin');
  assert.deepEqual(body.cards[1].depiction,{character_id:'example.actor',enabled:false});
  assert.deepEqual(body.cards[0].aliases,['小助手']);assert.equal('builtin' in body,false);assert.equal('clear_builtin' in body,false);
  assert.equal('updated_at' in body.cards[0],false);
});

test('selected deletion requires an explicit surviving choice and aliases are validated',()=>{
  const source=personas();assert.throws(()=>personaTableAfterDelete(source,'builtin'),/先/);
  assert.equal(personaTableAfterDelete(source,'builtin','p_second').default_id,'p_second');
  assert.match(validatePersonaCards(source.cards.map(card=>({...card,aliases:['字'.repeat(13)]})),'builtin')[0],/称呼/);
});

test('identity list shows saved content and active names without synthetic factory actions',()=>{
  const doc=makeDocument();const els=llmElements(doc);renderPersonaInto(doc,els,personas(),{ready:true});
  assert.equal(els.personaList.children.length,2);assert.match(els.personaActive.textContent,/小助手/);
  assert.match(els.personaList.textContent,/简短自然/);assert.equal(findByClass(els.personaList,'notify-llm-persona-restore').length,0);
  assert.equal(els.personaEditor.hidden,true);
});

test('persona catalogue selection is separate from active identity and filtering preserves the draft',async()=>{
  await withPanel(async({els,panel,calls})=>{
    assert.equal(els.personaEditorEmpty.hidden,false);
    findByClass(els.personaList,'notify-llm-persona-edit')[1].click();
    assert.equal(els.personaEditorEmpty.hidden,true);
    assert.equal(els.personaList.children[1].dataset.selected,'true');
    assert.equal(els.personaList.children[0].dataset.selected,'false');
    assert.equal(panel.state.view.personas.default_id,'builtin');
    els.personaContent.value='尚未保存的人格';els.personaContent.dispatch('input');
    const baseline=panel.state.personaBaseline;
    els.personaSearch.value='小助手';els.personaSearch.dispatch('input');
    assert.equal(els.personaList.children.length,1);
    assert.equal(els.personaList.children[0].dataset.personaId,'builtin');
    assert.equal(els.personaContent.value,'尚未保存的人格');
    assert.equal(panel.state.personaBaseline,baseline);
    assert.equal(panel.state.personaEditor.id,'p_second');
    assert.equal(calls.length,0);
    els.personaSearch.value='找不到';els.personaSearch.dispatch('input');
    assert.equal(els.personaEmpty.hidden,false);
    assert.match(els.personaEmpty.textContent,/没有匹配/);
    els.personaSearch.value='';els.personaSearch.dispatch('input');
    assert.equal(els.personaList.children[1].dataset.selected,'true');
    els.personaCancel.click();
    assert.equal(els.personaEditorEmpty.hidden,false);
    assert.ok(els.personaList.children.every(row=>row.dataset.selected==='false'));
    assert.equal(calls.length,0);
  });
});

test('one identity save submits text, names and depiction; common config remains pristine',async()=>{
  await withPanel(async({els,panel,calls})=>{
    findByClass(els.personaList,'notify-llm-persona-edit')[0].click();
    els.personaName.value='新的名字';els.personaName.dispatch('input');
    els.personaContent.value='新的说明';els.personaContent.dispatch('input');
    els.personaAliases.value='新称呼\n另一个';els.personaAliases.dispatch('input');
    els.personaCharacter.value='example.actor';els.personaCharacterEnabled.checked=true;els.personaCharacter.dispatch('change');
    assert.equal(panel.state.dirty,false);await els.personaSave.click();
    assert.equal(calls.length,1);assert.match(calls[0].url,/personas$/);
    assert.deepEqual(calls[0].body.cards[0],{id:'builtin',name:'新的名字',content:'新的说明',aliases:['新称呼','另一个'],depiction:{character_id:'example.actor',enabled:true}});
    assert.equal(calls[0].body.default_id,'builtin');assert.equal(panel.state.view.personas.revision,4);
  });
});

test('delete active card is refused until the user selects another surviving card',async()=>{
  await withPanel(async({els,calls})=>{
    await findByClass(els.personaList,'notify-llm-persona-delete')[0].click();
    assert.equal(calls.length,0);assert.match(els.personaError.textContent,/选择/);
    els.personaDefault.value='p_second';els.personaDefault.dispatch('change');
    await findByClass(els.personaList,'notify-llm-persona-delete')[0].click();
    assert.equal(calls.length,1);assert.equal(calls[0].body.default_id,'p_second');assert.equal(calls[0].body.cards.length,1);
  });
});

test('new card is saved before selection and returned ID is used for selection',async()=>{
  await withPanel(async({els,panel,calls})=>{
    els.personaNew.click();els.personaName.value='新卡';els.personaContent.value='新说明';els.personaAliases.value='';
    await els.personaSave.click();assert.equal(calls[0].body.cards.at(-1).id,'');assert.equal(calls[0].body.default_id,'builtin');
    const created=panel.state.view.personas.cards.at(-1);assert.match(created.id,/^p_generated_/);
    await findByClass(els.personaList,'notify-llm-persona-default-action').at(-1).click();
    assert.equal(calls[1].body.default_id,created.id);assert.equal(calls[1].body.expected_revision,4);
  });
});

test('409 keeps original identity draft and CAS, with no automatic retry',async()=>{
  await withPanel(async({els,panel,calls})=>{
    findByClass(els.personaList,'notify-llm-persona-edit')[0].click();els.personaAliases.value='保留草稿';els.personaAliases.dispatch('input');
    await els.personaSave.click();assert.equal(calls.length,1);assert.equal(els.personaAliases.value,'保留草稿');
    assert.equal(panel.state.personaBaseline.revision,3);assert.match(els.personaError.textContent,/重新读取/);
  },()=>jsonResponse(409,{success:false,message:'changed',data:{code:'revision_conflict',current_revision:7}}));
});

test('unknown identity outcome retains draft and blocks a second write',async()=>{
  await withPanel(async({els,panel,calls})=>{
    findByClass(els.personaList,'notify-llm-persona-edit')[0].click();els.personaAliases.value='未确认';els.personaAliases.dispatch('input');
    await els.personaSave.click();await els.personaSave.click();assert.equal(calls.length,1);assert.ok(panel.state.personaPending);
    assert.equal(els.personaAliases.value,'未确认');assert.match(els.personaResult.textContent,/核对/);
  },()=>{throw new TypeError('network failed');});
});
