use super::*;
use crate::notify::test_support::TestStore;
use commands::Decision;

fn fixture(tag: &str) -> TestStore {
    TestStore::new(tag)
}
fn operation(id: &str) -> operations::OperationKey {
    operations::OperationKey {
        epoch: 1,
        id: id.into(),
    }
}
fn fact(statement: &str) -> Content {
    Content::Fact {
        subject: "比赛".into(),
        statement: statement.into(),
        qualifiers: vec!["观众讨论认为".into()],
        retrieval_phrases: vec!["比赛安排".into()],
    }
}
fn proposal(statement: &str) -> Proposal {
    Proposal {
        content: fact(statement),
        audience: Audience::Global,
        evidence: vec![Evidence {
            source: Source::Web {
                url: "https://example.com/source".into(),
                provider: "fixture".into(),
            },
            audience: Audience::Global,
            observed_at: 1,
            excerpt: statement.into(),
            context: None,
        }],
        replaces: None,
        expires_at: None,
    }
}
fn relay_proposal(store: &Store) -> Proposal {
    use crate::notify::relay_context::{RelayContext, RelaySource};

    let mut config = crate::test_support::config("ny", 1);
    config.cluster.enabled = false;
    let mut config = serde_json::to_value(config).unwrap();
    config["bililive"]["room"] = serde_json::json!(370627);
    store.write("config.json", config).unwrap();
    let domain = Domain::BiliRoom { room_id: 370627 };
    let audience = Audience::Community {
        domain: domain.clone(),
    };
    let at = crate::storage::now();
    Proposal {
        content: Content::Fact {
            subject: "LTK正赛".into(),
            statement: "正赛安排在周末".into(),
            qualifiers: vec!["观众提供的安排".into()],
            retrieval_phrases: vec![],
        },
        audience: audience.clone(),
        evidence: vec![Evidence {
            source: Source::Message {
                domain,
                origin: super::super::memory_binding::origin_for_scope(
                    store,
                    super::super::memory::Scope::Bilibili(370627),
                )
                .unwrap(),
                generation: 0,
                link_generation: 0,
                message_id: "ltk_schedule".into(),
                reply_to: None,
            },
            audience,
            observed_at: at,
            excerpt: "正赛安排在周末".into(),
            context: Some(RelayContext {
                room_id: 370627,
                source: RelaySource {
                    node_id: "ny".into(),
                    platform: "YT".into(),
                    channel_id: "ltk_channel".into(),
                    stream_id: Some("ltk_session".into()),
                },
                title: "LTK练习赛".into(),
                observed_at: at,
            }),
        }],
        replaces: None,
        expires_at: None,
    }
}
fn pending(store: &Store, proposal: &Proposal) -> Item {
    knowledge::replication::edit_with_guarded(store, &|| true, |tx| {
        propose_in(tx, proposal, crate::storage::now())
    })
    .unwrap()
    .unwrap()
}
fn decide(
    store: &Store,
    item: &Item,
    action: Decision,
    id: &str,
) -> Result<operations::OperationReceipt, Error> {
    command(
        store,
        &Command {
            operation: operation(id),
            id: item.id.clone(),
            expected_revision: item.revision,
            action,
            content: None,
        },
        &|| true,
    )
}

#[test]
fn pending_items_require_review_and_rejected_sources_cannot_replay() {
    let fixture = fixture("learned-review");
    let item = pending(&fixture.1, &proposal("安排尚未公开"));
    assert!(candidate_rows(
        &fixture.1,
        &Audience::Global,
        "比赛",
        &["比赛".into()],
        &[Kind::Fact],
        32
    )
    .unwrap()
    .is_empty());
    decide(&fixture.1, &item, Decision::Reject, "reject").unwrap();
    assert!(
        knowledge::replication::edit_with_guarded(&fixture.1, &|| true, |tx| propose_in(
            tx,
            &proposal("安排尚未公开"),
            crate::storage::now()
        ))
        .unwrap()
        .is_none()
    );
    let item = pending(&fixture.1, &proposal("新安排需要核实"));
    let receipt = decide(&fixture.1, &item, Decision::Accept, "accept").unwrap();
    let current = item_for_receipt(&fixture.1, &receipt).unwrap().unwrap();
    assert_eq!(current.state, State::Enabled);
    assert_eq!(
        candidate_rows(
            &fixture.1,
            &Audience::Global,
            "比赛",
            &["比赛".into()],
            &[Kind::Fact],
            32
        )
        .unwrap()
        .len(),
        1
    );
    assert_eq!(
        decide(&fixture.1, &item, Decision::Accept, "accept").unwrap(),
        receipt
    );
}

