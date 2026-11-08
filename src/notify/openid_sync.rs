//! Batch 1b: the admin openid between current members (contract
//! "Openid at rest and across nodes" and "Single writer").
//!
//! - The single writer pushes its sealed `notify-openid` record to every
//!   current member after a bind, a change or an unbind, retrying a member
//!   until it acks (`push_all`).
//! - A node that joins, restarts into a cluster or becomes the writer pulls
//!   once from every member (`pull_all`); an unbound member answers with an
//!   explicit `unbound` state and its revision, so stale copies lose.
//! - Receivers keep the greatest `(openid_revision, writer_node_id)`
//!   (`store::accept_copy`), so concurrent writes on two partition sides
//!   converge on one value.
//! - Everything runs within ONE membership revision: the member list and
//!   every call are checked against it, and the receiving route accepts
//!   only committed members of its own current revision. A removed node
//!   has no trust snapshot, so it can neither push nor pull, and it wiped
//!   its copy in the membership transaction that removed it.
//!
//! The value travels only on the signed peer routes below (HTTPS or the
//! authenticated loopback tunnel); logs say `openid=<set>`.

use super::store::{self, CopyOutcome, OpenidCopy};
use super::llm::knowledge::replication as text;
use crate::storage::Store;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::io;
use std::sync::Arc;
use std::time::Duration;

/// Rechecked inside the Store commit after an authenticated request has
/// waited on I/O. Membership removal/reconfiguration wins over the old copy.
#[derive(Clone)]
pub(crate) struct MemberGuard {
    manifest: Option<u64>,
    local: Option<u64>,
}

impl MemberGuard {
    pub(crate) fn capture(store: &Store, from: &str, revision: Option<u64>) -> io::Result<Self> {
        use crate::cluster::membership::{MANIFEST_RECORD, LOCAL_RECORD, Manifest};
        let records = store.read_many(&[MANIFEST_RECORD, LOCAL_RECORD])?;
        if let Some(doc) = records.get(MANIFEST_RECORD) {
            let manifest: Manifest = serde_json::from_value(doc.value.clone())
                .map_err(|_| io::Error::new(io::ErrorKind::PermissionDenied, "成员清单不可用"))?;
            if !manifest.members.iter().any(|member| member.node_id == from)
                || revision.is_some_and(|revision| revision != manifest.revision)
                || crate::cluster::membership::trust_snapshot(store)?.revisions != [manifest.revision]
            { return Err(io::Error::new(io::ErrorKind::PermissionDenied, "同步来源已不在当前成员清单")) }
        }
        Ok(Self {
            manifest: records.get(MANIFEST_RECORD).map(|doc| doc.revision),
            local: records.get(LOCAL_RECORD).map(|doc| doc.revision),
        })
    }

    pub(crate) fn check(&self, tx: &crate::storage::Transaction<'_>) -> io::Result<()> {
        if tx.read(crate::cluster::membership::MANIFEST_RECORD)?.map(|doc| doc.revision) != self.manifest
            || tx.read(crate::cluster::membership::LOCAL_RECORD)?.map(|doc| doc.revision) != self.local
        { return Err(io::Error::new(io::ErrorKind::WouldBlock, "成员版本已变化")) }
        Ok(())
    }
}

fn control_source_is_member(
    store: &Store,
    other_members: &[String],
    source: &str,
) -> io::Result<bool> {
    if let Some(doc) = store.read(crate::cluster::membership::MANIFEST_RECORD)? {
        let manifest: crate::cluster::membership::Manifest = serde_json::from_value(doc.value)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "成员清单不可用"))?;
        // PeerLink::members omits this installation. A peer may legitimately
        // relay our own last checkpoint after our process restarts.
        return Ok(manifest
            .members
            .iter()
            .any(|member| member.node_id == source));
    }
    Ok(other_members.iter().any(|member| member == source))
}

/// A peer call that did not land. No text: nothing from the peer is echoed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkError {
    Unreachable,
    Refused,
    /// The membership revision moved since the member list was read.
    MembershipChanged,
}

/// What a receiver answers to a push (never the value).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushAck {
    pub applied: bool,
    pub revision: u64,
}

impl From<CopyOutcome> for PushAck {
    fn from(outcome: CopyOutcome) -> Self {
        Self {
            applied: outcome.applied,
            revision: outcome.revision,
        }
    }
}

/// The member set of one membership revision and the calls into it.
// async_trait marks the boxed futures `#[must_use]` twice.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait PeerLink: Send + Sync {
    /// `(membership_revision, other member node ids)`. Fails when this node
    /// is not a current member or the membership is changing.
    fn members(&self) -> io::Result<(u64, Vec<String>)>;
    async fn push(
        &self,
        revision: u64,
        node: &str,
        copy: &OpenidCopy,
    ) -> Result<PushAck, LinkError>;
    async fn pull(&self, revision: u64, node: &str) -> Result<OpenidCopy, LinkError>;
    async fn text(
        &self,
        _revision: u64,
        _node: &str,
        _request: &TextRequest,
    ) -> Result<Vec<u8>, LinkError> {
        Err(LinkError::Refused)
    }
    /// Whether this node is in (or was removed from) a managed cluster.
    /// `false` on a single-node install: there is nobody to push to, so a
    /// bind or unbind skips the push quietly (R4-1).
    fn clustered(&self) -> bool {
        true
    }
    /// Addendum F rule 7: the peer's heartbeat advertises
    /// `credentials_sync`. Others get the copy without the set.
    fn credentials_sync(&self, _node: &str) -> bool {
        true
    }
    /// Watch-list cluster sync: the peer's heartbeat advertises `watch_sync`.
    /// Others get the copy without the follow list.
    fn watch_sync(&self, _node: &str) -> bool {
        true
    }
    /// Group roster + group follow list sync: the peer advertises
    /// `group_watch_sync`. Defaults off so older peers are never sent fields
    /// their `OpenidCopy` decoder rejects.
    fn group_watch_sync(&self, _node: &str) -> bool {
        false
    }
    fn bot_profile_sync(&self, _node: &str) -> bool {
        false
    }
    /// Addendum F rule 2: forward a credential save to the gateway holder.
    async fn forward(
        &self,
        _revision: u64,
        _node: &str,
        _save: &super::credentials::CredentialSave,
    ) -> Result<super::credentials::SaveOutcome, super::credentials::SaveError> {
        Err(super::credentials::SaveError::HolderUnreachable)
    }
}

