use super::*;
use crate::cluster::membership::{Manifest, Membership, SetupRequest, MANIFEST_RECORD};
use crate::cluster::peer_auth::random_id;
use crate::notify::test_support::TestStore;
use serde_json::json;

pub(crate) struct Fixture {
    pub source: TestStore,
    pub follower: TestStore,
    work: Option<activity::Activity>,
}

impl Fixture {
    pub(crate) async fn new(endpoints: [&str; 2], hold_work: bool) -> Self {
        let source = TestStore::new("transition-source");
        let follower = TestStore::new("transition-follower");
        let work = hold_work.then(|| activity::enter(&follower.1).unwrap());
        let mut descriptors = Vec::new();
        for ((fixture, name), endpoint) in [(&source, "source"), (&follower, "follower")]
            .into_iter()
            .zip(endpoints)
        {
            let receipt = knowledge::replication::receipt(&fixture.1).unwrap();
            bot_profile::publish_text(&fixture.1, &receipt).unwrap();
            super::super::tests::predecessor_documents(&fixture.1);
            // Model a predecessor installation with no current domain seeds.
            // The converter must create all immutable state from the batch's
            // canonical timestamp/origin, including run accounting.
            let conn = knowledge::open(&fixture.1).unwrap();
            conn.execute_batch(
                "DELETE FROM assistant_operation_state; DELETE FROM plugin_registry;
                DELETE FROM character_state; DELETE FROM character_profiles;
                DELETE FROM character_associations; DELETE FROM character_denials;
                DELETE FROM learning_accounting;",
            )
            .unwrap();
            let receipt = predecessor::receipt_in(&conn).unwrap();
            conn.execute(
                "UPDATE knowledge_meta SET value=?1 WHERE name='replication_receipt_v1'",
                [&receipt],
            )
            .unwrap();
            fixture.1.transaction(move |tx| {
                let mut profile = tx.read(bot_profile::RECORD)?.unwrap().value;
                profile["knowledge_receipt"] = json!(receipt);
                tx.write(bot_profile::RECORD, profile)?;
                let mut memory = memory::empty_copy();
                memory["schema"] = json!(3);
                memory["salt"] = json!("c".repeat(64));
                memory["members"] = json!([{"local_id":7,"key":"0123456789abcdef","label":"成员称呼","facts":"待审核的旧记录","at":5,"names":{}}]);
                tx.write(memory::MEMORY_RECORD, memory)?;
                Ok(())
            }).unwrap();
            let mut config = crate::test_support::config(name, 0);
            config.cluster.enabled = false;
            fixture
                .1
                .write("config.json", serde_json::to_value(config).unwrap())
                .unwrap();
            let membership = Membership::new(Arc::clone(&fixture.1));
            membership
                .setup(
                    SetupRequest {
                        operation_id: random_id().unwrap(),
                        expected_local_revision: 0,
                        node_id: name.into(),
                        name: name.into(),
                        api_url: endpoint.into(),
                        priority: 0,
                    },
                    true,
                    || async { Ok(()) },
                )
                .await
                .unwrap();
            descriptors.push(membership.local().unwrap().descriptor.unwrap());
        }
        let original = Membership::new(Arc::clone(&source.1))
            .manifest()
            .unwrap()
            .unwrap();
        let manifest = Manifest::new(
            original.cluster_id,
            original.revision + 1,
            descriptors,
            None,
        )
        .unwrap();
        for fixture in [&source, &follower] {
            let manifest = manifest.clone();
            fixture
                .1
                .transaction(move |tx| {
                    let mut config: crate::config::Config =
                        serde_json::from_value(tx.read("config.json")?.unwrap().value).unwrap();
                    config.cluster.peers = manifest
                        .members
                        .iter()
                        .filter(|member| member.node_id != config.cluster.node_id)
                        .map(|member| crate::config::ClusterPeer {
                            node_id: member.node_id.clone(),
                            name: member.name.clone(),
                            api_url: member.api_url.clone(),
                            priority: member.priority,
                        })
                        .collect();
                    tx.write("config.json", serde_json::to_value(config).unwrap())?;
                    tx.write(MANIFEST_RECORD, serde_json::to_value(manifest).unwrap())?;
                    Ok(())
                })
                .unwrap();
        }
        let profile = source.1.read(bot_profile::RECORD).unwrap().unwrap().value;
        follower.1.write(bot_profile::RECORD, profile).unwrap();
        let now = crate::storage::now();
        let mut state = crate::cluster::cluster_state_write();
        *state = Default::default();
        state.set_active_owner(Some("source".into()));
        for member in &manifest.members {
            let mut node = crate::cluster::empty_node(
                &member.node_id,
                &member.name,
                &member.api_url,
                0,
                false,
                now,
            );
            node.health = crate::cluster::ClusterHealth::healthy();
            node.last_seen = Some(now);
            node.notify_bot_profile_sync_version = Some(bot_profile::SCHEMA);
            state.nodes.insert(member.node_id.clone(), node);
            state
                .peer_heartbeat_acks
                .insert(member.node_id.clone(), now);
            state.peer_owner_views.insert(
                member.node_id.clone(),
                crate::cluster::PeerOwnerView {
                    owner: Some("source".into()),
                    received_at: now,
                    members: manifest
                        .members
                        .iter()
                        .map(|member| member.node_id.clone())
                        .collect(),
                    confirmed_by_heartbeat: true,
                },
            );
        }
        Self {
            source,
            follower,
            work,
        }
    }

