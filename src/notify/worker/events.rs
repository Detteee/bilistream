//! What a QQ event means for this worker: group rosters, the `@` path, the
//! assistant's turn, and the admin's private chat.

use super::pipeline::{Purpose, Sampling};
use super::*;
use crate::notify::qq::rich_message::RichContent;

/// Whether a line is a sticker for the transcript: an emoji-only message, or
/// a sticker attachment carrying no words. This only feeds the book's streak;
/// whether the line was addressed to the bot is decided elsewhere.
pub(super) fn is_sticker(content: &str, attachment: Option<&gateway::Attachment>) -> bool {
    super::super::format::emoji_only(content)
        || (content.trim().is_empty() && attachment.is_some_and(gateway::Attachment::is_sticker))
}

/// What a quoted message said, scrubbed like a line of our own: its text, its
/// voice transcript when it had no text, and a mark for a picture we do not
/// fetch.
pub(super) fn quoted_text(quote: &gateway::Quote) -> String {
    let content = super::super::format::plain_text(&quote.content);
    let heard = super::super::voice::heard(&content, quote.attachment.as_ref());
    match quote.attachment.as_ref() {
        Some(attachment) if attachment.is_image() => format!("{heard}[图片]").trim().to_string(),
        _ => heard,
    }
}

pub(super) fn ignore_reason(reason: participation::Ignore) -> &'static str {
    use super::pipeline::Reason;
    use participation::Ignore;
    match reason {
        Ignore::Disabled => Reason::AutoOff.id(),
        Ignore::Muted(_) => Reason::Muted.id(),
        Ignore::Sampled(_) => Reason::SampledOut.id(),
        Ignore::JudgeOff => Reason::JudgeOff.id(),
        Ignore::Sticker => Reason::StickerStreak.id(),
    }
}

pub(super) fn log_reason(reason: super::pipeline::Reason, detail: &str) {
    let layer = reason.layer().id();
    let id = reason.id();
    let zh = reason.zh();
    match reason {
        super::pipeline::Reason::Sent
        | super::pipeline::Reason::JudgeNo
        | super::pipeline::Reason::JudgeFail
        | super::pipeline::Reason::StopPhrase
        | super::pipeline::Reason::BudgetHourly
        | super::pipeline::Reason::JudgeHourly
        | super::pipeline::Reason::StickerStreak => {
            tracing::info!(layer, reason = id, reason_zh = zh, "{detail}");
        }
        _ => {
            tracing::debug!(layer, reason = id, reason_zh = zh, "{detail}");
        }
    }
}

/// One group line the assistant is about to answer: what came in, and how it
/// got here. Bundling the tail keeps the shared door from taking eight
/// positional arguments, two of which are easy to swap by accident.
pub(super) struct Asked<'a> {
    pub(super) openid: &'a str,
    pub(super) msg_id: &'a str,
    pub(super) content: &'a str,
    pub(super) rich: Option<&'a Arc<RichContent>>,
    pub(super) attachment: Option<&'a gateway::Attachment>,
    pub(super) image: Option<super::super::llm::visual::Source>,
    pub(super) author: Option<&'a str>,
    /// What the judge thought the reply should say. Only the judged door has
    /// one, and only that door should pass it.
    pub(super) brief: Option<&'a super::super::llm::brief::Brief>,
    /// Force-Jev / post_bot / inflight arm produced this reply: shapes 【怎么聊】.
    pub(super) force_followup: bool,
    pub(super) purpose: Purpose,
    pub(super) sampling: Option<Sampling>,
    pub(super) judged_trigger: Option<super::super::llm::Trigger>,
    pub(super) usage_context: Option<&'a crate::ai_usage::UsageContext>,
}

/// The decision fields that move independently of its outcome. Bundled so
/// the ledger helper stays under clippy's argument ceiling and callers say
/// "planned" or "judged" instead of passing four positional flags.
pub(super) struct DecisionNote<'a> {
    pub(super) trigger: Option<super::super::llm::Trigger>,
    pub(super) judged: bool,
    pub(super) probability: Option<u32>,
    pub(super) sampled_p: Option<f32>,
    pub(super) intent: Option<&'a str>,
    pub(super) post_bot_next: bool,
    pub(super) inflight_followup: bool,
}

impl<'a> DecisionNote<'a> {
    pub(super) fn planned(trigger: super::super::llm::Trigger) -> Self {
        Self {
            trigger: Some(trigger),
            judged: matches!(trigger, super::super::llm::Trigger::Judged),
            probability: None,
            sampled_p: None,
            intent: None,
            post_bot_next: false,
            inflight_followup: false,
        }
    }

