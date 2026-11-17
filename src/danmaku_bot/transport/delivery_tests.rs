use super::tests::{mock_sender_bodies, watch_fixture};
use super::*;
use crate::events::{Bus, EventKind};
use serde_json::json;
use std::sync::atomic::AtomicUsize;

fn wire(text: &str, guard: &Guard) -> WireFragment {
    WireFragment {
        text: text.into(),
        native: false,
        guard: Arc::clone(guard),
        length_limit: None,
    }
}

fn accepted(id: &str) -> String {
    json!({"code":0,"data":{"mode_info":{"extra":{"id_str":id}}}}).to_string()
}

fn bus() -> (
    Arc<Bus>,
    tokio::sync::mpsc::Receiver<Arc<crate::events::Event>>,
) {
    let bus = Arc::new(Bus::new());
    let receiver = bus.register("delivery", 32, |_| true);
    bus.seal();
    (bus, receiver)
}

async fn capability_server(
    replies: Vec<Value>,
    seen: Arc<Mutex<Vec<String>>>,
) -> (String, tokio::task::JoinHandle<()>) {
    use axum::{extract::State, routing::get, Json, Router};
    type Fixture = (Arc<Mutex<VecDeque<Value>>>, Arc<Mutex<Vec<String>>>);
    async fn read(State((replies, seen)): State<Fixture>) -> Json<Value> {
        seen.lock().unwrap().push("length".into());
        Json(replies.lock().unwrap().pop_front().unwrap())
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/length", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/length", get(read))
        .with_state((Arc::new(Mutex::new(VecDeque::from(replies))), seen));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, server)
}

#[tokio::test]
async fn warning_checks_account_allowance_before_splitting_and_keeps_short_notice_whole() {
    Box::pin(with_test_status(async {
        crate::install_crypto_provider();
        for allowance in [Some(80), None] {
            let (temporary, cfg, snapshot, _) = watch_fixture();
            temporary
                .1
                .write("config.json", serde_json::to_value(&cfg).unwrap())
                .unwrap();
            let trace = Arc::new(Mutex::new(Vec::new()));
            let response = allowance.map_or_else(
                || json!({"code": -101}),
                |value| json!({"code":0,"data":{"property":{"danmu":{"length":value}}}}),
            );
            let (lookup, lookup_server) =
                capability_server(vec![response], Arc::clone(&trace)).await;
            let (url, sent, sender) = mock_sender_bodies(vec![accepted("warning-whole")]).await;
            let cache = Arc::new(CapabilityCache::default());
            let fixture = TestCapability {
                cache: Arc::clone(&cache),
                url: lookup,
            };
            let notice = "🚫挂机判定，稍后自动恢复。";
            let result = TEST_CAPABILITY
                .scope(
                    fixture,
                    TEST_REQUEST.scope(
                        TestRequest {
                            store: Arc::clone(&temporary.1),
                            cfg: cfg.clone(),
                            url,
                        },
                        async {
                            send_mechanical(&cfg, notice).await.unwrap();
                            length(&snapshot)
                        },
                    ),
                )
                .await;
            assert_eq!(trace.lock().unwrap().as_slice(), ["length"]);
            assert_eq!(result.units, allowance.unwrap_or(80));
            assert_eq!(result.confirmed, allowance.is_some());
            let rows = sent.lock().unwrap();
            assert_eq!(rows.len(), 1);
            let form: std::collections::BTreeMap<String, String> =
                serde_urlencoded::from_str(&rows[0].2).unwrap();
            assert_eq!(form["msg"], notice);
            drop(rows);
            lookup_server.abort();
            sender.abort();
        }
    }))
    .await;
}

#[tokio::test]
async fn confirmed_allowance_survives_failed_refresh_and_accepts_real_downgrade() {
    crate::install_crypto_provider();
    let (temporary, cfg, snapshot, _) = watch_fixture();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (url, server) = capability_server(
        vec![
            json!({"code": -101}),
            json!({"code":0,"data":{"property":{"danmu":{"length":40}}}}),
        ],
        Arc::clone(&seen),
    )
    .await;
    let cache = Arc::new(CapabilityCache::default());
    *cache.entry.lock().unwrap() = Some(Capability {
        key: Key::of(&snapshot),
        value: LengthCapability {
            units: 80,
            confirmed: true,
        },
        at: Instant::now() - CAPABILITY_TTL,
    });
    TEST_CAPABILITY
        .scope(
            TestCapability {
                cache: Arc::clone(&cache),
                url,
            },
            TEST_REQUEST.scope(
                TestRequest {
                    store: Arc::clone(&temporary.1),
                    cfg,
                    url: "http://127.0.0.1:1/no-send".into(),
                },
                async {
                    assert_eq!(length(&snapshot).units, 80);
                    let retained = refresh_length(&snapshot).await;
                    assert!(retained.confirmed);
                    assert_eq!(retained.units, 80);
                    refresh_length(&snapshot).await;
                    assert_eq!(
                        seen.lock().unwrap().len(),
                        1,
                        "failed discovery is backoff-limited"
                    );
                    cache.entry.lock().unwrap().as_mut().unwrap().at =
                        Instant::now() - CAPABILITY_TTL;
                    let lower = refresh_length(&snapshot).await;
                    assert!(lower.confirmed);
                    assert_eq!(lower.units, 40);
                    let mut changed = snapshot.clone();
                    changed.credential_revision += 1;
                    assert_eq!(length(&changed), LengthCapability::default());
                },
            ),
        )
        .await;
    server.abort();
}

