//! Bounded QR login attempts for saved Bilibili accounts.

use super::*;
use std::sync::{LazyLock, Mutex};

const LOGIN_ATTEMPT_SECS: u64 = 180;

struct LoginAttempt {
    id: String,
    auth_code: Option<String>,
    expires_at: u64,
    base_revision: u64,
    last_poll: u64,
    polling: bool,
    ready: Option<NewAccount>,
    admission: AdmissionCheck,
}

static LOGIN_ATTEMPT: LazyLock<Mutex<Option<LoginAttempt>>> = LazyLock::new(|| Mutex::new(None));

fn new_attempt_id() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("无法创建登录尝试"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub(crate) async fn begin_login(
    store: Arc<Store>,
    expected_revision: u64,
    admission: AdmissionCheck,
) -> io::Result<Value> {
    if store.revision(RECORD)?.unwrap_or(0) != expected_revision {
        return Err(conflict());
    }
    let id = new_attempt_id()?;
    let expires_at = crate::storage::now().saturating_add(LOGIN_ATTEMPT_SECS);
    {
        let mut held = LOGIN_ATTEMPT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if held.as_ref().is_some_and(|attempt| {
            attempt.expires_at > crate::storage::now() && (attempt.admission)()
        }) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "已有 Bilibili 登录正在进行",
            ));
        }
        *held = Some(LoginAttempt {
            id: id.clone(),
            auth_code: None,
            expires_at,
            base_revision: expected_revision,
            last_poll: 0,
            polling: false,
            ready: None,
            admission,
        });
    }
    let qr_result = crate::plugins::bilibili::get_login_qrcode().await;
    let (qr_url, auth_code) = match qr_result {
        Ok(result) => result,
        Err(_) => {
            clear_attempt_if_current(&id);
            return Err(io::Error::other("获取 Bilibili 登录二维码失败"));
        }
    };
    let qr_image = match crate::webui::api::qr_code_data_url(&qr_url) {
        Ok(image) => image,
        Err(_) => {
            clear_attempt_if_current(&id);
            return Err(io::Error::other("生成 Bilibili 登录二维码失败"));
        }
    };
    let mut held = LOGIN_ATTEMPT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let attempt = held
        .as_mut()
        .filter(|attempt| {
            attempt.id == id && attempt.expires_at > crate::storage::now() && (attempt.admission)()
        })
        .ok_or_else(conflict)?;
    attempt.auth_code = Some(auth_code);
    Ok(json!({"attempt_id":id,"qr_image":qr_image,"expires_at":expires_at}))
}

fn clear_attempt_if_current(id: &str) {
    let mut held = LOGIN_ATTEMPT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if held.as_ref().is_some_and(|attempt| attempt.id == id) {
        *held = None;
    }
}

struct PollLease(String);

impl Drop for PollLease {
    fn drop(&mut self) {
        if let Some(attempt) = LOGIN_ATTEMPT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_mut()
            .filter(|attempt| attempt.id == self.0)
        {
            attempt.polling = false;
        }
    }
}

pub(crate) async fn poll_login(store: &Store, id: &str) -> io::Result<Value> {
    let (auth_code, base_revision) = {
        let mut held = LOGIN_ATTEMPT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let attempt = held
            .as_mut()
            .filter(|attempt| attempt.id == id)
            .ok_or_else(conflict)?;
        if attempt.expires_at <= crate::storage::now() {
            *held = None;
            return Ok(json!({"state":"expired"}));
        }
        if !(attempt.admission)() {
            *held = None;
            return Err(conflict());
        }
        if store.revision(RECORD)?.unwrap_or(0) != attempt.base_revision {
            *held = None;
            return Err(conflict());
        }
        if let Some(account) = &attempt.ready {
            return Ok(json!({
                "state":"ready",
                "identity":{"uid":account.uid,"name":account.name},
            }));
        }
        if attempt.polling || attempt.auth_code.is_none() {
            return Ok(json!({"state":"waiting"}));
        }
        let now = crate::storage::now();
        if now.saturating_sub(attempt.last_poll) < 2 {
            return Ok(json!({"state":"waiting"}));
        }
        attempt.last_poll = now;
        attempt.polling = true;
        (
            attempt.auth_code.clone().ok_or_else(conflict)?,
            attempt.base_revision,
        )
    };
    let _lease = PollLease(id.to_owned());
    let result = crate::plugins::bilibili::poll_login_info(&auth_code)
        .await
        .map_err(|_| io::Error::other("暂时无法确认 Bilibili 扫码状态"))?;
    match result {
        crate::plugins::bilibili::LoginPoll::Waiting => Ok(json!({"state":"waiting"})),
        crate::plugins::bilibili::LoginPoll::Expired => {
            let mut held = LOGIN_ATTEMPT
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if held.as_ref().is_some_and(|attempt| attempt.id == id) {
                *held = None;
            }
            Ok(json!({"state":"expired"}))
        }
        crate::plugins::bilibili::LoginPoll::Ready(login) => {
            let credentials = crate::plugins::bilibili::login_credentials(&login)
                .map_err(|_| invalid("Bilibili 登录信息无效"))?;
            let uid = bot_account::positive_uid(&credentials.dede_user_id)
                .ok_or_else(|| invalid("Bilibili 扫码账号身份无效"))?;
            if login.token_info.mid != uid {
                return Err(invalid("Bilibili 扫码账号身份不一致"));
            }
            let profile = crate::plugins::get_bili_profile(&credentials).await;
            let name = normalize_name(
                profile
                    .uname
                    .unwrap_or_else(|| format!("Bilibili 账号 {uid}")),
                uid,
            );
            let account = NewAccount { uid, name, login };
            let mut held = LOGIN_ATTEMPT
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let attempt = held
                .as_mut()
                .filter(|attempt| {
                    attempt.id == id
                        && attempt.expires_at > crate::storage::now()
                        && (attempt.admission)()
                })
                .ok_or_else(conflict)?;
            if store.revision(RECORD)?.unwrap_or(0) != base_revision
                || attempt.base_revision != base_revision
            {
                *held = None;
                return Err(conflict());
            }
            attempt.ready = Some(account.clone());
            Ok(json!({"state":"ready","identity":{"uid":account.uid,"name":account.name}}))
        }
    }
}

