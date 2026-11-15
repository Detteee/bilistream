use super::*;
use crate::notify::test_support::TestStore;
use serde_json::json;

thread_local! {
    static AFTER_SNAPSHOT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn after_snapshot() {
    let hook = AFTER_SNAPSHOT.with(|hook| hook.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}

fn setup() -> (TestStore, Capture) {
    let temp = TestStore::new("learning-debug");
    let mut config = crate::test_support::config("debug-node", 1);
    config.cluster.enabled = false;
    config.bililive.room = 77;
    temp.1
        .write("config.json", serde_json::to_value(config).unwrap())
        .unwrap();
    let binding =
        memory_binding::snapshot(&temp.1, memory::Scope::Bilibili(77), (23, 1, 1, 0)).unwrap();
    let guard = Guard {
        domain: binding.domain.clone(),
        source: memory_binding::origin_for_scope(&temp.1, binding.source_scope).unwrap(),
        deletion_generation: generation(&temp.1, &binding.domain).unwrap(),
        memory_generation: memory::learning::generation(&temp.1, &binding.domain).unwrap(),
        link_generation: binding.link_generation,
        retirement_epoch: retirement_epoch(&temp.1).unwrap(),
        permission_generation: "debug-test".into(),
    };
    let source = Evidence {
        id: "m1".into(),
        source: Source::Message {
            origin: guard.source.clone(),
            generation: 1,
            message_id: "private-platform-message".into(),
            speaker_key: None,
        },
        audience: Audience::Community {
            domain: guard.domain.clone(),
        },
        public_topic: false,
        observed_at: now(),
        occurred_at: None,
        excerpt: String::new(),
    };
    let capture = Capture {
        guard,
        source_binding: binding.source_binding,
        authority: authority(&temp.1).unwrap(),
        counts: Counts {
            received: 1,
            retained: 1,
            suffix: 1,
            eligible: 1,
            prepared: 1,
            selected: 1,
            request_chars: 1800,
            ..Counts::default()
        },
        rows: vec![CapturedRow {
            row: Row {
                label: "m1".into(),
                speaker: "speaker1".into(),
                at: now(),
                text: "完整条件：只限周末，平日不适用。".into(),
                model_text: None,
                stage: "selected".into(),
                selected: true,
            },
            source,
            notice: false,
            sticker: false,
            operational: false,
        }],
        supporting: Vec::new(),
        omitted_rows: 0,
    };
    (temp, capture)
}

fn finish() -> Completion {
    Completion {
        outcome: "zero",
        raw_proposals: Some(2),
        accepted_proposals: Some(0),
    }
}

#[test]
fn busy_debug_storage_refuses_immediately_without_waiting_for_the_writer() {
    let (temp, capture) = setup();
    let mut held = knowledge::open(&temp.1).unwrap();
    let transaction = held
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let started = std::time::Instant::now();
    let result = insert(&temp.1, "lb_contended", "debug-node", capture, &|| true);
    assert!(matches!(
        result,
        Err(Error::Knowledge(knowledge::Error::Db(_)))
    ));
    assert!(started.elapsed() < std::time::Duration::from_millis(500));
    assert!(cleanup(&temp.1).is_err());
    drop(transaction);
    assert_eq!(
        read(&temp.1, "lb_contended").unwrap().availability,
        "not_recorded"
    );
}

#[test]
fn terminal_capture_uses_the_callers_writer_without_nested_transaction() {
    let (temp, capture) = setup();
    let token = insert(&temp.1, "lb_same_writer", "debug-node", capture, &|| true)
        .unwrap()
        .unwrap();
    let before = read(&temp.1, &token.id).unwrap();
    let receipt = knowledge::replication::receipt(&temp.1).unwrap();
    let mut conn = knowledge::open(&temp.1).unwrap();
    conn.busy_timeout(std::time::Duration::ZERO).unwrap();
    assert_eq!(
        conn.query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0))
            .unwrap(),
        "delete"
    );
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    // This same lock refused the old standalone complete(). Completion now
    // updates on its owning transaction, without extending its busy timeout.
    assert!(complete(&temp.1, &token, &finish()).is_err());
    complete_in(&temp.1, &tx, &token, &finish()).unwrap();
    tx.commit().unwrap();
    let after = read(&temp.1, &token.id).unwrap();
    assert_eq!(after.outcome.as_deref(), Some("zero"));
    assert_eq!(after.counts.unwrap().raw_proposals, Some(2));
    assert_eq!(after.expires_at, before.expires_at);
    assert_eq!(after.revision, before.revision);
    assert_eq!(knowledge::replication::receipt(&temp.1).unwrap(), receipt);
}

