//! The group assistant: one passive text reply per @, through the operator's
//! own relay.
//!
//! Everything here is best effort and off by default. A reply uses its bounded
//! ordered route group and one optional Image View request within one deadline.
//! The worker tick, relay loop and heartbeat never wait on a slow model.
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

pub(crate) mod behavior;
pub mod brief;
pub(crate) mod characters;
pub(crate) mod comment;
pub(crate) mod complete;
pub(crate) mod context;
pub(crate) mod generation;
pub(crate) mod decide;
pub(crate) mod expression;
pub(crate) mod identities;
pub(crate) mod image_generation;
pub(crate) mod image_state;
pub(crate) mod knowledge;
pub(crate) mod learner;
pub(crate) mod learning;
pub(crate) mod live;
pub(crate) mod meme;
pub(crate) mod memory;
pub(crate) mod memory_binding;
pub(crate) mod models;
pub(crate) mod packs;
pub(crate) mod persona_presets;
pub(crate) mod picture;
pub(crate) mod prompt;
pub(crate) mod room;
pub(crate) mod runtime;
pub(crate) mod search;
pub(crate) mod streams;
pub(crate) mod tools;
pub(crate) mod usage;
pub(crate) mod video;
pub(crate) mod visual;

use std::sync::{Arc, Mutex};

use crate::notify::config::{LlmConfig, LlmMemory, LlmTools, ModelRoute, MAX_MODEL_ROUTES};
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
/// Used by long references so the omitted middle cannot look complete.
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

/// Independent reply and Image View roles, resolved together from one catalog.
#[derive(Clone, Default)]
pub(crate) struct ReplyPlan {
    pub(crate) reply: Vec<Route>,
    pub(crate) vision: Option<Route>,
}

pub(crate) fn plan_routes(cfg: &LlmConfig, providers: &[LlmProvider]) -> ReplyPlan {
    if let Some(routes) = &cfg.reply_routes {
        return ReplyPlan {
            reply: resolve_routes(cfg, providers, routes),
            vision: cfg.vision_selected().and_then(|(entry, model)| {
                exact_route(entry, model, providers)
            }),
        };
    }
    let selected = cfg.selected();
    let primary = selected.and_then(|(wanted, _)| {
        cfg.providers
            .iter()
            .position(|entry| std::ptr::eq(entry, wanted))
    });
    let resolve = |index: usize, model: &crate::notify::config::LlmModel| {
        let entry = &cfg.providers[index];
        let secret = secret_for(entry, providers, index)?;
        (secret.is_set() && crate::notify::config::llm_base_url_allowed(&secret.base_url))
            .then(|| Route::new(entry, secret.clone(), model.clone()))
    };
    let vision_pick = cfg.vision_selected();
    // A configured Image View pair keeps its role even if its capability/key
    // disappears. Only an explicit reply pick may give the same pair both roles.
    let same_pick = !cfg.model.trim().is_empty()
        && cfg.model == cfg.vision_model
        && selected.is_some_and(|(entry, model)| {
            entry.id == cfg.vision_provider && model.id == cfg.vision_model
        });
    let allowed = |entry: &crate::notify::config::Provider,
                   model: &crate::notify::config::LlmModel| {
        same_pick
            || cfg.vision_provider.is_empty()
            || cfg.vision_model.is_empty()
            || entry.id != cfg.vision_provider
            || model.id != cfg.vision_model
    };
    let mut reply = Vec::new();
    for index in primary
        .into_iter()
        .chain((0..cfg.providers.len()).filter(|index| Some(*index) != primary))
    {
        let entry = &cfg.providers[index];
        let model = if Some(index) == primary {
            selected
                .map(|(_, model)| model)
                .filter(|model| allowed(entry, model))
                .or_else(|| entry.models.iter().find(|model| allowed(entry, model)))
        } else {
            // A stale exact pick is not a request to silently choose another
            // model from that same card. Other providers remain ordinary fallback.
            if !cfg.model_provider.is_empty() && entry.id == cfg.model_provider {
                continue;
            }
            entry
                .models
                .iter()
                .find(|m| m.id == cfg.model && allowed(entry, m))
                .or_else(|| entry.models.iter().find(|m| allowed(entry, m)))
        };
        if let Some(route) = model.and_then(|model| resolve(index, model)) {
            reply.push(route);
        }
        if reply.len() == 2 {
            break;
        }
    }
    let vision = vision_pick.and_then(|(entry, model)| {
        cfg.providers
            .iter()
            .position(|p| std::ptr::eq(p, entry))
            .and_then(|index| resolve(index, model))
    });
    ReplyPlan { reply, vision }
}

