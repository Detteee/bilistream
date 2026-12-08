use super::*;

#[derive(Clone, Default)]
struct Prepared {
    material: Arc<group_send::LiveMaterial>,
    caption: Option<Arc<caption::Caption>>,
}

pub(super) struct Delivered {
    pub key: String,
    pub local_id: u32,
    pub openid: String,
    pub app_id: String,
    pub at: u64,
}

struct Flight {
    task: tokio::task::JoinHandle<()>,
    retry_at: u64,
}

impl Drop for Flight {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(super) struct Pending {
    flights: HashMap<String, Flight>,
    delivered_tx: mpsc::Sender<Delivered>,
    delivered_rx: mpsc::Receiver<Delivered>,
}

const MAX_TARGETS: usize =
    super::super::config::WATCH_MAX_CHANNELS * super::super::groups::MAX_ENABLED_GROUPS;

impl Default for Pending {
    fn default() -> Self {
        let (delivered_tx, delivered_rx) = mpsc::channel(MAX_TARGETS);
        Self {
            flights: HashMap::new(),
            delivered_tx,
            delivered_rx,
        }
    }
}

impl Pending {
    #[cfg(test)]
    pub fn is_running(&self) -> bool {
        self.flights
            .values()
            .any(|flight| !flight.task.is_finished())
    }

    fn ready(&self, key: &str, now: u64) -> bool {
        self.flights.len() < MAX_TARGETS
            && self
                .flights
                .get(key)
                .is_none_or(|flight| flight.task.is_finished() && now >= flight.retry_at)
    }

    fn start(&mut self, key: String, task: tokio::task::JoinHandle<()>, now: u64) {
        self.flights.insert(
            key,
            Flight {
                task,
                retry_at: now.saturating_add(RETRY_MIN_SECS),
            },
        );
    }

    pub fn drain(&mut self) -> Vec<Delivered> {
        let mut delivered = Vec::new();
        while let Ok(result) = self.delivered_rx.try_recv() {
            delivered.push(result);
        }
        delivered
    }

    pub async fn recv(&mut self) -> Option<Delivered> {
        self.delivered_rx.recv().await
    }
}

impl Worker {
    pub(super) fn drain_group_deliveries(&mut self) {
        self.dirty |= self.active_messages.reconcile(&mut self.ledger);
        for delivered in self.group_notices.drain() {
            self.apply_group_delivery(delivered);
        }
    }

    pub(super) fn apply_group_delivery(&mut self, delivered: Delivered) {
        if self.cfg.qq.app_id != delivered.app_id
            || !self.roster.groups.iter().any(|group| {
                group.local_id == delivered.local_id && group.openid == delivered.openid
            })
            || self
                .ledger
                .mark(&delivered.key)
                .is_some_and(|mark| mark.resolved_at.is_some_and(|at| at >= delivered.at))
        {
            return;
        }
        self.ledger.record_notified(&delivered.key, delivered.at);
        self.ledger.touch(&self.node_id, delivered.at);
        self.dirty = true;
    }