#[tokio::test]
async fn simultaneous_allowance_checks_share_one_read_and_both_observe_confirmed_eighty() {
    crate::install_crypto_provider();
    let (temporary, cfg, snapshot, _) = watch_fixture();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (url, server) = capability_server(
        vec![json!({"code":0,"data":{"property":{"danmu":{"length":80}}}})],
        Arc::clone(&seen),
    )
    .await;
    TEST_CAPABILITY
        .scope(
            TestCapability {
                cache: Arc::default(),
                url,
            },
            TEST_REQUEST.scope(
                TestRequest {
                    store: Arc::clone(&temporary.1),
                    cfg,
                    url: "http://127.0.0.1:1/no-send".into(),
                },
                async {
                    let (first, second) =
                        tokio::join!(refresh_length(&snapshot), refresh_length(&snapshot));
                    assert_eq!(
                        first,
                        LengthCapability {
                            units: 80,
                            confirmed: true
                        }
                    );
                    assert_eq!(second, first);
                    assert_eq!(seen.lock().unwrap().len(), 1);
                },
            ),
        )
        .await;
    server.abort();
}

#[tokio::test]
async fn explicit_length_rejections_downgrade_eighty_sixty_forty_without_replaying_accepted_text() {
    Box::pin(with_test_status(async {
        crate::install_crypto_provider();
        let (temporary, cfg, snapshot, _) = watch_fixture();
        let text = format!("{}{}", "甲".repeat(40), "乙".repeat(40));
        let (url, sent, server) = mock_sender_bodies(vec![
            accepted("first-eighty"),
            json!({"code":1003212}).to_string(),
            json!({"code":1003212}).to_string(),
            accepted("second-forty"),
            accepted("third-forty"),
            accepted("later-forty"),
        ])
        .await;
        let cache = Arc::new(CapabilityCache::default());
        *cache.entry.lock().unwrap() = Some(Capability {
            key: Key::of(&snapshot),
            value: LengthCapability {
                units: 80,
                confirmed: true,
            },
            at: Instant::now(),
        });
        TEST_CAPABILITY
            .scope(
                TestCapability {
                    cache: Arc::clone(&cache),
                    url: "http://127.0.0.1:1/no-lookup".into(),
                },
                TEST_REQUEST.scope(
                    TestRequest {
                        store: Arc::clone(&temporary.1),
                        cfg,
                        url,
                    },
                    async {
                        let (report, _, error) = send(
                            snapshot.clone(),
                            &text,
                            Instant::now() + SEND_DEADLINE,
                            Arc::new(|| true),
                            Origin::Mechanical,
                            AiOptions::default(),
                        )
                        .await;
                        assert!(error.is_none());
                        assert_eq!(report.failure, None);
                        assert_eq!(report.http_attempts, 5);
                        assert_eq!(report.accepted.len(), 3);
                        assert_eq!(
                            report
                                .accepted
                                .iter()
                                .map(|part| part.text.as_str())
                                .collect::<String>(),
                            text
                        );
                        assert_eq!(
                            report
                                .accepted
                                .iter()
                                .filter(|part| part.text == "甲".repeat(40))
                                .count(),
                            1
                        );
                        assert_eq!(length(&snapshot).units, 40);
                        let guard: Guard = Arc::new(|| true);
                        let later =
                            fragments(&snapshot, &"丙".repeat(30), &AiOptions::default(), &guard);
                        assert_eq!(later.len(), 2);
                        assert!(later.iter().all(|part| text::units(&part.text) <= 40));
                    },
                ),
            )
            .await;
        let rows = sent.lock().unwrap();
        let units = rows
            .iter()
            .map(|row| {
                let form: std::collections::BTreeMap<String, String> =
                    serde_urlencoded::from_str(&row.2).unwrap();
                text::units(&form["msg"])
            })
            .collect::<Vec<_>>();
        assert_eq!(units, [80, 80, 60, 40, 40]);
        drop(rows);
        server.abort();
    }))
    .await;
}

#[tokio::test]
async fn length_downgrade_stops_at_forty_and_other_refusals_never_trigger_it() {
    Box::pin(with_test_status(async {
        crate::install_crypto_provider();
        for (code, initial, content, attempts) in [
            (1003212, 80, "中".repeat(40), 3),
            (1003212, 40, "中".repeat(20), 1),
            (-111, 80, "中".repeat(40), 1),
        ] {
            let (temporary, cfg, snapshot, _) = watch_fixture();
            let (url, sent, server) = mock_sender_bodies(
                (0..attempts)
                    .map(|_| json!({"code":code}).to_string())
                    .collect(),
            )
            .await;
            let cache = Arc::new(CapabilityCache::default());
            *cache.entry.lock().unwrap() = Some(Capability {
                key: Key::of(&snapshot),
                value: LengthCapability {
                    units: initial,
                    confirmed: true,
                },
                at: Instant::now(),
            });
            let report = TEST_CAPABILITY
                .scope(
                    TestCapability {
                        cache,
                        url: "http://127.0.0.1:1/no-lookup".into(),
                    },
                    TEST_REQUEST.scope(
                        TestRequest {
                            store: Arc::clone(&temporary.1),
                            cfg,
                            url,
                        },
                        send(
                            snapshot,
                            &content,
                            Instant::now() + SEND_DEADLINE,
                            Arc::new(|| true),
                            Origin::Mechanical,
                            AiOptions::default(),
                        ),
                    ),
                )
                .await
                .0;
            assert_eq!(report.http_attempts, attempts as u8);
            assert!(report.accepted.is_empty());
            assert_eq!(report.failure, Some(DeliveryState::Rejected));
            assert_eq!(sent.lock().unwrap().len(), attempts);
            server.abort();
        }
    }))
    .await;
}

