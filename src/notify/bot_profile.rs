//! One versioned projection of the logical QQ bot. Existing documents remain
//! canonical; only metadata and an incomplete inbound copy live here.
//!
//! Secrets, raw QQ identities and memory bodies travel exclusively on the
//! signed member channel. Debug/status expose stamps and booleans only.

use super::{config, credentials, groups, llm::memory, store};
use crate::storage::{Document, Store, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;

mod resources;
mod lifecycle;
pub(crate) use lifecycle::{
    activate_lifecycle, lifecycle_upgrade_status, character_upgrade_status, initialize_characters,
    route_groups_upgrade_status,
    plugin_upgrade_status, plugins_ready,
};
pub(crate) use resources::changed as resources_changed;
pub(crate) use resources::changing as resources_changing;
pub(crate) use resources::changed_locked as resources_changed_locked;

pub const RECORD: &str = "notify-bot-profile";
pub const PENDING_RECORD: &str = "notify-bot-profile-pending";
pub const PENDING_META_RECORD: &str = "notify-bot-profile-pending-meta";
pub const WIRE_LIMIT: usize = 4 * 1024 * 1024;
pub(crate) const SCHEMA: u8 = 3;
pub(crate) const LIFECYCLE_SCHEMA: u8 = 4;
pub(crate) const CHARACTER_SCHEMA: u8 = 5;
pub(crate) const ROUTE_GROUP_SCHEMA: u8 = 6;
pub(crate) const PLUGIN_SCHEMA: u8 = 7;
pub(crate) const SUPPORTED_SCHEMA: u8 = PLUGIN_SCHEMA;

pub(crate) fn supported_schema(schema: u8) -> bool {
    (SCHEMA..=SUPPORTED_SCHEMA).contains(&schema)
}

pub(crate) fn active_schema(store: &Store) -> io::Result<u8> {
    let base = super::llm::learning::lifecycle_state(store)
        .map(|state| {
            if state.as_ref().is_some_and(|state| state.plugins_initialized) {
                PLUGIN_SCHEMA
            } else if state.as_ref().is_some_and(|state| state.characters_initialized) {
                CHARACTER_SCHEMA
            } else if state.is_some() {
                LIFECYCLE_SCHEMA
            } else {
                SCHEMA
            }
        })
        .map_err(|error| io::Error::other(error.to_string()))?;
    let config = store::load_config(store)?.0;
    Ok(
        if config.llm.requires_route_groups() || published_schema(store)? >= ROUTE_GROUP_SCHEMA {
            base.max(ROUTE_GROUP_SCHEMA)
        } else {
            base
        },
    )
}

pub(crate) fn published_schema(store: &Store) -> io::Result<u8> {
    Ok(load(store)?.map_or(SCHEMA, |meta| meta.schema.max(SCHEMA)))
}

pub(crate) fn runtime_schema() -> u8 {
    super::local_bot_profile()
        .and_then(|status| status.schema)
        .unwrap_or(SCHEMA)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stamp {
    pub revision: u64,
    pub writer: String,
}

impl Stamp {
    fn valid(&self) -> bool {
        self.revision > 0 && valid_node(&self.writer)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Meta {
    /// Persisted semantics, distinct from the transport envelope. Only the
    /// selected writer may upgrade an existing installation's policy.
    pub schema: u8,
    pub stamp: Stamp,
    pub send_revision: u64,
    pub credentials_generation: u64,
    pub binding: Stamp,
    pub knowledge_receipt: String,
    #[serde(default)]
    pub behavior_fingerprints: BTreeMap<String, String>,
    /// A knowledge edit is committed separately. Neither export nor runtime
    /// may combine its new corpus with the old published profile.
    #[serde(default)]
    pub text_pending: bool,
    resources: resources::Stamp,
}

/// Cached by the notifier for heartbeat/status. No disk read belongs on the
/// heartbeat path, and no private record value belongs in this projection.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<u8>,
    pub revision: u64,
    pub writer: String,
    pub send_revision: u64,
    pub credentials_generation: u64,
    pub profile_current: bool,
    pub assistant_enabled: bool,
    pub text_configured: bool,
    pub text_data_current: bool,
    pub resources_missing: bool,
    pub pending_revision: Option<u64>,
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_current: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub control_waits: Vec<super::bot_control::Wait>,
}

/// Read during settings reload on a blocking worker. Runtime adds its control
/// readiness separately; it never changes the shared configuration stamp.
pub fn status(store: &Store) -> io::Result<Status> {
    let _publication = super::llm::knowledge::replication::publication(store)?;
    let receipt = super::llm::knowledge::replication::receipt(store)?;
    let snapshot = store::settings_records(store)?;
    let cfg = store::parse_config(snapshot.get(store::CONFIG_RECORD).cloned())?.0;
    let secrets = store::llm_secrets_copy(snapshot.get(store::SECRETS_RECORD).cloned())?;
    let mut result = Status {
        assistant_enabled: cfg.llm.enabled,
        text_configured: super::llm::ready(&cfg.llm, &secrets.providers),
        pending_revision: pending_stamp(snapshot.get(PENDING_META_RECORD).cloned())?
            .map(|stamp| stamp.revision),
        ..Default::default()
    };
    let Some(meta) = parse_meta(snapshot.get(RECORD).cloned())? else {
        result.reason = Some("profile_missing".into());
        return Ok(result);
    };
    result.revision = meta.stamp.revision;
    result.schema = (meta.schema > SCHEMA).then_some(meta.schema);
    result.writer = meta.stamp.writer.clone();
    result.send_revision = meta.send_revision;
    result.credentials_generation = meta.credentials_generation;
    result.resources_missing = !resources::snapshot(store)?.available(
        store,
        &groups::parse_roster(snapshot.get(groups::GROUPS_RECORD).cloned())?,
        &meta.resources,
    )?;
    result.text_data_current = !meta.text_pending && meta.knowledge_receipt == receipt;
    let credentials =
        credentials::parse_meta(snapshot.get(credentials::CREDENTIALS_RECORD).cloned())?;
    let binding = store::parse_openid(snapshot.get(store::OPENID_RECORD).cloned())?;
    let expected_schema = active_schema(store)?;
    result.profile_current = meta.schema == expected_schema
        && meta.credentials_generation == credentials.generation
        && meta.binding
            == (Stamp {
                revision: binding.revision,
                writer: binding.writer,
            })
        && result.pending_revision.is_none();
    result.reason = if result.pending_revision.is_some() {
        Some("profile_pending")
    } else if meta.text_pending {
        Some("text_publication_pending")
    } else if !result.text_data_current {
        Some("text_data_pending")
    } else if meta.schema != expected_schema {
        Some("profile_pending")
    } else if !result.profile_current {
        Some("credentials_pending")
    } else if result.assistant_enabled && !result.text_configured {
        Some("text_not_configured")
    } else {
        None
    }
    .map(str::to_string);
    Ok(result)
}

/// Explicit allowlist: no local proxy, QQ endpoint, AppID, watch revision or
/// installation path can accidentally enter this shared settings projection.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    enabled: bool,
    events: BTreeMap<String, bool>,
    cooldown_secs: u64,
    critical_cooldown_secs: u64,
    confirm_secs: u64,
    recovery_hold_secs: u64,
    quorum_confirm_secs: u64,
    coalesce_secs: u64,
    quiet_hours: Option<String>,
    style: String,
    no_quorum_grace_secs: u64,
    strict_single_sender: bool,
    commands_enabled: bool,
    live_events_enabled: bool,
    keep_online: bool,
    llm: config::LlmConfig,
}

impl Settings {
    fn from_config(cfg: &config::NotifyConfig) -> Self {
        Self {
            enabled: cfg.enabled,
            events: cfg.events.clone(),
            cooldown_secs: cfg.cooldown_secs,
            critical_cooldown_secs: cfg.critical_cooldown_secs,
            confirm_secs: cfg.confirm_secs,
            recovery_hold_secs: cfg.recovery_hold_secs,
            quorum_confirm_secs: cfg.quorum_confirm_secs,
            coalesce_secs: cfg.coalesce_secs,
            quiet_hours: cfg.quiet_hours.clone(),
            style: cfg.style.clone(),
            no_quorum_grace_secs: cfg.no_quorum_grace_secs,
            strict_single_sender: cfg.strict_single_sender,
            commands_enabled: cfg.commands_enabled,
            live_events_enabled: cfg.live_events_enabled,
            keep_online: cfg.qq.keep_online,
            llm: cfg.llm.clone(),
        }
    }

    fn apply(&self, cfg: &mut config::NotifyConfig) {
        cfg.enabled = self.enabled;
        cfg.events = self.events.clone();
        cfg.cooldown_secs = self.cooldown_secs;
        cfg.critical_cooldown_secs = self.critical_cooldown_secs;
        cfg.confirm_secs = self.confirm_secs;
        cfg.recovery_hold_secs = self.recovery_hold_secs;
        cfg.quorum_confirm_secs = self.quorum_confirm_secs;
        cfg.coalesce_secs = self.coalesce_secs;
        cfg.quiet_hours = self.quiet_hours.clone();
        cfg.style = self.style.clone();
        cfg.no_quorum_grace_secs = self.no_quorum_grace_secs;
        cfg.strict_single_sender = self.strict_single_sender;
        cfg.commands_enabled = self.commands_enabled;
        cfg.live_events_enabled = self.live_events_enabled;
        cfg.qq.keep_online = self.keep_online;
        cfg.llm = self.llm.clone();
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LlmSecrets {
    pub providers: Vec<store::LlmProvider>,
    pub search_keys: BTreeMap<String, String>,
    pub decide: String,
}

impl Drop for LlmSecrets {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        for value in self.search_keys.values_mut() {
            value.zeroize();
        }
        self.decide.zeroize();
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Copy {
    schema: u8,
    pub meta: Meta,
    settings: Settings,
    secrets: LlmSecrets,
    personas: store::PersonaDoc,
    groups: groups::Roster,
    memory: Value,
}

impl std::fmt::Debug for Copy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BotProfileCopy")
            .field("schema", &self.schema)
            .field("stamp", &self.meta.stamp)
            .field("send_revision", &self.meta.send_revision)
            .field("credentials_generation", &self.meta.credentials_generation)
            .field("group_count", &self.groups.groups.len())
            .finish_non_exhaustive()
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "机器人同步内容无效")
}

#[derive(Debug)]
struct TooLarge;
impl std::fmt::Display for TooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("机器人同步内容超过 4 MiB，请减少记忆或配置内容")
    }
}
impl std::error::Error for TooLarge {}

pub(crate) fn too_large() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, TooLarge)
}

