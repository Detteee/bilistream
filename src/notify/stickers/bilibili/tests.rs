use super::*;
use crate::notify::{llm, test_support::TestStore};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Mutex,
};
static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn facts() -> ImageFacts {
    ImageFacts {
        visible_text: "我先睡了".into(),
        visual: "打哈欠的猫".into(),
        suggested_usage: "困倦，准备睡觉".into(),
        perspective: Perspective::SelfTarget,
    }
}
fn entry(unique: &str) -> Entry {
    Entry {
        emoticon_unique: unique.into(),
        name: "困猫".into(),
        package: "房间专属".into(),
        url: format!("https://i0.hdslb.com/{unique}.png"),
        enabled: true,
        content_hash: None,
        usage: String::new(),
        perspective: Perspective::Unknown,
        review: false,
        epoch: 1,
        pending: true,
        requested: false,
        force: false,
        attempts: 0,
        retry_at: 0,
        error: String::new(),
    }
}
fn digest() -> String {
    "a".repeat(64)
}

#[test]
fn compact_record_bounds_cas_and_changed_directory_preserve_manual_edits() {
    let tmp = TestStore::new("bili-emote-record");
    mutate(&tmp.1, "holder", Arc::new(|| true), |record| {
        catalog::merge(record, 77, vec![entry("room_one")])?;
        record.remember(digest(), facts(), 1);
        record.entries[0].content_hash = Some(digest());
        record.entries[0].pending = false;
        Ok(())
    })
    .unwrap();
    let saved = load(&tmp.1).unwrap().unwrap();
    let edit_value = Edit {
        expected_revision: saved.stamp.revision,
        unique: "room_one".into(),
        enabled: false,
        usage: "准备睡觉".into(),
        perspective: Perspective::SelfTarget,
    };
    edit(&tmp.1, "holder", edit_value.clone(), Arc::new(|| true)).unwrap();
    assert_eq!(
        edit(&tmp.1, "holder", edit_value, Arc::new(|| true))
            .unwrap_err()
            .kind(),
        io::ErrorKind::WouldBlock
    );
    mutate(&tmp.1, "holder", Arc::new(|| true), |record| {
        let mut fresh = entry("room_one");
        fresh.name = "新的显示名".into();
        fresh.url = "https://i1.hdslb.com/replaced.png".into();
        catalog::merge(record, 77, vec![fresh])
    })
    .unwrap();
    let record = load(&tmp.1).unwrap().unwrap();
    assert_eq!(record.entries[0].usage, "准备睡觉");
    assert!(!record.entries[0].enabled);
    assert!(record.entries[0].pending);
    assert_eq!(record.facts(Some(&digest())), Some(&facts()));
    assert_eq!(
        history(&tmp.1, 77, "room_one", "fallback"),
        "[房间表情：新的显示名]"
    );
    let mut oversized = record.clone();
    oversized.entries = (0..=MAX_ENTRIES)
        .map(|i| entry(&format!("room_{i}")))
        .collect();
    assert!(oversized.validate().is_err());
    let before = tmp.1.read(RECORD).unwrap().unwrap().value;
    assert!(mutate(&tmp.1, "stale", Arc::new(|| false), |_| Ok(())).is_err());
    assert_eq!(tmp.1.read(RECORD).unwrap().unwrap().value, before);
    let mut bounded = record;
    for n in 0..300 {
        bounded.remember(format!("{n:064x}"), facts(), n);
    }
    assert_eq!(bounded.meanings.len(), MAX_MEANINGS);
    bounded.validate().unwrap();
}

