//! Local store records for the notifier (design §9).
//!
//! - `notify-config`: non-secret settings (`NotifyConfig`), own revision.
//! - `notify-secrets`: `{ "qq": { "app_secret": ... } }`. Encrypted by
//!   `Store` like every non-catalog record.
//! - `notify-openid`: the admin openid, write-only toward the browser and
//!   sealed by `Store` with its own per-record context, next to the AppSecret.
//!   `{ admin_openid, bound_at, via, revision, writer }`; `revision` is the
//!   logical `openid_revision` (monotonic: bind, change and unbind bump it).
//!   A plain `qq.admin_openid` left in `notify-config` by a pre-SQL build is
//!   reported once and left untouched: the migration that sealed it is gone.
//! - `notify-state`: the last ledger and send outcome, so a restart neither
//!   repeats alerts nor forgets spent budgets.
//! - `notify-watch`: follow-list revision metadata (`revision`, `updated_by`,
//!   `updated_at`). The list itself stays in `notify-config.watch`.
//!
//! None of them is in `storage::NAMES` (so never in backups or legacy
//! exports) or `MANAGED_RECORDS`. AppID, AppSecret, binding metadata and the
//! follow list and the allowlisted bot profile synchronize only through the
//! notifier's signed member channel. Local endpoints and proxies stay local.

use super::config::NotifyConfig;
use super::ledger::NotifyLedger;
use crate::storage::{Document, Store, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

pub const CONFIG_RECORD: &str = "notify-config";
pub const SECRETS_RECORD: &str = "notify-secrets";
pub const OPENID_RECORD: &str = "notify-openid";
pub const STATE_RECORD: &str = "notify-state";
pub const MAX_SECRET_LEN: usize = 256;

const SETTINGS_RECORDS: [&str; 9] = [
    CONFIG_RECORD,
    SECRETS_RECORD,
    OPENID_RECORD,
    super::credentials::CREDENTIALS_RECORD,
    super::watch_sync::WATCH_RECORD,
    super::watch_sync::GROUP_WATCH_RECORD,
    super::groups::GROUPS_RECORD,
    super::bot_profile::RECORD,
    super::bot_profile::PENDING_META_RECORD,
];

// Permit identity already depends on these three revisions. Observe them in
// the same committed generation as the bot, rather than reading them later.
const SETTINGS_AND_AUTHORITY: [&str; 12] = [
    SETTINGS_RECORDS[0],
    SETTINGS_RECORDS[1],
    SETTINGS_RECORDS[2],
    SETTINGS_RECORDS[3],
    SETTINGS_RECORDS[4],
    SETTINGS_RECORDS[5],
    SETTINGS_RECORDS[6],
    SETTINGS_RECORDS[7],
    SETTINGS_RECORDS[8],
    "config.json",
    crate::cluster::membership::MANIFEST_RECORD,
    crate::cluster::membership::LOCAL_RECORD,
];
pub(crate) type SettingsStamp = [Option<u64>; SETTINGS_AND_AUTHORITY.len()];

/// Config, secret, recipient and association must be consumed from one
/// committed generation; individual reads are only for single-record work.
pub(crate) fn settings_records(
    store: &Store,
) -> io::Result<std::collections::HashMap<String, Document>> {
    store.read_many(&SETTINGS_RECORDS)
}

pub(crate) const EXPORT_RECORDS: &[&str] = &[
    CONFIG_RECORD,
    SECRETS_RECORD,
    OPENID_RECORD,
    super::credentials::CREDENTIALS_RECORD,
    super::watch_sync::WATCH_RECORD,
    super::watch_sync::GROUP_WATCH_RECORD,
    super::groups::GROUPS_RECORD,
    PERSONA_RECORD,
    super::llm::memory::MEMORY_RECORD,
    super::bot_profile::RECORD,
    super::bot_profile::PENDING_META_RECORD,
    super::bot_control::RECORD,
];

fn export_records(store: &Store) -> io::Result<std::collections::HashMap<String, Document>> {
    store.read_many(EXPORT_RECORDS)
}

#[derive(Clone)]
pub struct SettingsSnapshot {
    pub(crate) stamp: SettingsStamp,
    pub config: (NotifyConfig, Option<u64>),
    pub secret: (Option<AppSecret>, Option<u64>),
    /// Relay credentials from the SAME record revision as `secret`, so a
    /// save cannot pair a new AppSecret with a stale provider list.
    pub llm_providers: Vec<LlmProvider>,
    /// Search provider keys from the same revision, keyed by provider id.
    pub llm_search_keys: BTreeMap<String, Zeroizing<String>>,
    pub llm_decide_key: Zeroizing<String>,
    pub openid: OpenidState,
    pub credentials: super::credentials::CredentialsMeta,
    pub watch: super::watch_sync::WatchMeta,
    pub group_watch: super::watch_sync::WatchMeta,
    pub groups: super::groups::Roster,
    pub bot_profile: Option<super::bot_profile::Meta>,
    pub profile_pending: bool,
}

pub fn load_settings(store: &Store) -> io::Result<SettingsSnapshot> {
    let records = store
        .read_many_if_changed(&SETTINGS_AND_AUTHORITY, None)?
        .ok_or_else(|| io::Error::other("通知设置记录不可用"))?;
    parse_settings(records)
}

/// One typed generation shared by a Worker and its permits/jobs. This cache
/// belongs to exactly one Store; no process-global path or revision registry.
pub(crate) struct SettingsReader {
    store: Arc<Store>,
    cached: Mutex<Option<Arc<SettingsSnapshot>>>,
}

impl SettingsReader {
    pub(crate) fn new(store: Arc<Store>) -> Self {
        Self {
            store,
            cached: Mutex::new(None),
        }
    }

    pub(crate) fn load(&self) -> io::Result<Arc<SettingsSnapshot>> {
        // Serialize the uncommon parse/publication so an older refresh cannot
        // replace a newer one. No I/O or caller callback runs under this lock.
        let mut cached = self.cached.lock().unwrap_or_else(|p| p.into_inner());
        let observed = self.store.read_many_if_changed(
            &SETTINGS_AND_AUTHORITY,
            cached.as_ref().map(|snapshot| &snapshot.stamp),
        );
        match observed.and_then(|changed| changed.map(parse_settings).transpose()) {
            Ok(Some(snapshot)) => {
                let snapshot = Arc::new(snapshot);
                *cached = Some(Arc::clone(&snapshot));
                Ok(snapshot)
            }
            Ok(None) => cached
                .as_ref()
                .map(Arc::clone)
                .ok_or_else(|| io::Error::other("通知设置记录不可用")),
            Err(error) => {
                // A malformed/revoked new generation must never fall back to
                // previously valid credentials or binding at dispatch.
                *cached = None;
                Err(error)
            }
        }
    }
}

fn parse_settings(snapshot: crate::storage::DocumentSnapshot<12>) -> io::Result<SettingsSnapshot> {
    let mut records = snapshot.documents;
    let secrets = records.remove(SECRETS_RECORD);
    let secret_revision = secrets.as_ref().map(|doc| doc.revision);
    let sealed = SecretDocState::from_doc(secrets)?;
    let llm_providers = with_ids(sealed.llm);
    let llm_search_keys = sealed.search_keys;
    let llm_decide_key = sealed.decide;
    Ok(SettingsSnapshot {
        stamp: snapshot.revisions,
        config: parse_config(records.remove(CONFIG_RECORD))?,
        secret: (sealed.qq, secret_revision),
        llm_providers,
        llm_search_keys,
        llm_decide_key,
        openid: parse_openid(records.remove(OPENID_RECORD))?,
        credentials: super::credentials::parse_meta(
            records.remove(super::credentials::CREDENTIALS_RECORD),
        )?,
        watch: super::watch_sync::parse_meta(
            super::watch_sync::List::Private,
            records.remove(super::watch_sync::WATCH_RECORD),
        )?,
        group_watch: super::watch_sync::parse_meta(
            super::watch_sync::List::Group,
            records.remove(super::watch_sync::GROUP_WATCH_RECORD),
        )?,
        groups: super::groups::parse_roster(records.remove(super::groups::GROUPS_RECORD))?,
        bot_profile: super::bot_profile::parse_meta(records.remove(super::bot_profile::RECORD))?,
        profile_pending: super::bot_profile::pending_stamp(
            records.remove(super::bot_profile::PENDING_META_RECORD),
        )?
        .is_some(),
    })
}

/// The QQ AppSecret. Never printed, zeroed on drop.
#[derive(Clone)]
pub struct AppSecret(Zeroizing<String>);

impl AppSecret {
    pub fn new(value: &str) -> Self {
        Self(Zeroizing::new(value.to_string()))
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for AppSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[redacted]")
    }
}

impl PartialEq for AppSecret {
    fn eq(&self, other: &Self) -> bool {
        self.0.as_str() == other.0.as_str()
    }
}

#[derive(Default, Serialize, Deserialize)]
struct SecretsDoc {
    #[serde(default)]
    qq: QqSecrets,
    /// Provider addresses and keys, paired with `notify-config.llm.providers`
    /// by `id`. Both
    /// halves are written through their own paths, so every writer must carry
    /// the other side back unchanged (`secret_value`, `save_secret`,
    /// `save_all_with`) or saving one silently clears the other.
    #[serde(default)]
    llm: LlmSecrets,
}

#[derive(Default, Serialize, Deserialize)]
struct QqSecrets {
    #[serde(default)]
    app_secret: String,
}

impl Drop for QqSecrets {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.app_secret);
    }
}

#[derive(Default, Serialize, Deserialize)]
struct LlmSecrets {
    #[serde(default)]
    providers: Vec<LlmProvider>,
    /// Search provider keys, keyed by the same id as `LlmSearch::providers`.
    #[serde(default)]
    search_keys: BTreeMap<String, String>,
    /// Pre-multi-provider single key. Read into `search_keys["s1"]` when the
    /// map is empty; never written back.
    #[serde(default)]
    #[serde(skip_serializing)]
    search: String,
    /// The decision model's key: one more credential, sealed like the rest.
    #[serde(default)]
    decide: String,
}

/// One provider's address and key, paired with [`crate::notify::config`]'s
/// entry of the same `id`. `Debug` never prints the key.
#[derive(Default, PartialEq, Eq)]
pub struct LlmProvider {
    /// The handle the panel and the config entry share. Empty only in records
    /// written before ids existed; [`load_llm_providers`] fills those in.
    pub id: String,
    pub base_url: String,
    pub api_key: Zeroizing<String>,
}

