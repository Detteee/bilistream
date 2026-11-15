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
        Self {
            send_revision: meta.as_ref().map_or(0, |meta| meta.send_revision),
            generation: snapshot.credentials.generation,
            binding: bot_profile::Stamp {
                revision: snapshot.openid.revision,
                writer: snapshot.openid.writer.clone(),
            },
            config: snapshot.stamp[9],
            membership: snapshot.stamp[10],
            local_membership: snapshot.stamp[11],
        }
    }
}

struct Held {
    valid: AtomicBool,
    store: Arc<Store>,
    settings: Arc<store::SettingsReader>,
    identity: Identity,
    config: Option<Arc<crate::config::Config>>,
    evidence: Mutex<Evidence>,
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
        Self {
            held: Arc::new(Held {
                valid: AtomicBool::new(true),
                store,
                settings,
                identity,
                config,
                evidence: Mutex::new(evidence),
            }),
            assistant: false,
        }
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
        self.held.valid.store(false, Ordering::Release);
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
        if !held.valid.load(Ordering::Acquire)
            || !matches!(
                crate::cluster::membership::execution_hold(&held.store),
                Ok(None)
            )
        {
            return false;
        }
        let Ok(snapshot) = held.settings.load() else {
            return false;
        };
        let current = Identity::of(&snapshot);
        if current.config != held.identity.config
            || current.membership != held.identity.membership
            || current.local_membership != held.identity.local_membership
            || (!writing && current != held.identity)
        {
            return false;
        }
        if snapshot.profile_pending && !writing {
            return false;
        }
        if self.assistant
            && (snapshot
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
                || !crate::notify::llm::ready(&snapshot.config.0.llm, &snapshot.llm_providers))
        {
            return false;
        }
        let Some(config) = held.config.as_ref().filter(|cfg| cfg.cluster.enabled) else {
            return (writing || evidence.capable || evidence.gateway)
                && (!self.assistant || evidence.profile.text_data_current);
        };
        let now = evidence
            .now
            .saturating_add(evidence.observed_at.elapsed().as_secs());
        let digest = super::read_digest(config, now);
        if let Some(last_authority_seen) = evidence.fallback_since {
            return !writing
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
            profile.schema =
                (meta.schema > crate::notify::bot_profile::SCHEMA).then_some(meta.schema);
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
        result.writer.as_deref() == Some(digest.local.as_str())
            && (writing
                || (if self.assistant {
                    result.assistant
                } else {
                    result.send || result.gateway
                }))
            && (writing || super::may_identify(&digest).is_ok())
    }
}
