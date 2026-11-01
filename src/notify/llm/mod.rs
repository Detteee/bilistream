//! The group assistant: one passive text reply per @, through the operator's
//! own relay.
//!
//! Everything here is best effort and off by default. A reply costs at most two
//! relay calls and never touches the worker tick, the relay loop, or the
//! heartbeat; a slow or dead relay only loses its own answer.
//!
//! Layer order (each may only depend on the ones above it):
//!
//! ```text
//! worker  →  llm  →  complete (network) / prompt (text) / memory (state)
//! ```
//!
//! The vocabulary the three halves share lives here, so none of them has to
//! depend on a sibling. Relay URL validation stays in
//! [`crate::notify::config::llm_base_url_allowed`]: one guard for the panel and
//! the wire alike.

pub mod brief;
pub(crate) mod comment;
pub(crate) mod complete;
pub(crate) mod decide;
pub(crate) mod knowledge;
pub(crate) mod meme;
pub(crate) mod memory;
pub(crate) mod models;
pub(crate) mod packs;
pub(crate) mod picture;
pub(crate) mod prompt;
pub(crate) mod room;
pub(crate) mod search;
pub(crate) mod tools;

use std::sync::{Arc, Mutex};

use crate::notify::config::{LlmConfig, LlmMemory, LlmTools};
use crate::notify::format;
use crate::notify::group_send;
use crate::notify::outbound;
use crate::notify::stickers;
use crate::notify::store::LlmProvider;
use crate::storage::Store;

pub(crate) use complete::Route;

/// The only text a failure ever produces. No host, no status URL, no relay
/// message: the group asked the bot a question, not for an incident report.
pub(crate) const FAILED_LINE: &str = "这会儿接不上";

/// Keep both ends when a block is too long: the head says what it is about and
/// the tail is the most recently added, so cutting only the middle loses the
/// least. The marker matters — without it the model reads a truncated list as
/// the whole truth.
///
/// Shared by the summary and the distillation prompt, because two copies of
/// this arithmetic would drift and only one of them would keep the marker.
pub(crate) fn retain_ends(text: &str, cap: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= cap {
        return text.to_string();
    }
    let head_len = cap.div_ceil(2);
    let tail_len = cap - head_len;
    let head: String = chars[..head_len].iter().collect();
    let tail: String = chars[chars.len() - tail_len..].iter().collect();
    format!("{head}\n…\n{tail}\n（部分内容未注入）")
}

/// Which relay to use for one reply, in order, or nothing at all.
///
/// A provider entry and its sealed credentials are paired by `id`: the panel
/// edits them as one card, so a provider with no key is simply absent rather
/// than half-configured. Records written before ids existed fall back to the
/// index, which is the order they were written in. The selection is rebuilt per
/// reply because `wants_vision` changes which model is the right one.
pub(crate) fn plan_routes(
    cfg: &LlmConfig,
    providers: &[LlmProvider],
    wants_vision: bool,
) -> Vec<Route> {
    let mut routes = Vec::new();
    for (index, entry) in cfg.providers.iter().enumerate() {
        let Some(secret) = secret_for(entry, providers, index) else {
            continue;
        };
        if !secret.is_set() || !crate::notify::config::llm_base_url_allowed(&secret.base_url) {
            continue;
        }
        let Some(model) = pick_model(entry, &cfg.model, wants_vision) else {
            continue;
        };
        routes.push(Route::new(entry, secret.clone(), model.clone()));
        if routes.len() == complete::MAX_ROUTES {
            break;
        }
    }
    routes
}

/// The sealed half of a provider entry: by `id` when both sides have one, by
/// position otherwise (a record from before ids existed).
pub(crate) fn secret_for<'a>(
    entry: &crate::notify::config::Provider,
    providers: &'a [LlmProvider],
    index: usize,
) -> Option<&'a LlmProvider> {
    let id = entry.id.trim();
    if id.is_empty() {
        // A record from before ids existed: position is all there is.
        return providers.get(index);
    }
    // An id with no secret is a provider whose key was deleted — never fall
    // back to the position, which is how a key would land on the wrong card.
    providers.iter().find(|provider| provider.id == id)
}

/// Whether the assistant could answer right now. One definition, so the panel
/// and the worker cannot disagree about what "configured" means.
pub(crate) fn ready(cfg: &LlmConfig, providers: &[LlmProvider]) -> bool {
    cfg.enabled && !plan_routes(cfg, providers, false).is_empty()
}