/// Unbind is "retried until acked"; a member still offline after the last
/// attempt clears on its next pull.
#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    pub attempts: u32,
    pub first_delay: Duration,
    pub max_delay: Duration,
}

impl RetryPolicy {
    pub const PRODUCTION: RetryPolicy = RetryPolicy {
        attempts: 12,
        first_delay: Duration::from_secs(1),
        max_delay: Duration::from_secs(60),
    };

    fn delay(&self, attempt: u32) -> Duration {
        let factor = 1u32 << attempt.saturating_sub(1).min(16);
        self.first_delay.saturating_mul(factor).min(self.max_delay)
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PushReport {
    pub acked: Vec<String>,
    pub failed: Vec<String>,
}

/// Whether a `members()` failure means "the membership is changing right
/// now" (retry later) rather than "this node is not a member" (stop).
fn membership_changing(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::WouldBlock
}

/// Push the CURRENT local record to every member until each acks. Each
/// attempt re-reads the record (a newer write supersedes the one that
/// started the push) and the member list (a membership change restarts the
/// round on the new set; removed nodes are dropped, new ones added).
///
/// N1 (rev 4): while the membership is changing (`members()` fails with
/// `WouldBlock`, or a call answers `MembershipChanged`), the attempt is
/// spent waiting and the round goes on within the same attempt budget
/// (first push + 11 retries, 1-60 s backoff, about 6 minutes). The round
/// stops early only when this node is no longer a member. If the
/// membership never settles, the error is returned (never dropped) so the
/// caller logs it.
pub async fn push_all(
    store: &Arc<Store>,
    link: &dyn PeerLink,
    policy: RetryPolicy,
) -> io::Result<PushReport> {
    // `None` until a settled member list was read at least once.
    let mut pending: Option<Vec<String>> = None;
    let mut acked: Vec<String> = Vec::new();
    for attempt in 0..policy.attempts.max(1) {
        if attempt > 0 {
            if pending.as_ref().is_some_and(Vec::is_empty) {
                break;
            }
            tokio::time::sleep(policy.delay(attempt)).await;
        }
        // Every attempt works on the member list of its own revision:
        // removed nodes drop out, joined ones are added, acks are kept.
        let (revision, members) = match link.members() {
            Ok(list) => list,
            // Changing: wait for the next attempt on the same budget.
            Err(error) if membership_changing(&error) => continue,
            // No longer a member: stop; nothing may be sent.
            Err(error) => return Err(error),
        };
        acked.retain(|node| members.contains(node));
        let targets: Vec<String> = members
            .into_iter()
            .filter(|node| !acked.contains(node))
            .collect();
        if targets.is_empty() {
            pending = Some(targets);
            break;
        }
        let copy = blocking(store, store::export_copy).await?;
        let mut still = Vec::new();
        for node in targets {
            let mut plain = copy.clone();
            if plain.credentials.is_some() && !link.credentials_sync(&node) {
                plain.credentials = None;
            }
            if plain.watch.is_some() && !link.watch_sync(&node) {
                plain.watch = None;
            }
            if !link.group_watch_sync(&node) {
                plain.group_watch = None;
                plain.groups = None;
            }
            if !link.bot_profile_sync(&node) {
                plain.bot_profile = None;
                plain.bot_control = None;
            }
            match link.push(revision, &node, &plain).await {
                Ok(_) => acked.push(node),
                // Includes `MembershipChanged`: the next attempt re-reads.
                Err(_) => still.push(node),
            }
        }
        pending = Some(still);
    }
    let Some(failed) = pending else {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "成员版本在全部重试期间都在变化",
        ));
    };
    Ok(PushReport { acked, failed })
}

