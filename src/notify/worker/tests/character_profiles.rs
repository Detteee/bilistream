use super::*;
use crate::notify::llm::{characters::profiles, knowledge};
use crate::notify::{assistant_operations as operations, scope::Audience};

fn operation(store: &Store, id: &str) -> operations::OperationKey {
    operations::OperationKey {
        epoch: operations::epoch_in(&knowledge::open(store).unwrap()).unwrap(),
        id: id.into(),
    }
}

fn save_profile(store: &Store, id: &str, description: &str, operation_id: &str) {
    let record = profiles::lookup(store, id).unwrap().unwrap();
    let mut profile = record.profile;
    profile.description = description.into();
    profiles::save_guarded(
        store,
        &profiles::SaveRequest {
            profile,
            expected_revision: record.revision,
            operation: operation(store, operation_id),
            enabled: true,
            impact_hash: None,
        },
        &|| true,
    )
    .unwrap();
}

#[tokio::test]
async fn published_character_edits_and_deletes_revoke_actual_held_reply() {
    for delete in [false, true] {
        let mock = MockQq::start().await;
        let relay = Relay::start([]).await;
        let mut barrier =
            BarrierServer::start("chat/completions", (200, answer("使用旧角色资料的回答"))).await;
        let (_temp, store) = store();
        crate::notify::llm::characters::fixtures::install(&store);
        configure(&store, &mock, OPENID);
        configure_assistant(&store, &relay, true);
        tick_the_assistant(&store);
        store::save_llm_providers(
            &store,
            vec![LlmProvider::new("p1", &barrier.base, "test-key")],
            None,
        )
        .unwrap();
        save_profile(
            &store,
            "gpt.dragon",
            "固定角色资料旧内容哨兵；图中吃饭不代表bot的真实经历。",
            "worker_character_before",
        );
        let (mut worker, now) = worker_with(&store).await;
        worker
            .handle_gateway_event(at("GPT娘是什么形象", "character-profile-flight", now))
            .await;
        assert_eq!(barrier.request().await, "/chat/completions");
        let request = barrier.requests.lock().unwrap()[0].to_string();
        assert!(request.contains("固定角色资料旧内容哨兵"));
        assert!(request.contains("图中吃饭不代表bot的真实经历"));
        if delete {
            let record = profiles::lookup(&store, "gpt.dragon").unwrap().unwrap();
            let impact = profiles::delete_preview(
                &store,
                &profiles::Target {
                    id: "gpt.dragon".into(),
                    expected_revision: record.revision,
                },
            )
            .unwrap();
            profiles::delete_guarded(
                &store,
                &profiles::DeleteRequest {
                    id: "gpt.dragon".into(),
                    expected_revision: record.revision,
                    impact_hash: impact.impact_hash,
                    operation: operation(&store, "worker_character_delete"),
                },
                &|| true,
            )
            .unwrap();
        } else {
            save_profile(
                &store,
                "gpt.dragon",
                "固定角色资料已经完成更新。",
                "worker_character_edit",
            );
        }
        assert!(
            !crate::notify::bot_profile::load(&store)
                .unwrap()
                .unwrap()
                .text_pending
        );
        barrier.release.notify_one();
        group_done(&worker).await;
        assert!(mock.messages().is_empty());
        assert!(barrier.observed.try_recv().is_err());
    }
}

