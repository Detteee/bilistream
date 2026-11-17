use super::*;
use crate::notify::llm::knowledge;
#[cfg(test)]
use std::sync::Arc;

#[derive(Debug, Serialize)]
pub(crate) struct MemberReadiness {
    node: String,
    ready: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct Readiness {
    all_members_ready: bool,
    members: Vec<MemberReadiness>,
}

fn current_members(store: &Store) -> io::Result<Vec<MemberReadiness>> {
    let records = store.read_many(&[
        RECORD,
        "config.json",
        crate::cluster::membership::LOCAL_RECORD,
        crate::cluster::membership::MANIFEST_RECORD,
    ])?;
    current_members_from(&|name| Ok(records.get(name).cloned()))
}

/// Conversion can start while old data is fenced. It requires every committed
/// member to run the new reader; prior data's active schema is not readiness.
pub(crate) fn transition_members_ready(store: &Store) -> io::Result<bool> {
    if crate::cluster::membership::execution_hold(store)?.is_some() {
        return Ok(false);
    }
    let Some(document) = store.read("config.json")? else {
        return Ok(true);
    };
    let config: crate::config::Config =
        serde_json::from_value(document.value).map_err(|_| invalid())?;
    if !config.cluster.enabled {
        return Ok(true);
    }
    use crate::cluster::membership::{Manifest, MANIFEST_RECORD};
    let manifest: Manifest =
        serde_json::from_value(store.read(MANIFEST_RECORD)?.ok_or_else(invalid)?.value)
            .map_err(|_| invalid())?;
    manifest.validate()?;
    let state = crate::cluster::cluster_state_read();
    let now = crate::storage::now();
    Ok(manifest
        .members
        .iter()
        .filter(|member| member.node_id != config.cluster.node_id)
        .all(|member| {
            state.nodes.get(&member.node_id).is_some_and(|node| {
                node.notify_bot_profile_sync_version == Some(SUPPORTED_SCHEMA)
                    && node.health.healthy
                    && !node.health.stale
                    && !node.draining
                    && !node.network_unstable
                    && node.last_seen.is_some_and(|seen| {
                        now.saturating_sub(seen) <= config.cluster.failover_timeout_secs.max(1)
                    })
            })
        }))
}

fn current_members_from(
    read: &dyn Fn(&str) -> io::Result<Option<Document>>,
) -> io::Result<Vec<MemberReadiness>> {
    let local_profile = parse_meta(read(RECORD)?)?;
    let configuration: Option<crate::config::Config> = read("config.json")?
        .map(|document| serde_json::from_value(document.value).map_err(|_| invalid()))
        .transpose()?;
    let local_node = configuration
        .as_ref()
        .map_or("local", |config| config.cluster.node_id.as_str());
    let local = MemberReadiness {
        node: local_node.to_owned(),
        ready: true,
    };
    let Some(configuration) = configuration.filter(|configuration| configuration.cluster.enabled)
    else {
        return Ok(vec![local]);
    };
    use crate::cluster::membership::{
        Lifecycle, LocalState, Manifest, LOCAL_RECORD, MANIFEST_RECORD,
    };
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
        let protocol = node.and_then(|node| node.danmaku_bot_version);
        let ready = node.is_some_and(|node| {
            node.health.healthy
                && !node.health.stale
                && !node.draining
                && !node.network_unstable
                && node.last_seen.is_some_and(|seen| {
                    now.saturating_sub(seen) <= configuration.cluster.failover_timeout_secs.max(1)
                })
                && supported.is_some_and(|version| version >= SUPPORTED_SCHEMA)
                && profile.is_some_and(|profile| {
                    profile.profile_current
                        && profile.text_data_current
                        && profile.pending_revision.is_none()
                        && profile.schema == Some(SCHEMA)
                        && local_profile.as_ref().is_some_and(|local| {
                            profile.revision == local.stamp.revision
                                && profile.writer == local.stamp.writer
                        })
                })
                && matches!(protocol, Some(crate::danmaku_bot::PROTOCOL_VERSION))
        });
        result.push(MemberReadiness {
            node: node_id.clone(),
            ready,
        });
    }
    result.sort_by(|left, right| left.node.cmp(&right.node));
    Ok(result)
}

pub(crate) fn plugin_readiness(store: &Store) -> io::Result<Readiness> {
    let state = crate::notify::assistant_operations::state_in(
        &knowledge::open(store).map_err(|error| io::Error::other(error.to_string()))?,
    )
    .map_err(|error| io::Error::other(error.to_string()))?;
    let readiness = current_members(store);
    Ok(Readiness {
        all_members_ready: state.is_some()
            && readiness
                .as_ref()
                .is_ok_and(|members| members.iter().all(|member| member.ready)),
        members: readiness.unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn transition_requires_current_healthy_members() {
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
        snapshot.notify_bot_profile_sync_version = Some(SCHEMA);
        snapshot.notify_bot_profile = Some(profile);
        snapshot.danmaku_bot_version = Some(crate::danmaku_bot::PROTOCOL_VERSION);
        crate::cluster::cluster_state_write()
            .nodes
            .insert("ca".into(), snapshot.clone());
        assert!(transition_members_ready(&writer.1).unwrap());
        snapshot.notify_bot_profile_sync_version = Some(7);
        crate::cluster::cluster_state_write()
            .nodes
            .insert("ca".into(), snapshot.clone());
        assert!(!transition_members_ready(&writer.1).unwrap());
        snapshot.notify_bot_profile_sync_version = Some(SCHEMA);
        snapshot.last_seen = Some(now.saturating_sub(10_000));
        crate::cluster::cluster_state_write()
            .nodes
            .insert("ca".into(), snapshot.clone());
        assert!(!transition_members_ready(&writer.1).unwrap());
        snapshot.last_seen = Some(now);
        crate::cluster::cluster_state_write()
            .nodes
            .insert("ca".into(), snapshot);
        assert!(transition_members_ready(&writer.1).unwrap());
    }

    #[test]
    fn fresh_domains_stay_current_across_configuration_edits() {
        let fixture = super::super::tests::configured("profile-current-domains");
        let store = &fixture.1;
        assert_eq!(active_schema(store).unwrap(), SCHEMA);
        assert_eq!(load(store).unwrap().unwrap().schema, SCHEMA);
        let (mut config, revision) = store::load_config(store).unwrap();
        config.llm.reply_routes = vec![config::ModelRoute {
            provider_id: "p1".into(),
            model_id: "reply-model".into(),
        }];
        let revision = store::save_config(store, &config, revision).unwrap();
        config.llm.reply_routes.clear();
        store::save_config(store, &config, Some(revision)).unwrap();
        assert_eq!(load(store).unwrap().unwrap().schema, SCHEMA);
        assert!(status(store).unwrap().profile_current);
    }
}
