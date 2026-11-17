//! Explicit, recoverable conversion of the installed assistant state.
//! Preview never discards retained data; an incomplete domain plan cannot begin.
pub(crate) mod activity;
pub(crate) mod cluster;
mod model_routes;
mod notification;
pub(crate) mod operator;
pub(crate) mod predecessor;
mod preview;
mod reset;
#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) fn predecessor_fixture() -> crate::notify::test_support::TestStore {
    tests::predecessor()
}

use std::{collections::BTreeMap, io, sync::Arc};

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::notify::llm::{characters, knowledge, memory};
use crate::notify::{
    assistant_operations as operations, assistant_plugins as plugins, assistant_rules as rules,
    bot_profile, persona, store,
};
use crate::storage::{Document, Store};

pub(crate) const RECORD: &str = "assistant-redesign-transition";
const MAX_PLAN_BYTES: usize = 31 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct CapturedDocument {
    pub revision: Option<u64>,
    pub digest: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Inventory {
    pub kind: String,
    pub count: u64,
    pub bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    pub id: String,
    pub created_at: u64,
    pub writer: String,
    pub before_receipt: String,
    pub profile: bot_profile::Meta,
    pub before: BTreeMap<String, CapturedDocument>,
    pub sql_inventory: Vec<Inventory>,
    pub persona: Option<persona::transition::Prepared>,
    pub configuration: Option<serde_json::Value>,
    pub bilibili_policy: Option<serde_json::Value>,
    pub notification_metadata: BTreeMap<String, serde_json::Value>,
    pub plugins: Option<plugins::PluginTransition>,
    pub operations: Option<operations::OperationTransition>,
    pub initial_origin: Option<String>,
    pub rules: Option<rules::RuleTransition>,
    pub characters: Option<characters::transition::CharacterTransition>,
    pub publications: Option<knowledge::publication::PublicationTransition>,
    pub memory: memory::transition::Prepared,
    pub learning: reset::LearningReset,
    /// Each item identifies a conversion contract that still needs an exact plan.
    pub blockers: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Prepared,
    StoreCommitted,
    Published,
    Complete,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    plan: Plan,
    batch: Option<cluster::Batch>,
    phase: Phase,
    target_receipt: Option<String>,
    after: BTreeMap<String, CapturedDocument>,
    release: Option<BTreeMap<String, cluster::Converted>>,
}

pub(crate) use preview::prepare;

/// Only Store::open calls this for a genuinely new installation, before any
/// assistant is exposed. Existing databases must use the recorded converter.
pub(crate) fn initialize_fresh(store: &Store) -> io::Result<()> {
    let mut conn = knowledge::open(store).map_err(domain)?;
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(domain)?;
    let occupied:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM docs UNION ALL SELECT 1 FROM plugin_inventory UNION ALL SELECT 1 FROM assistant_rule_inventory UNION ALL SELECT 1 FROM learned_inventory UNION ALL SELECT 1 FROM assistant_operation_inventory UNION ALL SELECT 1 FROM publication_inventory UNION ALL SELECT 1 FROM character_inventory UNION ALL SELECT 1 FROM learning_run_inventory)",[],|row|row.get(0)).map_err(domain)?;
    if occupied {
        return Err(invalid("assistant_fresh_not_empty"));
    }
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(domain)?;
    let origin = bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    operations::initialize_in(&tx, &origin).map_err(domain)?;
    plugins::initialize_fresh_in(&tx).map_err(domain)?;
    characters::storage::initialize_fresh_in(&tx).map_err(domain)?;
    crate::notify::llm::learner::storage::initialize_fresh_in(&tx).map_err(domain)?;
    knowledge::retrieval::rebuild_in(&tx).map_err(domain)?;
    knowledge::replication::refresh_receipt(&tx).map_err(domain)?;
    tx.commit().map_err(domain)
}