#[tokio::test]
async fn character_context_survives_accounting_and_usage_updates_during_actual_http() {
    let mock = MockQq::start().await;
    let relay = Relay::start([]).await;
    let mut barrier =
        BarrierServer::start("chat/completions", (200, answer("角色资料仍然有效"))).await;
    let (_temp, store) = store();
    crate::notify::llm::characters::fixtures::install(&store);
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    store::save_llm_providers(
        &store,
        vec![LlmProvider::new("p1", &barrier.base, "test-key")],
        None,
    )
    .unwrap();
    save_profile(
        &store,
        "gpt.dragon",
        "角色资料计量对照哨兵。",
        "worker_character_accounting_before",
    );
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(at("GPT娘是什么形象", "character-profile-accounting", now))
        .await;
    assert_eq!(barrier.request().await, "/chat/completions");
    assert!(barrier.requests.lock().unwrap()[0]
        .to_string()
        .contains("角色资料计量对照哨兵"));
    record_learning_attempt(&store, now);
    assert!(
        !crate::notify::bot_profile::load(&store)
            .unwrap()
            .unwrap()
            .text_pending
    );
    barrier.release.notify_one();
    group_done(&worker).await;
    assert_eq!(mock.messages().len(), 1);
    assert!(mock.messages()[0].1["content"]
        .as_str()
        .unwrap()
        .contains("角色资料仍然有效"));
}

#[tokio::test]
async fn character_disable_during_image_view_blocks_reply_and_fallback() {
    let mock = MockQq::start().await;
    let writer = Relay::start([]).await;
    let eyes = Relay::start([]).await;
    let response = json!({
        "facts":{"visible_text":"","visual":"彩色方块","suggested_usage":"","perspective":"unknown"},
        "characters":[{"character_id":null,"region":"整张图片","basis":"unknown","evidence":"没有可辨别人物"}]
    });
    let mut barrier =
        BarrierServer::start("chat/completions", (200, answer(&response.to_string()))).await;
    let (_temp, store) = store();
    crate::notify::llm::characters::fixtures::install(&store);
    configure(&store, &mock, OPENID);
    configure_image_roles(&store, &writer, &eyes, false);
    tick_the_assistant(&store);
    store::save_llm_providers(
        &store,
        vec![
            LlmProvider::new("p1", writer.base(), "test-key"),
            LlmProvider::new("p2", &barrier.base, "test-key"),
        ],
        None,
    )
    .unwrap();
    save_profile(
        &store,
        "gpt.dragon",
        "读图采用资料哨兵；不能只凭蓝发猜身份。",
        "worker_character_visual_before",
    );
    let (mut worker, now) = worker_with(&store).await;
    let mut event = at("这张是GPT娘吗", "character-profile-vision", now);
    if let GatewayEvent::GroupAt { attachment, .. } = &mut event {
        *attachment = Some(image_attachment(&eyes));
    }
    worker.handle_gateway_event(event).await;
    assert_eq!(barrier.request().await, "/chat/completions");
    assert!(barrier.requests.lock().unwrap()[0]
        .to_string()
        .contains("读图采用资料哨兵"));
    let record = profiles::lookup(&store, "gpt.dragon").unwrap().unwrap();
    let impact = profiles::delete_preview(
        &store,
        &profiles::Target {
            id: record.profile.id.clone(),
            expected_revision: record.revision,
        },
    )
    .unwrap();
    profiles::save_guarded(
        &store,
        &profiles::SaveRequest {
            profile: record.profile,
            expected_revision: record.revision,
            operation: operation(&store, "disable_character_during_view"),
            enabled: false,
            impact_hash: Some(impact.impact_hash),
        },
        &|| true,
    )
    .unwrap();
    assert!(
        !crate::notify::bot_profile::load(&store)
            .unwrap()
            .unwrap()
            .text_pending
    );
    barrier.release.notify_one();
    group_done(&worker).await;
    assert_eq!(writer.calls(), 0);
    assert!(mock.messages().is_empty());
}