/// The model this catalog should answer with: the operator's pick when it fits
/// the turn, otherwise the first one that does. A picture outranks the pick,
/// because a text-only model would reject the whole request.
fn pick_model<'a>(
    catalog: &'a crate::notify::config::Provider,
    wanted: &str,
    wants_vision: bool,
) -> Option<&'a crate::notify::config::LlmModel> {
    let picked = catalog.models.iter().find(|model| model.id == wanted);
    if wants_vision {
        if let Some(model) = picked.filter(|model| model.vision) {
            return Some(model);
        }
        if let Some(model) = catalog.models.iter().find(|model| model.vision) {
            return Some(model);
        }
    }
    picked.or_else(|| catalog.models.first())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_carries_the_speaker_so_rounds_are_not_one_person() {
        let rounds = vec![("在播啥".to_string(), "小A在播".to_string())];
        assert_eq!(
            replay(rounds.clone(), memory::Scope::Group(3)),
            vec![("群友：在播啥".to_string(), "小A在播".to_string())]
        );
        assert_eq!(
            replay(rounds, memory::Scope::Direct),
            vec![("对方：在播啥".to_string(), "小A在播".to_string())]
        );
    }
    use crate::notify::config::{LlmModel, Protocol, Provider};

    fn model(id: &str, vision: bool) -> LlmModel {
        LlmModel {
            id: id.to_string(),
            max_tokens: 512,
            vision,
            ..LlmModel::default()
        }
    }

    fn entry(id: &str, models: Vec<LlmModel>) -> Provider {
        Provider {
            id: id.to_string(),
            name: "provider".to_string(),
            protocol: Protocol::ChatCompletions,
            models,
            ..Provider::default()
        }
    }

    fn secret(id: &str, key: &str) -> LlmProvider {
        LlmProvider::new(id, "https://relay.example.com", key)
    }

    fn config(providers: Vec<Provider>, model: &str) -> LlmConfig {
        LlmConfig {
            enabled: true,
            model: model.to_string(),
            providers,
            ..LlmConfig::default()
        }
    }

    fn ids(routes: &[Route]) -> Vec<&str> {
        routes.iter().map(|route| route.model.id.as_str()).collect()
    }

    #[test]
    fn a_disabled_assistant_is_never_ready() {
        let mut cfg = config(vec![entry("p1", vec![model("a", false)])], "a");
        let providers = vec![secret("p1", "k")];
        assert!(ready(&cfg, &providers));
        cfg.enabled = false;
        assert!(!ready(&cfg, &providers));
    }

    #[test]
    fn a_provider_without_a_key_is_skipped_rather_than_half_used() {
        let cfg = config(
            vec![
                entry("p1", vec![model("a", false)]),
                entry("p2", vec![model("b", false)]),
            ],
            "a",
        );
        let providers = vec![secret("p1", ""), secret("p2", "k")];
        assert!(
            !ready(&cfg, &providers[..1]),
            "the first provider has no key"
        );
        let routes = plan_routes(&cfg, &providers, false);
        assert_eq!(ids(&routes), ["b"], "only the keyed provider answers");
    }

    #[test]
    fn a_provider_url_that_could_not_be_used_plans_no_route() {
        let cfg = config(vec![entry("p1", vec![model("a", false)])], "a");
        let plain = LlmProvider::new("p1", "http://relay.example.com", "k");
        assert!(plan_routes(&cfg, &[plain], false).is_empty());
        assert!(!ready(&cfg, &[]), "no provider means nothing to call");
    }

    #[test]
    fn a_key_follows_its_id_when_a_row_above_it_is_deleted() {
        // Two providers; the panel deletes the first one. Without ids the
        // second one's key would slide onto the first one's address.
        let cfg = config(vec![entry("p2", vec![model("b", false)])], "b");
        let providers = vec![secret("p2", "key-b")];
        let routes = plan_routes(&cfg, &providers, false);
        assert_eq!(ids(&routes), ["b"]);

        let wrong = vec![secret("p1", "key-a")];
        assert!(
            plan_routes(&cfg, &wrong, false).is_empty(),
            "no key under this id and no room to fall back"
        );
    }

    #[test]
    fn records_without_ids_still_pair_by_position() {
        let cfg = config(
            vec![
                entry("", vec![model("a", false)]),
                entry("", vec![model("b", false)]),
            ],
            "b",
        );
        let providers = vec![secret("p1", "k1"), secret("p2", "k2")];
        assert_eq!(ids(&plan_routes(&cfg, &providers, false)), ["a", "b"]);
    }

    #[test]
    fn the_picture_outranks_the_operators_pick() {
        let cfg = config(
            vec![entry("p1", vec![model("text", false), model("eyes", true)])],
            "text",
        );
        let providers = vec![secret("p1", "k")];
        assert_eq!(
            ids(&plan_routes(&cfg, &providers, false)),
            ["text"],
            "a text turn honours the pick"
        );
        assert_eq!(
            ids(&plan_routes(&cfg, &providers, true)),
            ["eyes"],
            "a text-only model would reject the whole request"
        );
    }

    #[test]
    fn a_picture_with_no_vision_model_still_answers_in_text() {
        let cfg = config(vec![entry("p1", vec![model("text", false)])], "text");
        assert_eq!(
            ids(&plan_routes(&cfg, &[secret("p1", "k")], true)),
            ["text"]
        );
    }

    #[test]
    fn only_two_providers_are_planned_even_with_three_configured() {
        let cfg = config(
            vec![
                entry("p1", vec![model("a", false)]),
                entry("p2", vec![model("b", false)]),
                entry("p3", vec![model("c", false)]),
            ],
            "a",
        );
        let providers = vec![secret("p1", "k1"), secret("p2", "k2"), secret("p3", "k3")];
        assert_eq!(
            ids(&plan_routes(&cfg, &providers, false)),
            ["a", "b"],
            "the third provider is capacity, not a retry budget"
        );
    }

    #[test]
    fn a_stale_model_pick_falls_back_to_the_first_model() {
        let cfg = config(vec![entry("p1", vec![model("a", false)])], "gone");
        assert_eq!(ids(&plan_routes(&cfg, &[secret("p1", "k")], false)), ["a"]);
    }

    #[test]
    fn a_provider_with_no_models_plans_nothing() {
        let cfg = config(vec![entry("p1", Vec::new())], "");
        assert!(plan_routes(&cfg, &[secret("p1", "k")], false).is_empty());
        assert!(!ready(&cfg, &[secret("p1", "k")]));
    }
}

/// Which way this reply got started. Decided by the worker before the model
/// sees anything, so it is a fact about the event, not a hint the model may
/// reinterpret.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Trigger {
    /// Someone `@`-ed the bot: the only trigger QQ's passive API needs.
    Mention,
    /// The message quotes one of our own recent messages.
    ReplyToBot,
    /// The text contains one of [`super::worker::BOT_ALIASES`].
    NameHit,
    /// The text talks about streams without naming the bot (an operator-chosen
    /// word list, not a guess).
    TopicHit,
    /// Nothing asked for it; the dice did.
    Chance,
    /// It lands right after our own line with nobody else in between, so it is
    /// plainly the other half of the same exchange (`可爱`, `再发`).
    Continue,
    /// The decision model read an unaddressed line and said it is worth an
    /// answer. The judge is the only door that can open on its own say-so.
    Judged,
}

impl Trigger {
    /// Stable name for the panel's decision list.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Mention => "mention",
            Self::ReplyToBot => "reply",
            Self::NameHit => "name",
            Self::TopicHit => "topic",
            Self::Chance => "chance",
            Self::Continue => "continue",
            Self::Judged => "judged",
        }
    }

    /// Whether this turn counts as density-proactive (DoorPolicy). Matches the
    /// unasked streak / density window; `@` / quote / name are direct calls.
    pub(crate) fn unasked(self) -> bool {
        matches!(
            self,
            Self::Continue | Self::TopicHit | Self::Chance | Self::Judged
        )
    }
}