#[test]
fn local_capture_read_discard_and_late_completion_preserve_canonical_receipt() {
    let (temp, capture) = setup();
    let receipt = knowledge::replication::receipt(&temp.1).unwrap();
    let manifest =
        serde_json::to_value(knowledge::replication::manifest(&temp.1, &receipt, None).unwrap())
            .unwrap();
    let stamp = context_stamp(
        &temp.1,
        &Audience::Community {
            domain: capture.guard.domain.clone(),
        },
    )
    .unwrap();
    let token = insert(&temp.1, "lb_debug", "debug-node", capture.clone(), &|| true)
        .unwrap()
        .unwrap();
    assert!((1..=(1_u64 << 53) - 1).contains(&token.revision));
    assert!(
        insert(&temp.1, "lb_debug", "debug-node", capture.clone(), &|| true)
            .unwrap()
            .is_none()
    );
    let first = read(&temp.1, &token.id).unwrap();
    assert_eq!(first.rows, vec![capture.rows[0].row.clone()]);
    assert_eq!(first.availability, "available");
    let safe = serde_json::to_string(&first).unwrap();
    assert!(!safe.contains("private-platform-message"));
    assert!(!safe.contains("source_binding"));
    assert!(!safe.contains("permission_generation"));
    assert!(matches!(
        discard(&temp.1, &token.id, "other-node", token.revision, &|| true),
        Err(Error::Revoked)
    ));
    assert!(matches!(
        discard(
            &temp.1,
            &token.id,
            &token.execution_node,
            token.revision + 1,
            &|| true
        ),
        Err(Error::Conflict(_))
    ));
    assert!(matches!(
        discard(
            &temp.1,
            &token.id,
            &token.execution_node,
            token.revision,
            &|| false
        ),
        Err(Error::Revoked)
    ));
    let wrong = Token {
        revision: token.revision + 1,
        ..token.clone()
    };
    complete(&temp.1, &wrong, &finish()).unwrap();
    assert_eq!(
        read(&temp.1, &token.id).unwrap().outcome.as_deref(),
        Some("extracting")
    );
    complete(&temp.1, &token, &finish()).unwrap();
    let completed = read(&temp.1, &token.id).unwrap();
    assert_eq!(completed.expires_at, first.expires_at);
    assert_eq!(completed.counts.unwrap().filtered_proposals, Some(2));
    assert_eq!(
        discard(
            &temp.1,
            &token.id,
            &token.execution_node,
            token.revision,
            &|| true
        )
        .unwrap()
        .availability,
        "discarded"
    );
    complete(&temp.1, &token, &finish()).unwrap();
    assert_eq!(
        read(&temp.1, &token.id).unwrap().availability,
        "not_recorded"
    );
    assert_eq!(
        discard(
            &temp.1,
            &token.id,
            &token.execution_node,
            token.revision,
            &|| true
        )
        .unwrap()
        .availability,
        "discarded"
    );
    assert_eq!(knowledge::replication::receipt(&temp.1).unwrap(), receipt);
    assert_eq!(
        serde_json::to_value(knowledge::replication::manifest(&temp.1, &receipt, None).unwrap())
            .unwrap(),
        manifest
    );
    assert_eq!(
        context_stamp(
            &temp.1,
            &Audience::Community {
                domain: capture.guard.domain
            }
        )
        .unwrap(),
        stamp
    );
}

