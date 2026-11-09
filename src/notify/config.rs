//! Notifier settings (design §9).
//!
//! Non-secret preferences live in the local store record `notify-config`
//! with their own revision, so saving them never conflicts with
//! `/api/config` edits. Like `notify-secrets`, the record is not in
//! `storage::NAMES`: it is not part of portable backups. The explicit bot-profile
//! projection synchronizes shared behavior through the signed notifier channel;
//! local QQ endpoints and proxies are excluded.
//!
//! The admin openid is not here: it is write-only toward the browser and
//! sealed in its own record `notify-openid` (`store::load_openid`). A plain
//! `qq.admin_openid` left by a pre-SQL build is reported, never migrated
//! (see `store.rs`).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[path = "watch_config.rs"]
mod watch;
pub use watch::*;

pub const QQ_DEFAULT_API_BASE: &str = "https://api.sgroup.qq.com";
pub const QQ_DEFAULT_TOKEN_URL: &str = "https://bots.qq.com/app/getAppAccessToken";

/// Every field has a default, so an empty or older record loads unchanged
/// and the feature stays off.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(default)]
pub struct NotifyConfig {
    pub enabled: bool,
    /// Per-event on/off by stable key (`cluster.node_down`, ...). A missing
    /// key uses the default: critical and warning on, info off.
    pub events: BTreeMap<String, bool>,
    pub cooldown_secs: u64,
    pub critical_cooldown_secs: u64,
    /// How long a down/degraded condition must persist before it is sent.
    pub confirm_secs: u64,
    /// How long a node must stay healthy before "resolved" is sent.
    pub recovery_hold_secs: u64,
    pub quorum_confirm_secs: u64,
    /// Messages produced within this window are merged into one.
    pub coalesce_secs: u64,
    /// UTC+8 "HH:MM-HH:MM". Warnings wait until the end; critical goes out.
    pub quiet_hours: Option<String>,
    /// `text` (msg_type 0) or `markdown` (msg_type 2, downgraded on refusal).
    pub style: String,
    pub no_quorum_grace_secs: u64,
    /// Never use the no-quorum fallback sender (may be silent on 2 nodes).
    pub strict_single_sender: bool,
    /// Answer the bound admin's read-only commands (status/event/quota/help)
    /// with passive replies.
    pub commands_enabled: bool,
    /// 本直播间开播/下播 notices (Addendum A/D). Absent reads as true.
    pub live_events_enabled: bool,
    /// 开播通知关注列表.
    pub watch: WatchConfig,
    /// 群开播通知关注列表（集群共用）。与 `watch` 独立，不受它约束。
    pub group_watch: WatchConfig,
    pub qq: QqNotifyConfig,
    /// 群助手（第三方中转）。默认关，`enabled` 为 false 时整支不存在。
    pub llm: LlmConfig,
}

impl Default for NotifyConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            events: BTreeMap::new(),
            cooldown_secs: 1800,
            critical_cooldown_secs: 600,
            confirm_secs: 60,
            recovery_hold_secs: 30,
            quorum_confirm_secs: 90,
            coalesce_secs: 10,
            quiet_hours: None,
            style: "text".to_string(),
            no_quorum_grace_secs: 120,
            strict_single_sender: false,
            commands_enabled: true,
            live_events_enabled: true,
            watch: WatchConfig::default(),
            group_watch: WatchConfig::default(),
            qq: QqNotifyConfig::default(),
            llm: LlmConfig::default(),
        }
    }
}

/// `Debug` is manual: the AppID is write-only (only whether it is set) and
/// proxy userinfo is masked.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(default)]
pub struct QqNotifyConfig {
    /// Not secret.
    pub app_id: String,
    /// OpenAPI and gateway host. Live-verified legacy host by default.
    pub api_base: String,
    pub token_url: String,
    /// HTTP(S) proxy for OpenAPI calls. The gateway WebSocket connects directly.
    pub proxy: Option<String>,
    /// The notify sender keeps the QQ gateway session open.
    pub keep_online: bool,
}

impl std::fmt::Debug for QqNotifyConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QqNotifyConfig")
            .field("app_id_set", &!self.app_id.is_empty())
            .field("api_base", &self.api_base)
            .field("token_url", &self.token_url)
            .field("proxy", &crate::config::mask_proxy_opt(&self.proxy))
            .field("keep_online", &self.keep_online)
            .finish()
    }
}

impl Default for QqNotifyConfig {
    fn default() -> Self {
        Self {
            app_id: String::new(),
            api_base: QQ_DEFAULT_API_BASE.to_string(),
            token_url: QQ_DEFAULT_TOKEN_URL.to_string(),
            proxy: None,
            keep_online: true,
        }
    }
}

impl QqNotifyConfig {
    pub fn api_base(&self) -> &str {
        let base = self.api_base.trim().trim_end_matches('/');
        if base.is_empty() {
            QQ_DEFAULT_API_BASE
        } else {
            base
        }
    }

    pub fn token_url(&self) -> &str {
        let url = self.token_url.trim();
        if url.is_empty() {
            QQ_DEFAULT_TOKEN_URL
        } else {
            url
        }
    }
}

/// Memory knobs: the group transcript the reply reads, the direct-chat ring,
/// and the distilled episodes.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(default)]
pub struct LlmMemory {
    /// Short-ring turn cap (default 6).
    pub short_turns: u32,
    /// Short-ring character cap (default 4096).
    pub short_chars: u32,
    /// Idle clear for the short ring, seconds (default 1800). The group
    /// transcript stops rendering lines older than this too.
    pub idle_secs: u64,
    /// Group transcript lines one reply may read (default 16).
    pub room_lines: u32,
    /// Group transcript characters one reply may read, labels included
    /// (default 2400).
    pub room_chars: u32,
    /// Soft per-group episode ceiling (default 40).
    pub episodes_per_group: u32,
    /// Soft total episode ceiling (default 200).
    pub episodes_total: u32,
    /// Default importance for unranked consolidated episodes (1..=5, default 3).
    pub importance_default: u8,
    /// Freshness half-life in days (default 14).
    pub fresh_half_days: u64,
}

impl Default for LlmMemory {
    fn default() -> Self {
        Self {
            short_turns: 6,
            short_chars: 4096,
            idle_secs: 1800,
            room_lines: 16,
            room_chars: 2400,
            episodes_per_group: 40,
            episodes_total: 200,
            importance_default: 3,
            fresh_half_days: 14,
        }
    }
}

impl LlmMemory {
    /// Clamp panel values into the safe ranges the ring and scorer honour.
    pub fn sanitized(&self) -> Self {
        Self {
            short_turns: self.short_turns.clamp(1, 24),
            short_chars: self.short_chars.clamp(512, 16 * 1024),
            idle_secs: self.idle_secs.clamp(60, 24 * 3600),
            room_lines: self.room_lines.clamp(6, 40),
            room_chars: self.room_chars.clamp(800, 4000),
            episodes_per_group: self.episodes_per_group.clamp(1, 200),
            episodes_total: self.episodes_total.clamp(1, 1000),
            importance_default: self.importance_default.clamp(1, 5),
            fresh_half_days: self.fresh_half_days.clamp(1, 365),
        }
    }
}

/// Tiny tool-registry knobs (web tools stay under [`LlmSearch`]).
///
/// `kb_search` and `meme_lookup` start off. Local glossary interpretation starts
/// on. Standard OperatorDocs inject does **not** depend on kb. Reserved
/// future id `live_status` is not a knob here — unmounted allowlist slot only.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(default)]
pub struct LlmTools {
    /// Offer the agentic `kb_search` tool (OperatorDocs FTS only).
    pub kb_search_enabled: bool,
    /// How many `kb_search` calls one reply may spend. Zero means the default.
    pub kb_max_uses: u8,
    /// Capped local glossary interpretation of the member conversation.
    pub meme_glossary_enabled: bool,
    /// Mount `meme_lookup` (local → cnmeme when lookup is on; no third bool).
    pub meme_lookup_enabled: bool,
}

impl Default for LlmTools {
    fn default() -> Self {
        Self {
            kb_search_enabled: false,
            kb_max_uses: 0,
            meme_glossary_enabled: true,
            meme_lookup_enabled: false,
        }
    }
}

impl LlmTools {
    /// Resolved kb budget: 0 → default 1; hard cap 2.
    pub fn kb_uses(&self) -> u8 {
        match self.kb_max_uses {
            0 => DEFAULT_KB_USES,
            other => other.min(MAX_KB_USES),
        }
    }

    pub fn sanitized(&self) -> Self {
        Self {
            kb_search_enabled: self.kb_search_enabled,
            kb_max_uses: self.kb_uses(),
            meme_glossary_enabled: self.meme_glossary_enabled,
            meme_lookup_enabled: self.meme_lookup_enabled,
        }
    }
}

/// Trim, drop empty, dedupe while preserving first-seen order.
/// Shared by prefer_packs and prefer_docs (pack ids / docs.id); cap 32×64.
pub fn sanitize_prefer_packs(raw: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(raw.len());
    for id in raw {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            continue;
        }
        if out.iter().any(|seen: &String| seen == trimmed) {
            continue;
        }
        // Cap one id length so a paste cannot bloat the config record.
        let clipped: String = trimmed.chars().take(64).collect();
        out.push(clipped);
        if out.len() >= 32 {
            break;
        }
    }
    out
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssistantMode {
    #[default]
    Off,
    Learn,
    Participate,
}

impl AssistantMode {
    pub fn learning_enabled(self) -> bool {
        self != Self::Off
    }

