use super::*;
use crate::notify::llm::knowledge;

#[derive(Debug, Serialize)]
pub(crate) struct MemberReadiness {
    node: String,
    ready: bool,
    #[serde(skip)]
    separate_reviews: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct Readiness {
    all_members_ready: bool,
    members: Vec<MemberReadiness>,
}

fn current_members(store: &Store) -> io::Result<Vec<MemberReadiness>> {
    let mut records = store.read_many(&[
        RECORD,
        "config.json",
        crate::cluster::membership::LOCAL_RECORD,
        crate::cluster::membership::MANIFEST_RECORD,
    ])?;
    let local_profile = parse_meta(records.remove(RECORD))?;
    let configuration: Option<crate::config::Config> = records
        .remove("config.json")
        .map(|document| serde_json::from_value(document.value).map_err(|_| invalid()))
        .transpose()?;
    let local_node = configuration
        .as_ref()
        .map_or("local", |config| config.cluster.node_id.as_str());
    let local = MemberReadiness {
        node: local_node.to_owned(),
        ready: true,
        separate_reviews: true,
    };
    let Some(configuration) = configuration.filter(|configuration| configuration.cluster.enabled)
    else {
        return Ok(vec![local]);
    };
    use crate::cluster::membership::{
        Lifecycle, LocalState, Manifest, LOCAL_RECORD, MANIFEST_RECORD,
    };
    let local_state: LocalState =
        serde_json::from_value(records.remove(LOCAL_RECORD).ok_or_else(invalid)?.value)
            .map_err(|_| invalid())?;
    let manifest: Manifest =
        serde_json::from_value(records.remove(MANIFEST_RECORD).ok_or_else(invalid)?.value)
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
        let fresh = node.is_some_and(|node| {
            node.health.healthy
                && !node.health.stale
                && !node.draining
                && !node.network_unstable
                && node.last_seen.is_some_and(|seen| {
                    now.saturating_sub(seen) <= configuration.cluster.failover_timeout_secs.max(1)
                })
        });
        let ready = fresh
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
            && matches!(protocol, Some(crate::danmaku_bot::PROTOCOL_VERSION));
        result.push(MemberReadiness {
            node: node_id.clone(),
            ready,
            separate_reviews: fresh && node.is_some_and(|node| node.separate_historical_reviews),
        });
    }
    result.sort_by(|left, right| left.node.cmp(&right.node));
    Ok(result)
}

pub(crate) fn separate_historical_reviews(store: &Store) -> bool {
    current_members(store).is_ok_and(|members| members.iter().all(|member| member.separate_reviews))
}

pub(crate) fn plugin_readiness(store: &Store) -> io::Result<Readiness> {
    let state = crate::notify::assistant_operations::state_in(
        &knowledge::read(store).map_err(|error| io::Error::other(error.to_string()))?,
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