#[test]
fn expiry_is_immutable_and_completion_never_recreates_expired_content() {
    let (temp, capture) = setup();
    let token = insert(&temp.1, "lb_expiry", "debug-node", capture, &|| true)
        .unwrap()
        .unwrap();
    let conn = knowledge::open(&temp.1).unwrap();
    let (created, expires): (u64, u64) = conn
        .query_row(
            "SELECT created_at,expires_at FROM learning_debug WHERE id=?1",
            [&token.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(expires - created, 24 * 60 * 60);
    conn.execute(
        "UPDATE learning_debug SET expires_at=?1 WHERE id=?2",
        params![now(), token.id],
    )
    .unwrap();
    drop(conn);
    assert_eq!(read(&temp.1, &token.id).unwrap().availability, "expired");
    complete(&temp.1, &token, &finish()).unwrap();
    assert_eq!(
        read(&temp.1, &token.id).unwrap().availability,
        "not_recorded"
    );
}

#[test]
fn persistent_capture_reopens_with_original_expiry_and_counts() {
    let (mut temp, capture) = setup();
    let token = insert(&temp.1, "lb_reopen", "debug-node", capture, &|| true)
        .unwrap()
        .unwrap();
    complete(&temp.1, &token, &finish()).unwrap();
    let before = read(&temp.1, &token.id).unwrap();
    let replacement = TestStore::new("learning-debug-replacement");
    let old = std::mem::replace(&mut temp.1, std::sync::Arc::clone(&replacement.1));
    assert_eq!(std::sync::Arc::strong_count(&old), 1);
    drop(old);
    let reopened = Store::open(temp.0.join("data"), temp.0.join("keys/master.key")).unwrap();
    let after = read(&reopened, &token.id).unwrap();
    assert_eq!(
        serde_json::to_value(after).unwrap(),
        serde_json::to_value(before).unwrap()
    );
    drop(reopened);
}

#[test]
fn source_revocation_after_read_snapshot_cannot_return_retained_text() {
    let (temp, capture) = setup();
    let token = insert(
        &temp.1,
        "lb_read_race",
        "debug-node",
        capture.clone(),
        &|| true,
    )
    .unwrap()
    .unwrap();
    let entered = std::sync::Arc::new(std::sync::Barrier::new(2));
    let released = std::sync::Arc::new(std::sync::Barrier::new(2));
    std::thread::scope(|scope| {
        let entered_read = std::sync::Arc::clone(&entered);
        let released_read = std::sync::Arc::clone(&released);
        let reader = scope.spawn(|| {
            AFTER_SNAPSHOT.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    entered_read.wait();
                    released_read.wait();
                }))
            });
            read(&temp.1, &token.id).unwrap()
        });
        entered.wait();
        reject_source(&temp.1, &capture.rows[0].source.source_id()).unwrap();
        released.wait();
        let view = reader.join().unwrap();
        assert_eq!(view.availability, "source_revoked");
        assert!(view.rows.is_empty());
    });
}

#[test]
fn transitive_other_domain_sealed_clear_revokes_before_sql_cleanup() {
    for pending_clear in [false, true] {
        let (temp, mut capture) = setup();
        let domain = Domain::QqGroup {
            local_id: 7,
            binding: "a".repeat(64),
        };
        let origin = Origin::QqGroup {
            local_id: 7,
            binding: "a".repeat(64),
        };
        let mut dependency = capture.rows[0].source.clone();
        dependency.source = Source::Message {
            origin,
            generation: 1,
            message_id: "other-domain-leaf".into(),
            speaker_key: None,
        };
        dependency.audience = Audience::Community {
            domain: domain.clone(),
        };
        dependency.id = dependency.source_id();
        let mut conn = knowledge::open(&temp.1).unwrap();
        let tx = conn.transaction().unwrap();
        write(&tx, Record::Evidence(dependency.clone())).unwrap();
        tx.commit().unwrap();
        capture.supporting.push(Evidence {
            id: "supporting_projection".into(),
            source: Source::Projection {
                reviewed: true,
                sources: vec![dependency.id],
                subject: "testgame".into(),
                category: "game".into(),
                claim: "b".repeat(64),
            },
            audience: Audience::Global,
            public_topic: true,
            observed_at: now(),
            occurred_at: None,
            excerpt: String::new(),
        });
        let token = insert(
            &temp.1,
            "lb_other_domain",
            "debug-node",
            capture.clone(),
            &|| true,
        )
        .unwrap()
        .unwrap();
        assert_eq!(read(&temp.1, &token.id).unwrap().availability, "available");
        let deletion = Deletion {
            id: "ldel_other_domain".into(),
            domain: domain.clone(),
            memory_generation: 1,
            at: now(),
            selection: DeleteSelection::Domain,
            previous_head: None,
        };
        let head = ClearHead {
            domain: domain.clone(),
            memory_generation: 1,
            deletion_id: deletion.id.clone(),
        };
        temp.1.write(memory::MEMORY_RECORD, json!({
            "schema":3,"revision":1,"updated_at":now(),"episodes":[],"salt":"","members":[],"names_limited":false,
            "generation":1,"clear_heads":[head],"cleanup":if pending_clear { vec![deletion] } else { Vec::new() }
        })).unwrap();
        assert_eq!(
            memory::learning::generation(&temp.1, &capture.guard.domain).unwrap(),
            capture.guard.memory_generation
        );
        assert_eq!(read_clear_head(&conn, &domain).unwrap(), None);
        assert_eq!(
            read(&temp.1, &token.id).unwrap().availability,
            "source_revoked"
        );
        assert!(insert(
            &temp.1,
            "lb_late_other_domain",
            "debug-node",
            capture,
            &|| true
        )
        .is_err());
    }
}

