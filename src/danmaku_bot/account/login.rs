//! One bounded QR attempt, independent from the main-account setup endpoint.
use super::*;
use crate::plugins::{bilibili, http};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};

const ATTEMPT_SECS: u64 = 300;
const POLL_SECS: u64 = 2;

struct Attempt {
    id: String,
    expires: u64,
    base: u64,
    guard: WriterGuard,
    auth_code: Option<String>,
    ready: Option<(LoginInfo, Identity)>,
    pending: Option<LoginInfo>,
    polling: bool,
    last_poll: u64,
}
static ATTEMPT: LazyLock<Mutex<Option<Attempt>>> = LazyLock::new(|| Mutex::new(None));
struct PollLease(String);
impl Drop for PollLease {
    fn drop(&mut self) {
        if let Some(attempt) = ATTEMPT
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_mut()
            .filter(|a| a.id == self.0)
        {
            attempt.polling = false;
        }
    }
}

pub(super) fn expire() {
    let mut held = ATTEMPT.lock().unwrap_or_else(|p| p.into_inner());
    if held.as_ref().is_some_and(|a| {
        a.expires <= crate::storage::now()
            || a.guard.admission.as_ref().is_some_and(|check| !check())
    }) {
        *held = None;
    }
}

fn fresh_id() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("无法创建登录尝试"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn require_separate_identity(cfg: &Config, identity: &Identity) -> io::Result<()> {
    match positive_uid(&cfg.bililive.credentials.dede_user_id) {
        Some(main) if main != identity.uid => Ok(()),
        Some(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "请使用另一个 B站账号作为弹幕机器人；此二维码扫描的是主账号",
        )),
        None => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "请先完成主账号登录，再绑定独立的弹幕机器人账号",
        )),
    }
}

pub(crate) async fn begin_login(
    store: Arc<Store>,
    cfg: &Config,
    expected: u64,
    admission: AdmissionCheck,
) -> io::Result<Value> {
    let _network = network_slot()?;
    if !crate::cluster::danmaku_bot::takeover_ready(cfg) {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "请先升级全部候选节点，再绑定机器人账号",
        ));
    }
    let guard = WriterGuard::capture(&store, cfg)?.with_admission(admission);
    check_revision(expected, load(&store)?.1)?;
    let id = fresh_id()?;
    let expires = crate::storage::now().saturating_add(ATTEMPT_SECS);
    *ATTEMPT.lock().unwrap_or_else(|p| p.into_inner()) = Some(Attempt {
        id: id.clone(),
        expires,
        base: expected,
        guard,
        auth_code: None,
        ready: None,
        pending: None,
        polling: false,
        last_poll: 0,
    });
    let result = bilibili::get_login_qrcode().await;
    let mut held = ATTEMPT.lock().unwrap_or_else(|p| p.into_inner());
    let attempt = held
        .as_mut()
        .filter(|a| a.id == id && a.expires > crate::storage::now())
        .ok_or_else(conflict)?;
    let (url, auth_code) = result.map_err(|_| io::Error::other("获取二维码失败，请稍后重试"))?;
    if url.len() > 4096 || auth_code.len() > 4096 {
        return Err(invalid());
    }
    attempt.auth_code = Some(auth_code);
    Ok(json!({"attempt_id":id,"qr_url":url,"expires_at":expires,"state":"waiting"}))
}

pub(crate) fn cancel_login(id: &str) -> io::Result<()> {
    let mut held = ATTEMPT.lock().unwrap_or_else(|p| p.into_inner());
    if held.as_ref().is_some_and(|a| a.id == id) {
        *held = None;
    }
    Ok(())
}