#[tokio::test]
async fn selected_image_association_disable_blocks_held_native_reply_and_fallback() {
    use crate::notify::llm::characters;
    use base64::Engine as _;

    for status in [200, 502] {
        let mock = MockQq::start().await;
        let writer = Relay::start([]).await;
        let eyes = Relay::start([]).await;
        let mut barrier =
            BarrierServer::start("chat/completions", (status, answer("旧图片角色资料回答"))).await;
        let (_temp, store) = store();
        crate::notify::llm::characters::fixtures::install(&store);
        configure(&store, &mock, OPENID);
        configure_image_roles(&store, &writer, &eyes, true);
        tick_the_assistant(&store);
        store::save_llm_providers(
            &store,
            vec![
                LlmProvider::new("p1", &barrier.base, "test-key"),
                LlmProvider::new("p2", eyes.base(), "test-key"),
            ],
            None,
        )
        .unwrap();
        save_profile(
            &store,
            "gpt.dragon",
            "仅图片精确关联采用的角色资料。",
            "worker_character_image_only_profile",
        );
        let attachment = image_attachment(&eyes);
        let pixels = reqwest::get(&attachment.url)
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        let asset = crate::notify::stickers::add(&store, "合成角色图", &pixels).unwrap();
        let receipt = characters::save_managed_guarded(
            &store,
            characters::Association::Asset {
                sha256: asset.sha256,
                depicted: vec![characters::Depiction {
                    character_id: "gpt.dragon".into(),
                    region: "画面中央".into(),
                    role: "合成测试角色".into(),
                }],
                variant: "合成测试图片".into(),
                source: "本地合成图片审核".into(),
                reference: true,
            },
            Audience::Global,
            0,
            &operation(&store, "worker_character_image_only_association"),
            true,
            &|| true,
        )
        .unwrap();
        let operations::OperationResult::Entries { entries } = receipt.result else {
            panic!("saving the reviewed image association must identify its entry");
        };
        assert_eq!(entries.len(), 1);
        let association =
            characters::storage::association_in(&knowledge::open(&store).unwrap(), &entries[0].id)
                .unwrap()
                .unwrap();
        let profile = profiles::lookup(&store, "gpt.dragon").unwrap().unwrap();
        let profile_stamp = profiles::stamp(&store).unwrap();
        let (mut worker, now) = worker_with(&store).await;
        let mut event = at("这张是谁", "character-profile-image-only", now);
        if let GatewayEvent::GroupAt {
            attachment: image, ..
        } = &mut event
        {
            *image = Some(attachment);
        }
        worker.handle_gateway_event(event).await;
        assert_eq!(barrier.request().await, "/chat/completions");
        let request = barrier.requests.lock().unwrap()[0].clone();
        let content = request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|message| message["role"] == "user")
            .unwrap()["content"]
            .as_array()
            .unwrap();
        let text = content
            .iter()
            .find_map(|part| part["text"].as_str())
            .unwrap();
        assert!(text.starts_with("这张是谁"));
        assert!(text.contains("已审核素材精确匹配"));
        assert!(text.contains("GPT娘"));
        let image = content
            .iter()
            .find_map(|part| part["image_url"]["url"].as_str())
            .unwrap();
        let (_, encoded) = image.split_once(',').unwrap();
        let actual = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        assert_eq!(
            image::load_from_memory(&actual).unwrap().to_rgb8(),
            image::load_from_memory(&pixels).unwrap().to_rgb8()
        );
        assert_eq!(eyes.calls(), 0);
        characters::save_managed_guarded(
            &store,
            association.association,
            association.audience,
            association.revision,
            &operation(&store, "disable_selected_image_association"),
            false,
            &|| true,
        )
        .unwrap();
        let current = profiles::lookup(&store, "gpt.dragon").unwrap().unwrap();
        assert_eq!(current.digest, profile.digest);
        assert!(current.usable);
        assert_eq!(profiles::stamp(&store).unwrap(), profile_stamp);
        assert!(
            !crate::notify::bot_profile::load(&store)
                .unwrap()
                .unwrap()
                .text_pending
        );
        barrier.release.notify_one();
        group_done(&worker).await;
        assert_eq!(barrier.requests.lock().unwrap().len(), 1);
        assert_eq!(writer.calls(), 0);
        assert_eq!(eyes.calls(), 0);
        assert!(mock.messages().is_empty());
    }
}