/// Everything one reply needs, resolved by the worker before it spawns.
///
/// The worker owns every decision that reads shared state (roster tick, ready,
/// budgets, the reply slot), so a `Job` is already the answer to "yes, go".
/// `run` then only talks to the network and the store, which keeps the spawn
/// cheap and lets a test drive `run` with a hand-built job.
pub(crate) struct Job {
    pub(crate) sender: group_send::Sender,
    /// The 25 s, no-redirect client. Separate from the QQ one on purpose.
    pub(crate) http: reqwest::Client,
    /// At most two relays, in order. Empty means nothing could be tried.
    pub(crate) routes: Vec<Route>,
    pub(crate) store: Arc<Store>,
    pub(crate) memory: Arc<Mutex<memory::Memory>>,
    /// Held until `run` returns; dropping it frees the slot even on a panic.
    pub(crate) lease: memory::Lease,
    /// The memory bucket this reply belongs to.
    pub(crate) scope: memory::Scope,
    /// Who to answer and which of their messages opens the passive window:
    /// a `group_openid` for a group, the admin's `openid` for private chat.
    pub(crate) openid: String,
    /// What the outbound gate allowed this turn to be: a passive reply to a
    /// named message with its own sequence number, or an active push.
    pub(crate) reply: outbound::Reply,
    /// Shared with the worker so a refusal teaches the gate to slow down.
    pub(crate) gate: Arc<Mutex<outbound::Gate>>,
    pub(crate) user_text: String,
    /// Why the bot is answering. Only shapes the prompt: whether to answer at
    /// all was already decided.
    pub(crate) trigger: Trigger,
    /// `author.member_openid` of the person being answered, if the frame named
    /// one. Hashed once and never logged: it is the input to a member profile,
    /// not a field the record may carry.
    pub(crate) speaker: Option<String>,
    /// Whether member profiles may be read and written for this turn.
    pub(crate) members: bool,
    /// QQ attachment URL. Fetched only when a vision model is planned, and
    /// never handed to the relay as a URL.
    pub(crate) image_url: Option<String>,
    /// Operator switches, copied so a settings save mid-reply cannot change
    /// what this one reply is allowed to do.
    pub(crate) pins: Vec<String>,
    pub(crate) episodic: bool,
    pub(crate) knowledge: bool,
    /// OperatorDocs prefer packs for this turn (sanitized copy from cfg).
    pub(crate) knowledge_prefer_packs: Vec<String>,
    /// OperatorDocs prefer doc ids for this turn (sanitized; OR with packs).
    pub(crate) knowledge_prefer_docs: Vec<String>,
    /// The member-only slice of the room transcript, already capped by
    /// [`room::RoomLog::reply_excerpt`]. Empty in private chat.
    pub(crate) room: Vec<room::LogLine>,
    /// The message the member quoted, when the line that opened this turn was
    /// a QQ quote. `None` in private chat. Kept beside [`Self::user_text`],
    /// never inside it: 查询, the emoji check and history still read only what
    /// the member typed.
    pub(crate) quote: Option<room::Quoted>,
    /// How the decision model suggested answering this line. Only the judged
    /// path fills it in; every other door leaves it `None` and the reply prompt
    /// is byte-for-byte what it was before.
    pub(crate) brief: Option<brief::Brief>,
    pub(crate) stickers: Vec<String>,
    /// The web lookup tool, when the operator turned it on and its key (if any)
    /// is present. `None` means no web_search/read_page this turn.
    pub(crate) search: Option<Arc<search::Search>>,
    /// Allowlist knobs for this turn (`kb_search` default-off). Copied so a
    /// panel save mid-reply cannot change what this reply may offer.
    pub(crate) tools_cfg: LlmTools,
    pub(crate) now: u64,
    /// ChatMemory knobs for this turn (short ring / window summary / extract).
    pub(crate) memory_cfg: LlmMemory,
    /// Reply came from a Force-Jev / post_bot / inflight-drain yes. Shapes the
    /// 【怎么聊】 force line in the reply prompt; false on every other door.
    pub(crate) force_followup: bool,
}

/// The lookup tool this reply may use, if the operator turned it on.
///
/// Built per reply from the live settings rather than cached on the worker: the
/// switch has to be able to follow a panel save without a restart.
pub(crate) fn search_of(
    cfg: &LlmConfig,
    keys: &std::collections::BTreeMap<String, zeroize::Zeroizing<String>>,
) -> Option<Arc<search::Search>> {
    // The switch and the provider list are separate; turning the switch off
    // must win, or the panel's "关闭" would still send lookups.
    if !cfg.search.enabled {
        return None;
    }
    search::Search::new(&cfg.search, keys).map(Arc::new)
}

/// 去掉正文末尾的表情包标记，返回「要发的文本」与「要发的表情名」。
///
/// 标记是 `[[sticker:名字]]`，一条只认一个（取最后一个合法的）。其余写法不合法
/// 的一律当普通文本：名字为空、太长、带换行或方括号、根本没闭合。模型写出不
/// 存在的名字也走这条路 —— 名字只用来在清单里查，查不到就等于没写。
pub(crate) fn split_sticker(raw: &str) -> (String, Option<String>) {
    const OPEN: &str = "[[sticker:";
    let mut text = raw.to_string();
    let mut name: Option<String> = None;
    while let Some(start) = text.rfind(OPEN) {
        let tail = text[start + OPEN.len()..].to_string();
        let Some(end) = tail.find("]]") else { break };
        let candidate = tail[..end].trim().to_string();
        let after = tail[end + 2..].to_string();
        let usable = !candidate.is_empty()
            && candidate.chars().count() <= crate::notify::stickers::MAX_NAME_CHARS
            && !candidate.contains(['[', ']', '\n', '\r']);
        if name.is_none() && usable {
            name = Some(candidate);
        }
        text = format!("{}{}", &text[..start], after);
    }
    (text.trim().to_string(), name)
}

/// 表情包发不出去时拿来顶替的一句话。空消息会被 QQ 拒收，群里就静默了；
/// 这比没有回应更糟，所以宁可用一句实话占位。
const STICKER_FALLBACK: &str = "表情包这边没发出去，等会儿再试。";

/// 模型只回了空白（或只回了一个没用的标记）时的兜底。同样是为了不留静默。
const EMPTY_FALLBACK: &str = "这句我没接上，你再说一遍？";

/// 对方只发了一个表情、模型却没接住时的兜底。不要再让人「再说一遍」：
/// 表情本身没有话可复述，换一句接住这个动作就够了。
const STICKER_ONLY_FALLBACK: &str = "这表情我收下了。";

/// 消息正文是空的、也没有图：平台没转过来，或者对方只发了一个残破的附件。
const BLANK_FALLBACK: &str = "嗯？";

/// 只写标记、不写正文时给图配的一句。QQ 的被动消息正文不能是空的，而
/// 「发个表情包」这种情形本来也不需要正文。
const STICKER_CAPTION: &str = "看这个";

/// 发一条带表情的被动回复；标记找不到图或 QQ 拒收都返回 `None`，让调用方
/// 退回纯文本。
async fn send_sticker(job: &Job, caption: &str, name: &str) -> Option<group_send::Outcome> {
    if !job.stickers.iter().any(|offered| offered == name) {
        return None;
    }
    // An active push carries no sticker: the gallery is an answer, and there
    // is nothing left to answer.
    let outbound::Reply::Passive(ticket) = &job.reply else {
        return None;
    };
    let caption = if caption.trim().is_empty() {
        STICKER_CAPTION
    } else {
        caption
    };
    let item = stickers::by_key(&job.store, name)?;
    let (bytes, _) = stickers::read(&job.store, &item.file)?;
    let outcome = group_send::reply_sticker(
        &job.sender,
        &job.openid,
        &ticket.msg_id,
        ticket.seq,
        caption,
        &item.file,
        &bytes,
    )
    .await;
    job.observe(&outcome);
    outcome.sent.then_some(outcome)
}