pub(crate) fn ready_login(
    store: &Store,
    id: &str,
    expected_revision: u64,
) -> io::Result<NewAccount> {
    let held = LOGIN_ATTEMPT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let attempt = held
        .as_ref()
        .filter(|attempt| {
            attempt.id == id && attempt.expires_at > crate::storage::now() && (attempt.admission)()
        })
        .ok_or_else(conflict)?;
    if attempt.base_revision != expected_revision
        || store.revision(RECORD)?.unwrap_or(0) != expected_revision
    {
        return Err(conflict());
    }
    attempt.ready.clone().ok_or_else(conflict)
}

pub(crate) fn commit_login(
    store: &Store,
    id: &str,
    expected_revision: u64,
    bot_update: Option<(bot_account::WriterGuard, u64)>,
    admission: AdmissionCheck,
) -> io::Result<u64> {
    // Serialize cancellation through the storage commit. A cancellation which
    // won this lock prevents a later save, including a disconnected request.
    let mut held = LOGIN_ATTEMPT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let attempt = held
        .as_ref()
        .filter(|attempt| {
            attempt.id == id && attempt.expires_at > crate::storage::now() && (attempt.admission)()
        })
        .ok_or_else(conflict)?;
    if attempt.base_revision != expected_revision {
        return Err(conflict());
    }
    let account = attempt.ready.clone().ok_or_else(conflict)?;
    let initial_admission = attempt.admission.clone();
    let admission = Arc::new(move || initial_admission() && admission());
    let revision = save_account(store, expected_revision, account, bot_update, admission)?;
    *held = None;
    Ok(revision)
}

pub(crate) fn cancel_login(id: &str) {
    let mut held = LOGIN_ATTEMPT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if held.as_ref().is_some_and(|attempt| attempt.id == id) {
        *held = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::test_support::TestStore;
    use std::sync::atomic::{AtomicBool, Ordering};

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn install(id: &str, revision: u64, admission: AdmissionCheck) {
        *LOGIN_ATTEMPT.lock().unwrap() = Some(LoginAttempt {
            id: id.into(),
            auth_code: None,
            expires_at: crate::storage::now() + LOGIN_ATTEMPT_SECS,
            base_revision: revision,
            last_poll: 0,
            polling: false,
            ready: Some(NewAccount {
                uid: 222,
                name: "Fixture account".into(),
                login: super::super::tests::login(222, "qr-fixture"),
            }),
            admission,
        });
    }

    #[test]
    fn cancelled_replaced_and_stale_attempts_cannot_commit() {
        let _lock = TEST_LOCK.lock().unwrap();
        let temp = TestStore::new("accounts-qr-cas");
        let revision = initialize(&temp.1, None).unwrap();
        install("cancelled", revision, Arc::new(|| true));
        cancel_login("cancelled");
        assert!(commit_login(&temp.1, "cancelled", revision, None, Arc::new(|| true)).is_err());
        install("replaced", revision, Arc::new(|| true));
        install("current", revision, Arc::new(|| true));
        assert!(commit_login(&temp.1, "replaced", revision, None, Arc::new(|| true)).is_err());
        let saved_revision =
            commit_login(&temp.1, "current", revision, None, Arc::new(|| true)).unwrap();
        assert_eq!(
            public_snapshot(&temp.1).unwrap()["accounts"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        install("stale", revision, Arc::new(|| true));
        assert!(commit_login(&temp.1, "stale", revision, None, Arc::new(|| true)).is_err());
        assert_eq!(temp.1.revision(RECORD).unwrap(), Some(saved_revision));
        cancel_login("stale");
    }

    #[test]
    fn revoking_the_starting_session_retires_ready_login() {
        let _lock = TEST_LOCK.lock().unwrap();
        let temp = TestStore::new("accounts-qr-admission");
        let revision = initialize(&temp.1, None).unwrap();
        let authorized = Arc::new(AtomicBool::new(true));
        let current = authorized.clone();
        install(
            "revoked",
            revision,
            Arc::new(move || current.load(Ordering::Acquire)),
        );
        assert!(ready_login(&temp.1, "revoked", revision).is_ok());
        authorized.store(false, Ordering::Release);
        assert!(commit_login(&temp.1, "revoked", revision, None, Arc::new(|| true)).is_err());
        assert!(public_snapshot(&temp.1).unwrap()["accounts"]
            .as_array()
            .unwrap()
            .is_empty());
        cancel_login("revoked");
    }
}