#[test]
fn whole_rows_and_oldest_captures_obey_all_storage_caps() {
    let (temp, mut capture) = setup();
    let mut row = capture.rows[0].clone();
    row.row.text = "\u{0001}".repeat(400);
    capture.rows = (0..40)
        .map(|index| {
            let mut next = row.clone();
            next.row.label = format!("m{index}");
            next
        })
        .collect();
    capture.counts.retained = 40;
    let token = insert(&temp.1, "lb_large", "debug-node", capture.clone(), &|| true)
        .unwrap()
        .unwrap();
    let view = read(&temp.1, &token.id).unwrap();
    assert!(view.capture_limited);
    assert_eq!(view.rows.len() + view.omitted_rows, 40);
    assert!(view.rows.iter().all(|held| held.text == row.row.text));
    knowledge::open(&temp.1)
        .unwrap()
        .execute(
            "UPDATE learning_debug SET created_at=0 WHERE id=?1",
            [&token.id],
        )
        .unwrap();
    for index in 0..70 {
        insert(
            &temp.1,
            &format!("lb_cap{index:03}"),
            "debug-node",
            capture.clone(),
            &|| true,
        )
        .unwrap();
    }
    let conn = knowledge::open(&temp.1).unwrap();
    let (count, bytes, largest): (usize, usize, usize) = conn
        .query_row(
            "SELECT COUNT(*),SUM(bytes),MAX(bytes) FROM learning_debug",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert!(count < MAX_CAPTURES);
    assert!(bytes <= MAX_TOTAL_BYTES && largest <= MAX_CAPTURE_BYTES);
    assert_eq!(
        read(&temp.1, &token.id).unwrap().availability,
        "not_recorded"
    );
}

#[test]
fn source_domain_binding_and_retirement_revoke_debug_without_learning_replay() {
    for kind in ["source", "domain", "binding", "retirement", "unreadable"] {
        let (temp, capture) = setup();
        let token = insert(
            &temp.1,
            "lb_revoked",
            "debug-node",
            capture.clone(),
            &|| true,
        )
        .unwrap()
        .unwrap();
        match kind {
            "source" => {
                reject_source(&temp.1, &capture.rows[0].source.source_id()).unwrap();
            }
            "domain" => {
                revoke_domain(&temp.1, &capture.guard.domain, 0).unwrap();
            }
            "binding" => {
                let mut config = temp.1.read("config.json").unwrap().unwrap().value;
                config["bililive"]["room"] = 78.into();
                temp.1.write("config.json", config).unwrap();
            }
            "retirement" => {
                let mut conn = knowledge::open(&temp.1).unwrap();
                let tx = conn.transaction().unwrap();
                activate_in(&tx).unwrap();
                tx.commit().unwrap();
            }
            _ => {
                temp.1
                    .write(
                        crate::danmaku_bot::policy::RECORD,
                        serde_json::from_str::<serde_json::Value>(r#"{"invalid":true}"#).unwrap(),
                    )
                    .unwrap();
            }
        }
        assert_eq!(
            read(&temp.1, &token.id).unwrap().availability,
            "source_revoked",
            "{kind}"
        );
        complete(&temp.1, &token, &finish()).unwrap();
        assert_eq!(
            read(&temp.1, &token.id).unwrap().availability,
            "not_recorded"
        );
        assert!(insert(&temp.1, "lb_late", "debug-node", capture, &|| true).is_err());
    }
}
