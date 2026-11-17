use super::*;
use std::io::Write;

#[tokio::test]
#[ignore = "requires an explicit synthetic learner route and new report path; one request maximum"]
async fn learning_extract_bounded_live() {
    crate::install_crypto_provider();
    let required = |name| std::env::var(name).expect("missing evaluation environment");
    let mut report = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(required("BILISTREAM_TOOL_FLOW_REPORT"))
        .unwrap();
    report.write_all(b"{\"status\":\"running\"}").unwrap();
    report.sync_all().unwrap();
    let selected_config = serde_json::from_str(&required("BILISTREAM_EVALUATION_CONFIG")).unwrap();
    let selected = crate::notify::llm::plan_routes(
        &selected_config,
        &[crate::notify::store::LlmProvider::new(
            &required("BILISTREAM_TOOL_FLOW_PROVIDER_ID"),
            &required("BILISTREAM_TOOL_FLOW_ENDPOINT"),
            &required("BILISTREAM_TOOL_FLOW_KEY"),
        )],
    );
    let routes = vec![selected
        .reply
        .into_iter()
        .next()
        .expect("current reply route required")];
    let (temp, config, binding) = setup("learner-live-isolated");
    let text = "本群本次测试活动在周六举办；如果下雨就延期。这个安排仅限本次活动。";
    let window = window(&temp.1, &binding, vec![line(0, text)]);
    let http = reqwest::Client::builder()
        .retry(reqwest::retry::never())
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(120))
        .build()
        .unwrap();
    let budget = complete::flow_probe::Batch::new(1);
    let probe = budget.case("learning_extract", 1).unwrap();
    let mut outcomes = Vec::new();
    for _ in 0..2 {
        let outcome = probe
            .scope(run(Request {
                store: Arc::clone(&temp.1),
                http: &http,
                routes: &routes,
                search: None,
                config: &config,
                knowledge: knowledge::SourcePlan::of(&config),
                binding: binding.clone(),
                current: Arc::new(|| true),
                publication_current: Arc::new(|| true),
                accounting_current: Arc::new(|| true),
                window: &window,
            }))
            .await;
        outcomes.push(outcome.is_ok());
    }
    let proposals = learned::catalogue(&temp.1, &learned::Query::default()).unwrap();
    let runs = storage::catalogue(&temp.1, &storage::Query::default()).unwrap();
    let result = json!({
        "status":"complete", "case_group":"learning", "semantic_accuracy":null,
        "revision":required("BILISTREAM_TOOL_FLOW_REVISION"),
        "fixture":text, "probe":probe.snapshot(), "budget":budget.snapshot(),
        "outcomes":outcomes, "proposals":proposals, "runs":runs,
        "evaluation_boundary":"synthetic_store_no_gateway_or_delivery"
    });
    use std::io::Seek;
    report.rewind().unwrap();
    report
        .write_all(&serde_json::to_vec_pretty(&result).unwrap())
        .unwrap();
    let length = report.stream_position().unwrap();
    report.set_len(length).unwrap();
    report.sync_all().unwrap();
    assert_eq!(probe.snapshot().admitted, 1);
    assert_eq!(probe.snapshot().denied, 0);
}
