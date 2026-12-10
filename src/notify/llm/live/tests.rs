use super::*;

fn jpeg(color: [u8; 3]) -> Arc<[u8]> {
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 95)
        .encode_image(&DynamicImage::ImageRgb8(RgbImage::from_pixel(
            32,
            24,
            Rgb(color),
        )))
        .unwrap();
    bytes.into()
}

fn plan() -> ReplyPlan {
    let model = crate::notify::config::LlmModel {
        id: "fixture".into(),
        vision: true,
        ..Default::default()
    };
    let route = complete::Route::new(
        &Default::default(),
        crate::notify::store::LlmProvider::new("fixture", "https://relay.example.com", "key"),
        model,
    );
    ReplyPlan {
        reply: vec![route],
        vision: None,
    }
}

#[tokio::test]
async fn independent_live_character_evidence_retires_after_profile_publication() {
    use crate::notify::{
        assistant_operations as operations,
        llm::{characters, knowledge, memory},
    };
    crate::install_crypto_provider();
    let fixture =
        crate::notify::test_support::TestStore::with_characters("live-character-revision");
    let store = &fixture.1;
    let epoch = operations::epoch_in(&knowledge::open(store).unwrap()).unwrap();
    let character_snapshot =
        characters::Snapshot::capture(store, memory::Scope::Bilibili(1), "GPT娘").unwrap();
    let observed_at = Instant::now();
    let handle = Handle::new(move || {
        Some(Snapshot {
            frames: vec![Frame {
                jpeg: jpeg([40, 60, 80]),
                sampled_at: 1,
                observed_at,
            }],
            source: "合成直播画面".into(),
            current: Arc::new(|| true),
        })
    });
    let turn = Turn::new(
        handle,
        "当前直播间画面里是GPT娘吗",
        None,
        &Default::default(),
        &plan(),
        observed_at + Duration::from_secs(90),
    )
    .unwrap()
    .with_characters(Arc::clone(store), &character_snapshot, "GPT娘");
    let mut evidence = turn.freeze("当前直播间", &|| true).await.unwrap();
    assert!(evidence.message(true).content.contains("GPT娘 测试白龙"));
    assert!(evidence.is_current());
    let record = characters::profiles::lookup(store, "gpt.dragon")
        .unwrap()
        .unwrap();
    let mut profile = record.profile;
    profile.description = "已经保存的新外观说明。".into();
    characters::profiles::save_guarded(
        store,
        &characters::profiles::SaveRequest {
            profile,
            expected_revision: record.revision,
            operation: operations::OperationKey {
                epoch,
                id: "live_character_edit".into(),
            },
            enabled: true,
            impact_hash: None,
        },
        &|| true,
    )
    .unwrap();
    assert!(
        !crate::notify::bot_profile::load(store)
            .unwrap()
            .unwrap()
            .text_pending
    );
    assert!(!evidence.is_current());
    assert!(turn.freeze("当前直播间", &|| true).await.is_err());
}

#[tokio::test]
async fn latest_and_recent_select_real_pixels_once_without_refreshing_original_times() {
    use base64::Engine;
    let original = Instant::now();
    let handle = Handle::new(move || {
        Some(Snapshot {
            frames: vec![
                Frame {
                    jpeg: jpeg([230, 10, 10]),
                    sampled_at: 100,
                    observed_at: original - Duration::from_secs(15),
                },
                Frame {
                    jpeg: jpeg([10, 10, 230]),
                    sampled_at: 115,
                    observed_at: original,
                },
            ],
            source: "房间1；来源YT频道B".into(),
            current: Arc::new(|| true),
        })
    });
    let turn = Turn::new(
        handle,
        "刚才颜色变了吗？",
        None,
        &room::Transcript::default(),
        &plan(),
        original + Duration::from_secs(60),
    )
    .unwrap();
    let mut latest = turn.freeze("当前直播间", &|| true).await.unwrap();
    let mut recent = turn.freeze("当前直播间近期画面", &|| true).await.unwrap();
    assert_eq!(latest.times.len(), 1);
    assert_eq!(recent.times.len(), 2);
    assert_eq!(recent.times[0], (100, original - Duration::from_secs(15)));
    let single = base64::engine::general_purpose::STANDARD
        .decode(&latest.image.base64)
        .unwrap();
    let single = image::load_from_memory(&single).unwrap().to_rgb8();
    assert!(single.get_pixel(16, 12)[2] > 200);
    let sheet = base64::engine::general_purpose::STANDARD
        .decode(&recent.image.base64)
        .unwrap();
    let sheet = image::load_from_memory(&sheet).unwrap().to_rgb8();
    assert!(sheet.get_pixel(SHEET_TILE / 2, SHEET_TILE / 2)[0] > 200);
    assert!(sheet.get_pixel(SHEET_TILE + SHEET_GAP + SHEET_TILE / 2, SHEET_TILE / 2)[2] > 200);
    let wire = recent.message(true);
    assert!(
        wire.content.contains("格1")
            && wire.content.contains("格2")
            && wire.content.contains("relay-cache")
    );
    assert_eq!(wire.image.unwrap().picture, Picture::Live);
    assert!(latest
        .message(false)
        .content
        .contains("没有取得可用的Image View描述"));
}

