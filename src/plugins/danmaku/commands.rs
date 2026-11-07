use crate::config::Config;
use crate::danmaku_bot::{account::AccountSnapshot, transport::Guard};
use crate::storage::{Store, Transaction};
use std::io;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;

const QUEUE_CAPACITY: usize = 8;
const QUEUE_LIFETIME: Duration = Duration::from_secs(30);
const COMMAND_LIFETIME: Duration = Duration::from_secs(120);

tokio::task_local! {
    static CURRENT: Arc<Permit>;
}

pub(crate) struct Permit {
    store: Arc<Store>,
    account: AccountSnapshot,
    node: String,
    clustered: bool,
    membership: crate::notify::openid_sync::MemberGuard,
    membership_revisions: [Option<u64>; 2],
    execution_epoch: u64,
    deadline: Instant,
    revoked: AtomicBool,
    saving: Arc<AtomicBool>,
}

impl Permit {
    fn capture(cfg: &Config, account: AccountSnapshot) -> io::Result<Arc<Self>> {
        let store = crate::storage::global()?;
        let membership =
            crate::notify::openid_sync::MemberGuard::capture(&store, &cfg.cluster.node_id, None)?;
        let membership_revisions = [
            store.revision(crate::cluster::membership::MANIFEST_RECORD)?,
            store.revision(crate::cluster::membership::LOCAL_RECORD)?,
        ];
        let permit = Arc::new(Self {
            store,
            account,
            membership,
            membership_revisions,
            node: cfg.cluster.node_id.clone(),
            clustered: cfg.cluster.enabled,
            execution_epoch: crate::cluster::execution_epoch(),
            deadline: Instant::now() + COMMAND_LIFETIME,
            revoked: AtomicBool::new(false),
            saving: Arc::new(AtomicBool::new(false)),
        });
        if permit.current() {
            Ok(permit)
        } else {
            Err(retired())
        }
    }

    pub(crate) fn current(&self) -> bool {
        if self.revoked.load(Ordering::Acquire) {
            return false;
        }
        let current = !super::should_stop_danmaku()
            && Instant::now() < self.deadline
            && crate::cluster::execution_epoch() == self.execution_epoch
            && [
                crate::cluster::membership::MANIFEST_RECORD,
                crate::cluster::membership::LOCAL_RECORD,
            ]
            .iter()
            .zip(self.membership_revisions)
            .all(|(name, revision)| self.store.revision(name).is_ok_and(|now| now == revision))
            && crate::config::load_config_snapshot().is_ok_and(|cfg| {
                cfg.cluster.node_id == self.node
                    && cfg.cluster.enabled == self.clustered
                    && self.account.is_current_in(&self.store, &cfg)
                    && crate::cluster::local_monitoring_allowed(&cfg)
            });
        if !current {
            self.revoked.store(true, Ordering::Release);
        }
        current
    }

    pub(crate) fn check(&self, tx: &Transaction<'_>) -> io::Result<()> {
        self.membership.check(tx)?;
        if self.current() {
            Ok(())
        } else {
            Err(retired())
        }
    }

    pub(crate) fn saving(&self) -> Saving {
        self.saving.store(true, Ordering::Release);
        Saving(Arc::clone(&self.saving))
    }

    async fn until_revoked(&self) {
        loop {
            let changed = crate::AppState::process_cluster_monitoring_notify().notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if !self.current() {
                return;
            }
            tokio::select! {
                _ = super::wait_danmaku_stop_signal() => {},
                _ = &mut changed => {},
                _ = tokio::time::sleep(Duration::from_secs(1)) => {},
            }
        }
    }
}

pub(crate) struct Saving(Arc<AtomicBool>);

impl Drop for Saving {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn retired() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "弹幕命令权限或时限已变化")
}

pub(crate) fn current() -> Option<Arc<Permit>> {
    CURRENT.try_with(Arc::clone).ok()
}

pub(crate) fn guard() -> Guard {
    let permit = current();
    Arc::new(move || permit.as_ref().is_none_or(|permit| permit.current()))
}

pub(crate) struct Request {
    text: String,
    owner: bool,
    sender: String,
    captured: Instant,
    permit: Arc<Permit>,
}

pub(crate) type Sender = mpsc::Sender<Request>;

pub(crate) fn channel() -> (Sender, mpsc::Receiver<Request>) {
    mpsc::channel(QUEUE_CAPACITY)
}

pub(crate) fn enqueue(
    queue: &Sender,
    cfg: &Config,
    account: AccountSnapshot,
    text: String,
    owner: bool,
    sender: String,
) {
    if text.len() > 1600 {
        tracing::warn!("弹幕命令未接收：文字过长");
        return;
    }
    let permit = match Permit::capture(cfg, account) {
        Ok(permit) => permit,
        Err(_) => {
            tracing::warn!("弹幕命令未接收：权限或接收身份已变化");
            return;
        }
    };
    if queue
        .try_send(Request {
            text,
            owner,
            sender,
            permit,
            captured: Instant::now(),
        })
        .is_err()
    {
        tracing::warn!(
            "{} [弹幕] 命令未接收：处理队列已满或已停止",
            crate::logging::node_tag(&cfg.cluster.node_id)
        );
    }
}

pub(crate) async fn run(mut queue: mpsc::Receiver<Request>) {
    loop {
        let request = tokio::select! {
            biased;
            _ = super::wait_danmaku_stop_signal() => return,
            request = queue.recv() => match request { Some(request) => request, None => return },
        };
        if request.captured.elapsed() >= QUEUE_LIFETIME || !request.permit.current() {
            tracing::warn!("弹幕命令未执行：等待过期或权限已变化");
            continue;
        }
        if !request.owner
            && !super::is_danmaku_commands_enabled()
            && !request.text.contains("%查询")
        {
            super::reject_disabled_danmaku_target(
                &request.permit.node,
                &request.text,
                &request.sender,
            );
            continue;
        }
        let permit = Arc::clone(&request.permit);
        let operation = Box::pin(CURRENT.scope(
            Arc::clone(&permit),
            super::process_danmaku_with_owner(&request.text, request.owner, &request.sender),
        ));
        tokio::pin!(operation);
        tokio::select! {
            biased;
            _ = permit.until_revoked() => {
                if permit.saving.load(Ordering::Acquire) {
                    operation.await;
                }
                tracing::warn!("{} [弹幕] 命令后续处理已取消：权限或时限已变化", crate::logging::node_tag(&permit.node));
            }
            _ = &mut operation => {},
        }
    }
}