pub(crate) fn is_too_large(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|error| error.is::<TooLarge>())
}

fn valid_node(node: &str) -> bool {
    !node.is_empty() && node.len() <= 128 && !node.chars().any(char::is_control)
}

pub(crate) fn valid_receipt(receipt: &str) -> bool {
    receipt.len() == 64
        && receipt
            .bytes()
            .all(|ch| ch.is_ascii_digit() || (b'a'..=b'f').contains(&ch))
}

pub(crate) fn parse_meta(doc: Option<Document>) -> io::Result<Option<Meta>> {
    doc.map(|doc| {
        let meta: Meta = serde_json::from_value(doc.value).map_err(|_| invalid())?;
        if !supported_schema(meta.schema)
            || !meta.stamp.valid()
            || meta.send_revision == 0
            || meta.send_revision > meta.stamp.revision
            || !valid_receipt(&meta.knowledge_receipt)
            || !valid_behavior_index(&meta.behavior_fingerprints)
            || !meta.resources.valid()
        {
            return Err(invalid());
        }
        Ok(meta)
    })
    .transpose()
}

pub fn load(store: &Store) -> io::Result<Option<Meta>> {
    parse_meta(store.read(RECORD)?)
}

fn valid_behavior_index(index: &BTreeMap<String, String>) -> bool {
    index.len() <= 256
        && index
            .iter()
            .all(|(audience, fingerprint)| valid_receipt(audience) && valid_receipt(fingerprint))
}

