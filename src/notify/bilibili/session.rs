//! Observation and bounded room identity; no paid calls.
use super::*;

pub(super) async fn prepare(
    room: &Arc<Mutex<Room>>,
    ctx: &Context,
    account: &account::AccountSnapshot,
    guard: &Guard,
) -> bool {
    let changed = {
        let held = room.lock().unwrap_or_else(|p| p.into_inner());
        held.id != account.room_id
            || held.binding
                != (
                    account.uid,
                    account.generation,
                    account.credential_revision,
                    account.local_epoch,
                )
            || held.owner.as_ref() != Some(&ctx.permit)
    };
    let revision = ctx
        .store
        .revision(llm::memory::bilibili::RECORD)
        .ok()
        .flatten();
    if !changed
        && room
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .restored_revision
            == revision
    {
        return true;
    }
    let restored = match llm::memory::bilibili::load(&ctx.store) {
        Ok(value) => value,
        Err(_) => return false,
    };
    let at = now();
    let mut held = room.lock().unwrap_or_else(|p| p.into_inner());
    if !(guard)() {
        return false;
    }
    if changed {
        held.abort();
        *held = Room {
            id: account.room_id,
            binding: (
                account.uid,
                account.generation,
                account.credential_revision,
                account.local_epoch,
            ),
            owner: Some(ctx.permit.clone()),
            ..Room::default()
        };
        llm::memory::lock(&ctx.memory).rotate_bilibili();
    }
    held.restored_revision = revision;
    if let Some(record) = restored.filter(|record| record.control.room_id == account.room_id) {
        let control = record.control;
        held.tasks.restore_control(&control.tasks, at);
        held.judge.restore_control(&control.judge, at);
        held.book
            .restore_control(&group(account.room_id), &control.social, at);
        llm::memory::lock(&ctx.memory).restore_asked(
            llm::memory::Scope::Bilibili(account.room_id),
            &control.asked,
            at,
        );
        held.unknown_until = held.unknown_until.max(control.unknown_until.max(
            if at.saturating_sub(control.at) > 2 * CHECKPOINT_SECS {
                control.at.saturating_add(3600)
            } else {
                0
            },
        ));
    }
    true
}

pub(super) async fn handle(room: &Arc<Mutex<Room>>, mut event: ChatEvent, alive: &Arc<AtomicBool>) {
    let Some((ctx, account, policy, guard)) = resolve(alive) else {
        return;
    };
    if event.room_id != account.room_id || !prepare(room, &ctx, &account, &guard).await {
        return;
    }
    if let Some(emote) = &event.emoticon {
        event.text = crate::notify::stickers::bilibili::history(
            &ctx.store,
            event.room_id,
            &emote.unique,
            &emote.name,
        );
    }
    let id = event.message_id.clone().unwrap_or_else(|| {
        let mut held = room.lock().unwrap_or_else(|p| p.into_inner());
        held.input_seq = held.input_seq.wrapping_add(1);
        format!("local:{}", held.input_seq)
    });
    let key = group(event.room_id);
    let author = event.uid.map(|uid| uid.to_string());
    let replied = replies_to_bot(&event, &account, &llm::memory::lock(&ctx.memory));
    let signal = if replied {
        Signal::ReplyToBot
    } else if crate::notify::routing::calls_bot(
        &event.text,
        &ctx.settings
            .load()
            .ok()
            .map(|s| s.config.0.llm.aliases.clone())
            .unwrap_or_default(),
    ) {
        Signal::NameHit
    } else {
        Signal::Skip
    };
    {
        let mut held = room.lock().unwrap_or_else(|p| p.into_inner());
        if !(guard)() {
            return;
        }
        held.last_input = now();
        if event.automation {
            held.observe_automation(&event, &id, &account, &mut llm::memory::lock(&ctx.memory));
            return;
        }
        let line = llm::room::LogLine::member(
            event.at,
            author.as_deref(),
            &event.text,
            false,
            crate::notify::format::emoji_only(&event.text),
            &id,
        )
        .quoting(event.reply_message_id.as_ref().map(|_| llm::room::Quoted {
            text: String::new(),
            ours: replied,
        }));
        let entry = held
            .book
            .entry_from(&key, event.at, line, signal, author.as_deref());
        if entry != participation::Entry::Proceed
            || event.command
            || event.ambiguous_self
            || !policy.enabled
        {
            return;
        }
    }
    turn::admit(room, Candidate { event, id }, alive).await;
}

