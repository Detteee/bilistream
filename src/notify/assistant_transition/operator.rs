//! Review tokens bind operator approval to exact retained data without sending
//! private member text, configuration or encrypted checkpoint bodies to a client.
use super::*;
use serde_json::{json, Value};

const REVIEW_SECONDS: u64 = 15 * 60;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Review {
    pub plan_id: String,
    pub created_at: u64,
    pub initial_origin: Option<String>,
    pub batch: Option<cluster::Batch>,
}

fn review(plan: &Plan, batch: Option<cluster::Batch>) -> Review {
    Review {
        plan_id: plan.id.clone(),
        created_at: plan.created_at,
        initial_origin: plan.initial_origin.clone(),
        batch,
    }
}

pub(super) fn view(plan: &Plan, state: &str, batch: Option<cluster::Batch>) -> Value {
    json!({"state":state,"review":review(plan,batch),"writer":plan.writer,
        "source_inventory":plan.sql_inventory,"blockers":plan.blockers,
        "retained_members":plan.memory.retained_members,
        "retained_explicit_notes":plan.memory.retained_notes,
        "quarantined_notes":plan.memory.quarantined.len(),
        "removed_episodes":plan.memory.removed_episodes,
        "preserved_attempts":plan.learning.attempts.len(),
        "unknown_batches":plan.learning.unfinished.len(),
        "reset_rows":plan.learning.inventory.len()})
}

pub(crate) fn status(store: &Store) -> io::Result<Value> {
    if let Some(held) = checkpoint(store)? {
        validate(&held.plan)?;
        let state = match held.phase {
            Phase::Prepared => "pending",
            Phase::StoreCommitted => "publishing",
            Phase::Published => "publishing",
            Phase::Complete => "complete",
        };
        return Ok(view(&held.plan, state, held.batch));
    }
    let required = bot_profile::transition_meta(store.read(bot_profile::RECORD)?)?
        .is_some_and(|meta| meta.schema != bot_profile::SCHEMA);
    Ok(json!({"state":if required {"required"} else {"current"}}))
}

pub(crate) fn preview(store: &Store) -> io::Result<Value> {
    let plan = prepare(store)?;
    Ok(view(
        &plan,
        if pending(store)? { "pending" } else { "review" },
        None,
    ))
}

pub(crate) fn apply(
    store: &Store,
    expected: &Review,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
) -> io::Result<Value> {
    if expected.batch.is_some() || cluster::authority::enabled(store)? {
        return Err(invalid("assistant_transition_cluster_required"));
    }
    if !current() {
        return Err(stale());
    }
    let plan = if let Some(held) = checkpoint(store)? {
        if review(&held.plan, None).plan_id != expected.plan_id
            || held.plan.created_at != expected.created_at
            || held.plan.initial_origin != expected.initial_origin
        {
            return Err(stale());
        }
        held.plan
    } else {
        let now = crate::storage::now();
        if expected.created_at > now || now.saturating_sub(expected.created_at) > REVIEW_SECONDS {
            return Err(stale());
        }
        preview::prepare_at(
            store,
            expected.created_at,
            expected.initial_origin.as_deref(),
        )?
    };
    if plan.id != expected.plan_id {
        return Err(stale());
    }
    begin(store, &plan, Arc::clone(&current))?;
    resume(store, current, &|| activity::quiescent(store))?;
    status(store)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_is_private_and_apply_requires_the_exact_reviewed_plan() {
        let fixture = super::super::tests::predecessor();
        let before = fixture
            .1
            .read_many(&[RECORD, persona::PERSONA_RECORD])
            .unwrap();
        let shown = preview(&fixture.1).unwrap();
        let mut token: Review = serde_json::from_value(shown["review"].clone()).unwrap();
        assert!(!shown.to_string().contains("保留人格内容"));
        let after = fixture
            .1
            .read_many(&[RECORD, persona::PERSONA_RECORD])
            .unwrap();
        for name in [RECORD, persona::PERSONA_RECORD] {
            assert_eq!(captured(before.get(name)), captured(after.get(name)));
        }
        let valid = token.clone();
        token.plan_id.push('0');
        assert!(apply(&fixture.1, &token, Arc::new(|| true)).is_err());
        assert!(!pending(&fixture.1).unwrap());
        assert_eq!(
            apply(&fixture.1, &valid, Arc::new(|| true)).unwrap()["state"],
            "complete"
        );
        assert_eq!(
            apply(&fixture.1, &valid, Arc::new(|| true)).unwrap()["state"],
            "complete"
        );
    }
}