fn invalid(code: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, code)
}
fn stale() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "assistant_transition_changed")
}
fn domain(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

fn captured(document: Option<&Document>) -> CapturedDocument {
    CapturedDocument {
        revision: document.map(|document| document.revision),
        digest: operations::hash_json(&document.map(|document| &document.value)),
    }
}

fn plan_id(plan: &Plan) -> String {
    let mut value = plan.clone();
    value.id.clear();
    format!("assistant_{}", operations::hash_json(&value))
}

fn validate(plan: &Plan) -> io::Result<()> {
    if plan.id != plan_id(plan)
        || !knowledge::replication::valid_receipt(&plan.before_receipt)
        || plan.writer.is_empty()
        || plan.writer.len() > 128
        || plan.before.len() > 16
        || plan.sql_inventory.len() > 64
        || serde_json::to_vec(plan).map_err(domain)?.len() > MAX_PLAN_BYTES
    {
        return Err(invalid("assistant_transition_plan"));
    }
    notification::validate(&plan.notification_metadata)?;
    if let Some(persona) = &plan.persona {
        persona::validate_persona_copy(&persona.document)?;
    }
    if let Some(origin) = &plan.initial_origin {
        if origin.len() != 32
            || !origin
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            || plan.operations.is_some()
        {
            return Err(invalid("assistant_transition_origin"));
        }
    }
    Ok(())
}

fn checkpoint(store: &Store) -> io::Result<Option<Checkpoint>> {
    store
        .read(RECORD)?
        .map(|document| {
            serde_json::from_value(document.value)
                .map_err(|_| invalid("assistant_transition_checkpoint"))
        })
        .transpose()
}

pub(crate) fn pending_document(document: Option<Document>) -> io::Result<bool> {
    document
        .map(|document| {
            serde_json::from_value::<Checkpoint>(document.value)
                .map(|checkpoint| checkpoint.phase != Phase::Complete)
                .map_err(|_| invalid("assistant_transition_checkpoint"))
        })
        .transpose()
        .map(|pending| pending.unwrap_or(false))
}

pub(crate) fn pending(store: &Store) -> io::Result<bool> {
    pending_document(store.read(RECORD)?)
}

#[cfg(test)]
pub(crate) fn current_plan(store: &Store) -> io::Result<Option<Plan>> {
    Ok(checkpoint(store)?.map(|checkpoint| checkpoint.plan))
}

fn before_current(tx: &crate::storage::Transaction<'_>, plan: &Plan) -> io::Result<bool> {
    for (name, before) in &plan.before {
        let document = tx.read(name)?;
        if captured(document.as_ref()) != *before {
            return Ok(false);
        }
    }
    Ok(true)
}

fn after_current(tx: &crate::storage::Transaction<'_>, held: &Checkpoint) -> io::Result<bool> {
    let plan = &held.plan;
    if !held.after.keys().eq(plan.before.keys()) {
        return Ok(false);
    }
    for (name, before) in &plan.before {
        let target = if name == persona::PERSONA_RECORD {
            plan.persona
                .as_ref()
                .map(|persona| persona.document.clone().into_value())
                .transpose()?
        } else if name == store::CONFIG_RECORD {
            plan.configuration.clone()
        } else if name == crate::danmaku_bot::policy::RECORD {
            plan.bilibili_policy.clone()
        } else if let Some(value) = plan.notification_metadata.get(name) {
            Some(value.clone())
        } else {
            plan.memory.after.get(name).cloned()
        };
        let document = tx.read(name)?;
        if held.after.get(name) != Some(&captured(document.as_ref())) {
            return Ok(false);
        }
        if let Some(target) = target {
            if document
                .as_ref()
                .is_none_or(|document| document.value != target)
            {
                return Ok(false);
            }
        } else if captured(document.as_ref()) != *before {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The selected writer records the exact preview and pending marker atomically.
/// It does not perform SQL conversion or dispatch work.
pub(crate) fn begin(
    store: &Store,
    plan: &Plan,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
) -> io::Result<()> {
    if cluster::authority::enabled(store)? {
        return Err(invalid("assistant_transition_cluster_required"));
    }
    begin_with(store, plan, None, current)
}

fn begin_with(
    store: &Store,
    plan: &Plan,
    batch: Option<cluster::Batch>,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
) -> io::Result<()> {
    validate(plan)?;
    if !plan.blockers.is_empty() {
        return Err(invalid("assistant_transition_incomplete"));
    }
    let _publication = knowledge::replication::publication(store)?;
    if !current() || !bot_profile::transition_members_ready(store)? {
        return Err(stale());
    }
    if let Some(held) = checkpoint(store)? {
        return if held.plan == *plan && held.batch == batch {
            Ok(())
        } else {
            Err(stale())
        };
    }
    if preview::prepare_for(
        store,
        plan.created_at,
        plan.initial_origin.as_deref(),
        &plan.writer,
    )? != *plan
    {
        return Err(stale());
    }
    let guard = bot_profile::WriteGuard::capture_for_transition_as(store, &plan.writer)?;
    if guard.writer() != plan.writer || !current() {
        return Err(stale());
    }
    if knowledge::replication::receipt(store)? != plan.before_receipt {
        return Err(stale());
    }
    let plan = plan.clone();
    store.transaction(move |tx| {
        guard.check(tx)?;
        if !current() {
            return Err(stale());
        }
        if let Some(document) = tx.read(RECORD)? {
            let held: Checkpoint = serde_json::from_value(document.value)
                .map_err(|_| invalid("assistant_transition_checkpoint"))?;
            return if held.plan == plan && held.batch == batch {
                Ok(())
            } else {
                Err(stale())
            };
        }
        if !before_current(tx, &plan)? {
            return Err(stale());
        }
        bot_profile::mark_transition_pending(tx, &plan.before_receipt)?;
        tx.write(
            RECORD,
            serde_json::to_value(Checkpoint {
                plan,
                batch,
                phase: Phase::Prepared,
                target_receipt: None,
                after: BTreeMap::new(),
                release: None,
            })
            .map_err(domain)?,
        )?;
        Ok(())
    })
}

/// Continue the recorded transition. `quiescent` must prove affected admissions
/// are fenced and prior physical calls/finalization have drained. It is checked
/// before and after SQL work; a false result commits no conversion.
pub(crate) fn resume(
    store: &Store,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
    quiescent: &dyn Fn() -> bool,
) -> io::Result<()> {
    if checkpoint(store)?.is_some_and(|held| held.batch.is_some()) {
        return Err(invalid("assistant_transition_cluster_required"));
    }
    resume_with(store, current, quiescent, true)
}

fn resume_with(
    store: &Store,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
    quiescent: &dyn Fn() -> bool,
    publish: bool,
) -> io::Result<()> {
    let _publication = knowledge::replication::publication(store)?;
    let mut held = checkpoint(store)?.ok_or_else(|| invalid("assistant_transition_missing"))?;
    validate(&held.plan)?;
    if held.phase == Phase::Complete {
        return Ok(());
    }
    if !held.plan.blockers.is_empty() {
        return Err(invalid("assistant_transition_incomplete"));
    }
    if !current() || !quiescent() || !bot_profile::transition_members_ready(store)? {
        return Err(stale());
    }
    if held.phase == Phase::Prepared {
        let guard = bot_profile::WriteGuard::capture_for_transition(store)?;
        let before = held.plan.clone();
        let check = Arc::clone(&current);
        store.transaction(move |tx| {
            guard.check(tx)?;
            if !check() || !before_current(tx, &before)? {
                return Err(stale());
            }
            Ok(())
        })?;
        let mut conn = knowledge::open(store).map_err(domain)?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(domain)?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS assistant_transition_sql (
            singleton INTEGER PRIMARY KEY CHECK(singleton=1), plan_id TEXT NOT NULL, target_receipt TEXT NOT NULL
          );").map_err(domain)?;
        let saved: Option<(String, String)> = tx
            .query_row(
                "SELECT plan_id,target_receipt FROM assistant_transition_sql WHERE singleton=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(domain)?;
        let receipt = match saved {
            Some((id, receipt)) if id == held.plan.id => {
                let actual = knowledge::replication::refresh_receipt(&tx).map_err(domain)?;
                if actual != receipt {
                    return Err(stale());
                }
                receipt
            }
            Some(_) => return Err(stale()),
            None => {
                let old = predecessor::receipt_in(&tx)?;
                if old != held.plan.before_receipt {
                    return Err(stale());
                }
                reset::verify_before_in(&tx, &held.plan.learning)?;
                if let Some(plan) = &held.plan.operations {
                    operations::apply_transition_in(&tx, plan).map_err(domain)?;
                }
                if let Some(origin) = &held.plan.initial_origin {
                    operations::initialize_in(&tx, origin).map_err(domain)?;
                }
                if let Some(plan) = &held.plan.characters {
                    characters::transition::apply_in(&tx, plan).map_err(domain)?;
                }
                if let Some(plan) = &held.plan.plugins {
                    plugins::apply_transition_in(&tx, plan).map_err(domain)?;
                }
                if let Some(plan) = &held.plan.rules {
                    rules::apply_transition_in(&tx, plan).map_err(domain)?;
                }
                if let Some(plan) = &held.plan.publications {
                    knowledge::publication::apply_transition_in(&tx, plan).map_err(domain)?;
                }
                reset::apply_in(&tx, &held.plan.learning, held.plan.created_at)?;
                knowledge::publication::validate_inventory_in(&tx).map_err(domain)?;
                knowledge::lineage::validate_corpus(&tx).map_err(domain)?;
                // Rebuild only derived units after canonical bodies/provenance are ready.
                knowledge::retrieval::rebuild_in(&tx).map_err(domain)?;
                let receipt = knowledge::replication::refresh_receipt(&tx).map_err(domain)?;
                tx.execute("INSERT INTO assistant_transition_sql(singleton,plan_id,target_receipt) VALUES(1,?1,?2)",params![held.plan.id,receipt]).map_err(domain)?;
                receipt
            }
        };
        if !current() || !quiescent() || !bot_profile::transition_members_ready(store)? {
            return Err(stale());
        }
        tx.commit().map_err(domain)?;
        let guard = bot_profile::WriteGuard::capture_for_transition(store)?;
        let next = Checkpoint {
            plan: held.plan.clone(),
            batch: held.batch.clone(),
            phase: Phase::StoreCommitted,
            target_receipt: Some(receipt),
            after: BTreeMap::new(),
            release: held.release.clone(),
        };
        let check = Arc::clone(&current);
        let mut saved = next;
        held = store.transaction(move |tx| {
            guard.check(tx)?;
            if !check() || !before_current(tx, &saved.plan)? {
                return Err(stale());
            }
            let existing: Checkpoint = serde_json::from_value(
                tx.read(RECORD)?
                    .ok_or_else(|| invalid("assistant_transition_missing"))?
                    .value,
            )
            .map_err(domain)?;
            if existing.plan != saved.plan || existing.phase != Phase::Prepared {
                return Err(stale());
            }
            if let Some(persona) = &saved.plan.persona {
                tx.write(
                    persona::PERSONA_RECORD,
                    persona.document.clone().into_value()?,
                )?;
            }
            if let Some(configuration) = &saved.plan.configuration {
                tx.write(store::CONFIG_RECORD, configuration.clone())?;
            }
            if let Some(policy) = &saved.plan.bilibili_policy {
                tx.write(crate::danmaku_bot::policy::RECORD, policy.clone())?;
            }
            for (name, value) in &saved.plan.notification_metadata {
                tx.write(name, value.clone())?;
            }
            for (name, value) in &saved.plan.memory.after {
                tx.write(name, value.clone())?;
            }
            // Store revisions are installation-global, so converting another
            // record can advance this record's revision by more than one.
            // Persist the actual committed images for exact recovery checks.
            for name in saved.plan.before.keys() {
                saved
                    .after
                    .insert(name.clone(), captured(tx.read(name)?.as_ref()));
            }
            tx.write(RECORD, serde_json::to_value(&saved).map_err(domain)?)?;
            if !check() {
                return Err(stale());
            }
            Ok(saved)
        })?;
    }
    if !publish || held.phase == Phase::Published {
        return Ok(());
    }
    let receipt = held
        .target_receipt
        .as_deref()
        .ok_or_else(|| invalid("assistant_transition_receipt"))?;
    if knowledge::replication::receipt(store)? != receipt
        || !current()
        || !quiescent()
        || !bot_profile::transition_members_ready(store)?
    {
        return Err(stale());
    }
    let verify = held.clone();
    let guard = bot_profile::WriteGuard::capture_for_transition(store)?;
    store.transaction(move |tx| {
        guard.check(tx)?;
        if !after_current(tx, &verify)? {
            return Err(stale());
        }
        Ok(())
    })?;
    let published = bot_profile::transition_meta(store.read(bot_profile::RECORD)?)?
        .is_some_and(|meta| !meta.text_pending && meta.knowledge_receipt == receipt);
    if !published {
        bot_profile::publish_transition(store, receipt)?;
    }
    let guard = bot_profile::WriteGuard::capture_for_transition(store)?;
    held.phase = if held.batch.is_some() {
        Phase::Published
    } else {
        Phase::Complete
    };
    store.transaction(move |tx| {
        guard.check(tx)?;
        if !current() {
            return Err(stale());
        }
        let saved: Checkpoint = serde_json::from_value(
            tx.read(RECORD)?
                .ok_or_else(|| invalid("assistant_transition_missing"))?
                .value,
        )
        .map_err(domain)?;
        if saved.plan != held.plan
            || saved.phase != Phase::StoreCommitted
            || saved.target_receipt != held.target_receipt
            || saved.after != held.after
            || !after_current(tx, &saved)?
        {
            return Err(stale());
        }
        tx.write(RECORD, serde_json::to_value(held).map_err(domain)?)?;
        Ok(())
    })
}
