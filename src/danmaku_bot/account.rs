//! Independent encrypted Bili account slot. No operation writes main cookies.
mod login;
#[cfg(test)]
mod tests;
pub(crate) use login::{begin_login, cancel_login, commit_login, poll_login};

use crate::config::{Config, Credentials};
use crate::plugins::bilibili::LoginInfo;
use crate::storage::{Document, Store, Transaction};
use serde::{Deserialize, Serialize};
use std::{
    io,
    sync::{LazyLock, Mutex},
};

pub(crate) const RECORD: &str = "bilibili-bot-account-v1";
const MAX_RECORD_BYTES: usize = 32 * 1024;
static NETWORK: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
pub(crate) type AdmissionCheck = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;
fn network_slot() -> io::Result<tokio::sync::SemaphorePermit<'static>> {
    NETWORK.try_acquire().map_err(|_| {
        io::Error::new(
            io::ErrorKind::WouldBlock,
            "账号检查或登录正在进行，请稍后重试",
        )
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Health {
    #[default]
    Unknown,
    Valid,
    Invalid,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Identity {
    pub uid: u64,
    pub name: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub stamp: super::sync::Stamp,
    pub generation: u64,
    pub credential_revision: u64,
    pub identity: Option<Identity>,
    pub login: Option<LoginInfo>,
    pub health: Health,
    pub checked_at: u64,
    pub refreshed_at: u64,
}

impl std::fmt::Debug for Record {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Record")
            .field("stamp", &self.stamp)
            .field("generation", &self.generation)
            .field("configured", &self.login.is_some())
            .field("health", &self.health)
            .finish_non_exhaustive()
    }
}

impl Record {
    pub(crate) fn validate(&self) -> io::Result<()> {
        let bytes = serde_json::to_vec(self).map_err(|_| invalid())?;
        if bytes.len() > MAX_RECORD_BYTES {
            return Err(invalid());
        }
        match (&self.login, &self.identity) {
            (None, None) if self.health == Health::Unknown => Ok(()),
            (Some(login), Some(identity))
                if identity.uid > 0
                    && identity.name.len() <= 256
                    && self.generation > 0
                    && self.credential_revision > 0 =>
            {
                let creds =
                    crate::plugins::bilibili::login_credentials(login).map_err(|_| invalid())?;
                if positive_uid(&creds.dede_user_id) != Some(identity.uid)
                    || login.token_info.mid != identity.uid
                {
                    return Err(invalid());
                }
                Ok(())
            }
            _ => Err(invalid()),
        }
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "弹幕机器人账号记录不可用")
}
pub(crate) fn conflict() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "状态已变化，请刷新后重试")
}
pub(crate) fn check_revision(expected: u64, current: u64) -> io::Result<()> {
    if expected == current {
        Ok(())
    } else {
        Err(conflict())
    }
}
pub(crate) fn positive_uid(raw: &str) -> Option<u64> {
    raw.parse::<u64>().ok().filter(|id| *id > 0)
}

pub(crate) fn parse(doc: Option<Document>) -> io::Result<(Record, u64)> {
    match doc {
        None => Ok((Record::default(), 0)),
        Some(doc) if doc.value.is_null() => Ok((Record::default(), doc.revision)),
        Some(doc) => {
            let record: Record = serde_json::from_value(doc.value).map_err(|_| invalid())?;
            record.validate()?;
            Ok((record, doc.revision))
        }
    }
}

pub(crate) fn load(store: &Store) -> io::Result<(Record, u64)> {
    parse(store.read(RECORD)?)
}

/// Captures membership and config revisions before remote work; rechecks inside COMMIT.
#[derive(Clone)]
pub(crate) struct WriterGuard {
    cfg: Config,
    membership: crate::notify::openid_sync::MemberGuard,
    config_revision: Option<u64>,
    main_revision: Option<u64>,
    accounts_revision: Option<u64>,
    pub node: String,
    admission: Option<AdmissionCheck>,
}

