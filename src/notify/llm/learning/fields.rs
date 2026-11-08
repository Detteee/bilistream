use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RevertField {
    Text,
    Context,
    Status,
    ValidFrom,
    ExpiresAt,
}

impl RevertField {
    const ALL: [Self; 5] = [
        Self::Text,
        Self::Context,
        Self::Status,
        Self::ValidFrom,
        Self::ExpiresAt,
    ];

    fn matches(self, left: &Value, right: &Value) -> bool {
        match self {
            Self::Text => left.text == right.text,
            Self::Context => left.context == right.context,
            Self::Status => left.status == right.status,
            Self::ValidFrom => left.valid_from == right.valid_from,
            Self::ExpiresAt => left.expires_at == right.expires_at,
        }
    }

    fn restore(self, value: &mut Value, previous: &Value) {
        match self {
            Self::Text => value.text.clone_from(&previous.text),
            Self::Context => value.context.clone_from(&previous.context),
            Self::Status => value.status = previous.status,
            Self::ValidFrom => value.valid_from = previous.valid_from,
            Self::ExpiresAt => value.expires_at = previous.expires_at,
        }
    }
}

fn baseline(change: &Change) -> Option<&Entry> {
    let before = change.before.as_ref()?;
    (matches!(
        change.after.value.kind,
        Kind::Knowledge | Kind::Glossary | Kind::Style
    ) && before.id == change.target_id
        && change.after.id == change.target_id
        && before.value.kind == change.after.value.kind
        && before.value.audience == change.after.value.audience)
        .then_some(before)
}

pub(super) fn preview_fields(
    change: &Change,
    current: Option<&Entry>,
) -> (Vec<RevertField>, Vec<RevertField>) {
    let (Some(before), Some(current)) = (baseline(change), current) else {
        return (Vec::new(), Vec::new());
    };
    if current.id != change.target_id
        || current.value.kind != change.after.value.kind
        || current.value.audience != change.after.value.audience
        || current.value.status == Status::Retracted
    {
        return (Vec::new(), Vec::new());
    }
    RevertField::ALL
        .into_iter()
        .filter(|field| !field.matches(&before.value, &change.after.value))
        .partition(|field| field.matches(&current.value, &change.after.value))
}

fn check_evidence(conn: &Connection, value: &Value, at: u64) -> Result<bool, Error> {
    let mut public_source = false;
    for id in &value.evidence_ids {
        if denied(conn, id, at)? {
            return Err(Error::Revoked);
        }
        let Some(Record::Evidence(evidence)) = load(conn, id)? else {
            return Err(Error::Invalid("evidence_missing"));
        };
        check_source(conn, &evidence, at)?;
        public_source |= matches!(evidence.source, Source::Web { .. });
    }
    Ok(public_source)
}

fn same_support(left: &Value, right: &Value) -> bool {
    left.topic == right.topic
        && left.predicate == right.predicate
        && left.text == right.text
        && left.context == right.context
        && left.evidence_ids == right.evidence_ids
}

pub(crate) fn revert_fields_guarded(
    store: &Store,
    id: &str,
    expected_revision: u64,
    operation_id: &str,
    fields: &[RevertField],
    valid: &dyn Fn() -> bool,
) -> Result<Entry, Error> {
    knowledge::replication::edit_with_guarded(store, valid, |tx| {
        if lifecycle_state_in(tx)?.is_some() {
            return Err(Error::Invalid("operation_epoch_required"));
        }
        revert_fields_in(tx, id, expected_revision, operation_id, fields)
    })
}