#[test]
fn concurrent_sends_reuse_an_already_lowered_limit_without_crossing_account_boundaries() {
    let (_temporary, _cfg, snapshot, _) = watch_fixture();
    let cache = Arc::new(CapabilityCache::default());
    *cache.entry.lock().unwrap() = Some(Capability {
        key: Key::of(&snapshot),
        value: LengthCapability {
            units: 60,
            confirmed: false,
        },
        at: Instant::now(),
    });
    TEST_CAPABILITY.sync_scope(
        TestCapability {
            cache,
            url: "http://127.0.0.1:1/no-lookup".into(),
        },
        || {
            assert_eq!(
                remember_lower_length(&snapshot, 80, &"中".repeat(40)),
                Some(60)
            );
            assert_eq!(
                remember_lower_length(&snapshot, 60, &"中".repeat(30)),
                Some(40)
            );
            let mut changed = snapshot.clone();
            changed.credential_revision += 1;
            assert_eq!(remember_lower_length(&changed, 80, &"中".repeat(40)), None);
            assert_eq!(length(&snapshot).units, 40);
        },
    );
}

#[tokio::test]
async fn ninth_concurrent_send_is_busy_before_any_http_attempt() {
    Box::pin(with_test_status(async {
        crate::install_crypto_provider();
        let (temporary, mut cfg, snapshot, _) = watch_fixture();
        cfg.cluster.public_status.public_url = "status.detteee.xyz".into();
        temporary
            .1
            .write("config.json", serde_json::to_value(&cfg).unwrap())
            .unwrap();
        let (url, seen, server) = mock_sender_bodies(vec![accepted("never-admitted")]).await;
        let pacing = pace(snapshot.uid);
        let held_pace = pacing.lock().await;
        TEST_LENGTH
            .scope(
                LengthCapability::default(),
                TEST_REQUEST.scope(
                    TestRequest {
                        store: Arc::clone(&temporary.1),
                        cfg: cfg.clone(),
                        url,
                    },
                    async {
                        let mut admitted = Vec::new();
                        for _ in 0..8 {
                            let mut sending =
                                Box::pin(send_public_status_guarded(&cfg, Arc::new(|| true)));
                            std::future::poll_fn(|context| {
                                assert!(std::future::Future::poll(sending.as_mut(), context)
                                    .is_pending());
                                std::task::Poll::Ready(())
                            })
                            .await;
                            admitted.push(sending);
                        }
                        let error = send_public_status_guarded(&cfg, Arc::new(|| true))
                            .await
                            .unwrap_err();
                        assert_eq!(
                            bilibili::danmaku_diagnostic(error.as_ref()).unwrap().cause,
                            DeliveryCause::Busy
                        );
                        assert!(seen.lock().unwrap().is_empty());
                        drop(admitted);
                        assert_eq!(
                            TEST_ADMISSION.with(|admission| admission.available_permits()),
                            8
                        );
                    },
                ),
            )
            .await;
        drop(held_pace);
        server.abort();
    }))
    .await;
}

#[tokio::test]
async fn configured_status_urls_reach_real_posts_under_known_and_unknown_allowances() {
    Box::pin(with_test_status(async {
        crate::install_crypto_provider();
        for (address, capability, expected) in [
            (
                "https://status.example.org",
                LengthCapability {
                    units: 60,
                    confirmed: true,
                },
                Some("网页详情：https://status.example.org"),
            ),
            (
                "http://status.example.org",
                LengthCapability {
                    units: 60,
                    confirmed: true,
                },
                Some("网页详情：http://status.example.org"),
            ),
            (
                "status.detteee.xyz",
                LengthCapability::default(),
                Some("网页详情：status.detteee.xyz"),
            ),
            (
                "http://s.example.org",
                LengthCapability::default(),
                Some("网页详情：http://s.example.org"),
            ),
            ("", LengthCapability::default(), None),
            (
                "https://this-address-is-too-long-even-for-the-eighty-unit-limit-so-it-cannot-be-sent.example.org",
                LengthCapability::default(),
                None,
            ),
        ] {
            let (temporary, mut cfg, snapshot, _) = watch_fixture();
            cfg.cluster.public_status.public_url = address.into();
            temporary
                .1
                .write("config.json", serde_json::to_value(&cfg).unwrap())
                .unwrap();
            let (url, seen, server) = mock_sender_bodies(vec![accepted("status-url")]).await;
            let result = TEST_LENGTH
                .scope(
                    capability,
                    TEST_REQUEST.scope(
                        TestRequest {
                            store: Arc::clone(&temporary.1),
                            cfg: cfg.clone(),
                            url,
                        },
                        send_public_status_guarded(&cfg, Arc::new(|| true)),
                    ),
                )
                .await;
            let rows = seen.lock().unwrap();
            if let Some(expected) = expected {
                result.unwrap();
                assert_eq!(rows.len(), 1, "{address}");
                let form: std::collections::BTreeMap<String, String> =
                    serde_urlencoded::from_str(&rows[0].2).unwrap();
                assert_eq!(form["msg"], expected);
                assert!(text::units(&form["msg"]) <= capability.units);
            } else {
                assert!(result.is_err());
                assert!(rows.is_empty(), "{address}");
            }
            assert_eq!(
                status(Some(&snapshot), snapshot.room_id, "test")["last_send"]["http_attempts"],
                usize::from(expected.is_some())
            );
            server.abort();
        }
    }))
    .await;
}