    pub fn chat_enabled(self) -> bool {
        self == Self::Participate
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct LlmLearning {
    pub search_enabled: bool,
    pub public_topics: Vec<String>,
    pub batches_per_scope_hour: u32,
    pub model_attempts_per_hour: u32,
    pub searches_per_hour: u32,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AssistantAdministrator {
    pub origin: String,
    pub principal: String,
    pub label: String,
}

impl Default for LlmLearning {
    fn default() -> Self {
        Self {
            search_enabled: false,
            public_topics: Vec::new(),
            batches_per_scope_hour: 6,
            model_attempts_per_hour: 24,
            searches_per_hour: 6,
        }
    }
}

pub const MAX_MODEL_ROUTES: usize = 8;

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ModelRoute {
    pub provider_id: String,
    pub model_id: String,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ImageGeneration {
    pub enabled: bool,
    pub provider_id: String,
    pub model_id: String,
    pub per_group_hourly: u32,
}

impl Default for ImageGeneration {
    fn default() -> Self {
        Self {
            enabled: false,
            provider_id: String::new(),
            model_id: String::new(),
            per_group_hourly: 3,
        }
    }
}

pub(crate) fn validate_model_routes(routes: &[ModelRoute]) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    if routes.len() > MAX_MODEL_ROUTES {
        return Err(format!("每组最多 {MAX_MODEL_ROUTES} 条模型线路"));
    }
    for route in routes {
        if !valid_model_id(&route.provider_id, 16) || !valid_model_id(&route.model_id, 120) {
            return Err("模型线路需要完整的提供商和型号；提供商最多 16 字，型号最多 120 字，不能含首尾空格或控制字符".into());
        }
        if !seen.insert((&route.provider_id, &route.model_id)) {
            return Err("同一组不能重复选择相同的提供商和型号".into());
        }
    }
    Ok(())
}

fn valid_model_id(id: &str, limit: usize) -> bool {
    !id.is_empty()
        && id == id.trim()
        && id.chars().count() <= limit
        && !id.chars().any(char::is_control)
}

impl ImageGeneration {
    pub(crate) fn configured(&self) -> bool {
        self.enabled || !self.provider_id.is_empty() || !self.model_id.is_empty()
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        if !(1..=30).contains(&self.per_group_hourly) {
            return Err("群内生图额度应为每群每小时 1–30 次".into());
        }
        if self.configured()
            && (!valid_model_id(&self.provider_id, 16) || !valid_model_id(&self.model_id, 120))
        {
            return Err("生图需要完整的提供商和型号；提供商最多 16 字，型号最多 120 字，不能含首尾空格或控制字符".into());
        }
        Ok(())
    }
}

/// 群助手 (design §llm). Every switch is here so one record decides what the
/// helper may do; `enabled` is the master switch and defaults off.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(default)]
pub struct LlmConfig {
    pub enabled: bool,
    pub administrators: Vec<AssistantAdministrator>,
    pub group_modes: BTreeMap<u32, AssistantMode>,
    pub learning: LlmLearning,
    /// Distil finished turns into episodic memory in the background.
    pub episodic: bool,
    /// Keep a salted per-member key (never an openid) for recall.
    pub members: bool,
    /// Answer group chatter that does not @ the bot. Needs the group admin to
    /// widen the bot's message range first; off by default.
    pub auto: bool,
    /// Answer the bound admin's private chatter.
    pub direct: bool,
    /// Inject the `knowledge.md` channel lines that matched.
    pub knowledge: bool,
    /// Document ids or `pack:<id>` -> usage. Absent means derive legacy preferences.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knowledge_sources: Option<BTreeMap<String, KnowledgeSource>>,
    /// OperatorDocs pack ids preferred for 接话【频道知识】 inject.
    /// Empty = tip bit-identical FTS over all visible docs. Sanitize on read:
    /// trim, drop empty, dedupe preserving order.
    #[serde(default)]
    pub knowledge_prefer_packs: Vec<String>,
    /// OperatorDocs pack ids preferred for 开播附句【企划参考】 inject.
    /// Empty = tip bit-identical caption (NO retrieve / NO fence) — asymmetric
    /// vs knowledge_prefer_packs empty=full FTS. Never inherits 接话 prefer.
    #[serde(default)]
    pub caption_prefer_packs: Vec<String>,
    /// OperatorDocs doc ids preferred for 接话【频道知识】 inject (panel uploads).
    /// Independent of knowledge_prefer_packs; hit = pack OR doc. Empty with
    /// empty packs = tip full visible FTS. Sanitize same as prefer packs.
    #[serde(default)]
    pub knowledge_prefer_docs: Vec<String>,
    /// OperatorDocs doc ids preferred for 开播附句【企划参考】 inject.
    /// Empty with empty caption_prefer_packs = tip no inject. Never inherits
    /// 接话 prefer docs/packs. Sanitize same as prefer packs.
    #[serde(default)]
    pub caption_prefer_docs: Vec<String>,
    /// Let the model pick a sticker by name.
    pub stickers: bool,
    /// Queue admitted group images for review. Off never persists inputs.
    pub collect_images: bool,
    /// Additional Image View calls for collection, across all groups per hour.
    pub image_extra_hourly: u32,
    /// Add one assistant-written line to a go-live notice. One call per notice,
    /// and the same line goes to the admin and to every group: a notice that
    /// said different things per chat would be a different notice.
    pub comment_live: bool,
    /// How long a go-live notice may wait for that line before going out
    /// alone. The panel owns this number: a group that would rather have the
    /// notice on time than the line attached can set it to 0.
    pub comment_grace_secs: u64,
    /// Selected reply model. A provider id pins it to that card; old bare ids
    /// still resolve to the first matching model in the catalog.
    pub model: String,
    pub model_provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_routes: Option<Vec<ModelRoute>>,
    #[serde(default)]
    pub planner_routes: Vec<ModelRoute>,
    #[serde(default)]
    pub image_generation: ImageGeneration,
    /// Optional Image View selection. Both ids must be present; no implicit
    /// cross-provider choice is made when this pair becomes unavailable.
    pub vision_provider: String,
    pub vision_model: String,
    /// Admin-written pins, injected into every turn.
    pub pins: Vec<String>,
    /// Names that count as addressing the bot when nobody typed `@`.
    ///
    /// A setting, not a constant: the persona card is editable, so the bot may
    /// not be called 大肥鱼 at all. Empty means no name counts, which is the
    /// honest reading of "the admin removed every name".
    #[serde(default = "default_aliases")]
    pub aliases: Vec<String>,
    /// Every provider the operator added, in panel order: official endpoint or
    /// relay alike. The sealed record holds the address and key per `id`; a
    /// provider without a key simply does not answer.
    #[serde(default, alias = "catalogs")]
    pub providers: Vec<Provider>,
    /// Whether the model may look something up mid-reply. Off by default: a
    /// group's chatter leaving the machine is the operator's call, not ours.
    #[serde(default)]
    pub search: LlmSearch,
    /// Allowlisted tool knobs (`kb_search` / meme knobs default-off). Web search stays in `search`.
    #[serde(default)]
    pub tools: LlmTools,
    /// The decision model: a small yes/no judge that reads an unaddressed line
    /// with the room's last few turns and says whether the bot should answer.
    /// Separate from the reply providers because it returns a probability, not
    /// prose, and because it is the only place the operator can bound the cost
    /// of merely looking at a message.
    #[serde(default)]
    pub decide: LlmDecide,
    /// When the bot may speak in a group nobody addressed it in.
    ///
    /// The old rule was hard-coded: name hit only. A group where the bot is a
    /// member rather than a help desk wants a wider or a narrower door, and
    /// the operator is the one who knows which.
    #[serde(default)]
    pub wake: Wake,
    /// Continuous willingness to join an unaddressed group conversation.
    #[serde(default)]
    pub talk: Talk,
    /// Optional group reply-task starts per hour. A started failure counts;
    /// this does not count HTTP calls or successful messages.
    #[serde(default)]
    pub reply_tasks_per_hour: Option<u32>,
    /// 短轮 Memory ring / Episode / Profile knobs (not RoomLog).
    #[serde(default)]
    pub memory: LlmMemory,
    /// Seconds the post-bot force-Jev arm stays live after a successful send
    /// or notice (60–300; default 120).
    #[serde(default = "default_post_bot_judge_secs")]
    pub post_bot_judge_secs: u64,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            decide: LlmDecide::default(),
            enabled: false,
            group_modes: BTreeMap::new(),
            administrators: Vec::new(),
            learning: LlmLearning::default(),
            episodic: true,
            members: true,
            auto: false,
            direct: true,
            knowledge: true,
            knowledge_sources: None,
            knowledge_prefer_packs: Vec::new(),
            caption_prefer_packs: Vec::new(),
            knowledge_prefer_docs: Vec::new(),
            caption_prefer_docs: Vec::new(),
            stickers: true,
            collect_images: false,
            image_extra_hourly: 6,
            comment_live: false,
            comment_grace_secs: 30,
            model: String::new(),
            model_provider: String::new(),
            reply_routes: None,
            planner_routes: Vec::new(),
            image_generation: ImageGeneration::default(),
            vision_provider: String::new(),
            vision_model: String::new(),
            pins: Vec::new(),
            aliases: default_aliases(),
            providers: Vec::new(),
            search: LlmSearch::default(),
            tools: LlmTools::default(),
            wake: Wake::default(),
            talk: Talk::default(),
            reply_tasks_per_hour: None,
            memory: LlmMemory::default(),
            post_bot_judge_secs: default_post_bot_judge_secs(),
        }
    }
}

impl LlmConfig {
    pub(crate) fn requires_route_groups(&self) -> bool {
        self.reply_routes.is_some()
            || !self.planner_routes.is_empty()
            || self.image_generation.configured()
    }

    pub fn group_mode(&self, local_id: u32) -> AssistantMode {
        if !self.enabled {
            AssistantMode::Off
        } else {
            self.group_modes
                .get(&local_id)
                .copied()
                .unwrap_or(AssistantMode::Participate)
        }
    }

    pub fn learning_enabled(&self, local_id: u32) -> bool {
        self.group_mode(local_id).learning_enabled()
    }

    pub fn chat_enabled(&self, local_id: u32) -> bool {
        self.group_mode(local_id).chat_enabled()
    }

    pub fn sources(&self) -> Option<BTreeMap<String, KnowledgeSource>> {
        self.knowledge_sources.as_ref().map(|sources| {
            sources
                .iter()
                .filter_map(|(id, usage)| {
                    let id = id.trim();
                    (!id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control))
                        .then(|| (id.to_string(), *usage))
                })
                .take(256)
                .collect()
        })
    }
    /// Sanitized prefer-pack ids (trim / drop empty / dedupe, order preserved).
    pub fn prefer_packs(&self) -> Vec<String> {
        sanitize_prefer_packs(&self.knowledge_prefer_packs)
    }

    /// Sanitized caption prefer-pack ids (same sanitize; independent list).
    pub fn caption_prefer_packs(&self) -> Vec<String> {
        sanitize_prefer_packs(&self.caption_prefer_packs)
    }

    /// Sanitized 接话 prefer-doc ids (docs.id; same sanitize as packs).
    pub fn prefer_docs(&self) -> Vec<String> {
        sanitize_prefer_packs(&self.knowledge_prefer_docs)
    }

    /// Sanitized caption prefer-doc ids (same sanitize; independent list).
    pub fn caption_prefer_docs(&self) -> Vec<String> {
        sanitize_prefer_packs(&self.caption_prefer_docs)
    }

    /// The grace the worker honours. Anything past two minutes is a typo and
    /// a notice that old is not news any more, so the panel's number is only
    /// trusted up to that.
    pub fn caption_grace(&self) -> u64 {
        self.comment_grace_secs.min(120)
    }