#[test]
fn directory_only_accepts_exact_unique_and_bili_cdn_and_accounts_for_public_permissions() {
    let value = json!({"code":0,"data":{"data":[{"pkg_name":"房间专属","emoticons":[
        {"emoji":"困猫","url":"http://i0.hdslb.com/a.png","emoticon_unique":"room_exact","perm":1,"identity":99},
        {"emoji":"坏链接","url":"https://example.invalid/a.png","emoticon_unique":"room_bad","perm":1},
        {"emoji":"重复","url":"https://i0.hdslb.com/b.png","emoticon_unique":"room_exact","perm":0}
    ]}]}});
    let rows = catalog::parse(&value).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0.emoticon_unique, "room_exact");
    assert_eq!(rows[0].0.url, "https://i0.hdslb.com/a.png");
    for raw in [
        "https://hdslb.com.example.invalid/a",
        "https://user@i0.hdslb.com/a",
        "https://i0.hdslb.com:123/a",
        "file:///a",
    ] {
        assert!(catalog::image_url(raw).is_none(), "{raw}");
    }
    let official: Vec<_> = (0..140).map(|index| json!({"emoticon_unique":format!("official_{index}"),"url":"https://i0.hdslb.com/official.png","perm":1})).collect();
    let large = json!({"code":0,"data":{"data":[{"emoticons":official},{"pkg_name":"房间专属","emoticons":[{"emoticon_unique":"room_late","url":"https://i0.hdslb.com/room.png","perm":1}]}]}});
    let bounded = catalog::parse(&large).unwrap();
    assert_eq!(bounded.len(), MAX_ENTRIES);
    assert_eq!(
        bounded[0].0.emoticon_unique, "room_late",
        "official package order cannot crowd out room emotes"
    );
}

struct Mock {
    base: String,
    rows: Arc<Mutex<Vec<(String, bool)>>>,
    seen: Arc<Mutex<Vec<(String, String)>>>,
    calls: Arc<AtomicUsize>,
    pixels: Arc<Mutex<Vec<u8>>>,
    response: Arc<Mutex<String>>,
    hold: Arc<AtomicBool>,
    release: Arc<tokio::sync::Notify>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Mock {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Mock {
    async fn start() -> Self {
        use axum::{
            extract::{Query, State},
            http::HeaderMap,
            routing::{get, post},
            Json, Router,
        };
        #[derive(Clone)]
        struct StateData {
            base: String,
            rows: Arc<Mutex<Vec<(String, bool)>>>,
            seen: Arc<Mutex<Vec<(String, String)>>>,
            calls: Arc<AtomicUsize>,
            pixels: Arc<Mutex<Vec<u8>>>,
            response: Arc<Mutex<String>>,
            hold: Arc<AtomicBool>,
            release: Arc<tokio::sync::Notify>,
        }
        async fn list(
            State(s): State<StateData>,
            Query(query): Query<std::collections::BTreeMap<String, String>>,
            headers: HeaderMap,
        ) -> Json<Value> {
            assert_eq!(query["platform"], "pc");
            assert_eq!(query["room_id"], "77");
            s.seen.lock().unwrap().push((
                "cookie".into(),
                headers["cookie"].to_str().unwrap().to_owned(),
            ));
            let entries: Vec<_> = s.rows.lock().unwrap().iter().map(|(unique, allowed)| json!({"emoji":"困猫","url":format!("{}/{}.png",s.base,unique),"emoticon_unique":unique,"perm":u8::from(*allowed),"identity":99})).collect();
            Json(json!({"code":0,"data":{"data":[{"pkg_name":"房间专属","emoticons":entries}]}}))
        }
        async fn image(State(s): State<StateData>) -> Vec<u8> {
            s.pixels.lock().unwrap().clone()
        }
        async fn describe(State(s): State<StateData>, Json(body): Json<Value>) -> Json<Value> {
            s.calls.fetch_add(1, Ordering::Relaxed);
            assert!(body["messages"][0]["content"]
                .as_array()
                .unwrap()
                .iter()
                .any(|part| part["type"] == "image_url"));
            assert!(body.get("tools").is_none());
            if s.hold.load(Ordering::Acquire) {
                s.release.notified().await;
            }
            Json(json!({"choices":[{"message":{"content":s.response.lock().unwrap().clone()}}]}))
        }
        async fn send(State(s): State<StateData>, body: String) -> Json<Value> {
            s.seen.lock().unwrap().push(("send".into(), body));
            Json(
                json!({"code":0,"message":"","data":{"mode_info":{"extra":"{\"id_str\":\"native-id\"}"}}}),
            )
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let rows = Arc::new(Mutex::new(vec![
            ("room_one".into(), true),
            ("room_two".into(), true),
        ]));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let calls = Arc::new(AtomicUsize::new(0));
        let pixels = Arc::new(Mutex::new(png(10)));
        let response = Arc::new(Mutex::new(serde_json::to_string(&facts()).unwrap()));
        let hold = Arc::new(AtomicBool::new(false));
        let release = Arc::new(tokio::sync::Notify::new());
        let data = StateData {
            base: base.clone(),
            rows: rows.clone(),
            seen: seen.clone(),
            calls: calls.clone(),
            pixels: pixels.clone(),
            response: response.clone(),
            hold: hold.clone(),
            release: release.clone(),
        };
        let app = Router::new()
            .route("/list", get(list))
            .route("/{image}", get(image))
            .route("/chat/completions", post(describe))
            .route("/send", post(send))
            .with_state(data);
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            base,
            rows,
            seen,
            calls,
            pixels,
            response,
            hold,
            release,
            task,
        }
    }
}
fn png(color: u8) -> Vec<u8> {
    let image = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
        4,
        4,
        image::Rgb([color, 20, 30]),
    ));
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    bytes.into_inner()
}
fn account(store: &Store) -> crate::danmaku_bot::account::AccountSnapshot {
    let mut cfg = crate::test_support::config("emote-holder", 1);
    cfg.cluster.enabled = false;
    cfg.bililive.room = 77;
    cfg.bililive.credentials = crate::config::Credentials {
        sessdata: "bot-session".into(),
        bili_jct: "csrf".into(),
        dede_user_id: "22".into(),
        ..Default::default()
    };
    crate::danmaku_bot::account::snapshot_from(store, &cfg)
        .unwrap()
        .unwrap()
}
fn input(
    store: &Arc<Store>,
    account: &crate::danmaku_bot::account::AccountSnapshot,
    mock: &Mock,
    current: Guard,
) -> RecognitionInput {
    let model = crate::notify::config::LlmModel {
        id: "vision".into(),
        vision: true,
        max_tokens: 512,
        ..Default::default()
    };
    RecognitionInput {
        store: store.clone(),
        writer: "emote-holder".into(),
        account: account.clone(),
        current,
        http: llm::complete::client(),
        route: llm::complete::Route::new(
            &Default::default(),
            crate::notify::store::LlmProvider::new("test", &mock.base, "test-key"),
            model,
        ),
        images: Default::default(),
        memory: Arc::new(Mutex::new(llm::memory::Memory::new())),
        extra_limit: 6,
        automatic: true,
    }
}