fn write_meta(tx: &mut Transaction<'_>, meta: &Meta) -> io::Result<()> {
    tx.write(RECORD, serde_json::to_value(meta).map_err(|_| invalid())?)?;
    Ok(())
}

/// Domain writes share one small authorization/CAS boundary. Existing API
/// record revisions remain authoritative for drafts; the captured profile
/// stamp also rejects a concurrent change to a different shared document.
struct WriteGuard {
    writer: String,
    cluster: bool,
    revisions: Vec<(&'static str, Option<u64>)>,
    base: Option<Stamp>,
}

impl WriteGuard {
    fn capture(store: &Store) -> io::Result<Self> {
        let names = [
            "config.json",
            crate::cluster::membership::LOCAL_RECORD,
            crate::cluster::membership::MANIFEST_RECORD,
            RECORD,
        ];
        let records = store.read_many(&names)?;
        if crate::cluster::membership::execution_hold(store)?.is_some() {
            return Err(write_refused("membership_change"));
        }
        let config = records.get("config.json").map(|doc| &doc.value);
        let cluster = config.is_some_and(|cfg| cfg["cluster"]["enabled"] == true);
        if cluster {
            super::check_writer("保存机器人设置").map_err(write_denied)?;
        }
        let writer = config
            .and_then(|cfg| cfg["cluster"]["node_id"].as_str())
            .filter(|id| !id.is_empty())
            .unwrap_or("local")
            .to_string();
        Ok(Self {
            writer,
            cluster,
            revisions: names[..3]
                .iter()
                .map(|name| (*name, records.get(*name).map(|doc| doc.revision)))
                .collect(),
            base: parse_meta(records.get(RECORD).cloned())?.map(|meta| meta.stamp),
        })
    }

    fn check(&self, tx: &Transaction<'_>) -> io::Result<()> {
        if self.cluster {
            super::check_writer("保存机器人设置").map_err(write_denied)?;
        }
        for (name, expected) in &self.revisions {
            if tx.read(name)?.map(|doc| doc.revision) != *expected {
                return Err(write_refused("membership_changed"));
            }
        }
        if parse_meta(tx.read(RECORD)?)?.map(|meta| meta.stamp) != self.base {
            return Err(write_refused("profile_conflict"));
        }
        if pending_stamp(tx.read(PENDING_META_RECORD)?)?.is_some() {
            return Err(write_refused("profile_pending"));
        }
        Ok(())
    }
}

#[derive(Debug)]
struct WriteRefused(super::Refusal);

impl std::fmt::Display for WriteRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.message)
    }
}

impl std::error::Error for WriteRefused {}

fn write_refused(code: &'static str) -> io::Error {
    write_denied(super::Refusal::simple(
        code,
        "机器人设置正在同步或已切换写入节点，请刷新后重试",
    ))
}

fn write_denied(refusal: super::Refusal) -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, WriteRefused(refusal))
}

pub fn refusal(error: &io::Error) -> Option<super::Refusal> {
    error
        .get_ref()
        .and_then(|error| error.downcast_ref::<WriteRefused>())
        .map(|error| error.0.clone())
}

/// Fields whose change revokes an in-flight send. Memory content alone is
/// excluded, and config's local transport/watch fields keep their own rules.
fn send_projection(tx: &Transaction<'_>) -> io::Result<Value> {
    let cfg = store::parse_config(tx.read(store::CONFIG_RECORD)?)?.0;
    Ok(serde_json::json!({
        "settings": Settings::from_config(&cfg),
        "secrets": store::llm_secrets_copy(tx.read(store::SECRETS_RECORD)?)?,
        "personas": tx.read(store::PERSONA_RECORD)?.map(|doc| doc.value),
        "groups": roster_projection(tx)?,
        "credentials": tx.read(credentials::CREDENTIALS_RECORD)?.map(|doc| doc.value),
        "binding": tx.read(store::OPENID_RECORD)?.map(|doc| doc.value),
    }))
}

fn roster_projection(tx: &Transaction<'_>) -> io::Result<Value> {
    let roster = groups::parse_roster(tx.read(groups::GROUPS_RECORD)?)?;
    let targets: Vec<Value> = roster
        .groups
        .iter()
        .map(|group| {
            serde_json::json!({
                "local_id": group.local_id, "openid": group.openid,
                "present": group.present, "active": group.active,
                "enabled": group.enabled, "assistant": group.assistant, "name": group.name,
            })
        })
        .collect();
    Ok(Value::Array(targets))
}