    /// Post-bot force-Jev TTL, clamped to the design window (60–300).
    pub fn post_bot_judge_secs(&self) -> u64 {
        self.post_bot_judge_secs.clamp(60, 300)
    }

    /// Resolve the catalog selection without consulting secrets. Explicit
    /// pairs never rebind when a model or card disappears. Bare legacy ids
    /// keep their first-match/first-model compatibility.
    pub fn selected(&self) -> Option<(&Provider, &LlmModel)> {
        if !self.model_provider.trim().is_empty() {
            return self.model_pair(&self.model_provider, &self.model);
        }
        let mut first = None;
        for provider in &self.providers {
            for model in &provider.models {
                if model.id == self.model {
                    return Some((provider, model));
                }
                first.get_or_insert((provider, model));
            }
        }
        first
    }

    pub fn vision_selected(&self) -> Option<(&Provider, &LlmModel)> {
        self.model_pair(&self.vision_provider, &self.vision_model)
            .filter(|(_, model)| model.vision)
    }

    fn model_pair(&self, provider_id: &str, model_id: &str) -> Option<(&Provider, &LlmModel)> {
        let provider = self
            .providers
            .iter()
            .find(|provider| !provider_id.trim().is_empty() && provider.id == provider_id.trim())?;
        let model = provider
            .models
            .iter()
            .find(|model| model.id == model_id.trim())?;
        Some((provider, model))
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeReply {
    Off,
    #[default]
    Search,
    Always,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KnowledgeSource {
    pub reply: KnowledgeReply,
    pub caption: bool,
}

/// Whether the assistant may search, and through which providers.
///
/// Nothing secret lives here: each provider's key sits in the sealed
/// `search_keys` map next to the LLM provider keys. The switch exists because
/// searching sends the group's question to a third party.
#[derive(Debug, Serialize, Clone, PartialEq, Eq, Default)]
pub struct LlmSearch {
    pub enabled: bool,
    pub mode: SearchMode,
    /// Which provider to try first when that row is ready. Empty (or unknown)
    /// falls back to the first ready provider in list order.
    pub active_id: String,
    /// How many lookups one reply may spend. Zero is a misconfiguration and is
    /// read as the default rather than as "no limit".
    pub max_uses: u8,
    pub providers: Vec<SearchProvider>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchMode {
    #[default]
    Priority,
    Aggregate,
}

impl LlmSearch {
    /// The number of searches a single reply may run.
    pub fn uses(&self) -> u8 {
        match self.max_uses {
            0 => DEFAULT_SEARCH_USES,
            other => other.min(MAX_SEARCH_USES),
        }
    }
}

/// One search source the panel listed. The sealed key is keyed by [`SearchProvider::id`].
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct SearchProvider {
    pub id: String,
    /// What the panel shows. Empty falls back to the kind's label.
    pub name: String,
    pub kind: SearchKind,
    /// Empty means the kind's own address.
    pub base_url: String,
    pub enabled: bool,
}

/// Custom deserialize so a pre-multi-provider `{backend,endpoint}` record lands
/// as one `providers` row (`s1`) without a separate migration pass.
impl<'de> Deserialize<'de> for LlmSearch {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            #[serde(default)]
            enabled: bool,
            #[serde(default)]
            mode: SearchMode,
            #[serde(default)]
            active_id: String,
            #[serde(default)]
            max_uses: u8,
            /// Present (even empty) means the new shape; absent means migrate.
            #[serde(default)]
            providers: Option<Vec<SearchProvider>>,
            #[serde(default)]
            backend: Option<LegacySearchBackend>,
            #[serde(default)]
            endpoint: String,
        }
        let raw = Raw::deserialize(deserializer)?;
        if let Some(providers) = raw.providers {
            return Ok(Self {
                enabled: raw.enabled,
                mode: raw.mode,
                active_id: raw.active_id,
                max_uses: raw.max_uses,
                providers,
            });
        }
        // Legacy single-backend shape.
        let Some(backend) = raw.backend else {
            return Ok(Self {
                enabled: raw.enabled,
                mode: raw.mode,
                active_id: raw.active_id,
                max_uses: raw.max_uses,
                providers: Vec::new(),
            });
        };
        match backend {
            LegacySearchBackend::Off => Ok(Self {
                enabled: false,
                mode: raw.mode,
                active_id: String::new(),
                max_uses: raw.max_uses,
                providers: Vec::new(),
            }),
            other => {
                let kind = other.into_kind();
                Ok(Self {
                    enabled: raw.enabled,
                    mode: raw.mode,
                    active_id: "s1".to_string(),
                    max_uses: raw.max_uses,
                    providers: vec![SearchProvider {
                        id: "s1".to_string(),
                        name: kind.label().to_string(),
                        kind,
                        base_url: raw.endpoint,
                        enabled: true,
                    }],
                })
            }
        }
    }
}

/// Wire spelling of the old single-backend enum, including `off`.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LegacySearchBackend {
    Off,
    Bing,
    #[serde(rename = "duckduckgo", alias = "duck_duck_go", alias = "ddg")]
    DuckDuckGo,
    Tavily,
    Brave,
    Bocha,
    Exa,
    Serper,
}

impl LegacySearchBackend {
    fn into_kind(self) -> SearchKind {
        match self {
            Self::Off => SearchKind::Bing, // unreachable: Off handled above
            Self::Bing => SearchKind::Bing,
            Self::DuckDuckGo => SearchKind::DuckDuckGo,
            Self::Tavily => SearchKind::Tavily,
            Self::Brave => SearchKind::Brave,
            Self::Bocha => SearchKind::Bocha,
            Self::Exa => SearchKind::Exa,
            Self::Serper => SearchKind::Serper,
        }
    }
}

/// The decision model (TypeSafe Jev and anything shaped like it): one POST, a
/// typed answer, no prose. Priced per input token and rate limited per key, so
/// the settings are a threshold and a ceiling rather than a prompt.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LlmDecide {
    pub enabled: bool,
    /// Empty means the vendor's own address.
    pub endpoint: String,
    /// Model alias, e.g. `jev-latest`.
    pub model: String,
    /// How sure the judge has to be before the bot speaks, in thousandths
    /// (`700` = 0.70). Integers so the panel slider, the stored file and the
    /// comparison all agree exactly; floats would drift on the round trip.
    pub confidence_permille: u16,
    /// Ceiling per group per hour: every judged line is one request.
    pub per_hour: u32,
    /// Separate from the historical per_hour=0 default. Turning this off
    /// preserves the last configured number and its recent attempt history.
    #[serde(default = "default_hourly_limit_enabled")]
    pub hourly_limit_enabled: bool,
    /// How the endpoint wants to be asked. TypeSafe answers with a typed
    /// object at the address itself; every relay in the world speaks
    /// `/chat/completions` instead. Two shapes, one switch.
    #[serde(default)]
    pub style: DecideStyle,
}

/// The wire shape of the judge endpoint.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecideStyle {
    /// TypeSafe System One: POST the address itself, read `answers.*`.
    Typesafe,
    /// OpenAI-compatible chat completions, asked to answer in JSON. The
    /// default because nearly every endpoint an operator has is one of these.
    #[default]
    Chat,
}

impl Default for LlmDecide {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: String::new(),
            model: "jev-latest".to_string(),
            confidence_permille: DEFAULT_DECIDE_CONFIDENCE,
            per_hour: DEFAULT_DECIDE_PER_HOUR,
            hourly_limit_enabled: true,
            style: DecideStyle::default(),
        }
    }
}

impl LlmDecide {
    /// The confidence bar this config actually means, kept inside `0.0..=1.0`
    /// so a hand-edited file cannot make the bot answer everything.
    pub fn confidence(&self) -> f32 {
        f32::from(self.confidence_permille.min(1_000)) / 1_000.0
    }

    /// How many judged lines one group may cost per hour.
    pub fn hourly(&self) -> u32 {
        match self.per_hour {
            0 => DEFAULT_DECIDE_PER_HOUR,
            other => other.min(MAX_DECIDE_PER_HOUR),
        }
    }
}

/// One judge call per unaddressed message is the ceiling; sixty an hour is the
/// default because a busy group sends far more lines than it says anything to
/// the bot.
pub const DEFAULT_DECIDE_CONFIDENCE: u16 = 700;
pub const DEFAULT_DECIDE_PER_HOUR: u32 = 60;
pub const MAX_DECIDE_PER_HOUR: u32 = 600;
pub const MAX_REPLY_TASKS_PER_HOUR: u32 = 600;

pub(crate) fn default_hourly_limit_enabled() -> bool {
    true
}

/// One search opens one extra round trip, so the ceiling is about latency and
/// cost, not about politeness.
pub const MAX_SEARCH_USES: u8 = 3;
pub const DEFAULT_SEARCH_USES: u8 = 2;
/// Agentic kb_search uses per reply (0 in config → this).
pub const DEFAULT_KB_USES: u8 = 1;
/// Hard cap on kb_search uses per reply.
pub const MAX_KB_USES: u8 = 2;
/// Single-reply total tool steps (web + read + kb).
pub const MAX_TOOL_STEPS: u8 = 4;
pub const MAX_WAKE_PERMILLE: u16 = 200;
pub const MAX_WAKE_KEYWORDS: usize = 12;
pub const WAKE_KEYWORD_MAX_CHARS: usize = 16;

/// When the assistant may answer a group message that was not addressed to it.
///
/// Three doors, widest last. All shut by default except the name: an upgrade
/// must not turn a quiet bot into one that talks over people.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct Wake {
    /// Answer when the text calls the bot by one of [`LlmConfig::aliases`].
    pub name: bool,
    /// Answer when the message is about a stream, even unnamed.
    pub topic: bool,
    /// Chance per thousand to join any group message at all. Capped low: a
    /// bot that speaks because a die said so is charming once and tiresome
    /// by the third time.
    pub permille: u16,
    /// What counts as talking about a stream when `topic` is on.
    pub keywords: Vec<String>,
}

pub fn default_wake_keywords() -> Vec<String> {
    ["直播", "开播", "下播", "播什么", "几点开", "在看什么"]
        .iter()
        .map(|word| (*word).to_string())
        .collect()
}

impl Default for Wake {
    fn default() -> Self {
        Self {
            name: true,
            topic: false,
            permille: 0,
            keywords: default_wake_keywords(),
        }
    }
}

impl Wake {
    /// Whether any door other than the name is open. The name alone needs no
    /// new plumbing: it is what the bot already did.
    pub fn expands(&self) -> bool {
        self.topic || self.permille > 0
    }
}

/// Willingness scale, not a percentage promise or a message quota. Legacy
/// presets are read only; every new stored/wire value is numeric.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Talk(u8);

impl Default for Talk {
    fn default() -> Self {
        Self(50)
    }
}