/// Pull from every member until the membership revision moves, keeping the
/// greatest copy. Returns whether the local record changed.
pub async fn pull_all(store: &Arc<Store>, link: &dyn PeerLink) -> io::Result<bool> {
    let (revision, members) = link.members()?;
    let mut changed = false;
    for node in members {
        // One unreachable member must not stop the others, but it must also
        // not vanish: the next pass is ten minutes away.
        let copy = match link.pull(revision, &node).await {
            Ok(copy) => copy,
            // The revision moved, so every remaining pull would fail alike.
            Err(LinkError::MembershipChanged) => {
                tracing::debug!("QQ 通知管理员 openid 拉取中止：成员版本已变化；下一轮重读成员");
                break;
            }
            Err(error) => {
                tracing::debug!("QQ 通知管理员 openid 副本拉取失败：{node}；{error:?}");
                continue;
            }
        };
        let incoming = copy.clone();
        if let Some(control) = &copy.bot_control {
            if !control_source_is_member(store, &link.members()?.1, &control.source)? {
                continue;
            }
        }
        let guard = MemberGuard::capture(store, &node, Some(revision))?;
        match blocking(store, move |store| store::accept_copy_guarded(store, &incoming, guard)).await {
            Ok(outcome) => changed |= outcome.applied,
            // An invalid copy from one member does not stop the others.
            Err(error) => {
                tracing::warn!("QQ 通知管理员 openid 副本被拒：{node}；{:?}", error.kind())
            }
        }
        if let Some(profile) = &copy.bot_profile {
            match tokio::time::timeout(
                Duration::from_secs(120),
                catch_up_text(store, link, revision, &node, profile),
            )
            .await
            {
                Ok(Ok(applied)) => changed |= applied,
                Ok(Err(error)) => tracing::debug!("QQ 机器人文字同步等待重试：{:?}", error.kind()),
                Err(_) => tracing::debug!("QQ 机器人文字同步等待重试：本轮总时限已到"),
            }
        }
        if let Some(control) = copy.bot_control.clone() {
            let guard = MemberGuard::capture(store, &node, Some(revision))?;
            changed |= blocking(store, move |store| {
                store.transaction(move |tx| {
                    guard.check(tx)?;
                    super::bot_control::accept_tx(tx, &control)
                })
            })
            .await?;
        }
    }
    Ok(changed)
}

async fn blocking<T, F>(store: &Arc<Store>, work: F) -> io::Result<T>
where
    T: Send + 'static,
    F: FnOnce(&Store) -> io::Result<T> + Send + 'static,
{
    let store = Arc::clone(store);
    tokio::task::spawn_blocking(move || work(&store))
        .await
        .map_err(|_| io::Error::other("机器人同步工作未完成"))?
}

/// Both operations are signed POST bodies. No corpus cursor or identity is
/// smuggled through an unsigned query parameter.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum TextRequest {
    Manifest {
        stamp: super::bot_profile::Stamp,
        receipt: String,
        after: Option<String>,
    },
    Body {
        stamp: super::bot_profile::Stamp,
        receipt: String,
        id: String,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "page",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum TextReply {
    Manifest(text::ManifestPage),
    Body(text::Body),
}

pub(crate) fn serve_text(store: &Store, request: &TextRequest) -> io::Result<serde_json::Value> {
    let _publication = text::publication(store)?;
    let (stamp, receipt) = match request {
        TextRequest::Manifest { stamp, receipt, .. } | TextRequest::Body { stamp, receipt, .. } => (stamp, receipt),
    };
    let meta = super::bot_profile::load(store)?;
    if meta.is_none_or(|meta| meta.stamp != *stamp || meta.knowledge_receipt != *receipt || meta.text_pending)
        || !super::bot_profile::valid_receipt(receipt) || text::receipt(store)? != *receipt
    {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "机器人文字副本已变化",
        ));
    }
    let reply = match request {
        TextRequest::Manifest { after, .. } => TextReply::Manifest(text::manifest(store, receipt, after.as_deref())?),
        TextRequest::Body { id, .. } => TextReply::Body(text::body(store, receipt, id)?),
    };
    serde_json::to_value(reply).map_err(|_| io::Error::other("机器人文字副本无法读取"))
}

async fn catch_up_text(
    store: &Arc<Store>,
    link: &dyn PeerLink,
    revision: u64,
    node: &str,
    profile: &super::bot_profile::Copy,
) -> io::Result<bool> {
    let stamp = profile.meta.stamp.clone();
    let receipt = profile.meta.knowledge_receipt.clone();
    let start_stamp = stamp.clone();
    let start_receipt = receipt.clone();
    let begun = blocking(store, move |store| {
        let _publication = text::publication(store)?;
        if !super::bot_profile::pending_is(store, &start_stamp)? { return Ok(false) }
        text::begin(store, &start_receipt)?;
        Ok(true)
    }).await?;
    if !begun { return Ok(false) }
    let mut after = None;
    loop {
        let request = TextRequest::Manifest { stamp: stamp.clone(), receipt: receipt.clone(), after: after.clone() };
        let bytes = link.text(revision, node, &request).await.map_err(|_| io::Error::other("机器人文字副本暂不可用"))?;
        let TextReply::Manifest(page) = open(&bytes).map_err(|_| io::Error::other("机器人文字副本格式无效"))? else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "机器人文字副本格式无效"));
        };
        if page.receipt != receipt || page.after != after || page.entries.iter().any(|entry| !profile.contains_scope(&entry.meta.scope)) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "机器人文字副本范围无效"));
        }
        let complete = page.complete;
        let next = page.entries.last().map(|entry| entry.meta.id.clone());
        if !complete && (next.is_none() || next <= after) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "机器人文字副本分页无效",
            ));
        }
        let page_stamp = stamp.clone();
        let missing = blocking(store, move |store| {
            let _publication = text::publication(store)?;
            if !super::bot_profile::pending_is(store, &page_stamp)? { return Err(io::Error::new(io::ErrorKind::WouldBlock, "机器人配置副本已变化")) }
            text::stage_manifest(store, &page)
        })
        .await?;
        for id in missing {
            let request = TextRequest::Body { stamp: stamp.clone(), receipt: receipt.clone(), id: id.clone() };
            let bytes = link.text(revision, node, &request).await.map_err(|_| io::Error::other("机器人文字副本暂不可用"))?;
            let TextReply::Body(body) = open(&bytes).map_err(|_| io::Error::other("机器人文字副本格式无效"))? else {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "机器人文字副本格式无效"));
            };
            if body.receipt != receipt || body.id != id { return Err(io::Error::new(io::ErrorKind::InvalidData, "机器人文字副本标识无效")) }
            blocking(store, move |store| text::stage_body(store, &body)).await?;
        }
        if complete { break }
        after = next;
    }
    if link.members()?.0 != revision { return Err(io::Error::new(io::ErrorKind::WouldBlock, "成员版本已变化")) }
    let membership_revision = store.revision(crate::cluster::membership::MANIFEST_RECORD)?;
    let local_revision = store.revision(crate::cluster::membership::LOCAL_RECORD)?;
    let final_stamp = stamp;
    blocking(store, move |store| {
        {
            let _publication = text::publication(store)?;
            if !super::bot_profile::pending_is(store, &final_stamp)? { return Ok(false) }
            if store.revision(crate::cluster::membership::MANIFEST_RECORD)? != membership_revision
                || store.revision(crate::cluster::membership::LOCAL_RECORD)? != local_revision
                || (membership_revision.is_some() && crate::cluster::membership::trust_snapshot(store)?.revisions != [revision])
            { return Err(io::Error::new(io::ErrorKind::WouldBlock, "成员版本已变化")) }
            text::apply_locked(store, &receipt)?;
        }
        super::bot_profile::finish_pending_at(store, Some((membership_revision, local_revision)))
    })
    .await
}