fn bump_tx(
    tx: &mut Transaction<'_>,
    writer: &str,
    receipt: &str,
    send_changed: bool,
    resources: Option<&resources::Snapshot>,
    unchanged_control_groups: Option<&HashSet<u32>>,
    target_schema: Option<u8>,
) -> io::Result<()> {
    if !valid_receipt(receipt) || !valid_node(writer) {
        return Err(invalid());
    }
    let previous = parse_meta(tx.read(RECORD)?)?;
    let mut schema = target_schema.unwrap_or_else(|| {
        previous
            .as_ref()
            .map_or(SCHEMA, |meta| meta.schema.max(SCHEMA))
    });
    let config = store::parse_config(tx.read(store::CONFIG_RECORD)?)?.0;
    if let Some(routes) = &config.llm.reply_routes {
        config::validate_model_routes(routes).map_err(|_| invalid())?;
    }
    config::validate_model_routes(&config.llm.planner_routes).map_err(|_| invalid())?;
    config
        .llm
        .image_generation
        .validate()
        .map_err(|_| invalid())?;
    if config.llm.requires_route_groups() {
        schema = schema.max(ROUTE_GROUP_SCHEMA);
    }
    if !supported_schema(schema) || previous.as_ref().is_some_and(|meta| meta.schema > schema) {
        return Err(invalid());
    }
    if schema >= ROUTE_GROUP_SCHEMA
        && previous
            .as_ref()
            .is_none_or(|meta| meta.schema < ROUTE_GROUP_SCHEMA)
    {
        lifecycle::require_route_group_members(tx)?;
    }
    if schema >= PLUGIN_SCHEMA && previous.as_ref().is_none_or(|meta| meta.schema < PLUGIN_SCHEMA) {
        lifecycle::require_plugin_members(tx)?;
    }
    let policy_changed = previous.as_ref().is_some_and(|meta| meta.schema != schema);
    let revision = previous
        .as_ref()
        .map_or(0, |meta| meta.stamp.revision)
        .checked_add(1)
        .ok_or_else(invalid)?;
    let binding = store::parse_openid(tx.read(store::OPENID_RECORD)?)?;
    let resource_stamp = match &previous {
        Some(meta) => meta.resources.clone(),
        None => resources.ok_or_else(invalid)?.ensure_binding(tx)?,
    };
    let meta = Meta {
        schema,
        stamp: Stamp {
            revision,
            writer: writer.to_string(),
        },
        send_revision: if send_changed || policy_changed || previous.is_none() {
            revision
        } else {
            previous
                .as_ref()
                .map_or(revision, |meta| meta.send_revision)
        },
        credentials_generation: credentials::load_meta_tx(tx)?.generation,
        binding: Stamp {
            revision: binding.revision,
            writer: binding.writer,
        },
        knowledge_receipt: receipt.to_string(),
        behavior_fingerprints: previous
            .as_ref()
            .map(|meta| meta.behavior_fingerprints.clone())
            .unwrap_or_default(),
        text_pending: false,
        resources: resource_stamp,
    };
    write_meta(tx, &meta)?;
    if let Some(previous) = &previous {
        super::bot_control::reassociate_tx(tx, previous, &meta, unchanged_control_groups)?;
    }
    validate_size_tx(tx)
}

/// Existing projections already carry the before/after roster. Build this
/// narrow map only after an actual shared change, never for last-seen traffic.
fn control_group_ids(before: &Value, after: &Value) -> io::Result<HashSet<u32>> {
    fn bindings(value: &Value) -> io::Result<BTreeMap<u32, &str>> {
        value
            .as_array()
            .ok_or_else(invalid)?
            .iter()
            .map(|group| {
                let id = group["local_id"]
                    .as_u64()
                    .and_then(|id| u32::try_from(id).ok())
                    .ok_or_else(invalid)?;
                let openid = group["openid"].as_str().ok_or_else(invalid)?;
                Ok((id, openid))
            })
            .collect()
    }
    let old = bindings(before)?;
    let new = bindings(after)?;
    Ok(old
        .into_iter()
        .filter_map(|(id, openid)| (new.get(&id) == Some(&openid)).then_some(id))
        .collect())
}

fn validate_size_tx(tx: &Transaction<'_>) -> io::Result<()> {
    // Canonical record JSON is an upper bound for the projected profile:
    // config includes local/watch fields omitted there; secrets includes QQ.
    // Roster travels in both the legacy member copy and the profile.
    let mut bytes = 8192usize + super::bot_control::MAX_WIRE_BYTES;
    for name in store::EXPORT_RECORDS {
        if *name == super::bot_control::RECORD {
            continue;
        }
        if let Some(doc) = tx.read(name)? {
            let size = serde_json::to_vec(&doc.value).map_err(|_| invalid())?.len();
            bytes = bytes.checked_add(size).ok_or_else(invalid)?;
            if *name == groups::GROUPS_RECORD {
                bytes = bytes.checked_add(size).ok_or_else(invalid)?;
            }
            if bytes > WIRE_LIMIT {
                return Err(too_large());
            }
        }
    }
    Ok(())
}