impl Talk {
    pub fn new(value: u8) -> Option<Self> {
        (value <= 100).then_some(Self(value))
    }

    pub fn value(self) -> u8 {
        self.0
    }
}

impl<'de> Deserialize<'de> for Talk {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(deserializer)?;
        match raw {
            serde_json::Value::Null => Ok(Self::default()),
            serde_json::Value::String(value) => Ok(Self(match value.trim() {
                "quiet" => 25,
                "chatty" => 100,
                _ => 50,
            })),
            serde_json::Value::Number(value) => value
                .as_u64()
                .and_then(|value| u8::try_from(value).ok())
                .and_then(Self::new)
                .ok_or_else(|| serde::de::Error::custom("插话意愿应为 0–100 的整数")),
            _ => Err(serde::de::Error::custom("插话意愿应为 0–100 的整数")),
        }
    }
}

/// Which search dialect a provider row speaks. There is no `Off` kind: turning
/// search off is [`LlmSearch::enabled`], not a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchKind {
    /// `bing.com/search?format=rss`: no key, and the RSS shape is stable.
    #[default]
    Bing,
    /// The HTML result page. No key; occasionally refuses a datacenter IP.
    ///
    /// The panel has always spelled this `duckduckgo`; the derived
    /// `snake_case` spelling would be `duck_duck_go`, so both are accepted and
    /// the compact one is what we write back.
    #[serde(rename = "duckduckgo", alias = "duck_duck_go", alias = "ddg")]
    DuckDuckGo,
    /// Needs a key, returns clean JSON.
    Tavily,
    /// Needs a key, returns clean JSON.
    Brave,
    /// Needs a key; the only one here that is strong on Chinese pages.
    Bocha,
    /// Exa neural search. Needs a key.
    Exa,
    /// Serper Google results. Needs a key.
    Serper,
}

impl SearchKind {
    /// Whether this dialect refuses to work without a key.
    pub fn needs_key(self) -> bool {
        matches!(
            self,
            Self::Tavily | Self::Brave | Self::Bocha | Self::Exa | Self::Serper
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Bing => "Bing（无需 Key）",
            Self::DuckDuckGo => "DuckDuckGo（无需 Key）",
            Self::Tavily => "Tavily",
            Self::Brave => "Brave",
            Self::Bocha => "博查",
            Self::Exa => "Exa",
            Self::Serper => "Serper",
        }
    }

    /// Built-in address when the row's `base_url` is empty.
    pub fn default_endpoint(self) -> &'static str {
        match self {
            Self::Bing => "https://www.bing.com/search",
            Self::DuckDuckGo => "https://html.duckduckgo.com/html/",
            Self::Tavily => "https://api.tavily.com/search",
            Self::Brave => "https://api.search.brave.com/res/v1/web/search",
            Self::Bocha => "https://api.bochaai.com/v1/web-search",
            Self::Exa => "https://api.exa.ai",
            Self::Serper => "https://google.serper.dev",
        }
    }
}

/// How many search providers the panel may list.
pub const LLM_MAX_SEARCH_PROVIDERS: usize = 8;

/// One relay the assistant may call. Everything here is non-secret and is
/// echoed to the panel; the API key alone lives in the sealed record, keyed by
/// [`Provider::id`].
///
/// The id is a stable handle the store assigns (`p1`, `p2`, …) precisely so
/// that deleting a row in the panel cannot shift another row's key: an index
/// as identity makes a delete into a silent credential transplant.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Provider {
    pub id: String,
    /// What the panel shows. Empty falls back to the host.
    #[serde(alias = "display_name")]
    pub name: String,
    pub protocol: Protocol,
    pub auth: Auth,
    pub thinking_format: ThinkingFormat,
    pub models: Vec<LlmModel>,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct LlmModel {
    /// The id sent on the wire (`gpt-4o-mini`, `deepseek-flash`, ...).
    pub id: String,
    /// What the panel shows; falls back to `id`.
    pub name: String,
    pub vision: bool,
    /// 0 = unknown; nothing enforces it, it only bounds what we send.
    pub context_window: u32,
    /// Sent as `max_tokens` / `max_output_tokens`.
    pub max_tokens: u32,
    /// Selected effort id; empty means the first one.
    pub reasoning: String,
    pub efforts: Vec<Effort>,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Effort {
    pub id: String,
    pub kind: EffortKind,
}

/// Three semantics, not one string: `off` sends no reasoning field, `level`
/// sends a named effort, `budget` sends an Anthropic token budget. Struct
/// variants keep the tag usable by serde's internally-tagged form.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EffortKind {
    #[default]
    Off,
    Level {
        value: String,
    },
    Budget {
        value: u32,
    },
}

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    #[default]
    ChatCompletions,
    Responses,
    AnthropicMessages,
}

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Auth {
    #[default]
    Auto,
    Bearer,
    XApiKey,
}

/// Which dialect the relay speaks for the reasoning switch (see
/// `research/deepseek-official.md`): the official API enables thinking by
/// default and only honours `{"thinking":{"type":"disabled"}}`, while plain
/// OpenAI relays know only `reasoning_effort`. `Auto` picks by protocol and
/// host.
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingFormat {
    #[default]
    Auto,
    Openai,
    Deepseek,
    Anthropic,
}

impl ThinkingFormat {
    /// The dialect actually used: `Auto` resolves to the one the endpoint
    /// speaks, so `complete.rs` never branches on `Auto` itself.
    pub fn resolved(self, protocol: Protocol, base_url: &str) -> Self {
        match self {
            Self::Auto => match protocol {
                Protocol::AnthropicMessages => Self::Anthropic,
                _ if is_deepseek(base_url) => Self::Deepseek,
                _ => Self::Openai,
            },
            explicit => explicit,
        }
    }
}

fn is_deepseek(base_url: &str) -> bool {
    reqwest::Url::parse(base_url)
        .ok()
        .and_then(|url| url.host_str().map(|host| host.to_ascii_lowercase()))
        .is_some_and(|host| host == "api.deepseek.com")
}

/// Upper bounds the panel shares. Kept next to `validate` so one edit changes
/// both the check and the message.
pub const LLM_MAX_PROVIDERS: usize = 8;
pub const LLM_MAX_MODELS: usize = 8;
pub const LLM_MAX_EFFORTS: usize = 8;
pub const LLM_MAX_PINS: usize = 8;
pub const LLM_MAX_PIN_BYTES: usize = 2048;
pub const LLM_MAX_ALIASES: usize = 8;
pub const LLM_ALIAS_MAX_CHARS: usize = 12;
pub const LLM_SEARCH_ENDPOINT_MAX: usize = 200;
pub const LLM_MAX_CARDS: usize = 20;
pub const LLM_CARD_NAME_MAX: usize = 40;
pub const LLM_CARD_CONTENT_MAX: usize = 4096;

/// The names the shipped persona answers to. Only a default: the panel owns
/// the list, and an empty list is honoured as "no names at all".
pub const DEFAULT_ALIASES: &[&str] = &["大肥鱼", "肥鱼", "小助手"];

fn default_post_bot_judge_secs() -> u64 {
    120
}

fn default_aliases() -> Vec<String> {
    DEFAULT_ALIASES
        .iter()
        .map(|alias| alias.to_string())
        .collect()
}

