//! A cheap revocable send permit. No network or SQLite access; Store reads
//! observe the committed cache, and cluster checks use the existing digest.

use super::{resolve, OwnerInput, Recovery};
use crate::notify::{bot_profile, store};
use crate::storage::Store;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Identity {
    send_revision: u64,
    generation: u64,
    binding: bot_profile::Stamp,
    config: Option<u64>,
    membership: Option<u64>,
    local_membership: Option<u64>,
}

impl Identity {
    pub(crate) fn read(settings: &store::SettingsReader) -> Option<Self> {
        let snapshot = settings.load().ok()?;
        Some(Self::of(&snapshot))
    }

    fn of(snapshot: &store::SettingsSnapshot) -> Self {
        let meta = &snapshot.bot_profile;
        let [config, membership, local_membership] = snapshot.authority_revisions();
        Self {
            send_revision: meta.as_ref().map_or(0, |meta| meta.send_revision),
            generation: snapshot.credentials.generation,
            binding: bot_profile::Stamp {
                revision: snapshot.openid.revision,
                writer: snapshot.openid.writer.clone(),
            },
            config,
            membership,
            local_membership,
        }
    }

    fn same_holder(&self, other: &Self) -> bool {
        self.send_revision == other.send_revision
            && self.generation == other.generation
            && self.binding == other.binding
            && self.membership == other.membership
            && self.local_membership == other.local_membership
    }
}

struct Held {
    valid: AtomicBool,
    continuity: Arc<AtomicBool>,
    control_identity: Option<ControlIdentity>,
    store: Arc<Store>,
    settings: Arc<store::SettingsReader>,
    identity: Identity,
    config: Option<Arc<crate::config::Config>>,
    evidence: Mutex<Evidence>,
}

#[derive(PartialEq, Eq)]
struct ControlIdentity {
    cluster: serde_json::Value,
    execution_epoch: Option<u64>,
    config_predecessor: Option<u64>,
}

impl ControlIdentity {
    fn capture(
        store: &Store,
        identity: &Identity,
        config: Option<&crate::config::Config>,
    ) -> Option<Self> {
        let config = config?;
        let document = store.read("config.json").ok()??;
        if Some(document.revision) != identity.config {
            return None;
        }
        let committed: crate::config::ClusterConfig =
            serde_json::from_value(document.value.get("cluster")?.clone()).ok()?;
        let cluster = serde_json::to_value(&config.cluster).ok()?;
        if serde_json::to_value(committed).ok()? != cluster {
            return None;
        }
        Some(Self {
            cluster,
            execution_epoch: config.cluster.enabled.then(crate::cluster::execution_epoch),
            config_predecessor: document.predecessor,
        })
    }
}

#[derive(Clone)]
pub(crate) struct Evidence {
    pub profile: bot_profile::Status,
    pub recovery: Recovery,
    pub capable: bool,
    pub credentials_ready: bool,
    pub gateway: bool,
    pub recovery_secs: u64,
    pub fallback_since: Option<u64>,
    pub now: u64,
    pub observed_at: std::time::Instant,
}

#[derive(Clone)]
pub(crate) struct Permit {
    held: Arc<Held>,
    assistant: bool,
}

impl PartialEq for Permit {
    fn eq(&self, other: &Self) -> bool {
        self.assistant == other.assistant && Arc::ptr_eq(&self.held, &other.held)
    }
}

impl Eq for Permit {}

impl Permit {
    pub(crate) fn new(
        store: Arc<Store>,
        settings: Arc<store::SettingsReader>,
        identity: Identity,
        config: Option<Arc<crate::config::Config>>,
        evidence: Evidence,
    ) -> Self {
        Self::with_continuity(
            store,
            settings,
            identity,
            config,
            evidence,
            Arc::new(AtomicBool::new(true)),
        )
    }

    fn with_continuity(
        store: Arc<Store>,
        settings: Arc<store::SettingsReader>,
        identity: Identity,
        config: Option<Arc<crate::config::Config>>,
        evidence: Evidence,
        continuity: Arc<AtomicBool>,
    ) -> Self {
        let control_identity = ControlIdentity::capture(&store, &identity, config.as_deref());
        Self {
            held: Arc::new(Held {
                valid: AtomicBool::new(true),
                continuity,
                control_identity,
                store,
                settings,
                identity,
                config,
                evidence: Mutex::new(evidence),
            }),
            assistant: false,
        }
    }

    pub(crate) fn replace(
        &self,
        identity: Identity,
        config: Option<Arc<crate::config::Config>>,
        evidence: Evidence,
    ) -> Self {
        let previous = self
            .held
            .evidence
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let continuous = self.held.continuity.load(Ordering::Acquire)
            && self.held.identity.same_holder(&identity)
            && previous.gateway
            && evidence.gateway
            && previous.fallback_since.is_none()
            && evidence.fallback_since.is_none()
            && self.held.config.as_ref().is_some_and(|config| {
                !config.cluster.enabled
                    || previous.observed_at.elapsed().as_secs()
                        < crate::cluster::source_fence_deadline_secs(&config.cluster, None)
            })
            && self
                .held
                .control_identity
                .as_ref()
                .zip(ControlIdentity::capture(
                    &self.held.store,
                    &identity,
                    config.as_deref(),
                ))
                .is_some_and(|(previous, current)| {
                    current.config_predecessor == self.held.identity.config
                        && previous.cluster == current.cluster
                        && previous.execution_epoch == current.execution_epoch
                });
        self.retire();
        let replacement = Self::with_continuity(
            Arc::clone(&self.held.store),
            Arc::clone(&self.held.settings),
            identity,
            config,
            evidence,
            if continuous {
                Arc::clone(&self.held.continuity)
            } else {
                self.held.continuity.store(false, Ordering::Release);
                Arc::new(AtomicBool::new(true))
            },
        );
        if !replacement.is_current() {
            replacement.held.continuity.store(false, Ordering::Release);
        }
        replacement
    }