/// Replay earlier rounds with the speaker tagged.
///
/// In a group every earlier line came from a different person, and a model that
/// reads them as one conversation starts attributing its own answers to
/// "somebody" and then arguing with them. Private chat is the one place where
/// it really is the same person every time, so it gets its own tag.
fn replay(history: Vec<(String, String)>, scope: memory::Scope) -> Vec<(String, String)> {
    let speaker = match scope {
        memory::Scope::Group(_) => "群友",
        memory::Scope::Direct => "对方",
    };
    history
        .into_iter()
        .map(|(user, assistant)| (format!("{speaker}：{user}"), assistant))
        .collect()
}

/// Answer one message, or say one short line and stop.
///
/// Every step degrades to "less context" rather than "no reply": a dead
/// attachment, an unreadable memory record, or a missing snapshot each cost
/// their own contribution and nothing else. Only the relay call itself is
/// allowed to end the attempt without a send.
pub(crate) async fn run(job: Job) -> Option<String> {
    // The lease is the proof this reply owns the slot, so it is also where the
    // scope comes from: holding it keeps the slot, dropping it frees the slot.
    let scope = job.lease.scope();
    let image = match job.image_url.as_deref() {
        Some(url) if job.routes.iter().any(|route| route.model.vision) => {
            complete::fetch_image(&job.http, url).await
        }
        _ => None,
    };

    let history = replay(memory::lock(&job.memory).turns(scope, job.now), scope);
    let recalled = recall(&job);
    // Only the speaker's own profile, and only in the group it belongs to: the
    // lookup is keyed by the salted hash of the openid, so "somebody else's
    // dossier" is not a mistake this call can make.
    let member = match job.speaker.as_deref() {
        Some(openid) if job.members => memory::profile(&job.store, scope, openid),
        _ => None,
    };
    let local_id = match job.scope {
        memory::Scope::Group(id) => Some(id),
        _ => None,
    };
    // What the member is asking about: their words, then the words they
    // quoted. 「真的吗」 under a quoted claim matches nothing on its own.
    let asked = match job
        .quote
        .as_ref()
        .filter(|quote| !quote.text.trim().is_empty())
    {
        Some(quote) => format!("{} {}", job.user_text, quote.text),
        None => job.user_text.clone(),
    };
    let knowledge = {
        let static_hits = if job.knowledge {
            memory::lock(&job.memory).knowledge(&job.store, &asked)
        } else {
            Vec::new()
        };
        let query = job
            .brief
            .as_ref()
            .map(|b| b.search_query.trim())
            .filter(|q| !q.is_empty())
            .unwrap_or(asked.as_str());
        knowledge::reply_knowledge(
            &job.store,
            query,
            local_id,
            static_hits,
            job.knowledge,
            &job.knowledge_prefer_packs,
            &job.knowledge_prefer_docs,
        )
    };
    // MemeGlossary inject: local-only, gated by ask-like heuristic (Q3).
    let meme_hits = if job.tools_cfg.meme_glossary_enabled {
        meme::inject_hits(&job.store, &job.user_text, local_id)
    } else {
        Vec::new()
    };
    let meme_lines = meme::render_inject_lines(&meme_hits);
    let snapshot = snapshot().await;
    let context = prompt::Context {
        snapshot: snapshot.as_deref(),
        pins: &job.pins,
        recalled: &recalled,
        member: member.as_deref(),
        knowledge: &knowledge,
        memes: &meme_lines,
        room: &job.room,
        brief: job.brief.as_ref(),
        stickers: &job.stickers,
        picture: image.as_ref().map(|picture| picture.picture),
        unasked: job.trigger.unasked(),
        continuing: matches!(job.trigger, Trigger::Continue),
        force_followup: job.force_followup,
        search: job.search.is_some(),
    };

    let mut messages = prompt::assemble(&card(&job.store), &history, &job.user_text, &context);
    // The quote joins the member's turn after assembly: the blank / emoji-only
    // rules in the reference block are about what the member typed.
    if let (Some(quote), Some(turn)) = (job.quote.as_ref(), messages.last_mut()) {
        turn.content = prompt::quoted_turn(quote, &job.user_text);
    }
    // Whether the picture actually reached the turn, not merely whether one was
    // planned: a failed download leaves a blank text turn behind.
    let picture_seen = image.is_some();
    if let (Some(image), Some(turn)) = (image, messages.last_mut()) {
        turn.image = Some(image);
    }

    let turn_tools =
        tools::TurnTools::for_turn(job.search.clone(), &job.tools_cfg, &job.store, local_id);
    let text = match complete::chat(&job.http, &job.routes, &messages, turn_tools.as_ref()).await {
        Ok(text) => text,
        Err(fail) => {
            tracing::debug!("LLM 助手：中转未答（{:?}），回短句", fail);
            let outcome = send(&job, FAILED_LINE).await;
            log_outcome(&job, &outcome);
            return outcome.sent.then(|| FAILED_LINE.to_string());
        }
    };
    // 表情包标记只按名字查本地清单，查不到就当没写过：正文照发。
    let (mut text, sticker) = split_sticker(&text);
    let mut sticker_sent: Option<String> = None;
    let outcome = match sticker.as_deref() {
        Some(name) if matches!(scope, memory::Scope::Group(_)) => {
            match send_sticker(&job, &text, name).await {
                Some(outcome) => {
                    sticker_sent = Some(name.to_string());
                    outcome
                }
                None => {
                    // 只写了标记、没写正文时，标记被吃掉就是一条空消息：QQ 拒收，
                    // 群里什么都不出现。宁可说一句，也不要静默。
                    if text.trim().is_empty() {
                        text = STICKER_FALLBACK.to_string();
                    }
                    send(&job, &text).await
                }
            }
        }
        _ => {
            if text.trim().is_empty() {
                text = if !picture_seen && format::emoji_only(&job.user_text) {
                    STICKER_ONLY_FALLBACK.to_string()
                } else if job.user_text.trim().is_empty() && !picture_seen {
                    BLANK_FALLBACK.to_string()
                } else {
                    EMPTY_FALLBACK.to_string()
                };
            }
            send(&job, &text).await
        }
    };
    if !outcome.sent {
        // The relay answered but QQ refused the message: the group never saw
        // this turn, so remembering it would teach the next reply from a reply
        // that never happened.
        log_outcome(&job, &outcome);
        return None;
    }
    log_outcome(&job, &outcome);
    {
        // What the group saw stays in the history as what it saw: a caption plus
        // a sticker. Without the marker the next turn reads its own sticker as a
        // plain sentence and starts explaining the picture it just sent.
        let remembered = match sticker_sent.as_deref() {
            Some(name) => format!("{text}\n[[sticker:{name}]]"),
            None => text.clone(),
        };
        remember_after_send(&job, scope, &job.user_text, &remembered).await;
        // Keep the handles QQ gave us so a later message quoting it can be
        // answered without an `@`. A quote names the message by `ref_idx`; the
        // id is kept too in case a frame carries `message_reference` instead.
        // A missing handle costs only that trigger.
        if matches!(scope, memory::Scope::Group(_)) {
            let mut memory = memory::lock(&job.memory);
            for id in [outcome.id.as_deref(), outcome.ref_idx.as_deref()]
                .into_iter()
                .flatten()
            {
                memory.note_said(scope, id);
            }
        }
    }
    // Private chat keeps the short-term ring and nothing more: what the admin
    // says one-to-one is not material for a group's episodes, and a distilled
    // fact could only ever surface in a group that never heard it.
    if (job.episodic || job.members) && matches!(scope, memory::Scope::Group(_)) {
        distill(&job, &text);
    }
    maybe_periodic_extract(&job);
    Some(text)
}