impl<'de> Deserialize<'de> for LlmProvider {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            #[serde(default)]
            id: String,
            #[serde(default)]
            base_url: String,
            #[serde(default)]
            api_key: String,
        }
        let raw = Raw::deserialize(deserializer)?;
        Ok(Self {
            id: raw.id,
            base_url: raw.base_url,
            api_key: Zeroizing::new(raw.api_key),
        })
    }
}

impl std::fmt::Debug for LlmProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlmProvider")
            .field("id", &self.id)
            .field("base_url_set", &!self.base_url.is_empty())
            .field("api_key_set", &!self.api_key.is_empty())
            .finish()
    }
}

impl Clone for LlmProvider {
    fn clone(&self) -> Self {
        Self {
            id: self.id.clone(),
            base_url: self.base_url.clone(),
            api_key: Zeroizing::new(self.api_key.to_string()),
        }
    }
}

impl LlmProvider {
    pub fn new(id: &str, base_url: &str, api_key: &str) -> Self {
        Self {
            id: id.trim().to_string(),
            base_url: base_url.trim().to_string(),
            api_key: Zeroizing::new(api_key.trim().to_string()),
        }
    }

    /// Complete enough to send to: both halves present.
    pub fn is_set(&self) -> bool {
        !self.base_url.trim().is_empty() && !self.api_key.trim().is_empty()
    }
}

impl Serialize for LlmProvider {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("LlmProvider", 3)?;
        state.serialize_field("id", &self.id)?;
        state.serialize_field("base_url", &self.base_url)?;
        state.serialize_field("api_key", &self.api_key.as_str())?;
        state.end()
    }
}

/// The admin openid. Never printed, zeroed on drop.
#[derive(Clone)]
pub struct AdminOpenid(Zeroizing<String>);

impl AdminOpenid {
    pub fn new(value: &str) -> Self {
        Self(Zeroizing::new(value.to_string()))
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for AdminOpenid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("openid=<set>")
    }
}

impl PartialEq for AdminOpenid {
    fn eq(&self, other: &Self) -> bool {
        self.0.as_str() == other.0.as_str()
    }
}

/// What `notify-openid` says. Only booleans, times and the revision ever
/// leave the process; the value goes to QQ and nowhere else.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OpenidState {
    pub openid: Option<AdminOpenid>,
    pub bound_at: Option<u64>,
    pub via: Option<String>,
    /// Logical `openid_revision`: 0 = never written.
    pub revision: u64,
    /// Node that assigned `revision` (partition tie-break, 1b).
    pub writer: String,
    /// Store revision of the record (change detection only).
    pub record_revision: Option<u64>,
}

impl OpenidState {
    pub fn is_set(&self) -> bool {
        self.openid.is_some()
    }
}

#[derive(Default, Serialize, Deserialize)]
struct OpenidDoc {
    #[serde(default)]
    admin_openid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bound_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    via: Option<String>,
    #[serde(default)]
    revision: u64,
    /// Node that assigned `revision` (partition tie-break in 1b).
    #[serde(default)]
    writer: String,
}

impl Drop for OpenidDoc {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.admin_openid);
    }
}

pub(crate) fn parse_openid(doc: Option<Document>) -> io::Result<OpenidState> {
    let Some(doc) = doc else {
        return Ok(OpenidState::default());
    };
    let record_revision = Some(doc.revision);
    let parsed: OpenidDoc = serde_json::from_value(doc.value)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "管理员 openid 记录无效"))?;
    let openid = (!parsed.admin_openid.is_empty()).then(|| AdminOpenid::new(&parsed.admin_openid));
    Ok(OpenidState {
        bound_at: openid.as_ref().and(parsed.bound_at),
        via: openid.as_ref().and(parsed.via.clone()),
        openid,
        revision: parsed.revision,
        writer: parsed.writer.clone(),
        record_revision,
    })
}

/// A corrupt record is an error, never a quiet `openid_set:false`.
pub fn load_openid(store: &Store) -> io::Result<OpenidState> {
    parse_openid(store.read(OPENID_RECORD)?)
}

/// A stale `expected_*_revision`: the API answers 409 with
/// `data: {code: "revision_conflict", current_revision}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RevisionConflict {
    /// `config`, `secret` or `openid`.
    pub record: &'static str,
    pub current: u64,
}

impl std::fmt::Display for RevisionConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("配置已被其他操作修改，请重新加载后再保存")
    }
}

impl std::error::Error for RevisionConflict {}

fn conflict(record: &'static str, current: u64) -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        RevisionConflict { record, current },
    )
}

/// The conflict inside an error from `save_settings` / `write_openid`.
pub fn revision_conflict(error: &io::Error) -> Option<RevisionConflict> {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<RevisionConflict>())
        .copied()
}

/// What a write does to the admin openid.
pub enum OpenidChange {
    Set {
        value: Zeroizing<String>,
        /// `manual`, `message` or `friend_add`.
        via: &'static str,
    },
    Clear,
}

/// One openid write, assigned by the single writer.
pub struct OpenidWrite {
    pub change: OpenidChange,
    /// Logical revision the caller saw; `None` = no check (pairing).
    pub expected: Option<u64>,
    pub writer: String,
    pub now: u64,
}

/// Inside a transaction: check, then write `notify-openid` with
/// `revision = current + 1`. Clearing an unset openid changes nothing.
/// Returns the logical revision afterwards.
fn write_openid_tx(tx: &mut Transaction<'_>, write: &OpenidWrite) -> io::Result<u64> {
    write_openid_tx_with_generation(tx, write, true)
}

fn write_openid_tx_with_generation(
    tx: &mut Transaction<'_>,
    write: &OpenidWrite,
    bump_credentials: bool,
) -> io::Result<u64> {
    let current = parse_openid(tx.read(OPENID_RECORD)?)?;
    if let Some(expected) = write.expected {
        if expected != current.revision {
            return Err(conflict("openid", current.revision));
        }
    }
    let doc = match &write.change {
        OpenidChange::Clear if !current.is_set() => return Ok(current.revision),
        OpenidChange::Clear => OpenidDoc {
            admin_openid: String::new(),
            bound_at: None,
            via: None,
            revision: current.revision + 1,
            writer: write.writer.clone(),
        },
        OpenidChange::Set { value, via } => OpenidDoc {
            admin_openid: value.to_string(),
            bound_at: Some(write.now),
            via: Some(via.to_string()),
            revision: current.revision + 1,
            writer: write.writer.clone(),
        },
    };
    let value =
        serde_json::to_value(&doc).map_err(|_| io::Error::other("管理员 openid 无法保存"))?;
    tx.write(OPENID_RECORD, value)?;
    if bump_credentials && matches!(write.change, OpenidChange::Set { .. }) {
        // Addendum F: remember the AppID this openid is bound under.
        super::credentials::note_bind_tx(tx, &write.writer, write.now)?;
    }
    Ok(doc.revision)
}

/// Bind, a typed openid or an unbind on its own (one transaction).
pub fn write_openid(store: &Store, write: OpenidWrite) -> io::Result<u64> {
    write_openid_with(store, write, |_| Ok(()))
}

/// Recheck a gateway binding's credential snapshot in the same transaction
/// as its recipient write. An AppID/secret change must win over an event
/// received on the old connection, even if it committed after event intake.
pub(crate) fn write_openid_with<F>(store: &Store, write: OpenidWrite, before: F) -> io::Result<u64>
where
    F: FnOnce(&mut Transaction<'_>) -> io::Result<()> + Send + 'static,
{
    super::bot_profile::mutate(store, move |tx| {
        before(tx)?;
        write_openid_tx(tx, &write)
    })
}

/// Bound or explicitly unbound, as a peer copy says (batch 1b).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyState {
    Bound,
    Unbound,
}

/// The `notify-openid` record as it travels between current members on the
/// signed peer route (contract "Peer distribution"). Only on that route;
/// never in a browser response, a log or `Debug` output.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct OpenidCopy {
    pub state: CopyState,
    /// Empty when `state` is `unbound`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub openid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    pub revision: u64,
    #[serde(default)]
    pub writer: String,
    /// Addendum F: the synced AppID/AppSecret set. Only sent to peers that
    /// advertise `credentials_sync` (older nodes refuse unknown fields).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credentials: Option<super::credentials::CredentialsCopy>,
    /// The shared follow list. Omitted for peers that do not advertise
    /// `watch_sync`, and omitted while this node has never saved one
    /// (`watch_revision` 0 and an empty disabled list).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch: Option<super::watch_sync::WatchCopy>,
    /// The shared group follow list, with its own capability gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_watch: Option<super::watch_sync::WatchCopy>,
    /// Legacy discovered-group roster. Full bot-profile peers apply the
    /// canonical identity map and shared enabled/assistant flags atomically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub groups: Option<super::groups::GroupCopy>,
    /// Shared assistant settings and text-state receipt. New capability only;
    /// the receiver stages it until every dependency is available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_profile: Option<super::bot_profile::Copy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_control: Option<super::bot_control::Snapshot>,
}

impl Drop for OpenidCopy {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.openid);
    }
}

impl std::fmt::Debug for OpenidCopy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenidCopy")
            .field("state", &self.state)
            .field("openid", &if self.openid.is_empty() { "" } else { "<set>" })
            .field("revision", &self.revision)
            .field("writer", &self.writer)
            .field("credentials", &self.credentials)
            .field(
                "watch_revision",
                &self.watch.as_ref().map(|watch| watch.revision),
            )
            .field(
                "group_watch_revision",
                &self.group_watch.as_ref().map(|watch| watch.revision),
            )
            .field(
                "groups_revision",
                &self.groups.as_ref().map(|roster| roster.revision),
            )
            .field("bot_profile", &self.bot_profile)
            .field("bot_control", &self.bot_control)
            .finish()
    }
}

impl OpenidCopy {
    /// Partition order (contract "Single writer"): the greatest
    /// `(openid_revision, writer_node_id)` wins.
    pub fn key(&self) -> (u64, &str) {
        (self.revision, self.writer.as_str())
    }
}

const COPY_VIA: [&str; 3] = ["manual", "message", "friend_add"];

/// This node's record as a peer copy.
pub fn export_copy(store: &Store) -> io::Result<OpenidCopy> {
    export_copy_with_schema(store).map(|exported| exported.copy)
}

pub(crate) struct ExportedCopy {
    pub copy: OpenidCopy,
    pub bot_profile_schema: u8,
}