#[test]
fn replacement_requires_exact_target_revision_and_keeps_prior_evidence() {
    let fixture = fixture("learned-replacement");
    let created = create(
        &fixture.1,
        &Create {
            operation: operation("create"),
            content: fact("旧安排"),
            audience: Audience::Global,
        },
        &|| true,
    )
    .unwrap();
    let old = item_for_receipt(&fixture.1, &created).unwrap().unwrap();
    let mut correction = proposal("新安排");
    correction.replaces = Some(Target {
        id: old.id.clone(),
        revision: old.revision,
    });
    let candidate = pending(&fixture.1, &correction);
    let receipt = decide(&fixture.1, &candidate, Decision::Accept, "replace").unwrap();
    let current = item_for_receipt(&fixture.1, &receipt).unwrap().unwrap();
    assert_eq!(current.id, old.id);
    assert_eq!(current.prior[0].content, old.content);
    assert_eq!(current.revision, old.revision + 1);
    assert!(
        storage::item_in(&knowledge::open(&fixture.1).unwrap(), &candidate.id)
            .unwrap()
            .is_none()
    );
    correction.content = fact("过时的并发改动");
    let stale = pending(&fixture.1, &correction);
    assert!(matches!(
        decide(&fixture.1, &stale, Decision::Accept, "stale"),
        Err(Error::Conflict(_))
    ));
    assert_eq!(
        storage::item_in(&knowledge::open(&fixture.1).unwrap(), &old.id)
            .unwrap()
            .unwrap(),
        current
    );
}

#[test]
fn malformed_proposal_does_not_commit_or_erase_another_supported_item() {
    let fixture = fixture("learned-per-item");
    let conn = &mut knowledge::open(&fixture.1).unwrap();
    let tx = conn.transaction().unwrap();
    let first = propose_in(&tx, &proposal("有来源"), crate::storage::now())
        .unwrap()
        .unwrap();
    let mut bad = proposal("无来源");
    bad.evidence.clear();
    assert!(propose_in(&tx, &bad, crate::storage::now()).is_err());
    tx.commit().unwrap();
    assert!(storage::item_in(conn, &first.id).unwrap().is_some());
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM learned_items", [], |row| row
            .get::<_, usize>(0))
            .unwrap(),
        1
    );
}

#[test]
fn relay_background_requires_matching_human_room_and_observation_time() {
    let fixture = fixture("learned-relay-evidence");
    let valid = relay_proposal(&fixture.1);
    let at = crate::storage::now();
    validate_proposal(&valid, at).unwrap();

    let mut variants = Vec::new();
    let mut wrong_room = valid.clone();
    wrong_room.evidence[0].context.as_mut().unwrap().room_id += 1;
    variants.push(wrong_room);
    let mut future = valid.clone();
    future.evidence[0].context.as_mut().unwrap().observed_at += 1;
    variants.push(future);
    let mut stale = valid.clone();
    stale.evidence[0].context.as_mut().unwrap().observed_at -= 31;
    variants.push(stale);
    let mut web = proposal("网页声称的安排");
    web.evidence[0].observed_at = valid.evidence[0].observed_at;
    web.evidence[0].context = valid.evidence[0].context.clone();
    variants.push(web);
    let mut operator = valid.clone();
    operator.evidence[0].source = Source::Operator {
        principal: "operator".into(),
        operation_id: "manual".into(),
    };
    variants.push(operator);
    let mut group = valid.clone();
    let binding = operations::hash_json(&"group");
    let domain = Domain::QqGroup {
        local_id: 1,
        binding: binding.clone(),
    };
    let audience = Audience::Community {
        domain: domain.clone(),
    };
    group.audience = audience.clone();
    group.evidence[0].audience = audience;
    group.evidence[0].source = Source::Message {
        domain,
        origin: Origin::QqGroup {
            local_id: 1,
            binding,
        },
        generation: 0,
        link_generation: 0,
        message_id: "group_message".into(),
        reply_to: None,
    };
    variants.push(group);
    for invalid in variants {
        assert!(matches!(
            validate_proposal(&invalid, at),
            Err(Error::Invalid("learned_evidence_context"))
        ));
    }
}