impl WriterGuard {
    pub(crate) fn with_admission(mut self, check: AdmissionCheck) -> Self {
        self.admission = Some(check);
        self
    }

    pub(crate) fn config(&self) -> &Config {
        &self.cfg
    }

    pub(crate) fn capture(store: &Store, cfg: &Config) -> io::Result<Self> {
        if (cfg.snapshot.is_some() && !crate::config::config_is_current(cfg))
            || !crate::cluster::local_monitoring_allowed(cfg)
            || !super::sync::ready(cfg)
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "请在当前活跃节点完成账号设置，或等待同步完成",
            ));
        }
        let node = cfg.cluster.node_id.clone();
        let docs = store.read_many(&[
            "config.json",
            "cookies.json",
            crate::bilibili_accounts::RECORD,
        ])?;
        Ok(Self {
            cfg: cfg.clone(),
            membership: crate::notify::openid_sync::MemberGuard::capture(store, &node, None)?,
            config_revision: docs.get("config.json").map(|doc| doc.revision),
            main_revision: docs.get("cookies.json").map(|doc| doc.revision),
            accounts_revision: docs
                .get(crate::bilibili_accounts::RECORD)
                .map(|doc| doc.revision),
            node,
            admission: None,
        })
    }

    pub(crate) fn check(&self, tx: &Transaction<'_>) -> io::Result<()> {
        self.membership.check(tx)?;
        if self.admission.as_ref().is_some_and(|check| !check()) {
            return Err(conflict());
        }
        if tx.revision("config.json")? != self.config_revision
            || tx.revision("cookies.json")? != self.main_revision
            || tx.revision(crate::bilibili_accounts::RECORD)? != self.accounts_revision
            || (self.cfg.snapshot.is_some() && !crate::config::config_is_current(&self.cfg))
            || !crate::cluster::local_monitoring_allowed(&self.cfg)
            || !super::sync::ready(&self.cfg)
        {
            return Err(conflict());
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub(crate) struct AccountSnapshot {
    pub room_id: u64,
    pub broadcaster_uid: Option<u64>,
    pub uid: u64,
    pub credentials: Credentials,
    pub dedicated: bool,
    pub generation: u64,
    pub credential_revision: u64,
    main_revision: Option<u64>,
    validation_stamp: super::sync::Stamp,
    pub(crate) local_epoch: u64,
    local_health: std::sync::Arc<Mutex<LocalHealth>>,
    observed_revisions: std::sync::Arc<Mutex<[Option<u64>; 3]>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct InvalidKey {
    generation: u64,
    credential_revision: u64,
    uid: u64,
    validation_stamp: super::sync::Stamp,
}
/// One process-local rejection can precede the active writer's committed copy.
/// Epochs retire every captured job permanently, even if no guard was polled
/// while the account was invalid. No rejected-key history is retained.
#[derive(Debug, Default)]
struct LocalHealth {
    epoch: u64,
    invalid: Option<InvalidKey>,
}
static LOCAL_HEALTH: LazyLock<std::sync::Arc<Mutex<LocalHealth>>> =
    LazyLock::new(|| std::sync::Arc::new(Mutex::new(LocalHealth::default())));

impl LocalHealth {
    fn retire(&mut self) -> io::Result<()> {
        self.epoch = self.epoch.checked_add(1).ok_or_else(invalid)?;
        Ok(())
    }

    fn observe(&mut self, record: &Record) -> io::Result<bool> {
        if let Some(key) = &self.invalid {
            if record.stamp > key.validation_stamp {
                self.retire()?;
                self.invalid = None;
            } else if !key.matches(record) {
                // A reader captured an older document before the rejection.
                return Err(conflict());
            }
        }
        Ok(self.invalid.is_some())
    }
}

impl InvalidKey {
    fn matches(&self, record: &Record) -> bool {
        record.generation == self.generation
            && record.credential_revision == self.credential_revision
            && record.identity.as_ref().map(|i| i.uid) == Some(self.uid)
            && record.stamp == self.validation_stamp
    }
}

impl AccountSnapshot {
    pub(crate) fn learning_allowed(&self, policy: &super::policy::Policy, cfg: &Config) -> bool {
        super::sync::ready(cfg)
            && policy.learning_enabled()
            && (self.dedicated
                || policy.effective_mode() == crate::notify::config::AssistantMode::Learn)
    }

    fn key(&self) -> InvalidKey {
        InvalidKey {
            generation: self.generation,
            credential_revision: self.credential_revision,
            uid: self.uid,
            validation_stamp: self.validation_stamp.clone(),
        }
    }

    pub(crate) fn is_current(&self, cfg: &Config) -> bool {
        crate::storage::global().is_ok_and(|store| self.is_current_in(&store, cfg))
    }

    pub(crate) fn is_current_in(&self, store: &Store, cfg: &Config) -> bool {
        if (cfg.snapshot.is_some() && !crate::config::config_is_current(cfg))
            || self.room_id != cfg.bililive.room as u64
            || self.broadcaster_uid != positive_uid(&cfg.bililive.credentials.dede_user_id)
            || self
                .local_health
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .epoch
                != self.local_epoch
            || (self.dedicated && !super::sync::ready(cfg))
        {
            return false;
        }
        let mut revisions = self
            .observed_revisions
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let changed = match store
            .read_many_if_changed(&[RECORD, "cookies.json", "config.json"], Some(&revisions))
        {
            Ok(None) => return true,
            Ok(Some(snapshot)) => snapshot,
            Err(_) => return false,
        };
        let current = selected_from(cfg, &changed.documents, &self.local_health)
            .ok()
            .flatten()
            .is_some_and(|now| {
                self.room_id == now.room_id
                    && self.broadcaster_uid == now.broadcaster_uid
                    && self.uid == now.uid
                    && self.dedicated == now.dedicated
                    && self.generation == now.generation
                    && self.credential_revision == now.credential_revision
                    && self.main_revision == now.main_revision
                    && self.local_epoch == now.local_epoch
            });
        if current {
            *revisions = changed.revisions;
        }
        current
    }
}

pub(crate) fn snapshot(cfg: &Config) -> io::Result<Option<AccountSnapshot>> {
    snapshot_from(crate::storage::global()?.as_ref(), cfg)
}

pub(crate) fn snapshot_from(store: &Store, cfg: &Config) -> io::Result<Option<AccountSnapshot>> {
    let docs = store.read_many(&[RECORD, "cookies.json", "config.json"])?;
    selected_from(cfg, &docs, &LOCAL_HEALTH)
}

fn selected_from(
    cfg: &Config,
    docs: &std::collections::HashMap<String, Document>,
    local_health: &std::sync::Arc<Mutex<LocalHealth>>,
) -> io::Result<Option<AccountSnapshot>> {
    if cfg.snapshot.is_some() && !crate::config::config_is_current(cfg) {
        return Ok(None);
    }
    let observed_revisions = std::sync::Arc::new(Mutex::new(
        [RECORD, "cookies.json", "config.json"].map(|name| docs.get(name).map(|d| d.revision)),
    ));
    let Ok(room_id) = u64::try_from(cfg.bililive.room) else {
        return Ok(None);
    };
    if room_id == 0 {
        return Ok(None);
    }
    if docs
        .get("config.json")
        .and_then(|d| d.value.pointer("/bililive/room"))
        .and_then(serde_json::Value::as_i64)
        .is_some_and(|room| room != cfg.bililive.room as i64)
    {
        return Ok(None);
    }
    let (record, _) = parse(docs.get(RECORD).cloned())?;
    let broadcaster_uid = positive_uid(&cfg.bililive.credentials.dede_user_id);
    let main_revision = docs.get("cookies.json").map(|d| d.revision);
    let (invalid, local_epoch) = {
        let mut local = local_health.lock().unwrap_or_else(|p| p.into_inner());
        (local.observe(&record)?, local.epoch)
    };
    if record.login.is_some() && record.health != Health::Invalid && !invalid {
        if record.health != Health::Valid || !super::sync::ready(cfg) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "弹幕机器人账号等待验证或同步",
            ));
        }
        let login = record.login.as_ref().ok_or_else(invalid_record)?;
        let credentials =
            crate::plugins::bilibili::login_credentials(login).map_err(|_| invalid_record())?;
        let uid = positive_uid(&credentials.dede_user_id).ok_or_else(invalid_record)?;
        return Ok(Some(AccountSnapshot {
            room_id,
            broadcaster_uid,
            uid,
            credentials,
            dedicated: true,
            generation: record.generation,
            credential_revision: record.credential_revision,
            main_revision,
            validation_stamp: record.stamp,
            local_epoch,
            local_health: std::sync::Arc::clone(local_health),
            observed_revisions,
        }));
    }
    let Some(uid) = broadcaster_uid else {
        return Ok(None);
    };
    if cfg.bililive.credentials.sessdata.is_empty() || cfg.bililive.credentials.bili_jct.is_empty()
    {
        return Ok(None);
    }
    Ok(Some(AccountSnapshot {
        room_id,
        broadcaster_uid,
        uid,
        credentials: cfg.bililive.credentials.clone(),
        dedicated: false,
        generation: record.generation,
        credential_revision: main_revision.unwrap_or(0),
        main_revision,
        validation_stamp: record.stamp,
        local_epoch,
        local_health: std::sync::Arc::clone(local_health),
        observed_revisions,
    }))
}

