use super::*;

fn fenced(raw: &str, language: bool, crlf: bool) -> String {
    let newline = if crlf { "\r\n" } else { "\n" };
    format!(
        "  ```{}{newline}{raw}{newline}``` \n",
        if language { "json" } else { "" }
    )
}

#[test]
fn sole_json_fences_preserve_exact_body_and_reject_other_wrappers() {
    let body = r#"{"changes":[],"public_claims":[],"search":null}"#;
    assert_eq!(super::super::json_response(body).unwrap(), body);
    let embedded = r#"{"text":"literal ```json is content"}"#;
    assert_eq!(super::super::json_response(embedded).unwrap(), embedded);
    assert_eq!(
        super::super::json_response(&fenced(embedded, true, false)).unwrap(),
        embedded
    );
    for language in [true, false] {
        for crlf in [true, false] {
            assert_eq!(
                super::super::json_response(&fenced(body, language, crlf)).unwrap(),
                body
            );
        }
    }
    for wrapper in [
        format!("before\n{}", fenced(body, true, false)),
        format!("{}after", fenced(body, true, false)),
        format!("```json\n{body}"),
        format!("```json {body}```"),
        format!("```javascript\n{body}\n```"),
        format!("```json\n{body}\n```\n```json\n{body}\n```"),
        format!("```json\n{}\n```", " ".repeat(32 * 1024)),
    ] {
        assert!(super::super::json_response(&wrapper)
            .ok()
            .and_then(|body| serde_json::from_str::<Value>(body).ok())
            .is_none());
    }
}

#[tokio::test]
async fn fenced_raw_limits_remain_separate_for_extraction_and_review() {
    crate::install_crypto_provider();
    let (temp, config, binding) = setup();
    let captured = window("testgame 支持的资料", "fence-limits");
    let prepared = prepare_fixture(&temp, &config, &binding, &captured).await;
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let small = json!({"changes":[],"public_claims":[],"search":null}).to_string();
    let oversized = fenced(&format!("{}{}", small, " ".repeat(32 * 1024)), true, false);
    assert!(extract::parse(&oversized, &prepared, &options, "lb_fence_large").is_err());
    let relay = Relay::start(vec![json!({"changes":[],"public_claims":[],"search":null})]).await;
    learn_fixture(&temp, &config, &binding, &relay, &captured, None)
        .await
        .unwrap();
    let batch = learning::batches(&temp.1, 20).unwrap().remove(0);
    let review = fenced(
        &format!("{}{}", json!({"reviews":[]}), " ".repeat(16 * 1024)),
        false,
        false,
    );
    assert!(super::super::review::draft(&review, &batch, &[], &[], &[], None).is_err());
}

#[tokio::test]
async fn fenced_local_and_public_review_responses_reach_real_learning_store() {
    for public in [false, true] {
        let (temp, config, binding) = setup();
        let text = "testgame 有来源的围栏结果";
        let local = if public {
            response(text, None, text)
        } else {
            json!({"changes":[change(text,None)],"public_claims":[],"search":null})
        };
        let relay = Relay::start(Vec::new()).await;
        {
            let mut replies = relay.state.replies.lock().unwrap();
            replies.push_back(fenced(&local.to_string(), true, true));
            if public {
                replies.push_back(fenced(&reviewed("accept").to_string(), false, false));
            }
        }
        learn_fixture(
            &temp,
            &config,
            &binding,
            &relay,
            &window(text, "fenced-valid"),
            None,
        )
        .await
        .unwrap();
        let audience = if public {
            learning::Audience::Global
        } else {
            learning::Audience::Community {
                domain: binding.domain,
            }
        };
        let entries =
            learning::recall(&temp.1, "testgame", &audience, crate::storage::now(), 8).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].value.text, text);
        assert_eq!(entries[0].value.audience, audience);
        assert_eq!(
            relay.state.seen.lock().unwrap().len(),
            if public { 2 } else { 1 }
        );
    }
}

#[tokio::test]
async fn fenced_responses_do_not_bypass_schema_or_private_evidence_checks() {
    for malformed in ["prose", "unknown_field", "unknown_source", "wrong_member"] {
        let (temp, config, binding) = setup();
        let mut raw = json!({"changes":[change("testgame 不得绕过校验",None)],"public_claims":[],"search":null});
        if malformed == "unknown_field" {
            raw["unchecked_permission"] = true.into();
        }
        if malformed == "unknown_source" {
            raw["changes"][0]["evidence_ids"] = json!(["not_in_window"]);
        }
        if malformed == "wrong_member" {
            raw["changes"][0]["kind"] = "member_note".into();
            raw["changes"][0]["member"] = "unknown_member".into();
        }
        let mut body = fenced(&raw.to_string(), true, false);
        if malformed == "prose" {
            body = format!("说明\n{body}");
        }
        let relay = Relay::start(Vec::new()).await;
        relay.state.replies.lock().unwrap().push_back(body);
        assert!(
            learn_fixture(
                &temp,
                &config,
                &binding,
                &relay,
                &window("testgame 普通来源", "fenced-invalid"),
                None
            )
            .await
            .is_err(),
            "{malformed}"
        );
        assert!(learning::list(&temp.1, 100).unwrap().is_empty());
        assert_eq!(relay.state.seen.lock().unwrap().len(), 1);
    }
    let (temp, config, binding) = setup();
    let relay = Relay::start(Vec::new()).await;
    {
        let mut replies = relay.state.replies.lock().unwrap();
        replies.push_back(fenced(
            &response(
                "testgame 未能核实的私人说法",
                None,
                "testgame 未能核实的私人说法",
            )
            .to_string(),
            true,
            false,
        ));
        let mut review = reviewed("accept");
        review["reviews"][0]["web_ids"] = json!(["private_chat"]);
        replies.push_back(fenced(&review.to_string(), true, false));
    }
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &window("testgame 未能核实的私人说法", "private-review"),
        None,
    )
    .await
    .unwrap();
    assert!(learning::recall(
        &temp.1,
        "testgame",
        &learning::Audience::Global,
        crate::storage::now(),
        8
    )
    .unwrap()
    .is_empty());
    assert!(learning::list(&temp.1, 100)
        .unwrap()
        .iter()
        .all(|entry| entry.value.status == learning::Status::Candidate));
    assert_eq!(relay.state.seen.lock().unwrap().len(), 2);
}
