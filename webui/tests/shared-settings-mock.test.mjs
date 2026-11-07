import test from 'node:test';
import assert from 'node:assert/strict';
import { createMockServer } from '../mock/server.mjs';

async function fixture(run) {
  const server=createMockServer();
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  const base=`http://127.0.0.1:${server.address().port}`;
  const post=(path,body)=>fetch(base+path,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});
  await post('/mock/shared-control',{reset:true,writer:'ny'});
  try{await run({base,post});}finally{server.closeAllConnections();await new Promise(resolve=>server.close(resolve));}
}

test('shared browser fixture preserves distinct local revision and runtime while committing writer CAS',async()=>{
  await fixture(async({base,post})=>{
    const local=(await(await fetch(base+'/api/notify')).json()).data;
    const response=await(await post('/api/notify/shared/read',{operation:'settings'})).json();
    assert.equal(local.revision,1);assert.equal(response.data.revision,51);
    assert.ok(local.llm.participation);assert.equal(response.data.llm.participation,undefined);
    const binding=response.shared_edit.binding;
    const body={operation:'config',binding,payload:{expected_revision:51,config:{llm:{pins:['saved from CA']}}}};
    const saved=await(await post('/api/notify/shared/write',body)).json();
    assert.equal(saved.data.revision,52);assert.deepEqual(saved.data.config.llm.pins,['saved from CA']);
    assert.equal((await(await fetch(base+'/api/notify')).json()).data.revision,1);
    assert.equal((await post('/api/notify/shared/write',body)).status,409);
  });
});

test('shared browser fixture refuses old writer binding even at the same numeric revision',async()=>{
  await fixture(async({post})=>{
    const original=await(await post('/api/notify/shared/read',{operation:'settings'})).json();
    await post('/mock/shared-control',{writer:'jp'});
    const changed=await(await post('/api/notify/shared/read',{operation:'settings'})).json();
    assert.equal(changed.data.revision,original.data.revision);
    const response=await post('/api/notify/shared/write',{operation:'config',binding:original.shared_edit.binding,payload:{expected_revision:original.data.revision,config:{llm:{pins:['stale']}}}});
    assert.equal(response.status,409);assert.equal((await response.json()).data.code,'shared_binding_changed');
  });
});

test('shared browser fixture loses a response after exactly one writer commit',async()=>{
  await fixture(async({base,post})=>{
    const original=await(await post('/api/notify/shared/read',{operation:'settings'})).json();
    await post('/mock/shared-control',{loss_next:'config'});
    await assert.rejects(async()=>(await post('/api/notify/shared/write',{operation:'config',binding:original.shared_edit.binding,payload:{expected_revision:original.data.revision,config:{llm:{pins:['committed despite loss']}}}})).json());
    const state=(await(await fetch(base+'/mock/shared-stats')).json()).data;
    assert.equal(state.calls.filter(call=>call.kind==='write').length,1);
    assert.deepEqual(state.writer.config.llm.pins,['committed despite loss']);
  });
});