#[test]
fn relay_background_survives_storage_and_review_history_without_backfill() {
    let fixture = fixture("learned-relay-history");
    let proposal = relay_proposal(&fixture.1);
    let original = pending(&fixture.1, &proposal);
    let stored = storage::item_in(&knowledge::open(&fixture.1).unwrap(), &original.id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.evidence, proposal.evidence);
    assert!(sources_current(&fixture.1, &stored));
    let receipt = command(
        &fixture.1,
        &Command {
            operation: operation("edit_relay_fact"),
            id: original.id.clone(),
            expected_revision: original.revision,
            action: Decision::Edit,
            content: Some(serde_json::json!({
                "subject":"LTK正赛",
                "statement":"周日举行，时间以官方公告为准",
                "qualifiers":[],
                "retrieval_phrases":[]
            })),
        },
        &|| true,
    )
    .unwrap();
    let current = item_for_receipt(&fixture.1, &receipt).unwrap().unwrap();
    assert_eq!(current.prior[0].evidence, original.evidence);
    assert!(current.evidence[0].context.is_none());

    let mut invalid_history = current.clone();
    invalid_history.prior[0].evidence[0]
        .context
        .as_mut()
        .unwrap()
        .room_id += 1;
    assert!(matches!(
        validate(&invalid_history),
        Err(Error::Invalid("learned_evidence_context"))
    ));

    let mut retained = serde_json::to_value(&original.evidence[0]).unwrap();
    retained.as_object_mut().unwrap().remove("context");
    let retained: Evidence = serde_json::from_value(retained).unwrap();
    assert!(retained.context.is_none());
    assert!(serde_json::to_value(retained)
        .unwrap()
        .get("context")
        .is_none());
}

#[test]
fn replica_same_revision_cannot_rewrite_historical_relay_background() {
    let fixture = fixture("learned-relay-replica");
    let proposal = relay_proposal(&fixture.1);
    let original = pending(&fixture.1, &proposal);
    let key = format!("learned_{}", original.id);
    let mut conn = knowledge::open(&fixture.1).unwrap();
    let raw: String = conn
        .query_row(
            "SELECT meta_json FROM learned_items WHERE id=?1",
            [&key],
            |row| row.get(0),
        )
        .unwrap();
    let meta: knowledge::DocMeta = serde_json::from_str(&raw).unwrap();
    let mut variants = Vec::new();
    let mut renamed = original.clone();
    renamed.evidence[0].context.as_mut().unwrap().title = "另一赛事".into();
    variants.push(renamed);
    let mut switched = original.clone();
    switched.evidence[0]
        .context
        .as_mut()
        .unwrap()
        .source
        .stream_id = Some("other_session".into());
    variants.push(switched);
    let mut retimed = original.clone();
    retimed.evidence[0].context.as_mut().unwrap().observed_at -= 1;
    variants.push(retimed);
    let mut removed = original.clone();
    removed.evidence[0].context = None;
    variants.push(removed);
    for item in variants {
        validate(&item).unwrap();
        let (meta, body, digest) = replica_body(
            meta.clone(),
            serde_json::json!({"record":"item","value":item}),
        );
        let tx = conn.transaction().unwrap();
        assert!(matches!(
            storage::restore_in(&tx, &meta, &body, &digest),
            Err(Error::Invalid("learned_downgrade"))
        ));
        assert_eq!(
            storage::item_in(&tx, &original.id).unwrap().unwrap(),
            original
        );
        tx.rollback().unwrap();
    }
}