    pub(crate) fn seed(&self) -> Seed {
        let manifest = authority::manifest(&self.source.1).unwrap();
        Seed {
            cluster_id: manifest.cluster_id,
            revision: manifest.revision,
            manifest_digest: manifest.digest,
            source: "source".into(),
            at: crate::storage::now() - 7,
            initial_origin: "a".repeat(32),
        }
    }

    fn stores(&self) -> [&Arc<Store>; 2] {
        [&self.source.1, &self.follower.1]
    }

    fn batch(&self) -> Batch {
        let seed = self.seed();
        let members = self
            .stores()
            .into_iter()
            .map(|store| {
                let (_, inspection) = inspect(store, &seed).unwrap();
                (inspection.node.clone(), inspection)
            })
            .collect();
        let mut batch = Batch {
            id: String::new(),
            seed,
            members,
        };
        batch.id = batch_id(&batch);
        batch
    }

    fn begin(&self, batch: &Batch) {
        for store in self.stores() {
            member(store, Request::Begin(batch.clone())).unwrap();
        }
    }
}

fn member(store: &Arc<Store>, request: Request) -> io::Result<MemberState> {
    match handle(Arc::clone(store), "source", request)? {
        Reply::State(state) => Ok(state),
        Reply::Inspection(_) => Err(stale()),
    }
}

fn fence(batch: &Batch) -> BTreeMap<String, String> {
    batch
        .members
        .iter()
        .map(|(node, member)| (node.clone(), member.plan_id.clone()))
        .collect()
}

#[test]
fn standalone_transition_respects_durable_membership_holds() {
    use crate::cluster::membership::{Lifecycle, LocalState, LOCAL_RECORD};
    let fixture = super::super::tests::predecessor();
    let mut config = crate::test_support::config("local", 0);
    config.cluster.enabled = false;
    fixture
        .1
        .write("config.json", serde_json::to_value(config).unwrap())
        .unwrap();
    for lifecycle in [
        Lifecycle::Standalone,
        Lifecycle::Managed,
        Lifecycle::IncompatibleHeld,
        Lifecycle::JoinReady,
        Lifecycle::Pairing,
        Lifecycle::Left,
    ] {
        let local = LocalState {
            lifecycle,
            ..Default::default()
        };
        fixture
            .1
            .write(LOCAL_RECORD, serde_json::to_value(local).unwrap())
            .unwrap();
        let held = crate::cluster::membership::execution_hold(&fixture.1)
            .unwrap()
            .is_some();
        assert_eq!(
            authority::check(&fixture.1, "local").is_err(),
            held,
            "{lifecycle:?}"
        );
        assert_eq!(prepare(&fixture.1).is_err(), held, "{lifecycle:?}");
    }
    let local = LocalState {
        lifecycle: Lifecycle::Standalone,
        hold: Some("membership-maintenance".into()),
        ..Default::default()
    };
    fixture
        .1
        .write(LOCAL_RECORD, serde_json::to_value(local).unwrap())
        .unwrap();
    assert!(authority::check(&fixture.1, "local").is_err());
    assert!(prepare(&fixture.1).is_err());
    let local = LocalState {
        version: 0,
        ..Default::default()
    };
    fixture
        .1
        .write(LOCAL_RECORD, serde_json::to_value(local).unwrap())
        .unwrap();
    assert!(authority::check(&fixture.1, "local").is_err());
}