#[tokio::test]
async fn real_catalog_pixels_once_persistence_candidates_and_native_wire() {
    let _serial = TEST_LOCK.lock().await;
    crate::install_crypto_provider();
    let mock = Mock::start().await;
    let mut tmp = TestStore::new("bili-emote-wire");
    let selected = account(&tmp.1);
    let live = Arc::new(AtomicBool::new(true));
    let current: Guard = {
        let live = live.clone();
        Arc::new(move || live.load(Ordering::Acquire))
    };
    catalog::refresh_at(
        tmp.1.clone(),
        "holder".into(),
        selected.clone(),
        current.clone(),
        current.clone(),
        &format!("{}/list", mock.base),
    )
    .await
    .unwrap();
    assert!(candidates(&tmp.1, &selected, "困了").hints.is_empty());
    assert!(
        recognize_one(input(&tmp.1, &selected, &mock, current.clone()))
            .await
            .unwrap()
    );
    assert!(
        recognize_one(input(&tmp.1, &selected, &mock, current.clone()))
            .await
            .unwrap()
    );
    assert_eq!(
        mock.calls.load(Ordering::Relaxed),
        1,
        "identical bytes at another URL reuse durable facts"
    );
    let record = load(&tmp.1).unwrap().unwrap();
    assert_eq!(record.meanings.len(), 1);
    assert_eq!(
        record.entries[0].content_hash,
        record.entries[1].content_hash
    );
    let picked = candidates(&tmp.1, &selected, "困了");
    assert_eq!(picked.hints.len(), 2);
    assert!(picked.get(Some("arbitrary")).is_none());
    let native = picked.get(Some("bili0")).unwrap();
    assert!(native.is_current(&tmp.1, &selected));
    let response = crate::plugins::bilibili::send_emoticon_at(
        &llm::complete::client(),
        &format!("{}/send", mock.base),
        &selected.credentials,
        77,
        &native.unique,
    )
    .await
    .unwrap();
    assert_eq!(
        crate::danmaku_bot::events::response_id(&response).as_deref(),
        Some("native-id")
    );
    let wire = mock
        .seen
        .lock()
        .unwrap()
        .iter()
        .find(|(kind, _)| kind == "send")
        .unwrap()
        .1
        .clone();
    let fields: std::collections::BTreeMap<String, String> =
        serde_urlencoded::from_str(&wire).unwrap();
    assert_eq!(fields["msg"], native.unique);
    assert_eq!(fields["dm_type"], "1");
    assert_eq!(fields["emoticon_options"], "{}");
    assert!(!fields.contains_key("emoticon_unique"));
    assert!(history(&tmp.1, 77, &native.unique, "fallback").contains("困倦"));
    let placeholder = TestStore::new("bili-emote-placeholder");
    drop(std::mem::replace(&mut tmp.1, placeholder.1.clone()));
    tmp.1 = Store::open(tmp.0.join("data"), tmp.0.join("keys/master.key")).unwrap();
    assert!(
        candidates(&tmp.1, &selected, "困了").hints.is_empty(),
        "reopen does not inherit account permission"
    );
    mock.rows.lock().unwrap().push(("room_three".into(), true));
    catalog::refresh_at(
        tmp.1.clone(),
        "holder".into(),
        selected.clone(),
        current.clone(),
        current.clone(),
        &format!("{}/list", mock.base),
    )
    .await
    .unwrap();
    recognize_one(input(&tmp.1, &selected, &mock, current.clone()))
        .await
        .unwrap();
    assert_eq!(
        mock.calls.load(Ordering::Relaxed),
        1,
        "reopened cache reuses original bytes hash"
    );
    let before = load(&tmp.1).unwrap().unwrap();
    edit(
        &tmp.1,
        "holder",
        Edit {
            expected_revision: before.stamp.revision,
            unique: native.unique.clone(),
            enabled: true,
            usage: "我要休息".into(),
            perspective: Perspective::SelfTarget,
        },
        current.clone(),
    )
    .unwrap();
    let revision = load(&tmp.1).unwrap().unwrap().stamp.revision;
    queue(
        &tmp.1,
        "holder",
        revision,
        Some(native.unique.clone()),
        current.clone(),
    )
    .unwrap();
    *mock.pixels.lock().unwrap() = png(90);
    recognize_one(input(&tmp.1, &selected, &mock, current.clone()))
        .await
        .unwrap();
    let after = load(&tmp.1).unwrap().unwrap();
    let row = after
        .entries
        .iter()
        .find(|entry| entry.emoticon_unique == native.unique)
        .unwrap();
    assert!(row.review);
    assert_eq!(row.usage, "我要休息");
    assert_eq!(mock.calls.load(Ordering::Relaxed), 2);
    mock.rows
        .lock()
        .unwrap()
        .iter_mut()
        .for_each(|(_, allowed)| *allowed = false);
    catalog::refresh_at(
        tmp.1.clone(),
        "holder".into(),
        selected.clone(),
        current.clone(),
        current.clone(),
        &format!("{}/list", mock.base),
    )
    .await
    .unwrap();
    assert!(candidates(&tmp.1, &selected, "困了").hints.is_empty());
    live.store(false, Ordering::Release);
    assert!(!native.is_current(&tmp.1, &selected));
    assert!(!view(&tmp.1, Some(&selected)).unwrap()["available"]
        .as_bool()
        .unwrap());
}

