use super::*;
use crate::cluster::{membership::Membership, peer_call};
use serde_json::Value;
use std::time::Duration;

async fn call(store: Arc<Store>, node: &str, source: &str, request: Request) -> io::Result<Reply> {
    call_authorized(store, node, source, request, Arc::new(|| true)).await
}

async fn call_authorized(
    store: Arc<Store>,
    node: &str,
    source: &str,
    request: Request,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
) -> io::Result<Reply> {
    if !current() {
        return Err(stale());
    }
    if node == authority::local_node(&store)? {
        let source = source.to_owned();
        return tokio::task::spawn_blocking(move || {
            handle_authorized(store, &source, request, current)
        })
        .await
        .map_err(domain)?;
    }
    let membership = Membership::new(store);
    let client = peer_call::peer_client()?;
    let body = serde_json::to_vec(&request).map_err(domain)?;
    if body.len() > REQUEST_BYTES {
        return Err(invalid("assistant_transition_request_capacity"));
    }
    let response = peer_call::send_ordinary_with(
        &membership,
        &client,
        node,
        peer_call::routes::ASSISTANT_TRANSITION,
        body,
        Duration::from_secs(30),
    )
    .await?;
    if response.status != 200 {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            format!("assistant_transition_peer_refused:{node}"),
        ));
    }
    serde_json::from_slice(&response.body).map_err(domain)
}

pub(crate) async fn preview(store: Arc<Store>) -> io::Result<Value> {
    let source = authority::local_node(&store)?;
    authority::check(&store, &source)?;
    if let Some(held) = checkpoint(&store)? {
        if held
            .batch
            .as_ref()
            .is_none_or(|batch| batch.seed.source != source)
        {
            return Err(stale());
        }
        return operator::status(&store);
    }
    let manifest = authority::manifest(&store)?;
    if manifest.members.len() > MAX_MEMBERS {
        return Err(invalid("assistant_transition_member_capacity"));
    }
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(domain)?;
    let seed = Seed {
        cluster_id: manifest.cluster_id,
        revision: manifest.revision,
        manifest_digest: manifest.digest,
        source: source.clone(),
        at: crate::storage::now(),
        initial_origin: random.iter().map(|byte| format!("{byte:02x}")).collect(),
    };
    let mut members = BTreeMap::new();
    let replies = futures_util::future::join_all(manifest.members.iter().map(|member| {
        call(
            Arc::clone(&store),
            &member.node_id,
            &source,
            Request::Inspect(seed.clone()),
        )
    }))
    .await;
    for (member, response) in manifest.members.iter().zip(replies) {
        let Reply::Inspection(inspection) = response? else {
            return Err(stale());
        };
        if inspection.node != member.node_id {
            return Err(stale());
        }
        members.insert(member.node_id.clone(), inspection);
    }
    let mut batch = Batch {
        id: String::new(),
        seed,
        members,
    };
    batch.id = batch_id(&batch);
    validate_batch(&store, &batch)?;
    let (plan, inspection) = inspect(&store, &batch.seed)?;
    if batch.members.get(&source) != Some(&inspection) {
        return Err(stale());
    }
    Ok(operator::view(&plan, "review", Some(batch)))
}

fn check_reply(batch: &Batch, node: &str, reply: Reply) -> io::Result<MemberState> {
    let Reply::State(state) = reply else {
        return Err(stale());
    };
    if state.node != node
        || state.batch_id != batch.id
        || batch
            .members
            .get(node)
            .is_none_or(|member| member.plan_id != state.plan_id)
    {
        return Err(stale());
    }
    Ok(state)
}