pub(crate) async fn poll_login(store: Arc<Store>, id: &str) -> io::Result<Value> {
    let _network = network_slot()?;
    let (code, base, pending) = {
        let mut held = ATTEMPT.lock().unwrap_or_else(|p| p.into_inner());
        let now = crate::storage::now();
        let attempt = held.as_mut().filter(|a| a.id == id).ok_or_else(conflict)?;
        if attempt
            .guard
            .admission
            .as_ref()
            .is_some_and(|check| !check())
        {
            *held = None;
            return Err(conflict());
        }
        if attempt.expires <= now {
            *held = None;
            return Ok(json!({"state":"expired"}));
        }
        if let Some((_, identity)) = &attempt.ready {
            require_separate_identity(&attempt.guard.cfg, identity)?;
            return Ok(json!({"state":"ready", "identity":identity}));
        }
        if attempt.polling || now.saturating_sub(attempt.last_poll) < POLL_SECS {
            return Ok(json!({"state":"waiting"}));
        }
        let code = attempt.auth_code.clone().ok_or_else(conflict)?;
        attempt.polling = true;
        attempt.last_poll = now;
        (code, attempt.base, attempt.pending.clone())
    };
    let lease = PollLease(id.to_string());
    let polled = match pending {
        Some(info) => Ok(bilibili::LoginPoll::Ready(info)),
        None => bilibili::poll_login_info(&code).await,
    };
    let result = match polled {
        Ok(bilibili::LoginPoll::Ready(info)) => {
            {
                let mut held = ATTEMPT.lock().unwrap_or_else(|p| p.into_inner());
                let attempt = held.as_mut().filter(|a| a.id == id).ok_or_else(conflict)?;
                attempt.pending = Some(info.clone());
            }
            let credentials = bilibili::login_credentials(&info).map_err(|_| invalid());
            match credentials {
                Ok(credentials) => match validate_credentials(&credentials).await {
                    Validation::Valid(identity) if info.token_info.mid == identity.uid => {
                        Ok(Some((info, identity)))
                    }
                    Validation::Invalid => Err(io::Error::other("扫码账号登录失效，请重新扫码")),
                    _ => Err(io::Error::other("暂未确认扫码账号身份，请稍后重试")),
                },
                Err(error) => Err(error),
            }
        }
        Ok(bilibili::LoginPoll::Waiting) => Ok(None),
        Ok(bilibili::LoginPoll::Expired) => {
            Err(io::Error::new(io::ErrorKind::TimedOut, "二维码已过期"))
        }
        Err(_) => Err(io::Error::other("暂时无法确认扫码状态，请稍后重试")),
    };
    drop(lease);
    let mut held = ATTEMPT.lock().unwrap_or_else(|p| p.into_inner());
    let attempt = held
        .as_mut()
        .filter(|a| a.id == id && a.expires > crate::storage::now())
        .ok_or_else(conflict)?;
    check_revision(base, load(&store)?.1)?;
    if result
        .as_ref()
        .is_err_and(|e| e.kind() == io::ErrorKind::TimedOut)
    {
        *held = None;
        return Ok(json!({"state":"expired"}));
    }
    match result? {
        Some(ready) => {
            let identity = ready.1.clone();
            require_separate_identity(&attempt.guard.cfg, &identity)?;
            attempt.ready = Some(ready);
            attempt.pending = None;
            Ok(json!({"state":"ready","identity":identity}))
        }
        None => Ok(json!({"state":"waiting"})),
    }
}