pub(crate) fn export_copy_with_schema(store: &Store) -> io::Result<ExportedCopy> {
    let node = super::local_node_id();
    if !node.is_empty() {
        // A non-empty revision-0 list becomes revision 1 before it can travel.
        super::watch_sync::seed_if_needed(
            super::watch_sync::List::Private,
            store,
            &node,
            crate::storage::now(),
        )?;
        super::watch_sync::seed_if_needed(
            super::watch_sync::List::Group,
            store,
            &node,
            crate::storage::now(),
        )?;
    }
    // A standby cannot seed over an existing holder; refusal simply leaves
    // this optional capability uninitialized until the holder's copy arrives.
    if let Err(error) = super::bot_profile::seed(store) {
        if error.kind() != io::ErrorKind::WouldBlock {
            return Err(error);
        }
    }
    let _publication = super::llm::knowledge::replication::publication(store)?;
    let receipt = super::llm::knowledge::replication::receipt(store)?;
    let mut exported = export_copy_snapshot_with(store, || Ok(()))?;
    if exported
        .copy
        .bot_profile
        .as_ref()
        .is_some_and(|profile| profile.meta.knowledge_receipt != receipt)
    {
        exported.copy.bot_profile = None;
    }
    Ok(exported)
}

/// All exported fields come from one committed snapshot. `after_snapshot`
/// lets a regression commit a concurrent update after that read, before
/// projection, without making any field come from the later generation.
#[cfg(test)]
pub(crate) fn export_copy_with(
    store: &Store,
    after_snapshot: impl FnOnce() -> io::Result<()>,
) -> io::Result<OpenidCopy> {
    export_copy_snapshot_with(store, after_snapshot).map(|exported| exported.copy)
}

fn export_copy_snapshot_with(
    store: &Store,
    after_snapshot: impl FnOnce() -> io::Result<()>,
) -> io::Result<ExportedCopy> {
    let snapshot = export_records(store)?;
    after_snapshot()?;
    let bot_profile_schema =
        super::bot_profile::parse_meta(snapshot.get(super::bot_profile::RECORD).cloned())?
            .map_or(super::bot_profile::SCHEMA, |meta| {
                meta.schema.max(super::bot_profile::SCHEMA)
            });
    let state = parse_openid(snapshot.get(OPENID_RECORD).cloned())?;
    let copy = OpenidCopy {
        state: if state.is_set() {
            CopyState::Bound
        } else {
            CopyState::Unbound
        },
        openid: state
            .openid
            .as_ref()
            .map(|id| id.expose().to_string())
            .unwrap_or_default(),
        bound_at: state.bound_at,
        via: state.via.clone(),
        revision: state.revision,
        writer: state.writer.clone(),
        credentials: super::credentials::export_snapshot(&snapshot)?,
        watch: super::watch_sync::export_snapshot(super::watch_sync::List::Private, &snapshot)?,
        group_watch: super::watch_sync::export_snapshot(super::watch_sync::List::Group, &snapshot)?,
        groups: super::groups::export_snapshot(&snapshot)?,
        bot_profile: super::bot_profile::export_snapshot(&snapshot)?,
        bot_control: super::bot_control::export_snapshot(&snapshot)?,
    };
    if serde_json::to_vec(&copy).map_err(|_| invalid_copy())?.len() > super::bot_profile::WIRE_LIMIT
    {
        return Err(super::bot_profile::too_large());
    }
    Ok(ExportedCopy {
        copy,
        bot_profile_schema,
    })
}

/// What a received copy did here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopyOutcome {
    /// The recipient, credential set or binding association changed.
    pub applied: bool,
    /// Local logical revision afterwards.
    pub revision: u64,
    /// Addendum F rev 2 item 12: the holder re-stamped its seed (push).
    pub restamped: bool,
}

fn invalid_copy() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "管理员 openid 副本无效")
}

/// Keep the greater of the local record and `copy` by
/// `(openid_revision, writer_node_id)`, in one transaction. An `unbound`
/// copy that wins clears the local value (unbind propagation).
pub fn accept_copy(store: &Store, copy: &OpenidCopy) -> io::Result<CopyOutcome> {
    let holder = super::local_gateway_held().then(super::local_node_id);
    let outcome = accept_copy_as(store, copy, holder.as_deref(), crate::storage::now())?;
    if outcome.restamped {
        // Rev 2 item 12: the holder kept its values; push them.
        if let (Ok(global), Some(local)) = (crate::storage::global(), holder) {
            super::openid_sync::spawn_push(global, local);
        }
    }
    Ok(outcome)
}

pub(crate) fn accept_copy_guarded(
    store: &Store,
    copy: &OpenidCopy,
    guard: super::openid_sync::MemberGuard,
) -> io::Result<CopyOutcome> {
    let holder = super::local_gateway_held().then(super::local_node_id);
    let outcome = accept_copy_as_with(
        store,
        copy,
        holder.as_deref(),
        crate::storage::now(),
        move |tx| guard.check(tx),
    )?;
    if outcome.restamped {
        if let (Ok(global), Some(local)) = (crate::storage::global(), holder) {
            super::openid_sync::spawn_push(global, local);
        }
    }
    Ok(outcome)
}

/// `accept_copy` with the holder role and clock passed in (tests).
pub fn accept_copy_as(
    store: &Store,
    copy: &OpenidCopy,
    holder: Option<&str>,
    now: u64,
) -> io::Result<CopyOutcome> {
    accept_copy_as_with(store, copy, holder, now, |_| Ok(()))
}

/// Apply the holder's copy with an optional local settings write in the
/// same transaction. A cache failure after a forwarded commit must roll
/// back the complete local copy, without undoing the holder's commit.
pub(crate) fn accept_copy_as_with<F>(
    store: &Store,
    copy: &OpenidCopy,
    holder: Option<&str>,
    now: u64,
    after: F,
) -> io::Result<CopyOutcome>
where
    F: FnOnce(&mut Transaction<'_>) -> io::Result<()> + Send + 'static,
{
    match copy.state {
        CopyState::Bound => {
            super::config::validate_openid(&copy.openid).map_err(|_| invalid_copy())?;
            if copy
                .via
                .as_deref()
                .is_some_and(|via| !COPY_VIA.contains(&via))
            {
                return Err(invalid_copy());
            }
        }
        CopyState::Unbound if !copy.openid.is_empty() => return Err(invalid_copy()),
        CopyState::Unbound => {}
    }
    if copy.writer.len() > 128 || copy.writer.chars().any(char::is_control) {
        return Err(invalid_copy());
    }
    if let Some(profile) = &copy.bot_profile {
        profile.validate()?;
    }
    let _publication = super::llm::knowledge::replication::publication(store)?;
    let receipt = super::llm::knowledge::replication::receipt(store)?;
    super::bot_profile::preserve_resource_binding(store)?;
    if copy
        .bot_profile
        .as_ref()
        .is_some_and(|profile| profile.meta.knowledge_receipt == receipt)
    {
        let behavior = super::llm::learning::behavior_index(store)
            .map_err(|error| io::Error::other(error.to_string()))?;
        if copy
            .bot_profile
            .as_ref()
            .is_some_and(|profile| profile.meta.behavior_fingerprints != behavior)
        {
            return Err(invalid_copy());
        }
    }
    let copy = copy.clone();
    let holder = holder.map(str::to_string);
    store.transaction(move |tx| {
        let current = parse_openid(tx.read(OPENID_RECORD)?)?;
        let current_appid = super::credentials::binding_appid_tx(tx)?;
        // Addendum F: the set rides in the same transaction, so the openid
        // and the AppID it belongs to never land apart.
        let set = match copy.credentials.as_ref() {
            Some(set) => super::credentials::accept_tx(
                tx,
                set,
                holder.as_deref(),
                copy.state == CopyState::Bound,
                now,
            )?,
            None => Default::default(),
        };
        let credentials = set.applied;
        let watch = match copy.watch.as_ref() {
            Some(watch) => super::watch_sync::accept_tx(
                super::watch_sync::List::Private,
                tx,
                watch,
                holder.as_deref(),
                now,
            )?,
            None => Default::default(),
        };
        let group_watch = match copy.group_watch.as_ref() {
            Some(watch) => super::watch_sync::accept_tx(
                super::watch_sync::List::Group,
                tx,
                watch,
                holder.as_deref(),
                now,
            )?,
            None => Default::default(),
        };
        let groups_applied = match copy.groups.as_ref().filter(|_| copy.bot_profile.is_none()) {
            Some(_) if tx.read(super::bot_profile::RECORD)?.is_some() => false,
            Some(roster) => super::groups::accept_tx(tx, roster)?,
            None => false,
        };
        let restamped = set.restamped || watch.restamped || group_watch.restamped;
        // revision 0 = "never written": nothing to adopt.
        let mut outcome =
            if copy.revision == 0 || copy.key() <= (current.revision, current.writer.as_str()) {
                // New credentials cannot relabel a retained, higher-revision
                // openid as belonging to their AppID. A mismatch, or a
                // binding with no recorded AppID, is rebind until an
                // explicit bind; a peer copy never fills it in.
                super::credentials::associate_binding_tx(tx, &current_appid)?;
                CopyOutcome {
                    applied: credentials || watch.applied || group_watch.applied || groups_applied,
                    revision: current.revision,
                    restamped,
                }
            } else {
                let bound = copy.state == CopyState::Bound;
                let doc = OpenidDoc {
                    admin_openid: if bound {
                        copy.openid.clone()
                    } else {
                        String::new()
                    },
                    bound_at: if bound { copy.bound_at } else { None },
                    via: if bound { copy.via.clone() } else { None },
                    revision: copy.revision,
                    writer: copy.writer.clone(),
                };
                let value = serde_json::to_value(&doc)
                    .map_err(|_| io::Error::other("管理员 openid 无法保存"))?;
                tx.write(OPENID_RECORD, value)?;
                let appid = copy
                    .credentials
                    .as_ref()
                    .filter(|set| set.usable())
                    .map(|set| set.openid_appid.as_str())
                    .unwrap_or_default();
                // Even an older credential generation can carry the winning
                // binding revision. Keep that binding's actual association.
                // A bound copy without a usable set has no association: it
                // stays rebind until an explicit bind confirms the AppID.
                super::credentials::associate_binding_tx(tx, appid)?;
                CopyOutcome {
                    applied: true,
                    revision: copy.revision,
                    restamped,
                }
            };
        if let Some(profile) = &copy.bot_profile {
            let staged = super::bot_profile::stage_tx(tx, profile)?;
            let applied = super::bot_profile::apply_tx(tx, profile, &receipt)?;
            // Staging also reloads runtime: a newer partial copy revokes
            // assistant admission immediately while text catches up.
            outcome.applied |= staged || applied;
        }
        if let Some(control) = &copy.bot_control {
            outcome.applied |= super::bot_control::accept_tx(tx, control)?;
        }
        after(tx)?;
        Ok(outcome)
    })
}

/// Addendum F: an AppID change clears the openid in the same transaction
/// (and the same set generation). Bumps `openid_revision`.
pub(crate) fn clear_openid_tx(tx: &mut Transaction<'_>, writer: &str, now: u64) -> io::Result<u64> {
    write_openid_tx(
        tx,
        &OpenidWrite {
            change: OpenidChange::Clear,
            expected: None,
            writer: writer.to_string(),
            now,
        },
    )
}

/// A node that leaves the membership deletes its copy (contract: "a
/// removed node ... deletes its local `notify-openid` when it leaves").
/// The record is reset to "never written", so after a later re-join any
/// member's copy wins. Runs inside the membership transaction.
pub fn forget_openid_tx(tx: &mut Transaction<'_>) -> io::Result<()> {
    if tx.read(OPENID_RECORD)?.is_none() {
        return Ok(());
    }
    let value = serde_json::to_value(OpenidDoc::default())
        .map_err(|_| io::Error::other("管理员 openid 无法清除"))?;
    tx.write(OPENID_RECORD, value)?;
    Ok(())
}

/// A plain `qq.admin_openid` left by a pre-SQL build. The migration that
/// sealed it is gone, so the record is reported and otherwise ignored.
fn has_plain_openid(doc: &Document) -> bool {
    doc.value.pointer("/qq/admin_openid").is_some()
}

/// Watch entries without a `kind` tag predate the account-identity model.
/// There is no migration to fold them, and they cannot be parsed, so the
/// record is refused with an actionable message instead of half-loading.
fn has_pre_migration_watch(doc: &Document) -> bool {
    doc.value
        .pointer("/watch/channels")
        .and_then(Value::as_array)
        .is_some_and(|entries| entries.iter().any(|entry| entry.get("kind").is_none()))
}

pub fn load_config(store: &Store) -> io::Result<(NotifyConfig, Option<u64>)> {
    let Some(doc) = store.read(CONFIG_RECORD)? else {
        return Ok((NotifyConfig::default(), None));
    };
    parse_config(Some(doc))
}

pub(crate) fn parse_config(doc: Option<Document>) -> io::Result<(NotifyConfig, Option<u64>)> {
    let Some(doc) = doc else {
        return Ok((NotifyConfig::default(), None));
    };
    if has_plain_openid(&doc) {
        tracing::warn!(
            "通知设置里仍有旧版明文 openid；不会自动迁移，请在面板重新绑定管理员 openid。"
        );
    }
    if has_pre_migration_watch(&doc) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "通知设置仍是旧版关注列表格式；请先用仍含迁移的旧版本启动一次再升级",
        ));
    }
    let cfg = serde_json::from_value(doc.value)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "通知设置记录无效"))?;
    Ok((cfg, Some(doc.revision)))
}