#[test]
fn expression_requires_an_actual_reply_link_and_private_evidence_cannot_become_global() {
    let fixture = fixture("learned-evidence");
    let domain = Domain::BiliRoom { room_id: 7 };
    let origin = Origin::BiliRoom {
        room_id: 7,
        binding: "source".into(),
    };
    let audience = Audience::Community {
        domain: domain.clone(),
    };
    let source = |id: &str, parent: Option<&str>, text: &str| Evidence {
        source: Source::Message {
            domain: domain.clone(),
            origin: origin.clone(),
            generation: 0,
            link_generation: 0,
            message_id: id.into(),
            reply_to: parent.map(str::to_owned),
        },
        audience: audience.clone(),
        observed_at: 1,
        excerpt: text.into(),
        context: None,
    };
    let mut p = Proposal {
        content: Content::Expression {
            cue: "今天好冷".into(),
            reply: "记得添衣服".into(),
            scene: "朋友谈天气".into(),
        },
        audience: audience.clone(),
        evidence: vec![
            source("one", None, "今天好冷"),
            source("two", None, "记得添衣服"),
        ],
        replaces: None,
        expires_at: None,
    };
    let mut conn = knowledge::open(&fixture.1).unwrap();
    let tx = conn.transaction().unwrap();
    assert!(propose_in(&tx, &p, 2).is_err());
    p.evidence[1] = source("two", Some("one"), "记得添衣服");
    assert!(propose_in(&tx, &p, 2).unwrap().is_some());
    p.audience = Audience::Global;
    assert!(propose_in(&tx, &p, 2).is_err());
}

#[test]
fn only_selected_revision_and_direct_sources_revoke_use() {
    let fixture = fixture("learned-reference");
    let receipt = create(
        &fixture.1,
        &Create {
            operation: operation("first"),
            content: fact("第一条"),
            audience: Audience::Global,
        },
        &|| true,
    )
    .unwrap();
    let item = item_for_receipt(&fixture.1, &receipt).unwrap().unwrap();
    let held = ItemUse {
        id: item.id.clone(),
        revision: item.revision,
        evidence_refs: item.evidence.clone(),
    };
    create(
        &fixture.1,
        &Create {
            operation: operation("other"),
            content: fact("另一条"),
            audience: Audience::Global,
        },
        &|| true,
    )
    .unwrap();
    assert!(references_current(
        &fixture.1,
        std::slice::from_ref(&held),
        &Audience::Global,
        crate::storage::now()
    ));
    decide(&fixture.1, &item, Decision::MarkSeen, "seen").unwrap();
    assert!(references_current(
        &fixture.1,
        std::slice::from_ref(&held),
        &Audience::Global,
        crate::storage::now()
    ));
    decide(&fixture.1, &item, Decision::Disable, "disable").unwrap();
    assert!(!references_current(
        &fixture.1,
        &[held],
        &Audience::Global,
        crate::storage::now()
    ));
}

#[test]
fn changed_source_link_does_not_resurrect_an_accepted_item() {
    let fixture = fixture("learned-source-link");
    let mut config = crate::test_support::config("local", 1);
    config.cluster.enabled = false;
    let mut config = serde_json::to_value(config).unwrap();
    config["bililive"]["room"] = serde_json::json!(7);
    fixture.1.write("config.json", config).unwrap();
    let origin = super::super::memory_binding::origin_for_scope(
        &fixture.1,
        super::super::memory::Scope::Bilibili(7),
    )
    .unwrap();
    let domain = Domain::BiliRoom { room_id: 7 };
    let audience = Audience::Community {
        domain: domain.clone(),
    };
    let item = pending(
        &fixture.1,
        &Proposal {
            content: fact("范围内来源"),
            audience: audience.clone(),
            evidence: vec![Evidence {
                source: Source::Message {
                    domain,
                    origin,
                    generation: 0,
                    link_generation: 0,
                    message_id: "platform:7:message/1".into(),
                    reply_to: None,
                },
                audience: audience.clone(),
                observed_at: 1,
                excerpt: "范围内来源".into(),
                context: None,
            }],
            replaces: None,
            expires_at: None,
        },
    );
    decide(&fixture.1, &item, Decision::Accept, "source-accept").unwrap();
    assert_eq!(
        candidate_rows(
            &fixture.1,
            &audience,
            "比赛",
            &["比赛".into()],
            &[Kind::Fact],
            32
        )
        .unwrap()
        .len(),
        1
    );
    let policy = crate::danmaku_bot::policy::Record {
        memory_link_generation: 2,
        ..Default::default()
    };
    fixture
        .1
        .write(
            crate::danmaku_bot::policy::RECORD,
            serde_json::to_value(policy).unwrap(),
        )
        .unwrap();
    assert!(candidate_rows(
        &fixture.1,
        &audience,
        "比赛",
        &["比赛".into()],
        &[Kind::Fact],
        32
    )
    .unwrap()
    .is_empty());
}