fn invalid_record() -> io::Error {
    invalid()
}

pub(crate) fn clear(store: &Store, expected: u64, guard: WriterGuard) -> io::Result<u64> {
    store.transaction(move |tx| {
        let revision = clear_tx(tx, expected, guard.clone())?;
        crate::bilibili_accounts::clear_bot_tx(tx)?;
        Ok(revision)
    })
}

pub(crate) fn assign_saved_tx(
    tx: &mut Transaction<'_>,
    expected: u64,
    guard: WriterGuard,
    login: LoginInfo,
    identity: Identity,
    verified: bool,
) -> io::Result<u64> {
    guard.check(tx)?;
    if positive_uid(&guard.config().bililive.credentials.dede_user_id) == Some(identity.uid) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "直播间助手账号须与转播账号使用不同的 Bilibili UID",
        ));
    }
    if !crate::cluster::danmaku_bot::takeover_ready(guard.config()) {
        return Err(conflict());
    }
    let (old, revision) = parse(tx.read(RECORD)?)?;
    check_revision(expected, revision)?;
    let now = crate::storage::now();
    let record = Record {
        stamp: old.stamp.next(&guard.node)?,
        generation: old.generation.checked_add(1).ok_or_else(invalid)?,
        credential_revision: old.credential_revision.checked_add(1).ok_or_else(invalid)?,
        identity: Some(identity),
        login: Some(login),
        health: if verified {
            Health::Valid
        } else {
            Health::Unknown
        },
        checked_at: if verified { now } else { 0 },
        refreshed_at: now,
    };
    record.validate()?;
    tx.write(RECORD, serde_json::to_value(record).map_err(|_| invalid())?)
}