pub(crate) fn planner_routes(cfg: &LlmConfig, providers: &[LlmProvider]) -> Vec<Route> {
    resolve_routes(cfg, providers, &cfg.planner_routes)
}

fn resolve_routes(
    cfg: &LlmConfig,
    providers: &[LlmProvider],
    selections: &[ModelRoute],
) -> Vec<Route> {
    let mut seen = std::collections::HashSet::new();
    selections
        .iter()
        .take(MAX_MODEL_ROUTES)
        .filter(|selection| seen.insert((&selection.provider_id, &selection.model_id)))
        .filter_map(|selection| {
            let entry = cfg.providers.iter().find(|entry| {
                !selection.provider_id.is_empty() && entry.id == selection.provider_id
            })?;
            let model = entry
                .models
                .iter()
                .find(|model| model.id == selection.model_id)?;
            exact_route(entry, model, providers)
        })
        .collect()
}

fn exact_route(
    entry: &crate::notify::config::Provider,
    model: &crate::notify::config::LlmModel,
    providers: &[LlmProvider],
) -> Option<Route> {
    let secret = providers
        .iter()
        .find(|secret| !entry.id.is_empty() && secret.id == entry.id)?;
    (secret.is_set() && crate::notify::config::llm_base_url_allowed(&secret.base_url))
        .then(|| Route::new(entry, secret.clone(), model.clone()))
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
    cfg.enabled && !plan_routes(cfg, providers).reply.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_failure_logs_are_safe_and_visible_at_info_after_an_unobserved_call() {
        tracing::dispatcher::with_default(&tracing::Dispatch::none(), || {
            log_generation_failure(
                memory::Scope::Group(9),
                Trigger::Mention,
                complete::Fail::Timeout,
                std::time::Duration::from_secs(2),
            );
        });
        let (dispatch, logs) = crate::logging::test_capture::subscriber(tracing::Level::INFO);
        tracing::dispatcher::with_default(&dispatch, || {
            for fail in [
                complete::Fail::Timeout,
                complete::Fail::Connect,
                complete::Fail::Http(503),
                complete::Fail::BadRequest,
                complete::Fail::Body,
                complete::Fail::NoRoute,
            ] {
                log_generation_failure(
                    memory::Scope::Group(9),
                    Trigger::Mention,
                    fail,
                    std::time::Duration::from_secs(2),
                );
            }
            log_generation_failure(
                memory::Scope::Direct,
                Trigger::Mention,
                complete::Fail::BadRequest,
                std::time::Duration::from_secs(3),
            );
        });
        let text = logs.text();
        assert_eq!(text.lines().count(), 7, "{text}");
        for reason in [
            "生成超时",
            "上游传输失败",
            "上游返回错误（HTTP 503）",
            "上游拒绝请求（HTTP 400）",
            "上游未返回可用内容",
            "没有可用的模型线路",
        ] {
            assert!(text.contains(reason), "{text}");
        }
        assert!(text.lines().all(|line| line.contains("WARN")), "{text}");
        assert!(text.contains("QQ 群助手生成失败："));
        assert!(text.contains("耗时2秒；触发 @ 呼叫"));
        let direct = text.lines().last().unwrap();
        assert!(direct.contains("QQ 私聊助手生成失败："), "{direct}");
        assert!(direct.contains("耗时3秒；触发 私聊消息"), "{direct}");
        assert!(!direct.contains('@'), "{direct}");
        assert!(!text.contains("Group(9)"));
        assert!(!text.contains('='));
    }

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
        let routes = plan_routes(&cfg, &providers).reply;
        assert_eq!(ids(&routes), ["b"], "only the keyed provider answers");
    }

    #[test]
    fn a_provider_url_that_could_not_be_used_plans_no_route() {
        let cfg = config(vec![entry("p1", vec![model("a", false)])], "a");
        let plain = LlmProvider::new("p1", "http://relay.example.com", "k");
        assert!(plan_routes(&cfg, &[plain]).reply.is_empty());
        assert!(!ready(&cfg, &[]), "no provider means nothing to call");
    }

    #[test]
    fn a_key_follows_its_id_when_a_row_above_it_is_deleted() {
        // Two providers; the panel deletes the first one. Without ids the
        // second one's key would slide onto the first one's address.
        let cfg = config(vec![entry("p2", vec![model("b", false)])], "b");
        let providers = vec![secret("p2", "key-b")];
        let routes = plan_routes(&cfg, &providers).reply;
        assert_eq!(ids(&routes), ["b"]);

        let wrong = vec![secret("p1", "key-a")];
        assert!(
            plan_routes(&cfg, &wrong).reply.is_empty(),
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
        assert_eq!(ids(&plan_routes(&cfg, &providers).reply), ["b", "a"]);
    }

    #[test]
    fn a_picture_does_not_replace_the_operators_reply_pick() {
        let cfg = config(
            vec![entry("p1", vec![model("text", false), model("eyes", true)])],
            "text",
        );
        let providers = vec![secret("p1", "k")];
        assert_eq!(
            ids(&plan_routes(&cfg, &providers).reply),
            ["text"],
            "a text turn honours the pick"
        );
        assert_eq!(
            ids(&plan_routes(&cfg, &providers).reply),
            ["text"],
            "Image View is a separate explicit selection"
        );
    }

    #[test]
    fn a_picture_with_no_vision_model_still_answers_in_text() {
        let cfg = config(vec![entry("p1", vec![model("text", false)])], "text");
        assert_eq!(
            ids(&plan_routes(&cfg, &[secret("p1", "k")]).reply),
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
            ids(&plan_routes(&cfg, &providers).reply),
            ["a", "b"],
            "the third provider is capacity, not a retry budget"
        );
    }

    #[test]
    fn a_stale_model_pick_falls_back_to_the_first_model() {
        let cfg = config(vec![entry("p1", vec![model("a", false)])], "gone");
        assert_eq!(ids(&plan_routes(&cfg, &[secret("p1", "k")]).reply), ["a"]);
    }

    #[test]
    fn a_provider_with_no_models_plans_nothing() {
        let cfg = config(vec![entry("p1", Vec::new())], "");
        assert!(plan_routes(&cfg, &[secret("p1", "k")]).reply.is_empty());
        assert!(!ready(&cfg, &[secret("p1", "k")]));
    }

    #[test]
    fn explicit_pairs_choose_the_card_before_any_text_fallback() {
        let mut cfg = config(
            vec![
                entry("a", vec![model("same", false)]),
                entry("b", vec![model("same", true)]),
                entry("c", vec![model("other", false)]),
            ],
            "same",
        );
        cfg.model_provider = "b".into();
        cfg.vision_provider = "b".into();
        cfg.vision_model = "same".into();
        let keys = [secret("a", "a"), secret("b", "b"), secret("c", "c")];
        let plan = plan_routes(&cfg, &keys);
        assert_eq!(
            plan.reply
                .iter()
                .map(|r| r.provider.id.as_str())
                .collect::<Vec<_>>(),
            ["b", "a"]
        );
        assert_eq!(plan.vision.unwrap().provider.id, "b");
        cfg.model_provider = "a".into();
        assert_eq!(
            plan_routes(&cfg, &keys)
                .reply
                .iter()
                .map(|r| r.provider.id.as_str())
                .collect::<Vec<_>>(),
            ["a", "c"]
        );
        // Removing vision capability does not turn the dedicated pair into
        // an ordinary text fallback. Its saved identity still has that role.
        cfg.providers[1].models[0].vision = false;
        let plan = plan_routes(&cfg, &keys);
        assert!(plan.vision.is_none());
        assert_eq!(
            plan.reply
                .iter()
                .map(|r| r.provider.id.as_str())
                .collect::<Vec<_>>(),
            ["a", "c"]
        );
    }

    #[test]
    fn dedicated_image_view_alone_does_not_make_auto_reply_ready() {
        let mut cfg = config(vec![entry("eyes", vec![model("vision", true)])], "");
        cfg.vision_provider = "eyes".into();
        cfg.vision_model = "vision".into();
        let keys = [secret("eyes", "key")];
        assert!(!ready(&cfg, &keys));
        assert!(plan_routes(&cfg, &keys).vision.is_some());
        cfg.model = "stale-bare-model".into();
        assert!(
            !ready(&cfg, &keys),
            "legacy fallback is not an explicit assignment of both roles"
        );
        cfg.providers[0].models.push(model("text", false));
        assert_eq!(ids(&plan_routes(&cfg, &keys).reply), ["text"]);
        cfg.model = "vision".into();
        assert_eq!(ids(&plan_routes(&cfg, &keys).reply), ["vision"]);
    }

    #[test]
    fn a_stale_exact_pair_does_not_rebind_within_its_card() {
        let mut cfg = config(
            vec![
                entry("a", vec![model("other", false)]),
                entry("b", vec![model("chosen", false)]),
            ],
            "chosen",
        );
        cfg.model_provider = "a".into();
        assert!(cfg.selected().is_none());
        let plan = plan_routes(&cfg, &[secret("a", "k"), secret("b", "k")]);
        assert_eq!(plan.reply.len(), 1);
        assert_eq!(
            plan.reply[0].provider.id, "b",
            "ordinary fallback may answer, but the selection stays a/chosen"
        );
        assert_eq!(cfg.model_provider, "a");
        assert_eq!(cfg.model, "chosen");
    }

    #[test]
    fn explicit_route_groups_preserve_exact_order_and_independent_roles() {
        let mut cfg = config(
            vec![
                entry("a", vec![model("one", false), model("two", false)]),
                entry("b", vec![model("one", true)]),
                entry("unselected", vec![model("one", false)]),
            ],
            "one",
        );
        let pair = |provider: &str, model: &str| ModelRoute {
            provider_id: provider.into(),
            model_id: model.into(),
        };
        cfg.reply_routes = Some(vec![pair("a", "two"), pair("b", "one"), pair("a", "one")]);
        cfg.planner_routes = vec![pair("b", "one"), pair("a", "two")];
        cfg.vision_provider = "b".into();
        cfg.vision_model = "one".into();
        let keys = [secret("b", "b-key"), secret("a", "a-key"), secret("unselected", "unused")];
        let pairs = |routes: Vec<Route>| routes.into_iter()
            .map(|route| (route.provider.id, route.model.id))
            .collect::<Vec<_>>();
        assert_eq!(pairs(plan_routes(&cfg, &keys).reply), vec![
            ("a".into(), "two".into()), ("b".into(), "one".into()), ("a".into(), "one".into()),
        ]);
        assert_eq!(pairs(planner_routes(&cfg, &keys)), vec![
            ("b".into(), "one".into()), ("a".into(), "two".into()),
        ]);
        assert_eq!(plan_routes(&cfg, &keys).vision.unwrap().provider.id, "b");
        cfg.reply_routes = Some(Vec::new());
        assert!(!ready(&cfg, &keys));
        assert_eq!(planner_routes(&cfg, &keys).len(), 2);
        cfg.planner_routes.clear();
        assert!(planner_routes(&cfg, &keys).is_empty());
    }

    #[test]
    fn unavailable_explicit_pairs_never_rebind_or_append_catalog_fallback() {
        let pair = |provider: &str, model: &str| ModelRoute {
            provider_id: provider.into(),
            model_id: model.into(),
        };
        let mut cfg = config(
            vec![
                entry("gone-key", vec![model("one", false)]),
                entry("a", vec![model("other", false)]),
                entry("b", vec![model("one", false)]),
                entry("", vec![model("one", false)]),
            ],
            "one",
        );
        let selected = vec![pair("gone-key", "one"), pair("a", "one"), pair("", "one")];
        cfg.reply_routes = Some(selected.clone());
        let keys = [secret("a", "a-key"), secret("b", "b-key")];
        assert!(plan_routes(&cfg, &keys).reply.is_empty());
        assert_eq!(cfg.reply_routes.as_ref().unwrap(), &selected);
        cfg.reply_routes.as_mut().unwrap().push(pair("b", "one"));
        let routes = plan_routes(&cfg, &keys).reply;
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].provider.id, "b");
    }

    #[test]
    fn explicit_conversion_preserves_the_current_two_route_plan() {
        let mut cfg = config(
            vec![
                entry("a", vec![model("one", false)]),
                entry("b", vec![model("two", false)]),
                entry("c", vec![model("three", false)]),
            ],
            "two",
        );
        let keys = [
            secret("c", "c-key"),
            secret("a", "a-key"),
            secret("b", "b-key"),
        ];
        let original: Vec<_> = plan_routes(&cfg, &keys)
            .reply
            .into_iter()
            .map(|route| ModelRoute {
                provider_id: route.provider.id,
                model_id: route.model.id,
            })
            .collect();
        cfg.reply_routes = Some(original.clone());
        let explicit: Vec<_> = plan_routes(&cfg, &keys)
            .reply
            .into_iter()
            .map(|route| ModelRoute {
                provider_id: route.provider.id,
                model_id: route.model.id,
            })
            .collect();
        assert_eq!(explicit, original);
        assert_eq!(explicit.len(), 2);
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
}