/// Why the receiving side refused (HTTP status for the peer route).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServeRefusal {
    /// Not a committed member of this node's current revision (403).
    NotMember,
    /// Malformed or invalid copy (400).
    Invalid,
    /// Store failure (500).
    Store,
}

fn check_member(from: &str, members: &[String]) -> Result<(), ServeRefusal> {
    if from.is_empty() || !members.iter().any(|member| member == from) {
        return Err(ServeRefusal::NotMember);
    }
    Ok(())
}

/// The push receiver. `members` are the node ids of this node's current
/// membership revision (the signed router already refused anyone else).
pub fn serve_push(
    store: &Store,
    from: &str,
    members: &[String],
    body: &[u8],
) -> Result<PushAck, ServeRefusal> {
    let guard = MemberGuard::capture(store, from, None).map_err(|_| ServeRefusal::NotMember)?;
    serve_push_guarded(store, from, members, body, guard)
}

pub(crate) fn serve_push_guarded(
    store: &Store,
    from: &str,
    members: &[String],
    body: &[u8],
    guard: MemberGuard,
) -> Result<PushAck, ServeRefusal> {
    check_member(from, members)?;
    if body.len() > super::bot_profile::WIRE_LIMIT { return Err(ServeRefusal::Invalid) }
    let copy: OpenidCopy = serde_json::from_slice(body).map_err(|_| ServeRefusal::Invalid)?;
    if copy
        .bot_control
        .as_ref()
        .is_some_and(|control| !members.contains(&control.source))
    {
        return Err(ServeRefusal::NotMember);
    }
    store::accept_copy_guarded(store, &copy, guard)
        .map(PushAck::from)
        .map_err(|error| match error.kind() {
            io::ErrorKind::InvalidData => ServeRefusal::Invalid,
            _ => ServeRefusal::Store,
        })
}

/// The pull receiver: this node's record, `unbound` included.
pub fn serve_pull(
    store: &Store,
    from: &str,
    members: &[String],
    credentials_sync: bool,
    watch_sync: bool,
    group_watch_sync: bool,
    bot_profile_sync: bool,
) -> Result<OpenidCopy, ServeRefusal> {
    serve_pull_with_profile(
        store,
        from,
        members,
        credentials_sync,
        watch_sync,
        group_watch_sync,
        |_| bot_profile_sync,
    )
}

pub(crate) fn serve_pull_with_profile(
    store: &Store,
    from: &str,
    members: &[String],
    credentials_sync: bool,
    watch_sync: bool,
    group_watch_sync: bool,
    bot_profile_sync: impl FnOnce(u8) -> bool,
) -> Result<OpenidCopy, ServeRefusal> {
    check_member(from, members)?;
    let exported = store::export_copy_with_schema(store).map_err(|_| ServeRefusal::Store)?;
    let bot_profile_sync = bot_profile_sync(exported.bot_profile_schema);
    let mut copy = exported.copy;
    if !credentials_sync {
        // The same capability projection as push: old peers reject unknown
        // fields and must never receive an AppSecret they cannot sync.
        copy.credentials = None;
    }
    if !watch_sync {
        copy.watch = None;
    }
    if !group_watch_sync {
        copy.group_watch = None;
        copy.groups = None;
    }
    if !bot_profile_sync {
        copy.bot_profile = None;
        copy.bot_control = None;
    }
    Ok(copy)
}

pub fn peer_supports_credentials(node: &str) -> bool {
    crate::cluster::cluster_state_read()
        .nodes
        .get(node)
        .and_then(|status| status.notify_credentials_sync)
        .unwrap_or(false)
}

pub fn peer_supports_bot_profile(node: &str, required_schema: u8) -> bool {
    crate::cluster::cluster_state_read()
        .nodes
        .get(node)
        .and_then(|status| status.notify_bot_profile_sync_version)
        .is_some_and(|version| version >= required_schema)
}

/// The authenticated pull header covers a just-upgraded peer whose new
/// heartbeat has not arrived. Version 1 is the retired preset policy.
pub fn pull_sends_bot_profile(
    advertised: bool,
    request_version: Option<&str>,
    required_schema: u8,
) -> bool {
    advertised
        || request_version
            .and_then(|version| version.parse::<u8>().ok())
            .is_some_and(|version| version >= required_schema)
}

pub fn peer_supports_group_watch(node: &str) -> bool {
    crate::cluster::cluster_state_read()
        .nodes
        .get(node)
        .and_then(|status| status.notify_group_watch_sync)
        .unwrap_or(false)
}