pub(crate) fn clear_tx(
    tx: &mut Transaction<'_>,
    expected: u64,
    guard: WriterGuard,
) -> io::Result<u64> {
    guard.check(tx)?;
    let (old, revision) = parse(tx.read(RECORD)?)?;
    check_revision(expected, revision)?;
    let record = Record {
        stamp: old.stamp.next(&guard.node)?,
        generation: old.generation.checked_add(1).ok_or_else(invalid)?,
        credential_revision: old.credential_revision.checked_add(1).ok_or_else(invalid)?,
        ..Record::default()
    };
    tx.write(RECORD, serde_json::to_value(record).map_err(|_| invalid())?)
}

fn invalidate_local(store: &Store, snapshot: &AccountSnapshot) -> io::Result<bool> {
    if !snapshot.dedicated {
        return Ok(false);
    }
    let mut local = snapshot
        .local_health
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let (current, _) = load(store)?;
    let key = snapshot.key();
    if !key.matches(&current) || local.invalid.as_ref() == Some(&key) {
        return Ok(false);
    }
    local.retire()?;
    local.invalid = Some(key);
    Ok(true)
}

fn commit_invalid(store: &Store, key: InvalidKey, guard: WriterGuard) -> io::Result<()> {
    store.transaction(move |tx| {
        guard.check(tx)?;
        let (mut record, _) = parse(tx.read(RECORD)?)?;
        if !key.matches(&record) {
            return Err(conflict());
        }
        if record.health == Health::Invalid {
            return Ok(());
        }
        record.generation = record.generation.checked_add(1).ok_or_else(invalid)?;
        record.health = Health::Invalid;
        record.checked_at = crate::storage::now();
        record.stamp = record.stamp.next(&guard.node)?;
        crate::bilibili_accounts::sync_bot_record_tx(tx, &record)?;
        tx.write(RECORD, serde_json::to_value(record).map_err(|_| invalid())?)?;
        Ok(())
    })
}