fn replica_body(
    mut meta: knowledge::DocMeta,
    record: serde_json::Value,
) -> (knowledge::DocMeta, String, String) {
    let value = &record["value"];
    meta.revision = value["revision"].as_u64().unwrap();
    let at = if record["record"] == "denied" {
        value["at"].as_u64().unwrap()
    } else {
        value["updated_at"].as_u64().unwrap()
    };
    meta.created_at = at;
    meta.updated_at = at;
    let body = record.to_string();
    meta.bytes = body.len() as u64;
    let digest =
        knowledge::replication::document_digest(&serde_json::to_string(&meta).unwrap(), &body);
    (meta, body, digest)
}

#[test]
fn replica_same_revision_rejects_changed_qualifications_but_preserves_seen_updates() {
    let fixture = fixture("learned-replica-qualifications");
    let target = pending(&fixture.1, &proposal("原安排"));
    let other = pending(&fixture.1, &proposal("另一安排"));
    let mut correction = proposal("替换原安排");
    correction.replaces = Some(Target {
        id: target.id.clone(),
        revision: target.revision,
    });
    correction.expires_at = Some(crate::storage::now() + 3600);
    let original = pending(&fixture.1, &correction);
    let key = format!("learned_{}", original.id);
    let mut conn = knowledge::open(&fixture.1).unwrap();
    let (raw, original_body): (String, String) = conn
        .query_row(
            "SELECT meta_json,body FROM learned_items WHERE id=?1",
            [&key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let meta: knowledge::DocMeta = serde_json::from_str(&raw).unwrap();
    let mut variants = Vec::new();
    let mut changed = original.clone();
    changed.expires_at = None;
    variants.push(("expiry removed", changed));
    let mut changed = original.clone();
    changed.replaces = Some(Target {
        id: other.id,
        revision: other.revision,
    });
    variants.push(("replacement retargeted", changed));
    let mut changed = original.clone();
    changed.prior.push(PriorRevision {
        revision: target.revision,
        content: target.content,
        evidence: target.evidence,
        updated_at: target.updated_at,
    });
    variants.push(("prior provenance rewritten", changed));
    let mut changed = original.clone();
    changed.created_at -= 1;
    variants.push(("creation time rewritten", changed));
    let mut changed = original.clone();
    changed.updated_at += 1;
    variants.push(("update time rewritten", changed));
    let mut changed = original.clone();
    changed.state = State::Enabled;
    variants.push(("use state changed", changed));
    for (label, item) in variants {
        validate(&item).unwrap();
        let (meta, body, digest) = replica_body(
            meta.clone(),
            serde_json::json!({"record":"item","value":item}),
        );
        let tx = conn.transaction().unwrap();
        assert!(
            matches!(
                storage::restore_in(&tx, &meta, &body, &digest),
                Err(Error::Invalid("learned_downgrade"))
            ),
            "{label}"
        );
        assert_eq!(
            tx.query_row(
                "SELECT body FROM learned_items WHERE id=?1",
                [&key],
                |row| { row.get::<_, String>(0) }
            )
            .unwrap(),
            original_body,
            "{label}"
        );
        tx.rollback().unwrap();
    }

    // Exercise the legitimate command, then replay its replica body over the
    // original content revision. Reading an item must not need a new CAS.
    decide(&fixture.1, &original, Decision::MarkSeen, "replica_seen").unwrap();
    let seen = storage::item_in(&conn, &original.id).unwrap().unwrap();
    assert_eq!(seen.revision, original.revision);
    assert!(seen.seen_at.is_some());
    let tx = conn.transaction().unwrap();
    storage::write_in(&tx, &original).unwrap();
    let (meta, body, digest) =
        replica_body(meta, serde_json::json!({"record":"item","value":seen}));
    storage::restore_in(&tx, &meta, &body, &digest).unwrap();
    assert_eq!(storage::item_in(&tx, &original.id).unwrap().unwrap(), seen);
    tx.rollback().unwrap();
}

#[test]
fn replica_denials_refuse_rollback_and_same_revision_rewrites_without_reviving_items() {
    let fixture = fixture("learned-replica-denial");
    let item = pending(&fixture.1, &proposal("待确认安排"));
    decide(&fixture.1, &item, Decision::Reject, "replica_reject").unwrap();
    let key = format!("learned_{}", item.id);
    let mut conn = knowledge::open(&fixture.1).unwrap();
    let (raw, original_body): (String, String) = conn
        .query_row(
            "SELECT meta_json,body FROM learned_denials WHERE id=?1",
            [&key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let meta: knowledge::DocMeta = serde_json::from_str(&raw).unwrap();
    let record: serde_json::Value = serde_json::from_str(&original_body).unwrap();
    let revision = record["value"]["revision"].as_u64().unwrap();
    let at = record["value"]["at"].as_u64().unwrap();
    for (next_revision, next_at) in [
        (revision - 1, at),
        (revision, at - 1),
        (revision, at + 1),
        (revision + 1, at - 1),
    ] {
        let mut altered = record.clone();
        altered["value"]["revision"] = next_revision.into();
        altered["value"]["at"] = next_at.into();
        let (meta, body, digest) = replica_body(meta.clone(), altered);
        let tx = conn.transaction().unwrap();
        assert!(matches!(
            storage::restore_in(&tx, &meta, &body, &digest),
            Err(Error::Invalid("learned_downgrade"))
        ));
        assert_eq!(
            tx.query_row(
                "SELECT body FROM learned_denials WHERE id=?1",
                [&key],
                |row| { row.get::<_, String>(0) }
            )
            .unwrap(),
            original_body
        );
        assert!(storage::item_in(&tx, &item.id).unwrap().is_none());
        tx.rollback().unwrap();
    }
    let tx = conn.transaction().unwrap();
    let (meta, body, digest) = replica_body(meta.clone(), record.clone());
    storage::restore_in(&tx, &meta, &body, &digest).unwrap();
    let mut advanced = record;
    advanced["value"]["revision"] = (revision + 1).into();
    advanced["value"]["at"] = (at + 1).into();
    let (meta, body, digest) = replica_body(meta, advanced);
    storage::restore_in(&tx, &meta, &body, &digest).unwrap();
    let (meta, body, digest) =
        replica_body(meta, serde_json::json!({"record":"item","value":item}));
    assert!(matches!(
        storage::restore_in(&tx, &meta, &body, &digest),
        Err(Error::Revoked)
    ));
    assert!(storage::item_in(&tx, &item.id).unwrap().is_none());
    tx.rollback().unwrap();
}

#[test]
fn expired_or_revoked_first_page_cannot_hide_a_later_usable_reference() {
    for revoked in [false, true] {
        let fixture = fixture(if revoked {
            "learned-page-revoked"
        } else {
            "learned-page-expired"
        });
        let mut config = crate::test_support::config("local", 1);
        config.cluster.enabled = false;
        let mut config = serde_json::to_value(config).unwrap();
        config["bililive"]["room"] = serde_json::json!(7);
        fixture.1.write("config.json", config).unwrap();
        let domain = Domain::BiliRoom { room_id: 7 };
        let audience = Audience::Community {
            domain: domain.clone(),
        };
        let at = crate::storage::now();
        let current = Item {
            id: "li_zz_current".into(),
            revision: 1,
            content: fact("当前有效的比赛安排"),
            audience: audience.clone(),
            state: State::Enabled,
            seen_at: Some(at - 60),
            created_at: at - 60,
            updated_at: at - 60,
            expires_at: None,
            evidence: vec![Evidence {
                source: Source::Operator {
                    principal: "operator".into(),
                    operation_id: "current_reference".into(),
                },
                audience: audience.clone(),
                observed_at: at - 60,
                excerpt: "当前有效的比赛安排".into(),
                context: None,
            }],
            replaces: None,
            prior: vec![],
        };
        assert!(sources_current(&fixture.1, &current));
        knowledge::replication::edit_with_guarded(&fixture.1, &|| true, |tx| {
            for index in 0..32 {
                let mut unavailable = current.clone();
                unavailable.id = format!("li_stale_{index:02}");
                unavailable.content = fact("已不可用的比赛安排");
                if revoked {
                    unavailable.evidence[0].source = Source::Message {
                        domain: domain.clone(),
                        origin: Origin::BiliRoom {
                            room_id: 7,
                            binding: "retired_source".into(),
                        },
                        generation: 0,
                        link_generation: 0,
                        message_id: format!("prior_message_{index}"),
                        reply_to: None,
                    };
                    assert!(!sources_current(&fixture.1, &unavailable));
                } else {
                    unavailable.expires_at = Some(at - 1);
                }
                storage::write_in(tx, &unavailable)?;
            }
            storage::write_in(tx, &current)
        })
        .unwrap();
        for limit in [1, 32] {
            let rows = candidate_rows(
                &fixture.1,
                &audience,
                "比赛",
                &["比赛".into()],
                &[Kind::Fact],
                limit,
            )
            .unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].id, current.id);
        }
        let selected = knowledge::SourcePlan::default()
            .with_community(Some(&domain))
            .reply_measured(&fixture.1, "比赛", None, Vec::new());
        assert_eq!(selected.lines.len(), 1);
        assert!(selected.lines[0].contains("当前有效的比赛安排"));
        assert_eq!(selected.learned_uses.len(), 1);
        assert_eq!(selected.learned_uses[0].1.id, current.id);
    }
}

#[test]
fn false_substrings_do_not_consume_the_learned_candidate_limit() {
    let fixture = fixture("learned-substring-prefix");
    let at = crate::storage::now();
    let current = Item {
        id: "li_zz_salute".into(),
        revision: 1,
        content: Content::Term {
            term: "o7".into(),
            aliases: Vec::new(),
            meaning: "A salute.".into(),
            context: "A brief greeting.".into(),
        },
        audience: Audience::Global,
        state: State::Enabled,
        seen_at: Some(at),
        created_at: at,
        updated_at: at,
        expires_at: None,
        evidence: vec![Evidence {
            source: Source::Operator {
                principal: "operator".into(),
                operation_id: "salute_reference".into(),
            },
            audience: Audience::Global,
            observed_at: at,
            excerpt: "o7 is a salute.".into(),
            context: None,
        }],
        replaces: None,
        prior: Vec::new(),
    };
    knowledge::replication::edit_with_guarded(&fixture.1, &|| true, |tx| {
        for index in 0..32 {
            let mut other = current.clone();
            other.id = format!("li_prefix_{index:02}");
            other.content = Content::Term {
                term: format!("fo7suffix{index}"),
                aliases: Vec::new(),
                meaning: "An unrelated token.".into(),
                context: "Test-only boundary control.".into(),
            };
            storage::write_in(tx, &other)?;
        }
        storage::write_in(tx, &current)
    })
    .unwrap();
    for limit in [1, 32] {
        let rows = candidate_rows(
            &fixture.1,
            &Audience::Global,
            "o7",
            &["o7".into()],
            &[Kind::Term],
            limit,
        )
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, current.id);
    }
    let selected =
        knowledge::SourcePlan::default().reply_measured(&fixture.1, "o7", None, Vec::new());
    assert_eq!(selected.learned_uses.len(), 1);
    assert_eq!(selected.learned_uses[0].1.id, current.id);
    assert!(selected.lines[0].contains("A salute."));
    assert!(references_current(
        &fixture.1,
        &[selected.learned_uses[0].1.clone()],
        &Audience::Global,
        at
    ));
    assert!(candidate_rows(
        &fixture.1,
        &Audience::Global,
        "o7suffix",
        &["o7suffix".into()],
        &[Kind::Term],
        32
    )
    .unwrap()
    .is_empty());
}
