export function createLearningRunFixture() {
  const origin={kind:'qq_group',local_id:1,binding:'a'.repeat(64)};
  const domain={...origin};const audience={kind:'community',domain};
  const now=Math.floor(Date.now()/1000);
  const runs=Array.from({length:28},(_,index)=>({id:`run_${index}`,origin,domain,audience,started_at:now-index*90,finished_at:now-index*90+30,
    outcome:index===0?'proposed':index===3?'failed':'empty',pending_ids:index===0?['fact_demo','expression_demo']:[],accepted_ids:[],received:20,admitted:12,dropped:8,model_attempts:1,search_requests:0,page_requests:0}));
  return {route(operation,payload={}) {
    if(operation!=='learning_runs')return null;
    const offset=Number(payload.cursor)||0;const limit=payload.limit||25;
    return [200,{success:true,data:{available:true,items:structuredClone(runs.slice(offset,offset+limit)),next_cursor:offset+limit<runs.length?String(offset+limit):null}}];
  }};
}