pub(crate) async fn commit_login(store: Arc<Store>, id: String, expected: u64) -> io::Result<u64> {
    tokio::task::spawn_blocking(move || {
        // Serialize cancel/replace through the whole commit. A cancellation
        // admitted before this lock wins; a completed commit is not undone.
        let mut held = ATTEMPT.lock().unwrap_or_else(|p| p.into_inner());
        let attempt = held
            .as_ref()
            .filter(|a| a.id == id && a.expires > crate::storage::now())
            .ok_or_else(conflict)?;
        check_revision(expected, attempt.base)?;
        let (login, identity) = attempt.ready.clone().ok_or_else(conflict)?;
        let guard = attempt.guard.clone();
        let revision = store.transaction(move |tx| {
            guard.check(tx)?;
            require_separate_identity(&guard.cfg, &identity)?;
            if !crate::cluster::danmaku_bot::takeover_ready(&guard.cfg) {
                return Err(conflict());
            }
            let (old, revision) = parse(tx.read(RECORD)?)?;
            check_revision(expected, revision)?;
            let now = crate::storage::now();
            let saved_login = login.clone();
            let saved_identity = identity.clone();
            let record = Record {
                stamp: old.stamp.next(&guard.node)?,
                generation: old.generation.checked_add(1).ok_or_else(invalid)?,
                credential_revision: old.credential_revision.checked_add(1).ok_or_else(invalid)?,
                identity: Some(identity),
                login: Some(login),
                health: Health::Valid,
                checked_at: now,
                refreshed_at: now,
            };
            record.validate()?;
            let revision =
                tx.write(RECORD, serde_json::to_value(record).map_err(|_| invalid())?)?;
            crate::bilibili_accounts::sync_role_login_tx(
                tx,
                crate::bilibili_accounts::Role::Bot,
                saved_login,
                Some(saved_identity.name),
                None,
            )?;
            Ok(revision)
        })?;
        *held = None;
        Ok(revision)
    })
    .await
    .map_err(|_| invalid())?
}

pub(super) enum Validation {
    Valid(Identity),
    Invalid,
    Unavailable,
}

pub(super) fn parse_validation(value: &Value, expected_uid: u64) -> Validation {
    if value["code"].as_i64() == Some(-101)
        || (value["code"].as_i64() == Some(0) && value["data"]["isLogin"].as_bool() == Some(false))
    {
        return Validation::Invalid;
    }
    let data = &value["data"];
    let uid = data["mid"].as_u64().filter(|id| *id > 0);
    if value["code"].as_i64() != Some(0)
        || data["isLogin"].as_bool() != Some(true)
        || uid != Some(expected_uid)
    {
        return Validation::Unavailable;
    }
    let name: String = data["uname"]
        .as_str()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    Validation::Valid(Identity {
        uid: expected_uid,
        name,
    })
}