/// Say once what actually reached QQ. The judge used to log "接" before the
/// event was even queued; this line is the only place where "sent" means sent.
fn log_outcome(job: &Job, outcome: &group_send::Outcome) {
    let mode = match job.reply {
        outbound::Reply::Passive(_) => "passive",
        outbound::Reply::Active => "active",
    };
    tracing::info!(
        sent = outcome.sent,
        id = ?outcome.id,
        code = ?outcome.code,
        http = outcome.http,
        trigger = ?job.trigger,
        mode,
        "QQ 群助手发送结果"
    );
}

/// One passive text reply. The single exit for everything the assistant says,
/// which is what makes the delink-and-clip contract hold for all of it.
///
/// The scope picks the door: a private bucket answers the admin in C2C, every
/// other bucket answers in its group. Sending a `Direct` reply to a group (or
/// the reverse) would look like a delivery in the logs and reach nobody, so the
/// channel is derived from the scope rather than passed in beside it.
async fn send(job: &Job, text: &str) -> group_send::Outcome {
    if text.trim().is_empty() {
        // A blank passive message is refused by QQ: refuse it here instead, so
        // the log says why nothing reached the group.
        tracing::warn!("LLM 助手：正文为空，不发空消息");
        return group_send::Outcome::refused(None, 0);
    }
    // Long answers go out in pieces, one reply each: a single passive message
    // carries far less than a model can write, and truncating it loses the
    // point of the answer. `reply_for` stops at the window's budget.
    let parts = format::chunk(text, format::CHUNK_CHARS);
    let mut outcome = group_send::Outcome::refused(None, 0);
    for (index, part) in parts.iter().enumerate() {
        let Some(reply) = reply_for(job, index) else {
            break;
        };
        let step = send_one(job, &reply, part).await;
        if !step.sent {
            job.observe(&step);
            return step;
        }
        outcome = step;
    }
    outcome
}

/// The reply a chunk goes out on. Every chunk needs its own number: QQ counts
/// each one against the same inbound message, and the window lends four.
fn reply_for(job: &Job, index: usize) -> Option<outbound::Reply> {
    if index == 0 {
        return Some(job.reply.clone());
    }
    let outbound::Reply::Passive(ticket) = &job.reply else {
        return Some(outbound::Reply::Active);
    };
    let chat = match job.scope {
        memory::Scope::Direct => outbound::Chat::C2c,
        memory::Scope::Group(_) => outbound::Chat::Group,
    };
    let mut gate = job
        .gate
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    gate.admit_passive(job.now, chat, &job.openid, Some(&ticket.msg_id))
        .ok()
        .map(outbound::Reply::Passive)
}

async fn send_one(job: &Job, reply: &outbound::Reply, text: &str) -> group_send::Outcome {
    const LIMIT: usize = format::CHUNK_CHARS;
    match (job.scope, reply) {
        (_, outbound::Reply::Active) => {
            group_send::reply_active(&job.sender, &job.openid, LIMIT, text).await
        }
        (memory::Scope::Direct, outbound::Reply::Passive(ticket)) => group_send::Outcome::bare(
            group_send::reply_c2c_passive(
                &job.sender,
                &job.openid,
                &ticket.msg_id,
                ticket.seq,
                LIMIT,
                text,
            )
            .await,
        ),
        (memory::Scope::Group(_), outbound::Reply::Passive(ticket)) => {
            group_send::reply_passive_tracked(
                &job.sender,
                &job.openid,
                &ticket.msg_id,
                ticket.seq,
                LIMIT,
                text,
            )
            .await
        }
    }
}

impl Job {
    /// Tell the outbound gate what QQ thought, so a throttle becomes a pause.
    fn observe(&self, outcome: &group_send::Outcome) {
        if outcome.sent {
            return;
        }
        let mut gate = self
            .gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        gate.observe(self.now, outcome.code, outcome.http, None);
    }
}

/// E: the episodes that match what is being asked, not just the one sentence
/// that happens to be the current turn.
///
/// The query is the message plus the tail of the room transcript: 「那你还记得
/// 上次说的吗」 carries no keyword on its own, but the lines right before it do.
/// A broken sealed record costs the episodes, not the reply.
fn recall(job: &Job) -> Vec<String> {
    match memory::load_episodes(&job.store) {
        // The scope goes in, not a pre-filtered slice: making the boundary a
        // parameter of `recall` is what stops a future caller from injecting
        // another group's history by forgetting to filter.
        Ok(episodes) => memory::Memory::recall(
            &episodes,
            job.scope,
            &job.user_text,
            &recall_context(job),
            job.now,
        ),
        Err(_) => {
            tracing::debug!("LLM 助手：情景记忆读取失败，本轮不带记忆");
            Vec::new()
        }
    }
}

/// How much of the room goes into the recall query. Pure keyword matching has
/// no embedding to fall back on, so context is the only thing that turns
/// 「还记得吗」 into a lookup; a few lines are enough and keep the query well
/// inside [`memory::QUERY_TERMS`]' budget.
const RECALL_CONTEXT_LINES: usize = 6;
const RECALL_CONTEXT_CHARS: usize = 240;
const RECALL_LINE_CHARS: usize = 40;

/// What the room was talking about just before this turn, oldest first. Pure
/// keyword matching has no embedding to fall back on, so context is the only
/// thing that turns 「还记得吗」 into a lookup; a few lines are enough.
fn recall_context(job: &Job) -> String {
    let mut context: Vec<String> = Vec::with_capacity(RECALL_CONTEXT_LINES);
    let mut used = 0usize;
    for line in job.room.iter().rev() {
        if context.len() >= RECALL_CONTEXT_LINES || used >= RECALL_CONTEXT_CHARS {
            break;
        }
        // Humans are the main evidence of a topic. A go-live notice is the
        // other one: it is what the group was just told about, so asking
        // "还记得那个台吗" must be able to find it. Our own chatter and the
        // other bot's lines stay out.
        let topical = matches!(line.speaker, room::Speaker::Member(_)) || line.notice;
        if !topical || line.sticker {
            continue;
        }
        let text = line.text.trim();
        if text.is_empty() {
            continue;
        }
        let text: String = text.chars().take(RECALL_LINE_CHARS).collect();
        used += text.chars().count();
        context.push(text);
    }
    context.iter().rev().cloned().collect::<Vec<_>>().join(" ")
}