fn assert_published_member_remains_fenced(store: &Arc<Store>) {
    assert_eq!(
        bot_profile::load(store).unwrap().unwrap().schema,
        bot_profile::SCHEMA
    );
    assert!(pending(store).unwrap());
    assert!(activity::enter(store).is_err());
    assert!(store::SettingsReader::new(Arc::clone(store))
        .load()
        .is_err());
    assert!(bot_profile::WriteGuard::capture(store).is_err());
    assert!(bot_profile::export_snapshot(&store.snapshot().unwrap())
        .unwrap()
        .is_none());
    let receipt = knowledge::replication::receipt(store).unwrap();
    assert!(knowledge::replication::apply(store, &receipt).is_err());
    let donor = TestStore::new("transition-current-donor");
    let receipt = knowledge::replication::receipt(&donor.1).unwrap();
    bot_profile::publish_text(&donor.1, &receipt).unwrap();
    let mut copy = bot_profile::export_snapshot(&donor.1.snapshot().unwrap())
        .unwrap()
        .unwrap();
    copy.meta.stamp.revision += 100;
    let stage = copy.clone();
    assert!(store
        .transaction(move |tx| bot_profile::stage_tx(tx, &stage))
        .is_err());
    assert!(store
        .transaction(move |tx| bot_profile::apply_tx(tx, &copy, &receipt))
        .is_err());

    let mut partial = store::export_copy(&donor.1).unwrap();
    partial.bot_profile = None;
    partial.bot_control = None;
    partial.revision = store::load_openid(store).unwrap().revision + 1;
    partial.writer = "source".into();
    partial.state = store::CopyState::Bound;
    partial.openid = "CONVERSIONBOUNDARYMEMBER".into();
    let at = crate::storage::now();
    partial.credentials = Some(crate::notify::credentials::CredentialsCopy {
        generation: 100,
        appid: "123456789".into(),
        appsecret: "conversion-fixture".into(),
        openid_appid: "123456789".into(),
        updated_by: "source".into(),
        updated_at: at,
        appsecret_cleared: false,
    });
    partial.watch = Some(crate::notify::watch_sync::WatchCopy {
        revision: 100,
        enabled: true,
        channels: Vec::new(),
        updated_by: "source".into(),
        updated_at: at,
    });
    let snapshot = || {
        store
            .snapshot()
            .unwrap()
            .into_iter()
            .map(|(name, document)| (name, (document.revision, document.value)))
            .collect::<BTreeMap<_, _>>()
    };
    let before = snapshot();
    let receipt = knowledge::replication::receipt(store).unwrap();
    let error = store::accept_copy(store, &partial).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    assert!(error.to_string().contains("assistant_transition_pending"));
    assert_eq!(snapshot(), before);
    assert_eq!(knowledge::replication::receipt(store).unwrap(), receipt);
}