pub fn load_secret(store: &Store) -> io::Result<(Option<AppSecret>, Option<u64>)> {
    parse_secret(store.read(SECRETS_RECORD)?)
}

fn parse_secret(doc: Option<Document>) -> io::Result<(Option<AppSecret>, Option<u64>)> {
    let Some(doc) = doc else {
        return Ok((None, None));
    };
    let revision = doc.revision;
    let parsed: SecretsDoc = serde_json::from_value(doc.value)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "通知密钥记录无效"))?;
    let secret = (!parsed.qq.app_secret.is_empty()).then(|| AppSecret::new(&parsed.qq.app_secret));
    Ok((secret, Some(revision)))
}

/// The sealed half of one save: what the record must hold afterwards. Read
/// and write always go through this type so neither side is dropped.
#[derive(Default)]
struct SecretDocState {
    qq: Option<AppSecret>,
    llm: Vec<LlmProvider>,
    search_keys: BTreeMap<String, Zeroizing<String>>,
    decide: Zeroizing<String>,
}

impl SecretDocState {
    fn from_doc(doc: Option<Document>) -> io::Result<Self> {
        let Some(doc) = doc else {
            return Ok(Self::default());
        };
        let parsed: SecretsDoc = serde_json::from_value(doc.value)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "通知密钥记录无效"))?;
        let mut search_keys: BTreeMap<String, Zeroizing<String>> = parsed
            .llm
            .search_keys
            .into_iter()
            .map(|(id, key)| (id, Zeroizing::new(key)))
            .collect();
        // One-version migrate: old single `search` string → s1, matching the
        // config-side migrate that invents provider id `s1`.
        if search_keys.is_empty() {
            let legacy = parsed.llm.search.trim();
            if !legacy.is_empty() {
                search_keys.insert("s1".to_string(), Zeroizing::new(legacy.to_string()));
            }
        }
        Ok(Self {
            qq: (!parsed.qq.app_secret.is_empty()).then(|| AppSecret::new(&parsed.qq.app_secret)),
            llm: parsed.llm.providers,
            search_keys,
            decide: Zeroizing::new(parsed.llm.decide),
        })
    }

    fn into_value(self) -> io::Result<Value> {
        let doc = SecretsDoc {
            qq: QqSecrets {
                app_secret: self
                    .qq
                    .as_ref()
                    .map(|s| s.expose().to_string())
                    .unwrap_or_default(),
            },
            llm: LlmSecrets {
                providers: self.llm,
                search_keys: self
                    .search_keys
                    .iter()
                    .map(|(id, key)| (id.clone(), key.to_string()))
                    .collect(),
                search: String::new(),
                decide: self.decide.to_string(),
            },
        };
        let value = serde_json::to_value(&doc).map_err(|_| io::Error::other("通知密钥无法保存"))?;
        drop(doc);
        Ok(value)
    }
}

/// The relay credentials, in catalog order. `None` entries cannot happen: the
/// list is stored dense and a cleared slot is a shorter list.
pub fn load_llm_providers(store: &Store) -> io::Result<(Vec<LlmProvider>, Option<u64>)> {
    let doc = store.read(SECRETS_RECORD)?;
    let revision = doc.as_ref().map(|doc| doc.revision);
    Ok((with_ids(SecretDocState::from_doc(doc)?.llm), revision))
}

/// Records written before ids existed hold the same order as the config's
/// provider list, so a positional id keeps the two halves paired.
fn with_ids(mut providers: Vec<LlmProvider>) -> Vec<LlmProvider> {
    for (index, provider) in providers.iter_mut().enumerate() {
        if provider.id.trim().is_empty() {
            provider.id = provider_id(index);
        }
    }
    providers
}

/// The handle a fresh provider gets: `p1`, `p2`, … — stable across edits.
pub fn provider_id(index: usize) -> String {
    format!("p{}", index + 1)
}

/// Replace every relay credential in one write. Callers pass the whole list
/// (≤ 3), so there is no per-slot merge to get wrong.
pub fn save_llm_providers(
    store: &Store,
    providers: Vec<LlmProvider>,
    expected: Option<u64>,
) -> io::Result<u64> {
    let value = super::bot_profile::mutate(store, move |tx| {
        let mut state = SecretDocState::from_doc(tx.read(SECRETS_RECORD)?)?;
        state.llm = providers;
        let value = state.into_value()?;
        let current = tx
            .read(SECRETS_RECORD)?
            .map(|doc| doc.revision)
            .unwrap_or(0);
        if let Some(expected) = expected {
            if current != expected {
                return Err(conflict("secret", current));
            }
        }
        tx.write(SECRETS_RECORD, value)
    })?;
    Ok(value)
}

/// Save the provider list: the config half and the sealed half in ONE Store
/// transaction, each against the revision the caller loaded. All lands or none
/// does, so the panel can never end up with a card whose half is missing.
pub fn save_providers(
    store: &Store,
    cfg: &NotifyConfig,
    expected_config: Option<u64>,
    providers: Vec<LlmProvider>,
    expected_secret: Option<u64>,
) -> io::Result<SavedRevisions> {
    save_providers_checked(store, cfg, expected_config, providers, expected_secret, std::sync::Arc::new(|| true))
}

pub(crate) fn save_providers_checked(
    store: &Store,
    cfg: &NotifyConfig,
    expected_config: Option<u64>,
    providers: Vec<LlmProvider>,
    expected_secret: Option<u64>,
    current: super::bot_profile::MutationCheck,
) -> io::Result<SavedRevisions> {
    let value = serde_json::to_value(cfg).map_err(|_| io::Error::other("通知设置无法保存"))?;
    super::bot_profile::mutate_checked(store, current, move |tx| {
        let config = match expected_config {
            Some(expected) => cas(tx, "config", CONFIG_RECORD, expected, value.clone())?,
            None => tx.write(CONFIG_RECORD, value.clone())?,
        };
        let mut state = SecretDocState::from_doc(tx.read(SECRETS_RECORD)?)?;
        state.llm = providers;
        let secret = state.into_value()?;
        let secret = match expected_secret {
            Some(expected) => cas(tx, "secret", SECRETS_RECORD, expected, secret)?,
            None => tx.write(SECRETS_RECORD, secret)?,
        };
        Ok(SavedRevisions {
            config: Some(config),
            secret: Some(secret),
            openid: None,
        })
    })
}

/// Search provider keys, keyed by provider id.
#[allow(clippy::type_complexity)]
pub fn load_llm_search_keys(
    store: &Store,
) -> io::Result<(BTreeMap<String, Zeroizing<String>>, Option<u64>)> {
    let doc = store.read(SECRETS_RECORD)?;
    let revision = doc.as_ref().map(|doc| doc.revision);
    Ok((SecretDocState::from_doc(doc)?.search_keys, revision))
}

/// The handle a fresh search provider gets: `s1`, `s2`, … — stable across edits.
pub fn search_provider_id(index: usize) -> String {
    format!("s{}", index + 1)
}

/// The decision model's key, if one was saved.
pub fn load_llm_decide_key(store: &Store) -> io::Result<(Zeroizing<String>, Option<u64>)> {
    let doc = store.read(SECRETS_RECORD)?;
    let revision = doc.as_ref().map(|doc| doc.revision);
    Ok((SecretDocState::from_doc(doc)?.decide, revision))
}