/// W: what is on air, from the same snapshot the `/查询` picture uses, so the
/// model and the picture cannot disagree about who is live. The same query
/// says whether this restream service is pushing something and which channel:
/// that station line is the only thing in the summary allowed to speak for
/// 「这台」, so the model stops calling a source channel the service itself. A
/// failure is `None` rather than an error: a reply without the snapshot is
/// still a reply.
async fn snapshot() -> Option<String> {
    let query = crate::webui::public::streams::query_streams().await.ok()?;
    // 群里的叫法（面板「频道」里的别名）。没有它，模型只会念频道全称，
    // 群里说的是 kamito，它答的是「紡木こかげ」。
    let alias_text: std::collections::HashMap<String, String> =
        crate::plugins::danmaku::channel_aliases()
            .into_iter()
            .map(|(name, aliases)| (name, aliases.join("、")))
            .collect();
    let live: Vec<prompt::Live<'_>> = query
        .streams
        .iter()
        .filter(|stream| !stream.is_placeholder && stream.status == "live")
        .map(|stream| prompt::Live {
            name: stream.channel_name.as_str(),
            aka: alias_text.get(&stream.channel_name).map(String::as_str),
            title: Some(stream.title.as_str()),
            topic: stream.topic.as_deref(),
            area: stream.suggested_area_name.as_deref(),
            viewers: stream.live_viewers,
        })
        .collect();
    // 预告 是「今晚谁来」的答案，模型不知道就只会说没人在播。时间用同一套
    // UTC+8 短格式，和通知里看到的一致。
    let now = crate::storage::now();
    // Owned first so the formatted time outlives the borrow the structs need.
    struct UpcomingRow {
        name: String,
        title: String,
        area: Option<String>,
        when: Option<String>,
        aka: Option<String>,
    }
    let upcoming_owned: Vec<UpcomingRow> = query
        .streams
        .iter()
        .filter(|stream| !stream.is_placeholder && stream.status == "upcoming")
        .map(|stream| UpcomingRow {
            name: stream.channel_name.clone(),
            title: stream.title.trim().to_string(),
            area: stream.suggested_area_name.clone(),
            when: stream
                .start_scheduled
                .as_deref()
                .and_then(crate::notify::format::unix_secs_from_rfc3339)
                .map(|at| crate::notify::format::short_time(at, now)),
            aka: alias_text.get(&stream.channel_name).cloned(),
        })
        .collect();
    let upcoming: Vec<prompt::Upcoming<'_>> = upcoming_owned
        .iter()
        .map(|row| prompt::Upcoming {
            name: row.name.as_str(),
            aka: row.aka.as_deref(),
            title: Some(row.title.as_str()).filter(|title| !title.is_empty()),
            area: row.area.as_deref(),
            when: row.when.as_deref(),
        })
        .collect();
    let station = prompt::Station {
        restreaming: query.owner_is_restreaming,
        restream: query.restream.as_ref().map(|stream| prompt::Restream {
            name: stream.channel_name.as_str(),
            aka: alias_text.get(&stream.channel_name).map(String::as_str),
            title: stream.title.as_deref(),
        }),
    };
    Some(prompt::brief(&live, &upcoming, station))
}

/// P: the operator's card, or the shipped one when they have not written one.
/// Read per reply from the store cache, so a panel save lands on the next turn.
/// The card as the compose path reads it, for callers outside `run`.
pub(crate) fn persona(store: &Store) -> String {
    card(store)
}

fn card(store: &Store) -> String {
    match crate::notify::store::default_card(store) {
        Ok(card) => card,
        Err(_) => {
            tracing::debug!("LLM 助手：人格卡读取失败，本轮用内置卡");
            String::new()
        }
    }
}