#[tokio::test]
async fn banned_keyword_notice_keeps_the_status_url_in_the_second_danmaku() {
    Box::pin(with_test_status(async {
        crate::install_crypto_provider();
        let (temporary, mut cfg, _, _) = watch_fixture();
        cfg.cluster.public_status.public_url = "status.detteee.xyz".into();
        temporary
            .1
            .write("config.json", serde_json::to_value(&cfg).unwrap())
            .unwrap();
        let (url, seen, server) =
            mock_sender_bodies(vec![accepted("reason"), accepted("status")]).await;
        TEST_REQUEST
            .scope(
                TestRequest {
                    store: Arc::clone(&temporary.1),
                    cfg: cfg.clone(),
                    url,
                },
                crate::plugins::danmaku::send_banned_keyword_notice(
                    &cfg,
                    "花芽なずな",
                    "YT",
                    "talk",
                ),
            )
            .await
            .unwrap();
        let messages = seen
            .lock()
            .unwrap()
            .iter()
            .map(|row| {
                let form: std::collections::BTreeMap<String, String> =
                    serde_urlencoded::from_str(&row.2).unwrap();
                form["msg"].clone()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            messages,
            [
                "不可点播：花芽なずな 在 YT 的标题/分区含关键词：talk。",
                "网页详情：status.detteee.xyz",
            ]
        );
        server.abort();
    }))
    .await;
}

#[tokio::test]
async fn configured_status_url_or_account_change_during_pacing_prevents_old_post() {
    Box::pin(with_test_status(async {
        crate::install_crypto_provider();
        for change in ["url", "account"] {
            let (temporary, mut cfg, snapshot, _) = watch_fixture();
            cfg.cluster.public_status.public_url = "status.detteee.xyz".into();
            temporary
                .1
                .write("config.json", serde_json::to_value(&cfg).unwrap())
                .unwrap();
            let (url, seen, server) = mock_sender_bodies(vec![accepted("stale-status-url")]).await;
            let pacing = pace(snapshot.uid);
            let held_pace = pacing.lock().await;
            TEST_LENGTH
                .scope(
                    LengthCapability::default(),
                    TEST_REQUEST.scope(
                        TestRequest {
                            store: Arc::clone(&temporary.1),
                            cfg: cfg.clone(),
                            url,
                        },
                        async {
                            let sending = send_public_status_guarded(&cfg, Arc::new(|| true));
                            tokio::pin!(sending);
                            std::future::poll_fn(|context| {
                                assert!(std::future::Future::poll(sending.as_mut(), context)
                                    .is_pending());
                                std::task::Poll::Ready(())
                            })
                            .await;
                            assert!(seen.lock().unwrap().is_empty());
                            if change == "url" {
                                let mut edited = cfg.clone();
                                edited.cluster.public_status.public_url = "new.example.org".into();
                                temporary
                                    .1
                                    .write("config.json", serde_json::to_value(&edited).unwrap())
                                    .unwrap();
                            } else {
                                temporary
                                    .1
                                    .write("cookies.json", json!({"changed":true}))
                                    .unwrap();
                            }
                            drop(held_pace);
                            let error = sending.await.unwrap_err();
                            assert_eq!(
                                bilibili::danmaku_diagnostic(error.as_ref()).unwrap().cause,
                                DeliveryCause::ContextChanged
                            );
                        },
                    ),
                )
                .await;
            assert!(seen.lock().unwrap().is_empty(), "{change}");
            let result = status(Some(&snapshot), snapshot.room_id, "test");
            assert_eq!(result["last_send"]["http_attempts"], 0);
            assert_eq!(result["last_send"]["state"], "retired");
            server.abort();
        }
    }))
    .await;
}

#[tokio::test]
async fn stale_status_before_receipt_logs_once_without_claiming_an_http_attempt() {
    use tracing::instrument::WithSubscriber;
    Box::pin(with_test_status(async {
        crate::install_crypto_provider();
        let (temporary, mut cfg, _, _) = watch_fixture();
        cfg.cluster.public_status.public_url = "status.detteee.xyz".into();
        let mut edited = cfg.clone();
        edited.cluster.public_status.public_url = "new.example.org".into();
        temporary
            .1
            .write("config.json", serde_json::to_value(&edited).unwrap())
            .unwrap();
        let (url, seen, server) =
            mock_sender_bodies(vec![json!({"code":0,"msg":"filtered"}).to_string()]).await;
        let (bus, mut receiver) = bus();
        let request = TestRequest {
            store: Arc::clone(&temporary.1),
            cfg: cfg.clone(),
            url,
        };
        assert!(TEST_REQUEST
            .scope(
                request.clone(),
                send_public_status_guarded(&cfg, Arc::new(|| true))
            )
            .await
            .is_err());
        let (dispatch, logs) = crate::logging::test_capture::subscriber(tracing::Level::INFO);
        crate::events::with_test_bus(
            bus,
            TEST_REQUEST.scope(request, async {
                let error = send_public_status_guarded(&cfg, Arc::new(|| true))
                    .await
                    .unwrap_err();
                assert_eq!(
                    bilibili::danmaku_diagnostic(error.as_ref()).unwrap().cause,
                    DeliveryCause::ContextChanged
                );
                assert!(seen.lock().unwrap().is_empty());
                assert!(receiver.try_recv().is_err());
                assert!(status(None, 77, "test")["last_send"].is_null());
                temporary
                    .1
                    .write("config.json", serde_json::to_value(&cfg).unwrap())
                    .unwrap();
                let error = send_public_status_guarded(&cfg, Arc::new(|| true))
                    .await
                    .unwrap_err();
                assert_eq!(
                    bilibili::danmaku_diagnostic(error.as_ref()).unwrap().cause,
                    DeliveryCause::ContentFiltered
                );
                assert_eq!(seen.lock().unwrap().len(), 1);
                assert!(receiver.try_recv().is_ok());
                assert!(receiver.try_recv().is_err());
            }),
        )
        .with_subscriber(dispatch)
        .await;
        let text = logs.text();
        assert_eq!(text.matches("通知与指令弹幕未发送").count(), 1);
        assert_eq!(text.matches("通知与指令弹幕发送结果").count(), 1);
        assert!(!text.contains("status.detteee.xyz"));
        assert!(!text.contains("new.example.org"));
        assert!(!text.contains("watch-session"));
        server.abort();
    }))
    .await;
}

#[tokio::test]
async fn real_responses_classify_both_fields_and_never_retry_unknown_or_native_rejections() {
    Box::pin(with_test_status(async {
        crate::install_crypto_provider();
        for (body, cause, basis, code, native) in [
            (
                json!({"code":0,"message":"filtered"}),
                DeliveryCause::ContentFiltered,
                DeliveryBasis::ApiMessage,
                Some(0),
                false,
            ),
            (
                json!({"code":0,"msg":"repeat"}),
                DeliveryCause::Duplicate,
                DeliveryBasis::ApiMsg,
                Some(0),
                true,
            ),
            (
                json!({"code":0,"message":"filtered","msg":"repeat"}),
                DeliveryCause::OtherRefusal,
                DeliveryBasis::ApiFields,
                Some(0),
                false,
            ),
            (
                json!({"code":1003212,"message":"filtered"}),
                DeliveryCause::TooLong,
                DeliveryBasis::ApiCode,
                Some(1003212),
                false,
            ),
            (
                json!({"code":-111}),
                DeliveryCause::CsrfRejected,
                DeliveryBasis::ApiCode,
                Some(-111),
                false,
            ),
            (
                json!({"code":-400}),
                DeliveryCause::InvalidRequest,
                DeliveryBasis::ApiCode,
                Some(-400),
                false,
            ),
            (
                json!({"code":987654}),
                DeliveryCause::OtherRefusal,
                DeliveryBasis::ApiCode,
                Some(987654),
                false,
            ),
            (
                json!({"code":0,"message":"not filtered"}),
                DeliveryCause::OtherRefusal,
                DeliveryBasis::ApiMessage,
                Some(0),
                false,
            ),
            (
                json!({"code":0,"message":false}),
                DeliveryCause::InvalidResponse,
                DeliveryBasis::ApiFields,
                Some(0),
                false,
            ),
            (
                json!({"code":-101,"msg":{}}),
                DeliveryCause::InvalidResponse,
                DeliveryBasis::ApiFields,
                Some(-101),
                false,
            ),
            (
                json!({"message":"filtered"}),
                DeliveryCause::InvalidResponse,
                DeliveryBasis::ApiFields,
                None,
                false,
            ),
            (
                json!({"code":"0"}),
                DeliveryCause::InvalidResponse,
                DeliveryBasis::ApiFields,
                None,
                false,
            ),
        ] {
            let (url, seen, server) = mock_sender_bodies(vec![body.to_string()]).await;
            let (temporary, cfg, snapshot, _) = watch_fixture();
            let guard: Guard = Arc::new(|| true);
            let mut fragment = wire("synthetic-payload", &guard);
            fragment.native = native;
            let attempted = AtomicBool::new(false);
            let (report, _, _) = TEST_REQUEST
                .scope(
                    TestRequest {
                        store: Arc::clone(&temporary.1),
                        cfg: cfg.clone(),
                        url,
                    },
                    send_prepared(
                        snapshot.clone(),
                        vec![fragment],
                        Instant::now() + SEND_DEADLINE,
                        guard,
                        Origin::Mechanical,
                        None,
                        &attempted,
                    ),
                )
                .await;
            assert_eq!(report.http_attempts, 1, "{body}");
            assert_eq!(seen.lock().unwrap().len(), 1, "{body}");
            assert_eq!(
                report.failure,
                Some(if cause == DeliveryCause::InvalidResponse {
                    DeliveryState::Unconfirmed
                } else {
                    DeliveryState::Rejected
                })
            );
            assert_eq!(
                report.diagnostic,
                Some(DeliveryDiagnostic {
                    cause,
                    basis,
                    api_code: code,
                    http_status: Some(200)
                })
            );
            assert!(snapshot.is_current_in(&temporary.1, &cfg));
            assert!(report.accepted.is_empty());
            assert_eq!(
                status(Some(&snapshot), snapshot.room_id, "test")["last_send"]["http_attempts"],
                1
            );
            server.abort();
        }
    }))
    .await;
}

#[tokio::test]
async fn safe_failure_emitter_reaches_existing_history_without_raw_text_or_notify_loop() {
    Box::pin(with_test_status(async {
        crate::install_crypto_provider();
        let unsafe_text = "synthetic-secret-cookie https://private.invalid/token\nfiltered\u{1b}";
        let (url, seen, server) =
            mock_sender_bodies(vec![json!({"code":918,"msg":unsafe_text}).to_string()]).await;
        let (temporary, cfg, snapshot, _) = watch_fixture();
        let (bus, mut receiver) = bus();
        let guard: Guard = Arc::new(|| true);
        use tracing::instrument::WithSubscriber;
        let (dispatch, logs) = crate::logging::test_capture::subscriber(tracing::Level::INFO);
        let (report, _, _) = crate::events::with_test_bus(
            bus,
            TEST_REQUEST.scope(
                TestRequest {
                    store: Arc::clone(&temporary.1),
                    cfg,
                    url,
                },
                send(
                    snapshot.clone(),
                    "private-message-body",
                    Instant::now() + SEND_DEADLINE,
                    guard,
                    Origin::Mechanical,
                    AiOptions::default(),
                ),
            ),
        )
        .with_subscriber(dispatch)
        .await;
        let event = receiver.try_recv().unwrap();
        assert!(receiver.try_recv().is_err());
        assert!(!crate::notify::bus::wants(&event.kind));
        assert!(crate::notify::bus::map(&event).is_none());
        let EventKind::BiliDanmakuFailed {
            diagnostic,
            http_attempts,
            accepted,
            observed,
            ..
        } = &event.kind
        else {
            panic!("wrong event");
        };
        assert_eq!(diagnostic.cause, DeliveryCause::OtherRefusal);
        assert_eq!((*http_attempts, *accepted, *observed), (1, 0, 0));
        let path = temporary.0.join("delivery-history.sqlite");
        let connection = crate::history::schema::open_rw(&path).unwrap();
        let mut writer = crate::history::writer::Writer::new(connection, "delivery-node", 42);
        writer.commit(&[(*event).clone()]).unwrap();
        drop(writer);
        let connection = rusqlite::Connection::open(&path).unwrap();
        let (kind, title, detail): (String, String, String) = connection
            .query_row("SELECT kind,title,detail FROM events", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .unwrap();
        assert_eq!(kind, "bili.danmaku_failed");
        assert_eq!(title, "弹幕发送未完成");
        assert!(detail.contains("接口码 918"));
        let runtime = crate::history::runtime::recent(
            &connection,
            "delivery-node",
            &crate::history::runtime::RuntimeQuery {
                from: event.at.saturating_sub(1) as i64,
                to: event.at.saturating_add(1) as i64,
                nodes: vec!["delivery-node".into()],
                include_delivery: true,
            },
            event.at as i64,
        )
        .unwrap();
        assert!(runtime.rows.is_empty());
        let api = status(Some(&snapshot), snapshot.room_id, "delivery-node").to_string();
        assert_eq!(logs.text().matches("通知与指令弹幕发送结果").count(), 1);
        for output in [api, detail, format!("{:?}", event), logs.text()] {
            for forbidden in [
                unsafe_text,
                "synthetic-secret-cookie",
                "private.invalid",
                "private-message-body",
                "watch-session",
                "watch-csrf",
                "wire-id",
            ] {
                assert!(!output.contains(forbidden), "unsafe output");
            }
        }
        assert_eq!(report.http_attempts, 1);
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert_eq!(
            connection
                .query_row("SELECT count(*) FROM notify_sends", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        server.abort();
    }))
    .await;
}

fn echo(snapshot: &AccountSnapshot, text: &str, id: &str) {
    events::observe(
        events::ChatEvent {
            room_id: snapshot.room_id,
            uid: Some(snapshot.uid),
            name: String::new(),
            text: text.into(),
            emoticon: None,
            message_id: Some(id.into()),
            reply_message_id: None,
            reply_uid: None,
            at: crate::storage::now(),
            command: false,
            automation: false,
            automation_reply: false,
            automation_generation: None,
            ambiguous_self: false,
        },
        Some(snapshot.uid),
    );
}

#[tokio::test]
async fn accepting_empty_hints_and_echo_timeout_are_passive_and_exact() {
    Box::pin(with_test_status(async {
        crate::install_crypto_provider();
        let (temporary, cfg, snapshot, _) = watch_fixture();
        let id = format!("passive-{}", snapshot.uid);
        let (url, seen, server) = mock_sender_bodies(vec![
            json!({"code":0,"message":null,"msg":" ","data":{"mode_info":{"extra":{"id_str":id}}}})
                .to_string(),
        ])
        .await;
        let (bus, mut receiver) = bus();
        crate::events::with_test_bus(
            bus,
            TEST_REQUEST.scope(
                TestRequest {
                    store: Arc::clone(&temporary.1),
                    cfg,
                    url,
                },
                async {
                    let (report, _, error) = send(
                        snapshot.clone(),
                        "observed-text",
                        Instant::now() + SEND_DEADLINE,
                        Arc::new(|| true),
                        Origin::Mechanical,
                        AiOptions::default(),
                    )
                    .await;
                    assert!(error.is_none());
                    assert_eq!(report.http_attempts, 1);
                    assert_eq!(report.accepted.len(), 1);
                    last_send().lock().unwrap().as_mut().unwrap().at = crate::storage::now() - 91;
                    for _ in 0..3 {
                        let status = status(Some(&snapshot), snapshot.room_id, "test");
                        assert_eq!(status["last_send"]["state"], "unconfirmed");
                        assert_eq!(
                            status["last_send"]["diagnostic"]["cause"],
                            "echo_unconfirmed"
                        );
                    }
                    assert_eq!(
                        last_send().lock().unwrap().as_ref().unwrap().state,
                        DeliveryState::ApiAccepted
                    );
                    assert!(receiver.try_recv().is_err());
                    echo(&snapshot, "observed-text", "wrong-id");
                    assert_eq!(
                        status(Some(&snapshot), snapshot.room_id, "test")["last_send"]["observed"],
                        0
                    );
                    echo(&snapshot, "observed-text", &id);
                    assert_eq!(
                        status(Some(&snapshot), snapshot.room_id, "test")["last_send"]["state"],
                        "room_observed"
                    );
                    assert!(receiver.try_recv().is_err());
                },
            ),
        )
        .await;
        assert_eq!(seen.lock().unwrap().len(), 1);
        server.abort();
    }))
    .await;
}

#[tokio::test]
async fn http_status_timeout_and_malformed_body_remain_unconfirmed_without_retries() {
    Box::pin(with_test_status(async {
        crate::install_crypto_provider();
        use axum::{http::StatusCode, routing::post, Router};
        for (mode, cause, http_status) in [
            ("http", DeliveryCause::HttpError, Some(429)),
            ("json", DeliveryCause::InvalidResponse, Some(200)),
            ("timeout", DeliveryCause::Timeout, None),
        ] {
            let seen = Arc::new(AtomicUsize::new(0));
            let count = Arc::clone(&seen);
            let app = Router::new().route(
                "/send",
                post(move |_body: String| {
                    let seen = Arc::clone(&count);
                    async move {
                        seen.fetch_add(1, Ordering::AcqRel);
                        if mode == "timeout" {
                            std::future::pending::<()>().await;
                        }
                        (
                            if mode == "http" {
                                StatusCode::TOO_MANY_REQUESTS
                            } else {
                                StatusCode::OK
                            },
                            "{incomplete",
                        )
                    }
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/send", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            let (temporary, cfg, snapshot, _) = watch_fixture();
            let (report, _, _) = TEST_REQUEST
                .scope(
                    TestRequest {
                        store: Arc::clone(&temporary.1),
                        cfg,
                        url,
                    },
                    send(
                        snapshot,
                        "sample",
                        Instant::now() + Duration::from_millis(500),
                        Arc::new(|| true),
                        Origin::Mechanical,
                        AiOptions::default(),
                    ),
                )
                .await;
            assert_eq!(report.failure, Some(DeliveryState::Unconfirmed));
            assert_eq!(report.diagnostic.unwrap().cause, cause);
            assert_eq!(report.diagnostic.unwrap().http_status, http_status);
            assert_eq!(report.http_attempts, 1);
            assert_eq!(seen.load(Ordering::Acquire), 1);
            server.abort();
        }
    }))
    .await;
}

#[tokio::test]
async fn dropping_before_dispatch_clears_flight_without_recording_a_sent_failure() {
    Box::pin(with_test_status(async {
        crate::install_crypto_provider();
        let (temporary, cfg, snapshot, _) = watch_fixture();
        let (url, seen, server) = mock_sender_bodies(vec![accepted("never-posted")]).await;
        *pace(snapshot.uid).lock().await = Instant::now() + Duration::from_secs(10);
        let (bus, mut receiver) = bus();
        crate::events::with_test_bus(
            bus,
            TEST_REQUEST.scope(
                TestRequest {
                    store: Arc::clone(&temporary.1),
                    cfg,
                    url,
                },
                async {
                    let sending = send(
                        snapshot.clone(),
                        "never-posted",
                        Instant::now() + SEND_DEADLINE,
                        Arc::new(|| true),
                        Origin::Mechanical,
                        AiOptions::default(),
                    );
                    assert!(tokio::time::timeout(Duration::from_millis(20), sending)
                        .await
                        .is_err());
                },
            ),
        )
        .await;
        let status = status(Some(&snapshot), snapshot.room_id, "test");
        assert_eq!(status["last_send"]["http_attempts"], 0);
        assert_eq!(status["last_send"]["state"], "retired");
        assert!(receiver.try_recv().is_err());
        assert!(seen.lock().unwrap().is_empty());
        server.abort();
    }))
    .await;
}

#[tokio::test]
async fn accepted_prefix_and_exact_echo_never_hide_later_failure_or_change_binding() {
    Box::pin(with_test_status(async {
        crate::install_crypto_provider();
        let (temporary, cfg, snapshot, _) = watch_fixture();
        let id = format!("partial-{}", snapshot.uid);
        let (url, seen, server) = mock_sender_bodies(vec![
            accepted(&id),
            json!({"code":0,"msg":"filtered"}).to_string(),
        ])
        .await;
        let guard: Guard = Arc::new(|| true);
        let attempted = AtomicBool::new(false);
        let (report, _, _) = TEST_REQUEST
            .scope(
                TestRequest {
                    store: Arc::clone(&temporary.1),
                    cfg,
                    url,
                },
                send_prepared(
                    snapshot.clone(),
                    vec![
                        wire("first", &guard),
                        wire("second", &guard),
                        wire("third", &guard),
                    ],
                    Instant::now() + SEND_DEADLINE,
                    guard,
                    Origin::Mechanical,
                    None,
                    &attempted,
                ),
            )
            .await;
        assert_eq!(report.http_attempts, 2);
        assert_eq!(report.accepted.len(), 1);
        echo(&snapshot, "wrong-text", &id);
        assert_eq!(
            status(Some(&snapshot), snapshot.room_id, "test")["last_send"]["observed"],
            0
        );
        echo(&snapshot, "first", &id);
        echo(&snapshot, "first", &id);
        let status = status(Some(&snapshot), snapshot.room_id, "test");
        assert_eq!(status["last_send"]["observed"], 1);
        assert_eq!(status["last_send"]["state"], "rejected");
        assert_eq!(
            status["last_send"]["diagnostic"]["cause"],
            "content_filtered"
        );
        assert_eq!(status["last_send"]["current_binding"], "current");
        assert_eq!(seen.lock().unwrap().len(), 2);
        let mut changed = snapshot.clone();
        changed.local_epoch += 1;
        assert_eq!(
            super::status(Some(&changed), snapshot.room_id, "test")["last_send"]["current_binding"],
            "previous_account"
        );
        assert_eq!(
            super::status(Some(&changed), snapshot.room_id + 1, "test")["last_send"]
                ["current_binding"],
            "previous_room"
        );
        server.abort();
    }))
    .await;
}

async fn held_sender(
    accepted_first: bool,
) -> (
    String,
    Arc<AtomicUsize>,
    Arc<tokio::sync::Notify>,
    Arc<Semaphore>,
    tokio::task::JoinHandle<()>,
) {
    use axum::{extract::State, routing::post, Router};
    type StateType = (
        bool,
        Arc<AtomicUsize>,
        Arc<tokio::sync::Notify>,
        Arc<Semaphore>,
    );
    async fn handle(
        State((accepted_first, requests, entered, release)): State<StateType>,
        _body: String,
    ) -> String {
        let count = requests.fetch_add(1, Ordering::AcqRel) + 1;
        if accepted_first && count == 1 {
            return accepted("held-first");
        }
        entered.notify_one();
        let _permit = release.acquire().await.unwrap();
        accepted("held-late")
    }
    let requests = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(Semaphore::new(0));
    let state = (
        accepted_first,
        Arc::clone(&requests),
        Arc::clone(&entered),
        Arc::clone(&release),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/send", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route("/send", post(handle)).with_state(state),
        )
        .await
        .unwrap();
    });
    (url, requests, entered, release, server)
}

#[tokio::test]
async fn dropping_real_inflight_send_keeps_original_binding_and_prefix_exactly_once() {
    Box::pin(with_test_status(async {
        crate::install_crypto_provider();
        for accepted_first in [false, true] {
            let (url, requests, entered, release, server) = held_sender(accepted_first).await;
            let (temporary, cfg, snapshot, _) = watch_fixture();
            let live = Arc::new(AtomicBool::new(true));
            let captured = Arc::clone(&live);
            let guard: Guard = Arc::new(move || captured.load(Ordering::Acquire));
            let attempted = AtomicBool::new(false);
            let (bus, mut receiver) = bus();
            crate::events::with_test_bus(bus, TEST_REQUEST.scope(TestRequest { store: Arc::clone(&temporary.1), cfg, url }, async {
                let mut sending = Box::pin(send_prepared(snapshot.clone(), vec![wire("first", &guard), wire("second", &guard), wire("third", &guard)],
                    Instant::now() + SEND_DEADLINE, guard, Origin::Mechanical, None, &attempted));
                tokio::select! {
                    result = sending.as_mut() => panic!("send returned before cancellation: {}", result.0.http_attempts),
                    result = tokio::time::timeout(Duration::from_secs(5), entered.notified()) => { result.unwrap(); }
                }
                assert!(attempted.load(Ordering::Acquire));
                live.store(false, Ordering::Release);
                let before = std::time::Instant::now();
                drop(sending);
                assert!(before.elapsed() < Duration::from_millis(100));
            })).await;
            let event = receiver.try_recv().unwrap();
            assert!(receiver.try_recv().is_err());
            let EventKind::BiliDanmakuFailed { diagnostic, http_attempts, accepted, cancelled, .. } = &event.kind else { panic!("wrong event"); };
            assert_eq!(diagnostic.cause, DeliveryCause::CancelledInFlight);
            assert!(*cancelled);
            assert_eq!(*http_attempts, if accepted_first { 2 } else { 1 });
            assert_eq!(*accepted, u8::from(accepted_first));
            let last = status(Some(&snapshot), snapshot.room_id, "test");
            assert_eq!(last["last_send"]["state"], "unconfirmed");
            assert_eq!(last["last_send"]["room_id"], snapshot.room_id);
            release.add_permits(1);
            tokio::time::sleep(Duration::from_millis(15)).await;
            assert_eq!(requests.load(Ordering::Acquire), if accepted_first { 2 } else { 1 });
            assert!(receiver.try_recv().is_err());
            server.abort();
        }
    })).await;
}

#[tokio::test]
async fn cancelling_rate_backoff_preserves_known_refusal_and_no_second_post() {
    Box::pin(with_test_status(async {
        crate::install_crypto_provider();
        let (url, seen, server) = mock_sender_bodies(vec![json!({"code":10031}).to_string()]).await;
        let (temporary, cfg, snapshot, _) = watch_fixture();
        let (bus, mut receiver) = bus();
        crate::events::with_test_bus(
            bus,
            TEST_REQUEST.scope(
                TestRequest {
                    store: Arc::clone(&temporary.1),
                    cfg,
                    url,
                },
                async {
                    let sending = send(
                        snapshot.clone(),
                        "sample",
                        Instant::now() + SEND_DEADLINE,
                        Arc::new(|| true),
                        Origin::Mechanical,
                        AiOptions::default(),
                    );
                    assert!(tokio::time::timeout(Duration::from_millis(400), sending)
                        .await
                        .is_err());
                },
            ),
        )
        .await;
        let event = receiver.try_recv().unwrap();
        let EventKind::BiliDanmakuFailed {
            state,
            diagnostic,
            cancelled,
            http_attempts,
            ..
        } = &event.kind
        else {
            panic!("wrong event");
        };
        assert_eq!(*state, "rejected");
        assert_eq!(diagnostic.cause, DeliveryCause::RateLimited);
        assert!(*cancelled);
        assert_eq!(*http_attempts, 1);
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert!(receiver.try_recv().is_err());
        server.abort();
    }))
    .await;
}

#[tokio::test]
async fn old_receipt_cannot_overwrite_new_send_and_unpolled_send_is_not_an_attempt() {
    Box::pin(with_test_status(async {
        let (_, _, snapshot, _) = watch_fixture();
        let (bus, mut receiver) = bus();
        crate::events::with_test_bus(bus, async {
            let attempted = AtomicBool::new(false);
            let old = SendReceipt::new(&snapshot, Origin::Ai);
            old.dispatch(&attempted);
            let mut next = snapshot.clone();
            next.room_id += 1;
            let current = SendReceipt::new(&next, Origin::Mechanical);
            let _ = current.reject_local(DeliveryCause::Busy);
            current.finish();
            drop(old);
            assert_eq!(
                status(Some(&next), next.room_id, "test")["last_send"]["state"],
                "busy"
            );
            assert_eq!(
                status(Some(&next), next.room_id, "test")["last_send"]["room_id"],
                next.room_id
            );
            assert!(receiver.try_recv().is_ok());
            assert!(receiver.try_recv().is_err());
            let future = send(
                snapshot.clone(),
                "sample",
                Instant::now() + SEND_DEADLINE,
                Arc::new(|| true),
                Origin::Ai,
                AiOptions::default(),
            );
            drop(future);
            assert!(receiver.try_recv().is_err());
        })
        .await;
    }))
    .await;
}