pub fn peer_supports_watch(node: &str) -> bool {
    crate::cluster::cluster_state_read()
        .nodes
        .get(node)
        .and_then(|status| status.notify_watch_sync)
        .unwrap_or(false)
}

/// Include the follow list on a pull when the peer heartbeat advertises
/// `watch_sync`, or when the pull request itself does. A restart often pulls
/// before either side has seen the other's heartbeat. Older peers send
/// neither, so the field stays off their copy.
pub fn pull_sends_watch(advertised: bool, request_flag: Option<&str>) -> bool {
    advertised || request_flag == Some("1")
}

/// Same for the group fields: a pre-group build never sends this header.
pub fn pull_sends_group_watch(advertised: bool, request_flag: Option<&str>) -> bool {
    advertised || request_flag == Some("1")
}

/// Addendum C transport rule, sending side: the openid goes to a member
/// only over HTTPS, or plain HTTP to a loopback host on this machine
/// (`127.0.0.0/8`, `::1`, `localhost`; e.g. the authenticated tunnel).
/// Plain HTTP to any remote address is refused.
pub fn outbound_transport_allowed(api_url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(api_url) else {
        return false;
    };
    match url.scheme() {
        "https" => true,
        "http" => match url.host_str() {
            Some(host) if host.eq_ignore_ascii_case("localhost") => true,
            Some(host) => host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback()),
            None => false,
        },
        _ => false,
    }
}

/// Receiving side (Architect ruling, rev 2): the socket address is not
/// checked. `PeerEndpoint::parse` already limits members to HTTPS or plain
/// HTTP through an authenticated same-host tunnel, and every request is
/// signed, so a TLS proxy on another machine is fine. Any request with
/// `X-Forwarded-Proto: http` is rejected, whatever `X-Forwarded-For` says.
/// That header is advisory only, not a security boundary
/// (`X-Forwarded-Proto: http` with a non-loopback or missing
/// `X-Forwarded-For`).
pub fn inbound_transport_allowed(headers: &axum::http::HeaderMap) -> bool {
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_ascii_lowercase());
    // Forwarded headers never let a request through (rev 3).
    proto.as_deref() != Some("http")
}

/// Node ids of the committed manifest, only while this node is a current
/// member of it (`trust_snapshot`).
pub fn current_members(store: &Arc<Store>) -> io::Result<(u64, Vec<String>)> {
    use crate::cluster::membership::{trust_snapshot, Membership};
    let trust = trust_snapshot(store)?;
    let manifest = Membership::new(Arc::clone(store))
        .manifest()?
        .filter(|m| trust.revisions == [m.revision] && m.cluster_id == trust.cluster_id)
        .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "成员版本正在变化"))?;
    Ok((
        manifest.revision,
        manifest.members.into_iter().map(|m| m.node_id).collect(),
    ))
}

/// The production link: signed ordinary peer calls resolved from the
/// committed manifest, one revision at a time.
pub struct SignedLink {
    store: Arc<Store>,
    local: String,
    timeout: Duration,
}

impl SignedLink {
    pub fn new(store: Arc<Store>, local: String) -> Self {
        Self {
            store,
            local,
            timeout: Duration::from_secs(10),
        }
    }

    async fn call(
        &self,
        revision: u64,
        node: &str,
        route: crate::cluster::peer_auth::RoutePolicy,
        body: Vec<u8>,
    ) -> Result<Vec<u8>, LinkError> {
        let (status, body) = self.call_status(revision, node, route, body).await?;
        if !(200..300).contains(&status) {
            return Err(LinkError::Refused);
        }
        Ok(body)
    }

    async fn call_status(
        &self,
        revision: u64,
        node: &str,
        route: crate::cluster::peer_auth::RoutePolicy,
        body: Vec<u8>,
    ) -> Result<(u16, Vec<u8>), LinkError> {
        self.send(revision, node, route, body)
            .await
            .map_err(SendFailure::link_error)
    }

    /// One signed call, with the reason a call did not get an answer kept
    /// apart (no text, no address, no body).
    async fn send(
        &self,
        revision: u64,
        node: &str,
        route: crate::cluster::peer_auth::RoutePolicy,
        body: Vec<u8>,
    ) -> Result<(u16, Vec<u8>), SendFailure> {
        let (now, _) = current_members(&self.store).map_err(|_| SendFailure::MembershipChanged)?;
        if now != revision {
            return Err(SendFailure::MembershipChanged);
        }
        if route.validate().is_err() {
            // `sign_request` would refuse it: nothing can be sent.
            return Err(SendFailure::RouteInvalid);
        }
        if body.len() > route.max_request_bytes {
            return Err(SendFailure::TooLarge);
        }
        let membership = crate::cluster::membership::Membership::new(Arc::clone(&self.store));
        let member = membership
            .manifest()
            .ok()
            .flatten()
            .and_then(|m| m.members.into_iter().find(|m| m.node_id == node))
            .ok_or(SendFailure::NotInManifest)?;
        if !outbound_transport_allowed(&member.api_url) {
            // Never put the openid on plain HTTP to a remote address.
            return Err(SendFailure::Transport);
        }
        let client = crate::cluster::peer_call::peer_client().map_err(|_| SendFailure::Client)?;
        let response = crate::cluster::peer_call::send_ordinary_with(
            &membership,
            &client,
            node,
            route,
            body,
            self.timeout,
        )
        .await
        .map_err(|error| SendFailure::from_io(&error))?;
        Ok((response.status, response.body))
    }
}