/// Process-local soak counters for window summary (P0-b). Restart clears.
///
/// Reuses `memory.window_summary_ok` / `_failed` log names; this is only the
/// panel/settings_view aggregate. No openid, no summary body, no api_key.
pub(crate) mod window_summary_stats {
    use serde_json::{json, Value};
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};

    pub(crate) const REASONS: &[&str] =
        &["no_route", "empty_or_rejected", "store", "relay", "timeout"];

    struct Counters {
        ok: AtomicU64,
        fail: AtomicU64,
        skipped: AtomicU64,
        by_reason: Mutex<BTreeMap<&'static str, u64>>,
        since_boot_unix: u64,
    }

    fn counters() -> &'static Counters {
        static C: OnceLock<Counters> = OnceLock::new();
        C.get_or_init(|| Counters {
            ok: AtomicU64::new(0),
            fail: AtomicU64::new(0),
            skipped: AtomicU64::new(0),
            by_reason: Mutex::new(BTreeMap::new()),
            since_boot_unix: crate::storage::now(),
        })
    }

    pub(crate) fn record_ok() {
        counters().ok.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_fail(reason: &'static str) {
        let c = counters();
        c.fail.fetch_add(1, Ordering::Relaxed);
        if REASONS.contains(&reason) {
            let mut map = c.by_reason.lock().unwrap_or_else(|e| e.into_inner());
            *map.entry(reason).or_insert(0) += 1;
        }
    }

    pub(crate) fn record_skipped() {
        counters().skipped.fetch_add(1, Ordering::Relaxed);
    }

    /// Read-only shape for `llm.memory_summary_stats` (full by_reason map).
    pub(crate) fn view() -> Value {
        let c = counters();
        let held = c.by_reason.lock().unwrap_or_else(|e| e.into_inner());
        let mut by_reason = serde_json::Map::new();
        for &reason in REASONS {
            by_reason.insert(
                reason.to_string(),
                json!(held.get(reason).copied().unwrap_or(0)),
            );
        }
        json!({
            "ok": c.ok.load(Ordering::Relaxed),
            "fail": c.fail.load(Ordering::Relaxed),
            "skipped": c.skipped.load(Ordering::Relaxed),
            "by_reason": by_reason,
            "since_boot_unix": c.since_boot_unix,
        })
    }

    /// Count a skip when enabled + Group but nothing to summarize.
    pub(crate) fn maybe_count_skip(
        enabled: bool,
        scope: super::memory::Scope,
        dropping_empty: bool,
    ) {
        if enabled && dropping_empty && matches!(scope, super::memory::Scope::Group(_)) {
            record_skipped();
        }
    }

    #[cfg(test)]
    pub(crate) fn reset_for_tests() {
        let c = counters();
        c.ok.store(0, Ordering::Relaxed);
        c.fail.store(0, Ordering::Relaxed);
        c.skipped.store(0, Ordering::Relaxed);
        c.by_reason
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

/// Remember the turn that just reached the group, optionally sealing a window
/// summary when the short Memory ring would drop unsealed turns.
///
/// Fail-closed: timeout / empty routes / model errors truncate like today and
/// never surface as a user-visible「接不上」 (the reply already sent).
async fn remember_after_send(job: &Job, scope: memory::Scope, user: &str, assistant: &str) {
    let budgets = memory::RingBudgets::from_config(&job.memory_cfg);
    let cfg = job.memory_cfg.sanitized();
    let dropping =
        { memory::lock(&job.memory).preview_drop(scope, user, assistant, job.now, budgets) };
    let enabled = cfg.window_summary.enabled;
    let want_summary = enabled && !dropping.is_empty() && matches!(scope, memory::Scope::Group(_));
    if !want_summary {
        // Soak: count skip only when enabled + Group but dropping empty.
        // Disabled path stays quiet (no counter noise).
        window_summary_stats::maybe_count_skip(enabled, scope, dropping.is_empty());
        memory::lock(&job.memory).remember_with(scope, user, assistant, job.now, budgets);
        return;
    }
    let memory::Scope::Group(local_id) = scope else {
        memory::lock(&job.memory).remember_with(scope, user, assistant, job.now, budgets);
        return;
    };
    let routes = summary_routes(job);
    if routes.is_empty() {
        tracing::info!(
            group_local_id = local_id,
            reason = "no_route",
            "memory.window_summary_failed"
        );
        window_summary_stats::record_fail("no_route");
        memory::lock(&job.memory).remember_with(scope, user, assistant, job.now, budgets);
        return;
    }
    let messages = prompt::window_summary(&dropping);
    let timeout = std::time::Duration::from_secs(cfg.window_summary.timeout_secs);
    let started = std::time::Instant::now();
    let outcome =
        tokio::time::timeout(timeout, complete::chat(&job.http, &routes, &messages, None)).await;
    match outcome {
        Ok(Ok(raw)) => {
            match memory::seal_window_summary(
                &job.store,
                local_id,
                &raw,
                job.now,
                cfg.importance_default,
            ) {
                Ok(Some(ep)) => {
                    tracing::info!(
                        group_local_id = local_id,
                        dropped_turns = dropping.len(),
                        episode_id = %format!("{}:{}", ep.local_id, ep.at),
                        ms = started.elapsed().as_millis() as u64,
                        "memory.window_summary_ok"
                    );
                    window_summary_stats::record_ok();
                }
                Ok(None) => {
                    tracing::info!(
                        group_local_id = local_id,
                        reason = "empty_or_rejected",
                        "memory.window_summary_failed"
                    );
                    window_summary_stats::record_fail("empty_or_rejected");
                }
                Err(_) => {
                    tracing::info!(
                        group_local_id = local_id,
                        reason = "store",
                        "memory.window_summary_failed"
                    );
                    window_summary_stats::record_fail("store");
                }
            }
        }
        Ok(Err(_)) => {
            tracing::info!(
                group_local_id = local_id,
                reason = "relay",
                "memory.window_summary_failed"
            );
            window_summary_stats::record_fail("relay");
        }
        Err(_) => {
            tracing::info!(
                group_local_id = local_id,
                reason = "timeout",
                "memory.window_summary_failed"
            );
            window_summary_stats::record_fail("timeout");
        }
    }
    memory::lock(&job.memory).remember_with(scope, user, assistant, job.now, budgets);
}

fn summary_routes(job: &Job) -> Vec<Route> {
    let id = job.memory_cfg.window_summary.summary_provider_id.trim();
    if id.is_empty() {
        return job.routes.clone();
    }
    job.routes
        .iter()
        .filter(|route| route.provider.id == id)
        .cloned()
        .collect()
}

/// P1b periodic extract. Default off — no call when disabled.
fn maybe_periodic_extract(job: &Job) {
    let extract = job.memory_cfg.extract.sanitized();
    if !extract.enabled {
        return;
    }
    let memory::Scope::Group(local_id) = job.scope else {
        return;
    };
    tracing::debug!(
        group_local_id = local_id,
        every_k = extract.every_k,
        max_facts = extract.max_facts,
        reason = "not_implemented_yet",
        "memory.extract_skip"
    );
}

/// Distil the turn just answered into episodic memory, off the reply path.
///
/// Single flight per group with a 60 s lease and a 10 min cooldown after a
/// failure: a dead relay must not cost one extra request per turn, and the
/// group must never wait for a memory write.
fn distill(job: &Job, text: &str) {
    let memory::Scope::Group(local_id) = job.scope else {
        return;
    };
    {
        let mut held = memory::lock(&job.memory);
        if !held.wants_distill(job.scope, job.now) || !held.distill_slot(job.scope, job.now) {
            return;
        }
    }
    let http = job.http.clone();
    let store = Arc::clone(&job.store);
    let memory = Arc::clone(&job.memory);
    let routes = job.routes.clone();
    let now = job.now;
    let scope = job.scope;
    let speaker = job.speaker.clone();
    let episodes = job.episodic;
    let members = job.members;
    let messages = prompt::distill(&job.user_text, text);
    tokio::spawn(async move {
        let outcome = Distil {
            episodes,
            members,
            speaker: speaker.as_deref(),
        };
        let ok = distil_once(&http, &routes, &store, local_id, &outcome, &messages, now).await;
        let mut held = memory::lock(&memory);
        held.distill_done(scope, ok, now);
        if ok {
            held.mark_distilled(scope, now);
        }
    });
}

/// What a distillation run is allowed to write. Both switches are independent:
/// a group can keep episodes without profiling its members, and vice versa.
struct Distil<'a> {
    episodes: bool,
    members: bool,
    /// The speaker's openid, hashed before it touches the record.
    speaker: Option<&'a str>,
}

/// One relay call, one JSON parse. Anything unreadable is a failure, because a
/// reply nobody can parse taught us nothing.
///
/// Both writes are attempted even when one fails: a broken episode write must
/// not also cost the profile, and a rejected profile must not lose the episode.
async fn distil_once(
    http: &reqwest::Client,
    routes: &[Route],
    store: &Store,
    local_id: u32,
    outcome: &Distil<'_>,
    messages: &[Message],
    now: u64,
) -> bool {
    let Ok(raw) = complete::chat(http, routes, messages, None).await else {
        return false;
    };
    let Some((fresh, member)) = prompt::parse_distill(&raw) else {
        return false;
    };

    // A write that refuses (empty, suspicious) is not a failure: the model was
    // asked, it answered, and there was nothing worth keeping.
    let mut wrote = false;
    let mut failed = false;

    if outcome.episodes && !fresh.is_empty() {
        match memory::load_episodes(store) {
            Ok(mut episodes) => {
                memory::merge_episodes(&mut episodes, local_id, fresh, now);
                match memory::save_episodes(store, &episodes) {
                    Ok(_) => wrote = true,
                    Err(error) => {
                        tracing::debug!("LLM 助手：情景记忆写入失败 ({:?})", error.kind());
                        failed = true;
                    }
                }
            }
            Err(_) => {
                tracing::debug!("LLM 助手：情景记忆读取失败，跳过本次蒸馏");
                failed = true;
            }
        }
    }

    if outcome.members {
        if let (Some(speaker), Some(profile)) = (outcome.speaker, member) {
            match memory::save_member(
                store,
                local_id,
                speaker,
                &profile.label,
                &profile.facts,
                now,
            ) {
                Ok(_) => wrote = true,
                Err(error) => {
                    tracing::debug!("LLM 助手：成员档案写入失败 ({:?})", error.kind());
                    failed = true;
                }
            }
        }
    }

    // Nothing worth keeping is a success: retrying would spend a relay call to
    // learn the same nothing.
    wrote || !failed
}

/// One turn as a relay sees it. Text plus at most one attachment, because the
/// three protocols each place an image differently and none of them should have
/// to dig a data URL out of the prose.
#[derive(Clone, PartialEq, Eq)]
pub struct Message {
    pub role: Role,
    pub content: String,
    pub image: Option<Image>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Role {
    System,
    User,
    Assistant,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }
}

impl Message {
    pub fn system(content: impl Into<String>) -> Self {
        Self::new(Role::System, content)
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self::new(Role::User, content)
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self::new(Role::Assistant, content)
    }

    fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            image: None,
        }
    }

    /// Attach the one image this turn may carry. Only the current user turn
    /// ever gets one; history never does, so a retry cannot replay pixels.
    pub fn with_image(mut self, image: Image) -> Self {
        self.image = Some(image);
        self
    }
}