pub(super) fn revert_fields_in(
    tx: &Transaction<'_>,
    id: &str,
    expected_revision: u64,
    operation_id: &str,
    fields: &[RevertField],
) -> Result<Entry, Error> {
    if !valid_id(operation_id) {
        return Err(Error::Invalid("operation_id"));
    }
    let selected = fields.iter().copied().collect::<BTreeSet<_>>();
    if selected.is_empty() || selected.len() != fields.len() {
        return Err(Error::Invalid("revert_fields"));
    }
    let selected = selected.into_iter().collect::<Vec<_>>();
    let change_id = format!("lc_{}", hash_json(&(id, operation_id)));
    if let Some(Record::Change(change)) = load(tx, &change_id)? {
        return if change.reverts.as_deref() == Some(id) && change.revert_fields == selected {
            Ok(change.after)
        } else {
            Err(Error::Invalid("operation_replay"))
        };
    }
    let original = read_change(tx, id)?;
    let previous = baseline(&original).ok_or(Error::Invalid("partial_revert_target"))?;
    let before = read_entry(tx, &original.target_id)?.ok_or(Error::NotFound)?;
    if before.revision != expected_revision
        || before.value.kind != original.after.value.kind
        || before.value.audience != original.after.value.audience
    {
        return Err(Error::Conflict(before.revision));
    }
    let at = now();
    if before.value.status == Status::Retracted || denied(tx, id, at)? {
        return Err(Error::Revoked);
    }
    let mut value = before.value.clone();
    for field in &selected {
        if field.matches(&previous.value, &original.after.value) {
            return Err(Error::Invalid("revert_field_unchanged"));
        }
        if !field.matches(&before.value, &original.after.value) {
            return Err(Error::Conflict(before.revision));
        }
        field.restore(&mut value, &previous.value);
    }
    check_evidence(tx, &previous.value, at)?;
    let public_source = check_evidence(tx, &value, at)?;
    if value.status == Status::PublicSource
        && (!public_source
            || !(previous.value.status == Status::PublicSource
                && same_support(&value, &previous.value)
                || before.value.status == Status::PublicSource
                    && same_support(&value, &before.value)))
    {
        value.status = Status::UserConfirmed;
    }
    validate_value(&value)?;
    let after = Entry {
        revision: before
            .revision
            .checked_add(1)
            .ok_or(Error::Capacity("revision"))?,
        change_id: change_id.clone(),
        batch_id: String::new(),
        updated_at: at,
        value,
        ..before.clone()
    };
    validate_entry(&after)?;
    if after.value.status.usable() && !lifecycle::retired_allows(tx, &after)? {
        return Err(Error::Revoked);
    }
    deny(tx, id, at)?;
    save_change(
        tx,
        Change {
            id: change_id,
            target_id: original.target_id,
            batch_id: String::new(),
            at,
            author: Author::Operator,
            before: Some(before),
            after: after.clone(),
            reverts: Some(id.into()),
            revert_fields: selected,
            sequence: 0,
            reviewed_at: None,
        },
    )?;
    Ok(after)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::test_support::TestStore;
    use std::cell::Cell;

    fn evidence(operation_id: &str) -> Evidence {
        Evidence {
            id: "e1".into(),
            source: Source::Administrator {
                principal: "test_operator".into(),
                operation_id: operation_id.into(),
            },
            audience: Audience::Global,
            public_topic: true,
            observed_at: now(),
            occurred_at: None,
            excerpt: "An explicit correction with retained source evidence".into(),
        }
    }

    fn value() -> Value {
        Value {
            kind: Kind::Knowledge,
            topic: "partial_revert".into(),
            predicate: "meaning".into(),
            text: "Original explanation".into(),
            context: "Original context".into(),
            audience: Audience::Global,
            status: Status::Observed,
            evidence_ids: vec!["e1".into()],
            valid_from: Some(10),
            expires_at: Some(50),
        }
    }

    fn create(store: &Store, value: Value, evidence: Evidence) -> Entry {
        update(
            store,
            &value.identity(),
            0,
            value,
            vec![evidence],
            Author::Operator,
            "create",
        )
        .unwrap()
    }

    fn edit(
        store: &Store,
        before: &Entry,
        operation_id: &str,
        change: impl FnOnce(&mut Value),
    ) -> Entry {
        let mut value = before.value.clone();
        change(&mut value);
        let conn = knowledge::open(store).unwrap();
        let evidence = value
            .evidence_ids
            .iter()
            .map(|id| match load(&conn, id).unwrap() {
                Some(Record::Evidence(evidence)) => evidence,
                _ => panic!("test evidence is missing"),
            })
            .collect();
        update(
            store,
            &before.id,
            before.revision,
            value,
            evidence,
            Author::Operator,
            operation_id,
        )
        .unwrap()
    }

    fn changed(store: &Store) -> (Entry, Entry) {
        let before = create(store, value(), evidence("initial_source"));
        let after = edit(store, &before, "changed", |value| {
            value.text = "Updated explanation".into();
            value.context = "Updated context".into();
            value.status = Status::Candidate;
            value.valid_from = Some(20);
            value.expires_at = Some(100);
        });
        (before, after)
    }

    #[test]
    fn selected_fields_preserve_later_edits_and_record_a_new_revision() {
        let fixture = TestStore::new("partial-revert-preserve");
        let store = &fixture.1;
        let (previous, original) = changed(store);
        let current = edit(store, &original, "manual", |value| {
            value.text = "Later manual explanation".into();
        });
        let conn = knowledge::open(store).unwrap();
        let change = read_change(&conn, &original.change_id).unwrap();
        assert_eq!(
            preview_fields(&change, Some(&current)),
            (
                vec![
                    RevertField::Context,
                    RevertField::Status,
                    RevertField::ValidFrom,
                    RevertField::ExpiresAt,
                ],
                vec![RevertField::Text],
            )
        );
        let reverted = revert_fields_guarded(
            store,
            &original.change_id,
            current.revision,
            "selected",
            &[RevertField::ExpiresAt, RevertField::Context],
            &|| true,
        )
        .unwrap();
        let mut expected = current.value.clone();
        expected.context = previous.value.context;
        expected.expires_at = previous.value.expires_at;
        assert_eq!(reverted.value, expected);
        assert_eq!(reverted.revision, current.revision + 1);
        assert_eq!(reverted.created_at, current.created_at);
        assert_eq!(entry(store, &current.id).unwrap(), reverted);
        let reversal = read_change(&conn, &reverted.change_id).unwrap();
        assert_eq!(reversal.author, Author::Operator);
        assert_eq!(
            reversal.reverts.as_deref(),
            Some(original.change_id.as_str())
        );
        assert_eq!(reversal.before, Some(current.clone()));
        assert_eq!(
            reversal.revert_fields,
            vec![RevertField::Context, RevertField::ExpiresAt]
        );
        assert!(denied(&conn, &original.change_id, now()).unwrap());
        assert_eq!(
            revert_fields_guarded(
                store,
                &original.change_id,
                current.revision,
                "selected",
                &[RevertField::Context, RevertField::ExpiresAt],
                &|| true,
            )
            .unwrap(),
            reverted
        );
        assert!(matches!(
            revert_fields_guarded(
                store,
                &original.change_id,
                reverted.revision,
                "selected",
                &[RevertField::Status],
                &|| true,
            ),
            Err(Error::Invalid("operation_replay"))
        ));
        assert!(matches!(
            revert_fields_guarded(
                store,
                &original.change_id,
                reverted.revision,
                "second_operation",
                &[RevertField::Status],
                &|| true,
            ),
            Err(Error::Revoked)
        ));
        assert_eq!(entry(store, &current.id).unwrap(), reverted);
        let later = edit(store, &reverted, "after_reversal", |value| {
            value.text = "Edited after the reversal".into();
        });
        assert_eq!(
            revert_fields_guarded(
                store,
                &original.change_id,
                current.revision,
                "selected",
                &[RevertField::Context, RevertField::ExpiresAt],
                &|| true,
            )
            .unwrap(),
            reverted
        );
        assert_eq!(entry(store, &current.id).unwrap(), later);
    }

    #[test]
    fn conflicts_invalid_selections_and_stale_revision_make_no_change() {
        let fixture = TestStore::new("partial-revert-cas");
        let store = &fixture.1;
        let (_, original) = changed(store);
        let current = edit(store, &original, "manual", |value| {
            value.context = "Later manual context".into();
        });
        let receipt = knowledge::replication::receipt(store).unwrap();
        assert!(matches!(
            revert_fields_guarded(
                store,
                &original.change_id,
                current.revision,
                "mixed",
                &[RevertField::Text, RevertField::Context],
                &|| true,
            ),
            Err(Error::Conflict(revision)) if revision == current.revision
        ));
        for selection in [vec![], vec![RevertField::Text, RevertField::Text]] {
            assert!(matches!(
                revert_fields_guarded(
                    store,
                    &original.change_id,
                    current.revision,
                    "invalid",
                    &selection,
                    &|| true,
                ),
                Err(Error::Invalid("revert_fields"))
            ));
        }
        assert!(matches!(
            revert_fields_guarded(
                store,
                &original.change_id,
                original.revision,
                "stale",
                &[RevertField::Text],
                &|| true,
            ),
            Err(Error::Conflict(revision)) if revision == current.revision
        ));
        assert_eq!(entry(store, &current.id).unwrap(), current);
        assert_eq!(knowledge::replication::receipt(store).unwrap(), receipt);
    }

    #[test]
    fn unchanged_fields_and_invalid_combined_dates_are_rejected() {
        let fixture = TestStore::new("partial-revert-dates");
        let store = &fixture.1;
        let initial = create(store, value(), evidence("date_source"));
        let original = edit(store, &initial, "extend", |value| {
            value.expires_at = Some(100);
        });
        let current = edit(store, &original, "move_start", |value| {
            value.valid_from = Some(80);
        });
        assert!(matches!(
            revert_fields_guarded(
                store,
                &original.change_id,
                current.revision,
                "unchanged",
                &[RevertField::Text],
                &|| true,
            ),
            Err(Error::Invalid("revert_field_unchanged"))
        ));
        assert!(matches!(
            revert_fields_guarded(
                store,
                &original.change_id,
                current.revision,
                "invalid_dates",
                &[RevertField::ExpiresAt],
                &|| true,
            ),
            Err(Error::Invalid("entry"))
        ));
        assert_eq!(entry(store, &current.id).unwrap(), current);
        assert!(!denied(&knowledge::open(store).unwrap(), &original.change_id, now()).unwrap());
    }

    #[test]
    fn authority_loss_rolls_back_entry_audit_and_denial() {
        let fixture = TestStore::new("partial-revert-authority");
        let store = &fixture.1;
        let (_, original) = changed(store);
        let receipt = knowledge::replication::receipt(store).unwrap();
        let checks = Cell::new(0);
        assert!(matches!(
            revert_fields_guarded(
                store,
                &original.change_id,
                original.revision,
                "revoked",
                &[RevertField::Text],
                &|| {
                    checks.set(checks.get() + 1);
                    checks.get() == 1
                },
            ),
            Err(Error::Revoked)
        ));
        assert_eq!(checks.get(), 2);
        assert_eq!(entry(store, &original.id).unwrap(), original);
        assert_eq!(knowledge::replication::receipt(store).unwrap(), receipt);
        revert_fields_guarded(
            store,
            &original.change_id,
            original.revision,
            "revoked",
            &[RevertField::Text],
            &|| true,
        )
        .unwrap();
    }

    fn public_before(store: &Store) -> Entry {
        let mut source = evidence("public_source");
        source.source = Source::Web {
            url: "https://example.org/verified-description".into(),
            query: "public topic".into(),
            provider: "test".into(),
            page: true,
        };
        let mut value = value();
        value.status = Status::PublicSource;
        create(store, value, source)
    }

    #[test]
    fn restoring_public_status_cannot_certify_later_manual_text() {
        let fixture = TestStore::new("partial-revert-public-status");
        let store = &fixture.1;
        let initial = public_before(store);
        let original = edit(store, &initial, "new_claim", |value| {
            value.text = "A revised claim".into();
            value.context = "Revised claim context".into();
            value.status = Status::UserConfirmed;
        });
        let current = edit(store, &original, "later_manual", |value| {
            value.text = "A later unrelated manual claim".into();
        });
        let reverted = revert_fields_guarded(
            store,
            &original.change_id,
            current.revision,
            "restore_status",
            &[RevertField::Status],
            &|| true,
        )
        .unwrap();
        assert_eq!(reverted.value, current.value);
        assert_eq!(reverted.value.status, Status::UserConfirmed);
        assert_eq!(
            revert_fields_guarded(
                store,
                &original.change_id,
                current.revision,
                "restore_status",
                &[RevertField::Status],
                &|| true,
            )
            .unwrap(),
            reverted
        );
        assert!(matches!(
            revert_fields_guarded(
                store,
                &original.change_id,
                current.revision,
                "restore_status",
                &[RevertField::Context],
                &|| true,
            ),
            Err(Error::Invalid("operation_replay"))
        ));
    }

    #[test]
    fn complete_prior_public_text_context_and_evidence_restore_public_status() {
        let fixture = TestStore::new("partial-revert-public-complete");
        let store = &fixture.1;
        let initial = public_before(store);
        let original = edit(store, &initial, "new_claim", |value| {
            value.text = "A revised claim".into();
            value.context = "Revised claim context".into();
            value.status = Status::UserConfirmed;
        });
        let reverted = revert_fields_guarded(
            store,
            &original.change_id,
            original.revision,
            "restore_complete",
            &[RevertField::Text, RevertField::Context, RevertField::Status],
            &|| true,
        )
        .unwrap();
        assert_eq!(reverted.value, initial.value);
    }

    #[test]
    fn restoring_text_without_prior_evidence_keeps_current_sources_and_downgrades() {
        let fixture = TestStore::new("partial-revert-public-evidence");
        let store = &fixture.1;
        let initial = public_before(store);
        let mut next = initial.value.clone();
        next.text = "A revised claim".into();
        next.status = Status::UserConfirmed;
        next.evidence_ids = vec!["e1".into()];
        let original = update(
            store,
            &initial.id,
            initial.revision,
            next,
            vec![evidence("manual_source")],
            Author::Operator,
            "new_claim",
        )
        .unwrap();
        let reverted = revert_fields_guarded(
            store,
            &original.change_id,
            original.revision,
            "restore_with_new_source",
            &[RevertField::Text, RevertField::Status],
            &|| true,
        )
        .unwrap();
        assert_eq!(reverted.value.text, initial.value.text);
        assert_eq!(reverted.value.status, Status::UserConfirmed);
        assert_eq!(reverted.value.evidence_ids, original.value.evidence_ids);
    }

    #[test]
    fn revoked_prior_source_cannot_be_restored_with_new_current_evidence() {
        let fixture = TestStore::new("partial-revert-denied-source");
        let store = &fixture.1;
        let initial = public_before(store);
        let mut next = initial.value.clone();
        next.text = "A manual replacement".into();
        next.status = Status::UserConfirmed;
        next.evidence_ids = vec!["e1".into()];
        let original = update(
            store,
            &initial.id,
            initial.revision,
            next,
            vec![evidence("new_source")],
            Author::Operator,
            "replace",
        )
        .unwrap();
        reject_source(store, &initial.value.evidence_ids[0]).unwrap();
        assert_eq!(entry(store, &original.id).unwrap(), original);
        assert!(matches!(
            revert_fields_guarded(
                store,
                &original.change_id,
                original.revision,
                "restore_revoked_source",
                &[RevertField::Text],
                &|| true,
            ),
            Err(Error::Revoked)
        ));
        assert_eq!(entry(store, &original.id).unwrap(), original);
    }

    #[test]
    fn changed_knowledge_source_revision_blocks_partial_revert() {
        let fixture = TestStore::new("partial-revert-source-revision");
        let store = &fixture.1;
        let mut source_value = value();
        source_value.topic = "supporting_source".into();
        source_value.expires_at = None;
        let source = create(store, source_value, evidence("basis"));
        let mut derived_evidence = evidence("derived");
        derived_evidence.source = Source::Knowledge {
            entry_id: source.id.clone(),
            revision: source.revision,
        };
        let initial = create(store, value(), derived_evidence);
        let original = edit(store, &initial, "change", |value| {
            value.text = "Changed dependent explanation".into();
        });
        edit(store, &source, "revise_source", |value| {
            value.text = "The supporting source was revised".into();
        });
        assert!(matches!(
            revert_fields_guarded(
                store,
                &original.change_id,
                original.revision,
                "restore_stale_source",
                &[RevertField::Text],
                &|| true,
            ),
            Err(Error::Revoked)
        ));
        assert_eq!(entry(store, &original.id).unwrap(), original);
    }

    #[test]
    fn partial_reversal_denies_the_original_frozen_candidate() {
        let fixture = TestStore::new("partial-revert-frozen-candidate");
        let store = &fixture.1;
        let initial = create(store, value(), evidence("initial_source"));
        let mut learned = initial.value.clone();
        learned.text = "Learned explanation".into();
        learned.context = "Learned context".into();
        learned.evidence_ids = vec!["e1".into()];
        let frozen = freeze(
            store,
            BatchDraft {
                usage_batch_id: None,
                id: "lb_partial_replay".into(),
                captured_at: now(),
                guard: Guard {
                    domain: Domain::BiliRoom { room_id: 1 },
                    deletion_generation: 0,
                    memory_generation: 0,
                    source: Origin::BiliRoom {
                        room_id: 1,
                        binding: "test_room".into(),
                    },
                    link_generation: 0,
                    permission_generation: "test_permission".into(),
                    retirement_epoch: 0,
                },
                cursor: 20,
                evidence: vec![evidence("learning_source")],
                candidates: vec![Candidate {
                    target_id: Some(initial.id.clone()),
                    expected_revision: initial.revision,
                    before: Some(initial.clone()),
                    value: learned,
                }],
                usage: Usage::default(),
            },
        )
        .unwrap();
        let committed = commit(store, &frozen.draft.id, &frozen.draft.guard).unwrap();
        assert!(matches!(committed.results[0], StepResult::Applied { .. }));
        let original = entry(store, &initial.id).unwrap();
        let current = edit(store, &original, "manual", |value| {
            value.text = "Later manual explanation".into();
        });
        let reverted = revert_fields_guarded(
            store,
            &original.change_id,
            current.revision,
            "partial_reversal",
            &[RevertField::Context],
            &|| true,
        )
        .unwrap();
        let result =
            knowledge::replication::edit_with(store, |tx| apply_candidate(tx, &frozen, 0, now()))
                .unwrap();
        assert_eq!(
            result,
            StepResult::Rejected {
                reason: "change_reverted".into(),
            }
        );
        assert_eq!(entry(store, &initial.id).unwrap(), reverted);
        assert_eq!(reverted.value.text, current.value.text);
        assert_eq!(reverted.value.context, initial.value.context);
    }

    #[test]
    fn glossary_and_style_fields_revert_but_retracted_targets_stay_retracted() {
        let fixture = TestStore::new("partial-revert-kinds");
        let store = &fixture.1;
        for kind in [Kind::Glossary, Kind::Style] {
            let mut value = value();
            value.kind = kind;
            let initial = create(store, value, evidence(&format!("supported_{kind:?}")));
            let original = edit(store, &initial, "change", |value| {
                value.text = "New expression".into();
            });
            let reverted = revert_fields_guarded(
                store,
                &original.change_id,
                original.revision,
                "revert_expression",
                &[RevertField::Text],
                &|| true,
            )
            .unwrap();
            assert_eq!(reverted.value, initial.value);
            let replacement = edit(store, &reverted, "replacement", |value| {
                value.text = "Replacement expression".into();
            });
            let retracted = edit(store, &replacement, "retract", |value| {
                value.status = Status::Retracted;
            });
            assert!(matches!(
                revert_fields_guarded(
                    store,
                    &replacement.change_id,
                    retracted.revision,
                    "cannot_revive",
                    &[RevertField::Text],
                    &|| true,
                ),
                Err(Error::Revoked)
            ));
            assert_eq!(entry(store, &initial.id).unwrap(), retracted);
        }
    }

    #[test]
    fn creation_specialized_targets_scope_changes_and_deleted_targets_are_refused() {
        let fixture = TestStore::new("partial-revert-targets");
        let store = &fixture.1;
        let (initial, original) = changed(store);
        assert!(matches!(
            revert_fields_guarded(
                store,
                &initial.change_id,
                original.revision,
                "creation",
                &[RevertField::Text],
                &|| true,
            ),
            Err(Error::Invalid("partial_revert_target"))
        ));
        let conn = knowledge::open(store).unwrap();
        let change = read_change(&conn, &original.change_id).unwrap();
        for kind in [
            Kind::Episode,
            Kind::MemberNote,
            Kind::CharacterAssociation,
            Kind::AdminRule,
        ] {
            let mut specialized = change.clone();
            specialized.after.value.kind = kind;
            specialized.before.as_mut().unwrap().value.kind = kind;
            let mut current = original.clone();
            current.value.kind = kind;
            assert_eq!(
                preview_fields(&specialized, Some(&current)),
                (Vec::new(), Vec::new())
            );
        }
        let mut moved = original.value.clone();
        moved.audience = Audience::Conversation {
                origin: Origin::Direct {
                    binding: "new_scope".into(),
                },
            };
        let mut current = original.clone();
        current.value = moved.clone();
        assert_eq!(
            preview_fields(&change, Some(&current)),
            (Vec::new(), Vec::new())
        );
        assert!(matches!(
            update(
                store,
                &original.id,
                original.revision,
                moved,
                entry_detail(store, &original.id).unwrap().evidence,
                Author::Operator,
                "restrict_audience",
            ),
            Err(Error::Invalid("target_kind_changed"))
        ));
        assert_eq!(entry(store, &original.id).unwrap(), original);
        knowledge::replication::edit_with(store, |tx| remove(tx, &original.id)).unwrap();
        assert!(matches!(
            revert_fields_guarded(
                store,
                &original.change_id,
                current.revision,
                "deleted",
                &[RevertField::Text],
                &|| true,
            ),
            Err(Error::NotFound)
        ));
        assert!(matches!(entry(store, &original.id), Err(Error::NotFound)));
    }
}