#[tokio::test]
async fn invalid_target_does_not_read_ring_and_expired_or_retired_source_cannot_be_adopted() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let reads = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&reads);
    let handle = Handle::new(move || {
        count.fetch_add(1, Ordering::Relaxed);
        Some(Snapshot {
            frames: vec![Frame {
                jpeg: jpeg([0, 100, 0]),
                sampled_at: 1,
                observed_at: Instant::now() - FRAME_TTL,
            }],
            source: "旧源".into(),
            current: Arc::new(|| true),
        })
    });
    let turn = Turn::new(
        handle,
        "A在做什么？",
        None,
        &Default::default(),
        &plan(),
        Instant::now() + Duration::from_secs(60),
    )
    .unwrap();
    for target in ["", "A", "她", "https://example.com", "当前转播"] {
        assert!(turn.freeze(target, &|| true).await.is_err());
    }
    assert_eq!(reads.load(Ordering::Relaxed), 0);
    assert!(turn.freeze("当前直播间", &|| true).await.is_err());
    assert_eq!(reads.load(Ordering::Relaxed), 1);
    assert!(turn.freeze("当前直播间", &|| false).await.is_err());
    assert_eq!(reads.load(Ordering::Relaxed), 1);
}

#[test]
fn bridge_context_keeps_original_negation_and_quote_but_excludes_notices_and_bot_claims() {
    let mut transcript = room::Transcript::default();
    for index in 0..8 {
        transcript.said.push(room::Said {
            line: room::LogLine::member(
                index,
                None,
                format!("人类线索{index}"),
                false,
                false,
                format!("m{index}"),
            ),
            gap_before_secs: None,
            skipped_before: 0,
        });
    }
    transcript.said.push(room::Said {
        line: room::LogLine::bot(9, "机器人猜测三杀", "b"),
        gap_before_secs: None,
        skipped_before: 0,
    });
    let mut notice = room::LogLine::member(10, None, "开播通知标题", false, false, "notice");
    notice.notice = true;
    transcript.said.push(room::Said {
        line: notice,
        gap_before_secs: None,
        skipped_before: 0,
    });
    let quote = room::Quoted {
        text: "主播A，不是B".into(),
        ours: false,
    };
    let turn = Turn::new(
        Handle::new(|| None),
        "不是在问B，A刚才那下呢？",
        Some(&quote),
        &transcript,
        &plan(),
        Instant::now() + Duration::from_secs(60),
    )
    .unwrap();
    assert!(
        turn.context.contains("不是在问B，A刚才那下呢？") && turn.context.contains("主播A，不是B")
    );
    assert!(!turn.context.contains("开播通知标题") && !turn.context.contains("机器人猜测三杀"));
    assert_eq!(turn.context.matches("人类线索").count(), CONTEXT_LINES);
    assert!(!turn.context.contains("人类线索0"));
    assert!(Turn::new(
        Handle::new(|| None),
        &"字".repeat(MAX_QUESTION_CHARS + 1),
        None,
        &Default::default(),
        &plan(),
        Instant::now() + Duration::from_secs(60)
    )
    .is_none());
}

#[test]
fn ordinary_text_only_configuration_neither_mounts_nor_requires_image_view_for_direct_vision() {
    let mut plan = plan();
    assert!(available(&plan));
    plan.reply[0].model.vision = false;
    assert!(!available(&plan));
    assert!(Turn::new(
        Handle::new(|| None),
        "现在画面呢",
        None,
        &Default::default(),
        &plan,
        Instant::now() + Duration::from_secs(60)
    )
    .is_none());
}

#[tokio::test]
async fn frozen_historical_evidence_uses_original_job_deadline_not_a_second_freshness_lease() {
    let selected = Instant::now();
    let observed = selected - Duration::from_secs(59);
    let turn = Turn::new(
        Handle::new(move || {
            Some(Snapshot {
                frames: vec![Frame {
                    jpeg: jpeg([0, 0, 220]),
                    sampled_at: 100,
                    observed_at: observed,
                }],
                source: "源频道B".into(),
                current: Arc::new(|| true),
            })
        }),
        "刚才那下？",
        None,
        &Default::default(),
        &plan(),
        selected + Duration::from_secs(60),
    )
    .unwrap();
    let mut frozen = turn.freeze("当前直播间", &|| true).await.unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(45)).await;
    assert!(frozen.is_current(), "没有选择后40秒的独立lease");
    assert!(frozen.message(true).content.contains("约104秒前"));
    assert_eq!(frozen.times[0], (100, observed));
    assert!(
        turn.freeze("当前直播间", &|| true).await.is_err(),
        "新选择拒绝过期帧"
    );
    tokio::time::advance(Duration::from_secs(15)).await;
    assert!(!frozen.is_current());
}