impl std::fmt::Debug for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Message")
            .field("role", &self.role)
            .field("content", &self.content)
            .field("image", &self.image)
            .finish()
    }
}

impl std::fmt::Debug for Role {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One attachment, already reduced to what goes on the wire. `media_type` is
/// sniffed from the bytes rather than trusted from a response header, and the
/// base64 is computed once so a retry does not encode it again.
/// What the model is told about the picture riding on this turn.
///
/// The pixels never reach the prompt layer: this only decides which line it
/// reads, and whether it is warned that motion was reduced to a few frames.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Picture {
    /// One still image, exactly as it was sent (or merely downscaled).
    Still,
    /// A sticker: a gif or webp. Those two formats are what people save from
    /// sticker galleries; a phone camera never produces them. The platform
    /// carries no "this is a sticker" flag, so the format is the only signal
    /// there is — and it is a good one.
    Sticker,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Image {
    pub media_type: &'static str,
    pub base64: String,
    pub picture: Picture,
}

impl Image {
    fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.media_type, self.base64)
    }
}

impl std::fmt::Debug for Image {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Image")
            .field("media_type", &self.media_type)
            .field("bytes", &(self.base64.len() * 3 / 4))
            .finish()
    }
}

#[cfg(test)]
mod window_summary_stats_tests {
    use super::memory::Scope;
    use super::prompt;
    use super::window_summary_stats;

    #[test]
    fn stats_increment_on_injected_ok_and_fail_and_skipped() {
        window_summary_stats::reset_for_tests();
        window_summary_stats::record_ok();
        window_summary_stats::record_ok();
        window_summary_stats::record_fail("timeout");
        window_summary_stats::record_fail("empty_or_rejected");
        window_summary_stats::record_fail("empty_or_rejected");
        window_summary_stats::maybe_count_skip(true, Scope::Group(7), true);
        window_summary_stats::maybe_count_skip(true, Scope::Group(7), false);
        window_summary_stats::maybe_count_skip(false, Scope::Group(7), true);
        window_summary_stats::maybe_count_skip(true, Scope::Direct, true);
        let view = window_summary_stats::view();
        assert_eq!(view["ok"], 2);
        assert_eq!(view["fail"], 3);
        assert_eq!(view["skipped"], 1);
        assert_eq!(view["by_reason"]["timeout"], 1);
        assert_eq!(view["by_reason"]["empty_or_rejected"], 2);
        assert_eq!(view["by_reason"]["no_route"], 0);
        assert_eq!(view["by_reason"]["store"], 0);
        assert_eq!(view["by_reason"]["relay"], 0);
        assert!(view["since_boot_unix"].as_u64().unwrap() > 0);
        let obj = view.as_object().unwrap();
        for key in ["ok", "fail", "skipped", "by_reason", "since_boot_unix"] {
            assert!(obj.contains_key(key), "missing {key}");
        }
        assert_eq!(obj.len(), 5);
        let text = view.to_string();
        assert!(!text.contains("openid"));
        assert!(!text.contains("api_key"));
        assert!(!text.contains("这段群聊摘要"));
    }

    #[test]
    fn window_summary_prompt_unchanged_for_soak() {
        // D4: no soak rewrite. Snapshot the landed pack-memory prompt.
        let messages = prompt::window_summary(&[("在播吗".into(), "在播".into())]);
        let joined: String = messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("≤200字"), "keep short ZH budget");
        assert!(joined.contains("不要发明细节"), "keep no-invention");
        assert!(joined.contains("Memory ring"), "keep Memory plane");
        assert!(!joined.to_lowercase().contains("roomlog"));
        // Prompt may forbid mentioning openid; it must not ask to emit one.
        assert!(!joined.contains("输出openid") && !joined.contains("填写openid"));
        assert!(
            !joined.contains('{'),
            "no forced JSON shape in window_summary"
        );
        assert_eq!(messages[0].role, super::Role::System);
        assert_eq!(messages[0].content, "你是群聊记忆浓缩助手。");
    }
}

#[cfg(test)]
mod split_sticker_tests {
    use super::split_sticker;

    #[test]
    fn a_trailing_marker_is_removed_and_returned() {
        let (text, name) = split_sticker("今天下班啦 [[sticker:开心]]");
        assert_eq!(text, "今天下班啦");
        assert_eq!(name.as_deref(), Some("开心"));
    }

    #[test]
    fn a_marker_that_never_closes_is_left_alone() {
        let (text, name) = split_sticker("看这个 [[sticker:开心");
        assert_eq!(text, "看这个 [[sticker:开心");
        assert!(name.is_none());
    }

    #[test]
    fn an_empty_or_oversized_name_is_not_a_sticker() {
        assert!(split_sticker("好 [[sticker:]]").1.is_none());
        let long = "一".repeat(crate::notify::stickers::MAX_NAME_CHARS + 1);
        assert!(split_sticker(&format!("好 [[sticker:{long}]]")).1.is_none());
        assert!(split_sticker("好 [[sticker:a\nb]]").1.is_none());
    }

    #[test]
    fn only_one_marker_is_honoured_but_all_are_stripped() {
        let (text, name) = split_sticker("[[sticker:开心]]正文[[sticker:无语]]");
        assert_eq!(text, "正文");
        assert_eq!(name.as_deref(), Some("无语"));
    }

    #[test]
    fn plain_text_is_untouched() {
        let (text, name) = split_sticker("  hi  ");
        assert_eq!(text, "hi");
        assert!(name.is_none());
    }
}