#[tokio::test]
async fn shared_admission_single_flight_and_late_manual_edit_reject_old_job() {
    let _serial = TEST_LOCK.lock().await;
    crate::install_crypto_provider();
    let mock = Mock::start().await;
    mock.rows.lock().unwrap().truncate(1);
    let tmp = TestStore::new("bili-emote-admission");
    let selected = account(&tmp.1);
    let current: Guard = Arc::new(|| true);
    catalog::refresh_at(
        tmp.1.clone(),
        "holder".into(),
        selected.clone(),
        current.clone(),
        current.clone(),
        &format!("{}/list", mock.base),
    )
    .await
    .unwrap();
    let make = || input(&tmp.1, &selected, &mock, current.clone());
    // Real shared QQ capacity blocks before image download or a paid call.
    let job = make();
    let first = llm::memory::Memory::begin(&job.memory, llm::memory::Scope::Group(1)).unwrap();
    let second = llm::memory::Memory::begin(&job.memory, llm::memory::Scope::Group(2)).unwrap();
    assert!(!recognize_one(job).await.unwrap());
    assert_eq!(mock.calls.load(Ordering::Acquire), 0);
    drop((first, second));
    let shared = Arc::new(Mutex::new(llm::memory::Memory::new()));
    let background = llm::memory::Memory::begin_background(&shared).unwrap();
    let reply = llm::memory::Memory::begin(&shared, llm::memory::Scope::Bilibili(77)).unwrap();
    assert!(llm::memory::Memory::begin(&shared, llm::memory::Scope::Group(1)).is_none());
    llm::memory::lock(&shared).rotate_bilibili();
    let replacement =
        llm::memory::Memory::begin(&shared, llm::memory::Scope::Bilibili(77)).unwrap();
    drop(reply);
    assert!(llm::memory::Memory::begin(&shared, llm::memory::Scope::Group(1)).is_none());
    drop(background);
    let qq = llm::memory::Memory::begin(&shared, llm::memory::Scope::Group(1)).unwrap();
    drop((replacement, qq));
    // Shared image-call accounting is also used by this background path.
    let mut job = make();
    let spent =
        llm::image_state::Recognition::begin(&job.images, "different-image", Some(1)).unwrap();
    drop(spent);
    job.extra_limit = 1;
    assert!(!recognize_one(job).await.unwrap());
    assert_eq!(mock.calls.load(Ordering::Acquire), 0);
    let revision = load(&tmp.1).unwrap().unwrap().stamp.revision;
    queue(
        &tmp.1,
        "holder",
        revision,
        Some("room_one".into()),
        current.clone(),
    )
    .unwrap();
    mock.hold.store(true, Ordering::Release);
    let running = tokio::spawn(recognize_one(make()));
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while mock.calls.load(Ordering::Acquire) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(working());
    assert!(!recognize_one(make()).await.unwrap());
    let revision = load(&tmp.1).unwrap().unwrap().stamp.revision;
    edit(
        &tmp.1,
        "holder",
        Edit {
            expected_revision: revision,
            unique: "room_one".into(),
            enabled: true,
            usage: "不要催我".into(),
            perspective: Perspective::SelfTarget,
        },
        current.clone(),
    )
    .unwrap();
    mock.release.notify_one();
    assert_eq!(
        running.await.unwrap().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    let stored = load(&tmp.1).unwrap().unwrap();
    assert_eq!(stored.entries[0].usage, "不要催我");
    assert!(stored.entries[0].content_hash.is_none());
    assert!(stored.meanings.is_empty());
    assert_eq!(
        view(&tmp.1, Some(&selected)).unwrap()["entries"][0]["state"],
        "manual"
    );
    assert_eq!(candidates(&tmp.1, &selected, "不要催我").hints.len(), 1);
    // Passive manager GET and prompt snapshots never trigger recognition.
    for _ in 0..3 {
        let _ = view(&tmp.1, Some(&selected)).unwrap();
        let _ = candidates(&tmp.1, &selected, "困了");
    }
    assert_eq!(mock.calls.load(Ordering::Acquire), 1);
    let revision = load(&tmp.1).unwrap().unwrap().stamp.revision;
    edit(
        &tmp.1,
        "holder",
        Edit {
            expected_revision: revision,
            unique: "room_one".into(),
            enabled: false,
            usage: "不要催我".into(),
            perspective: Perspective::SelfTarget,
        },
        current.clone(),
    )
    .unwrap();
    assert!(candidates(&tmp.1, &selected, "不要催我").hints.is_empty());
    assert!(!recognize_one(make()).await.unwrap());
    assert_eq!(
        mock.calls.load(Ordering::Acquire),
        1,
        "disabling a manual entry starts no paid recognition"
    );
}

#[tokio::test]
async fn failed_facts_stay_pending_with_cooldown_and_revoked_job_never_publishes() {
    let _serial = TEST_LOCK.lock().await;
    crate::install_crypto_provider();
    let mock = Mock::start().await;
    mock.rows.lock().unwrap().truncate(1);
    *mock.response.lock().unwrap() = "invented unstructured prose".into();
    let tmp = TestStore::new("bili-emote-failed");
    let selected = account(&tmp.1);
    let live = Arc::new(AtomicBool::new(true));
    let current: Guard = {
        let live = live.clone();
        Arc::new(move || live.load(Ordering::Acquire))
    };
    catalog::refresh_at(
        tmp.1.clone(),
        "holder".into(),
        selected.clone(),
        current.clone(),
        current.clone(),
        &format!("{}/list", mock.base),
    )
    .await
    .unwrap();
    recognize_one(input(&tmp.1, &selected, &mock, current.clone()))
        .await
        .unwrap();
    let stored = load(&tmp.1).unwrap().unwrap();
    assert!(stored.meanings.is_empty() && stored.entries[0].pending);
    assert!(stored.entries[0].retry_at > crate::storage::now());
    assert_eq!(
        view(&tmp.1, Some(&selected)).unwrap()["entries"][0]["state"],
        "failed"
    );
    assert!(
        !recognize_one(input(&tmp.1, &selected, &mock, current.clone()))
            .await
            .unwrap()
    );
    assert_eq!(mock.calls.load(Ordering::Acquire), 1);
    queue(
        &tmp.1,
        "holder",
        stored.stamp.revision,
        Some("room_one".into()),
        current.clone(),
    )
    .unwrap();
    *mock.response.lock().unwrap() = serde_json::to_string(&facts()).unwrap();
    mock.hold.store(true, Ordering::Release);
    let running = tokio::spawn(recognize_one(input(
        &tmp.1,
        &selected,
        &mock,
        current.clone(),
    )));
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while mock.calls.load(Ordering::Acquire) < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    live.store(false, Ordering::Release);
    mock.release.notify_one();
    assert!(!running.await.unwrap().unwrap());
    assert!(load(&tmp.1).unwrap().unwrap().meanings.is_empty());
    assert!(candidates(&tmp.1, &selected, "困了").hints.is_empty());
}

/// Run alone with --exact --ignored --nocapture: this is a diagnostic probe,
/// not a supported-machine RAM claim or a timing threshold in the test suite.
#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "isolated Linux catalog CPU/RSS measurement"]
async fn bounded_catalog_resource_probe() {
    use std::time::Instant;
    fn rss_kib() -> u64 {
        std::fs::read_to_string("/proc/self/status")
            .unwrap()
            .lines()
            .find_map(|line| {
                line.strip_prefix("VmRSS:")?
                    .split_whitespace()
                    .next()?
                    .parse()
                    .ok()
            })
            .unwrap()
    }
    fn cpu_nanos() -> u128 {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // CLOCK_PROCESS_CPUTIME_ID writes one initialized timespec; no pointer
        // escapes this call. This includes all threads of the isolated process.
        assert_eq!(
            unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut time) },
            0
        );
        time.tv_sec as u128 * 1_000_000_000 + time.tv_nsec as u128
    }
    let _serial = TEST_LOCK.lock().await;
    crate::install_crypto_provider();
    let mock = Mock::start().await;
    let tmp = TestStore::new("bili-emote-resource");
    let selected = account(&tmp.1);
    let current: Guard = Arc::new(|| true);
    mock.rows.lock().unwrap().clear();
    catalog::refresh_at(
        tmp.1.clone(),
        "holder".into(),
        selected.clone(),
        current.clone(),
        current.clone(),
        &format!("{}/list", mock.base),
    )
    .await
    .unwrap();
    let _ = cached(&tmp.1).unwrap();
    let baseline_rss = rss_kib();
    *mock.rows.lock().unwrap() = (0..MAX_ENTRIES)
        .map(|index| (format!("room_{index}"), true))
        .collect();
    catalog::refresh_at(
        tmp.1.clone(),
        "holder".into(),
        selected.clone(),
        current.clone(),
        current.clone(),
        &format!("{}/list", mock.base),
    )
    .await
    .unwrap();
    let store = tmp.1.clone();
    tokio::task::spawn_blocking(move || {
        mutate(&store, "holder", Arc::new(|| true), |record| {
            for (index, entry) in record.entries.iter_mut().enumerate() {
                entry.content_hash = Some(format!("{index:064x}"));
                entry.pending = false;
            }
            for index in 0..MAX_MEANINGS {
                record.remember(
                    format!("{index:064x}"),
                    ImageFacts {
                        visible_text: "看".repeat(160),
                        visual: "猫".repeat(100),
                        suggested_usage: "困".repeat(64),
                        perspective: Perspective::SelfTarget,
                    },
                    index as u64,
                );
            }
            Ok(())
        })
    })
    .await
    .unwrap()
    .unwrap();
    let snapshot = cached(&tmp.1).unwrap().unwrap();
    assert_eq!(
        (snapshot.entries.len(), snapshot.meanings.len()),
        (MAX_ENTRIES, MAX_MEANINGS)
    );
    let encoded_bytes = serde_json::to_vec(snapshot.as_ref()).unwrap().len();
    assert!(encoded_bytes <= MAX_BYTES);
    assert!(Arc::ptr_eq(&snapshot, &cached(&tmp.1).unwrap().unwrap()));
    let native = candidates(&tmp.1, &selected, "困")
        .get(Some("bili0"))
        .unwrap();
    let filled_rss = rss_kib();
    let started = Instant::now();
    let cpu = cpu_nanos();
    for _ in 0..10_000 {
        std::hint::black_box(cached(&tmp.1).unwrap());
    }
    let cache_cpu_ns = cpu_nanos() - cpu;
    let cache_wall_ns = started.elapsed().as_nanos();
    let started = Instant::now();
    let cpu = cpu_nanos();
    for _ in 0..1_000 {
        std::hint::black_box(history(&tmp.1, 77, &native.unique, ""));
        assert!(native.is_current(&tmp.1, &selected));
    }
    let history_send_cpu_ns = cpu_nanos() - cpu;
    let history_send_wall_ns = started.elapsed().as_nanos();
    let started = Instant::now();
    let cpu = cpu_nanos();
    for _ in 0..1_000 {
        std::hint::black_box(candidates(&tmp.1, &selected, "困了准备睡觉"));
    }
    let candidates_cpu_ns = cpu_nanos() - cpu;
    let candidates_wall_ns = started.elapsed().as_nanos();
    let after_rss = rss_kib();
    assert_eq!(mock.calls.load(Ordering::Acquire), 0);
    eprintln!(
        "BILI_EMOTE_RESOURCE {}",
        json!({
            "profile": if cfg!(debug_assertions) { "debug-test" } else { "release-test" },
            "scope": "isolated Linux test process; metadata and semantics only; no vision/decode or machine-minimum claim",
            "entries":snapshot.entries.len(), "meanings":snapshot.meanings.len(), "encoded_bytes":encoded_bytes,
            "rss_kib":{"warmed_empty":baseline_rss,"filled_and_cached":filled_rss,"after_hot_reads":after_rss,
                "filled_delta":filled_rss as i64 - baseline_rss as i64},
            "cached_read":{"iterations":10000,"wall_ns":cache_wall_ns,"process_cpu_ns":cache_cpu_ns},
            "history_and_send_check":{"iterations":1000,"wall_ns":history_send_wall_ns,"process_cpu_ns":history_send_cpu_ns},
            "candidate_selection":{"iterations":1000,"wall_ns":candidates_wall_ns,"process_cpu_ns":candidates_cpu_ns},
            "model_calls":0
        })
    );
}