impl Room {
    /// Only an ID registered by the actual send can charge its original reply.
    /// Late unknown output remains history without arming a different turn.
    fn observe_automation(
        &mut self,
        event: &ChatEvent,
        id: &str,
        account: &account::AccountSnapshot,
        memory: &mut llm::memory::Memory,
    ) {
        let scope = llm::memory::Scope::Bilibili(event.room_id);
        let key = &group(event.room_id);
        if !id.is_empty() && memory.was_said(scope, id) {
            return;
        }
        memory.note_said(scope, id);
        if event.automation_reply
            && event.uid == Some(account.uid)
            && event.automation_generation
                == Some((account.generation, account.credential_revision))
        {
            self.replies
                .retain(|origin| event.at.saturating_sub(origin.at) <= 90);
            let known = self
                .replies
                .iter()
                .position(|origin| origin.ids.iter().any(|known| known == id));
            let fact = known
                .and_then(|index| self.replies.get_mut(index))
                .map(|origin| {
                    let charge = !origin.charged;
                    origin.charged = true;
                    (
                        origin.source.clone(),
                        origin.trigger,
                        origin.purpose,
                        charge,
                    )
                });
            if let Some((source, trigger, purpose, charge)) = fact {
                self.book.observe_reply(
                    key,
                    event.at,
                    trigger,
                    purpose,
                    &source,
                    &event.text,
                    id,
                    charge,
                );
            } else {
                self.book.observe_other_bot(
                    key,
                    event.at,
                    llm::room::LogLine::bot(event.at, &event.text, id),
                );
            }
        } else if event.automation_generation
            == Some((account.generation, account.credential_revision))
        {
            self.book.note_notice(key, event.at, &event.text, id);
        } else {
            self.book.observe_other_bot(
                key,
                event.at,
                llm::room::LogLine::notice(event.at, &event.text, id),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::test_support::TestStore;

    #[test]
    fn unknown_late_echo_does_not_charge_new_reply_and_registered_fragments_charge_once() {
        let tmp = TestStore::new("bili-echo-source");
        let mut cfg = crate::test_support::config("bili-echo-source", 1);
        cfg.cluster.enabled = false;
        cfg.bililive.room = 42;
        cfg.bililive.credentials = crate::config::Credentials {
            sessdata: "session".into(),
            bili_jct: "csrf".into(),
            dede_user_id: "222".into(),
            ..Default::default()
        };
        let account = account::snapshot_from(&tmp.1, &cfg).unwrap().unwrap();
        let info = serde_json::json!([[], "上一轮迟到的输出", [222, "bot"]]);
        let mut echo = crate::danmaku_bot::events::parse(42, &info, 100).unwrap();
        echo.automation = true;
        echo.automation_reply = true;
        echo.automation_generation = Some((account.generation, account.credential_revision));
        let mut room = Room::default();
        let mut memory = llm::memory::Memory::new();
        let key = group(42);
        room.replies.push_back(ReplyOrigin {
            ids: Vec::new(),
            inflight: true,
            source: "new-viewer-question".into(),
            trigger: llm::Trigger::NameHit,
            purpose: llm::decide::Purpose::Conversation,
            at: 100,
            charged: false,
        });
        room.observe_automation(&echo, "old-wire-id", &account, &mut memory);
        assert!(!room.replies[0].charged);
        assert!(room.replies[0].ids.is_empty());
        assert_eq!(room.book.post_bot_armed_at(&key), None);
        assert_eq!(room.book.control(&key, 100).fatigue, 0.0);

        // This is the exact ID registration performed before events::finish
        // releases an early echo; same-generation/UID alone was insufficient.
        room.replies[0].ids = vec!["new-fragment-1".into(), "new-fragment-2".into()];
        echo.text = "当前回答第一条".into();
        room.observe_automation(&echo, "new-fragment-1", &account, &mut memory);
        let charged = room.book.control(&key, 100).fatigue;
        assert!(charged > 0.0);
        assert!(room.replies[0].charged);
        assert_eq!(room.book.post_bot_armed_at(&key), Some(100));
        echo.text = "当前回答第二条".into();
        room.observe_automation(&echo, "new-fragment-2", &account, &mut memory);
        room.observe_automation(&echo, "new-fragment-2", &account, &mut memory);
        assert_eq!(room.book.control(&key, 100).fatigue, charged);
        let transcript =
            room.book
                .transcript(&key, "", 100, llm::room::TranscriptBudget::default());
        assert_eq!(transcript.said.len(), 3);
        assert!(transcript
            .said
            .iter()
            .all(|row| row.line.speaker == llm::room::Speaker::Bot));
    }
}