    pub(super) fn judged(probability: Option<u32>, intent: Option<&'a str>) -> Self {
        Self {
            trigger: Some(super::super::llm::Trigger::Judged),
            judged: true,
            probability,
            sampled_p: None,
            intent,
            post_bot_next: false,
            inflight_followup: false,
        }
    }

    pub(super) fn dropped() -> Self {
        Self {
            trigger: None,
            judged: false,
            probability: None,
            sampled_p: None,
            intent: None,
            post_bot_next: false,
            inflight_followup: false,
        }
    }

    pub(super) fn with_post_bot(mut self) -> Self {
        self.post_bot_next = true;
        self
    }

    pub(super) fn with_sampling(mut self, p: f32) -> Self {
        self.sampled_p = Some(p);
        self
    }

    pub(super) fn with_inflight(mut self) -> Self {
        self.inflight_followup = true;
        self
    }
}

/// Payload for the dedicated in-flight follow-up drain queue (not a wire event).
pub(super) struct InflightDrain {
    pub(super) openid: String,
    pub(super) msg_id: String,
    pub(super) author: Option<String>,
    pub(super) content: String,
    pub(super) rich: Option<Arc<RichContent>>,
    pub(super) attachment: Option<gateway::Attachment>,
    pub(super) image: Option<super::super::llm::visual::Source>,
    pub(super) signal: participation::Signal,
    pub(super) at: u64,
}

/// Take a non-expired follow-up as a drain payload (caller sends it).
pub(super) fn take_inflight_drain(
    book: &mut participation::ParticipationBook,
    openid: &str,
    now: u64,
    ttl: u64,
) -> Option<InflightDrain> {
    match book.take_followup(openid, now, ttl) {
        Err(()) => {
            log_reason(
                super::pipeline::Reason::InflightExpired,
                "生成中续话已过期，不再快判",
            );
            None
        }
        Ok(None) => None,
        Ok(Some(slot)) => {
            let attachment = match (slot.attachment_content_type, slot.attachment_url) {
                (Some(content_type), Some(url)) => Some(gateway::Attachment {
                    content_type,
                    url,
                    asr: None,
                }),
                _ => None,
            };
            Some(InflightDrain {
                openid: openid.to_string(),
                msg_id: slot.msg_id,
                author: slot.author,
                content: slot.text,
                rich: slot.rich,
                attachment,
                image: slot.image,
                signal: slot.signal,
                at: now,
            })
        }
    }
}

/// Sync enqueue (worker thread / early judge exits). Drops on a full queue.
pub(super) fn enqueue_inflight_drain(
    book: &mut participation::ParticipationBook,
    tx: &tokio::sync::mpsc::Sender<InflightDrain>,
    openid: &str,
    now: u64,
    ttl: u64,
) {
    if let Some(drain) = take_inflight_drain(book, openid, now, ttl) {
        if tx.try_send(drain).is_err() {
            tracing::debug!("生成中续话未能入队排水，已放弃");
        }
    }
}

impl Worker {
    pub(super) fn group_learning_enabled(&self, openid: &str) -> bool {
        self.cfg.enabled
            && self
                .roster
                .assistant_target(openid)
                .is_some_and(|(local_id, _)| self.cfg.llm.learning_enabled(local_id))
    }

    pub(super) fn group_chat_enabled(&self, openid: &str) -> bool {
        self.cfg.enabled
            && self
                .roster
                .assistant_target(openid)
                .is_some_and(|(local_id, _)| self.cfg.llm.chat_enabled(local_id))
    }

    pub(super) fn group_silent(&self, openid: &str) -> bool {
        self.roster
            .query_target(openid)
            .is_some_and(|(local_id, _)| {
                self.cfg.llm.group_mode(local_id) == super::super::config::AssistantMode::Learn
            })
    }