pub(crate) async fn mark_invalid(snapshot: &AccountSnapshot) -> io::Result<()> {
    let store = crate::storage::global()?;
    if !invalidate_local(&store, snapshot)? {
        return Ok(());
    }
    let cfg = crate::config::load_config().await.map_err(|_| invalid())?;
    let Ok(guard) = WriterGuard::capture(&store, &cfg) else {
        return Ok(());
    };
    let key = snapshot.key();
    tokio::task::spawn_blocking(move || commit_invalid(&store, key, guard))
        .await
        .map_err(|_| invalid())?
}

pub(crate) fn status(store: &Store, cfg: &Config) -> io::Result<serde_json::Value> {
    let (record, revision) = load(store)?;
    let (policy, _) = super::policy::load(store)?;
    let selected = snapshot_from(store, cfg).ok().flatten();
    let locally_invalid = LOCAL_HEALTH
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .invalid
        .as_ref()
        .is_some_and(|key| key.matches(&record));
    let health = if locally_invalid {
        Health::Invalid
    } else {
        record.health
    };
    Ok(serde_json::json!({
        "revision":revision, "generation":record.generation, "configured":record.login.is_some(),
        "identity":record.identity, "health":health, "checked_at":record.checked_at,
        "room_id":cfg.bililive.room, "broadcaster_uid":positive_uid(&cfg.bililive.credentials.dede_user_id),
        "effective_sender":selected.as_ref().map(|s| if s.dedicated {"bot"} else {"main"}),
        "ai_account_ready":selected.as_ref().is_some_and(|s|s.dedicated),
        "learning_account_ready":selected.as_ref().is_some_and(|account|account.learning_allowed(&policy,cfg)),
        "sync_ready":super::sync::ready(cfg), "writer_local":crate::cluster::local_monitoring_allowed(cfg),
        "takeover_ready":crate::cluster::danmaku_bot::takeover_ready(cfg),
        "backup":"rebind_after_restore"
    }))
}

/// One bounded account health/refresh operation. Network trouble does not change
/// the selected account; only positive invalid-auth evidence does.
pub(crate) async fn check(
    store: std::sync::Arc<Store>,
    cfg: &Config,
    expected: u64,
    admission: Option<AdmissionCheck>,
) -> io::Result<&'static str> {
    let _network = network_slot()?;
    let mut guard = WriterGuard::capture(&store, cfg)?;
    if let Some(check) = admission {
        guard = guard.with_admission(check);
    }
    let (record, revision) = load(&store)?;
    check_revision(expected, revision)?;
    let info = record
        .login
        .as_ref()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "尚未绑定机器人账号"))?;
    let credentials = crate::plugins::bilibili::login_credentials(info).map_err(|_| invalid())?;
    let result = login::validate_credentials(&credentials).await;
    let (health, identity, state) = match result {
        login::Validation::Valid(identity) => (Health::Valid, Some(identity), "valid"),
        login::Validation::Invalid => (Health::Invalid, record.identity.clone(), "invalid"),
        login::Validation::Unavailable => return Ok("unavailable"),
    };
    tokio::task::spawn_blocking(move || commit_check(&store, expected, guard, health, identity))
        .await
        .map_err(|_| invalid())??;
    Ok(state)
}