fn validate_llm(llm: &LlmConfig) -> Result<(), String> {
    if let Some(routes) = &llm.reply_routes {
        validate_model_routes(routes)?;
    }
    validate_model_routes(&llm.planner_routes)?;
    llm.image_generation.validate()?;
    let mut administrators = std::collections::HashSet::new();
    if llm.administrators.len() > 32
        || llm.administrators.iter().any(|administrator| {
            !crate::notify::llm::knowledge::replication::valid_receipt(&administrator.origin)
                || !crate::notify::llm::knowledge::replication::valid_receipt(
                    &administrator.principal,
                )
                || administrator.label.trim().is_empty()
                || administrator.label.chars().count() > 64
                || administrator.label.chars().any(char::is_control)
                || !administrators.insert((&administrator.origin, &administrator.principal))
        })
    {
        return Err("助手管理员需绑定有效来源和账号，最多 32 位；展示称呼最多 64 字".into());
    }
    if llm.group_modes.len() > 256 || llm.group_modes.contains_key(&0) {
        return Err("群助手模式需要有效群编号，最多保存 256 个群".into());
    }
    if !(1..=6).contains(&llm.learning.batches_per_scope_hour)
        || !(1..=1200).contains(&llm.learning.model_attempts_per_hour)
        || !(1..=120).contains(&llm.learning.searches_per_hour)
    {
        return Err("学习额度需为每群每小时 1–6 批、模型 1–1200 次、搜索 1–120 次".into());
    }
    let mut public_topics = std::collections::HashSet::new();
    if llm.learning.public_topics.len() > 32
        || llm.learning.public_topics.iter().any(|topic| {
            topic.trim().is_empty()
                || topic != topic.trim()
                || topic.chars().count() > 64
                || topic.len() > 192
                || topic.chars().any(char::is_control)
                || topic.contains("://")
                || topic.starts_with("www.")
                || !public_topics.insert(topic)
        })
    {
        return Err("学习关注主题最多 32 个，每项需为不重复的 1–64 字纯文本，不能含网址".into());
    }
    if llm
        .reply_tasks_per_hour
        .is_some_and(|limit| !(1..=MAX_REPLY_TASKS_PER_HOUR).contains(&limit))
    {
        return Err("回话任务启动上限应为每群每小时 1–600 次，或关闭限制".into());
    }
    if !(1..=30).contains(&llm.image_extra_hourly) {
        return Err("图片收集的额外 Image View 额度应为每小时 1–30 次".into());
    }
    for id in [&llm.model_provider, &llm.vision_provider] {
        if id.chars().count() > 16 || id.chars().any(char::is_control) {
            return Err("模型提供商 id 应为 1–16 字".into());
        }
    }
    for id in [&llm.model, &llm.vision_model] {
        if id.chars().count() > 120 || id.chars().any(char::is_control) {
            return Err("模型 id 最多 120 字，不能含控制字符".into());
        }
    }
    if llm.vision_provider.trim().is_empty() != llm.vision_model.trim().is_empty() {
        return Err("Image View 模型需要同时选择提供商和型号".into());
    }
    let decide = &llm.decide;
    if decide.model.trim().chars().count() > 64 {
        return Err("判定模型的名称最多 64 字".to_string());
    }
    if decide.confidence_permille > 1_000 {
        return Err("判定的把握阈值应在 0 到 1000 之间（千分数）".to_string());
    }
    if decide.per_hour > MAX_DECIDE_PER_HOUR {
        return Err(format!("判定每小时最多 {MAX_DECIDE_PER_HOUR} 次"));
    }
    let endpoint = decide.endpoint.trim();
    if !endpoint.is_empty() && !llm_base_url_allowed(endpoint) {
        return Err("判定模型的地址必须是 https（或本机 http）".to_string());
    }
    if llm.providers.len() > LLM_MAX_PROVIDERS {
        return Err(format!("最多 {LLM_MAX_PROVIDERS} 个提供商"));
    }
    // Ids are what pairs a provider with its sealed key: a duplicate would make
    // that pairing ambiguous, an empty one impossible.
    let mut seen: Vec<&str> = Vec::new();
    for provider in &llm.providers {
        let id = provider.id.trim();
        if id.chars().count() > 16 {
            return Err("提供商 id 应为 1–16 字".to_string());
        }
        if !id.is_empty() {
            if seen.contains(&id) {
                return Err("提供商 id 重复".to_string());
            }
            seen.push(id);
        }
    }
    if llm.aliases.len() > LLM_MAX_ALIASES {
        return Err(format!("最多 {LLM_MAX_ALIASES} 个名字"));
    }
    for alias in &llm.aliases {
        let alias = alias.trim();
        if alias.is_empty() {
            return Err("名字不能是空行".to_string());
        }
        if alias.chars().count() > LLM_ALIAS_MAX_CHARS {
            return Err(format!("名字最多 {LLM_ALIAS_MAX_CHARS} 个字"));
        }
    }
    if llm.wake.permille > MAX_WAKE_PERMILLE {
        return Err(format!("随机接话最多 {MAX_WAKE_PERMILLE}‰"));
    }
    if llm.wake.keywords.len() > MAX_WAKE_KEYWORDS {
        return Err(format!("话题词最多 {MAX_WAKE_KEYWORDS} 个"));
    }
    for keyword in &llm.wake.keywords {
        let keyword = keyword.trim();
        if keyword.is_empty() {
            return Err("话题词不能是空行".to_string());
        }
        if keyword.chars().count() > WAKE_KEYWORD_MAX_CHARS {
            return Err(format!("话题词最多 {WAKE_KEYWORD_MAX_CHARS} 个字"));
        }
    }
    let mem = &llm.memory;
    if !(1..=24).contains(&mem.short_turns) {
        return Err("私聊上下文轮数应在 1–24".to_string());
    }
    if !(512..=16 * 1024).contains(&mem.short_chars) {
        return Err("私聊上下文字数应在 512–16384".to_string());
    }
    if !(60..=24 * 3600).contains(&mem.idle_secs) {
        return Err("上下文静默清空秒数应在 60–86400".to_string());
    }
    if !(6..=40).contains(&mem.room_lines) {
        return Err("群聊记录行数应在 6–40".to_string());
    }
    if !(800..=4000).contains(&mem.room_chars) {
        return Err("群聊记录字数应在 800–4000".to_string());
    }
    if !(1..=200).contains(&mem.episodes_per_group) {
        return Err("每群记忆条数上限应在 1–200".to_string());
    }
    if !(1..=1000).contains(&mem.episodes_total) {
        return Err("记忆总条数上限应在 1–1000".to_string());
    }
    if !(1..=5).contains(&mem.importance_default) {
        return Err("记忆默认重要度应在 1–5".to_string());
    }
    if !(1..=365).contains(&mem.fresh_half_days) {
        return Err("记忆半衰期天数应在 1–365".to_string());
    }
    if llm.search.providers.len() > LLM_MAX_SEARCH_PROVIDERS {
        return Err(format!("最多 {LLM_MAX_SEARCH_PROVIDERS} 个搜索源"));
    }
    let mut seen_search: Vec<&str> = Vec::new();
    for (index, provider) in llm.search.providers.iter().enumerate() {
        let id = provider.id.trim();
        if id.chars().count() > 16 {
            return Err("搜索源 id 应为 1–16 字".to_string());
        }
        if !id.is_empty() {
            if seen_search.contains(&id) {
                return Err("搜索源 id 重复".to_string());
            }
            seen_search.push(id);
        }
        let name = provider.name.trim();
        if name.chars().count() > 40 {
            return Err(format!("第 {} 个搜索源的名称过长", index + 1));
        }
        let endpoint = provider.base_url.trim();
        if endpoint.chars().count() > LLM_SEARCH_ENDPOINT_MAX {
            return Err(format!("搜索地址最多 {LLM_SEARCH_ENDPOINT_MAX} 个字符"));
        }
        if !endpoint.is_empty() && !llm_base_url_allowed(endpoint) {
            return Err("搜索地址必须是 https（本机可用 http）".to_string());
        }
    }
    if llm.search.active_id.trim().chars().count() > 16 {
        return Err("搜索 active_id 应为 1–16 字".to_string());
    }
    // kb_max_uses is sanitized on read (0→1, cap 2); no extra panel error needed
    // beyond the bool+u8 shape. Reject absurd raw values that survive serde.
    if llm.tools.kb_max_uses > 8 {
        return Err("知识库工具次数过多".to_string());
    }
    if llm.knowledge_prefer_packs.len() > 64 {
        return Err("接话优选知识包过多".to_string());
    }
    for id in &llm.knowledge_prefer_packs {
        if id.chars().count() > 128 {
            return Err("接话优选知识包 id 过长".to_string());
        }
    }
    if llm.caption_prefer_packs.len() > 64 {
        return Err("开播附句优选知识包过多".to_string());
    }
    for id in &llm.caption_prefer_packs {
        if id.chars().count() > 128 {
            return Err("开播附句优选知识包 id 过长".to_string());
        }
    }
    if llm.knowledge_prefer_docs.len() > 64 {
        return Err("接话优选文档过多".to_string());
    }
    for id in &llm.knowledge_prefer_docs {
        if id.chars().count() > 128 {
            return Err("接话优选文档 id 过长".to_string());
        }
    }
    if llm.caption_prefer_docs.len() > 64 {
        return Err("开播附句优选文档过多".to_string());
    }
    for id in &llm.caption_prefer_docs {
        if id.chars().count() > 128 {
            return Err("开播附句优选文档 id 过长".to_string());
        }
    }
    if llm.pins.len() > LLM_MAX_PINS {
        return Err(format!("置顶最多 {LLM_MAX_PINS} 条"));
    }
    let pins: usize = llm.pins.iter().map(|pin| pin.len()).sum();
    if pins > LLM_MAX_PIN_BYTES {
        return Err(format!("置顶合计不能超过 {LLM_MAX_PIN_BYTES} 字节"));
    }
    if llm.pins.iter().any(|pin| pin.trim().is_empty()) {
        return Err("置顶不能是空行".to_string());
    }
    for (index, provider) in llm.providers.iter().enumerate() {
        let name = provider.name.trim();
        if name.chars().count() > 40 {
            return Err(format!("第 {} 个提供商的名称过长", index + 1));
        }
        if provider.models.len() > LLM_MAX_MODELS {
            return Err(format!(
                "第 {} 个提供商最多 {LLM_MAX_MODELS} 个模型",
                index + 1
            ));
        }
        for model in &provider.models {
            if model.id.trim().is_empty() || model.id.chars().count() > 120 {
                return Err(format!("第 {} 个提供商有模型 id 为空或过长", index + 1));
            }
            if model.name.chars().count() > 120 {
                return Err(format!(
                    "模型 {} 的名称过长",
                    crate::logging::safe_text(&model.id, 40)
                ));
            }
            if model.max_tokens == 0 || model.max_tokens > 1_000_000 {
                return Err(format!(
                    "模型 {} 的输出上限应为 1–1000000",
                    crate::logging::safe_text(&model.id, 40)
                ));
            }
            // 0 means "unknown"; a stated window must be plausible.
            if model.context_window != 0 && !(1024..=2_000_000).contains(&model.context_window) {
                return Err(format!(
                    "模型 {} 的上下文窗口应为 1024–2000000",
                    crate::logging::safe_text(&model.id, 40)
                ));
            }
            if model.efforts.len() > LLM_MAX_EFFORTS {
                return Err(format!(
                    "模型 {} 最多 {LLM_MAX_EFFORTS} 个思考档",
                    crate::logging::safe_text(&model.id, 40)
                ));
            }
            for effort in &model.efforts {
                if effort.id.trim().is_empty() || effort.id.chars().count() > 32 {
                    return Err("思考档名称应为 1–32 字".to_string());
                }
                if let EffortKind::Level { value } = &effort.kind {
                    if value.trim().is_empty() || value.chars().count() > 32 {
                        return Err("思考档取值应为 1–32 字".to_string());
                    }
                }
            }
        }
    }
    Ok(())
}

/// Server-side validation; the ranges match the WebUI (frontend spec §10).
pub fn validate(cfg: &NotifyConfig) -> Result<(), String> {
    let app_id = cfg.qq.app_id.trim();
    let well_formed =
        (5..=20).contains(&app_id.len()) && app_id.bytes().all(|b| b.is_ascii_digit());
    if !app_id.is_empty() && !well_formed {
        return Err("AppID 应为数字".to_string());
    }
    let ranges: [(&str, u64, u64, u64); 8] = [
        ("故障确认", cfg.confirm_secs, 0, 600),
        ("恢复确认", cfg.recovery_hold_secs, 0, 1800),
        ("重复通知冷却", cfg.cooldown_secs, 60, 86_400),
        ("严重事件冷却", cfg.critical_cooldown_secs, 60, 86_400),
        ("多数派确认", cfg.quorum_confirm_secs, 0, 1800),
        ("合并窗口", cfg.coalesce_secs, 0, 300),
        ("无多数派等待", cfg.no_quorum_grace_secs, 30, 3600),
        ("", 0, 0, 0),
    ];
    for (name, value, min, max) in ranges.iter().filter(|range| !range.0.is_empty()) {
        if value < min || value > max {
            return Err(format!("{name}超出范围（{min}–{max} 秒）"));
        }
    }
    for url in [&cfg.qq.api_base, &cfg.qq.token_url] {
        let url = url.trim();
        if !url.is_empty() && !endpoint_allowed(url) {
            return Err("请填写 QQ 官方 https:// 地址（*.qq.com），或留空使用默认值".to_string());
        }
    }
    validate_watch_fields(&cfg.watch).map_err(|error| error.message)?;
    validate_watch_fields(&cfg.group_watch).map_err(|error| error.message)?;
    if let Some(proxy) = cfg.qq.proxy.as_deref().filter(|p| !p.trim().is_empty()) {
        if !["http://", "https://", "socks5://", "socks5h://"]
            .iter()
            .any(|scheme| proxy.trim().starts_with(scheme))
        {
            return Err("代理地址格式无效".to_string());
        }
    }
    if let Some(quiet) = cfg.quiet_hours.as_deref().filter(|q| !q.trim().is_empty()) {
        if super::policy::parse_quiet_hours(quiet).is_none() {
            return Err("免打扰时段格式应为 HH:MM-HH:MM".to_string());
        }
    }
    if !matches!(cfg.style.as_str(), "text" | "markdown") {
        return Err("消息样式只能是 text 或 markdown".to_string());
    }
    for key in cfg.events.keys() {
        if super::event::EventKind::from_key(key).is_none() {
            return Err(format!(
                "未知通知事件：{}",
                crate::logging::safe_text(key, 40)
            ));
        }
    }
    validate_llm(&cfg.llm)?;
    Ok(())
}