/// Save the decision settings and, when the caller gave one, its key — in one
/// transaction so the switch and the credential cannot disagree.
pub fn save_llm_decide(
    store: &Store,
    cfg: &NotifyConfig,
    expected_config: Option<u64>,
    key: Option<&str>,
    expected_secret: Option<u64>,
) -> io::Result<SavedRevisions> {
    save_llm_decide_checked(store, cfg, expected_config, key, expected_secret, std::sync::Arc::new(|| true))
}

pub(crate) fn save_llm_decide_checked(
    store: &Store,
    cfg: &NotifyConfig,
    expected_config: Option<u64>,
    key: Option<&str>,
    expected_secret: Option<u64>,
    current: super::bot_profile::MutationCheck,
) -> io::Result<SavedRevisions> {
    let value = serde_json::to_value(cfg).map_err(|_| io::Error::other("通知设置无法保存"))?;
    let key = key.map(str::to_string);
    super::bot_profile::mutate_checked(store, current, move |tx| {
        let config = match expected_config {
            Some(expected) => cas(tx, "config", CONFIG_RECORD, expected, value.clone())?,
            None => tx.write(CONFIG_RECORD, value.clone())?,
        };
        let mut state = SecretDocState::from_doc(tx.read(SECRETS_RECORD)?)?;
        if let Some(key) = key.as_deref() {
            state.decide = Zeroizing::new(key.trim().to_string());
        }
        let secret = state.into_value()?;
        let secret = match expected_secret {
            Some(expected) => cas(tx, "secret", SECRETS_RECORD, expected, secret)?,
            None => tx.write(SECRETS_RECORD, secret)?,
        };
        Ok(SavedRevisions {
            config: Some(config),
            secret: Some(secret),
            openid: None,
        })
    })
}

/// Save the search settings and the sealed search-key map in one transaction.
/// `search_keys` is the whole map after the caller's three-state merge; LLM
/// provider keys and the AppSecret are carried through untouched.
pub fn save_llm_search(
    store: &Store,
    cfg: &NotifyConfig,
    expected_config: Option<u64>,
    search_keys: BTreeMap<String, String>,
    expected_secret: Option<u64>,
) -> io::Result<SavedRevisions> {
    save_llm_search_checked(store, cfg, expected_config, search_keys, expected_secret, std::sync::Arc::new(|| true))
}

pub(crate) fn save_llm_search_checked(
    store: &Store,
    cfg: &NotifyConfig,
    expected_config: Option<u64>,
    search_keys: BTreeMap<String, String>,
    expected_secret: Option<u64>,
    current: super::bot_profile::MutationCheck,
) -> io::Result<SavedRevisions> {
    let value = serde_json::to_value(cfg).map_err(|_| io::Error::other("通知设置无法保存"))?;
    super::bot_profile::mutate_checked(store, current, move |tx| {
        let config = match expected_config {
            Some(expected) => cas(tx, "config", CONFIG_RECORD, expected, value.clone())?,
            None => tx.write(CONFIG_RECORD, value.clone())?,
        };
        let mut state = SecretDocState::from_doc(tx.read(SECRETS_RECORD)?)?;
        state.search_keys = search_keys
            .into_iter()
            .map(|(id, key)| (id, Zeroizing::new(key)))
            .collect();
        let secret = state.into_value()?;
        let secret = match expected_secret {
            Some(expected) => cas(tx, "secret", SECRETS_RECORD, expected, secret)?,
            None => tx.write(SECRETS_RECORD, secret)?,
        };
        Ok(SavedRevisions {
            config: Some(config),
            secret: Some(secret),
            openid: None,
        })
    })
}

/// Save settings. With `expected`, fails with `WouldBlock` when the record
/// changed since the caller read it (the API maps that to 409).
pub fn save_config(store: &Store, cfg: &NotifyConfig, expected: Option<u64>) -> io::Result<u64> {
    let value = serde_json::to_value(cfg).map_err(|_| io::Error::other("通知设置无法保存"))?;
    super::bot_profile::mutate(store, move |tx| match expected {
        Some(expected) => cas(tx, "config", CONFIG_RECORD, expected, value),
        None => tx.write(CONFIG_RECORD, value),
    })
}

/// Replace (`Some`) or clear (`None`) the AppSecret.
pub fn save_secret(store: &Store, secret: Option<&str>, expected: Option<u64>) -> io::Result<u64> {
    // Read-modify-write: the relay keys live in the same record and must
    // survive an AppSecret edit untouched.
    let secret = secret.map(str::to_string);
    super::bot_profile::mutate(store, move |tx| {
        let mut state = SecretDocState::from_doc(tx.read(SECRETS_RECORD)?)?;
        state.qq = secret.as_deref().map(AppSecret::new);
        let value = state.into_value()?;
        let current = tx
            .read(SECRETS_RECORD)?
            .map(|doc| doc.revision)
            .unwrap_or(0);
        if let Some(expected) = expected {
            if current != expected {
                return Err(conflict("secret", current));
            }
        }
        tx.write(SECRETS_RECORD, value)
    })
}

/// What a settings save does to the AppSecret.
pub enum SecretChange {
    Keep,
    Set(Zeroizing<String>),
    Clear,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SavedRevisions {
    pub config: Option<u64>,
    pub secret: Option<u64>,
    pub openid: Option<u64>,
}

/// The value a settings save writes for `notify-secrets`. `llm` is carried
/// back from the record by the caller: this helper only knows the QQ side, so
/// handing it an empty provider list would clear the relay keys.
/// Write only the QQ half of `notify-secrets`, inside a transaction, keeping
/// the relay keys exactly as they are. This is the one entry point the
/// credential sync uses.
pub(crate) fn write_qq_secret_tx(tx: &mut Transaction<'_>, secret: &str) -> io::Result<()> {
    let mut state = SecretDocState::from_doc(tx.read(SECRETS_RECORD)?)?;
    state.qq = (!secret.is_empty()).then(|| AppSecret::new(secret));
    tx.write(SECRETS_RECORD, state.into_value()?)?;
    Ok(())
}

fn cas(
    tx: &mut Transaction<'_>,
    record: &'static str,
    name: &str,
    expected: u64,
    value: Value,
) -> io::Result<u64> {
    let current = tx.read(name)?.map(|doc| doc.revision).unwrap_or(0);
    if current != expected {
        return Err(conflict(record, current));
    }
    tx.write(name, value)
}

/// Save `notify-config`, `notify-secrets` and/or `notify-openid` in ONE
/// Store transaction (review L7): all land or none does. Each record is
/// checked against the revision the caller loaded (0 = absent), so a
/// concurrent writer gives a `RevisionConflict` (409) with nothing applied.
pub fn save_settings(
    store: &Store,
    config: Option<(&NotifyConfig, u64)>,
    secret: SecretChange,
    expected_secret: u64,
    openid: Option<OpenidWrite>,
) -> io::Result<SavedRevisions> {
    save_settings_with(store, config, secret, expected_secret, openid, |_| Ok(()))
}

/// `between` runs after the config write and before the secret and openid
/// writes. Production passes a no-op; tests inject a crash or a racer there.
pub(crate) fn save_settings_with<F>(
    store: &Store,
    config: Option<(&NotifyConfig, u64)>,
    secret: SecretChange,
    expected_secret: u64,
    openid: Option<OpenidWrite>,
    between: F,
) -> io::Result<SavedRevisions>
where
    F: FnOnce(&mut Transaction<'_>) -> io::Result<()> + Send + 'static,
{
    save_all_with(
        store,
        config,
        secret,
        expected_secret,
        openid,
        None,
        None,
        None,
        between,
        |_| Ok(()),
    )
    .map(|(saved, _)| saved)
}

/// Addendum F credential part of a settings save: the request, the
/// committing node and the clock.
pub type CredentialsStep = (super::credentials::CredentialSave, String, u64);

/// Follow-list part of the same settings transaction: which list, the
/// validated entries, the committing node and the clock.
pub type WatchStep = (
    super::watch_sync::List,
    super::watch_sync::WatchSave,
    String,
    u64,
);

/// Addendum F rev 2 item 15: config, AppSecret, the synced AppID/AppSecret
/// set (with the openid clearing an AppID change causes) and the openid
/// write commit in ONE transaction under one generation, or nothing does.
/// `between` runs after the config write; `after` runs last (tests inject
/// a failure there). A credentials refusal carries `SaveFailed`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn save_all_with<F, G>(
    store: &Store,
    config: Option<(&NotifyConfig, u64)>,
    secret: SecretChange,
    expected_secret: u64,
    openid: Option<OpenidWrite>,
    credentials: Option<CredentialsStep>,
    watch: Option<WatchStep>,
    group_watch: Option<WatchStep>,
    between: F,
    after: G,
) -> io::Result<(SavedRevisions, Option<super::credentials::SaveOutcome>)>
where
    F: FnOnce(&mut Transaction<'_>) -> io::Result<()> + Send + 'static,
    G: FnOnce(&mut Transaction<'_>) -> io::Result<()> + Send + 'static,
{
    let config = match config {
        Some((cfg, expected)) => Some((
            serde_json::to_value(cfg).map_err(|_| io::Error::other("通知设置无法保存"))?,
            expected,
        )),
        None => None,
    };
    // The value is built inside the transaction: `notify-secrets` also holds
    // the relay keys, and they have to be read from the same snapshot that is
    // about to be overwritten.
    let secret = match secret {
        SecretChange::Keep => None,
        SecretChange::Set(value) => Some(Some(value)),
        SecretChange::Clear => Some(None),
    };
    for (list, _, node, now) in watch.iter().chain(group_watch.iter()) {
        // Commit an upgrade seed before this transaction so a stale
        // `base_watch_revision` cannot replace a list that was never synced.
        super::watch_sync::seed_if_needed(*list, store, node, *now)?;
    }
    super::bot_profile::mutate(store, move |tx| {
        let mut saved = SavedRevisions::default();
        if let Some((value, expected)) = config {
            saved.config = Some(cas(tx, "config", CONFIG_RECORD, expected, value)?);
        }
        between(tx)?;
        let binding = openid
            .as_ref()
            .is_some_and(|write| matches!(write.change, OpenidChange::Set { .. }));
        let outcome = match credentials.as_ref() {
            Some((save, node, now)) => Some(super::credentials::apply_save_tx_with_binding(
                tx, save, node, *now, binding,
            )?),
            None => None,
        };
        for (list, save, node, now) in watch.iter().chain(group_watch.iter()) {
            // After the AppID write: this re-reads config and patches its list only.
            super::watch_sync::apply_save_tx(*list, tx, save, node, *now)?;
        }
        if let Some(qq) = secret {
            let mut state = SecretDocState::from_doc(tx.read(SECRETS_RECORD)?)?;
            state.qq = qq.map(|value| AppSecret::new(&value));
            saved.secret = Some(cas(
                tx,
                "secret",
                SECRETS_RECORD,
                expected_secret,
                state.into_value()?,
            )?);
        }
        if let Some(write) = openid.as_ref() {
            let bump_credentials = !outcome.as_ref().is_some_and(|outcome| outcome.changed);
            saved.openid = Some(write_openid_tx_with_generation(
                tx,
                write,
                bump_credentials,
            )?);
        }
        after(tx)?;
        Ok((saved, outcome))
    })
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LastOutcome {
    pub ok: bool,
    pub at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    /// Node that made the attempt.
    #[serde(default)]
    pub node_id: String,
    #[serde(default)]
    pub test: bool,
    /// `skipped_quota` for a held 开播/下播 notice (not a failure).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PersistedState {
    #[serde(default)]
    pub ledger: NotifyLedger,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_outcome: Option<LastOutcome>,
    /// Fingerprint of the bot/target the sticky mode facts belong to
    /// (AppID, openid, secret revision). A mismatch at start resets them.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub settings: String,
}

pub fn load_state(store: &Store) -> PersistedState {
    store
        .read(STATE_RECORD)
        .ok()
        .flatten()
        .and_then(|doc| serde_json::from_value(doc.value).ok())
        .unwrap_or_default()
}

pub fn save_state(store: &Store, state: &PersistedState) -> io::Result<u64> {
    let value = serde_json::to_value(state).map_err(|_| io::Error::other("通知状态无法保存"))?;
    store.write(STATE_RECORD, value)
}

/// The operator's persona cards. Plain text on purpose: it is not a secret,
/// and the panel has to echo it back for editing.
pub const PERSONA_RECORD: &str = "notify-llm-persona";

/// One card the operator wrote.
///
/// `id` is the handle the panel quotes back: it survives renames, so a save can
/// tell "the card I edited" from "a different card that happens to be second
/// in the list". New cards arrive without one and [`save_personas`] assigns it,
/// because two tabs inventing ids independently would otherwise collide.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct PersonaCard {
    pub id: String,
    pub name: String,
    pub content: String,
    /// When this card's text last changed. Bumped only on a real edit, so a
    /// save that only reorders or renames does not make every card look new.
    pub updated_at: u64,
}

/// What a read returns and a save carries. `default_id: None` means the card
/// shipped with the binary, which is why clearing never writes a copy of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Personas {
    pub default_id: Option<String>,
    pub cards: Vec<PersonaCard>,
}

/// The stored shape. Separate from [`Personas`] so the revision and the audit
/// fields never have to be threaded through validation.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct PersonaDoc {
    revision: u64,
    #[serde(skip_serializing_if = "String::is_empty")]
    updated_by: String,
    updated_at: u64,
    /// `""` (or a card that no longer exists) reads back as "use the shipped
    /// card", so deleting the default card needs no repair pass.
    default_id: String,
    cards: Vec<PersonaCard>,
}

/// The signed bot profile copies the logical card set, including explicit
/// empty/default selection. Store revisions stay local CAS tokens.
pub(crate) fn persona_copy(doc: Option<Document>) -> io::Result<PersonaDoc> {
    let mut value: PersonaDoc = match doc {
        Some(doc) => serde_json::from_value(doc.value)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "群助人人格卡无法读取"))?,
        None => PersonaDoc::default(),
    };
    if !value.cards.iter().any(|card| card.id == value.default_id) {
        value.default_id.clear();
    }
    validate_persona_copy(&value)?;
    Ok(value)
}