    pub(crate) fn controls_continuous_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.held.continuity, &other.held.continuity)
            && self.held.continuity.load(Ordering::Acquire)
    }

    pub(crate) fn valid(&self) -> bool {
        self.held.valid.load(Ordering::Acquire)
    }

    pub(crate) fn retire(&self) {
        self.held.valid.store(false, Ordering::Release);
    }

    pub(crate) fn refresh(&self, evidence: Evidence) {
        *self.held.evidence.lock().unwrap_or_else(|p| p.into_inner()) = evidence;
    }

    pub(crate) fn identity(&self) -> &Identity {
        &self.held.identity
    }

    pub(crate) fn assistant(&self) -> Self {
        Self {
            held: Arc::clone(&self.held),
            assistant: true,
        }
    }

    pub(crate) fn revoke(&self) {
        self.retire();
        self.held.continuity.store(false, Ordering::Release);
    }

    pub(crate) fn resources_allowed(&self) -> bool {
        crate::notify::bot_profile::resources_allowed(&self.held.store)
    }

    pub(crate) fn is_current(&self) -> bool {
        self.current(false, false)
    }

    pub(crate) fn writer_current(&self) -> bool {
        self.current(true, false)
    }

    /// Preserve an admitted assistant task while its own text publication
    /// temporarily closes execution. Identity, owner, configuration and gateway
    /// fences still apply; this must never authorize another request or send.
    pub(crate) fn assistant_current_during_publication(&self) -> bool {
        self.assistant && self.current(false, true)
    }

    pub(crate) fn publication_current(&self) -> bool {
        Self {
            held: Arc::clone(&self.held),
            assistant: false,
        }
        .current(true, false)
    }

    fn current(&self, writing: bool, publishing_text: bool) -> bool {
        let held = &self.held;
        let evidence = held
            .evidence
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if !self.valid() && !held.continuity.load(Ordering::Acquire) {
            return false;
        }
        if !matches!(
            crate::cluster::membership::execution_hold(&held.store),
            Ok(None)
        ) {
            self.revoke();
            return false;
        }
        let Ok(snapshot) = held.settings.load() else {
            self.revoke();
            return false;
        };
        let current = Identity::of(&snapshot);
        if current.membership != held.identity.membership
            || current.local_membership != held.identity.local_membership
        {
            self.revoke();
            return false;
        }
        let identity_current = self.valid()
            && current.config == held.identity.config
            && (writing || current == held.identity)
            && (writing || !snapshot.profile_pending);
        let assistant_current = !self.assistant
            || !(snapshot
                .bot_profile
                .as_ref()
                .is_none_or(|meta| !crate::notify::bot_profile::supported_schema(meta.schema))
                || (!publishing_text
                    && snapshot
                        .bot_profile
                        .as_ref()
                        .is_some_and(|meta| meta.text_pending))
                || !snapshot.config.0.enabled
                || !snapshot.config.0.llm.enabled
                || !crate::notify::llm::ready(&snapshot.config.0.llm, &snapshot.llm_providers));
        let Some(config) = held.config.as_ref().filter(|cfg| cfg.cluster.enabled) else {
            return identity_current
                && assistant_current
                && (writing || evidence.capable || evidence.gateway)
                && (!self.assistant || evidence.profile.text_data_current);
        };
        let now = evidence
            .now
            .saturating_add(evidence.observed_at.elapsed().as_secs());
        let digest = super::read_digest(config, now);
        if let Some(last_authority_seen) = evidence.fallback_since {
            return identity_current
                && assistant_current
                && !writing
                && !self.assistant
                && super::decide(&super::DecideInput {
                    digest: &digest,
                    membership_blocked: crate::cluster::membership::membership_block_reason()
                        .is_some(),
                    capable: evidence.capable,
                    local_generation: snapshot.credentials.generation,
                    strict_single_sender: snapshot.config.0.strict_single_sender,
                    no_quorum_grace_secs: snapshot.config.0.no_quorum_grace_secs,
                    last_authority_seen,
                }) == super::Authority::Fallback;
        }
        let mut profile = evidence.profile.clone();
        if let Some(meta) = &snapshot.bot_profile {
            // Content-only publication may advance the profile while this
            // reply remains valid under the unchanged send revision.
            profile.revision = meta.stamp.revision;
            profile.writer = meta.stamp.writer.clone();
            profile.schema = Some(meta.schema);
            profile.profile_current = crate::notify::bot_profile::supported_schema(meta.schema)
                && meta.credentials_generation == current.generation
                && meta.binding == current.binding
                && !snapshot.profile_pending;
        }
        let result = resolve(
            OwnerInput {
                digest: &digest,
                membership_blocked: crate::cluster::membership::membership_block_reason().is_some(),
                capable: evidence.capable,
                credentials_ready: evidence.credentials_ready,
                generation: current.generation,
                profile: &profile,
                was_holder: evidence.gateway,
                recovery_secs: evidence.recovery_secs,
                observed_at: std::time::Instant::now(),
            },
            &mut evidence.recovery.clone(),
        );
        if result.writer.as_deref() != Some(digest.local.as_str()) {
            self.revoke();
            return false;
        }
        if !writing && super::may_identify(&digest).is_err() {
            held.continuity.store(false, Ordering::Release);
            return false;
        }
        identity_current
            && assistant_current
            && (writing
                || (if self.assistant {
                    result.assistant
                } else {
                    result.send || result.gateway
                }))
    }
}