#[tokio::test]
async fn exact_members_drain_convert_and_publish_one_resumable_batch() {
    let _state = crate::cluster::tests::ClusterStateGuard::new();
    let mut fixture = Fixture::new(
        [
            "https://source.example.test",
            "https://follower.example.test",
        ],
        true,
    )
    .await;
    for store in fixture.stores() {
        assert!(store::SettingsReader::new(Arc::clone(store))
            .load()
            .is_err());
        assert!(bot_profile::load(store).is_err());
    }
    let batch = fixture.batch();
    validate_batch(&fixture.source.1, &batch).unwrap();
    assert_ne!(
        batch.members["source"].plan_id,
        batch.members["follower"].plan_id
    );
    assert!(!serde_json::to_string(&batch)
        .unwrap()
        .contains("待审核的旧记录"));
    member(&fixture.source.1, Request::Begin(batch.clone())).unwrap();
    let status = operator::status(&fixture.source.1).unwrap();
    let review: operator::Review = serde_json::from_value(status["review"].clone()).unwrap();
    assert_eq!(review.batch, Some(batch.clone()));
    assert!(checkpoint(&fixture.follower.1).unwrap().is_none());
    fixture.begin(&batch);
    assert!(member(&fixture.follower.1, Request::Ready(batch.clone())).is_err());
    assert!(activity::enter(&fixture.source.1).is_err());
    drop(fixture.work.take());
    for store in fixture.stores() {
        assert_eq!(
            member(store, Request::Ready(batch.clone())).unwrap().stage,
            Stage::Ready
        );
    }
    let missing = BTreeMap::from([("source".into(), batch.members["source"].plan_id.clone())]);
    assert!(member(
        &fixture.source.1,
        Request::Convert {
            batch: batch.clone(),
            fenced: missing
        }
    )
    .is_err());
    let source = member(
        &fixture.source.1,
        Request::Convert {
            batch: batch.clone(),
            fenced: fence(&batch),
        },
    )
    .unwrap();
    assert_eq!(source.stage, Stage::Converted);
    let mut converted = BTreeMap::from([("source".into(), source.converted.unwrap())]);
    assert!(member(
        &fixture.source.1,
        Request::Finish {
            batch: batch.clone(),
            converted: converted.clone()
        }
    )
    .is_err());
    for store in fixture.stores() {
        assert!(pending(store).unwrap());
        assert_eq!(
            bot_profile::transition_meta(store.read(bot_profile::RECORD).unwrap())
                .unwrap()
                .unwrap()
                .schema,
            7
        );
        assert!(store::SettingsReader::new(Arc::clone(store))
            .load()
            .is_err());
    }
    // A repeated Begin after SQL/Store conversion reuses the recorded local
    // plan; it must not reinterpret current targets as predecessor input.
    fixture.begin(&batch);
    let follower = member(
        &fixture.follower.1,
        Request::Convert {
            batch: batch.clone(),
            fenced: fence(&batch),
        },
    )
    .unwrap();
    converted.insert("follower".into(), follower.converted.unwrap());
    conversion_certificate(&batch, &converted).unwrap();
    for store in [&fixture.follower.1, &fixture.source.1] {
        let published = member(
            store,
            Request::Finish {
                batch: batch.clone(),
                converted: converted.clone(),
            },
        )
        .unwrap();
        assert_eq!(published.stage, Stage::Published);
        assert!(pending(store).unwrap());
        assert!(activity::enter(store).is_err());
        assert!(store::SettingsReader::new(Arc::clone(store))
            .load()
            .is_err());
        if authority::local_node(store).unwrap() == "follower" {
            crate::cluster::cluster_state_write().local_execution_held = true;
            assert!(member(
                &fixture.source.1,
                Request::Finish {
                    batch: batch.clone(),
                    converted: converted.clone()
                }
            )
            .is_err());
            crate::cluster::cluster_state_write().local_execution_held = false;
            assert_published_member_remains_fenced(&fixture.follower.1);
        }
    }
    assert!(member(
        &fixture.source.1,
        Request::Release {
            batch: batch.clone(),
            published: converted.clone()
        }
    )
    .is_err());
    member(
        &fixture.source.1,
        Request::Commit {
            batch: batch.clone(),
            published: converted.clone(),
        },
    )
    .unwrap();
    for store in [&fixture.follower.1, &fixture.source.1] {
        let completed = member(
            store,
            Request::Release {
                batch: batch.clone(),
                published: converted.clone(),
            },
        )
        .unwrap();
        assert_eq!(completed.stage, Stage::Complete);
        assert!(!pending(store).unwrap());
        assert!(store::SettingsReader::new(Arc::clone(store)).load().is_ok());
        let held = checkpoint(store).unwrap().unwrap();
        assert_eq!(held.plan.memory.quarantined[0].text, "待审核的旧记录");
        assert_eq!(held.plan.characters.unwrap().initialized_at, batch.seed.at);
        assert_eq!(
            held.plan.initial_origin.as_deref(),
            Some(batch.seed.initial_origin.as_str())
        );
        let revision = store.revision(bot_profile::RECORD).unwrap();
        member(store, Request::Begin(batch.clone())).unwrap();
        member(
            store,
            Request::Convert {
                batch: batch.clone(),
                fenced: fence(&batch),
            },
        )
        .unwrap();
        member(
            store,
            Request::Release {
                batch: batch.clone(),
                published: converted.clone(),
            },
        )
        .unwrap();
        let mut forged = converted.clone();
        for target in forged.values_mut() {
            target.receipt = "f".repeat(64);
        }
        assert!(member(
            store,
            Request::Release {
                batch: batch.clone(),
                published: forged
            }
        )
        .is_err());
        member(
            store,
            Request::Finish {
                batch: batch.clone(),
                converted: converted.clone(),
            },
        )
        .unwrap();
        assert_eq!(store.revision(bot_profile::RECORD).unwrap(), revision);
    }
    assert_eq!(
        bot_profile::load(&fixture.source.1).unwrap(),
        bot_profile::load(&fixture.follower.1).unwrap()
    );
    assert_ne!(
        checkpoint(&fixture.source.1).unwrap().unwrap().plan.before["config.json"],
        checkpoint(&fixture.follower.1)
            .unwrap()
            .unwrap()
            .plan
            .before["config.json"]
    );
}