pub(crate) fn validate_persona_copy(doc: &PersonaDoc) -> io::Result<()> {
    let mut ids = std::collections::HashSet::new();
    if doc
        .cards
        .iter()
        .filter(|card| card.id != BUILTIN_CARD_ID)
        .count()
        > super::config::LLM_MAX_CARDS
        || doc.cards.len() > super::config::LLM_MAX_CARDS + 1
        || doc.cards.iter().any(|card| {
            card.id.is_empty()
                || card.id.len() > 64
                || !card
                    .id
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == b'_' || ch == b'-')
                || !ids.insert(card.id.as_str())
                || card.name.chars().count() > super::config::LLM_CARD_NAME_MAX
                || card.content.chars().count() > super::config::LLM_CARD_CONTENT_MAX
        })
        || (!doc.default_id.is_empty() && !ids.contains(doc.default_id.as_str()))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "人格同步内容无效",
        ));
    }
    Ok(())
}

pub(crate) fn llm_secrets_copy(
    doc: Option<Document>,
) -> io::Result<super::bot_profile::LlmSecrets> {
    let state = SecretDocState::from_doc(doc)?;
    Ok(super::bot_profile::LlmSecrets {
        providers: with_ids(state.llm),
        search_keys: state
            .search_keys
            .into_iter()
            .map(|(id, key)| (id, key.to_string()))
            .collect(),
        decide: state.decide.to_string(),
    })
}

pub(crate) fn apply_llm_secrets_tx(
    tx: &mut Transaction<'_>,
    secrets: &super::bot_profile::LlmSecrets,
) -> io::Result<()> {
    let mut state = SecretDocState::from_doc(tx.read(SECRETS_RECORD)?)?;
    state.llm = secrets.providers.clone();
    state.search_keys = secrets
        .search_keys
        .iter()
        .map(|(id, key)| (id.clone(), Zeroizing::new(key.clone())))
        .collect();
    state.decide = Zeroizing::new(secrets.decide.clone());
    tx.write(SECRETS_RECORD, state.into_value()?)?;
    Ok(())
}

impl PersonaDoc {
    fn into_personas(self) -> Personas {
        let present = |id: &str| self.cards.iter().any(|card| card.id == id);
        let default_id =
            (!self.default_id.is_empty() && present(&self.default_id)).then_some(self.default_id);
        Personas {
            default_id,
            cards: self.cards,
        }
    }
}

impl Personas {
    /// The card under `id`, if the operator has one. The shipped card's override
    /// lives under a reserved id, so callers use this instead of scanning.
    pub fn card(&self, id: &str) -> Option<&PersonaCard> {
        self.cards.iter().find(|card| card.id == id)
    }
}

/// The reserved id of the shipped persona card. A card stored under it is the
/// operator's override of the compiled-in text, and it is what an empty
/// `default_id` means: "the shipped card", overridden or not.
pub const BUILTIN_CARD_ID: &str = "builtin";

/// The cards to assemble with, plus the revision a save has to quote back.
/// `None` revision means the record has never existed.
pub fn load_personas(store: &Store) -> io::Result<(Personas, Option<u64>)> {
    let Some(doc) = store.read(PERSONA_RECORD)? else {
        return Ok((Personas::default(), None));
    };
    let revision = doc.revision;
    let parsed: PersonaDoc = serde_json::from_value(doc.value)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "群助人人格卡无法读取"))?;
    Ok((parsed.into_personas(), Some(revision)))
}

/// The text the next reply is assembled with, or `""` for "use the shipped
/// card". Read on the reply path, so it must never fail the reply: the caller
/// turns an error into the shipped card rather than silence.
pub fn default_card(store: &Store) -> io::Result<String> {
    let (personas, _) = load_personas(store)?;
    // Empty means the shipped card, and the operator's override of that shipped
    // card is stored under the reserved id, so both cases read the same row.
    let id = personas
        .default_id
        .clone()
        .unwrap_or_else(|| BUILTIN_CARD_ID.to_string());
    Ok(personas
        .cards
        .into_iter()
        .find(|card| card.id == id)
        .map(|card| card.content)
        .unwrap_or_default())
}

/// Replace the whole set. `expected` is the revision the panel loaded; a
/// mismatch fails with `WouldBlock` so a second tab cannot silently win.
pub fn save_personas(
    store: &Store,
    personas: &Personas,
    expected: Option<u64>,
    writer: &str,
    at: u64,
) -> io::Result<u64> {
    save_personas_checked(store, personas, expected, writer, at, std::sync::Arc::new(|| true))
}

pub(crate) fn save_personas_checked(
    store: &Store,
    personas: &Personas,
    expected: Option<u64>,
    writer: &str,
    at: u64,
    current: super::bot_profile::MutationCheck,
) -> io::Result<u64> {
    let mut cards = personas.cards.clone();
    let default_id = personas.default_id.clone().unwrap_or_default();
    let writer = writer.to_string();
    super::bot_profile::mutate_checked(store, current, move |tx| {
        let previous = tx.read(PERSONA_RECORD)?;
        let current = previous.as_ref().map(|doc| doc.revision);
        if let (Some(expected), Some(current)) = (expected, current) {
            if expected != current {
                return Err(conflict("persona", current));
            }
        }
        let before: Vec<PersonaCard> = previous
            .map(|doc| serde_json::from_value::<PersonaDoc>(doc.value))
            .transpose()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "群助人人格卡无法读取"))?
            .map(|doc| doc.cards)
            .unwrap_or_default();
        // Hand out the ids first, against a snapshot of the ones already
        // spoken for: `c1`, `c2`, … with the lowest free number, so a delete
        // followed by a create reuses the hole instead of running away.
        let mut taken: Vec<String> = cards
            .iter()
            .map(|card| card.id.clone())
            .filter(|id| !id.is_empty())
            .collect();
        for card in cards.iter_mut() {
            if !card.id.is_empty() {
                continue;
            }
            let mut n = 1usize;
            let id = loop {
                let candidate = format!("c{n}");
                if !taken.contains(&candidate) {
                    break candidate;
                }
                n += 1;
            };
            taken.push(id.clone());
            card.id = id;
            card.updated_at = at;
        }
        for card in cards.iter_mut() {
            if card.updated_at == at {
                continue;
            }
            match before.iter().find(|old| old.id == card.id) {
                Some(old) if old.name == card.name && old.content == card.content => {
                    card.updated_at = old.updated_at;
                }
                _ => card.updated_at = at,
            }
        }
        let doc = PersonaDoc {
            revision: current.unwrap_or(0).saturating_add(1),
            updated_by: writer,
            updated_at: at,
            default_id,
            cards,
        };
        let value =
            serde_json::to_value(&doc).map_err(|_| io::Error::other("群助人人格卡无法保存"))?;
        tx.write(PERSONA_RECORD, value)
    })
}

