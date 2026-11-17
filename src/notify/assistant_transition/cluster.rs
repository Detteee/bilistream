pub(crate) mod authority;
mod driver;
#[cfg(test)]
pub(crate) mod tests;

use super::*;

pub(crate) use driver::{apply, preview};
pub(crate) const REQUEST_BYTES: usize = 128 * 1024;
pub(crate) const RESPONSE_BYTES: usize = 128 * 1024;
const MAX_MEMBERS: usize = 32;
const SHARED_INPUTS: [&str; 12] = [
    store::CONFIG_RECORD,
    persona::PERSONA_RECORD,
    store::SECRETS_RECORD,
    store::OPENID_RECORD,
    crate::notify::credentials::CREDENTIALS_RECORD,
    crate::notify::watch_sync::WATCH_RECORD,
    crate::notify::watch_sync::GROUP_WATCH_RECORD,
    crate::notify::groups::GROUPS_RECORD,
    memory::MEMORY_RECORD,
    memory::bilibili::RECORD,
    crate::danmaku_bot::policy::RECORD,
    crate::danmaku_bot::account::RECORD,
];

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Seed {
    pub cluster_id: String,
    pub revision: u64,
    pub manifest_digest: String,
    pub source: String,
    pub at: u64,
    pub initial_origin: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Inspection {
    pub node: String,
    pub plan_id: String,
    pub shared_digest: String,
    pub profile: bot_profile::Stamp,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Batch {
    pub id: String,
    pub seed: Seed,
    pub members: BTreeMap<String, Inspection>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Converted {
    pub receipt: String,
    pub retained_digest: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Stage {
    Prepared,
    Ready,
    Converted,
    Published,
    Complete,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemberState {
    pub node: String,
    pub batch_id: String,
    pub plan_id: String,
    pub stage: Stage,
    pub converted: Option<Converted>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(
    tag = "action",
    content = "payload",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(crate) enum Request {
    Inspect(Seed),
    Begin(Batch),
    Ready(Batch),
    Convert {
        batch: Batch,
        fenced: BTreeMap<String, String>,
    },
    Finish {
        batch: Batch,
        converted: BTreeMap<String, Converted>,
    },
    Commit {
        batch: Batch,
        published: BTreeMap<String, Converted>,
    },
    Release {
        batch: Batch,
        published: BTreeMap<String, Converted>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(
    tag = "result",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(crate) enum Reply {
    Inspection(Inspection),
    State(MemberState),
}

fn batch_id(batch: &Batch) -> String {
    let mut value = batch.clone();
    value.id.clear();
    format!("conversion_{}", operations::hash_json(&value))
}

fn check_seed(store: &Store, seed: &Seed) -> io::Result<()> {
    let manifest = authority::manifest(store)?;
    if !authority::enabled(store)?
        || manifest.cluster_id != seed.cluster_id
        || manifest.revision != seed.revision
        || manifest.digest != seed.manifest_digest
        || manifest.members.len() > MAX_MEMBERS
        || seed.at == 0
        || seed.at > crate::storage::now()
        || seed.initial_origin.len() != 32
        || !seed
            .initial_origin
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(stale());
    }
    authority::check(store, &seed.source)
}

fn validate_batch(store: &Store, batch: &Batch) -> io::Result<()> {
    check_seed(store, &batch.seed)?;
    let manifest = authority::manifest(store)?;
    let expected = manifest
        .members
        .iter()
        .map(|member| member.node_id.clone())
        .collect::<std::collections::BTreeSet<_>>();
    let actual = batch
        .members
        .keys()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    let source = batch.members.get(&batch.seed.source).ok_or_else(stale)?;
    if batch.id != batch_id(batch)
        || expected != actual
        || batch.members.is_empty()
        || batch.members.iter().any(|(node, member)| {
            member.node != *node
                || member.shared_digest != source.shared_digest
                || member.profile != source.profile
                || !member.plan_id.starts_with("assistant_")
                || member.plan_id.len() != 74
                || !knowledge::replication::valid_receipt(&member.shared_digest)
        })
    {
        return Err(invalid("assistant_transition_sources_diverged"));
    }
    Ok(())
}

fn shared_digest(plan: &Plan) -> String {
    let documents =
        SHARED_INPUTS.map(|name| (name, plan.before.get(name).map(|captured| &captured.digest)));
    operations::hash_json(&(documents, &plan.profile, &plan.before_receipt))
}

fn inspect(store: &Store, seed: &Seed) -> io::Result<(Plan, Inspection)> {
    check_seed(store, seed)?;
    let plan = if let Some(held) = checkpoint(store)? {
        if held.batch.as_ref().is_none_or(|batch| batch.seed != *seed) {
            return Err(stale());
        }
        held.plan
    } else {
        super::preview::prepare_for(store, seed.at, Some(&seed.initial_origin), &seed.source)?
    };
    validate(&plan)?;
    if !plan.blockers.is_empty() {
        return Err(invalid("assistant_transition_incomplete"));
    }
    let inspection = Inspection {
        node: authority::local_node(store)?,
        plan_id: plan.id.clone(),
        shared_digest: shared_digest(&plan),
        profile: plan.profile.stamp.clone(),
    };
    Ok((plan, inspection))
}

fn retained_digest(store: &Store) -> io::Result<String> {
    let documents = store.read_many(&SHARED_INPUTS)?;
    Ok(operations::hash_json(
        &SHARED_INPUTS.map(|name| (name, captured(documents.get(name)).digest)),
    ))
}

fn recorded_conversion(held: &Checkpoint) -> io::Result<Converted> {
    let documents = SHARED_INPUTS
        .iter()
        .map(|name| {
            Ok((
                *name,
                held.after.get(*name).ok_or_else(stale)?.digest.as_str(),
            ))
        })
        .collect::<io::Result<Vec<_>>>()?;
    Ok(Converted {
        receipt: held.target_receipt.clone().ok_or_else(stale)?,
        retained_digest: operations::hash_json(&documents),
    })
}

fn state(store: &Store, batch: &Batch, require_ready: bool) -> io::Result<MemberState> {
    validate_batch(store, batch)?;
    let held = checkpoint(store)?.ok_or_else(stale)?;
    let node = authority::local_node(store)?;
    if held.batch.as_ref() != Some(batch)
        || batch
            .members
            .get(&node)
            .is_none_or(|entry| entry.plan_id != held.plan.id)
    {
        return Err(stale());
    }
    let ready = held.phase == Phase::Complete || activity::quiescent(store);
    if require_ready && !ready {
        return Err(invalid("assistant_transition_work_active"));
    }
    let converted = if held.phase == Phase::Complete {
        let converted = recorded_conversion(&held)?;
        let released = held.release.as_ref().ok_or_else(stale)?;
        conversion_certificate(batch, released)?;
        if released.get(&node) != Some(&converted) {
            return Err(stale());
        }
        Some(converted)
    } else if let Some(receipt) = &held.target_receipt {
        if knowledge::replication::receipt(store)? != *receipt {
            return Err(stale());
        }
        Some(Converted {
            receipt: receipt.clone(),
            retained_digest: retained_digest(store)?,
        })
    } else {
        None
    };
    let stage = match held.phase {
        Phase::Complete => Stage::Complete,
        Phase::Published => Stage::Published,
        Phase::StoreCommitted => Stage::Converted,
        Phase::Prepared if ready => Stage::Ready,
        Phase::Prepared => Stage::Prepared,
    };
    Ok(MemberState {
        node,
        batch_id: batch.id.clone(),
        plan_id: held.plan.id,
        stage,
        converted,
    })
}

/// Publication leaves every member fenced. A durable source decision then
/// authorizes admission; the recorded certificate is reused after interruption.
/// Once admitted, later ordinary edits cannot invalidate that decided batch.
fn release(
    store: &Store,
    batch: &Batch,
    published: &BTreeMap<String, Converted>,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
    admit: bool,
) -> io::Result<()> {
    conversion_certificate(batch, published)?;
    let _publication = knowledge::replication::publication(store)?;
    let held = checkpoint(store)?.ok_or_else(stale)?;
    let node = authority::local_node(store)?;
    if held.batch.as_ref() != Some(batch)
        || (!admit && node != batch.seed.source)
        || held
            .release
            .as_ref()
            .is_some_and(|saved| saved != published)
        || published.get(&node) != Some(&recorded_conversion(&held)?)
        || !current()
    {
        return Err(stale());
    }
    if held.phase == Phase::Complete {
        return if held.release.as_ref() == Some(published) {
            Ok(())
        } else {
            Err(stale())
        };
    }
    if held.phase != Phase::Published
        || !activity::quiescent(store)
        || !bot_profile::transition_members_ready(store)?
        || knowledge::replication::receipt(store)?
            != held.target_receipt.clone().ok_or_else(stale)?
        || (admit && node == batch.seed.source && held.release.as_ref() != Some(published))
    {
        return Err(stale());
    }
    let guard = bot_profile::WriteGuard::capture_for_transition(store)?;
    let published = published.clone();
    store.transaction(move |tx| {
        guard.check(tx)?;
        if !current() || !after_current(tx, &held)? {
            return Err(stale());
        }
        let mut saved: Checkpoint =
            serde_json::from_value(tx.read(RECORD)?.ok_or_else(stale)?.value).map_err(domain)?;
        if saved != held {
            return Err(stale());
        }
        saved.release = Some(published);
        if admit {
            saved.phase = Phase::Complete;
        }
        tx.write(RECORD, serde_json::to_value(saved).map_err(domain)?)?;
        Ok(())
    })
}

fn conversion_certificate(
    batch: &Batch,
    converted: &BTreeMap<String, Converted>,
) -> io::Result<()> {
    let source = converted.get(&batch.seed.source).ok_or_else(stale)?;
    if !converted.keys().eq(batch.members.keys())
        || !knowledge::replication::valid_receipt(&source.receipt)
        || !knowledge::replication::valid_receipt(&source.retained_digest)
        || converted.values().any(|value| value != source)
    {
        return Err(invalid("assistant_transition_targets_diverged"));
    }
    Ok(())
}

pub(crate) fn handle(store: Arc<Store>, caller: &str, request: Request) -> io::Result<Reply> {
    handle_authorized(store, caller, request, Arc::new(|| true))
}

fn handle_authorized(
    store: Arc<Store>,
    caller: &str,
    request: Request,
    authorized: Arc<dyn Fn() -> bool + Send + Sync>,
) -> io::Result<Reply> {
    let epoch = crate::cluster::execution_epoch();
    if !authorized() {
        return Err(stale());
    }
    let seed = match &request {
        Request::Inspect(seed) => seed,
        Request::Begin(batch)
        | Request::Ready(batch)
        | Request::Convert { batch, .. }
        | Request::Finish { batch, .. }
        | Request::Commit { batch, .. }
        | Request::Release { batch, .. } => &batch.seed,
    };
    if caller != seed.source {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "assistant_transition_source",
        ));
    }
    check_seed(&store, seed)?;
    if let Request::Inspect(seed) = request {
        return inspect(&store, &seed).map(|(_, inspection)| Reply::Inspection(inspection));
    }
    let batch = match &request {
        Request::Begin(batch)
        | Request::Ready(batch)
        | Request::Convert { batch, .. }
        | Request::Finish { batch, .. }
        | Request::Commit { batch, .. }
        | Request::Release { batch, .. } => batch.clone(),
        Request::Inspect(_) => unreachable!(),
    };
    validate_batch(&store, &batch)?;
    let held_store = Arc::clone(&store);
    let seed = batch.seed.clone();
    let current: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
        authorized()
            && crate::cluster::execution_epoch() == epoch
            && check_seed(&held_store, &seed).is_ok()
    });
    let require_ready = matches!(request, Request::Ready(_));
    match request {
        Request::Begin(_) => {
            let (plan, inspection) = inspect(&store, &batch.seed)?;
            if batch.members.get(&inspection.node) != Some(&inspection) {
                return Err(stale());
            }
            begin_with(&store, &plan, Some(batch.clone()), current)?;
        }
        Request::Ready(_) => {}
        Request::Convert { fenced, .. } => {
            if !fenced.keys().eq(batch.members.keys())
                || fenced
                    .iter()
                    .any(|(node, plan)| batch.members[node].plan_id != *plan)
            {
                return Err(invalid("assistant_transition_fence_incomplete"));
            }
            state(&store, &batch, true)?;
            resume_with(&store, current, &|| activity::quiescent(&store), false)?;
        }
        Request::Finish { converted, .. } => {
            conversion_certificate(&batch, &converted)?;
            let held = state(&store, &batch, true)?;
            if held.converted.as_ref() != converted.get(&held.node) {
                return Err(stale());
            }
            resume_with(&store, current, &|| activity::quiescent(&store), true)?;
        }
        Request::Commit { published, .. } => release(&store, &batch, &published, current, false)?,
        Request::Release { published, .. } => release(&store, &batch, &published, current, true)?,
        Request::Inspect(_) => unreachable!(),
    }
    state(&store, &batch, require_ready).map(Reply::State)
}