    pub(super) fn announce_groups(
        &mut self,
        now: u64,
        seen: &[live::LiveObservation],
        silent: &HashMap<String, u64>,
    ) {
        let groups: Vec<_> = self
            .roster
            .live_targets()
            .into_iter()
            .map(|(local_id, openid, label)| (local_id, openid.to_owned(), label))
            .collect();
        let refs: Vec<_> = groups
            .iter()
            .map(|(local_id, openid, _)| (*local_id, openid.as_str()))
            .collect();
        let tick = self.group_live.group_live(
            now,
            self.cfg.group_watch.enabled,
            &refs,
            &self.group_channels,
            seen,
            silent,
            &mut self.ledger,
            true,
        );
        self.dirty |= tick.resolved;
        let keys: HashSet<_> = self
            .group_channels
            .iter()
            .flat_map(|channel| {
                groups
                    .iter()
                    .map(move |(local_id, _, _)| live::group_live_key(channel, *local_id))
            })
            .collect();
        self.group_notices.flights.retain(|key, flight| {
            keys.contains(key) && (!flight.task.is_finished() || now < flight.retry_at)
        });
        let Some(sender) = self.group_sender().filter(group_send::Sender::is_current) else {
            return;
        };
        let mut prepared: HashMap<String, Prepared> = HashMap::new();
        for (local_id, key, info) in tick.events {
            if !self.group_notices.ready(&key, now) {
                continue;
            }
            let Some((_, openid, label)) = groups.iter().find(|(id, _, _)| *id == local_id) else {
                continue;
            };
            let target = group_send::GroupTarget {
                openid: openid.clone(),
                label: label.clone(),
            };
            let name = info.name.clone();
            let mut notice = group_send::LiveNotice {
                name: name.clone(),
                platforms: info.platforms.clone(),
                title: info.title.clone(),
                thumbnail: info.thumbnail.clone(),
                start_actual: info.start_actual.clone(),
                is_premiere: info.is_premiere,
                comment: None,
            };
            let Prepared { material, caption } = prepared
                .entry(name.clone())
                .or_insert_with(|| Prepared {
                    caption: self
                        .cfg
                        .llm
                        .comment_live
                        .then(|| Arc::new(self.caption(info))),
                    ..Default::default()
                })
                .clone();
            let captions = Arc::clone(&self.captions);
            let participation = Arc::clone(&self.participation);
            let settings = Arc::clone(&self.settings);
            let expected_group = openid.clone();
            let expected_name = name.clone();
            let sender = sender.clone().with_current(Arc::new(move || {
                settings.load().is_ok_and(|snapshot| {
                    snapshot.config.0.enabled
                        && snapshot.config.0.group_watch.enabled
                        && snapshot
                            .config
                            .0
                            .group_watch
                            .channels
                            .iter()
                            .any(|channel| channel.name() == expected_name)
                        && snapshot
                            .groups
                            .targets()
                            .iter()
                            .any(|(id, group)| *id == local_id && *group == expected_group)
                })
            }));
            let tx = self.group_notices.delivered_tx.clone();
            let receipt = Delivered {
                key: key.clone(),
                local_id,
                openid: openid.clone(),
                app_id: sender.app_id.clone(),
                at: 0,
            };
            let grace = self.cfg.llm.caption_grace();
            let task = tokio::spawn(async move {
                let work = async {
                    let mut pending = match caption {
                        Some(caption) => Some(captions.start(&caption, now).await),
                        None => None,
                    };
                    let line = match pending.as_mut() {
                        Some(pending) => pending.line_within(grace).await.ok(),
                        None => None,
                    };
                    let had_line = line.is_some();
                    notice.comment = line.zip(pending.as_ref()).map(|(text, pending)| {
                        super::super::sink::GuardedCaption {
                            text,
                            current: pending.current_guard(),
                            references: pending.references(),
                        }
                    });
                    let record = |text: &str, suffix: &str| {
                        let mut book = participation
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        if sender.is_current() {
                            book.note_notice(
                                &target.openid,
                                now_secs(),
                                text,
                                format!(
                                    "live:{}:{}:{}:{suffix}",
                                    name,
                                    notice.start_actual.as_deref().unwrap_or(""),
                                    target.openid
                                ),
                            );
                        }
                    };
                    let Some(text) =
                        group_send::send_live_to(&sender, &target, &notice, &material).await
                    else {
                        return;
                    };
                    record(&text, "card");
                    let _ = tx
                        .send(Delivered {
                            at: now_secs(),
                            ..receipt
                        })
                        .await;
                    if had_line {
                        return;
                    }
                    let Some(mut pending) = pending else {
                        return;
                    };
                    let Ok(line) = pending.line().await else {
                        return;
                    };
                    let current = pending.current_guard();
                    let original = sender.clone();
                    let comment_sender = sender
                        .clone()
                        .with_current(Arc::new(move || original.is_current() && current()));
                    let references = pending.references();
                    group_send::send_comment(
                        &comment_sender,
                        std::slice::from_ref(&target),
                        &name,
                        &line,
                        |target, text| {
                            if let Some(references) = &references {
                                references.delivered(&format!("qq:{}", target.openid));
                            }
                            record(text, "comment");
                        },
                    )
                    .await;
                };
                if tokio::time::timeout(Duration::from_secs(live::END_HOLD_SECS), work)
                    .await
                    .is_err()
                {
                    group_send::log_group_live_unsent(
                        &name,
                        &target.label,
                        "发送任务超时，等待下一轮重试",
                    );
                }
            });
            self.group_notices.start(key, task, now);
        }
    }
}