/// Why a signed call got no usable answer. Kinds only: the warn line and
/// the panel code are built from these, never from peer or error text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SendFailure {
    /// The local member list is unreadable or moved since it was read.
    MembershipChanged,
    /// The node is not in this node's committed manifest.
    NotInManifest,
    /// Addendum C: the member address is plain HTTP to a remote host.
    Transport,
    /// The body is over the route's request cap.
    TooLarge,
    /// The route itself cannot be signed (method or path outside the
    /// signed-route rules).
    RouteInvalid,
    /// The peer client could not be built.
    Client,
    /// The connection to the holder could not be opened: nothing was sent.
    NotConnected,
    /// Timeout, a broken exchange, or an upstream gateway error (502-504,
    /// 52x; its status when known): the holder may have received it.
    Unreachable(Option<u16>),
    /// An unsigned refusal before any handler ran (bad signature, stale
    /// revision, unknown member, replay): the HTTP status when known.
    Unsigned(Option<u16>),
    /// An answer that failed the response signature, size or type checks.
    BadReply,
}

impl SendFailure {
    fn from_io(error: &io::Error) -> Self {
        let status = crate::cluster::peer_auth::unsigned_status(error);
        match error.kind() {
            io::ErrorKind::WouldBlock => SendFailure::MembershipChanged,
            io::ErrorKind::NotFound => SendFailure::NotInManifest,
            io::ErrorKind::ConnectionRefused => SendFailure::NotConnected,
            io::ErrorKind::TimedOut | io::ErrorKind::ConnectionAborted | io::ErrorKind::Other => {
                SendFailure::Unreachable(status)
            }
            io::ErrorKind::PermissionDenied if status.is_some() => SendFailure::Unsigned(status),
            _ => SendFailure::BadReply,
        }
    }

    /// The coarse kind the push and pull paths have always used.
    fn link_error(self) -> LinkError {
        match self {
            SendFailure::MembershipChanged => LinkError::MembershipChanged,
            SendFailure::Unreachable(_) | SendFailure::NotConnected | SendFailure::Client => {
                LinkError::Unreachable
            }
            _ => LinkError::Refused,
        }
    }

    pub(crate) fn kind(self) -> &'static str {
        match self {
            SendFailure::MembershipChanged => "membership_changed",
            SendFailure::NotInManifest => "holder_not_in_manifest",
            SendFailure::Transport => "transport_refused",
            SendFailure::TooLarge => "request_too_large",
            SendFailure::RouteInvalid => "route_invalid",
            SendFailure::Client => "client_unavailable",
            SendFailure::Unreachable(_) => "unreachable",
            SendFailure::NotConnected => "not_connected",
            SendFailure::Unsigned(_) => "unsigned_refusal",
            SendFailure::BadReply => "bad_reply",
        }
    }

    fn status(self) -> Option<u16> {
        match self {
            SendFailure::Unsigned(status) | SendFailure::Unreachable(status) => status,
            _ => None,
        }
    }

    /// The panel-facing error for a forwarded save that got no answer.
    pub(crate) fn save_error(self) -> super::credentials::SaveError {
        use super::credentials::SaveError;
        match self {
            SendFailure::MembershipChanged => SaveError::MembershipChanging,
            SendFailure::NotInManifest
            | SendFailure::Transport
            | SendFailure::TooLarge
            | SendFailure::RouteInvalid
            | SendFailure::Client => SaveError::ForwardRefused,
            SendFailure::Unreachable(_) => SaveError::HolderUnreachable,
            SendFailure::NotConnected => SaveError::HolderNotConnected,
            SendFailure::Unsigned(status) => SaveError::HolderRefused {
                status: status.unwrap_or(0),
            },
            SendFailure::BadReply => SaveError::HolderBadReply,
        }
    }
}

/// Route name for the forward warn lines (never the URL).
const FORWARD_ROUTE: &str = "notify_credentials_save";

/// One value-free line per forwarded save that did not commit: the holder's
/// node id, the route name, the error kind and the HTTP status if any.
pub(crate) fn log_forward_failure(node: &str, kind: &str, status: Option<u16>) {
    match status {
        Some(status) => tracing::warn!(
            "QQ 通知设置转发到节点 {node} 未保存：route={FORWARD_ROUTE} kind={kind} status={status}"
        ),
        None => {
            tracing::warn!("QQ 通知设置转发到节点 {node} 未保存：route={FORWARD_ROUTE} kind={kind}")
        }
    }
}