pub(crate) fn mutate<T, F>(store: &Store, edit: F) -> io::Result<T>
where
    T: Send + 'static,
    F: FnOnce(&mut Transaction<'_>) -> io::Result<T> + Send + 'static,
{
    mutate_with(store, false, || Ok(()), edit)
}

pub(crate) type MutationCheck = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

pub(crate) fn activate_reference_assets(store: &Store, current: MutationCheck) -> io::Result<()> {
    let guard = WriteGuard::capture(store)?;
    let _publication = super::llm::knowledge::replication::publication(store)?;
    let receipt = super::llm::knowledge::replication::receipt(store)?;
    let resources = resources::snapshot(store)?;
    store.transaction(move |tx| {
        guard.check(tx)?;
        if !current() {
            return Err(write_refused("shared_binding_changed"));
        }
        let previous = parse_meta(tx.read(RECORD)?)?;
        if previous.as_ref().is_some_and(|meta| meta.text_pending) {
            return Err(write_refused("text_publication_pending"));
        }
        if previous
            .as_ref()
            .is_some_and(|meta| meta.schema >= ROUTE_GROUP_SCHEMA)
        {
            return Ok(());
        }
        bump_tx(
            tx,
            &guard.writer,
            &receipt,
            true,
            Some(&resources),
            None,
            Some(ROUTE_GROUP_SCHEMA),
        )
    })?;
    schedule_push(store);
    Ok(())
}

pub(crate) fn mutate_checked<T, F>(
    store: &Store,
    current: MutationCheck,
    edit: F,
) -> io::Result<T>
where
    T: Send + 'static,
    F: FnOnce(&mut Transaction<'_>) -> io::Result<T> + Send + 'static,
{
    mutate(store, move |tx| {
        if !current() {
            return Err(write_refused("shared_binding_changed"));
        }
        let result = edit(tx)?;
        if !current() {
            return Err(write_refused("shared_binding_changed"));
        }
        Ok(result)
    })
}

pub(crate) fn mutate_with_knowledge_receipt<T, F, V>(
    store: &Store,
    expected_receipt: &str,
    validate: V,
    edit: F,
) -> io::Result<T>
where
    T: Send + 'static,
    F: FnOnce(&mut Transaction<'_>) -> io::Result<T> + Send + 'static,
    V: FnOnce() -> io::Result<()>,
{
    mutate_with(
        store,
        false,
        || {
            if super::llm::knowledge::replication::receipt(store)? != expected_receipt
                || load(store)?.is_some_and(|meta| meta.text_pending)
            {
                return Err(write_refused("knowledge_changed"));
            }
            validate()
        },
        edit,
    )
}

/// Discovery updates last_seen on ordinary incoming messages. Its no-op
/// profile check reads only the roster and small revision metadata.
pub(crate) fn mutate_roster<T, F>(store: &Store, edit: F) -> io::Result<T>
where
    T: Send + 'static,
    F: FnOnce(&mut Transaction<'_>) -> io::Result<T> + Send + 'static,
{
    mutate_with(store, true, || Ok(()), edit)
}

fn mutate_with<T, F, V>(store: &Store, roster_only: bool, validate: V, edit: F) -> io::Result<T>
where
    T: Send + 'static,
    F: FnOnce(&mut Transaction<'_>) -> io::Result<T> + Send + 'static,
    V: FnOnce() -> io::Result<()>,
{
    let guard = WriteGuard::capture(store)?;
    let _publication = super::llm::knowledge::replication::publication(store)?;
    validate()?;
    let image_configuration = if roster_only {
        None
    } else {
        super::assistant_plugins::registry(store)
            .map_err(|error| io::Error::other(error.to_string()))?
            .and_then(|registry| registry.plugins.get(super::assistant_plugins::IMAGE_PLUGIN).cloned())
            .and_then(|plugin| plugin.settings.map(|settings| (plugin.enabled, settings)))
    };
    let receipt = match load(store)? {
        Some(meta) => meta.knowledge_receipt,
        None => super::llm::knowledge::replication::receipt(store)?,
    };
    let resources = if guard.base.is_none() {
        Some(resources::snapshot(store)?)
    } else {
        None
    };
    let (result, changed) = store.transaction(move |tx| {
        guard.check(tx)?;
        if parse_meta(tx.read(RECORD)?)?.is_some_and(|meta| meta.text_pending) {
            return Err(write_refused("text_publication_pending"));
        }
        let projection = if roster_only {
            roster_projection
        } else {
            send_projection
        };
        let before = projection(tx)?;
        let memory_before = tx.revision(memory::MEMORY_RECORD)?;
        let result = edit(tx)?;
        let after = projection(tx)?;
        if let Some((enabled, settings)) = &image_configuration {
            let before_image = &before["settings"]["llm"]["image_generation"];
            let after_image = &after["settings"]["llm"]["image_generation"];
            let effective_image = serde_json::json!({"enabled":enabled,"provider_id":settings.provider_id,"model_id":settings.model_id,"per_group_hourly":settings.per_group_hourly});
            let before_routes = &before["settings"]["llm"]["planner_routes"];
            let after_routes = &after["settings"]["llm"]["planner_routes"];
            let effective_routes = serde_json::to_value(&settings.planner_routes).map_err(|_| invalid())?;
            if before_image != after_image && after_image != &effective_image
                || before_routes != after_routes && after_routes != &effective_routes {
                return Err(write_denied(super::Refusal::simple("image_plugin_settings_required", "图片生成已由插件独立管理，请在插件设置中保存规划线路与图像设置")));
            }
        }
        if !roster_only
            && before["settings"]["llm"]["reply_routes"].is_array()
            && !after["settings"]["llm"]["reply_routes"].is_array()
        {
            return Err(write_denied(super::Refusal::simple(
                "reply_routes_required",
                "回话路由组启用后请使用列表保存；清空列表可关闭回话线路",
            )));
        }
        let send_changed = before != after;
        let changed = send_changed || memory_before != tx.revision(memory::MEMORY_RECORD)?;
        if changed {
            let control_groups = if tx.revision(super::bot_control::RECORD)?.is_some() {
                let (before, after) = if roster_only {
                    (&before, &after)
                } else {
                    (&before["groups"], &after["groups"])
                };
                Some(control_group_ids(before, after)?)
            } else {
                None
            };
            bump_tx(
                tx,
                &guard.writer,
                &receipt,
                send_changed,
                resources.as_ref(),
                control_groups.as_ref(),
                None,
            )?;
        }
        Ok((result, changed))
    })?;
    if changed {
        schedule_push(store)
    }
    Ok(result)
}

fn schedule_push(store: &Store) {
    // Isolated stores never accidentally publish the process installation.
    if let Ok(global) = crate::storage::global() {
        if global.data_dir() == store.data_dir() {
            super::openid_sync::spawn_push(global, super::local_node_id());
            super::cluster_changed();
        }
    }
}

/// Caller already holds knowledge::replication::publication. Persist the gap
/// before the separate knowledge transaction, so a crash fails closed.
pub(crate) fn check_accounting_edit(store: &Store, current_receipt: &str) -> io::Result<()> {
    let guard = WriteGuard::capture(store)?;
    let receipt = current_receipt.to_owned();
    store.transaction(move |tx| {
        guard.check(tx)?;
        if parse_meta(tx.read(RECORD)?)?
            .is_some_and(|meta| meta.text_pending || meta.knowledge_receipt != receipt)
        {
            return Err(write_refused("text_publication_pending"));
        }
        Ok(())
    })
}

pub(crate) fn begin_text_edit(store: &Store, current_receipt: &str) -> io::Result<()> {
    let guard = WriteGuard::capture(store)?;
    let receipt = current_receipt.to_string();
    let resources = if guard.base.is_none() {
        Some(resources::snapshot(store)?)
    } else {
        None
    };
    store.transaction(move |tx| {
        guard.check(tx)?;
        if parse_meta(tx.read(RECORD)?)?.is_none() {
            bump_tx(
                tx,
                &guard.writer,
                &receipt,
                true,
                resources.as_ref(),
                None,
                None,
            )?;
        }
        let mut meta = parse_meta(tx.read(RECORD)?)?.ok_or_else(invalid)?;
        meta.text_pending = true;
        write_meta(tx, &meta)
    })
}

/// Caller already holds knowledge::replication::publication. A failed Store
/// publication leaves the durable text_pending marker for retry after restart.
pub(crate) fn publish_text(store: &Store, receipt: &str) -> io::Result<()> {
    let guard = WriteGuard::capture(store)?;
    let receipt = receipt.to_string();
    let schema = active_schema(store)?;
    let behavior = super::llm::learning::behavior_index(store)
        .map_err(|error| io::Error::other(error.to_string()))?;
    let resources = if guard.base.is_none() {
        Some(resources::snapshot(store)?)
    } else {
        None
    };
    store.transaction(move |tx| {
        guard.check(tx)?;
        bump_tx(
            tx,
            &guard.writer,
            &receipt,
            false,
            resources.as_ref(),
            None,
            Some(schema),
        )?;
        let mut meta = parse_meta(tx.read(RECORD)?)?.ok_or_else(invalid)?;
        meta.behavior_fingerprints = behavior;
        write_meta(tx, &meta)
    })?;
    schedule_push(store);
    Ok(())
}

/// Only the selected writer seeds existing installations. A never-saved empty
/// standby cannot invent the canonical bot while waiting for its first copy.
pub fn seed(store: &Store) -> io::Result<bool> {
    if load(store)?.is_some_and(|meta| supported_schema(meta.schema)) {
        return Ok(false);
    }
    let guard = WriteGuard::capture(store)?;
    let _publication = super::llm::knowledge::replication::publication(store)?;
    let receipt = super::llm::knowledge::replication::receipt(store)?;
    let resources = resources::snapshot(store)?;
    store.transaction(move |tx| {
        guard.check(tx)?;
        if tx.read(store::CONFIG_RECORD)?.is_none() {
            return Ok(false);
        }
        bump_tx(
            tx,
            &guard.writer,
            &receipt,
            true,
            Some(&resources),
            None,
            None,
        )?;
        Ok(true)
    })
}

pub(crate) fn export_snapshot(snapshot: &HashMap<String, Document>) -> io::Result<Option<Copy>> {
    let Some(meta) = parse_meta(snapshot.get(RECORD).cloned())? else {
        return Ok(None);
    };
    if !supported_schema(meta.schema)
        || meta.text_pending
        || pending_stamp(snapshot.get(PENDING_META_RECORD).cloned())?
            .is_some_and(|stamp| stamp > meta.stamp)
    {
        return Ok(None);
    }
    let cfg = store::parse_config(snapshot.get(store::CONFIG_RECORD).cloned())?.0;
    let generation =
        credentials::parse_meta(snapshot.get(credentials::CREDENTIALS_RECORD).cloned())?.generation;
    let binding = store::parse_openid(snapshot.get(store::OPENID_RECORD).cloned())?;
    if meta.credentials_generation != generation
        || meta.binding
            != (Stamp {
                revision: binding.revision,
                writer: binding.writer,
            })
    {
        return Ok(None);
    }
    let copy = Copy {
        schema: meta.schema,
        meta,
        settings: Settings::from_config(&cfg),
        secrets: store::llm_secrets_copy(snapshot.get(store::SECRETS_RECORD).cloned())?,
        personas: store::persona_copy(snapshot.get(store::PERSONA_RECORD).cloned())?,
        groups: groups::parse_roster(snapshot.get(groups::GROUPS_RECORD).cloned())?,
        memory: snapshot
            .get(memory::MEMORY_RECORD)
            .map(|doc| doc.value.clone())
            .unwrap_or_else(memory::empty_copy),
    };
    copy.validate()?;
    Ok(Some(copy))
}

impl Copy {
    pub fn validate(&self) -> io::Result<()> {
        if !supported_schema(self.schema)
            || self.meta.schema != self.schema
            || !self.meta.stamp.valid()
            || self.meta.text_pending
            || self.meta.send_revision == 0
            || self.meta.send_revision > self.meta.stamp.revision
            || !valid_receipt(&self.meta.knowledge_receipt)
            || !valid_behavior_index(&self.meta.behavior_fingerprints)
            || !self.meta.resources.valid()
            || (self.meta.binding.revision > 0 && !valid_node(&self.meta.binding.writer))
            || serde_json::to_vec(self).map_err(|_| invalid())?.len() > WIRE_LIMIT
        {
            return Err(invalid());
        }
        let mut cfg = config::NotifyConfig::default();
        self.settings.apply(&mut cfg);
        config::validate(&cfg).map_err(|_| invalid())?;
        if cfg.llm.requires_route_groups() && self.schema < ROUTE_GROUP_SCHEMA {
            return Err(invalid());
        }
        store::validate_persona_copy(&self.personas)?;
        memory::validate_copy(&self.memory)?;
        let mut ids = HashSet::new();
        let mut openids = HashSet::new();
        if self.groups.groups.iter().any(|group| {
            group.local_id == 0
                || !ids.insert(group.local_id)
                || group.openid.is_empty()
                || group.openid.len() > 128
                || group.openid.chars().any(char::is_control)
                || !openids.insert(group.openid.as_str())
                || group
                    .name
                    .as_ref()
                    .is_some_and(|name| name.chars().count() > groups::MAX_GROUP_NAME_CHARS)
        }) || self
            .groups
            .groups
            .iter()
            .filter(|group| group.enabled)
            .count()
            > groups::MAX_ENABLED_GROUPS
        {
            return Err(invalid());
        }
        for field in ["episodes", "members"] {
            if self.memory[field].as_array().is_some_and(|rows| {
                rows.iter().any(|row| {
                    row["local_id"]
                        .as_u64()
                        .is_none_or(|id| u32::try_from(id).ok().is_none_or(|id| !ids.contains(&id)))
                })
            }) {
                return Err(invalid());
            }
        }
        let mut providers = HashSet::new();
        if self.secrets.providers.len() > config::LLM_MAX_PROVIDERS
            || self.secrets.search_keys.len() > config::LLM_MAX_SEARCH_PROVIDERS
            || self.secrets.providers.iter().any(|provider| {
                provider.id.is_empty()
                    || provider.id.len() > 64
                    || !providers.insert(provider.id.as_str())
                    || (!provider.base_url.is_empty()
                        && !config::llm_base_url_allowed(&provider.base_url))
            })
            || self
                .secrets
                .search_keys
                .keys()
                .any(|id| id.is_empty() || id.len() > 64)
        {
            return Err(invalid());
        }
        Ok(())
    }
}

pub(crate) fn pending_stamp(doc: Option<Document>) -> io::Result<Option<Stamp>> {
    let Some(doc) = doc else { return Ok(None) };
    if doc.value.is_null() {
        return Ok(None);
    }
    let stamp: Stamp = serde_json::from_value(doc.value).map_err(|_| invalid())?;
    if !stamp.valid() {
        return Err(invalid());
    }
    Ok(Some(stamp))
}

pub fn pending(store: &Store) -> io::Result<Option<Copy>> {
    store
        .read(PENDING_RECORD)?
        .filter(|doc| !doc.value.is_null())
        .map(|doc| serde_json::from_value(doc.value).map_err(|_| invalid()))
        .transpose()
}

pub(crate) fn pending_is(store: &Store, stamp: &Stamp) -> io::Result<bool> {
    Ok(pending_stamp(store.read(PENDING_META_RECORD)?)?.as_ref() == Some(stamp))
}

/// Receiver promotion runs only after a complete knowledge publish. A restart
/// between that commit and this one simply repeats this idempotent operation.
#[cfg(test)]
pub(crate) fn finish_pending(store: &Store) -> io::Result<bool> {
    finish_pending_at(store, None)
}

pub(crate) fn finish_pending_at(
    store: &Store,
    membership: Option<(Option<u64>, Option<u64>)>,
) -> io::Result<bool> {
    let _publication = super::llm::knowledge::replication::publication(store)?;
    let receipt = super::llm::knowledge::replication::receipt(store)?;
    let Some(copy) = pending(store)? else {
        return Ok(false);
    };
    let plugins_initialized = super::llm::learning::lifecycle_state(store)
        .map_err(|error| io::Error::other(error.to_string()))?
        .is_some_and(|state| state.plugins_initialized);
    if (copy.schema >= PLUGIN_SCHEMA) != plugins_initialized {
        return Err(invalid());
    }
    if copy.schema < ROUTE_GROUP_SCHEMA && copy.meta.schema != active_schema(store)? {
        return Err(invalid());
    }
    if copy.meta.behavior_fingerprints
        != super::llm::learning::behavior_index(store)
            .map_err(|error| io::Error::other(error.to_string()))?
    {
        return Err(invalid());
    }
    let resources = resources::snapshot(store)?;
    store.transaction(move |tx| {
        if let Some((manifest, local)) = membership {
            if tx
                .read(crate::cluster::membership::MANIFEST_RECORD)?
                .map(|doc| doc.revision)
                != manifest
                || tx
                    .read(crate::cluster::membership::LOCAL_RECORD)?
                    .map(|doc| doc.revision)
                    != local
            {
                return Err(write_refused("membership_changed"));
            }
        }
        resources.ensure_binding(tx)?;
        apply_tx(tx, &copy, &receipt)
    })
}

pub(crate) fn repair_publication(store: &Store) -> io::Result<()> {
    let _publication = super::llm::knowledge::replication::publication(store)?;
    resources::repair(store)?;
    let receipt = super::llm::knowledge::replication::receipt(store)?;
    if load(store)?.is_some_and(|meta| meta.text_pending || meta.knowledge_receipt != receipt) {
        publish_text(store, &receipt)?;
    }
    Ok(())
}

/// Cache-only admission for sticker hints/sends and custom-font cards. The
/// actual asset reader still validates bytes before use.
pub(crate) fn resources_allowed(store: &Store) -> bool {
    resources::allowed(store).unwrap_or(false)
}

pub(crate) fn preserve_resource_binding(store: &Store) -> io::Result<()> {
    let resources = resources::snapshot(store)?;
    store.transaction(move |tx| resources.ensure_binding(tx).map(|_| ()))
}

impl Copy {
    pub(crate) fn contains_scope(&self, scope: &super::llm::knowledge::Scope) -> bool {
        match scope {
            super::llm::knowledge::Scope::All { .. } => true,
            super::llm::knowledge::Scope::Local { local_ids } => local_ids
                .iter()
                .all(|id| self.groups.groups.iter().any(|group| group.local_id == *id)),
        }
    }
}

/// Stage before changing any live record. Newer explicit empties win over old
/// positive values; a stale or duplicate copy never resurrects removed state.
pub(crate) fn stage_tx(tx: &mut Transaction<'_>, copy: &Copy) -> io::Result<bool> {
    copy.validate()?;
    if store::parse_config(tx.read(store::CONFIG_RECORD)?)?
        .0
        .llm
        .reply_routes
        .is_some()
        && copy.settings.llm.reply_routes.is_none()
    {
        return Err(invalid());
    }
    let current = parse_meta(tx.read(RECORD)?)?;
    if current
        .as_ref()
        .is_some_and(|meta| meta.schema > copy.schema)
    {
        return Err(invalid());
    }
    if tx
        .read(PENDING_RECORD)?
        .filter(|doc| !doc.value.is_null())
        .map(|doc| serde_json::from_value::<Copy>(doc.value).map_err(|_| invalid()))
        .transpose()?
        .is_some_and(|pending| pending.schema > copy.schema)
    {
        return Err(invalid());
    }
    let current = current.map(|meta| meta.stamp);
    let pending = pending_stamp(tx.read(PENDING_META_RECORD)?)?;
    if current
        .into_iter()
        .chain(pending)
        .max()
        .is_some_and(|stamp| copy.meta.stamp <= stamp)
    {
        return Ok(false);
    }
    tx.write(
        PENDING_RECORD,
        serde_json::to_value(copy).map_err(|_| invalid())?,
    )?;
    tx.write(
        PENDING_META_RECORD,
        serde_json::to_value(&copy.meta.stamp).map_err(|_| invalid())?,
    )?;
    Ok(true)
}

/// Final Store commit after the knowledge domain has atomically published the
/// expected corpus. Caller serializes corpus publication and profile activation.
pub(crate) fn apply_tx(
    tx: &mut Transaction<'_>,
    copy: &Copy,
    knowledge_receipt: &str,
) -> io::Result<bool> {
    copy.validate()?;
    if copy.meta.knowledge_receipt != knowledge_receipt {
        return Ok(false);
    }
    let previous = parse_meta(tx.read(RECORD)?)?;
    if previous
        .as_ref()
        .is_some_and(|meta| meta.schema > copy.schema)
    {
        return Err(invalid());
    }
    if previous
        .as_ref()
        .is_some_and(|meta| meta.stamp >= copy.meta.stamp)
        || pending_stamp(tx.read(PENDING_META_RECORD)?)?
            .is_some_and(|stamp| stamp > copy.meta.stamp)
    {
        return Ok(false);
    }
    let credentials = credentials::load_meta_tx(tx)?;
    let binding = store::parse_openid(tx.read(store::OPENID_RECORD)?)?;
    if credentials.generation != copy.meta.credentials_generation
        || copy.meta.binding
            != (Stamp {
                revision: binding.revision,
                writer: binding.writer,
            })
    {
        return Ok(false);
    }
    let mut cfg = store::parse_config(tx.read(store::CONFIG_RECORD)?)?.0;
    if cfg.llm.reply_routes.is_some() && copy.settings.llm.reply_routes.is_none() {
        return Err(invalid());
    }
    let before_roster = tx
        .revision(super::bot_control::RECORD)?
        .is_some()
        .then(|| roster_projection(tx))
        .transpose()?;
    copy.settings.apply(&mut cfg);
    tx.write(
        store::CONFIG_RECORD,
        serde_json::to_value(cfg).map_err(|_| invalid())?,
    )?;
    store::apply_llm_secrets_tx(tx, &copy.secrets)?;
    tx.write(
        store::PERSONA_RECORD,
        serde_json::to_value(&copy.personas).map_err(|_| invalid())?,
    )?;
    tx.write(
        groups::GROUPS_RECORD,
        serde_json::to_value(&copy.groups).map_err(|_| invalid())?,
    )?;
    tx.write(memory::MEMORY_RECORD, copy.memory.clone())?;
    write_meta(tx, &copy.meta)?;
    if let Some(previous) = previous {
        let control_groups = before_roster
            .map(|before| control_group_ids(&before, &roster_projection(tx)?))
            .transpose()?;
        super::bot_control::reassociate_tx(tx, &previous, &copy.meta, control_groups.as_ref())?;
    }
    tx.write(PENDING_RECORD, Value::Null)?;
    tx.write(PENDING_META_RECORD, Value::Null)?;
    Ok(true)
}

#[cfg(test)]
#[path = "bot_profile/tests.rs"]
mod tests;