/// Logical private-chat identity, independent of provider/credential saves.
/// Raw recipient identifiers remain only in the existing Job and Store fields.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct DirectBindingStamp {
    app_id: String,
    revision: u64,
    writer: String,
}

impl DirectBindingStamp {
    pub(crate) fn of(snapshot: &crate::notify::store::SettingsSnapshot) -> Option<Self> {
        let app_id = snapshot.config.0.qq.app_id.trim();
        (snapshot.openid.is_set()
            && !app_id.is_empty()
            && !snapshot.credentials.openid_rebind(true, app_id))
        .then(|| Self {
            app_id: app_id.to_owned(),
            revision: snapshot.openid.revision,
            writer: snapshot.openid.writer.clone(),
        })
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
    pub(crate) plan: ReplyPlan,
    /// One monotonic cutoff derived from the original inbound window, with
    /// the worker's send allowance reserved. Image stages never renew it.
    pub(crate) deadline: tokio::time::Instant,
    pub(crate) store: Arc<Store>,
    pub(crate) settings: Arc<crate::notify::store::SettingsReader>,
    pub(crate) memory: Arc<Mutex<memory::Memory>>,
    /// Held until `run` returns; dropping it frees the slot even on a panic.
    pub(crate) lease: memory::Lease,
    pub(crate) direct_binding: Option<DirectBindingStamp>,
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
    /// Current-turn QQ material. Never put the tree in conversation history.
    pub(crate) rich: Option<Arc<crate::notify::qq::rich_message::RichContent>>,
    /// Why the bot is answering. Only shapes the prompt: whether to answer at
    /// all was already decided.
    pub(crate) trigger: Trigger,
    pub(crate) purpose: decide::Purpose,
    pub(crate) usage_context: Option<crate::ai_usage::UsageContext>,
    /// `author.member_openid` of the person being answered, if the frame named
    /// one. Hashed once and never logged: it is the input to a member profile,
    /// not a field the record may carry.
    pub(crate) speaker: Option<String>,
    /// Whether member profiles may be read and written for this turn.
    pub(crate) members: bool,
    /// QQ attachment URL. Fetched only when a vision model is planned, and
    /// never handed to the relay as a URL.
    pub(crate) image_url: Option<String>,
    /// Group-only selected image and bounded fact/collection policy. Direct
    /// chat and live covers keep the neutral E description path.
    pub(crate) group_image: Option<visual::Group>,
    /// Operator switches, copied so a settings save mid-reply cannot change
    /// what this one reply is allowed to do.
    pub(crate) pins: Vec<String>,
    pub(crate) episodic: bool,
    pub(crate) sources: knowledge::SourcePlan,
    /// The room as one transcript, already capped by
    /// [`room::RoomLog::transcript`]. Empty in private chat.
    pub(crate) transcript: room::Transcript,
    /// The message the member quoted, when the line that opened this turn was
    /// a QQ quote. `None` in private chat. Kept beside [`Self::user_text`],
    /// never inside it: 查询, the emoji check and history still read only what
    /// the member typed.
    pub(crate) quote: Option<room::Quoted>,
    /// How the decision model suggested answering this line. Only the judged
    /// path fills it in; every other door leaves it `None` and the reply prompt
    /// is byte-for-byte what it was before.
    pub(crate) brief: Option<brief::Brief>,
    pub(crate) stickers: stickers::Catalog,
    /// The web lookup tool, when the operator turned it on and its key (if any)
    /// is present. `None` means no web_search/read_page this turn.
    pub(crate) search: Option<Arc<search::Search>>,
    /// Allowlist knobs for this turn (`kb_search` default-off). Copied so a
    /// panel save mid-reply cannot change what this reply may offer.
    pub(crate) tools_cfg: LlmTools,
    pub(crate) now: u64,
    /// Transcript, direct-ring and long-memory retention knobs for this turn.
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
            && candidate.chars().count() <= crate::notify::stickers::MAX_KEY_CHARS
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

/// 消息正文是空的、也没有可见图片时，用短句接住呼叫，不猜附件内容。
const BLANK_FALLBACK: &str = "嗯？";

/// 只写标记、不写正文时给图配的一句。QQ 的被动消息正文不能是空的，而
/// 「发个表情包」这种情形本来也不需要正文。
const STICKER_CAPTION: &str = "看这个";

/// 发一条带表情的被动回复；标记找不到图或 QQ 拒收都返回 `None`，让调用方
/// 退回纯文本。
async fn send_sticker(
    job: &Job,
    sender: &group_send::Sender,
    caption: &str,
    name: &str,
    behavior: &behavior::Snapshot,
) -> Option<group_send::Outcome> {
    if !job.stickers.keys.iter().any(|offered| offered == name) {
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
    let rendered = group_send::passive_text(caption, format::MAX_CHARS)?;
    if !behavior.allows(&format::delink(caption))
        || !behavior.allows(&rendered)
        || !job.is_current()
        || !sender.is_current()
    {
        return None;
    }
    let catalog = job.stickers.clone();
    let store = Arc::clone(&job.store);
    let key = name.to_string();
    let (item, bytes) = tokio::task::spawn_blocking(move || catalog.read(&store, &key))
        .await
        .ok()??;
    let source_guard = super::stickers::plugin::guard(Arc::clone(&job.store), job.stickers.clone(), item.clone());
    let original_sender = sender.clone();
    let guarded_sender = sender.clone().with_current(Arc::new(move || {
        original_sender.is_current() && source_guard()
    }));
    let outcome = group_send::reply_sticker(
        &guarded_sender,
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
        memory::Scope::Group(_) | memory::Scope::Bilibili(_) => "群友",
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
pub(crate) async fn run(mut job: Job) -> Option<String> {
    let store = Arc::clone(&job.store);
    let scope = job.lease.scope();
    let behavior = tokio::task::spawn_blocking(move || behavior::snapshot(&store, scope))
        .await
        .ok()?
        .ok()?;
    let context_guard = behavior.guard(Arc::clone(&job.store));
    let previous = job.sender.clone();
    job.sender = job.sender.with_current(Arc::new(move || {
        previous.is_current() && context_guard()
    }));
    let job = Arc::new(job);
    // The lease is the proof this reply owns the slot, so it is also where the
    // scope comes from: holding it keeps the slot, dropping it frees the slot.
    let scope = job.lease.scope();
    if !job.is_current() {
        return None;
    }
    // One clock covers optional image preparation, context and all model/tool
    // hops. Keep QQ sending outside it: the worker already reserved its cap.
    let generation_started = tokio::time::Instant::now();
    let current_job = Arc::clone(&job);
    let generated = generation::run(&generation::Request::from(job.as_ref()), move || {
        current_job.is_current()
    })
    .await;
    // Includes model failures: a retired binding must not receive FAILED_LINE.
    if !job.is_current() {
        return None;
    }
    let (text, picture_seen, context_guard) = match generated {
        Ok(generated) => {
            let context = generated.context_guard;
            let evidence = generated.live_guard;
            let guard: live::Guard =
                Arc::new(move || context() && evidence.as_ref().is_none_or(|guard| guard()));
            (generated.text, generated.picture_seen, guard)
        }
        Err(generation::Error::Revoked) => return None,
        Err(generation::Error::Model { fail, current }) => {
            log_generation_failure(scope, job.trigger, fail, generation_started.elapsed());
            let previous = job.sender.clone();
            let sender = job
                .sender
                .clone()
                .with_current(Arc::new(move || previous.is_current() && current()));
            let (outcome, delivered) =
                send(&job, &sender, FAILED_LINE.to_string(), &behavior).await;
            log_outcome(&job, &outcome);
            return outcome.sent.then_some(delivered);
        }
    };
    let previous = job.sender.clone();
    let sender = job
        .sender
        .clone()
        .with_current(Arc::new(move || previous.is_current() && context_guard()));
    // 表情包标记只按名字查本地清单，查不到就当没写过：正文照发。
    let (mut text, sticker) = split_sticker(&text);
    let mut sticker_sent: Option<String> = None;
    let (outcome, text) = match sticker.as_deref() {
        Some(name) if matches!(scope, memory::Scope::Group(_)) => {
            match send_sticker(&job, &sender, &text, name, &behavior).await {
                Some(outcome) => {
                    sticker_sent = Some(name.to_string());
                    (outcome, text)
                }
                None => {
                    // 只写了标记、没写正文时，标记被吃掉就是一条空消息：QQ 拒收，
                    // 群里什么都不出现。宁可说一句，也不要静默。
                    if text.trim().is_empty() {
                        text = STICKER_FALLBACK.to_string();
                    }
                    send(&job, &sender, text, &behavior).await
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
            send(&job, &sender, text, &behavior).await
        }
    };
    if !job.is_current() {
        return None;
    }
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
        if matches!(scope, memory::Scope::Direct) {
            memory::lock(&job.memory).remember_current(
                &job.lease,
                &job.user_text,
                &remembered,
                job.now,
                memory::RingBudgets::from_config(&job.memory_cfg),
            );
        }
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
    Some(match sticker_sent {
        Some(name) => format!("{text}\n[[sticker:{name}]]"),
        None => text,
    })
}

/// One terminal generation failure, distinct from the subsequent QQ outcome.
/// Only closed error/scene/trigger values reach the operator log.
fn log_generation_failure(
    scope: memory::Scope,
    trigger: Trigger,
    fail: complete::Fail,
    elapsed: std::time::Duration,
) {
    let scene = match scope {
        memory::Scope::Group(_) => "群助手",
        memory::Scope::Direct => "私聊助手",
        memory::Scope::Bilibili(_) => "直播间助手",
    };
    let trigger = match (scope, trigger) {
        (memory::Scope::Direct, _) => "私聊消息",
        (_, Trigger::Mention) => "@ 呼叫",
        (_, Trigger::ReplyToBot) => "引用助手",
        (_, Trigger::NameHit) => "称呼命中",
        (_, Trigger::TopicHit) => "话题命中",
        (_, Trigger::Chance) => "随机接话",
        (_, Trigger::Continue) => "继续对话",
        (_, Trigger::Judged) => "接话判断",
    };
    tracing::warn!(
        "QQ {scene}生成失败：{}；耗时{}；触发 {trigger}；准备发送兜底短句",
        fail.operator_reason(),
        crate::logging::human_elapsed(elapsed),
    );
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
/// Returns only the delivered prefix when a later chunk fails or the passive
/// window is spent. One logical reply still records social pressure once.
async fn send(
    job: &Job,
    sender: &group_send::Sender,
    text: String,
    behavior: &behavior::Snapshot,
) -> (group_send::Outcome, String) {
    if text.trim().is_empty() {
        // A blank passive message is refused by QQ: refuse it here instead, so
        // the log says why nothing reached the group.
        tracing::warn!("LLM 助手：正文为空，不发空消息");
        return (group_send::Outcome::refused(None, 0), String::new());
    }
    // Long answers go out in pieces, one reply each: a single passive message
    // carries far less than a model can write, and truncating it loses the
    // point of the answer. `reply_for` stops at the window's budget.
    let parts = format::chunk(&text, format::CHUNK_CHARS);
    let rendered = parts
        .iter()
        .filter_map(|part| group_send::passive_text(part, format::CHUNK_CHARS))
        .collect::<String>();
    if !behavior.allows(&format::delink(&text))
        || !behavior.allows(&rendered)
        || !job.is_current()
        || !sender.is_current()
    {
        return (group_send::Outcome::refused(None, 0), String::new());
    }
    let mut outcome = group_send::Outcome::refused(None, 0);
    let mut delivered = 0;
    for (index, part) in parts.iter().enumerate() {
        if !job.is_current() || !sender.is_current() {
            return (group_send::Outcome::refused(None, 0), String::new());
        }
        let Some(reply) = reply_for(job, index) else {
            break;
        };
        let step = send_one(job, sender, &reply, part).await;
        if !step.sent {
            job.observe(&step);
            return if outcome.sent {
                (outcome, parts[..delivered].join("\n"))
            } else {
                (step, String::new())
            };
        }
        outcome = step;
        delivered += 1;
    }
    let delivered_text = if delivered == parts.len() {
        text
    } else {
        parts[..delivered].join("\n")
    };
    (outcome, delivered_text)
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
        memory::Scope::Bilibili(_) => return None,
    };
    let mut gate = job
        .gate
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    gate.admit_passive(job.now, chat, &job.openid, Some(&ticket.msg_id))
        .ok()
        .map(outbound::Reply::Passive)
}

async fn send_one(
    job: &Job,
    sender: &group_send::Sender,
    reply: &outbound::Reply,
    text: &str,
) -> group_send::Outcome {
    const LIMIT: usize = format::CHUNK_CHARS;
    match (job.scope, reply) {
        (memory::Scope::Bilibili(_), _) => group_send::Outcome::refused(None, 0),
        (_, outbound::Reply::Active) => {
            group_send::reply_active(sender, &job.openid, LIMIT, text).await
        }
        (memory::Scope::Direct, outbound::Reply::Passive(ticket)) => group_send::Outcome::bare(
            group_send::reply_c2c_passive(
                sender,
                &job.openid,
                &ticket.msg_id,
                ticket.seq,
                LIMIT,
                text,
                || job.is_current(),
            )
            .await,
        ),
        (memory::Scope::Group(_), outbound::Reply::Passive(ticket)) => {
            group_send::reply_passive_tracked(
                sender,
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
    /// One place to compose conversation validity with future owner permits.
    /// The reader checks committed revisions on every call, reusing the typed
    /// generation only while those revisions remain current.
    pub(crate) fn is_current(&self) -> bool {
        if !self.lease.is_current() || !self.sender.is_current() {
            return false;
        }
        if let memory::Scope::Group(local_id) = self.scope {
            return self.settings.load().is_ok_and(|settings| {
                settings.config.0.enabled
                    && settings.config.0.llm.chat_enabled(local_id)
                    && settings
                        .groups
                        .assistant_target(&self.openid)
                        .is_some_and(|(current_id, _)| current_id == local_id)
            });
        }
        if self.scope != memory::Scope::Direct {
            return true;
        }
        let Some(expected) = self.direct_binding.as_ref() else {
            return false;
        };
        self.settings.load().is_ok_and(|snapshot| {
            DirectBindingStamp::of(&snapshot).as_ref() == Some(expected)
                && snapshot
                    .openid
                    .openid
                    .as_ref()
                    .is_some_and(|id| id.expose() == self.openid)
        })
    }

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
fn recall_bound(
    job: &generation::Request<'_>,
    asked: &context::Asked,
    binding: Option<&memory_binding::MemoryBinding>,
) -> Vec<String> {
    if !job.episodic {
        return Vec::new();
    }
    let scope = binding
        .map(|binding| match binding.domain {
            learning::Domain::QqGroup { local_id, .. } => memory::Scope::Group(local_id),
            learning::Domain::BiliRoom { room_id } => memory::Scope::Bilibili(room_id),
        })
        .unwrap_or_else(|| job.lease.scope());
    let mut recalled = match scope {
        memory::Scope::Bilibili(room) => memory::bilibili::recall(
            job.store,
            room,
            &asked.focus(),
            &asked.window,
            job.now,
            job.memory_cfg,
        ),
        _ => match memory::load_episodes(job.store) {
            // The scope goes in, not a pre-filtered slice: making the boundary a
            // parameter of `recall` is what stops a future caller from injecting
            // another group's history by forgetting to filter.
            Ok(episodes) => memory::Memory::recall_with(
                &episodes,
                scope,
                &asked.focus(),
                &asked.window,
                job.now,
                job.memory_cfg,
            ),
            Err(_) => {
                tracing::debug!("LLM 助手：情景记忆读取失败，本轮不带记忆");
                Vec::new()
            }
        },
    };
    if let Some(binding) = binding {
        let learned = memory::learning::recall(
            job.store,
            &binding.domain,
            &asked.focus(),
            &asked.window,
            job.now,
            job.memory_cfg,
        );
        for text in learned {
            if !recalled.contains(&text) {
                recalled.insert(0, text);
            }
        }
    }
    recalled.truncate(4);
    recalled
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

/// What the model is told about the picture riding on this turn.
///
/// The pixels never reach the prompt layer: this only decides which line it
/// reads, and whether it is warned that motion was reduced to a few frames.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Picture {
    /// One still image, exactly as it was sent (or merely downscaled).
    Still,
    Animation(AnimationInfo),
    Video(VideoCoverage),
    /// Program-acquired relay-cache evidence, never a user attachment.
    Live,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct VideoCoverage {
    pub duration_ms: u64,
    pub interval_ms: (u64, u64),
    pub samples_ms: [u64; 6],
    pub sample_count: u8,
    pub partial: bool,
}

pub const ANIMATION_SAMPLES: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct AnimationSample {
    pub index: u32,
    pub start_ns: u64,
    pub end_ns: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AnimationEnd {
    Complete,
    WorkLimit,
    DecodeError,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AnimationInfo {
    pub samples: [AnimationSample; ANIMATION_SAMPLES],
    pub sample_count: u8,
    pub scanned_frames: u32,
    pub observed_ns: u64,
    pub end: AnimationEnd,
    pub zero_delay_normalized: bool,
}

/// One attachment, already reduced to what goes on the wire. `media_type` is
/// sniffed from the bytes rather than trusted from a response header, and the
/// base64 is computed once so a retry does not encode it again.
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
        let long = "一".repeat(130);
        assert!(split_sticker(&format!("好 [[sticker:{long}]]")).1.is_none());
        let key = format!("{}:{}", "a".repeat(64), "b".repeat(64));
        assert_eq!(
            split_sticker(&format!("好 [[sticker:{key}]]")).1.as_deref(),
            Some(key.as_str())
        );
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
