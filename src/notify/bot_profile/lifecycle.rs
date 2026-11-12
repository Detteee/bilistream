use super::*;
use crate::notify::llm::{knowledge, learning};
use std::sync::Arc;

#[derive(Debug, Serialize)]
pub(crate) struct UpgradeMember {
    node: String,
    supported_profile: Option<u8>,
    active_profile: Option<u8>,
    bili_protocol: Option<u8>,
    ready: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct UpgradeStatus {
    active: bool,
    supported_profile: u8,
    active_profile: u8,
    all_members_ready: bool,
    members: Vec<UpgradeMember>,
}

fn upgrade_members(store: &Store, required: u8) -> io::Result<Vec<UpgradeMember>> {
    let records = store.read_many(&[
        RECORD,
        "config.json",
        crate::cluster::membership::LOCAL_RECORD,
        crate::cluster::membership::MANIFEST_RECORD,
    ])?;
    upgrade_members_from(&|name| Ok(records.get(name).cloned()), required)
}

fn upgrade_members_from(
    read: &dyn Fn(&str) -> io::Result<Option<Document>>,
    required: u8,
) -> io::Result<Vec<UpgradeMember>> {
    let local_profile = parse_meta(read(RECORD)?)?;
    let local_schema = local_profile
        .as_ref()
        .map_or(SCHEMA, |profile| profile.schema);
    let configuration: Option<crate::config::Config> = read("config.json")?
        .map(|document| serde_json::from_value(document.value).map_err(|_| invalid()))
        .transpose()?;
    let local_node = configuration
        .as_ref()
        .map_or("local", |config| config.cluster.node_id.as_str());
    let local = UpgradeMember {
        node: local_node.to_owned(),
        supported_profile: Some(SUPPORTED_SCHEMA),
        active_profile: Some(local_schema),
        bili_protocol: Some(crate::danmaku_bot::protocol_for_profile(local_schema)),
        ready: true,
    };
    let Some(configuration) = configuration.filter(|configuration| configuration.cluster.enabled)
    else {
        return Ok(vec![local]);
    };
    use crate::cluster::membership::{Lifecycle, LocalState, Manifest, LOCAL_RECORD, MANIFEST_RECORD};
    let local_state: LocalState =
        serde_json::from_value(read(LOCAL_RECORD)?.ok_or_else(invalid)?.value)
            .map_err(|_| invalid())?;
    let manifest: Manifest =
        serde_json::from_value(read(MANIFEST_RECORD)?.ok_or_else(invalid)?.value)
            .map_err(|_| invalid())?;
    manifest.validate()?;
    if local_state.lifecycle != Lifecycle::Managed
        || local_state.hold.is_some()
        || local_state.descriptor.as_ref().is_none_or(|descriptor| {
            manifest.member(&descriptor.member_id).is_none_or(|member| {
                member.node_id != configuration.cluster.node_id || member != descriptor
            })
        })
    {
        return Err(invalid());
    }
    let now = crate::storage::now();
    let mut result = vec![local];
    let state = crate::cluster::cluster_state_read();
    for node_id in manifest
        .members
        .iter()
        .map(|member| &member.node_id)
        .filter(|node| *node != &configuration.cluster.node_id)
    {
        let node = state.nodes.get(node_id);
        let supported = node.and_then(|node| node.notify_bot_profile_sync_version);
        let profile = node.and_then(|node| node.notify_bot_profile.as_ref());
        let active = profile.map(|profile| profile.schema.unwrap_or(SCHEMA));
        let protocol = node.and_then(|node| node.danmaku_bot_version);
        let ready = node.is_some_and(|node| {
            node.health.healthy
                && !node.health.stale
                && !node.draining
                && !node.network_unstable
                && node.last_seen.is_some_and(|seen| {
                    now.saturating_sub(seen) <= configuration.cluster.failover_timeout_secs.max(1)
                })
                && supported.is_some_and(|version| version >= required)
                && profile.is_some_and(|profile| {
                    profile.profile_current
                        && profile.text_data_current
                        && profile.pending_revision.is_none()
                        && supported_schema(profile.schema.unwrap_or(SCHEMA))
                        && local_profile.as_ref().is_some_and(|local| {
                            profile.revision == local.stamp.revision
                                && profile.writer == local.stamp.writer
                        })
                })
                && matches!(
                    protocol,
                    Some(
                        crate::danmaku_bot::PROTOCOL_VERSION
                            | crate::danmaku_bot::SUPPORTED_PROTOCOL_VERSION
                    )
                )
        });
        result.push(UpgradeMember {
            node: node_id.clone(),
            supported_profile: supported,
            active_profile: active,
            bili_protocol: protocol,
            ready,
        });
    }
    result.sort_by(|left, right| left.node.cmp(&right.node));
    Ok(result)
}

pub(crate) fn route_groups_upgrade_status(store: &Store) -> io::Result<UpgradeStatus> {
    let active_profile = published_schema(store)?;
    let readiness = upgrade_members(store, ROUTE_GROUP_SCHEMA);
    let all_members_ready = readiness
        .as_ref()
        .is_ok_and(|members| members.iter().all(|member| member.ready));
    Ok(UpgradeStatus {
        active: active_profile >= ROUTE_GROUP_SCHEMA,
        supported_profile: SUPPORTED_SCHEMA,
        active_profile,
        all_members_ready,
        members: readiness.unwrap_or_default(),
    })
}

pub(crate) fn plugin_upgrade_status(store: &Store) -> io::Result<UpgradeStatus> {
    let state = learning::lifecycle_state(store).map_err(|error| io::Error::other(error.to_string()))?;
    let readiness = upgrade_members(store, PLUGIN_SCHEMA);
    Ok(UpgradeStatus {
        active: state.as_ref().is_some_and(|state| state.plugins_initialized),
        supported_profile: SUPPORTED_SCHEMA,
        active_profile: published_schema(store)?,
        all_members_ready: state.is_some() && readiness.as_ref().is_ok_and(|members| members.iter().all(|member| member.ready)),
        members: readiness.unwrap_or_default(),
    })
}

pub(crate) fn plugins_ready(store: &Store) -> bool {
    upgrade_members(store, PLUGIN_SCHEMA).is_ok_and(|members| members.iter().all(|member| member.ready))
}

pub(super) fn require_plugin_members(tx: &Transaction<'_>) -> io::Result<()> {
    if upgrade_members_from(&|name| tx.read(name), PLUGIN_SCHEMA).is_ok_and(|members| members.iter().all(|member| member.ready)) {
        Ok(())
    } else {
        Err(write_denied(super::super::Refusal::simple("plugin_members_not_ready", "请先将所有共享节点升级并等待同步完成，再启用插件管理")))
    }
}

pub(super) fn require_route_group_members(tx: &Transaction<'_>) -> io::Result<()> {
    if upgrade_members_from(&|name| tx.read(name), ROUTE_GROUP_SCHEMA)
        .is_ok_and(|members| members.iter().all(|member| member.ready))
    {
        Ok(())
    } else {
        Err(write_denied(super::super::Refusal::simple(
            "route_group_members_not_ready",
            "请先将所有共享节点升级并等待同步完成，再启用模型路由组或群内生图",
        )))
    }
}

pub(crate) fn lifecycle_upgrade_status(store: &Arc<Store>) -> io::Result<UpgradeStatus> {
    let active = learning::lifecycle_state(store)
        .map_err(|error| io::Error::other(error.to_string()))?
        .is_some();
    let members = upgrade_members(store, LIFECYCLE_SCHEMA)?;
    Ok(UpgradeStatus {
        active,
        supported_profile: SUPPORTED_SCHEMA,
        active_profile: published_schema(store)?,
        all_members_ready: members.iter().all(|member| member.ready),
        members,
    })
}

pub(crate) fn activate_lifecycle(
    store: &Arc<Store>,
    current: &dyn Fn() -> bool,
) -> Result<learning::LifecycleState, learning::Error> {
    let guard = WriteGuard::capture(store).map_err(knowledge::Error::Sync)?;
    let captured = store
        .read_many(&[
            "config.json",
            crate::cluster::membership::MANIFEST_RECORD,
            crate::cluster::membership::LOCAL_RECORD,
        ])
        .map_err(knowledge::Error::Sync)?;
    let check = || {
        current()
            && store
                .read_many_if_changed(
                    &[
                        "config.json",
                        crate::cluster::membership::MANIFEST_RECORD,
                        crate::cluster::membership::LOCAL_RECORD,
                    ],
                    Some(&[
                        captured
                            .get("config.json")
                            .map(|document| document.revision),
                        captured
                            .get(crate::cluster::membership::MANIFEST_RECORD)
                            .map(|document| document.revision),
                        captured
                            .get(crate::cluster::membership::LOCAL_RECORD)
                            .map(|document| document.revision),
                    ]),
                )
                .is_ok_and(|changed| changed.is_none())
            && crate::cluster::membership::execution_hold(store).is_ok_and(|hold| hold.is_none())
            && (!guard.cluster || super::super::check_writer("启用知识管理格式").is_ok())
            && upgrade_members(store, LIFECYCLE_SCHEMA).is_ok_and(|members| members.iter().all(|member| member.ready))
    };
    if !check() {
        return Err(learning::Error::Invalid("lifecycle_members_not_ready"));
    }
    if let Some(state) = learning::lifecycle_state(store)? {
        repair_publication(store).map_err(knowledge::Error::Sync)?;
        return Ok(state);
    }
    knowledge::replication::edit_with_guarded(store, &check, learning::activate_in)
}

pub(crate) fn character_upgrade_status(store: &Arc<Store>) -> io::Result<UpgradeStatus> {
    let state = learning::lifecycle_state(store).map_err(|error| io::Error::other(error.to_string()))?;
    let members = upgrade_members(store, CHARACTER_SCHEMA)?;
    Ok(UpgradeStatus {
        active: state.as_ref().is_some_and(|state| state.characters_initialized),
        supported_profile: SUPPORTED_SCHEMA, active_profile: published_schema(store)?,
        all_members_ready: state.is_some() && members.iter().all(|member| member.ready), members,
    })
}

pub(crate) fn initialize_characters(
    store: &Arc<Store>,
    operation: &learning::OperationKey,
    current: &dyn Fn() -> bool,
) -> Result<learning::OperationReceipt, learning::Error> {
    let guard = WriteGuard::capture(store).map_err(knowledge::Error::Sync)?;
    let names = ["config.json",crate::cluster::membership::MANIFEST_RECORD,crate::cluster::membership::LOCAL_RECORD];
    let captured = store.read_many(&names).map_err(knowledge::Error::Sync)?;
    let revisions = names.map(|name| captured.get(name).map(|document| document.revision));
    let check = || {
        current() && store.read_many_if_changed(&names,Some(&revisions)).is_ok_and(|changed| changed.is_none())
            && crate::cluster::membership::execution_hold(store).is_ok_and(|hold| hold.is_none())
            && (!guard.cluster || super::super::check_writer("初始化角色资料").is_ok())
    };
    if !check() { return Err(learning::Error::Revoked); }
    if learning::lifecycle_state(store)?.is_none() { return Err(learning::Error::LifecycleInactive); }
    if crate::notify::llm::characters::profiles::initialized(store)? {
        repair_publication(store).map_err(knowledge::Error::Sync)?;
        if let Ok(receipt) = learning::operation_receipt(store,operation) {
            if receipt.operation_kind == "character_initialize"
                && receipt.request_digest == learning::hash_json(&("character_initialize",operation)) {
                return Ok(receipt);
            }
            return Err(learning::Error::OperationReused);
        }
    }
    let ready = || check() && upgrade_members(store,CHARACTER_SCHEMA).is_ok_and(|members| members.iter().all(|member| member.ready));
    if !ready() { return Err(learning::Error::Invalid("character_members_not_ready")); }
    learning::ensure_operation_capacity(store,operation,&ready)?;
    crate::notify::llm::characters::profiles::edit_guarded(store,&ready,|tx| crate::notify::llm::characters::profiles::initialize_in(tx,operation))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn route_activation_rechecks_actual_members_inside_the_config_transaction() {
        use crate::cluster::membership::{Manifest, Membership, SetupRequest, MANIFEST_RECORD};
        use crate::cluster::peer_auth::random_id;
        let writer = super::super::tests::configured("route-readiness-writer");
        let peer = super::super::tests::configured("route-readiness-peer");
        let mut descriptors = Vec::new();
        for (fixture, name) in [(&writer, "ny"), (&peer, "ca")] {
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
                        api_url: format!("https://{name}.example.test"),
                        priority: 0,
                    },
                    true,
                    || async { Ok(()) },
                )
                .await
                .unwrap();
            descriptors.push(membership.local().unwrap().descriptor.unwrap());
        }
        let membership = Membership::new(Arc::clone(&writer.1));
        let original = membership.manifest().unwrap().unwrap();
        let manifest = Manifest::new(
            original.cluster_id,
            original.revision + 1,
            descriptors,
            original.public_member_id,
        )
        .unwrap();
        writer
            .1
            .write(MANIFEST_RECORD, serde_json::to_value(manifest).unwrap())
            .unwrap();
        let _guard = crate::cluster::tests::ClusterStateGuard::new();
        crate::cluster::cluster_state_write().nodes.clear();
        let profile = status(&writer.1).unwrap();
        let now = crate::storage::now();
        let mut snapshot =
            crate::cluster::empty_node("ca", "ca", "https://ca.example.test", 0, false, now);
        snapshot.health = crate::cluster::ClusterHealth::healthy();
        snapshot.last_seen = Some(now);
        snapshot.notify_bot_profile_sync_version = Some(ROUTE_GROUP_SCHEMA);
        snapshot.notify_bot_profile = Some(profile);
        snapshot.danmaku_bot_version = Some(crate::danmaku_bot::PROTOCOL_VERSION);
        crate::cluster::cluster_state_write()
            .nodes
            .insert("ca".into(), snapshot.clone());
        assert!(
            route_groups_upgrade_status(&writer.1)
                .unwrap()
                .all_members_ready
        );
        assert!(!plugins_ready(&writer.1));
        let refused = writer.1.transaction(|tx| require_plugin_members(tx)).unwrap_err();
        assert_eq!(refusal(&refused).unwrap().code(), "plugin_members_not_ready");
        snapshot.notify_bot_profile_sync_version = Some(PLUGIN_SCHEMA);
        crate::cluster::cluster_state_write().nodes.insert("ca".into(), snapshot.clone());
        assert!(plugins_ready(&writer.1));
        writer.1.transaction(|tx| require_plugin_members(tx)).unwrap();
        snapshot.notify_bot_profile_sync_version = Some(ROUTE_GROUP_SCHEMA);
        crate::cluster::cluster_state_write().nodes.insert("ca".into(), snapshot.clone());
        let (mut config, _) = store::load_config(&writer.1).unwrap();
        config.llm.reply_routes = Some(Vec::new());
        let receipt = load(&writer.1).unwrap().unwrap().knowledge_receipt;
        let before_config = writer.1.read(store::CONFIG_RECORD).unwrap().unwrap();
        let before_profile = load(&writer.1).unwrap();
        let attempt = |config: config::NotifyConfig| {
            let receipt = receipt.clone();
            writer.1.transaction(move |tx| {
                tx.write(store::CONFIG_RECORD, serde_json::to_value(config).unwrap())?;
                bump_tx(tx, "local", &receipt, true, None, None, None)
            })
        };
        snapshot.notify_bot_profile_sync_version = Some(CHARACTER_SCHEMA);
        crate::cluster::cluster_state_write()
            .nodes
            .insert("ca".into(), snapshot.clone());
        let error = attempt(config.clone()).unwrap_err();
        assert_eq!(
            refusal(&error).unwrap().code(),
            "route_group_members_not_ready"
        );
        assert_eq!(
            writer
                .1
                .read(store::CONFIG_RECORD)
                .unwrap()
                .unwrap()
                .revision,
            before_config.revision
        );
        assert_eq!(load(&writer.1).unwrap(), before_profile);
        snapshot.notify_bot_profile_sync_version = Some(ROUTE_GROUP_SCHEMA);
        snapshot.last_seen = Some(now.saturating_sub(10_000));
        crate::cluster::cluster_state_write()
            .nodes
            .insert("ca".into(), snapshot.clone());
        assert_eq!(
            refusal(&attempt(config.clone()).unwrap_err())
                .unwrap()
                .code(),
            "route_group_members_not_ready"
        );
        snapshot.last_seen = Some(now);
        crate::cluster::cluster_state_write()
            .nodes
            .insert("ca".into(), snapshot);
        attempt(config.clone()).unwrap();
        assert_eq!(published_schema(&writer.1).unwrap(), ROUTE_GROUP_SCHEMA);
        crate::cluster::cluster_state_write().nodes.clear();
        config.llm.planner_routes = vec![config::ModelRoute {
            provider_id: "p1".into(),
            model_id: "reply-model".into(),
        }];
        attempt(config).unwrap();
        assert_eq!(published_schema(&writer.1).unwrap(), ROUTE_GROUP_SCHEMA);
    }

    #[test]
    fn character_activation_stays_at_five_until_routes_and_clearing_keeps_six() {
        let fixture = super::super::tests::configured("profile-character-route-schema");
        let store = &fixture.1;
        let state = activate_lifecycle(store, &|| true).unwrap();
        initialize_characters(
            store,
            &learning::OperationKey {
                epoch: state.operation_epoch,
                id: "initialize_route_schema_fixture".into(),
            },
            &|| true,
        )
        .unwrap();
        assert_eq!(SUPPORTED_SCHEMA, PLUGIN_SCHEMA);
        assert_eq!(active_schema(store).unwrap(), CHARACTER_SCHEMA);
        assert_eq!(published_schema(store).unwrap(), CHARACTER_SCHEMA);
        assert!(status(store).unwrap().profile_current);
        let (mut config, revision) = store::load_config(store).unwrap();
        config.llm.planner_routes = vec![config::ModelRoute {
            provider_id: "p1".into(),
            model_id: "reply-model".into(),
        }];
        let revision = store::save_config(store, &config, revision).unwrap();
        assert_eq!(published_schema(store).unwrap(), ROUTE_GROUP_SCHEMA);
        config.llm.planner_routes.clear();
        store::save_config(store, &config, Some(revision)).unwrap();
        assert!(!config.llm.requires_route_groups());
        {
            let _publication = knowledge::replication::publication(store).unwrap();
            let receipt = knowledge::replication::receipt(store).unwrap();
            publish_text(store, &receipt).unwrap();
        }
        assert_eq!(active_schema(store).unwrap(), ROUTE_GROUP_SCHEMA);
        assert_eq!(published_schema(store).unwrap(), ROUTE_GROUP_SCHEMA);
        assert!(status(store).unwrap().profile_current);
        assert_eq!(
            crate::danmaku_bot::protocol_version(store).unwrap(),
            crate::danmaku_bot::SUPPORTED_PROTOCOL_VERSION
        );
    }

    #[test]
    fn reference_upload_activation_before_character_initialization_stays_at_six() {
        let fixture = super::super::tests::configured("reference-before-characters");
        let store = &fixture.1;
        activate_reference_assets(store, Arc::new(|| true)).unwrap();
        assert_eq!(published_schema(store).unwrap(), ROUTE_GROUP_SCHEMA);
        assert!(store::load_config(store)
            .unwrap()
            .0
            .llm
            .reply_routes
            .is_none());
        assert!(store::load_config(store)
            .unwrap()
            .0
            .llm
            .planner_routes
            .is_empty());
        let state = activate_lifecycle(store, &|| true).unwrap();
        initialize_characters(
            store,
            &learning::OperationKey {
                epoch: state.operation_epoch,
                id: "references_then_characters".into(),
            },
            &|| true,
        )
        .unwrap();
        assert_eq!(active_schema(store).unwrap(), ROUTE_GROUP_SCHEMA);
        assert_eq!(published_schema(store).unwrap(), ROUTE_GROUP_SCHEMA);
        assert!(status(store).unwrap().profile_current);
    }

    #[test]
    fn bridge_remains_current_and_activation_is_monotonic() {
        let fixture = super::super::tests::configured("profile-lifecycle-activation");
        let store = Arc::clone(&fixture.1);
        let mut config = crate::test_support::config("local", 0);
        config.cluster.enabled = false;
        store
            .write("config.json", serde_json::to_value(config).unwrap())
            .unwrap();
        assert_eq!(published_schema(&store).unwrap(), SCHEMA);
        assert!(status(&store).unwrap().profile_current);
        assert!(serde_json::to_value(status(&store).unwrap())
            .unwrap()
            .get("schema")
            .is_none());
        assert_eq!(
            crate::danmaku_bot::protocol_version(&store).unwrap(),
            crate::danmaku_bot::PROTOCOL_VERSION
        );
        let old = super::super::store::export_copy(&store)
            .unwrap()
            .bot_profile
            .take()
            .unwrap();
        assert_eq!(old.schema, SCHEMA);
        let bili_copy = crate::danmaku_bot::sync::export(&store).unwrap();
        assert!(
            !crate::danmaku_bot::sync::accept(&store, bili_copy.clone(), "local", None).unwrap()
        );
        let before = learning::lifecycle_state(&store).unwrap();
        assert!(before.is_none());
        assert!(activate_lifecycle(&store, &|| false).is_err());
        assert!(learning::lifecycle_state(&store).unwrap().is_none());
        let active = activate_lifecycle(&store, &|| true).unwrap();
        assert_eq!(active.retirement_epoch, 1);
        assert_eq!(published_schema(&store).unwrap(), LIFECYCLE_SCHEMA);
        assert!(status(&store).unwrap().profile_current);
        assert_eq!(
            serde_json::to_value(status(&store).unwrap()).unwrap()["schema"],
            LIFECYCLE_SCHEMA
        );
        assert_eq!(
            crate::danmaku_bot::protocol_version(&store).unwrap(),
            crate::danmaku_bot::SUPPORTED_PROTOCOL_VERSION
        );
        let current = super::super::store::export_copy(&store)
            .unwrap()
            .bot_profile
            .take()
            .unwrap();
        assert_eq!(current.schema, LIFECYCLE_SCHEMA);
        assert!(crate::danmaku_bot::sync::accept(&store, bili_copy, "local", None).is_err());
        assert_eq!(
            crate::danmaku_bot::sync::export(&store).unwrap().version,
            crate::danmaku_bot::SUPPORTED_PROTOCOL_VERSION
        );
        assert_eq!(activate_lifecycle(&store, &|| true).unwrap(), active);
        let mut downgrade = old;
        downgrade.meta.stamp.revision = current.meta.stamp.revision + 1;
        assert!(store
            .transaction(move |transaction| stage_tx(transaction, &downgrade))
            .is_err());
        assert_eq!(published_schema(&store).unwrap(), LIFECYCLE_SCHEMA);
    }

    #[test]
    fn committed_activation_recovers_after_profile_publication_failure() {
        let fixture = super::super::tests::configured("profile-lifecycle-repair");
        let store = &fixture.1;
        let database = rusqlite::Connection::open(store.data_dir().join("bilistream.db")).unwrap();
        database.execute_batch("CREATE TABLE lifecycle_failpoint (writes INTEGER NOT NULL);
            INSERT INTO lifecycle_failpoint VALUES (0);
            CREATE TRIGGER fail_lifecycle_publication BEFORE UPDATE ON documents
            WHEN NEW.name='notify-bot-profile' BEGIN
              UPDATE lifecycle_failpoint SET writes=writes+1;
              SELECT CASE WHEN (SELECT writes FROM lifecycle_failpoint)>1 THEN RAISE(ABORT,'synthetic publish failure') END;
            END;").unwrap();
        assert!(activate_lifecycle(store, &|| true).is_err());
        let committed = learning::lifecycle_state(store).unwrap().unwrap();
        assert_eq!(published_schema(store).unwrap(), SCHEMA);
        assert!(load(store).unwrap().unwrap().text_pending);
        assert!(!status(store).unwrap().profile_current);
        database
            .execute_batch(
                "DROP TRIGGER fail_lifecycle_publication; DROP TABLE lifecycle_failpoint;",
            )
            .unwrap();
        assert_eq!(activate_lifecycle(store, &|| true).unwrap(), committed);
        assert_eq!(published_schema(store).unwrap(), LIFECYCLE_SCHEMA);
        assert!(status(store).unwrap().profile_current);
        assert!(status(store).unwrap().text_data_current);
    }

    #[test]
    fn configuration_change_inside_activation_retires_the_original_plan() {
        let fixture = super::super::tests::configured("profile-lifecycle-cas");
        let store = &fixture.1;
        let checks = std::cell::Cell::new(0);
        let result = activate_lifecycle(store, &|| {
            checks.set(checks.get() + 1);
            if checks.get() == 3 {
                let mut config = crate::test_support::config("moved", 0);
                config.cluster.enabled = false;
                store
                    .write("config.json", serde_json::to_value(config).unwrap())
                    .unwrap();
            }
            true
        });
        assert!(checks.get() >= 3);
        assert!(result.is_err());
        assert!(learning::lifecycle_state(store).unwrap().is_none());
        assert_eq!(published_schema(store).unwrap(), SCHEMA);
    }
}
