//! One bounded memory/control copy; caller authenticates current cluster membership.
use crate::notify::{authority, llm::memory::bilibili, stickers::bilibili as emotes};
use crate::storage::Store;
use std::{
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub(crate) use bilibili::Record as Copy;
struct Reconciled {
    permit: authority::Permit,
    at: Instant,
}
static RECONCILED: Mutex<Option<Reconciled>> = Mutex::new(None);

pub(crate) fn revision(store: &Store) -> io::Result<Option<u64>> {
    store.revision(bilibili::RECORD)
}
pub(crate) fn export(store: &Store) -> io::Result<Option<Copy>> {
    bilibili::load(store)
}

/// The signed sender must be the current holder, or a current member relaying
/// committed state to a reconciling successor. Historical writer identity is
/// provenance only: removing a predecessor must not strand surviving replicas.
pub(crate) fn accept(
    store: &Store,
    copy: &Copy,
    from: &str,
    membership_revision: Option<u64>,
) -> io::Result<bool> {
    let source = Source::capture(store, from, membership_revision)?;
    bilibili::accept(
        store,
        copy,
        &source.member,
        source.config_revision,
        source.current,
    )
}

pub(crate) fn accept_emotes(
    store: &Store,
    copy: &emotes::Record,
    from: &str,
    membership_revision: Option<u64>,
) -> io::Result<bool> {
    let source = Source::capture(store, from, membership_revision)?;
    emotes::accept(
        store,
        copy,
        &source.member,
        source.config_revision,
        source.current,
    )
}

struct Source {
    member: crate::notify::openid_sync::MemberGuard,
    config_revision: Option<u64>,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl Source {
    fn capture(store: &Store, from: &str, membership_revision: Option<u64>) -> io::Result<Self> {
        let member =
            crate::notify::openid_sync::MemberGuard::capture(store, from, membership_revision)?;
        let selected = crate::notify::local_bot_owner()
            .and_then(|owner| owner.selected)
            .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "助手节点尚未确定"))?;
        let config = store
            .read("config.json")?
            .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "节点配置尚未就绪"))?;
        let config_revision = Some(config.revision);
        let local = config
            .value
            .pointer("/cluster/node_id")
            .and_then(serde_json::Value::as_str)
            .filter(|node| !node.is_empty())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "节点配置无效"))?
            .to_owned();
        let sender = from.to_owned();
        let role_current: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
            crate::notify::local_bot_owner()
                .and_then(|owner| owner.selected)
                .as_ref()
                == Some(&selected)
                && (sender == selected || (local == selected && !reconciled()))
        });
        if !role_current() {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "助手同步来源已变化",
            ));
        }
        Ok(Self {
            member,
            config_revision,
            current: role_current,
        })
    }
}

pub(crate) fn forget_tx(tx: &mut crate::storage::Transaction<'_>) -> io::Result<()> {
    tx.write(bilibili::RECORD, serde_json::Value::Null)?;
    tx.write(emotes::RECORD, serde_json::Value::Null)?;
    Ok(())
}

/// Call after a complete authenticated reconciliation round. A cold/changed
/// holder cannot borrow another holder's receipt; active evidence also expires.
pub(crate) fn stamp() -> Option<authority::Permit> {
    super::current_context().map(|ctx| ctx.permit)
}

pub(crate) fn note_reconciled(expected: Option<authority::Permit>) {
    let Some(permit) = expected else {
        return;
    };
    if stamp().as_ref() != Some(&permit) {
        return;
    }
    if !memory_ready() {
        return;
    }
    *RECONCILED.lock().unwrap_or_else(|p| p.into_inner()) = Some(Reconciled {
        permit,
        at: Instant::now(),
    });
}

pub(crate) fn reconciled() -> bool {
    let Some(ctx) = super::current_context() else {
        return false;
    };
    if !memory_ready() {
        return false;
    }
    RECONCILED
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .is_some_and(|receipt| {
            receipt.permit == ctx.permit
                && receipt.at.elapsed() < Duration::from_secs(45)
                && receipt.permit.is_current()
        })
}

fn memory_ready() -> bool {
    let Some(ctx) = super::current_context() else {
        return false;
    };
    let Ok(room_id) = u64::try_from(ctx.cfg.bililive.room) else {
        return false;
    };
    let Ok(binding) = crate::notify::llm::memory_binding::snapshot(
        &ctx.store,
        crate::notify::llm::memory::Scope::Bilibili(room_id),
        (0, 0, 0, 0),
    ) else {
        return false;
    };
    crate::notify::llm::memory::learning::ready(&ctx.store, &binding.domain)
        && crate::notify::llm::memory::learning::ready(
            &ctx.store,
            &crate::notify::llm::learning::Domain::BiliRoom { room_id },
        )
}