fn commit_check(
    store: &Store,
    expected: u64,
    guard: WriterGuard,
    health: Health,
    identity: Option<Identity>,
) -> io::Result<()> {
    store.transaction(move |tx| {
        guard.check(tx)?;
        let (mut current, revision) = parse(tx.read(RECORD)?)?;
        check_revision(expected, revision)?;
        // Effective sender changes retire both bot and main-fallback work.
        // A routine Valid→Valid check preserves the current transport lifetime.
        if current.health != health {
            current.generation = current.generation.checked_add(1).ok_or_else(invalid)?;
        }
        current.health = health;
        current.identity = identity;
        current.checked_at = crate::storage::now();
        current.stamp = current.stamp.next(&guard.node)?;
        current.validate()?;
        crate::bilibili_accounts::sync_bot_record_tx(tx, &current)?;
        tx.write(
            RECORD,
            serde_json::to_value(current).map_err(|_| invalid())?,
        )?;
        Ok(())
    })
}

static MAINTAINING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
struct MaintenanceLease;
impl Drop for MaintenanceLease {
    fn drop(&mut self) {
        MAINTAINING.store(false, std::sync::atomic::Ordering::Release);
    }
}

pub(crate) async fn maintain(cfg: &Config) -> io::Result<()> {
    login::expire();
    if MAINTAINING
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Relaxed,
        )
        .is_err()
    {
        return Ok(());
    }
    let _lease = MaintenanceLease;
    let store = crate::storage::global()?;
    let Ok(guard) = WriterGuard::capture(&store, cfg) else {
        return Ok(());
    };
    let (record, revision) = load(&store)?;
    let Some(login) = record.login.clone() else {
        return Ok(());
    };
    let now = crate::storage::now();
    if now.saturating_sub(record.refreshed_at) >= 3 * 24 * 3600 {
        let _network = network_slot()?;
        let credential = crate::plugins::bilibili::Credential::new().map_err(|_| invalid())?;
        let next = match credential.renew_tokens(login).await {
            Ok(next) => next,
            Err(_) => {
                drop(_network);
                check(store, cfg, revision, None).await?;
                return Ok(());
            }
        };
        let credentials =
            crate::plugins::bilibili::login_credentials(&next).map_err(|_| invalid())?;
        let login::Validation::Valid(identity) = login::validate_credentials(&credentials).await
        else {
            return Ok(());
        };
        if Some(identity.uid) != record.identity.as_ref().map(|i| i.uid) {
            return Err(invalid());
        }
        tokio::task::spawn_blocking(move || {
            store.transaction(move |tx| {
                guard.check(tx)?;
                let (mut current, actual) = parse(tx.read(RECORD)?)?;
                check_revision(revision, actual)?;
                current.stamp = current.stamp.next(&guard.node)?;
                current.credential_revision = current
                    .credential_revision
                    .checked_add(1)
                    .ok_or_else(invalid)?;
                if current.health != Health::Valid {
                    current.generation = current.generation.checked_add(1).ok_or_else(invalid)?;
                }
                current.login = Some(next);
                current.identity = Some(identity);
                current.health = Health::Valid;
                current.checked_at = now;
                current.refreshed_at = now;
                current.validate()?;
                crate::bilibili_accounts::sync_bot_record_tx(tx, &current)?;
                tx.write(
                    RECORD,
                    serde_json::to_value(current).map_err(|_| invalid())?,
                )?;
                Ok(())
            })
        })
        .await
        .map_err(|_| invalid())??;
    } else if now.saturating_sub(record.checked_at) >= 300 {
        check(store, cfg, revision, None).await?;
    }
    Ok(())
}
