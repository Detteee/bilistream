use super::*;

#[tokio::test]
async fn source_revisions_retire_old_tasks_without_losing_holder_continuity() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    let mut config = crate::test_support::config("solo", 0);
    config.cluster.enabled = false;
    store
        .write("config.json", serde_json::to_value(&config).unwrap())
        .unwrap();
    let mut worker = ready_worker(&store, "solo").await;
    worker.cluster_cfg = Some(config.clone());
    worker.apply_digest(&single_node(), false, now_secs());
    let original = worker.owner_permit.clone().unwrap();
    assert!(original.is_current());
    for channel in ["source-one", "source-two"] {
        let previous = worker.owner_permit.clone().unwrap();
        config.youtube.channel_id = channel.into();
        store
            .write("config.json", serde_json::to_value(&config).unwrap())
            .unwrap();
        assert!(!previous.is_current());
        worker.reload_settings();
        assert!(!previous.publication_current());
        worker.cluster_cfg = Some(config.clone());
        worker.apply_digest(&single_node(), false, now_secs());
        let current = worker.owner_permit.as_ref().unwrap();
        assert!(current.is_current());
        assert!(original.controls_continuous_with(current));
        assert!(previous != *current);
    }
    assert!(mock.messages().is_empty());
}

#[tokio::test]
async fn renewal_requires_unchanged_authority_and_observed_config_history() {
    crate::install_crypto_provider();
    for change in [
        "loss",
        "revoked",
        "membership",
        "binding",
        "cluster",
        "unobserved",
        "mismatch",
    ] {
        let mock = MockQq::start().await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        let mut config = crate::test_support::config("solo", 0);
        config.cluster.enabled = false;
        store
            .write("config.json", serde_json::to_value(&config).unwrap())
            .unwrap();
        let mut worker = ready_worker(&store, "solo").await;
        worker.cluster_cfg = Some(config.clone());
        worker.apply_digest(&single_node(), false, now_secs());
        let previous = worker.owner_permit.clone().unwrap();
        assert!(previous.is_current(), "{change}");
        match change {
            "loss" => worker.apply_digest(&single_node(), true, now_secs()),
            "revoked" => previous.revoke(),
            "membership" => {
                store
                    .write(
                        crate::cluster::membership::LOCAL_RECORD,
                        serde_json::to_value(crate::cluster::membership::LocalState::default())
                            .unwrap(),
                    )
                    .unwrap();
            }
            "binding" => set_openid(&store, "B4F0A1B2C3D4E5F60718293A4B5C6D7F"),
            "cluster" | "mismatch" => config.cluster.notify_node = "another-owner".into(),
            "unobserved" => {
                store
                    .write("config.json", serde_json::to_value(&config).unwrap())
                    .unwrap();
            }
            _ => unreachable!(),
        }
        config.youtube.channel_id = "source-next".into();
        store
            .write("config.json", serde_json::to_value(&config).unwrap())
            .unwrap();
        worker.reload_settings();
        worker.refresh_profile(now_secs()).await;
        if change != "mismatch" {
            worker.cluster_cfg = Some(config);
        }
        worker.apply_digest(&single_node(), false, now_secs());
        let current = worker.owner_permit.as_ref().unwrap();
        assert!(current.is_current(), "{change}");
        assert!(!previous.is_current(), "{change}");
        assert!(!previous.controls_continuous_with(current), "{change}");
        assert!(mock.messages().is_empty());
    }
}
