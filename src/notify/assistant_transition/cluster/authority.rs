use super::super::*;
use crate::cluster::membership::{Lifecycle, LocalState, Manifest, LOCAL_RECORD, MANIFEST_RECORD};

pub(crate) fn local_node(store: &Store) -> io::Result<String> {
    Ok(store
        .read("config.json")?
        .and_then(|document| {
            document
                .value
                .pointer("/cluster/node_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .filter(|node| !node.is_empty())
        .unwrap_or_else(|| "local".into()))
}

pub(crate) fn enabled(store: &Store) -> io::Result<bool> {
    Ok(store.read("config.json")?.is_some_and(|document| {
        document
            .value
            .pointer("/cluster/enabled")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
    }))
}

pub(crate) fn manifest(store: &Store) -> io::Result<Manifest> {
    let manifest: Manifest =
        serde_json::from_value(store.read(MANIFEST_RECORD)?.ok_or_else(stale)?.value)
            .map_err(domain)?;
    manifest.validate()?;
    Ok(manifest)
}

pub(crate) fn writer(store: &Store) -> io::Result<String> {
    if let Some(held) = checkpoint(store)? {
        return Ok(held.plan.writer);
    }
    local_node(store)
}

pub(crate) fn check(store: &Store, source: &str) -> io::Result<()> {
    let records = store.read_many(&["config.json", LOCAL_RECORD, MANIFEST_RECORD])?;
    check_read(&|name| Ok(records.get(name).cloned()), source)
}

pub(crate) fn check_read(
    read: &dyn Fn(&str) -> io::Result<Option<Document>>,
    source: &str,
) -> io::Result<()> {
    if crate::cluster::membership::execution_hold_read(read)?.is_some() {
        return Err(stale());
    }
    let config: Option<crate::config::Config> = read("config.json")?
        .map(|document| serde_json::from_value(document.value).map_err(domain))
        .transpose()?;
    let Some(config) = config.filter(|config| config.cluster.enabled) else {
        let node = read("config.json")?
            .and_then(|document| {
                document
                    .value
                    .pointer("/cluster/node_id")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .filter(|node| !node.is_empty())
            .unwrap_or_else(|| "local".into());
        return if source == node { Ok(()) } else { Err(stale()) };
    };
    let local: LocalState =
        serde_json::from_value(read(LOCAL_RECORD)?.ok_or_else(stale)?.value).map_err(domain)?;
    let manifest: Manifest =
        serde_json::from_value(read(MANIFEST_RECORD)?.ok_or_else(stale)?.value).map_err(domain)?;
    manifest.validate()?;
    let configured = config
        .cluster
        .peers
        .iter()
        .map(|peer| peer.node_id.as_str())
        .chain(std::iter::once(config.cluster.node_id.as_str()))
        .collect::<std::collections::BTreeSet<_>>();
    let committed = manifest
        .members
        .iter()
        .map(|member| member.node_id.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    if local.lifecycle != Lifecycle::Managed
        || configured != committed
        || local.descriptor.as_ref().is_none_or(|descriptor| {
            descriptor.node_id != config.cluster.node_id
                || manifest.member(&descriptor.member_id) != Some(descriptor)
        })
        || !manifest
            .members
            .iter()
            .any(|member| member.node_id == source)
    {
        return Err(stale());
    }
    let digest = crate::notify::authority::read_digest(&config, crate::storage::now());
    if !digest.quorum
        || digest.owner.as_deref() != Some(source)
        || digest.handoff_pending
        || digest.owner_agreed != Some(true)
        || digest.local_draining
        || digest.local_fault_latched
    {
        return Err(stale());
    }
    if source == config.cluster.node_id {
        if digest.fence_block.is_some() || !crate::cluster::local_monitoring_allowed(&config) {
            return Err(stale());
        }
    } else if digest
        .node(source)
        .is_none_or(|node| !node.fresh || !node.healthy || node.stale || node.draining)
    {
        return Err(stale());
    }
    Ok(())
}