/// A forwarded save's answer. 2xx carries the outcome. Any other status
/// passes the holder's own fixed code through (`credentials_conflict`,
/// `watch_conflict`, `credentials_holder_moved`, `base_watch_revision_required`,
/// `credentials_invalid`, `credentials_store`). A 409 or 400 without a known
/// code keeps its old meaning; anything else is `credentials_holder_refused`
/// with the status. A 2xx that does not parse is `credentials_holder_bad_reply`.
/// Nothing is applied locally either way.
pub(crate) fn forward_reply(
    status: u16,
    body: &[u8],
) -> Result<super::credentials::SaveOutcome, super::credentials::SaveError> {
    use super::credentials::SaveError;
    #[derive(Deserialize)]
    struct Reply {
        data: Option<serde_json::Value>,
    }
    let data = serde_json::from_slice::<Reply>(body)
        .ok()
        .and_then(|reply| reply.data);
    if (200..300).contains(&status) {
        return data
            .and_then(|data| serde_json::from_value(data).ok())
            .ok_or(SaveError::HolderBadReply);
    }
    let field = |name: &str| {
        data.as_ref()
            .and_then(|d| d.get(name))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
    };
    let code = data
        .as_ref()
        .and_then(|d| d.get("code"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    Err(match (code, status) {
        ("credentials_conflict", _) => SaveError::Conflict {
            current: field("current_generation"),
        },
        ("watch_conflict", _) => SaveError::WatchConflict {
            list: crate::notify::watch_sync::List::Private,
            current: field("current_revision"),
        },
        ("group_watch_conflict", _) => SaveError::WatchConflict {
            list: crate::notify::watch_sync::List::Group,
            current: field("current_revision"),
        },
        ("credentials_holder_moved", _) => SaveError::HolderMoved,
        ("base_watch_revision_required", _) => SaveError::WatchBaseRequired,
        ("credentials_invalid", _) => SaveError::Invalid,
        ("credentials_store", _) => SaveError::Store,
        (_, 409) => SaveError::HolderMoved,
        (_, 400) => SaveError::Invalid,
        (_, status) => SaveError::HolderRefused { status },
    })
}

#[derive(Deserialize)]
struct Envelope<T> {
    success: bool,
    data: Option<T>,
}

fn open<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, LinkError> {
    let envelope: Envelope<T> = serde_json::from_slice(body).map_err(|_| LinkError::Refused)?;
    match envelope {
        Envelope {
            success: true,
            data: Some(data),
        } => Ok(data),
        _ => Err(LinkError::Refused),
    }
}

#[async_trait]
impl PeerLink for SignedLink {
    fn clustered(&self) -> bool {
        use crate::cluster::membership::{Lifecycle, Membership};
        // Managed: push. Left: push_all stops with the "removed" warning.
        // Standalone and the pre-join states have no members at all.
        Membership::new(Arc::clone(&self.store))
            .local()
            .is_ok_and(|local| matches!(local.lifecycle, Lifecycle::Managed | Lifecycle::Left))
    }

    fn members(&self) -> io::Result<(u64, Vec<String>)> {
        let (revision, members) = current_members(&self.store)?;
        Ok((
            revision,
            members
                .into_iter()
                .filter(|node| *node != self.local)
                .collect(),
        ))
    }

    async fn push(
        &self,
        revision: u64,
        node: &str,
        copy: &OpenidCopy,
    ) -> Result<PushAck, LinkError> {
        let body =
            zeroize::Zeroizing::new(serde_json::to_vec(copy).map_err(|_| LinkError::Refused)?);
        let reply = self
            .call(
                revision,
                node,
                crate::cluster::peer_call::routes::NOTIFY_OPENID_PUSH,
                body.to_vec(),
            )
            .await?;
        open(&reply)
    }

    fn credentials_sync(&self, node: &str) -> bool {
        peer_supports_credentials(node)
    }

    fn watch_sync(&self, node: &str) -> bool {
        peer_supports_watch(node)
    }

    fn group_watch_sync(&self, node: &str) -> bool {
        peer_supports_group_watch(node)
    }
    fn bot_profile_sync(&self, node: &str) -> bool {
        super::bot_profile::published_schema(&self.store)
            .is_ok_and(|schema| peer_supports_bot_profile(node, schema))
    }

    async fn forward(
        &self,
        revision: u64,
        node: &str,
        save: &super::credentials::CredentialSave,
    ) -> Result<super::credentials::SaveOutcome, super::credentials::SaveError> {
        use super::credentials::SaveError;
        let body =
            zeroize::Zeroizing::new(serde_json::to_vec(save).map_err(|_| SaveError::Invalid)?);
        let (status, reply) = match self
            .send(
                revision,
                node,
                crate::cluster::peer_call::routes::NOTIFY_CREDENTIALS_SAVE,
                body.to_vec(),
            )
            .await
        {
            Ok(answer) => answer,
            Err(failure) => {
                log_forward_failure(node, failure.kind(), failure.status());
                return Err(failure.save_error());
            }
        };
        let result = forward_reply(status, &reply);
        if let Err(error) = &result {
            log_forward_failure(node, error.code(), Some(status));
        }
        result
    }

    async fn pull(&self, revision: u64, node: &str) -> Result<OpenidCopy, LinkError> {
        let reply = zeroize::Zeroizing::new(
            self.call(
                revision,
                node,
                crate::cluster::peer_call::routes::NOTIFY_OPENID_PULL,
                Vec::new(),
            )
            .await?,
        );
        open(&reply)
    }
    async fn text(
        &self,
        revision: u64,
        node: &str,
        request: &TextRequest,
    ) -> Result<Vec<u8>, LinkError> {
        let body = serde_json::to_vec(request).map_err(|_| LinkError::Refused)?;
        self.call(
            revision,
            node,
            crate::cluster::peer_call::routes::NOTIFY_BOT_TEXT,
            body,
        )
        .await
    }
}

/// N2 (rev 4): at most one push round runs per process, and at most one
/// follow-up is owed. A bind or unbind during a round only sets the
/// "push again" flag; however many arrive, they merge into ONE follow-up
/// round, which re-reads the record and so sends the latest state.
#[derive(Debug, Default)]
pub struct PushCoalescer {
    state: std::sync::Mutex<CoalescerState>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct CoalescerState {
    running: bool,
    again: bool,
}

impl PushCoalescer {
    pub const fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(CoalescerState {
                running: false,
                again: false,
            }),
        }
    }

    /// A push is wanted. `true`: the caller starts the round loop. `false`:
    /// a round is running and will run once more after it.
    pub fn request(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.running {
            state.again = true;
            false
        } else {
            state.running = true;
            state.again = false;
            true
        }
    }

    /// A round ended. `true`: run one more (the flag was set, and is now
    /// cleared). `false`: the loop is done and the next request starts one.
    pub fn finish_round(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.again {
            state.again = false;
            true
        } else {
            state.running = false;
            false
        }
    }

    /// Run rounds until no follow-up is owed. Call only after `request()`
    /// returned `true`.
    ///
    /// F2 (Clerk, 1b gate): a round that panics is caught. The "push again"
    /// flag set during it is kept, and a new round starts right away, so a
    /// bind/unbind/credential save that arrived meanwhile is still pushed.
    /// Without the flag the loop ends and the next request starts a new
    /// one. If the task itself is cancelled, the guard clears both flags.
    pub async fn drive<F, Fut>(&self, mut round: F)
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        let mut guard = RunningGuard {
            coalescer: self,
            armed: true,
        };
        loop {
            let caught =
                futures_util::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(round())).await;
            if caught.is_err() {
                tracing::warn!("QQ 通知同步本轮异常结束，有待推送的变更时会立即重新推送");
            }
            if !self.finish_round() {
                // finish_round already cleared `running`; a new loop may
                // start right away, so the guard must not touch it again.
                guard.armed = false;
                break;
            }
        }
    }
}

