export function createLearningRunFixture(queue) {
  const origin={kind:'qq_group',local_id:1,binding:'a'.repeat(64)};
  const domain={...origin};const audience={kind:'community',domain};
  const now=Math.floor(Date.now()/1000);
  const runs=Array.from({length:28},(_,index)=>({id:`run_${index}`,origin,domain,audience,started_at:now-index*90,finished_at:now-index*90+30,
    outcome:index===0?'proposed':index===3?'failed':'empty',pending_ids:index===0?['fact_demo','expression_demo']:[],accepted_ids:[],received:20,admitted:12,dropped:8,model_attempts:1,search_requests:0,page_requests:0}));
  if(process.env.MOCK_CHECKS==='learning-reasons'){
    const rows=[
      {outcome:'failed',failure_reason:'timeout'},
      {outcome:'failed',failure_reason:'response_json'},
      {outcome:'failed'},
      {outcome:'revoked',failure_reason:'revoked'},
      {outcome:'empty',diagnostics:{candidates:2,validated:0,rejected:{doc_authority:1,source_window_binding:1},lookup:'not_requested',skipped:{},proposed:0}},
    ];
    runs.splice(0,runs.length,...rows.map((row,index)=>({...runs[0],id:`reason_${index}`,started_at:now-120-index*90,finished_at:now-90-index*90,pending_ids:[],accepted_ids:[],...row})));
  }
  return {route(operation,payload={}) {
    if(operation!=='learning_runs')return null;
    const offset=Number(payload.cursor)||0;const limit=payload.limit||25;
    return [200,{success:true,data:{available:true,queue:queue?.(),latest_at:runs[0]?.started_at,items:structuredClone(runs.slice(offset,offset+limit)),next_cursor:offset+limit<runs.length?String(offset+limit):null}}];
  }};
}