pub(crate) async fn apply(
    store: Arc<Store>,
    review: operator::Review,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
) -> io::Result<Value> {
    let epoch = crate::cluster::execution_epoch();
    let current: Arc<dyn Fn() -> bool + Send + Sync> =
        Arc::new(move || current() && crate::cluster::execution_epoch() == epoch);
    let batch = review.batch.ok_or_else(stale)?;
    let source = authority::local_node(&store)?;
    if source != batch.seed.source
        || review.plan_id != batch.members.get(&source).ok_or_else(stale)?.plan_id
        || review.created_at != batch.seed.at
        || !current()
    {
        return Err(stale());
    }
    validate_batch(&store, &batch)?;
    let held = checkpoint(&store)?;
    if held.is_none() && crate::storage::now().saturating_sub(batch.seed.at) > 15 * 60 {
        return Err(stale());
    }
    let nodes = batch.members.keys().cloned().collect::<Vec<_>>();
    let published = if let Some(certificate) = held.as_ref().and_then(|held| held.release.clone()) {
        if held
            .as_ref()
            .is_none_or(|held| held.batch.as_ref() != Some(&batch))
        {
            return Err(stale());
        }
        conversion_certificate(&batch, &certificate)?;
        certificate
    } else {
        prepare_release(Arc::clone(&store), &batch, &nodes, &current).await?
    };
    for node in nodes
        .iter()
        .filter(|node| **node != source)
        .chain(std::iter::once(&source))
    {
        if !current() {
            return Err(stale());
        }
        let state = check_reply(
            &batch,
            node,
            call_authorized(
                Arc::clone(&store),
                node,
                &source,
                Request::Release {
                    batch: batch.clone(),
                    published: published.clone(),
                },
                Arc::clone(&current),
            )
            .await?,
        )?;
        if state.stage != Stage::Complete || state.converted.as_ref() != published.get(node) {
            return Err(stale());
        }
    }
    operator::status(&store)
}

async fn prepare_release(
    store: Arc<Store>,
    batch: &Batch,
    nodes: &[String],
    current: &Arc<dyn Fn() -> bool + Send + Sync>,
) -> io::Result<BTreeMap<String, Converted>> {
    let source = &batch.seed.source;
    // Persist the source's review token before any follower mutation so every
    // partial attempt remains recoverable through the source's status route.
    for node in std::iter::once(source).chain(nodes.iter().filter(|node| *node != source)) {
        if !current() {
            return Err(stale());
        }
        check_reply(
            batch,
            node,
            call_authorized(
                Arc::clone(&store),
                node,
                source,
                Request::Begin(batch.clone()),
                Arc::clone(current),
            )
            .await?,
        )?;
    }
    let mut fenced = BTreeMap::new();
    for node in nodes {
        if !current() {
            return Err(stale());
        }
        let state = check_reply(
            batch,
            node,
            call_authorized(
                Arc::clone(&store),
                node,
                source,
                Request::Ready(batch.clone()),
                Arc::clone(current),
            )
            .await?,
        )?;
        if state.stage == Stage::Prepared {
            return Err(stale());
        }
        fenced.insert(node.clone(), state.plan_id);
    }
    let mut converted = BTreeMap::new();
    for node in nodes {
        if !current() {
            return Err(stale());
        }
        let state = check_reply(
            batch,
            node,
            call_authorized(
                Arc::clone(&store),
                node,
                source,
                Request::Convert {
                    batch: batch.clone(),
                    fenced: fenced.clone(),
                },
                Arc::clone(current),
            )
            .await?,
        )?;
        converted.insert(node.clone(), state.converted.ok_or_else(stale)?);
    }
    conversion_certificate(batch, &converted)?;
    let mut published = BTreeMap::new();
    for node in nodes
        .iter()
        .filter(|node| *node != source)
        .chain(std::iter::once(source))
    {
        if !current() {
            return Err(stale());
        }
        let state = check_reply(
            batch,
            node,
            call_authorized(
                Arc::clone(&store),
                node,
                source,
                Request::Finish {
                    batch: batch.clone(),
                    converted: converted.clone(),
                },
                Arc::clone(current),
            )
            .await?,
        )?;
        if state.stage != Stage::Published || state.converted.as_ref() != converted.get(node) {
            return Err(stale());
        }
        published.insert(node.clone(), state.converted.ok_or_else(stale)?);
    }
    conversion_certificate(batch, &published)?;
    if !current() {
        return Err(stale());
    }
    let state = check_reply(
        batch,
        source,
        call_authorized(
            store,
            source,
            source,
            Request::Commit {
                batch: batch.clone(),
                published: published.clone(),
            },
            Arc::clone(current),
        )
        .await?,
    )?;
    if state.stage != Stage::Published || state.converted.as_ref() != published.get(source) {
        return Err(stale());
    }
    Ok(published)
}