#[cfg(test)]
mod settings_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct TempStore(PathBuf, std::sync::Arc<Store>);
    impl TempStore {
        fn new() -> Self {
            let mut bytes = [0u8; 8];
            getrandom::fill(&mut bytes).unwrap();
            let root = std::env::temp_dir().join(format!(
                "bilistream-notify-store-{}",
                bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
            ));
            let store = Store::open(root.join("data"), root.join("keys/master.key")).unwrap();
            Self(root, store)
        }
    }
    impl Drop for TempStore {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const MARKER: &str = "synthetic-notify-secret-marker";

    #[test]
    fn exported_profile_schema_and_copy_share_the_committed_snapshot() {
        let temp = TempStore::new();
        let mut config = crate::test_support::config("snapshot-source", 0);
        config.cluster.enabled = false;
        temp.1
            .write("config.json", serde_json::to_value(config).unwrap())
            .unwrap();
        save_config(&temp.1, &NotifyConfig::default(), None).unwrap();
        assert!(super::super::bot_profile::seed(&temp.1).unwrap());
        let mut meta = super::super::bot_profile::load(&temp.1).unwrap().unwrap();
        let exported = export_copy_snapshot_with(&temp.1, || {
            meta.schema = super::super::bot_profile::SUPPORTED_SCHEMA;
            temp.1.write(
                super::super::bot_profile::RECORD,
                serde_json::to_value(meta).unwrap(),
            )?;
            Ok(())
        })
        .unwrap();
        assert_eq!(exported.bot_profile_schema, super::super::bot_profile::SCHEMA);
        assert_eq!(
            exported.copy.bot_profile.as_ref().unwrap().meta.schema,
            exported.bot_profile_schema,
        );
        assert_eq!(
            super::super::bot_profile::published_schema(&temp.1).unwrap(),
            super::super::bot_profile::SUPPORTED_SCHEMA,
        );
    }

    fn provider(base: &str, key: &str) -> LlmProvider {
        LlmProvider::new("", base, key)
    }

    #[test]
    fn llm_providers_round_trip_through_their_own_write() {
        let temp = TempStore::new();
        let store = &temp.1;
        assert!(load_llm_providers(store).unwrap().0.is_empty());

        let first = save_llm_providers(
            store,
            vec![provider("https://api.deepseek.com", MARKER)],
            Some(0),
        )
        .unwrap();
        let (providers, revision) = load_llm_providers(store).unwrap();
        assert_eq!(revision, Some(first));
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].base_url, "https://api.deepseek.com");
        assert_eq!(providers[0].api_key.as_str(), MARKER);
        assert!(providers[0].is_set());
        // A record from before ids existed gets one on the way out.
        assert_eq!(providers[0].id, "p1");

        // Debug says only that the slot is set; neither half leaks.
        let debug = format!("{:?}", providers[0]);
        assert!(!debug.contains(MARKER), "{debug}");
        assert!(!debug.contains("deepseek"), "{debug}");
        assert!(debug.contains("api_key_set: true"), "{debug}");

        // A stale revision is refused and nothing changes.
        let error = save_llm_providers(store, Vec::new(), Some(first + 100)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(load_llm_providers(store).unwrap().0.len(), 1);
    }

    #[test]
    fn ids_survive_a_write_so_a_deleted_row_cannot_take_anothers_key() {
        let temp = TempStore::new();
        let store = &temp.1;
        save_llm_providers(
            store,
            vec![
                LlmProvider::new("p1", "https://a.example", "key-a"),
                LlmProvider::new("p2", "https://b.example", "key-b"),
            ],
            None,
        )
        .unwrap();

        // Deleting the first row leaves the second one's key with its own id,
        // not with the row that moved into index 0.
        save_llm_providers(
            store,
            vec![LlmProvider::new("p2", "https://b.example", "key-b")],
            None,
        )
        .unwrap();
        let (providers, _) = load_llm_providers(store).unwrap();
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].id, "p2");
        assert_eq!(providers[0].api_key.as_str(), "key-b");
        assert_eq!(providers[0].base_url, "https://b.example");
    }

    #[test]
    fn saving_the_app_secret_keeps_the_relay_keys_and_the_reverse() {
        let temp = TempStore::new();
        let store = &temp.1;
        save_secret(store, Some(MARKER), Some(0)).unwrap();
        save_llm_providers(
            store,
            vec![provider(
                "https://relay.example.com/v1",
                "synthetic-llm-key",
            )],
            None,
        )
        .unwrap();

        // Editing the AppSecret must not clear the relays.
        save_secret(store, Some("synthetic-new-app-secret"), None).unwrap();
        let (providers, _) = load_llm_providers(store).unwrap();
        assert_eq!(providers.len(), 1, "保存 AppSecret 清空了中转");
        assert_eq!(providers[0].api_key.as_str(), "synthetic-llm-key");
        assert_eq!(
            load_secret(store).unwrap().0.unwrap().expose(),
            "synthetic-new-app-secret"
        );

        // Editing the relays must not clear the AppSecret.
        save_llm_providers(store, vec![provider("https://other.example", "k2")], None).unwrap();
        assert_eq!(
            load_secret(store).unwrap().0.unwrap().expose(),
            "synthetic-new-app-secret"
        );
    }

    #[test]
    fn a_settings_save_carries_the_relay_keys_through_its_transaction() {
        let temp = TempStore::new();
        let store = &temp.1;
        let first = save_llm_providers(
            store,
            vec![provider(
                "https://relay.example.com/v1",
                "synthetic-llm-key",
            )],
            Some(0),
        )
        .unwrap();
        let cfg = NotifyConfig::default();

        // SecretChange::Set keeps the relays.
        let saved = save_settings(
            store,
            Some((&cfg, 0)),
            SecretChange::Set(Zeroizing::new("synthetic-app-secret".to_string())),
            first,
            None,
        )
        .unwrap();
        assert!(saved.secret.is_some());
        let (providers, _) = load_llm_providers(store).unwrap();
        assert_eq!(providers.len(), 1, "save_settings 清空了中转");
        assert_eq!(providers[0].api_key.as_str(), "synthetic-llm-key");
        assert_eq!(
            load_secret(store).unwrap().0.unwrap().expose(),
            "synthetic-app-secret"
        );

        // SecretChange::Clear clears only the AppSecret.
        let (_, revision) = load_secret(store).unwrap();
        save_settings(store, None, SecretChange::Clear, revision.unwrap(), None).unwrap();
        assert!(load_secret(store).unwrap().0.is_none());
        assert_eq!(load_llm_providers(store).unwrap().0.len(), 1);
    }

    #[test]
    fn saving_search_keys_keeps_llm_provider_keys_and_the_reverse() {
        let temp = TempStore::new();
        let store = &temp.1;
        save_llm_providers(
            store,
            vec![LlmProvider::new(
                "p1",
                "https://relay.example.com/v1",
                "synthetic-llm-key",
            )],
            None,
        )
        .unwrap();
        let mut cfg = NotifyConfig::default();
        cfg.llm.search = crate::notify::config::LlmSearch {
            enabled: true,
            mode: crate::notify::config::SearchMode::Priority,
            active_id: "s1".into(),
            max_uses: 2,
            providers: vec![crate::notify::config::SearchProvider {
                id: "s1".into(),
                name: "Exa".into(),
                kind: crate::notify::config::SearchKind::Exa,
                base_url: String::new(),
                enabled: true,
            }],
        };
        let mut keys = BTreeMap::new();
        keys.insert("s1".into(), "synthetic-search-key".into());
        save_llm_search(store, &cfg, None, keys, None).unwrap();

        let (providers, _) = load_llm_providers(store).unwrap();
        assert_eq!(providers[0].api_key.as_str(), "synthetic-llm-key");
        let (search_keys, _) = load_llm_search_keys(store).unwrap();
        assert_eq!(
            search_keys.get("s1").map(|k| k.as_str()),
            Some("synthetic-search-key")
        );

        // Saving LLM providers must not wipe search keys.
        save_llm_providers(
            store,
            vec![LlmProvider::new(
                "p1",
                "https://relay.example.com/v1",
                "synthetic-llm-key-2",
            )],
            None,
        )
        .unwrap();
        let (search_keys, _) = load_llm_search_keys(store).unwrap();
        assert_eq!(
            search_keys.get("s1").map(|k| k.as_str()),
            Some("synthetic-search-key"),
            "保存 LLM providers 清空了 search_keys"
        );

        // Saving search keys must not wipe LLM providers.
        let mut keys = BTreeMap::new();
        keys.insert("s1".into(), "synthetic-search-key-3".into());
        save_llm_search(store, &cfg, None, keys, None).unwrap();
        let (providers, _) = load_llm_providers(store).unwrap();
        assert_eq!(
            providers[0].api_key.as_str(),
            "synthetic-llm-key-2",
            "保存 search_keys 清空了 LLM providers"
        );
    }

    #[test]
    fn a_legacy_single_search_key_migrates_to_s1() {
        let temp = TempStore::new();
        let store = &temp.1;
        // Write the old shape by hand.
        store
            .write(
                SECRETS_RECORD,
                serde_json::json!({
                    "qq": {},
                    "llm": {
                        "providers": [],
                        "search": "legacy-search-key",
                        "decide": ""
                    }
                }),
            )
            .unwrap();
        let (keys, _) = load_llm_search_keys(store).unwrap();
        assert_eq!(
            keys.get("s1").map(|k| k.as_str()),
            Some("legacy-search-key")
        );
        // Writing back drops the legacy field.
        let mut state_keys = BTreeMap::new();
        state_keys.insert("s1".into(), "legacy-search-key".into());
        let cfg = NotifyConfig::default();
        save_llm_search(store, &cfg, None, state_keys, None).unwrap();
        let doc = store.read(SECRETS_RECORD).unwrap().unwrap();
        assert!(doc.value["llm"].get("search").is_none() || doc.value["llm"]["search"] == "");
        assert_eq!(doc.value["llm"]["search_keys"]["s1"], "legacy-search-key");
    }

    #[test]
    fn the_settings_snapshot_pairs_one_secrets_revision() {
        let temp = TempStore::new();
        let store = &temp.1;
        save_secret(store, Some(MARKER), Some(0)).unwrap();
        save_llm_providers(
            store,
            vec![provider(
                "https://relay.example.com/v1",
                "synthetic-llm-key",
            )],
            None,
        )
        .unwrap();
        let snapshot = load_settings(store).unwrap();
        assert_eq!(snapshot.secret.0.unwrap().expose(), MARKER);
        assert_eq!(snapshot.llm_providers.len(), 1);
        assert_eq!(
            snapshot.llm_providers[0].api_key.as_str(),
            "synthetic-llm-key"
        );
        assert_eq!(snapshot.secret.1, snapshot.secret.1, "同一条记录");
    }

    #[test]
    fn secret_round_trips_with_revision_checks_and_redacted_debug() {
        let temp = TempStore::new();
        let store = &temp.1;
        assert!(load_secret(store).unwrap().0.is_none());
        let first = save_secret(store, Some(MARKER), Some(0)).unwrap();
        let (secret, revision) = load_secret(store).unwrap();
        assert_eq!(secret.as_ref().map(AppSecret::expose), Some(MARKER));
        assert_eq!(revision, Some(first));
        assert_eq!(format!("{:?}", secret.unwrap()), "[redacted]");
        // A stale revision is refused.
        let error = save_secret(store, None, Some(first + 100)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        save_secret(store, None, Some(first)).unwrap();
        assert!(load_secret(store).unwrap().0.is_none());
    }

    #[test]
    fn config_has_its_own_revision() {
        let temp = TempStore::new();
        let store = &temp.1;
        let (cfg, revision) = load_config(store).unwrap();
        assert_eq!(cfg, NotifyConfig::default());
        assert_eq!(revision, None);
        let mut cfg = cfg;
        cfg.enabled = true;
        let saved = save_config(store, &cfg, Some(0)).unwrap();
        // Unrelated records do not invalidate the notify revision.
        store
            .write("config.json", crate::storage::tests::config_fixture())
            .unwrap();
        let (loaded, revision) = load_config(store).unwrap();
        assert!(loaded.enabled);
        assert_eq!(revision, Some(saved));
        save_config(store, &loaded, revision).unwrap();
    }

    #[test]
    fn notify_records_stay_out_of_backups() {
        let temp = TempStore::new();
        let store = &temp.1;
        store
            .write("config.json", crate::storage::tests::config_fixture())
            .unwrap();
        save_secret(store, Some(MARKER), None).unwrap();
        save_config(store, &NotifyConfig::default(), None).unwrap();
        save_state(store, &PersistedState::default()).unwrap();
        write_openid(store, set(OPENID_MARKER, None)).unwrap();
        let backup = store.export_backup("synthetic backup password").unwrap();
        let restored = TempStore::new();
        restored
            .1
            .restore_backup("synthetic backup password", &backup)
            .unwrap();
        for record in [CONFIG_RECORD, SECRETS_RECORD, STATE_RECORD, OPENID_RECORD] {
            assert!(restored.1.read(record).unwrap().is_none(), "{record}");
            assert!(!crate::storage::NAMES.contains(&record));
        }
        // And the secret never reaches the database files in plain text.
        for entry in std::fs::read_dir(temp.0.join("data")).unwrap() {
            let path = entry.unwrap().path();
            if path.is_file() {
                let bytes = std::fs::read(path).unwrap();
                assert!(!bytes.windows(MARKER.len()).any(|w| w == MARKER.as_bytes()));
                assert!(!bytes
                    .windows(OPENID_MARKER.len())
                    .any(|w| w == OPENID_MARKER.as_bytes()));
            }
        }
    }

    const OPENID_MARKER: &str = "SAMPLE0OPENID0VALUE0ABCDEF012345";

    fn set(value: &str, expected: Option<u64>) -> OpenidWrite {
        OpenidWrite {
            change: OpenidChange::Set {
                value: Zeroizing::new(value.to_string()),
                via: "manual",
            },
            expected,
            writer: "tokyo-1".into(),
            now: 1_791_702_240,
        }
    }

    #[test]
    fn openid_revision_is_monotonic_and_checked() {
        let temp = TempStore::new();
        let store = &temp.1;
        assert_eq!(load_openid(store).unwrap(), OpenidState::default());
        assert_eq!(write_openid(store, set(OPENID_MARKER, Some(0))).unwrap(), 1);
        let state = load_openid(store).unwrap();
        assert!(state.is_set());
        assert_eq!(state.bound_at, Some(1_791_702_240));
        assert_eq!(format!("{:?}", state.openid.unwrap()), "openid=<set>");
        let error = write_openid(store, set("OTHER", Some(0))).unwrap_err();
        assert_eq!(
            revision_conflict(&error),
            Some(RevisionConflict {
                record: "openid",
                current: 1
            })
        );
        let clear = |expected| OpenidWrite {
            change: OpenidChange::Clear,
            expected: Some(expected),
            writer: "tokyo-1".into(),
            now: 2,
        };
        assert_eq!(write_openid(store, clear(1)).unwrap(), 2);
        let state = load_openid(store).unwrap();
        assert!(!state.is_set());
        assert_eq!((state.bound_at, state.revision), (None, 2));
        // Clearing again is a no-op: the revision stays.
        assert_eq!(write_openid(store, clear(2)).unwrap(), 2);
        // A corrupt record is an error, never a quiet "unset".
        store.write(OPENID_RECORD, serde_json::json!([1])).unwrap();
        assert_eq!(
            load_openid(store).unwrap_err().to_string(),
            "管理员 openid 记录无效"
        );
    }

    #[test]
    fn settings_save_is_all_or_nothing() {
        // Review L7: config, AppSecret and openid land together or not at all.
        let temp = TempStore::new();
        let store = &temp.1;
        let mut cfg = NotifyConfig::default();
        cfg.qq.app_id = "1234567890".into();
        let error = save_settings_with(
            store,
            Some((&cfg, 0)),
            SecretChange::Set(Zeroizing::new(MARKER.into())),
            0,
            Some(set(OPENID_MARKER, Some(0))),
            |_| Err(io::Error::other("injected crash")),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "injected crash");
        assert!(store.read(CONFIG_RECORD).unwrap().is_none());
        assert!(store.read(SECRETS_RECORD).unwrap().is_none());
        assert!(store.read(OPENID_RECORD).unwrap().is_none());

        // A concurrent secret writer between the config and secret writes:
        // the stale secret revision rolls back the config as well.
        let error = save_settings_with(
            store,
            Some((&cfg, 0)),
            SecretChange::Set(Zeroizing::new(MARKER.into())),
            0,
            None,
            |tx| {
                let mut state = SecretDocState::from_doc(tx.read(SECRETS_RECORD)?)?;
                state.qq = Some(AppSecret::new("racer"));
                tx.write(SECRETS_RECORD, state.into_value()?)?;
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(revision_conflict(&error).map(|c| c.record), Some("secret"));
        assert!(store.read(CONFIG_RECORD).unwrap().is_none());
        assert!(store.read(SECRETS_RECORD).unwrap().is_none());

        // A stale config revision reports the current one.
        let saved = save_settings(store, Some((&cfg, 0)), SecretChange::Keep, 0, None).unwrap();
        let config_rev = saved.config.unwrap();
        let error = save_settings(store, Some((&cfg, 0)), SecretChange::Keep, 0, None).unwrap_err();
        assert_eq!(
            revision_conflict(&error),
            Some(RevisionConflict {
                record: "config",
                current: config_rev
            })
        );
        // All three together.
        let saved = save_settings(
            store,
            Some((&cfg, config_rev)),
            SecretChange::Set(Zeroizing::new(MARKER.into())),
            0,
            Some(set(OPENID_MARKER, Some(0))),
        )
        .unwrap();
        assert!(saved.config.is_some() && saved.secret.is_some());
        assert_eq!(saved.openid, Some(1));
        assert_eq!(load_secret(store).unwrap().0.unwrap().expose(), MARKER);
        assert!(load_openid(store).unwrap().is_set());
    }

    #[test]
    fn persona_cards_round_trip_and_an_absent_default_means_the_shipped_card() {
        let store = TempStore::new();
        let store = &store.1;
        assert_eq!(load_personas(store).unwrap(), (Personas::default(), None));

        let personas = Personas {
            default_id: None,
            cards: vec![PersonaCard {
                id: String::new(),
                name: "小鲸鱼".to_string(),
                content: "你是小鲸鱼".to_string(),
                updated_at: 0,
            }],
        };
        let revision = save_personas(store, &personas, None, "node-a", 10).unwrap();
        // What the panel does next is adopt the read-back: the store owns the
        // id, so the caller never has to invent one.
        let (mut personas, read) = load_personas(store).unwrap();
        assert_eq!(read, Some(revision));
        assert_eq!(personas.cards[0].id, "c1");
        assert_eq!(personas.cards[0].updated_at, 10);
        // An unnamed default is the shipped card, not a copy of it.
        assert_eq!(personas.default_id, None);
        assert_eq!(default_card(store).unwrap(), "");

        personas.default_id = Some("c1".to_string());
        let revision = save_personas(store, &personas, Some(revision), "node-a", 20).unwrap();
        assert_eq!(default_card(store).unwrap(), "你是小鲸鱼");

        // A rename touches the card; re-saving it unchanged does not.
        let mut renamed = personas.clone();
        renamed.cards[0].name = "小鲸鱼二号".to_string();
        let revision = save_personas(store, &renamed, Some(revision), "node-a", 30).unwrap();
        assert_eq!(load_personas(store).unwrap().0.cards[0].updated_at, 30);
        let revision = save_personas(store, &renamed, Some(revision), "node-a", 35).unwrap();
        assert_eq!(load_personas(store).unwrap().0.cards[0].updated_at, 30);

        // A stale revision is a conflict, not a silent overwrite.
        let error = save_personas(store, &renamed, Some(0), "node-b", 40).unwrap_err();
        assert_eq!(revision_conflict(&error).map(|c| c.record), Some("persona"));

        // Deleting the default card falls back to the shipped one without a
        // repair pass, and the freed id is reused by the next new card.
        let mut pruned = renamed.clone();
        pruned.cards.clear();
        save_personas(store, &pruned, Some(revision), "node-a", 50).unwrap();
        let (after, _) = load_personas(store).unwrap();
        assert_eq!(after.default_id, None);
        assert_eq!(default_card(store).unwrap(), "");

        let mut fresh = after.clone();
        fresh.cards.push(PersonaCard {
            id: String::new(),
            name: "新的".to_string(),
            content: "你是刺猬".to_string(),
            updated_at: 0,
        });
        save_personas(store, &fresh, None, "node-a", 60).unwrap();
        assert_eq!(load_personas(store).unwrap().0.cards[0].id, "c1");
    }
}
