use super::*;

use std::path::PathBuf;
use std::sync::Arc;

use crate::storage::Store;

mod quality;
mod policy;
mod channels;
mod selection;

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        let mut random = [0_u8; 8];
        getrandom::fill(&mut random).unwrap();
        Self(std::env::temp_dir().join(format!(
            "bilistream-learning-{:x}",
            u64::from_le_bytes(random)
        )))
    }

    fn open(&self) -> Arc<Store> {
        Store::open(self.0.join("data"), self.0.join("keys/master.key")).unwrap()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn guard() -> Guard {
    let binding = "a".repeat(64);
    Guard {
        domain: Domain::QqGroup {
            local_id: 7,
            binding: binding.clone(),
        },
        deletion_generation: 0,
        memory_generation: 0,
        source: Origin::QqGroup {
            local_id: 7,
            binding,
        },
        link_generation: 0,
        permission_generation: "permitted-v1".into(),
        retirement_epoch: 0,
    }
}

fn evidence(id: &str, message_id: &str) -> Evidence {
    Evidence {
        id: id.into(),
        source: Source::Message {
            origin: guard().source,
            generation: 1,
            message_id: message_id.into(),
            speaker_key: Some("member_test".into()),
        },
        audience: Audience::Community {
            domain: guard().domain,
        },
        public_topic: true,
        observed_at: now(),
        occurred_at: None,
        excerpt: "观众讨论公开游戏术语，原句仅限来源审阅".into(),
    }
}

fn value(text: &str) -> Value {
    Value {
        kind: Kind::Knowledge,
        topic: "testgame".into(),
        predicate: "weapon_damage".into(),
        text: text.into(),
        context: "赛季尚未定位，不作为当前参数".into(),
        audience: Audience::Global,
        status: Status::Observed,
        evidence_ids: vec!["e1".into()],
        valid_from: None,
        expires_at: None,
    }
}

fn draft(seed: &str, text: &str) -> BatchDraft {
    let mut raw = evidence("raw", seed);
    raw.public_topic = false;
    let proposal = value(text);
    let projection = Evidence {
        id: "e1".into(),
        source: Source::Projection {
            reviewed: true,
            sources: vec![raw.source_id()],
            subject: proposal.topic.clone(),
            category: "game".into(),
            claim: hash_json(&(
                proposal.kind,
                &proposal.topic,
                &proposal.predicate,
                &proposal.text,
                &proposal.context,
            )),
        },
        audience: Audience::Global,
        public_topic: true,
        observed_at: now(),
        occurred_at: None,
        excerpt: text.into(),
    };
    BatchDraft {
        id: format!("lb_{seed}"),
        usage_batch_id: None,
        captured_at: now(),
        guard: guard(),
        cursor: 20,
        evidence: vec![projection, raw],
        candidates: vec![Candidate {
            target_id: None,
            expected_revision: 0,
            before: None,
            value: proposal,
        }],
        usage: Usage {
            received: 20,
            retained: 20,
            processed: 20,
            model_attempts: 1,
            ..Usage::default()
        },
    }
}

fn learn(store: &Store, draft: BatchDraft) -> Entry {
    let frozen = freeze(store, draft).unwrap();
    let committed = commit(store, &frozen.draft.id, &frozen.draft.guard).unwrap();
    assert!(committed.complete());
    let id = frozen.draft.candidates[0]
        .target_id
        .clone()
        .unwrap_or_else(|| frozen.draft.candidates[0].value.identity());
    entry(store, &id).unwrap()
}

#[test]
fn expression_samples_are_scoped_candidates_until_explicit_operator_approval() {
    let temporary = Temp::new();
    let store = temporary.open();
    let mut sample = draft(
        "expression_candidate",
        r#"{"cue":"开始了吗","response":"开始啦"}"#,
    );
    sample.candidates[0].value.kind = Kind::Style;
    sample.candidates[0].value.predicate = super::super::expression::PREDICATE.into();
    sample.candidates[0].value.audience = Audience::Conversation {
        origin: guard().source,
    };
    sample.candidates[0].value.status = Status::Candidate;
    sample.evidence = vec![evidence("e1", "expression_candidate")];
    sample.evidence[0].public_topic = false;
    assert!(validate_value(&sample.candidates[0].value).is_ok());
    let mut malformed = sample.candidates[0].value.clone();
    malformed.text = "plain style".into();
    assert!(validate_value(&malformed).is_err());
    malformed = sample.candidates[0].value.clone();
    malformed.audience = Audience::Global;
    assert!(validate_value(&malformed).is_err());
    let created = learn(&store, sample.clone());
    let mut promoted = sample;
    promoted.id = "lb_expression_promotion".into();
    promoted.candidates[0].target_id = Some(created.id.clone());
    promoted.candidates[0].expected_revision = created.revision;
    promoted.candidates[0].value.status = Status::Observed;
    let frozen = freeze(&store, promoted).unwrap();
    assert_eq!(
        commit(&store, &frozen.draft.id, &guard()).unwrap().results,
        vec![StepResult::Rejected {
            reason: "expression_requires_review".into()
        }]
    );
    let mut approved = created.value.clone();
    approved.status = Status::UserConfirmed;
    approved.evidence_ids = vec!["operator".into()];
    let source = Evidence {
        id: "operator".into(),
        source: Source::Administrator {
            principal: "operator".into(),
            operation_id: "approve_expression".into(),
        },
        audience: approved.audience.clone(),
        public_topic: false,
        observed_at: now(),
        occurred_at: None,
        excerpt: "批准此表达示例".into(),
    };
    let current = update(
        &store,
        &created.id,
        created.revision,
        approved,
        vec![source],
        Author::Operator,
        "approve_expression",
    )
    .unwrap();
    assert_eq!(current.value.status, Status::UserConfirmed);
    assert_eq!(current.value.audience, created.value.audience);
}

#[test]
fn accounting_never_marks_text_pending_and_rejects_content_changes() {
    let temporary = Temp::new();
    let store = temporary.open();
    let learned = learn(&store, draft("accounting", "testgame 记账不修改语义"));
    let valid = || {
        crate::notify::bot_profile::load(&store)
            .unwrap()
            .is_some_and(|meta| !meta.text_pending)
    };
    reserve_attempt_guarded(
        &store,
        &guard(),
        &Default::default(),
        AttemptKind::Model,
        now(),
        &valid,
    )
    .unwrap();
    let mut usage = batch(&store, &learned.batch_id).unwrap().usage;
    usage.model_attempts += 1;
    record_usage(&store, &learned.batch_id, usage.clone(), &valid).unwrap();
    finish_usage(&store, &learned.batch_id, usage, &valid).unwrap();
    assert!(valid());
    let receipt = knowledge::replication::receipt(&store).unwrap();
    let error = knowledge::replication::edit_accounting_with(&store, |tx| {
        tx.execute(
            "UPDATE learning_records SET digest='changed' WHERE kind='entry'",
            [],
        )?;
        Ok::<_, Error>(())
    });
    assert!(error.is_err());
    assert_eq!(knowledge::replication::receipt(&store).unwrap(), receipt);
    assert_eq!(entry(&store, &learned.id).unwrap(), learned);
    let frozen = freeze(
        &store,
        draft("content_still_pending", "testgame 内容写入仍受门控"),
    )
    .unwrap();
    let checked = std::cell::Cell::new(false);
    commit_guarded(&store, &frozen.draft.id, &guard(), &|| {
        let pending = crate::notify::bot_profile::load(&store)
            .unwrap()
            .unwrap()
            .text_pending;
        checked.set(pending);
        pending
    })
    .unwrap();
    assert!(checked.get());
}

#[test]
fn committed_accounting_recovers_publication_without_losing_reserved_budget() {
    let temporary = Temp::new();
    let store = temporary.open();
    learn(&store, draft("accounting_failure", "testgame 记账保留"));
    let conn = rusqlite::Connection::open(store.data_dir().join("bilistream.db")).unwrap();
    conn.execute_batch("CREATE TRIGGER accounting_publish_fail BEFORE UPDATE ON documents
        WHEN NEW.name='notify-bot-profile' BEGIN SELECT RAISE(ABORT,'accounting publication failure'); END;").unwrap();
    let limits = crate::notify::config::LlmLearning {
        model_attempts_per_hour: 1,
        ..Default::default()
    };
    assert!(matches!(
        reserve_attempt(&store, &guard(), &limits, AttemptKind::Model, now()),
        Err(Error::Knowledge(knowledge::Error::PublicationPending))
    ));
    assert!(
        !crate::notify::bot_profile::load(&store)
            .unwrap()
            .unwrap()
            .text_pending
    );
    conn.execute_batch("DROP TRIGGER accounting_publish_fail;")
        .unwrap();
    drop(conn);
    drop(store);
    let store = temporary.open();
    crate::notify::bot_profile::repair_publication(&store).unwrap();
    assert!(matches!(
        reserve_attempt(&store, &guard(), &limits, AttemptKind::Model, now()),
        Err(Error::Capacity("attempt_budget"))
    ));
    let target = Temp::new();
    let peer = target.open();
    transfer(&store, &peer);
    assert!(matches!(
        reserve_attempt(&peer, &guard(), &limits, AttemptKind::Model, now()),
        Err(Error::Capacity("attempt_budget"))
    ));
}

#[test]
fn context_stamp_ignores_bookkeeping_and_other_audiences_but_tracks_member_reversal() {
    let temporary = Temp::new();
    let store = temporary.open();
    let community = Audience::Community {
        domain: guard().domain,
    };
    let scoped = |seed: &str, audience: Audience| {
        let mut scoped = draft(seed, &format!("testgame {seed}"));
        scoped.candidates[0].value.audience = audience.clone();
        scoped.candidates[0].value.predicate = seed.into();
        scoped.evidence = vec![evidence("e1", seed)];
        scoped.evidence[0].public_topic = false;
        scoped.evidence[0].audience = audience;
        scoped
    };
    let local = learn(&store, scoped("stamp_local", community.clone()));
    let before = context_stamp(&store, &community).unwrap();
    reserve_attempt(
        &store,
        &guard(),
        &Default::default(),
        AttemptKind::Model,
        now(),
    )
    .unwrap();
    let mut usage = batch(&store, &local.batch_id).unwrap().usage;
    usage.model_attempts += 1;
    record_usage(&store, &local.batch_id, usage, &|| true).unwrap();
    mark_reviewed_guarded(&store, &local.change_id, &|| true).unwrap();
    assert_eq!(context_stamp(&store, &community).unwrap(), before);

    let other_domain = Domain::QqGroup {
        local_id: 8,
        binding: "b".repeat(64),
    };
    let mut other = scoped(
        "stamp_other",
        Audience::Community {
            domain: other_domain.clone(),
        },
    );
    other.guard.domain = other_domain;
    other.guard.source = Origin::QqGroup {
        local_id: 8,
        binding: "b".repeat(64),
    };
    if let Source::Message { origin, .. } = &mut other.evidence[0].source {
        *origin = other.guard.source.clone();
    }
    learn(&store, other);
    assert_eq!(context_stamp(&store, &community).unwrap(), before);

    let member = Audience::Member {
        domain: guard().domain,
        origin: guard().source,
        key: "member_one".into(),
    };
    let member_before = context_stamp(&store, &member).unwrap();
    let mut note = scoped("stamp_member", member.clone());
    note.candidates[0].value.kind = Kind::MemberNote;
    let note = learn(&store, note);
    assert_eq!(context_stamp(&store, &community).unwrap(), before);
    let member_after = context_stamp(&store, &member).unwrap();
    assert_ne!(member_after, member_before);
    let other_member = Audience::Member {
        domain: guard().domain,
        origin: guard().source,
        key: "member_two".into(),
    };
    let other_before = context_stamp(&store, &other_member).unwrap();
    revert(
        &store,
        &note.change_id,
        note.revision,
        "stamp_member_revert",
    )
    .unwrap();
    assert_eq!(context_stamp(&store, &member).unwrap(), member_before);
    assert_eq!(context_stamp(&store, &other_member).unwrap(), other_before);
    assert_eq!(context_stamp(&store, &community).unwrap(), before);
    revert(
        &store,
        &local.change_id,
        local.revision,
        "stamp_episode_revert",
    )
    .unwrap();
    assert_ne!(context_stamp(&store, &community).unwrap(), before);
}

#[test]
fn context_stamp_default_hash_matches_prior_five_field_representation() {
    use sha2::{Digest, Sha256};

    fn representation(
        audience: &Audience,
        head: Option<ClearHead>,
        entries: Vec<Entry>,
        profiles: Vec<(String, String)>,
        initialized: bool,
    ) -> String {
        let bytes = serde_json::to_vec(&(audience, head, entries, profiles, initialized))
            .expect("learning types serialize to JSON");
        format!("{:x}", Sha256::digest(bytes))
    }

    fn inventory(store: &Store) -> (Vec<(String, String)>, bool) {
        let conn = crate::notify::llm::knowledge::open(store).unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        (
            crate::notify::llm::characters::profiles::inventory_in(&tx).unwrap(),
            lifecycle_state_in(&tx)
                .unwrap()
                .is_some_and(|state| state.characters_initialized),
        )
    }

    let temporary = Temp::new();
    let store = temporary.open();
    let audience = Audience::Global;
    let default = context_stamp(&store, &audience).unwrap();
    let image = context_stamp_without_character_inventory(&store, &audience).unwrap();
    let (profiles, initialized) = inventory(&store);
    assert!(profiles.is_empty());
    assert!(!initialized);
    assert_eq!(
        default,
        representation(&audience, None, Vec::new(), profiles, initialized)
    );
    let image_bytes = serde_json::to_vec(&(&audience, None::<ClearHead>, Vec::<Entry>::new()))
        .expect("learning types serialize to JSON");
    assert_eq!(image, format!("{:x}", Sha256::digest(image_bytes)));
    assert_ne!(default, image);
}

#[test]
fn context_stamp_without_character_inventory_ignores_profile_inventory_but_tracks_knowledge() {
    use crate::notify::bot_profile;
    use crate::notify::llm::characters::profiles::{self, SaveRequest};

    fn operation(store: &Store, id: &str) -> OperationKey {
        OperationKey {
            epoch: lifecycle_state(store).unwrap().unwrap().operation_epoch,
            id: id.into(),
        }
    }

    fn current_draft(store: &Store, seed: &str, text: &str) -> BatchDraft {
        let mut draft = draft(seed, text);
        draft.guard.retirement_epoch = retirement_epoch(store).unwrap();
        draft
    }

    let temporary = Temp::new();
    let store = temporary.open();
    let audience = Audience::Global;
    let default_empty = context_stamp(&store, &audience).unwrap();

    bot_profile::activate_lifecycle(&store, &|| true).unwrap();
    bot_profile::initialize_characters(&store, &operation(&store, "initialize_profiles"), &|| true)
        .unwrap();
    let default_initialized = context_stamp(&store, &audience).unwrap();
    let image_initialized = context_stamp_without_character_inventory(&store, &audience).unwrap();
    assert_ne!(default_initialized, default_empty);
    assert_ne!(default_initialized, image_initialized);

    let conn = crate::notify::llm::knowledge::open(&store).unwrap();
    let tx = conn.unchecked_transaction().unwrap();
    let profiles = crate::notify::llm::characters::profiles::inventory_in(&tx).unwrap();
    let initialized = lifecycle_state_in(&tx)
        .unwrap()
        .is_some_and(|state| state.characters_initialized);
    drop(tx);
    assert!(initialized);
    assert!(!profiles.is_empty());

    let mut record = profiles::lookup(&store, "gemini.cat").unwrap().unwrap();
    record.profile.description.push_str(" 库存修订。");
    profiles::save_guarded(
        &store,
        &SaveRequest {
            profile: record.profile,
            expected_revision: record.revision,
            operation: operation(&store, "revise_profile_inventory"),
            enabled: true,
            impact_hash: None,
        },
        &|| true,
    )
    .unwrap();
    let default_revised = context_stamp(&store, &audience).unwrap();
    let image_revised = context_stamp_without_character_inventory(&store, &audience).unwrap();
    assert_ne!(default_revised, default_initialized);
    assert_eq!(image_revised, image_initialized);

    let learned = learn(&store, current_draft(&store, "stamp_image_knowledge", "公开武器参数已更新"));
    let default_learned = context_stamp(&store, &audience).unwrap();
    let image_learned = context_stamp_without_character_inventory(&store, &audience).unwrap();
    assert_ne!(default_learned, default_revised);
    assert_ne!(image_learned, image_revised);
    revert_managed(
        &store,
        &RevertRequest {
            operation: operation(&store, "stamp_image_knowledge_revert"),
            change_id: learned.change_id.clone(),
            expected_revision: learned.revision,
            fields: Vec::new(),
        },
        &|| true,
    )
    .unwrap();
    assert_eq!(
        context_stamp_without_character_inventory(&store, &audience).unwrap(),
        image_revised
    );
    assert_eq!(context_stamp(&store, &audience).unwrap(), default_revised);

    let community = Audience::Community {
        domain: guard().domain,
    };
    let image_community = context_stamp_without_character_inventory(&store, &community).unwrap();
    let scoped = {
        let mut scoped = current_draft(&store, "stamp_image_community", "社群条目应进入图像知识戳");
        scoped.candidates[0].value.audience = community.clone();
        scoped.candidates[0].value.predicate = "stamp_image_community".into();
        scoped.evidence = vec![evidence("e1", "stamp_image_community")];
        scoped.evidence[0].public_topic = false;
        scoped.evidence[0].audience = community.clone();
        scoped
    };
    let community_entry = learn(&store, scoped);
    let image_community_learned =
        context_stamp_without_character_inventory(&store, &community).unwrap();
    assert_ne!(image_community_learned, image_community);
    revert_managed(
        &store,
        &RevertRequest {
            operation: operation(&store, "stamp_image_community_revert"),
            change_id: community_entry.change_id.clone(),
            expected_revision: community_entry.revision,
            fields: Vec::new(),
        },
        &|| true,
    )
    .unwrap();
    assert_eq!(
        context_stamp_without_character_inventory(&store, &community).unwrap(),
        image_community
    );
}

fn queue_pending_deletion_without_reconcile(store: &Store, local_id: Option<u32>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let result = crate::notify::llm::memory::clear_long_memory_checked(
        store,
        local_id,
        None,
        Arc::new({
            let calls = Arc::clone(&calls);
            move || calls.fetch_add(1, Ordering::SeqCst) < 2
        }),
    );
    assert!(
        result.is_err(),
        "production clear must stop after queue and leave pending; calls={} result={result:?}",
        calls.load(Ordering::SeqCst)
    );
}

fn write_sealed_clear_head_without_sql_head(store: &Store, domain: &Domain) {
    // Labeled fixture: sealed MEMORY_RECORD.clear_heads differs from SQL
    // read_clear_head. cleanup/pending is left empty so this is not the
    // pending-deletion branch. Record shape follows current schema-3
    // storage semantics (generation >= head.memory_generation, ldel_ id).
    let head = ClearHead {
        domain: domain.clone(),
        memory_generation: 1,
        deletion_id: "ldel_stamp_mismatch_fixture".into(),
    };
    let value = serde_json::json!({
        "schema": 3,
        "revision": 1,
        "updated_at": now(),
        "episodes": [],
        "salt": "",
        "members": [],
        "names_limited": false,
        "generation": 1,
        "clear_heads": [head],
        "cleanup": [],
    });
    store
        .write(crate::notify::llm::memory::MEMORY_RECORD, value)
        .unwrap();
}

#[test]
fn context_stamp_default_and_image_are_revoked_when_deletion_is_pending() {
    let temporary = Temp::new();
    let store = temporary.open();
    let community = Audience::Community {
        domain: guard().domain,
    };
    let mut episode = draft("stamp_pending_episode", "社群经历用于进入待清理域");
    episode.candidates[0].value.kind = Kind::Episode;
    episode.candidates[0].value.audience = community.clone();
    episode.evidence = vec![evidence("e1", "stamp_pending_episode")];
    episode.evidence[0].public_topic = false;
    episode.evidence[0].audience = community.clone();
    learn(&store, episode);
    assert!(context_stamp(&store, &community).is_ok());
    assert!(context_stamp_without_character_inventory(&store, &community).is_ok());

    queue_pending_deletion_without_reconcile(&store, Some(7));
    let pending = crate::notify::llm::memory::cleanup::pending(&store).unwrap();
    assert!(
        pending
            .iter()
            .any(|deletion| deletion.domain == community.domain().cloned().unwrap()),
        "audience domain must be present in production pending, not a stub: {pending:?}"
    );
    assert!(
        matches!(context_stamp(&store, &community), Err(Error::Revoked)),
        "default context_stamp must return Revoked before hashing"
    );
    assert!(
        matches!(
            context_stamp_without_character_inventory(&store, &community),
            Err(Error::Revoked)
        ),
        "image context_stamp must return Revoked before hashing"
    );
}

#[test]
fn context_stamp_default_and_image_are_revoked_on_clear_head_mismatch() {
    let temporary = Temp::new();
    let store = temporary.open();
    let community = Audience::Community {
        domain: guard().domain,
    };
    assert!(context_stamp(&store, &community).is_ok());
    write_sealed_clear_head_without_sql_head(&store, &guard().domain);
    assert!(
        crate::notify::llm::memory::cleanup::pending(&store)
            .unwrap()
            .iter()
            .all(|deletion| &deletion.domain != community.domain().unwrap()),
        "mismatch case must not use a pending row"
    );
    let sealed =
        crate::notify::llm::memory::cleanup::clear_head(&store, community.domain().unwrap())
            .unwrap();
    let sql = crate::notify::llm::learning::clear_head(&store, community.domain().unwrap()).unwrap();
    assert_ne!(sealed, sql, "fixture must create a sealed vs SQL head mismatch");
    assert!(
        matches!(context_stamp(&store, &community), Err(Error::Revoked)),
        "default context_stamp must return Revoked on head mismatch, not a different hash"
    );
    assert!(
        matches!(
            context_stamp_without_character_inventory(&store, &community),
            Err(Error::Revoked)
        ),
        "image context_stamp must return Revoked on head mismatch, not a different hash"
    );
}

#[test]
fn usage_batch_identity_is_optional_immutable_and_shared_only_with_its_review() {
    let temporary = Temp::new();
    let store = temporary.open();
    let mut local = draft("metered", "已知公开事实");
    local.candidates.clear();
    let legacy = serde_json::to_value(&local).unwrap();
    assert!(legacy.get("usage_batch_id").is_none());
    assert_eq!(
        serde_json::from_value::<BatchDraft>(legacy)
            .unwrap()
            .usage_batch_id,
        None
    );
    local.usage_batch_id = Some(local.id.clone());
    let frozen = freeze(&store, local.clone()).unwrap();
    assert_eq!(frozen.draft.usage_batch_id, Some(local.id.clone()));
    let mut replay = local.clone();
    replay.usage_batch_id = None;
    assert!(matches!(
        freeze(&store, replay),
        Err(Error::Invalid("batch_replay_changed"))
    ));
    for invalid in [
        String::new(),
        "unprefixed".into(),
        "lb_other".into(),
        "lb_bad?secret".into(),
        format!("lb_{}", "x".repeat(128)),
    ] {
        let mut rejected = local.clone();
        rejected.usage_batch_id = Some(invalid);
        assert!(matches!(
            freeze(&store, rejected),
            Err(Error::Invalid("batch"))
        ));
    }
    let mut reviewed = local.clone();
    reviewed.id = public_review_batch_id(&local.id);
    let reviewed = freeze(&store, reviewed).unwrap();
    assert_eq!(
        reviewed.draft.usage_batch_id.as_deref(),
        Some(local.id.as_str())
    );
    validate_replica(&knowledge::open(&store).unwrap()).unwrap();
}

fn transfer(source: &Store, target: &Store) {
    let expected = knowledge::replication::receipt(source).unwrap();
    knowledge::replication::begin(target, &expected).unwrap();
    let mut after = None;
    loop {
        let page = knowledge::replication::manifest(source, &expected, after.as_deref()).unwrap();
        for id in knowledge::replication::stage_manifest(target, &page).unwrap() {
            let body = knowledge::replication::body(source, &expected, &id).unwrap();
            knowledge::replication::stage_body(target, &body).unwrap();
        }
        if page.complete {
            break;
        }
        after = page.entries.last().map(|entry| entry.meta.id.clone());
    }
    knowledge::replication::apply(target, &expected).unwrap();
    assert_eq!(knowledge::replication::receipt(target).unwrap(), expected);
}

#[test]
fn learned_public_text_reaches_bili_without_sharing_private_evidence_or_curated_grants() {
    let temp = Temp::new();
    let store = temp.open();
    let curated = knowledge::upload(
        &store,
        "curated.md",
        "人工文档",
        b"testgame curated private fact",
        knowledge::Scope::local_ids(vec![7]),
    )
    .unwrap();
    let learned = learn(
        &store,
        draft("public", "testgame 武器曾有两个数值说法，版本未知"),
    );
    let bili = knowledge::SourcePlan::for_bilibili(
        &crate::notify::config::LlmConfig::default(),
        Default::default(),
    );
    let hits = bili.reply(&store, "testgame", None, Vec::new());
    assert!(hits.iter().any(|hit| hit.contains("两个数值")), "{hits:?}");
    assert!(
        hits.iter()
            .all(|hit| !hit.contains("curated private") && !hit.contains("原句仅限")),
        "{hits:?}"
    );
    assert_eq!(knowledge::list(&store).unwrap(), vec![curated]);
    assert_eq!(learned.value.evidence_ids.len(), 1);
    let audit = revert_preview(&store, &learned.change_id).unwrap();
    let Source::Projection { sources, .. } = &audit.evidence[0].source else {
        panic!("projection");
    };
    let raw = super::evidence(&store, &sources[0]).unwrap();
    assert!(raw.excerpt.contains("原句仅限"));
    assert_eq!(
        raw.audience,
        Audience::Community {
            domain: guard().domain
        }
    );
}

#[test]
fn model_citations_cannot_expand_audience_or_claim_fabricated_sources() {
    let temp = Temp::new();
    let store = temp.open();
    let mut mixed = draft("private", "testgame 私有推测");
    let mut private = evidence("e2", "private-member");
    private.public_topic = false;
    private.audience = Audience::Member {
        domain: guard().domain,
        origin: guard().source,
        key: "member_secret".into(),
    };
    mixed.evidence[0].source = Source::Projection {
        reviewed: true,
        sources: vec![private.source_id()],
        subject: "testgame".into(),
        category: "game".into(),
        claim: hash_json(&(
            mixed.candidates[0].value.kind,
            &mixed.candidates[0].value.topic,
            &mixed.candidates[0].value.predicate,
            &mixed.candidates[0].value.text,
            &mixed.candidates[0].value.context,
        )),
    };
    mixed.evidence.push(private);
    assert!(matches!(
        freeze(&store, mixed),
        Err(Error::Invalid(_)) | Err(Error::Revoked)
    ));
    let mut forged = draft("forged", "testgame 没有证据");
    forged.candidates[0].value.evidence_ids = vec!["made_up".into()];
    assert!(matches!(
        freeze(&store, forged),
        Err(Error::Invalid("candidate"))
    ));
    let mut claim = draft("webclaim", "testgame 模型声称已外部证实");
    claim.candidates[0].value.status = Status::PublicSource;
    assert!(matches!(
        freeze(&store, claim),
        Err(Error::Invalid("public_source_missing"))
    ));
    let mut oversized = draft(
        "oversized_member",
        &"长".repeat(super::super::memory::MEMBER_FACTS_CHARS + 1),
    );
    oversized.candidates[0].value.kind = Kind::MemberNote;
    oversized.candidates[0].value.audience = Audience::Member {
        domain: guard().domain,
        origin: guard().source,
        key: "member_test".into(),
    };
    assert!(matches!(
        freeze(&store, oversized),
        Err(Error::Invalid("entry"))
    ));
    assert!(pending(&store).unwrap().is_empty());
    assert!(list(&store, 100).unwrap().is_empty());
}

#[test]
fn projections_reject_mismatched_claim_missing_dependency_and_private_member() {
    let temporary = Temp::new();
    let store = temporary.open();
    let mut mismatched = draft("projection_mismatch", "testgame 原命题");
    mismatched.candidates[0].value.text = "不同命题".into();
    assert!(matches!(
        freeze(&store, mismatched),
        Err(Error::Invalid("private_input_for_global_output"))
    ));
    let mut missing = draft("projection_missing", "testgame 没有依据");
    if let Source::Projection { sources, .. } = &mut missing.evidence[0].source {
        *sources = vec!["ls_missing".into()];
    }
    assert!(matches!(
        freeze(&store, missing),
        Err(Error::Invalid("evidence_dependency"))
    ));
    let mut private = draft("projection_private", "testgame 个人事实");
    private.evidence[1].audience = Audience::Member {
        domain: guard().domain,
        origin: guard().source,
        key: "member_private".into(),
    };
    assert!(freeze(&store, private).is_err());
    assert!(list(&store, 100).unwrap().is_empty());
}

#[test]
fn unfinished_public_reviews_share_the_two_frozen_slots_and_meter_before_completion() {
    let temporary = Temp::new();
    let store = temporary.open();
    for seed in ["unfinished_one", "unfinished_two"] {
        let mut draft = draft(seed, "testgame 待复核");
        draft.candidates[0].value.audience = Audience::Community {
            domain: guard().domain,
        };
        draft.candidates[0].value.status = Status::Candidate;
        draft.candidates[0].value.predicate = seed.into();
        draft.evidence[0].audience = Audience::Community {
            domain: guard().domain,
        };
        draft.evidence[0].public_topic = false;
        if let Source::Projection {
            reviewed, claim, ..
        } = &mut draft.evidence[0].source
        {
            *reviewed = false;
            let value = &draft.candidates[0].value;
            *claim = hash_json(&(
                value.kind,
                &value.topic,
                &value.predicate,
                &value.text,
                &value.context,
            ));
        }
        let frozen = freeze(&store, draft).unwrap();
        let finished = commit(&store, &frozen.draft.id, &guard()).unwrap();
        assert!(finished.complete());
        assert!(finished.unfinished());
    }
    assert_eq!(pending(&store).unwrap().len(), 2);
    assert!(matches!(
        freeze(&store, draft("over_capacity", "testgame 第三个")),
        Err(Error::Capacity("pending_batches"))
    ));
    let parent = batch(&store, "lb_unfinished_one").unwrap();
    let mut review = draft("child", "testgame 审阅结果");
    review.id = format!("lb_{}", hash_json(&(&parent.draft.id, "public_review")));
    review.guard = parent.draft.guard.clone();
    review.cursor = parent.draft.cursor;
    review.captured_at = parent.draft.captured_at;
    let reviewed = freeze(&store, review).unwrap();
    commit(&store, &reviewed.draft.id, &guard()).unwrap();
    let mut usage = batch(&store, "lb_unfinished_one").unwrap().usage;
    usage.model_attempts += 1;
    record_usage(&store, "lb_unfinished_one", usage.clone(), &|| true).unwrap();
    assert!(!batch(&store, "lb_unfinished_one").unwrap().usage_complete);
    finish_usage(&store, "lb_unfinished_one", usage, &|| true).unwrap();
    assert_eq!(pending(&store).unwrap().len(), 1);
    freeze(&store, draft("after_completion", "testgame 可开始")).unwrap();
}

#[test]
fn review_of_finished_parent_obeys_the_same_workflow_limit_as_replication() {
    let temporary = Temp::new();
    let store = temporary.open();
    let mut completed = draft("reviewed_parent", "testgame 已提取");
    completed.candidates.clear();
    let parent = freeze(&store, completed).unwrap();
    assert!(!parent.unfinished());
    for seed in ["new_first", "new_second"] {
        freeze(&store, draft(seed, "testgame 正在处理")).unwrap();
    }
    let mut review = draft("review_again", "testgame 公开补充");
    review.id = public_review_batch_id(&parent.draft.id);
    review.guard = parent.draft.guard;
    review.cursor = parent.draft.cursor;
    review.captured_at = parent.draft.captured_at;
    assert!(matches!(
        freeze(&store, review.clone()),
        Err(Error::Capacity("pending_batches"))
    ));
    validate_replica(&knowledge::open(&store).unwrap()).unwrap();
    commit(&store, "lb_new_first", &guard()).unwrap();
    freeze(&store, review).unwrap();
    validate_replica(&knowledge::open(&store).unwrap()).unwrap();
}

#[test]
fn exact_community_and_member_origin_are_preserved() {
    let temp = Temp::new();
    let store = temp.open();
    let mut private = draft("community", "testgame 群内用法");
    private.candidates[0].value.audience = Audience::Community {
        domain: guard().domain,
    };
    private.evidence[0].public_topic = false;
    private.evidence[0] = evidence("e1", "community");
    private.evidence[0].public_topic = false;
    let learned = learn(&store, private);
    let same = Audience::Community {
        domain: guard().domain,
    };
    let other = Audience::Community {
        domain: Domain::QqGroup {
            local_id: 8,
            binding: "b".repeat(64),
        },
    };
    assert_eq!(
        recall(&store, "testgame", &same, now(), 8).unwrap(),
        vec![learned]
    );
    assert!(recall(&store, "testgame", &other, now(), 8)
        .unwrap()
        .is_empty());
    assert!(recall(&store, "testgame", &Audience::Global, now(), 8)
        .unwrap()
        .is_empty());
    let member = Audience::Member {
        domain: guard().domain,
        origin: guard().source,
        key: "member_one".into(),
    };
    let linked = Audience::Member {
        domain: guard().domain,
        origin: Origin::BiliRoom {
            room_id: 12,
            binding: "bili_account".into(),
        },
        key: "member_one".into(),
    };
    assert!(!member.permits(&linked));
    assert!(same.permits(&linked));
}

#[test]
fn corrections_revert_with_cas_and_late_batches_do_not_restore_the_rejected_version() {
    let temp = Temp::new();
    let store = temp.open();
    let first = learn(&store, draft("first", "testgame 原先45"));
    let mut correction = draft("correction", "testgame 曾经45，后续50；赛季未定位");
    correction.candidates[0].target_id = Some(first.id.clone());
    correction.candidates[0].expected_revision = first.revision;
    let frozen = freeze(&store, correction.clone()).unwrap();
    assert_eq!(freeze(&store, correction).unwrap(), frozen);
    let committed = commit(&store, &frozen.draft.id, &guard()).unwrap();
    assert_eq!(committed.results, vec![StepResult::Applied { revision: 2 }]);
    let second = entry(&store, &first.id).unwrap();
    assert!(matches!(
        revert(&store, &first.change_id, second.revision, "bad_revert"),
        Err(Error::Conflict(2))
    ));
    let restored = revert(&store, &second.change_id, second.revision, "revert_second").unwrap();
    assert_eq!(restored.revision, 3);
    assert_eq!(restored.value, first.value);
    assert_eq!(
        revert(&store, &second.change_id, second.revision, "revert_second").unwrap(),
        restored
    );
    commit(&store, &frozen.draft.id, &guard()).unwrap();
    assert_eq!(entry(&store, &first.id).unwrap(), restored);
    let preview = revert_preview(&store, &second.change_id).unwrap();
    assert!(!preview.can_revert);
    assert_eq!(preview.current, Some(restored));
}

#[test]
fn source_rejection_and_domain_clear_reject_frozen_results_without_touching_other_entries() {
    let temp = Temp::new();
    let store = temp.open();
    let learned = learn(&store, draft("source", "testgame 可撤回来源"));
    let mut late = draft("late", "testgame 迟到覆盖");
    late.candidates[0].target_id = Some(learned.id.clone());
    late.candidates[0].expected_revision = learned.revision;
    late.evidence = draft("source", "testgame 迟到覆盖").evidence;
    let late = freeze(&store, late).unwrap();
    assert_eq!(
        reject_source(&store, &evidence("raw", "source").source_id()).unwrap(),
        1
    );
    let finished = commit(&store, &late.draft.id, &guard()).unwrap();
    assert!(matches!(finished.results[0], StepResult::Rejected { .. }));
    assert_eq!(
        entry(&store, &learned.id).unwrap().value.status,
        Status::Retracted
    );
    assert!(recall(&store, "testgame", &Audience::Global, now(), 8)
        .unwrap()
        .is_empty());
    let next = draft("clear", "othergame 后续全局条目");
    let next = freeze(&store, next).unwrap();
    assert_eq!(revoke_domain(&store, &guard().domain, 0).unwrap(), 1);
    assert_eq!(generation(&store, &guard().domain).unwrap(), 1);
    let result = commit(&store, &next.draft.id, &guard()).unwrap();
    assert!(matches!(result.results[0], StepResult::Rejected { .. }));
}

#[test]
fn prior_knowledge_checks_transitive_revisions_and_validity_periods() {
    for expire in [false, true] {
        let temporary = Temp::new();
        let store = temporary.open();
        let mut original = draft("prior_root", "testgame 原始知识");
        let cutoff = now() + 30;
        if expire {
            original.candidates[0].value.expires_at = Some(cutoff);
        }
        let root = learn(&store, original);
        let mut previous = root.clone();
        for seed in ["derivedgame", "childgame"] {
            let mut derivative = draft(seed, &format!("testgame {seed} 派生解释"));
            derivative.candidates[0].value.topic = seed.into();
            derivative.evidence[0] = Evidence {
                id: "e1".into(),
                source: Source::Knowledge {
                    entry_id: previous.id.clone(),
                    revision: previous.revision,
                },
                audience: Audience::Global,
                public_topic: true,
                observed_at: now(),
                occurred_at: None,
                excerpt: previous.value.text.clone(),
            };
            previous = learn(&store, derivative);
        }
        assert_eq!(
            recall(&store, "testgame", &Audience::Global, now(), 8)
                .unwrap()
                .len(),
            3
        );
        let at = if expire {
            cutoff
        } else {
            let mut correction = draft("prior_changed", "testgame 原始知识已更正");
            correction.candidates[0].target_id = Some(root.id.clone());
            correction.candidates[0].expected_revision = root.revision;
            learn(&store, correction);
            now()
        };
        let recalled = recall(&store, "testgame", &Audience::Global, at, 8).unwrap();
        assert!(recalled.iter().all(|entry| entry.id == root.id));
        validate_replica(&knowledge::open(&store).unwrap()).unwrap();
    }
}

#[test]
fn frozen_projection_evidence_survives_other_batch_compaction() {
    let temporary = Temp::new();
    let store = temporary.open();
    let first = freeze(&store, draft("gc_first", "testgame 第一份证据")).unwrap();
    let mut second = draft("gc_second", "testgame 第二份证据");
    second.candidates[0].target_id = Some(first.draft.candidates[0].value.identity());
    second.candidates[0].expected_revision = 1;
    let second = freeze(&store, second).unwrap();
    let first = commit(&store, &first.draft.id, &guard()).unwrap();
    assert_eq!(first.results, [StepResult::Applied { revision: 1 }]);
    let second = commit(&store, &second.draft.id, &guard()).unwrap();
    assert_eq!(second.results, [StepResult::Applied { revision: 2 }]);
    validate_replica(&knowledge::open(&store).unwrap()).unwrap();
}

#[test]
fn domain_clear_retracts_message_derivatives_and_preserves_independent_web_facts() {
    let temp = Temp::new();
    let store = temp.open();
    let first = learn(&store, draft("domain_message", "testgame 聊天主张"));
    let mut derivative = draft("domain_derivative", "derivedgame 派生解释");
    derivative.candidates[0].value.topic = "derivedgame".into();
    derivative.evidence[0] = Evidence {
        id: "e1".into(),
        source: Source::Knowledge {
            entry_id: first.id.clone(),
            revision: first.revision,
        },
        audience: Audience::Global,
        public_topic: true,
        observed_at: now(),
        occurred_at: None,
        excerpt: first.value.text.clone(),
    };
    let derived = learn(&store, derivative);
    let mut web = draft("domain_web", "webgame 公开独立事实");
    web.candidates[0].value.topic = "webgame".into();
    web.evidence[0] = Evidence {
        id: "e1".into(),
        source: Source::Web {
            url: "https://example.org/fact".into(),
            query: "webgame".into(),
            provider: "test".into(),
            page: false,
        },
        audience: Audience::Global,
        public_topic: true,
        observed_at: now(),
        occurred_at: None,
        excerpt: "公开独立资料".into(),
    };
    let web = learn(&store, web);
    revoke_domain(&store, &guard().domain, 0).unwrap();
    assert_eq!(
        entry(&store, &first.id).unwrap().value.status,
        Status::Retracted
    );
    assert_eq!(
        entry(&store, &derived.id).unwrap().value.status,
        Status::Retracted
    );
    assert_eq!(entry(&store, &web.id).unwrap(), web);
    let mut replay = draft("replay_removed_message", "testgame 原消息被重新提交");
    replay.guard.deletion_generation = 1;
    replay.evidence = draft("domain_message", "testgame 原消息被重新提交").evidence;
    assert!(matches!(freeze(&store, replay), Err(Error::Revoked)));
    validate_replica(&knowledge::open(&store).unwrap()).unwrap();
}

#[test]
fn full_peer_copy_retains_sources_revisions_revert_and_frozen_recovery() {
    let source_temp = Temp::new();
    let source = source_temp.open();
    let target_temp = Temp::new();
    let target = target_temp.open();
    let first = learn(&source, draft("copy", "testgame 可复制完整来源"));
    let mut next = draft("copy_pending", "testgame 新证据修订");
    next.candidates[0].target_id = Some(first.id.clone());
    next.candidates[0].expected_revision = first.revision;
    let pending = freeze(&source, next).unwrap();
    transfer(&source, &target);
    assert_eq!(entry(&target, &first.id).unwrap(), first);
    assert_eq!(batch(&target, &pending.draft.id).unwrap(), pending);
    assert_eq!(
        revert_preview(&target, &first.change_id).unwrap().evidence,
        revert_preview(&source, &first.change_id).unwrap().evidence
    );
    commit(&target, &pending.draft.id, &guard()).unwrap();
    let second = entry(&target, &first.id).unwrap();
    assert_eq!(second.revision, 2);
    revert(&target, &second.change_id, 2, "copy_revert").unwrap();
    transfer(&target, &source);
    assert_eq!(entry(&source, &first.id).unwrap().value, first.value);
    commit(&source, &pending.draft.id, &guard()).unwrap();
    assert_eq!(entry(&source, &first.id).unwrap().revision, 3);
}

#[test]
fn sql_episode_replication_preserves_current_payload_without_retained_audit() {
    let source_temp = Temp::new();
    let source = source_temp.open();
    let target_temp = Temp::new();
    let target = target_temp.open();
    let mut draft = draft("sql_episode", "testgame 社区经历");
    draft.candidates[0].value.kind = Kind::Episode;
    draft.candidates[0].value.audience = Audience::Community {
        domain: draft.guard.domain.clone(),
    };
    draft.evidence = vec![evidence("e1", "sql_episode")];
    draft.evidence[0].public_topic = false;
    let frozen = freeze(&source, draft).unwrap();
    let completed = commit(&source, &frozen.draft.id, &frozen.draft.guard).unwrap();
    assert!(completed.complete());
    assert_eq!(completed.results, vec![StepResult::Applied { revision: 1 }]);
    let learned = entry(&source, &frozen.draft.candidates[0].value.identity()).unwrap();
    validate_replica(&knowledge::open(&source).unwrap()).unwrap();
    let audit = changes(&source, 10).unwrap().remove(0);
    assert_eq!(audit.after, learned);
    assert_eq!(audit.at, learned.updated_at);
    transfer(&source, &target);
    assert_eq!(changes(&target, 10).unwrap(), [audit]);
    assert_eq!(entry(&target, &learned.id).unwrap(), learned);
    knowledge::replication::edit(&source, |tx| {
        tx.execute(
            "DELETE FROM learning_records WHERE kind='change' AND target=?1",
            [&learned.id],
        )
        .map_err(knowledge::Error::Db)?;
        Ok(())
    })
    .unwrap();
    transfer(&source, &target);
    for store in [&source, &target] {
        assert_eq!(entry(store, &learned.id).unwrap(), learned);
        assert!(changes(store, 10).unwrap().is_empty());
        assert!(matches!(
            revert_preview(store, &learned.change_id),
            Err(Error::HistoryPruned)
        ));
        assert_eq!(
            recall(store, "testgame", &learned.value.audience, now(), 8).unwrap(),
            vec![learned.clone()]
        );
        validate_replica(&knowledge::open(store).unwrap()).unwrap();
    }
}

#[test]
fn incomplete_dependency_rejects_peer_activation_without_replacing_live_corpus() {
    let source_temp = Temp::new();
    let source = source_temp.open();
    let target_temp = Temp::new();
    let target = target_temp.open();
    let learned = learn(&source, draft("missing_dependency", "testgame 保留引用"));
    let old = learn(&target, draft("old_target", "testgame 目标仍保持原值"));
    knowledge::replication::edit(&source, |tx| {
        tx.execute("DELETE FROM learning_records WHERE kind='evidence'", [])
            .map_err(knowledge::Error::Db)?;
        Ok(())
    })
    .unwrap();
    let expected = knowledge::replication::receipt(&source).unwrap();
    knowledge::replication::begin(&target, &expected).unwrap();
    let page = knowledge::replication::manifest(&source, &expected, None).unwrap();
    for id in knowledge::replication::stage_manifest(&target, &page).unwrap() {
        knowledge::replication::stage_body(
            &target,
            &knowledge::replication::body(&source, &expected, &id).unwrap(),
        )
        .unwrap();
    }
    assert!(knowledge::replication::apply(&target, &expected).is_err());
    assert_eq!(entry(&target, &old.id).unwrap(), old);
    assert_ne!(
        entry(&target, &old.id).unwrap().change_id,
        learned.change_id
    );
}

#[test]
fn budgets_count_actual_attempts_and_survive_reopen_and_peer_copy() {
    let source_temp = Temp::new();
    let source = source_temp.open();
    let limits = crate::notify::config::LlmLearning {
        model_attempts_per_hour: 2,
        searches_per_hour: 2,
        batches_per_scope_hour: 1,
        ..Default::default()
    };
    reserve_attempt(&source, &guard(), &limits, AttemptKind::Model, now()).unwrap();
    reserve_attempt(&source, &guard(), &limits, AttemptKind::Search, now()).unwrap();
    reserve_attempt(&source, &guard(), &limits, AttemptKind::Page, now()).unwrap();
    assert!(matches!(
        reserve_attempt(&source, &guard(), &limits, AttemptKind::Search, now()),
        Err(Error::Capacity("attempt_budget"))
    ));
    drop(source);
    let source = source_temp.open();
    let target_temp = Temp::new();
    let target = target_temp.open();
    transfer(&source, &target);
    reserve_attempt(&target, &guard(), &limits, AttemptKind::Model, now()).unwrap();
    assert!(matches!(
        reserve_attempt(&target, &guard(), &limits, AttemptKind::Model, now()),
        Err(Error::Capacity("attempt_budget"))
    ));
    reserve_attempt(&target, &guard(), &limits, AttemptKind::Batch, now()).unwrap();
    assert!(reserve_attempt(&target, &guard(), &limits, AttemptKind::Batch, now()).is_err());
}

#[test]
fn bounded_batches_and_revision_retention_preserve_curated_docs_and_sources() {
    let temp = Temp::new();
    let store = temp.open();
    freeze(&store, draft("flight_one", "testgame 待恢复1")).unwrap();
    freeze(&store, draft("flight_two", "testgame 待恢复2")).unwrap();
    assert!(matches!(
        freeze(&store, draft("flight_three", "testgame 待恢复3")),
        Err(Error::Capacity("pending_batches"))
    ));
    commit(&store, "lb_flight_one", &guard()).unwrap();
    commit(&store, "lb_flight_two", &guard()).unwrap();
    let mut current = list(&store, 10).unwrap().remove(0);
    let original_id = current.change_id.clone();
    for index in 0..25 {
        let mut next = draft(
            &format!("revision{index}"),
            &format!("testgame 修订{index}"),
        );
        next.candidates[0].target_id = Some(current.id.clone());
        next.candidates[0].expected_revision = current.revision;
        current = learn(&store, next);
    }
    assert_eq!(changes(&store, 100).unwrap().len(), MAX_TARGET_CHANGES);
    assert!(matches!(
        revert_preview(&store, &original_id),
        Err(Error::HistoryPruned)
    ));
    let conn = knowledge::open(&store).unwrap();
    validate_replica(&conn).unwrap();
    let count: usize = conn
        .query_row(
            "SELECT COUNT(*) FROM learning_records WHERE kind='evidence'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(count <= 2 * (MAX_TARGET_CHANGES + 1), "{count}");
}

#[test]
fn partial_batch_retains_success_when_another_target_conflicts() {
    let temp = Temp::new();
    let store = temp.open();
    let old = learn(&store, draft("existing", "testgame 已存在"));
    let mut mixed = draft("partial", "testgame 第一项冲突");
    mixed.candidates[0].target_id = Some(old.id);
    mixed.candidates[0].expected_revision = 77;
    let mut second = mixed.candidates[0].clone();
    second.target_id = None;
    second.expected_revision = 0;
    second.value.predicate = "another_fact".into();
    let mut support = mixed.evidence[0].clone();
    support.id = "e2".into();
    if let Source::Projection { claim, .. } = &mut support.source {
        *claim = hash_json(&(
            second.value.kind,
            &second.value.topic,
            &second.value.predicate,
            &second.value.text,
            &second.value.context,
        ));
    }
    second.value.evidence_ids = vec!["e2".into()];
    mixed.evidence.push(support);
    mixed.candidates.push(second);
    let frozen = freeze(&store, mixed).unwrap();
    let result = commit(&store, &frozen.draft.id, &guard()).unwrap();
    assert_eq!(
        result.results,
        vec![
            StepResult::Conflict {
                current_revision: 1
            },
            StepResult::Applied { revision: 1 }
        ]
    );
    assert_eq!(list(&store, 10).unwrap().len(), 2);
}

#[test]
fn committed_learning_pending_publication_recovers_without_new_revision() {
    let temp = Temp::new();
    let store = temp.open();
    let frozen = freeze(&store, draft("pending_publish", "testgame 提交后发布失败")).unwrap();
    let conn = rusqlite::Connection::open(store.data_dir().join("bilistream.db")).unwrap();
    conn.execute_batch("CREATE TABLE learning_publish_fault (writes INTEGER NOT NULL);
        INSERT INTO learning_publish_fault VALUES (0);
        CREATE TRIGGER learning_publish_fail BEFORE UPDATE ON documents
        WHEN NEW.name='notify-bot-profile' BEGIN
          UPDATE learning_publish_fault SET writes=writes+1;
          SELECT CASE WHEN (SELECT writes FROM learning_publish_fault)>1 THEN RAISE(ABORT,'publish failure') END;
        END;").unwrap();
    assert!(matches!(
        commit(&store, &frozen.draft.id, &guard()),
        Err(Error::Knowledge(knowledge::Error::PublicationPending))
    ));
    let current = entry(&store, &frozen.draft.candidates[0].value.identity()).unwrap();
    assert_eq!(current.revision, 1);
    assert!(
        crate::notify::bot_profile::load(&store)
            .unwrap()
            .unwrap()
            .text_pending
    );
    conn.execute_batch("DROP TRIGGER learning_publish_fail; DROP TABLE learning_publish_fault;")
        .unwrap();
    drop(conn);
    drop(store);
    let store = temp.open();
    let result = commit(&store, &frozen.draft.id, &guard()).unwrap();
    assert!(result.complete());
    assert_eq!(entry(&store, &current.id).unwrap(), current);
    assert!(
        !crate::notify::bot_profile::load(&store)
            .unwrap()
            .unwrap()
            .text_pending
    );
}