pub(super) async fn validate_credentials(credentials: &Credentials) -> Validation {
    let Some(uid) = positive_uid(&credentials.dede_user_id) else {
        return Validation::Invalid;
    };
    let Ok(client) = http::pooled_client(None) else {
        return Validation::Unavailable;
    };
    let cookie = format!(
        "SESSDATA={}; bili_jct={}; DedeUserID={}; buvid3={}",
        credentials.sessdata, credentials.bili_jct, credentials.dede_user_id, credentials.buvid3
    );
    let result = async {
        let response = client
            .get("https://api.bilibili.com/x/web-interface/nav")
            .header("Cookie", cookie)
            .header("Referer", "https://www.bilibili.com/")
            .timeout(Duration::from_secs(8))
            .send()
            .await
            .map_err(|_| ())?;
        if !response.status().is_success() {
            return Err(());
        }
        let bytes = http::response_bytes_limited(response, 64 * 1024)
            .await
            .map_err(|_| ())?;
        serde_json::from_slice::<Value>(&bytes).map_err(|_| ())
    }
    .await;
    match result {
        Ok(value) => parse_validation(&value, uid),
        Err(_) => Validation::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::test_support::TestStore;
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn install(store: &Store, id: &str, base: u64, admission: AdmissionCheck) {
        let record = super::super::tests::record();
        *ATTEMPT.lock().unwrap_or_else(|p| p.into_inner()) = Some(Attempt {
            id: id.into(),
            expires: crate::storage::now() + 300,
            base,
            guard: WriterGuard::capture(store, &super::super::tests::config())
                .unwrap()
                .with_admission(admission),
            auth_code: Some("synthetic-code".into()),
            ready: Some((record.login.unwrap(), record.identity.unwrap())),
            pending: None,
            polling: false,
            last_poll: 0,
        });
    }

    #[tokio::test]
    async fn cancelled_replaced_and_stale_qr_commits_cannot_bind() {
        let _lock = LOCK.lock().await;
        let temp = TestStore::new("bili-qr-cas");
        install(&temp.1, "first", 0, Arc::new(|| true));
        cancel_login("first").unwrap();
        assert_eq!(
            commit_login(temp.1.clone(), "first".into(), 0)
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        install(&temp.1, "second", 0, Arc::new(|| true));
        install(&temp.1, "third", 0, Arc::new(|| true));
        assert!(commit_login(temp.1.clone(), "second".into(), 0)
            .await
            .is_err());
        assert!(load(&temp.1).unwrap().0.login.is_none());
        commit_login(temp.1.clone(), "third".into(), 0)
            .await
            .unwrap();
        let (record, revision) = load(&temp.1).unwrap();
        assert_eq!(record.identity.unwrap().uid, 222);
        install(&temp.1, "stale", revision, Arc::new(|| true));
        clear(
            &temp.1,
            revision,
            WriterGuard::capture(&temp.1, &super::super::tests::config()).unwrap(),
        )
        .unwrap();
        assert_eq!(
            commit_login(temp.1.clone(), "stale".into(), revision)
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(load(&temp.1).unwrap().0.login.is_none());
        cancel_login("stale").unwrap();
    }

    #[tokio::test]
    async fn browser_authority_is_rechecked_inside_the_eventual_commit() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let _lock = LOCK.lock().await;
        let temp = TestStore::new("bili-qr-admission");
        let allowed = Arc::new(AtomicBool::new(true));
        let check = allowed.clone();
        install(
            &temp.1,
            "revoked",
            0,
            Arc::new(move || check.load(Ordering::Acquire)),
        );
        let (entered_tx, entered) = tokio::sync::oneshot::channel();
        let (release_tx, release) = std::sync::mpsc::channel();
        let store = temp.1.clone();
        let blocker = tokio::task::spawn_blocking(move || {
            store.transaction(move |_| {
                entered_tx.send(()).unwrap();
                release.recv().unwrap();
                Ok(())
            })
        });
        entered.await.unwrap();
        let store = temp.1.clone();
        let committing =
            tokio::spawn(async move { commit_login(store, "revoked".into(), 0).await });
        allowed.store(false, Ordering::Release);
        release_tx.send(()).unwrap();
        blocker.await.unwrap().unwrap();
        assert_eq!(
            committing.await.unwrap().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(load(&temp.1).unwrap().0.login.is_none());
        cancel_login("revoked").unwrap();
    }

    #[tokio::test]
    async fn replacing_main_account_retires_the_pending_bot_login() {
        let _lock = LOCK.lock().await;
        let temp = TestStore::new("bili-qr-main-replaced");
        install(&temp.1, "before-main-replacement", 0, Arc::new(|| true));
        // Main login commits cookies independently of config.json. The queued
        // bot attempt must not trust its previously captured broadcaster UID.
        temp.1
            .write(
                "cookies.json",
                serde_json::json!({
                    "cookie_info":{"cookies":[{"name":"DedeUserID","value":"222"}]}
                }),
            )
            .unwrap();
        assert_eq!(
            commit_login(temp.1.clone(), "before-main-replacement".into(), 0)
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock,
        );
        assert!(load(&temp.1).unwrap().0.login.is_none());
        cancel_login("before-main-replacement").unwrap();
    }

    #[tokio::test]
    async fn broadcaster_identity_is_rejected_in_preview_and_commit() {
        let _lock = LOCK.lock().await;
        let temp = TestStore::new("bili-qr-distinct-account");
        install(&temp.1, "main-account", 0, Arc::new(|| true));
        {
            let mut held = ATTEMPT.lock().unwrap();
            let attempt = held.as_mut().unwrap();
            attempt.ready.as_mut().unwrap().1.uid = 111;
        }
        let error = poll_login(temp.1.clone(), "main-account")
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("主账号"));
        assert_eq!(
            commit_login(temp.1.clone(), "main-account".into(), 0)
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput,
        );
        assert!(load(&temp.1).unwrap().0.login.is_none());
        cancel_login("main-account").unwrap();
    }
}