#[tokio::test]
async fn divergent_or_unready_members_and_wrong_source_cannot_start() {
    let _state = crate::cluster::tests::ClusterStateGuard::new();
    let fixture = Fixture::new(
        [
            "https://source.example.test",
            "https://follower.example.test",
        ],
        false,
    )
    .await;
    let seed = fixture.seed();
    assert!(handle(
        Arc::clone(&fixture.source.1),
        "follower",
        Request::Inspect(seed.clone())
    )
    .is_err());
    crate::cluster::cluster_state_write()
        .nodes
        .get_mut("follower")
        .unwrap()
        .notify_bot_profile_sync_version = Some(7);
    assert!(inspect(&fixture.source.1, &seed).is_err());
    crate::cluster::cluster_state_write()
        .nodes
        .get_mut("follower")
        .unwrap()
        .notify_bot_profile_sync_version = Some(bot_profile::SCHEMA);
    fixture
        .follower
        .1
        .transaction(|tx| {
            let mut value = tx.read(persona::PERSONA_RECORD)?.unwrap().value;
            value["cards"][0]["content"] = json!("独立编辑的保留内容");
            tx.write(persona::PERSONA_RECORD, value)?;
            Ok(())
        })
        .unwrap();
    let batch = fixture.batch();
    assert_eq!(
        batch.members["source"].profile,
        batch.members["follower"].profile
    );
    assert!(validate_batch(&fixture.source.1, &batch).is_err());
    for store in fixture.stores() {
        assert!(member(store, Request::Begin(batch.clone())).is_err());
        assert!(checkpoint(store).unwrap().is_none());
    }
}

#[tokio::test]
async fn changed_authority_manifest_and_converted_values_revoke_admission() {
    let _state = crate::cluster::tests::ClusterStateGuard::new();
    let fixture = Fixture::new(
        [
            "https://source.example.test",
            "https://follower.example.test",
        ],
        false,
    )
    .await;
    let batch = fixture.batch();
    fixture.begin(&batch);
    let guard = bot_profile::WriteGuard::capture_for_transition(&fixture.source.1).unwrap();
    crate::cluster::cluster_state_write().set_active_owner(Some("follower".into()));
    assert!(member(&fixture.source.1, Request::Ready(batch.clone())).is_err());
    crate::cluster::cluster_state_write().set_active_owner(Some("source".into()));
    assert!(fixture
        .source
        .1
        .transaction(move |tx| guard.check(tx))
        .is_err());
    // The old in-flight guard is revoked, but a new request can resume the
    // same durable batch after actual source authority has been restored.
    let mut converted = BTreeMap::new();
    for store in fixture.stores() {
        let state = member(
            store,
            Request::Convert {
                batch: batch.clone(),
                fenced: fence(&batch),
            },
        )
        .unwrap();
        converted.insert(state.node, state.converted.unwrap());
    }
    conversion_certificate(&batch, &converted).unwrap();
    fixture
        .follower
        .1
        .transaction(|tx| {
            let mut value = tx.read(persona::PERSONA_RECORD)?.unwrap().value;
            value["cards"][0]["content"] = json!("转换后发生变化");
            tx.write(persona::PERSONA_RECORD, value)?;
            Ok(())
        })
        .unwrap();
    let changed = state(&fixture.follower.1, &batch, true)
        .unwrap()
        .converted
        .unwrap();
    assert_ne!(changed, converted["follower"]);
    assert!(member(
        &fixture.follower.1,
        Request::Finish {
            batch: batch.clone(),
            converted: converted.clone()
        }
    )
    .is_err());
    converted.insert("follower".into(), changed);
    assert!(conversion_certificate(&batch, &converted).is_err());
    let manifest = authority::manifest(&fixture.source.1).unwrap();
    let changed = Manifest::new(
        manifest.cluster_id,
        manifest.revision + 1,
        manifest.members,
        manifest.public_member_id,
    )
    .unwrap();
    fixture
        .source
        .1
        .write(MANIFEST_RECORD, serde_json::to_value(changed).unwrap())
        .unwrap();
    assert!(member(&fixture.source.1, Request::Ready(batch)).is_err());
    for store in fixture.stores() {
        assert!(pending(store).unwrap());
    }
}