/// The admin openid typed into the panel: ASCII letters and digits, at most
/// 128. The message never quotes the input.
pub fn validate_openid(openid: &str) -> Result<(), String> {
    if openid.is_empty() || openid.len() > 128 || !openid.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err("管理员 openid 只能包含字母和数字".to_string());
    }
    Ok(())
}

/// QQ endpoints get the AppSecret and the bearer token, so the URL is parsed:
/// no userinfo, https only to a QQ host (`qq.com` or a subdomain, e.g.
/// `bots.qq.com`, `api.sgroup.qq.com`, `api.bot.qq.com`), or plain http only
/// to an exact loopback host (the mock servers in tests). A panel session
/// can therefore not point the AppSecret at its own server (review M4).
pub fn endpoint_allowed(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    match parsed.scheme() {
        "https" => {
            let host = host.trim_end_matches('.').to_ascii_lowercase();
            host == "qq.com" || host.ends_with(".qq.com")
        }
        "http" => matches!(host, "127.0.0.1" | "localhost" | "[::1]"),
        _ => false,
    }
}

/// Third-party relays get the operator's own key, so the URL is checked
/// separately from `endpoint_allowed` (which is QQ-only). https anywhere, plus
/// plain http only to an exact loopback host for the test mocks. No userinfo:
/// `https://user:pass@host` would put a second credential in the URL.
pub fn llm_base_url_allowed(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    // A query or fragment is never meaningful for a base URL and could carry
    // a key by accident.
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    match parsed.scheme() {
        "https" => true,
        "http" => matches!(host, "127.0.0.1" | "localhost" | "[::1]"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_groups_distinguish_legacy_empty_and_exact_bounded_pairs() {
        let legacy: LlmConfig = serde_json::from_value(serde_json::json!({"model":"old"})).unwrap();
        assert!(legacy.reply_routes.is_none());
        assert!(legacy.planner_routes.is_empty());
        assert!(!legacy.requires_route_groups());
        let mut config = NotifyConfig::default();
        config.llm.reply_routes = Some(Vec::new());
        assert!(config.llm.requires_route_groups());
        assert!(validate(&config).is_ok());
        let route = ModelRoute {
            provider_id: "relay".into(),
            model_id: "missing-model".into(),
        };
        config.llm.reply_routes = Some(vec![route.clone()]);
        config.llm.planner_routes = vec![route.clone()];
        assert!(validate(&config).is_ok());
        let saved = serde_json::to_value(&config).unwrap();
        let read: NotifyConfig = serde_json::from_value(saved).unwrap();
        assert_eq!(read.llm, config.llm);
        config.llm.planner_routes.push(route.clone());
        assert!(validate(&config).is_err());
        for (provider, model) in [
            ("", "text"),
            ("relay", ""),
            (" relay", "text"),
            ("relay", "text\n"),
        ] {
            config.llm.planner_routes = vec![ModelRoute {
                provider_id: provider.into(),
                model_id: model.into(),
            }];
            assert!(validate(&config).is_err());
        }
        config.llm.planner_routes = (0..MAX_MODEL_ROUTES)
            .map(|index| ModelRoute {
                provider_id: "relay".into(),
                model_id: format!("model-{index}"),
            })
            .collect();
        assert!(validate(&config).is_ok());
        config.llm.planner_routes.push(route);
        assert!(validate(&config).is_err());
        config.llm.planner_routes = vec![ModelRoute {
            provider_id: "p".repeat(17),
            model_id: "text".into(),
        }];
        assert!(validate(&config).is_err());
        config.llm.planner_routes = vec![ModelRoute {
            provider_id: "relay".into(),
            model_id: "m".repeat(121),
        }];
        assert!(validate(&config).is_err());
    }

    #[test]
    fn image_generation_selection_is_independent_and_has_a_finite_budget() {
        let mut config = NotifyConfig::default();
        assert_eq!(config.llm.image_generation.per_group_hourly, 3);
        assert!(!config.llm.image_generation.enabled);
        config.llm.image_generation.enabled = true;
        assert!(validate(&config).is_err());
        config.llm.image_generation.provider_id = "relay".into();
        assert!(validate(&config).is_err());
        config.llm.image_generation.model_id = "example-image-model".into();
        assert!(config.llm.providers.is_empty());
        assert!(validate(&config).is_ok());
        assert!(config.llm.requires_route_groups());
        for limit in [0, 31] {
            config.llm.image_generation.per_group_hourly = limit;
            assert!(validate(&config).is_err());
        }
        config.llm.image_generation = ImageGeneration {
            provider_id: "relay".into(),
            ..Default::default()
        };
        assert!(validate(&config).is_err());
    }

    #[test]
    fn group_modes_keep_old_switches_and_separate_learning_from_chat() {
        let disabled: LlmConfig = serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(!disabled.learning_enabled(1));
        assert!(!disabled.chat_enabled(1));
        let mut enabled: LlmConfig =
            serde_json::from_value(serde_json::json!({"enabled":true})).unwrap();
        assert!(enabled.learning_enabled(1));
        assert!(enabled.chat_enabled(1));
        enabled.group_modes.insert(1, AssistantMode::Learn);
        enabled.group_modes.insert(2, AssistantMode::Off);
        assert!(enabled.learning_enabled(1));
        assert!(!enabled.chat_enabled(1));
        assert!(!enabled.learning_enabled(2));
        assert!(enabled.chat_enabled(3));
        let serialized = serde_json::to_value(&enabled).unwrap();
        assert_eq!(serialized["group_modes"]["1"], "learn");
        assert_eq!(
            serde_json::from_value::<LlmConfig>(serialized).unwrap(),
            enabled
        );
        enabled.enabled = false;
        assert!(!enabled.learning_enabled(1));
        assert!(serde_json::from_value::<LlmConfig>(
            serde_json::json!({"group_modes":{"1":"always"}})
        )
        .is_err());
    }

    #[test]
    fn learning_limits_are_finite_and_search_requires_explicit_enable() {
        let mut config = NotifyConfig::default();
        assert!(!config.llm.learning.search_enabled);
        assert_eq!(config.llm.learning.batches_per_scope_hour, 6);
        assert_eq!(config.llm.learning.model_attempts_per_hour, 24);
        assert_eq!(config.llm.learning.searches_per_hour, 6);
        assert!(validate(&config).is_ok());
        config.llm.learning.batches_per_scope_hour = 7;
        assert!(validate(&config).is_err());
        config.llm.learning = LlmLearning::default();
        config.llm.learning.model_attempts_per_hour = 0;
        assert!(validate(&config).is_err());
        config.llm.learning = LlmLearning::default();
        config.llm.learning.searches_per_hour = 121;
        assert!(validate(&config).is_err());
    }

    #[test]
    fn public_learning_topics_are_explicit_bounded_plain_terms() {
        let mut config = NotifyConfig::default();
        assert!(config.llm.learning.public_topics.is_empty());
        for topics in [
            vec![String::new()],
            vec![" APEX".into()],
            vec!["APEX".into(), "APEX".into()],
            vec!["https://example.com".into()],
            vec!["www.example.com".into()],
            vec!["name\nsecret".into()],
            vec!["字".repeat(65)],
        ] {
            config.llm.learning.public_topics = topics;
            assert!(validate(&config).is_err());
        }
        config.llm.learning.public_topics = vec!["APEX".into(), "胡桃のあ".into()];
        assert!(validate(&config).is_ok());
    }

    #[test]
    fn image_collection_defaults_off_and_extra_allowance_is_bounded() {
        let cfg: LlmConfig = serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(!cfg.collect_images);
        assert_eq!(cfg.image_extra_hourly, 6);
        let mut cfg = NotifyConfig::default();
        for count in [0, 31, u32::MAX] {
            cfg.llm.image_extra_hourly = count;
            assert!(validate(&cfg).is_err());
        }
        for count in [1, 6, 30] {
            cfg.llm.image_extra_hourly = count;
            assert!(validate(&cfg).is_ok());
        }
    }

    #[test]
    fn old_model_selection_defaults_and_exact_pairs_survive_serialization() {
        let mut cfg: LlmConfig =
            serde_json::from_value(serde_json::json!({"model":"same"})).unwrap();
        assert!(cfg.model_provider.is_empty());
        assert!(cfg.vision_provider.is_empty());
        assert!(cfg.vision_model.is_empty());
        cfg.providers = ["first", "second"]
            .into_iter()
            .map(|id| Provider {
                id: id.into(),
                models: vec![LlmModel {
                    id: "same".into(),
                    vision: true,
                    ..Default::default()
                }],
                ..Default::default()
            })
            .collect();
        assert_eq!(cfg.selected().unwrap().0.id, "first");
        cfg.model_provider = "second".into();
        cfg.vision_provider = "first".into();
        cfg.vision_model = "same".into();
        let restored: LlmConfig =
            serde_json::from_value(serde_json::to_value(&cfg).unwrap()).unwrap();
        assert_eq!(restored, cfg);
        assert_eq!(restored.selected().unwrap().0.id, "second");
        assert_eq!(restored.vision_selected().unwrap().0.id, "first");
        cfg.providers.remove(1);
        assert!(cfg.selected().is_none());
        cfg.providers[0].models[0].vision = false;
        assert!(cfg.vision_selected().is_none());
    }

    #[test]
    fn wake_defaults_keep_the_bot_quiet() {
        let wake = Wake::default();
        assert!(wake.name, "名字命中是原来的行为，默认要留着");
        assert!(!wake.topic, "话题命中默认关，不然升级就会变吵");
        assert_eq!(wake.permille, 0);
        assert!(!wake.expands());
        assert!(!wake.keywords.is_empty());
    }

    #[test]
    fn wake_limits_are_enforced() {
        let mut cfg = NotifyConfig::default();
        cfg.llm.wake.permille = MAX_WAKE_PERMILLE + 1;
        assert!(validate(&cfg).is_err());
        cfg.llm.wake.permille = MAX_WAKE_PERMILLE;
        assert!(validate(&cfg).is_ok(), "上限本身要允许");
        cfg.llm.wake.keywords = vec!["直播".to_string(); MAX_WAKE_KEYWORDS + 1];
        assert!(validate(&cfg).is_err());
        cfg.llm.wake.keywords = vec!["  ".to_string()];
        assert!(validate(&cfg).is_err(), "空行不收");
        cfg.llm.wake.keywords = vec!["直".repeat(WAKE_KEYWORD_MAX_CHARS + 1)];
        assert!(validate(&cfg).is_err());
    }

    #[test]
    fn the_panel_spelling_of_duckduckgo_is_accepted() {
        // The panel sends `duckduckgo`; the derived snake_case name would be
        // `duck_duck_go`. Both must load, and the compact one is what we write
        // back, or the panel would show a value it does not offer.
        let compact: SearchKind = serde_json::from_str("\"duckduckgo\"").unwrap();
        assert_eq!(compact, SearchKind::DuckDuckGo);
        let derived: SearchKind = serde_json::from_str("\"duck_duck_go\"").unwrap();
        assert_eq!(derived, SearchKind::DuckDuckGo);
        assert_eq!(serde_json::to_string(&compact).unwrap(), "\"duckduckgo\"");
    }

    #[test]
    fn an_old_single_backend_search_migrates_to_one_provider_row() {
        let legacy: LlmSearch = serde_json::from_str(
            r#"{"enabled":true,"backend":"tavily","endpoint":"https://api.tavily.com/search","max_uses":2}"#,
        )
        .unwrap();
        assert!(legacy.enabled);
        assert_eq!(legacy.mode, SearchMode::Priority);
        assert_eq!(legacy.active_id, "s1");
        assert_eq!(legacy.providers.len(), 1);
        assert_eq!(legacy.providers[0].id, "s1");
        assert_eq!(legacy.providers[0].kind, SearchKind::Tavily);
        assert_eq!(
            legacy.providers[0].base_url,
            "https://api.tavily.com/search"
        );
        assert!(legacy.providers[0].enabled);
        let off: LlmSearch =
            serde_json::from_str(r#"{"enabled":true,"backend":"off","endpoint":"","max_uses":1}"#)
                .unwrap();
        assert!(!off.enabled);
        assert_eq!(off.mode, SearchMode::Priority);
        assert!(off.providers.is_empty());
        assert_eq!(off.active_id, "");
        // New shape with an empty providers list is not re-migrated.
        let empty: LlmSearch =
            serde_json::from_str(r#"{"enabled":false,"active_id":"","max_uses":0,"providers":[]}"#)
                .unwrap();
        assert!(empty.providers.is_empty());
        assert!(!empty.enabled);
        assert_eq!(empty.mode, SearchMode::Priority);
    }

    #[test]
    fn search_mode_defaults_in_old_shapes_and_round_trips_in_every_shape() {
        for shape in [
            serde_json::json!({}),
            serde_json::json!({"providers": []}),
            serde_json::json!({"backend": "bing"}),
            serde_json::json!({"backend": "off"}),
        ] {
            let old: LlmSearch = serde_json::from_value(shape.clone()).unwrap();
            assert_eq!(old.mode, SearchMode::Priority);
            assert_eq!(old.uses(), 2);
            for mode in ["priority", "aggregate"] {
                let mut explicit = shape.clone();
                explicit["mode"] = serde_json::json!(mode);
                let parsed: LlmSearch = serde_json::from_value(explicit).unwrap();
                let saved = serde_json::to_value(&parsed).unwrap();
                assert_eq!(saved["mode"], mode);
                assert_eq!(serde_json::from_value::<LlmSearch>(saved).unwrap(), parsed);
            }
            let mut invalid = shape;
            invalid["mode"] = serde_json::json!("all_sources");
            assert!(serde_json::from_value::<LlmSearch>(invalid).is_err());
        }
    }

    #[test]
    fn llm_base_urls_are_https_or_loopback_and_never_carry_userinfo() {
        for good in [
            "https://api.deepseek.com",
            "https://relay.example.com/v1",
            "https://relay.example.com/v1/chat/completions",
            "http://127.0.0.1:8080",
            "http://localhost:9/v1",
        ] {
            assert!(llm_base_url_allowed(good), "{good}");
        }
        for bad in [
            "http://relay.example.com/v1",
            "https://user:pass@relay.example.com",
            "https://user@relay.example.com",
            "https://relay.example.com/v1?key=sk-1",
            "ftp://relay.example.com",
            "relay.example.com/v1",
            "",
        ] {
            assert!(!llm_base_url_allowed(bad), "{bad}");
        }
    }

    fn provider(id: &str, max_tokens: u32) -> Provider {
        Provider {
            id: "p1".into(),
            name: "提供商".into(),
            models: vec![LlmModel {
                id: id.into(),
                max_tokens,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn numbered(index: usize, max_tokens: u32) -> Provider {
        Provider {
            id: format!("p{}", index + 1),
            ..provider(&format!("m{index}"), max_tokens)
        }
    }

    #[test]
    fn legacy_memory_writers_are_ignored_while_real_knobs_survive() {
        let llm: LlmConfig = serde_json::from_value(serde_json::json!({"memory": {
            "room_lines": 20, "short_turns": 8,
            "window_summary": {"enabled": true, "summary_provider_id": "old", "timeout_secs": 15},
            "extract": {"enabled": true, "every_k": 10, "max_facts": 3}
        }}))
        .unwrap();
        assert_eq!(llm.memory.room_lines, 20);
        assert_eq!(llm.memory.short_turns, 8);
        let saved = serde_json::to_value(&llm).unwrap();
        assert!(saved["memory"].get("window_summary").is_none());
        assert!(saved["memory"].get("extract").is_none());
        assert_eq!(saved["memory"]["room_lines"], 20);
    }

    #[test]
    fn the_transcript_budget_is_bounded_and_old_configs_get_the_default() {
        let old: LlmMemory = serde_json::from_value(serde_json::json!({"short_turns": 6})).unwrap();
        assert_eq!((old.room_lines, old.room_chars), (16, 2400));
        let wild = LlmMemory {
            room_lines: 500,
            room_chars: 10,
            ..LlmMemory::default()
        };
        let clamped = wild.sanitized();
        assert_eq!((clamped.room_lines, clamped.room_chars), (40, 800));
        let mut llm = LlmConfig::default();
        llm.memory.room_lines = 5;
        assert!(validate_llm(&llm).is_err());
    }

    #[test]
    fn legacy_talk_reads_preserve_preference_and_serialize_only_numbers() {
        use serde_json::json;
        let old: LlmConfig = serde_json::from_value(json!({"enabled": true})).unwrap();
        assert_eq!(old.talk.value(), 50);
        assert_eq!(old.reply_tasks_per_hour, None);
        for (raw, expected) in [
            (json!("quiet"), 25),
            (json!("normal"), 50),
            (json!("chatty"), 100),
            (json!("loud"), 50),
            (json!(null), 50),
            (json!(0), 0),
            (json!(37), 37),
            (json!(100), 100),
        ] {
            let config: LlmConfig = serde_json::from_value(json!({"talk":raw})).unwrap();
            assert_eq!(config.talk.value(), expected);
            assert_eq!(serde_json::to_value(config).unwrap()["talk"], expected);
        }
        for raw in [
            json!(-1),
            json!(101),
            json!(0.5),
            json!(true),
            json!([]),
            json!({}),
        ] {
            assert!(serde_json::from_value::<LlmConfig>(json!({"talk":raw})).is_err());
        }
    }

    #[test]
    fn optional_task_limit_and_judge_limit_have_distinct_disable_semantics() {
        use serde_json::json;
        let mut llm = LlmConfig::default();
        llm.decide.per_hour = 0;
        let mut legacy = serde_json::to_value(&llm).unwrap();
        legacy["decide"]
            .as_object_mut()
            .unwrap()
            .remove("hourly_limit_enabled");
        let mut decoded: LlmConfig = serde_json::from_value(legacy).unwrap();
        assert!(decoded.decide.hourly_limit_enabled);
        assert_eq!(decoded.decide.hourly(), 60);
        decoded.decide.hourly_limit_enabled = false;
        assert_eq!(decoded.decide.hourly(), 60);
        assert_eq!(
            serde_json::to_value(&decoded).unwrap()["reply_tasks_per_hour"],
            json!(null)
        );
        for limit in [Some(1), Some(600), None] {
            decoded.reply_tasks_per_hour = limit;
            assert!(validate_llm(&decoded).is_ok());
        }
        for limit in [0, 601] {
            decoded.reply_tasks_per_hour = Some(limit);
            assert!(validate_llm(&decoded).is_err());
        }
    }

    #[test]
    fn sanitize_prefer_packs_trims_dedupes_preserves_order() {
        let raw = vec![
            "  vspo ".into(),
            "".into(),
            "other".into(),
            "vspo".into(),
            "  ".into(),
            "third".into(),
        ];
        assert_eq!(
            sanitize_prefer_packs(&raw),
            vec!["vspo".to_string(), "other".to_string(), "third".to_string()]
        );
        assert!(sanitize_prefer_packs(&[]).is_empty());
        let mut cfg = LlmConfig::default();
        assert!(cfg.prefer_packs().is_empty());
        assert!(cfg.caption_prefer_packs().is_empty());
        assert!(cfg.prefer_docs().is_empty());
        assert!(cfg.caption_prefer_docs().is_empty());
        cfg.knowledge_prefer_packs = raw.clone();
        assert_eq!(cfg.prefer_packs(), vec!["vspo", "other", "third"]);
        cfg.caption_prefer_packs = raw.clone();
        assert_eq!(cfg.caption_prefer_packs(), vec!["vspo", "other", "third"]);
        cfg.knowledge_prefer_docs = raw.clone();
        assert_eq!(cfg.prefer_docs(), vec!["vspo", "other", "third"]);
        cfg.caption_prefer_docs = raw;
        assert_eq!(cfg.caption_prefer_docs(), vec!["vspo", "other", "third"]);
        // Lists stay independent: clearing 接话 packs does not clear caption/docs.
        cfg.knowledge_prefer_packs.clear();
        assert!(cfg.prefer_packs().is_empty());
        assert_eq!(cfg.caption_prefer_packs(), vec!["vspo", "other", "third"]);
        assert_eq!(cfg.prefer_docs(), vec!["vspo", "other", "third"]);
        assert_eq!(cfg.caption_prefer_docs(), vec!["vspo", "other", "third"]);
    }

    #[test]
    fn tools_kb_search_default_off_and_uses_sanitize() {
        let llm = LlmConfig::default();
        assert!(!llm.tools.kb_search_enabled);
        assert_eq!(llm.tools.kb_max_uses, 0);
        assert_eq!(llm.tools.kb_uses(), DEFAULT_KB_USES);
        assert!(llm.tools.meme_glossary_enabled);
        assert!(!llm.tools.meme_lookup_enabled);
        let capped = LlmTools {
            kb_search_enabled: true,
            kb_max_uses: 9,
            ..LlmTools::default()
        };
        assert_eq!(capped.kb_uses(), MAX_KB_USES);
        let zero = LlmTools {
            kb_search_enabled: false,
            kb_max_uses: 0,
            ..LlmTools::default()
        };
        assert_eq!(zero.kb_uses(), DEFAULT_KB_USES);
        // Missing tool fields get their defaults; an explicit glossary false survives.
        let parsed: LlmConfig = serde_json::from_str(r#"{"enabled":true}"#).unwrap();
        assert!(!parsed.tools.kb_search_enabled);
        assert_eq!(parsed.tools.kb_max_uses, 0);
        assert!(parsed.tools.meme_glossary_enabled);
        assert!(!parsed.tools.meme_lookup_enabled);
        let old: LlmTools = serde_json::from_str(r#"{"meme_glossary_enabled":false}"#).unwrap();
        assert!(!old.meme_glossary_enabled);
    }

    #[test]
    fn llm_config_defaults_to_off_and_a_stale_selection_falls_back() {
        assert!(!LlmConfig::default().enabled, "助手默认关");
        assert!(LlmConfig::default().selected().is_none());
        assert_eq!(
            LlmConfig::default().comment_grace_secs,
            30,
            "通知默认等评论 30 秒"
        );
        let slow = LlmConfig {
            comment_grace_secs: 9_000,
            ..Default::default()
        };
        assert_eq!(slow.caption_grace(), 120, "面板的秒数只信到两分钟");

        let mut llm = LlmConfig {
            model: "gone".into(),
            providers: vec![numbered(0, 4096), numbered(1, 8192)],
            ..Default::default()
        };
        let (_, model) = llm.selected().expect("第一条被当成回落");
        assert_eq!(model.id, "m0");

        llm.model = "m1".into();
        let (_, model) = llm.selected().unwrap();
        assert_eq!(model.id, "m1");

        let cfg = NotifyConfig {
            llm,
            ..Default::default()
        };
        assert!(validate(&cfg).is_ok());
    }

    #[test]
    fn llm_validation_bounds_providers_models_and_pins() {
        let too_many = LlmConfig {
            providers: (0..9).map(|index| numbered(index, 4096)).collect(),
            ..Default::default()
        };
        assert!(validate_llm(&too_many).is_err());

        let mut cfg = NotifyConfig::default();
        cfg.llm.providers = vec![Provider {
            models: (0..9)
                .map(|i| LlmModel {
                    id: format!("m{i}"),
                    max_tokens: 4096,
                    ..Default::default()
                })
                .collect(),
            ..provider("m0", 4096)
        }];
        assert!(validate(&cfg).is_err(), "每个提供商最多八个模型");

        cfg.llm.providers = vec![provider("m", 0)];
        assert!(validate(&cfg).is_err(), "输出上限必须有值");

        cfg.llm.providers = vec![provider("m", 4096)];
        cfg.llm.pins = vec!["规则".into()];
        assert!(validate(&cfg).is_ok());
        cfg.llm.pins = (0..9).map(|i| format!("规则{i}")).collect();
        assert!(validate(&cfg).is_err(), "置顶最多八条");
        cfg.llm.pins = vec!["  ".into()];
        assert!(validate(&cfg).is_err(), "空置顶没有意义");
    }

    #[test]
    fn thinking_format_auto_resolves_to_the_endpoint_dialect() {
        use Protocol::*;
        let cases = [
            (
                ChatCompletions,
                "https://api.deepseek.com",
                ThinkingFormat::Deepseek,
            ),
            (
                ChatCompletions,
                "https://relay.example.com/v1",
                ThinkingFormat::Openai,
            ),
            (
                Responses,
                "https://api.deepseek.com",
                ThinkingFormat::Deepseek,
            ),
            (
                AnthropicMessages,
                "https://api.deepseek.com/anthropic",
                ThinkingFormat::Anthropic,
            ),
            (
                AnthropicMessages,
                "https://relay.example.com",
                ThinkingFormat::Anthropic,
            ),
        ];
        for (protocol, base, expected) in cases {
            assert_eq!(
                ThinkingFormat::Auto.resolved(protocol, base),
                expected,
                "{base}"
            );
        }
        assert_eq!(
            ThinkingFormat::Openai.resolved(ChatCompletions, "https://api.deepseek.com"),
            ThinkingFormat::Openai,
            "显式选择不被 host 覆盖"
        );
    }

    #[test]
    fn qq_config_debug_hides_the_appid_and_proxy_userinfo() {
        let cfg = QqNotifyConfig {
            app_id: "synthetic-appid-6f02".into(),
            proxy: Some("http://synthetic-qq-user:synthetic-qq-pass@proxy.example:3128".into()),
            ..Default::default()
        };
        let notify = NotifyConfig {
            qq: cfg.clone(),
            ..Default::default()
        };
        for text in [
            format!("{cfg:?}"),
            format!("{cfg:#?}"),
            format!("{notify:?}"),
        ] {
            assert!(!text.contains("synthetic-appid-6f02"), "{text}");
            assert!(text.contains("app_id_set: true"), "{text}");
            assert!(!text.contains("synthetic-qq-user"), "{text}");
            assert!(!text.contains("synthetic-qq-pass"), "{text}");
            assert!(text.contains("[redacted]@proxy.example:3128"), "{text}");
        }
    }

    #[test]
    fn defaults_load_from_an_empty_record_and_validate() {
        let cfg: NotifyConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(cfg, NotifyConfig::default());
        assert!(!cfg.enabled);
        assert_eq!(cfg.confirm_secs, 60);
        assert_eq!(cfg.recovery_hold_secs, 30);
        assert_eq!(cfg.cooldown_secs, 1800);
        assert!(cfg.qq.keep_online);
        assert_eq!(cfg.qq.api_base(), "https://api.sgroup.qq.com");
        assert_eq!(cfg.qq.token_url(), QQ_DEFAULT_TOKEN_URL);
        validate(&cfg).unwrap();
    }

    #[test]
    fn rejects_out_of_range_and_bad_hosts() {
        let mut cfg = NotifyConfig {
            confirm_secs: 601,
            ..Default::default()
        };
        assert!(validate(&cfg).is_err());
        cfg.confirm_secs = 60;
        cfg.qq.api_base = "http://api.example".to_string();
        assert!(validate(&cfg).is_err());
        cfg.qq.api_base = "https://api.bot.qq.com".to_string();
        cfg.qq.app_id = "12ab".to_string();
        assert!(validate(&cfg).is_err());
        cfg.qq.app_id = "1234567890".to_string();
        validate(&cfg).unwrap();
        validate_openid("SAMPLE0OPENID0VALUE0ABCDEF012345").unwrap();
        assert!(validate_openid("").is_err());
        assert!(validate_openid("bad id!").is_err());
        assert!(validate_openid(&"A".repeat(129)).is_err());
        cfg.events.insert("cluster.nope".to_string(), true);
        assert!(validate(&cfg).is_err());
    }

    #[test]
    fn endpoints_are_parsed_not_prefix_matched() {
        assert!(endpoint_allowed(
            "https://bots.qq.com/app/getAppAccessToken"
        ));
        assert!(endpoint_allowed("http://127.0.0.1:8080/x"));
        // Both QQ hosts in use, plus the default API host.
        assert!(endpoint_allowed("https://api.bot.qq.com/x"));
        assert!(endpoint_allowed("https://api.sgroup.qq.com"));
        // M4: a foreign https host never receives the AppSecret.
        assert!(!endpoint_allowed(
            "https://evil.example/app/getAppAccessToken"
        ));
        assert!(!endpoint_allowed("https://qq.com.evil.example/x"));
        assert!(!endpoint_allowed("https://evilqq.com/x"));
        // Userinfo trick: the real host is evil.example, and in clear text.
        assert!(!endpoint_allowed("http://127.0.0.1:1@evil.example/x"));
        assert!(!endpoint_allowed("https://user:pw@bots.qq.com/x"));
        assert!(!endpoint_allowed("http://127.0.0.1.evil.example/x"));
        assert!(!endpoint_allowed("http://evil.example/x"));
        assert!(!endpoint_allowed("ftp://bots.qq.com/x"));
        let mut cfg = NotifyConfig::default();
        cfg.qq.token_url = "http://127.0.0.1:1@evil.example/x".into();
        assert!(validate(&cfg).is_err());
    }

    #[test]
    fn watch_list_is_validated() {
        let mut cfg = NotifyConfig::default();
        assert!(cfg.commands_enabled);
        assert!(!cfg.watch.enabled);
        cfg.watch.channels.push(WatchChannel::Manual {
            name: "主频道".into(),
            platforms: WatchPlatforms {
                youtube: Some("UCabc_123-x".into()),
                twitch: Some("SomeLogin".into()),
                ..Default::default()
            },
        });
        validate(&cfg).unwrap();
        assert_eq!(cfg.watch.channels[0].ident(), "manual:主频道");
        let mut dup = cfg.clone();
        dup.watch.channels.push(WatchChannel::Manual {
            name: "x".into(),
            platforms: WatchPlatforms {
                twitch: Some("somelogin".into()),
                ..Default::default()
            },
        });
        assert!(validate(&dup).is_err());
        let mut bad = cfg.clone();
        bad.watch.channels[0] = WatchChannel::Manual {
            name: String::new(),
            platforms: WatchPlatforms::default(),
        };
        assert!(validate(&bad).is_err());
        let mut bad = cfg.clone();
        bad.watch.channels[0] = WatchChannel::Manual {
            name: "x".into(),
            platforms: WatchPlatforms {
                youtube: Some("https://youtube.com/x".into()),
                ..Default::default()
            },
        };
        assert!(validate(&bad).is_err());
    }

    #[test]
    fn an_old_catalog_list_is_still_read_as_providers() {
        // Before provider cards there was a `catalogs` array whose entries had
        // `display_name` and no id. An upgraded install must keep its models.
        let old = serde_json::json!({
            "catalogs": [{
                "display_name": "中转",
                "models": [{ "id": "m-1", "max_tokens": 512 }]
            }]
        });
        let llm: LlmConfig = serde_json::from_value(old).expect("旧设置要能读进来");
        assert_eq!(llm.providers.len(), 1);
        assert_eq!(llm.providers[0].name, "中转");
        assert_eq!(llm.providers[0].id, "", "旧条目没有 id，等第一次保存再发号");
        assert_eq!(llm.providers[0].models[0].id, "m-1");
    }
}