struct RunningGuard<'a> {
    coalescer: &'a PushCoalescer,
    armed: bool,
}

impl Drop for RunningGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let mut state = self
                .coalescer
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            state.running = false;
            state.again = false;
        }
    }
}

static PUSH_COALESCER: PushCoalescer = PushCoalescer::new();

/// Log one round's outcome. Node ids and an error kind only; never the
/// openid and never peer text.
fn log_round(result: &io::Result<PushReport>) {
    match result {
        Ok(report) if report.failed.is_empty() => {
            if !report.acked.is_empty() {
                tracing::info!(
                    "QQ 通知管理员 openid 已同步到 {} 个节点 (openid=<set>)",
                    report.acked.len()
                );
            }
        }
        Ok(report) => tracing::warn!(
            "QQ 通知管理员 openid 未能同步到节点 {}，它们会在下次拉取时更新",
            report.failed.join(", ")
        ),
        Err(error) if membership_changing(error) => tracing::warn!(
            "QQ 通知管理员 openid 本轮同步失败：成员版本在全部重试期间都在变化，其他节点会在下次拉取时更新"
        ),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => tracing::warn!(
            "QQ 通知管理员 openid 本轮同步已停止：本节点已不在当前成员清单"
        ),
        Err(error) => tracing::warn!(
            "QQ 通知管理员 openid 本轮同步失败 ({:?})，其他节点会在下次拉取时更新",
            error.kind()
        ),
    }
}

/// One push round with its log line. On a single-node install there is no
/// one to push to: nothing is called and nothing is logged (R4-1).
pub async fn push_round(store: &Arc<Store>, link: &dyn PeerLink, policy: RetryPolicy) {
    if !link.clustered() {
        return;
    }
    if let Err(error) = blocking(store, super::bot_profile::repair_publication).await {
        if error.kind() != io::ErrorKind::WouldBlock {
            tracing::debug!("QQ 机器人文字发布等待重试：{:?}", error.kind());
        }
    }
    let result = push_all(store, link, policy).await;
    log_round(&result);
}

/// After a bind, a change or an unbind on the writer: push in the
/// background. Without a managed membership this does nothing. A request
/// during a running round merges into one follow-up round.
pub fn spawn_push(store: Arc<Store>, local: String) {
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    if !PUSH_COALESCER.request() {
        return;
    }
    tokio::spawn(async move {
        let seeded = {
            let store = Arc::clone(&store);
            let local = local.clone();
            tokio::task::spawn_blocking(move || {
                for list in [
                    super::watch_sync::List::Private,
                    super::watch_sync::List::Group,
                ] {
                    super::watch_sync::seed_if_needed(list, &store, &local, crate::storage::now())?;
                }
                Ok::<(), std::io::Error>(())
            })
        };
        if let Err(error) = seeded.await {
            tracing::warn!("QQ 关注列表迁移检查失败：{error}");
        }
        PUSH_COALESCER
            .drive(|| {
                let store = Arc::clone(&store);
                let local = local.clone();
                async move {
                    let link = SignedLink::new(Arc::clone(&store), local);
                    push_round(&store, &link, RetryPolicy::PRODUCTION).await;
                }
            })
            .await;
    });
}

/// After joining, a restart into a cluster or becoming the writer: pull
/// once. A change reloads the worker.
pub fn spawn_pull(store: Arc<Store>, local: String) {
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    if !PULL_COALESCER.request() {
        return;
    }
    tokio::spawn(async move {
        PULL_COALESCER.drive(|| {
        let store = Arc::clone(&store);
        let local = local.clone();
        async move {
        let link = SignedLink::new(Arc::clone(&store), local);
        match pull_all(&store, &link).await {
            Ok(true) => {
                tracing::info!("QQ 通知管理员 openid 已从其他节点同步 (openid=<set>)");
                let _ = super::send_command(super::Command::Reload);
            }
            Ok(false) => {}
            // The error is local (membership read, store, changing revision):
            // peers render as `Ok(false)`. Without this the pull silently
            // waits for the next 10-minute pass.
            Err(error) => tracing::warn!("QQ 通知管理员 openid 拉取失败：{:?}", error.kind()),
        }
        }
        }).await;
    });
}

static PULL_COALESCER: PushCoalescer = PushCoalescer {
    state: std::sync::Mutex::new(CoalescerState {
        running: false,
        again: false,
    }),
};

#[cfg(test)]
#[path = "openid_sync_tests.rs"]
mod tests;