    pub(super) fn group_chat_guard(&self, openid: &str) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let settings = Arc::clone(&self.settings);
        let target = openid.to_owned();
        let expected = self
            .roster
            .assistant_target(openid)
            .map(|(local_id, _)| local_id);
        Arc::new(move || {
            settings.load().is_ok_and(|settings| {
                settings.config.0.enabled
                    && settings
                        .groups
                        .assistant_target(&target)
                        .is_some_and(|(local_id, _)| {
                            Some(local_id) == expected
                                && settings.config.0.llm.chat_enabled(local_id)
                        })
            })
        })
    }

    pub(super) async fn observe_member_name(
        &self,
        openid: &str,
        author: Option<&str>,
        observed: Option<&super::super::llm::memory::ObservedName>,
    ) {
        if !self.group_learning_enabled(openid) || !self.cfg.llm.members || !self.gateway_owner {
            return;
        }
        let Some((local_id, _)) = self.roster.assistant_target(openid) else {
            return;
        };
        let Some((author, observed)) = author.zip(observed) else {
            return;
        };
        let Some(permit) = self.owner_permit.clone().map(|permit| permit.assistant()) else {
            return;
        };
        let store = Arc::clone(&self.store);
        let settings = Arc::clone(&self.settings);
        let expected_group = openid.to_owned();
        let author = author.to_owned();
        let observed = observed.clone();
        let current = Arc::new(move || {
            permit.is_current()
                && settings.load().is_ok_and(|settings| {
                    settings.config.0.enabled
                        && settings.config.0.llm.learning_enabled(local_id)
                        && settings.config.0.llm.members
                        && settings
                            .groups
                            .assistant_target(&expected_group)
                            .is_some_and(|(current, _)| current == local_id)
                })
        });
        if !matches!(
            tokio::task::spawn_blocking(move || super::super::llm::memory::observe_member(
                &store, local_id, &author, observed, current,
            ))
            .await,
            Ok(Ok(_))
        ) {
            tracing::debug!("成员称呼保存未完成");
        }
    }

    pub(super) async fn observe_administrator_candidate(
        &self,
        openid: &str,
        author: Option<&str>,
        observed: Option<&super::super::llm::memory::ObservedName>,
        at: u64,
    ) {
        if !self.gateway_owner {
            return;
        }
        let Some((local_id, group)) = self
            .roster
            .groups
            .iter()
            .find(|group| group.openid == openid && group.present)
            .map(|group| (group.local_id, group.clone()))
        else {
            return;
        };
        let (Some(author), Some(origin), Some(permit)) = (
            author,
            super::super::llm::memory_binding::group_binding(&self.cfg, &group)
                .map(|binding| crate::notify::scope::Origin::QqGroup { local_id, binding }),
            self.owner_permit.clone(),
        ) else {
            return;
        };
        if !permit.is_current() {
            return;
        }
        let store = Arc::clone(&self.store);
        let settings = Arc::clone(&self.settings);
        let expected_group = openid.to_owned();
        let expected_app_id = self.cfg.qq.app_id.trim().to_owned();
        let current = Arc::new(move || {
            permit.is_current()
                && settings.load().is_ok_and(|settings| {
                    settings.config.0.enabled
                        && settings.config.0.qq.app_id.trim() == expected_app_id
                        && settings.groups.groups.iter().any(|group| {
                            group.local_id == local_id
                                && group.openid == expected_group
                                && group.present
                        })
                })
        });
        let author = author.to_owned();
        let observed = observed.cloned();
        let _ = tokio::task::spawn_blocking(move || {
            super::super::llm::administrator_candidates::observe(
                &store,
                origin,
                &author,
                observed.as_ref(),
                at,
                current,
            )
        })
        .await;
    }

    pub(super) fn group_sender(&self) -> Option<group_send::Sender> {
        Some(group_send::Sender {
            http: self.http.clone(),
            tokens: Arc::clone(&self.tokens),
            app_id: self.cfg.qq.app_id.clone(),
            secret: self.secret.clone()?,
            api_base: self.cfg.qq.api_base.clone(),
            token_url: self.cfg.qq.token_url.clone(),
            permit: Some(self.owner_permit.clone()?),
            current: None,
            active: Some(self.active_messages.clone()),
        })
    }

    /// A still-present group for this openid. 「查询」 is passive: the
    /// panel tick and 主动发言 only gate live notices.
    pub(super) fn roster_query_target(&self, openid: &str) -> Option<(u32, String)> {
        self.roster
            .query_target(openid)
            .map(|(local_id, target)| (local_id, target.to_string()))
    }

    /// Record what the gateway just told us about a group. Roster writes are
    /// small and this path is rare; failures only log.
    pub(super) fn note_group(&mut self, openid: &str, now: u64, change: GroupChange) {
        if matches!(change, GroupChange::Left) {
            self.participation
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .retain_images(|group| group != openid);
        }
        let result = match change {
            GroupChange::Discovered => {
                super::super::groups::discovered(&self.store, openid, now, &self.node_id)
            }
            GroupChange::Left => {
                super::super::groups::left(&self.store, openid, now, &self.node_id)
            }
            GroupChange::Rejected => {
                super::super::groups::rejected(&self.store, openid, now, &self.node_id)
            }
        };
        match result.and_then(|_| super::super::groups::load(&self.store)) {
            Ok(roster) => self.roster = roster,
            Err(error) => tracing::debug!("QQ 群名册更新失败 ({:?})", error.kind()),
        }
        if matches!(change, GroupChange::Discovered) {
            self.fetch_group_names(now);
        }
    }
}
