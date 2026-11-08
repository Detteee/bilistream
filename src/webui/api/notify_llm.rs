//! `/api/notify/llm/*`: the assistant's providers, persona cards and memory.
//!
//! A provider is one card in the panel — an official endpoint or a relay — and
//! it lives in two records: the non-secret half (`name`, protocol, models) in
//! `notify-config`, the address and key in the sealed `notify-secrets`. Both
//! halves are written in one Store transaction, so a card is never half-saved.
//! The `id` is what pairs them; that is why deleting a row cannot hand its key
//! to the row that moves up.
//!
//! Responses carry `api_key_set`, never a key. `base_url` is echoed because the
//! panel has to show what it is about to edit, and a URL with a userinfo, query
//! or fragment is refused on the way in, so echoing it cannot leak a token.
//!
//! The delete route is here rather than in `llm::memory` because the panel is
//! its only caller: the module that owns the merge rules exposes
//! [`crate::notify::llm::memory::delete_episodes`], and this layer owns the
//! HTTP shape.
//!
//! The persona cards are a whole-record replace with a revision check, for the
//! same reason the provider list is: the panel edits a list, and merging two
//! lists element-by-element has no obviously right answer when one tab deletes
//! what the other renames.

use super::{forbidden_origin, io_status, mutation_allowed, reply};
use crate::notify::{
    config::{
        llm_base_url_allowed, Auth, Effort, EffortKind, LlmConfig, LlmDecide, LlmModel, LlmSearch,
        Protocol, SearchKind, SearchMode, ThinkingFormat, LLM_MAX_PROVIDERS,
        LLM_MAX_SEARCH_PROVIDERS,
    },
    llm::memory,
    stickers,
    store::{self, LlmProvider},
    Refusal,
};
use crate::webui::api::notify_resources::{ResourcePermit, ResourceReadPermit};
use crate::webui::api::notify_shared::Mutation;
use crate::webui::listen::{AuthGeneration, AuthState};
use axum::{
    extract::{Path, Query},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use zeroize::Zeroize;

/// One manifest row as the panel sees it: `sha256` stays server-side, the
/// opaque `file` handle is all the panel needs to fetch or delete it.
fn sticker_json(item: &stickers::Item) -> Value {
    crate::webui::api::notify_stickers::item_json(item)
}

/// The gallery as the panel sees it: one row per file, newest last.
pub(crate) fn stickers_view(store: &crate::storage::Store) -> Value {
    crate::webui::api::notify_stickers::view(store)
}

/// Query string 里的标签：`,`、`，`、`、` 和空白都算分隔符。校验与去重交给
/// `stickers::add_with_tags`，这里只把用户输入拆成候选。
pub(crate) fn parse_sticker_tags(raw: &str) -> Vec<String> {
    raw.split(|ch: char| ch == ',' || ch == '，' || ch == '、' || ch.is_whitespace())
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .map(str::to_string)
        .collect()
}

/// The live group-assistant state the panel shows: which groups are muted,
/// how much each one talked/answered, and the last twenty decisions.
///
/// Openids never leave this function: the book is keyed by them, the panel is
/// not. Unknown openids are groups that have not been in the roster since the
/// worker started, so they are simply omitted.
pub(crate) fn participation_view(
    book: Option<Arc<Mutex<crate::notify::conversation::participation::ParticipationBook>>>,
    groups: &[(String, u32, String)],
    now: u64,
) -> Value {
    let Some(book) = book else {
        return json!({"available": false, "now": now, "groups": [], "decisions": []});
    };
    let by_openid: HashMap<&str, (u32, &str)> = groups
        .iter()
        .map(|(openid, local_id, label)| (openid.as_str(), (*local_id, label.as_str())))
        .collect();
    let view = book
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .snapshot(now);
    let mut groups_out = Vec::new();
    for group in &view.groups {
        let Some((local_id, label)) = by_openid.get(group.group.as_str()).copied() else {
            continue;
        };
        let m = group.metrics;
        groups_out.push(json!({
            "local_id": local_id,
            "label": label,
            "muted_until": group.mute_until,
            "post_bot_next": group.post_bot_next,
            "post_bot_armed_at": group.post_bot_armed_at,
            "inflight_followup": group.inflight_followup,
            "inflight_captured_at": group.inflight_captured_at,
            "messages": m.messages,
            "replies": m.replies,
            "continues": m.continues,
            "judged": m.judged,
            "judged_passed": m.judged_passed,
            "memory_status": {
                "at": group.memory_status.at,
                "outcome": group.memory_status.outcome,
                "episodes": group.memory_status.counts.episodes,
                "members": group.memory_status.counts.members,
                "pending": group.memory_status.pending,
            },
            "replies_per_100": if m.messages == 0 { 0.0 } else { m.replies as f64 * 100.0 / m.messages as f64 },
            "continue_share": if m.replies == 0 { 0.0 } else { m.continues as f64 / m.replies as f64 },
            "judge_pass_rate": if m.judged == 0 { 0.0 } else { m.judged_passed as f64 / m.judged as f64 },
        }));
    }
    groups_out.sort_by_key(|row| row["local_id"].as_u64().unwrap_or(u64::MAX));
    let decisions = view
        .decisions
        .iter()
        .filter_map(|row| {
            let (local_id, label) = by_openid.get(row.group.as_str()).copied()?;
            Some(json!({
                "local_id": local_id,
                "label": label,
                "at": row.at,
                "trigger": row.trigger.map(|trigger| trigger.label()),
                "judged": row.judged,
                "probability": row.probability,
                "sampled_permille": row.sampled_permille,
                "purpose": row.purpose.map(|purpose| purpose.id()),
                "willingness": row.willingness,
                "density_suppressed": row.density_suppressed,
                "next_at": row.next_at,
                "intent": row.intent,
                "outcome": row.outcome.label(),
                "outcome_label": row.label(),
                "reason": row.reason_id(),
                "reason_zh": match row.outcome {
                    crate::notify::conversation::participation::DecisionOutcome::Pending => None,
                    _ => Some(row.label()),
                },
                "layer": row.layer_id(),
                "post_bot_next": row.post_bot_next,
                "inflight_followup": row.inflight_followup,
                "trace_id": row.process.as_ref().map(|p| p.trace_id.clone()),
                "revision": row.process.as_ref().map(|p| p.revision),
                "stage": row.process.as_ref().map(|p| p.stage.id()),
                "activity": row.process.as_ref().map(|p| p.activity.id()),
                "path": row.process.as_ref().map(|p| {
                    p.path
                        .iter()
                        .map(|step| json!({
                            "stage": step.stage.id(),
                            "status": step.status.id(),
                        }))
                        .collect::<Vec<_>>()
                }),
                "stage_started_at": row.process.as_ref().map(|p| p.stage_started_at),
                "updated_at": row.process.as_ref().map(|p| p.updated_at),
                "finished_at": row.process.as_ref().and_then(|p| p.finished_at),
            }))
        })
        .collect::<Vec<_>>();
    let reasons = crate::notify::conversation::pipeline::reason_catalog()
        .iter()
        .map(|r| {
            json!({
                "reason": r.id(),
                "reason_zh": r.zh(),
                "layer": r.layer().id(),
            })
        })
        .collect::<Vec<_>>();
    json!({
        "available": true,
        "now": now,
        "groups": groups_out,
        "decisions": decisions,
        "reasons": reasons,
        "context": context_view(groups),
    })
}

/// What the last few replies per group were given: section names, sizes and
/// counts. Only groups in the roster; never text.
fn context_view(groups: &[(String, u32, String)]) -> Vec<Value> {
    let labels: HashMap<u32, &str> = groups
        .iter()
        .map(|(_, local_id, label)| (*local_id, label.as_str()))
        .collect();
    crate::notify::llm::context::recent()
        .into_iter()
        .filter_map(|(local_id, manifests)| {
            let label = labels.get(&local_id)?;
            let replies = manifests
                .iter()
                .map(|manifest| {
                    json!({
                        "at": manifest.at,
                        "trigger": manifest.trigger,
                        "total": manifest.total,
                        "sections": manifest
                            .sections
                            .iter()
                            .map(|section| json!({
                                "key": section.key,
                                "label": crate::notify::llm::context::section_label(section.key),
                                "chars": section.chars,
                                "items": section.items,
                            }))
                            .collect::<Vec<_>>(),
                    })
                })
                .collect::<Vec<_>>();
            Some(json!({ "local_id": local_id, "label": label, "replies": replies }))
        })
        .collect()
}

/// `PUT /api/notify/llm/unmute` with `{ "local_id": N }`: drop an early mute.
#[derive(Deserialize)]
pub(crate) struct UnmuteBody {
    local_id: u32,
}

pub(crate) async fn unmute_llm_group(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<UnmuteBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => return super::store_error_reply(error),
    };
    let settings = match crate::notify::store::load_settings(&store) {
        Ok(settings) => settings,
        Err(error) => return super::store_error_reply(error),
    };
    let Some(entry) = settings
        .groups
        .groups
        .iter()
        .find(|entry| entry.local_id == body.local_id)
    else {
        return reply(StatusCode::NOT_FOUND, None, "没有这个群");
    };
    let Some(book) = crate::app_state::AppState::current().notify_book() else {
        return reply(StatusCode::NOT_FOUND, None, "群助手还没有启动");
    };
    book.lock()
        .unwrap_or_else(|error| error.into_inner())
        .unmute(&entry.openid);
    reply(StatusCode::OK, Some(json!({"unmuted": body.local_id})), "")
}

/// One uploaded file.
#[derive(Deserialize)]
pub(crate) struct StickerQuery {
    #[serde(default)]
    name: String,
    /// 逗号 / 顿号 / 空白分隔，可省略。
    #[serde(default)]
    tags: String,
    pack_id: Option<String>,
    category: Option<String>,
}

/// `POST /api/notify/llm/stickers?name=xx&tags=a,b` with the raw image as the
/// body.
///
/// No multipart: one file per request keeps the parser (and its limits) out of
/// the picture. The format is sniffed from the bytes, not trusted from the
/// `Content-Type`, and the manifest write is the same one-line transaction the
/// gallery module owns.
pub(crate) async fn upload_llm_sticker(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Query(query): Query<StickerQuery>,
    permit: ResourcePermit,
    body: axum::body::Bytes,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => return super::store_error_reply(error),
    };
    crate::notify::media::run_admitted(move || {
        let _permit = permit;
        if !mutation_allowed(&auth, &headers, generation) {
            return forbidden_origin();
        }
        let tags = parse_sticker_tags(&query.tags);
        let result = match (query.pack_id, query.category) {
            (Some(pack), Some(category)) => {
                stickers::add_to(&store, &pack, &category, &query.name, &tags, &body)
            }
            (None, None) => stickers::add_with_tags(&store, &query.name, &tags, &body),
            _ => Err(stickers::Error::Invalid("同时选择表情包和分类".into())),
        };
        match result {
            Ok(item) => reply(
                StatusCode::OK,
                Some(json!({"sticker": sticker_json(&item)})),
                "",
            ),
            Err(error) => crate::webui::api::notify_stickers::error_reply(error),
        }
    })
    .await
    .unwrap_or_else(|| reply(StatusCode::INTERNAL_SERVER_ERROR, None, "表情包保存未完成"))
}

/// One manual tag edit.
#[derive(Deserialize)]
pub(crate) struct StickerTagsUpdate {
    id: Option<String>,
    #[serde(default)]
    file: String,
    #[serde(default)]
    tags: Vec<String>,
}

/// `PUT /api/notify/llm/stickers/tags` body `{"file": "...", "tags": [...]}`.
/// An unknown `file` is the same 404 the preview gives; an empty tag list
/// clears the tags.
pub(crate) async fn update_llm_sticker_tags(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(update): Json<StickerTagsUpdate>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => return super::store_error_reply(error),
    };
    let result = tokio::task::spawn_blocking(move || match update.id {
        Some(id) => stickers::set_item_tags(&store, &id, &update.tags),
        None => stickers::set_tags(&store, &update.file, &update.tags),
    })
    .await
    .unwrap_or_else(|_| {
        Err(stickers::Error::Io(std::io::Error::other(
            "表情包操作未完成",
        )))
    });
    match result {
        Ok(Some(item)) => reply(
            StatusCode::OK,
            Some(json!({ "sticker": sticker_json(&item) })),
            "",
        ),
        Ok(None) => reply(StatusCode::NOT_FOUND, None, "没有这张表情包"),
        Err(error) => crate::webui::api::notify_stickers::error_reply(error),
    }
}

/// `GET /api/notify/llm/stickers/{file}`: the preview. `{file}` must be a hash
/// name from the manifest, so a traversal attempt is just a 404.
pub(crate) async fn get_llm_sticker(Path(file): Path<String>, _headers: HeaderMap) -> Response {
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => return super::store_error_reply(error),
    };
    let Some((bytes, media_type)) =
        tokio::task::spawn_blocking(move || stickers::read(&store, &file))
            .await
            .ok()
            .flatten()
    else {
        return reply(StatusCode::NOT_FOUND, None, "没有这张表情包");
    };
    (
        StatusCode::OK,
        [
            (axum::http::header::CONTENT_TYPE, media_type),
            (
                axum::http::header::CACHE_CONTROL,
                "private, max-age=31536000, immutable",
            ),
        ],
        bytes,
    )
        .into_response()
}

/// `DELETE /api/notify/llm/stickers/{file}`.
pub(crate) async fn delete_llm_sticker(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Path(file): Path<String>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => return super::store_error_reply(error),
    };
    let deleted = file.clone();
    let result = tokio::task::spawn_blocking(move || stickers::remove(&store, &file))
        .await
        .unwrap_or_else(|_| {
            Err(stickers::Error::Io(std::io::Error::other(
                "表情包操作未完成",
            )))
        });
    match result {
        Ok(true) => reply(StatusCode::OK, Some(json!({ "deleted": deleted })), ""),
        Ok(false) => reply(StatusCode::NOT_FOUND, None, "没有这张表情包"),
        Err(error) => crate::webui::api::notify_stickers::error_reply(error),
    }
}

/// One provider as the panel submits it.
///
/// `id` is empty for a card the panel just created; the store hands those out
/// so an id is never reused and a key is never inherited by a new row.
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProviderUpdate {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    /// Empty keeps the address already stored under this `id`.
    #[serde(default)]
    base_url: String,
    /// Three states, and the difference matters: omitted keeps the stored key
    /// (so editing a URL never means re-typing the secret), an empty string
    /// clears it, a value replaces it.
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    protocol: Protocol,
    #[serde(default)]
    auth: Auth,
    #[serde(default)]
    thinking_format: ThinkingFormat,
    #[serde(default)]
    models: Vec<ModelUpdate>,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProvidersUpdate {
    /// The `notify-config` revision the panel read. Stale is a 409.
    #[serde(default)]
    expected_revision: Option<u64>,
    /// The `notify-secrets` revision the panel read. Stale is a 409.
    #[serde(default)]
    expected_secret_revision: Option<u64>,
    #[serde(default)]
    providers: Vec<ProviderUpdate>,
}

impl ProvidersUpdate {
    /// Drop the keys as soon as the request is done with them. Every exit path
    /// calls it, including the failures: a rejected save must not leave a key
    /// sitting in a buffer for the rest of the allocation's life.
    fn wipe(&mut self) {
        for provider in &mut self.providers {
            if let Some(key) = provider.api_key.as_mut() {
                key.zeroize();
            }
            provider.base_url.zeroize();
        }
    }
}

/// One model as the panel submits it. `efforts` is flattened — the panel never
/// sees serde's tag-inside-a-field shape.
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModelUpdate {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    vision: bool,
    #[serde(default)]
    context_window: u32,
    #[serde(default)]
    max_tokens: u32,
    #[serde(default)]
    reasoning: String,
    #[serde(default)]
    efforts: Vec<EffortUpdate>,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EffortUpdate {
    #[serde(default)]
    id: String,
    /// `off`, `level` or `budget`.
    #[serde(default)]
    kind: String,
    /// The named level, or the token budget.
    #[serde(default)]
    value: Value,
}

/// The provider list as the panel sees it: both halves joined by `id`, with
/// `api_key_set` standing in for the key itself.
pub(super) fn providers_view(cfg: &LlmConfig, secrets: &[LlmProvider]) -> Vec<Value> {
    cfg.providers
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let secret = crate::notify::llm::secret_for(entry, secrets, index);
            json!({
                "id": entry.id,
                "name": display_name(entry, secret),
                "base_url": secret.map(|secret| secret.base_url.clone()).unwrap_or_default(),
                "api_key_set": secret.is_some_and(|secret| !secret.api_key.trim().is_empty()),
                "protocol": entry.protocol,
                "auth": entry.auth,
                "thinking_format": entry.thinking_format,
                "models": entry.models.iter().map(model_view).collect::<Vec<Value>>(),
            })
        })
        .collect()
}

/// The host is the only sensible label for a card whose name is still empty.
fn display_name(entry: &crate::notify::config::Provider, secret: Option<&LlmProvider>) -> String {
    let name = entry.name.trim();
    if !name.is_empty() {
        return name.to_string();
    }
    secret
        .and_then(|secret| reqwest::Url::parse(&secret.base_url).ok())
        .and_then(|url| url.host_str().map(str::to_string))
        .unwrap_or_default()
}

fn model_view(model: &LlmModel) -> Value {
    json!({
        "id": model.id,
        "name": model.name,
        "vision": model.vision,
        "context_window": model.context_window,
        "max_tokens": model.max_tokens,
        "reasoning": model.reasoning,
        "efforts": model.efforts.iter().map(|effort| {
            let (kind, value) = match &effort.kind {
                EffortKind::Off => ("off", Value::Null),
                EffortKind::Level { value } => ("level", json!(value)),
                EffortKind::Budget { value } => ("budget", json!(value)),
            };
            json!({ "id": effort.id, "kind": kind, "value": value })
        }).collect::<Vec<Value>>(),
    })
}

/// The panel's episodic list: group, sentence, time. The record holds no
/// openid, so there is nothing here that could be redacted.
///
/// `group` is the roster's display name for that `local_id`, because a bare
/// number does not let an operator tell two groups' memories apart — which is
/// the whole point of keeping them apart. It is empty when the roster no longer
/// knows the id (a group the bot was kicked from); the row stays so the
/// operator can still delete it.
///
/// A corrupt record answers an empty list rather than failing the whole
/// settings read: the panel must still be able to fix the relay, and the
/// assistant itself treats an unreadable record the same way.
pub(super) fn long_memory_view(
    store: &crate::storage::Store,
    names: &std::collections::HashMap<u32, String>,
) -> (Value, Value, Value) {
    use crate::notify::llm::learning::{Audience, Domain, Kind, Origin, Status};
    let snapshot = match memory::panel_snapshot(store) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            tracing::debug!("LLM 助手：长期记忆读取失败：{error}");
            return (json!([]), json!([]), Value::Null);
        }
    };
    let mut episodes = snapshot
        .episodes
        .iter()
        .map(|episode| {
            json!({
                "local_id": episode.local_id,
                "id": memory::episode_id(episode),
                "group": names.get(&episode.local_id).cloned().unwrap_or_default(),
                "text": episode.text,
                "at": episode.at,
                "importance": episode.importance,
                "expires_at": episode.expires_at,
                "memory_revision":snapshot.revision,"memory_generation":snapshot.generation,
                "knowledge_receipt":snapshot.knowledge_receipt,
            })
        })
        .collect::<Vec<Value>>();
    let mut members = snapshot.members.iter().map(|member| {
        let audience=match &member.origin {
            Some(Origin::QqGroup {local_id,binding}) if *local_id==member.local_id => Some(Audience::Member {
                domain:Domain::QqGroup {local_id:*local_id,binding:binding.clone()},origin:member.origin.clone().unwrap(),key:member.key.clone()
            }),
            _=>None,
        };
        json!({
                "local_id": member.local_id,
                "group": names.get(&member.local_id).cloned().unwrap_or_default(),
                "key": member.key,
                "label": member.label,
                "display_name": member.display_name(),
                "names": member.names,
                "origin": member.origin,
                "facts": member.facts,
                "learned_ids": [],
                "selection":{"legacy":true,"legacy_origin":member.origin,"audience":audience,"include_learned":false},
                "name_editable":true,
                "at": member.at,
                "memory_revision":snapshot.revision,"memory_generation":snapshot.generation,
                "knowledge_receipt":snapshot.knowledge_receipt,
            })}).collect::<Vec<Value>>();
    for entry in snapshot
        .learned
        .iter()
        .filter(|entry| !matches!(entry.value.status, Status::Retracted | Status::Disabled))
    {
        let local_id = match &entry.value.audience {
            Audience::Community {
                domain: Domain::QqGroup { local_id, .. },
            }
            | Audience::Member {
                domain: Domain::QqGroup { local_id, .. },
                ..
            } => *local_id,
            _ => continue,
        };
        if entry.value.kind == Kind::Episode {
            episodes.push(json!({"local_id":local_id,"id":entry.id,"group":names.get(&local_id).cloned().unwrap_or_default(),
                "entry_id":entry.id,"entry_revision":entry.revision,"topic":entry.value.topic,"audience":entry.value.audience,
                "text":entry.value.text,"at":entry.updated_at,"importance":3,"expires_at":entry.value.expires_at.unwrap_or(0),
                "status":entry.value.status,"memory_revision":snapshot.revision,"memory_generation":snapshot.generation,"knowledge_receipt":snapshot.knowledge_receipt}));
        } else if let Audience::Member { key, origin, .. } = &entry.value.audience {
            let audience = json!(entry.value.audience);
            let index = members.iter().position(|member| {
                member["local_id"] == local_id
                    && member["key"] == *key
                    && member["selection"]["audience"] == audience
            });
            let index = index.unwrap_or_else(|| {
                let named=snapshot.members.iter().find(|member|member.local_id==local_id&&member.key==*key&&member.origin.as_ref()==Some(origin));
                members.push(json!({"local_id":local_id,"key":key,"group":names.get(&local_id).cloned().unwrap_or_default(),
                    "label":"","display_name":named.map(|member|member.display_name()).unwrap_or_else(||format!("成员#{key}")),"names":named.map(|member|json!(member.names)).unwrap_or(json!({})),"origin":origin,"facts":"","learned_ids":[],"name_editable":false,"at":entry.updated_at,
                    "selection":{"legacy":false,"legacy_origin":null,"audience":audience,"include_learned":false},
                    "memory_revision":snapshot.revision,"memory_generation":snapshot.generation,"knowledge_receipt":snapshot.knowledge_receipt}));
                members.len()-1
            });
            let row = &mut members[index];
            let previous = row["facts"].as_str().unwrap_or_default();
            let fact = if entry.value.status == Status::Candidate {
                format!("{}（待核对）", entry.value.text)
            } else {
                entry.value.text.clone()
            };
            if previous.is_empty() {
                row["facts"] = json!(fact);
            } else if previous != fact {
                row["facts"] = json!(format!("{previous}；{fact}"));
            }
            row["origin"] = json!(origin);
            row["at"] = json!(row["at"].as_u64().unwrap_or(0).max(entry.updated_at));
            if let Some(ids) = row["learned_ids"].as_array_mut() {
                ids.push(json!(entry.id));
            }
            row["selection"]["include_learned"] = json!(true);
        }
    }
    (
        json!(episodes),
        json!(members),
        json!({"memory_revision":snapshot.revision,"memory_generation":snapshot.generation,"knowledge_receipt":snapshot.knowledge_receipt}),
    )
}

#[cfg(test)]
pub(super) fn memory_view(
    store: &crate::storage::Store,
    names: &std::collections::HashMap<u32, String>,
) -> Value {
    long_memory_view(store, names).0
}

#[cfg(test)]
pub(super) fn member_view(
    store: &crate::storage::Store,
    names: &std::collections::HashMap<u32, String>,
) -> Value {
    long_memory_view(store, names).1
}

/// What the panel sends when it drops one profile row.
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemberQuery {
    local_id: u32,
    key: String,
    expected_revision: Option<u64>,
    expected_generation: Option<u64>,
    expected_knowledge_receipt: Option<String>,
    selection: Option<String>,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemberNameUpdate {
    local_id: u32,
    key: String,
    expected_revision: u64,
    name: String,
}

pub(crate) async fn update_llm_member_name(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(update): Json<MemberNameUpdate>,
) -> Response {
    member_name_authorized(Mutation::browser(auth, generation.map(|Extension(value)| value), headers), update).await
}

pub(crate) async fn member_name_authorized(auth: Mutation, update: MemberNameUpdate) -> Response {
    if !auth.current() {
        return forbidden_origin();
    }
    let store = Arc::clone(auth.runtime().membership.store());
    match tokio::task::spawn_blocking(move || {
        memory::set_member_name_guarded(
            &store,
            update.local_id,
            &update.key,
            update.expected_revision,
            &update.name,
            auth.guard(),
        )
    })
    .await
    {
        Ok(Ok(revision)) => reply(StatusCode::OK, Some(json!({"revision": revision})), ""),
        Ok(Err(error)) => super::store_error_reply(error),
        Err(_) => reply(StatusCode::INTERNAL_SERVER_ERROR, None, "称呼保存未完成"),
    }
}

pub(crate) async fn delete_llm_member(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Query(query): Query<MemberQuery>,
) -> Response {
    member_delete_authorized(Mutation::browser(auth, generation.map(|Extension(value)| value), headers), query).await
}

pub(crate) async fn member_delete_authorized(auth: Mutation, query: MemberQuery) -> Response {
    if !auth.current() {
        return forbidden_origin();
    }
    if query.expected_revision.is_some() != query.expected_generation.is_some() {
        return reply(StatusCode::BAD_REQUEST, None, "记忆版本参数不完整");
    }
    let selection = match query.selection.as_deref() {
        Some(raw) if raw.len() <= 4096 && query.expected_revision.is_some() => {
            match serde_json::from_str::<memory::MemberSelection>(raw) {
                Ok(selection) => selection,
                Err(_) => {
                    return reply(
                        StatusCode::BAD_REQUEST,
                        None,
                        "成员删除范围无效，请重新读取",
                    )
                }
            }
        }
        Some(_) => {
            return reply(
                StatusCode::BAD_REQUEST,
                None,
                "成员删除范围无效，请重新读取",
            )
        }
        None => memory::MemberSelection {
            legacy: true,
            legacy_origin: None,
            audience: None,
            include_learned: false,
        },
    };
    let store = Arc::clone(auth.runtime().membership.store());
    match tokio::task::spawn_blocking(move || {
        memory::delete_member_checked(
            &store,
            query.local_id,
            &query.key,
            query.expected_revision.zip(query.expected_generation),
            query.expected_knowledge_receipt,
            selection,
            auth.guard(),
        )
    })
    .await
    {
        Ok(Ok(revision)) => reply(StatusCode::OK, Some(json!({ "revision": revision })), ""),
        Ok(Err(error)) => super::store_error_reply(error),
        Err(_) => reply(StatusCode::INTERNAL_SERVER_ERROR, None, "记忆删除未完成"),
    }
}

pub(crate) async fn update_llm_providers(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(update): Json<ProvidersUpdate>,
) -> Response {
    providers_authorized(Mutation::browser(auth, generation.map(|Extension(value)| value), headers), update).await
}

pub(crate) async fn providers_authorized(auth: Mutation, mut update: ProvidersUpdate) -> Response {
    if !auth.current() {
        update.wipe();
        return forbidden_origin();
    }
    let store = auth.store();
    match apply_providers_checked(&store, &mut update, auth.guard()) {
        Ok(view) => reply(StatusCode::OK, Some(view), ""),
        Err(error) => error.into_response(),
    }
}

/// What the panel sends when it asks a provider for its model list.
#[derive(serde::Deserialize)]
pub(crate) struct ModelsProbe {
    /// A saved card: its address and key stand in for the empty fields.
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    base_url: String,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    protocol: Protocol,
    #[serde(default)]
    auth: Auth,
}

/// `POST /api/notify/llm/providers/models`: 「获取可用模型」.
///
/// The key never leaves the server: a saved card is probed with its sealed
/// key, so the panel can list models without asking for a secret it already
/// has. Typed keys win over the saved one, which is what makes this usable
/// while a new card is still being filled in.
pub(crate) async fn list_llm_provider_models(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(mut probe): Json<ModelsProbe>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => return super::store_error_reply(error),
    };
    let saved = match store::load_llm_providers(&store) {
        Ok((providers, _)) => providers,
        Err(error) => return super::store_error_reply(error),
    };
    let target = match probe_target(&mut probe, &saved) {
        Ok(target) => target,
        Err(error) => return error.into_response(),
    };
    let http = crate::notify::llm::complete::client();
    let ProbeTarget {
        base_url,
        api_key,
        protocol,
        auth,
    } = target;
    match crate::notify::llm::models::probe(&http, &base_url, protocol, auth, &api_key).await {
        Ok(models) => reply(
            StatusCode::OK,
            Some(crate::notify::llm::models::view(models)),
            "",
        ),
        Err(error) => reply(
            StatusCode::BAD_GATEWAY,
            Some(json!({ "code": error.code() })),
            match error {
                crate::notify::llm::models::ProbeError::Rejected => {
                    "这个地址拒绝了密钥，检查 Key 是否正确。".to_string()
                }
                crate::notify::llm::models::ProbeError::Unreachable => {
                    "连不上这个地址，或者它返回的不是模型列表。".to_string()
                }
            },
        ),
    }
}

/// A probe, resolved against what is already saved.
struct ProbeTarget {
    base_url: String,
    api_key: String,
    protocol: Protocol,
    auth: Auth,
}

/// Which address, key and dialect to ask. Precedence is the same as saving: a
/// field the operator typed wins, an empty field falls back to the saved card
/// named by `id`. Both empty is a refusal, not a request to some default host.
fn probe_target(
    probe: &mut ModelsProbe,
    saved: &[crate::notify::store::LlmProvider],
) -> Result<ProbeTarget, RelayError> {
    let saved_one = probe
        .id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .and_then(|id| saved.iter().find(|provider| provider.id == id));
    let base_url = match probe.base_url.trim() {
        "" => saved_one.map(|provider| provider.base_url.clone()),
        base => Some(base.to_string()),
    };
    let typed = probe
        .api_key
        .take()
        .map(|key| key.trim().to_string())
        .filter(|key| !key.is_empty());
    let api_key = typed.or_else(|| {
        saved_one
            .map(|provider| provider.api_key.to_string())
            .filter(|key| !key.is_empty())
    });
    let (Some(base_url), Some(api_key)) = (base_url, api_key) else {
        return Err(RelayError::Invalid(
            "llm.providers",
            "先填 API 地址与密钥，再获取可用模型。".to_string(),
        ));
    };
    if !llm_base_url_allowed(&base_url) {
        return Err(RelayError::Invalid(
            "llm.providers",
            "API 地址必须是 https（本机可以用 http）。".to_string(),
        ));
    }
    Ok(ProbeTarget {
        base_url,
        api_key,
        protocol: probe.protocol,
        auth: probe.auth,
    })
}

/// The handler's body, minus the HTTP envelope: everything here takes the store
/// so a test can drive it without the process-global database.
#[cfg(test)]
fn apply_providers(
    store: &crate::storage::Store,
    update: &mut ProvidersUpdate,
) -> Result<Value, RelayError> {
    apply_providers_checked(store, update, Arc::new(|| true))
}

fn apply_providers_checked(
    store: &crate::storage::Store,
    update: &mut ProvidersUpdate,
    current: crate::notify::bot_profile::MutationCheck,
) -> Result<Value, RelayError> {
    let mut cfg = load_config(store)?;
    let (secrets, _) = store::load_llm_providers(store)
        .map_err(|error| RelayError::Status(io_status(&error), error.to_string()))?;
    let (entries, next_secrets) = build_providers(&cfg.llm, &secrets, &mut update.providers)?;
    cfg.llm.providers = entries;
    // One definition of "valid config", so the panel and the worker cannot
    // disagree: the url/limit rules live in `config`, not here.
    if let Err(message) = crate::notify::config::validate(&cfg) {
        update.wipe();
        return Err(RelayError::Invalid("llm.providers", message));
    }
    // Nothing below needs the request body again, so it is scrubbed first.
    update.wipe();
    let saved = store::save_providers_checked(
        store,
        &cfg,
        update.expected_revision,
        next_secrets.clone(),
        update.expected_secret_revision,
        current,
    );
    let saved = match saved {
        Ok(saved) => saved,
        Err(error) => {
            return Err(relay_store_error(error))
        }
    };
    // Read back instead of trusting the write: "已保存" in the panel has to
    // mean the records say so, not that a call came back `Ok`.
    let snapshot = saved_settings(store, &saved)?;
    if !landed(&next_secrets, &snapshot.llm_providers)
        || snapshot.config.0.llm.providers != cfg.llm.providers
    {
        return Err(RelayError::Refused(Refusal::revision_conflict(
            saved.config.unwrap_or(0),
        )).committed());
    }
    Ok(json!({
        "revision": saved.config.unwrap_or(0),
        "secret_revision": saved.secret.unwrap_or(0),
        "providers": providers_view(&snapshot.config.0.llm, &snapshot.llm_providers),
    }))
}

/// One search provider row from the panel.
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SearchProviderUpdate {
    #[serde(default)]
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) kind: SearchKind,
    #[serde(default)]
    pub(crate) base_url: String,
    #[serde(default)]
    pub(crate) enabled: bool,
    /// Three-state: absent keeps, `""` clears, value replaces.
    #[serde(default)]
    pub(crate) api_key: Option<String>,
}

/// What the panel sends for the multi-provider search tool.
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SearchUpdate {
    #[serde(default)]
    pub(crate) expected_revision: Option<u64>,
    #[serde(default)]
    pub(crate) expected_secret_revision: Option<u64>,
    #[serde(default)]
    pub(crate) enabled: bool,
    /// Older panels omit this field; keep the saved mode in that case.
    #[serde(default)]
    pub(crate) mode: Option<SearchMode>,
    #[serde(default)]
    pub(crate) active_id: String,
    #[serde(default)]
    pub(crate) max_uses: u8,
    #[serde(default)]
    pub(crate) providers: Vec<SearchProviderUpdate>,
}

impl SearchUpdate {
    /// Drop every typed key as soon as it is no longer needed.
    pub(crate) fn wipe(&mut self) {
        for provider in &mut self.providers {
            if let Some(key) = provider.api_key.as_mut() {
                key.clear();
            }
        }
    }
}

/// The search switch as the panel sees it. Per-row `key_set`, never the key.
pub(super) fn search_view(
    cfg: &LlmSearch,
    keys: &std::collections::BTreeMap<String, zeroize::Zeroizing<String>>,
) -> Value {
    json!({
        "enabled": cfg.enabled,
        "mode": cfg.mode,
        "active_id": cfg.active_id,
        "max_uses": cfg.uses(),
        "providers": cfg.providers.iter().map(|p| json!({
            "id": p.id,
            "name": p.name,
            "kind": p.kind,
            "base_url": p.base_url,
            "enabled": p.enabled,
            "key_set": keys.get(&p.id).is_some_and(|k| !k.trim().is_empty()),
        })).collect::<Vec<_>>(),
    })
}

/// The decision model as the panel sees it. Never the key itself.
pub(super) fn decide_view(cfg: &LlmDecide, key: &str) -> Value {
    json!({
        "enabled": cfg.enabled,
        "endpoint": cfg.endpoint,
        "model": cfg.model,
        "confidence_permille": cfg.confidence().mul_add(1_000.0, 0.0).round() as u16,
        "per_hour": cfg.hourly(),
        "hourly_limit_enabled": cfg.hourly_limit_enabled,
        "style": cfg.style,
        "key_set": !key.trim().is_empty(),
    })
}

/// What the panel sends when the operator presses 「测试判定」: whatever is on
/// screen, so a typo in the address can be caught before it is saved.
#[derive(Debug, Deserialize)]
pub(crate) struct DecideProbe {
    #[serde(default)]
    pub(crate) endpoint: Option<String>,
    #[serde(default)]
    pub(crate) model: Option<String>,
    #[serde(default)]
    pub(crate) api_key: Option<String>,
    #[serde(default)]
    pub(crate) confidence_permille: Option<u16>,
    #[serde(default)]
    pub(crate) line: Option<String>,
    #[serde(default)]
    pub(crate) style: Option<crate::notify::config::DecideStyle>,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DecideUpdate {
    #[serde(default)]
    pub(crate) expected_revision: Option<u64>,
    #[serde(default)]
    pub(crate) expected_secret_revision: Option<u64>,
    #[serde(default)]
    pub(crate) enabled: bool,
    #[serde(default)]
    pub(crate) endpoint: String,
    #[serde(default)]
    pub(crate) model: String,
    #[serde(default)]
    pub(crate) confidence_permille: u16,
    #[serde(default)]
    pub(crate) per_hour: u32,
    #[serde(default = "crate::notify::config::default_hourly_limit_enabled")]
    pub(crate) hourly_limit_enabled: bool,
    #[serde(default)]
    pub(crate) api_key: Option<String>,
    /// Which wire shape the endpoint speaks; both are one POST.
    #[serde(default)]
    pub(crate) style: crate::notify::config::DecideStyle,
}

impl DecideUpdate {
    /// Drop the typed key the moment it is no longer needed.
    pub(crate) fn wipe(&mut self) {
        if let Some(key) = self.api_key.as_mut() {
            key.clear();
        }
    }
}

/// The sample the 「测试判定」 button judges: a two-turn room and one line, so a
/// verdict from it means "the address and key work and the model answers in the
/// shape we read", nothing about any real group.
const DECIDE_SAMPLE_LINE: &str = "你说句话呗";

/// `POST /api/notify/llm/decide/test`.
///
/// Ask the judge one canned question and hand the verdict back with how long it
/// took. The panel needs this because a judge that is misconfigured fails
/// silently by design — every error becomes "stay quiet" — so without a button
/// the operator cannot tell a broken endpoint from a model that simply said no.
pub(crate) async fn test_llm_decide(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(probe): Json<DecideProbe>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => return super::store_error_reply(error),
    };
    let (cfg, _) = match store::load_config(&store) {
        Ok(loaded) => loaded,
        Err(error) => return super::store_error_reply(error),
    };
    let mut saved = cfg.llm.decide.clone();
    if let Some(endpoint) = probe.endpoint.as_deref() {
        let endpoint = endpoint.trim();
        if !endpoint.is_empty() {
            saved.endpoint = endpoint.to_string();
        }
    }
    if let Some(model) = probe.model.as_deref() {
        let model = model.trim();
        if !model.is_empty() {
            saved.model = model.to_string();
        }
    }
    if let Some(confidence) = probe.confidence_permille {
        saved.confidence_permille = confidence.min(1_000);
    }
    if let Some(style) = probe.style {
        saved.style = style;
    }
    let stored_key = match store::load_llm_decide_key(&store) {
        Ok((key, _)) => key,
        Err(error) => return super::store_error_reply(error),
    };
    let typed = probe.api_key.unwrap_or_default();
    let key = if typed.trim().is_empty() {
        stored_key.as_str().to_string()
    } else {
        typed
    };
    let Some(judge) = crate::notify::llm::decide::Judge::probe(&saved, &key) else {
        return reply(
            StatusCode::BAD_REQUEST,
            Some(json!({ "code": "invalid_field", "field": "llm.decide" })),
            "还没有保存判定服务密钥，先填上再测",
        );
    };
    let now = 30;
    let ours = "小A 在播，League of Legends 排位";
    let situation = crate::notify::llm::decide::Situation {
        bilibili: false,
        rich: None,
        now,
        log: vec![
            crate::notify::llm::room::LogLine::member(
                0,
                Some("probe"),
                "今天谁在播",
                false,
                false,
                "probe-1",
            ),
            crate::notify::llm::room::LogLine::bot(30, ours, "probe-2"),
        ],
        ours: Some(ours.to_string()),
        line: probe
            .line
            .as_deref()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .unwrap_or(DECIDE_SAMPLE_LINE)
            .to_string(),
        // The sample is a first exchange: nobody spoke yet, nothing is a row.
        ours_age_secs: Some(30),
        attention: 0.5,
        fatigue: 0.2,
        unasked_streak: 1,
        recent_share: 0.5,
        sampled_p: 1.0,
        hints: crate::notify::llm::decide::Hints::default(),
        followup_arm: false,
        trigger_reason: None,
    };
    let started = std::time::Instant::now();
    let usage = crate::ai_usage::UsageContext::new(
        crate::ai_usage::Purpose::Probe,
        crate::ai_usage::Scene::Admin,
        None,
    );
    match judge.ask_metered(&situation, &usage).await {
        Ok(verdict) => reply(
            StatusCode::OK,
            Some(json!({
                "spoke": verdict.speak,
                "probability": verdict.probability,
                "intent": verdict.intent,
                "elapsed_ms": started.elapsed().as_millis() as u64,
                "line": situation.line,
                // Only a chat-shaped judge can suggest a reply, so `None` here
                // is information: the operator can see whether the endpoint
                // honours the optional `brief` object.
                "brief": verdict.brief.map(|brief| json!({
                    "reference": brief.reference,
                    "style": match brief.style {
                        crate::notify::llm::brief::Style::Brief => "brief",
                        crate::notify::llm::brief::Style::Normal => "normal",
                        crate::notify::llm::brief::Style::Long => "long",
                    },
                    "focus": brief.focus,
                    "avoid": brief.avoid,
                })),
            })),
            "",
        ),
        Err(error) => reply(
            StatusCode::BAD_GATEWAY,
            Some(json!({ "code": error.code() })),
            error.describe().to_string(),
        ),
    }
}

/// What 「测试搜索」 sends: the form as it stands, plus the word to look up.
///
/// The point is to separate "the backend answered and found nothing" from "we
/// never reached it" — the model reports both as 没查到, so without this button
/// a broken key and an empty result look identical from the outside.
#[derive(Debug, serde::Deserialize)]
pub(crate) struct SearchProbe {
    /// Probe this provider id; empty means active_id / first ready.
    #[serde(default)]
    pub(crate) id: Option<String>,
    #[serde(default)]
    pub(crate) kind: Option<SearchKind>,
    #[serde(default)]
    pub(crate) base_url: Option<String>,
    #[serde(default)]
    pub(crate) api_key: Option<String>,
    #[serde(default)]
    pub(crate) query: Option<String>,
}

const SEARCH_SAMPLE_QUERY: &str = "bilistream";

/// `POST /api/notify/llm/search/test`.
pub(crate) async fn test_llm_search(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(probe): Json<SearchProbe>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => return super::store_error_reply(error),
    };
    let (cfg, _) = match store::load_config(&store) {
        Ok(loaded) => loaded,
        Err(error) => return super::store_error_reply(error),
    };
    let stored_keys = match store::load_llm_search_keys(&store) {
        Ok((keys, _)) => keys,
        Err(error) => return super::store_error_reply(error),
    };
    let mut settings = cfg.llm.search.clone();
    settings.enabled = true;
    // Optional overlay: probe a single unsaved row.
    if probe.kind.is_some() || probe.base_url.is_some() || probe.id.is_some() {
        let id = probe
            .id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .unwrap_or("probe")
            .to_string();
        let kind = probe.kind.unwrap_or(SearchKind::Bing);
        let base_url = probe.base_url.clone().unwrap_or_default();
        settings.active_id = id.clone();
        settings.providers = vec![crate::notify::config::SearchProvider {
            id: id.clone(),
            name: kind.label().to_string(),
            kind,
            base_url,
            enabled: true,
        }];
        let mut keys = stored_keys.clone();
        let typed = probe.api_key.clone().unwrap_or_default();
        if !typed.trim().is_empty() {
            keys.insert(id, zeroize::Zeroizing::new(typed));
        }
        return run_search_probe(settings, &keys, probe.query.as_deref()).await;
    }
    run_search_probe(settings, &stored_keys, probe.query.as_deref()).await
}

async fn run_search_probe(
    settings: LlmSearch,
    keys: &std::collections::BTreeMap<String, zeroize::Zeroizing<String>>,
    query: Option<&str>,
) -> Response {
    let Some(built) = crate::notify::llm::search::Search::new(&settings, keys) else {
        return reply(
            StatusCode::BAD_REQUEST,
            Some(json!({ "code": "invalid_field", "field": "llm.search" })),
            "没有就绪的搜索源：检查启用状态与 Key",
        );
    };
    // Probe is a single-row live check — never burn the full failover chain
    // (panel always overlays kind/id; bare curl without overlay also stays
    // single-provider after full-tail land).
    let primary = built.candidates[0].clone();
    let search = crate::notify::llm::search::Search::from_candidates(vec![primary], built.uses)
        .expect("primary candidate present");
    let query = query
        .map(str::trim)
        .filter(|query| !query.is_empty())
        .unwrap_or(SEARCH_SAMPLE_QUERY);
    let started = std::time::Instant::now();
    match search
        .run(&crate::notify::llm::complete::client(), query)
        .await
    {
        Ok(hits) => {
            let titles: Vec<&str> = hits.iter().take(3).map(|hit| hit.title.as_str()).collect();
            reply(
                StatusCode::OK,
                Some(json!({
                    "backend": search.label(),
                    "provider_id": search.candidates.first().map(|p| p.id.as_str()),
                    "query": query,
                    "hits": hits.len(),
                    "titles": titles,
                    "elapsed_ms": started.elapsed().as_millis() as u64,
                })),
                "",
            )
        }
        Err(error) => reply(
            StatusCode::BAD_GATEWAY,
            Some(json!({ "code": error.code() })),
            error.message().to_string(),
        ),
    }
}

/// `PUT /api/notify/llm/decide`.
pub(crate) async fn update_llm_decide(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let update: DecideUpdate = match serde_json::from_slice(&body) {
        Ok(update) => update,
        Err(_) => {
            return reply(
                StatusCode::BAD_REQUEST,
                Some(json!({ "code": "invalid_field", "field": "llm.decide" })),
                "判定设置里有不认识的值",
            )
        }
    };
    decide_authorized(Mutation::browser(auth, generation.map(|Extension(value)| value), headers), update).await
}

pub(crate) async fn decide_authorized(auth: Mutation, mut update: DecideUpdate) -> Response {
    if !auth.current() {
        update.wipe();
        return forbidden_origin();
    }
    let store = auth.store();
    match apply_decide_checked(&store, &mut update, auth.guard()) {
        Ok(view) => reply(StatusCode::OK, Some(view), ""),
        Err(error) => error.into_response(),
    }
}

#[cfg(test)]
fn apply_decide(
    store: &crate::storage::Store,
    update: &mut DecideUpdate,
) -> Result<Value, RelayError> {
    apply_decide_checked(store, update, Arc::new(|| true))
}

fn apply_decide_checked(
    store: &crate::storage::Store,
    update: &mut DecideUpdate,
    current: crate::notify::bot_profile::MutationCheck,
) -> Result<Value, RelayError> {
    let mut cfg = load_config(store)?;
    cfg.llm.decide = LlmDecide {
        enabled: update.enabled,
        endpoint: update.endpoint.trim().to_string(),
        model: update.model.trim().to_string(),
        confidence_permille: update.confidence_permille,
        per_hour: update.per_hour,
        hourly_limit_enabled: update.hourly_limit_enabled,
        style: update.style,
    };
    if let Err(message) = crate::notify::config::validate(&cfg) {
        update.wipe();
        return Err(RelayError::Invalid("llm.decide", message));
    }
    let key = update.api_key.take();
    update.wipe();
    let saved = store::save_llm_decide_checked(
        store,
        &cfg,
        update.expected_revision,
        key.as_deref(),
        update.expected_secret_revision,
        current,
    );
    drop(key);
    let saved = match saved {
        Ok(saved) => saved,
        Err(error) => {
            return Err(relay_store_error(error))
        }
    };
    let snapshot = saved_settings(store, &saved)?;
    if snapshot.config.0.llm.decide != cfg.llm.decide {
        return Err(RelayError::Refused(Refusal::revision_conflict(
            saved.config.unwrap_or(0),
        )).committed());
    }
    Ok(json!({
        "revision": saved.config.unwrap_or(0),
        "secret_revision": saved.secret.unwrap_or(0),
        "decide": decide_view(&snapshot.config.0.llm.decide, &snapshot.llm_decide_key),
    }))
}

/// `PUT /api/notify/llm/search`.
pub(crate) async fn update_llm_search(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    // Parse by hand: the derived extractor answers with axum's English
    // "unknown variant" text, which the panel would show verbatim. A panel bug
    // (it once sent `duckduckgo` for `duck_duck_go`) should read like a field
    // problem, not like a deserializer.
    let update: SearchUpdate = match serde_json::from_slice(&body) {
        Ok(update) => update,
        Err(_) => {
            return reply(
                StatusCode::BAD_REQUEST,
                Some(json!({ "code": "invalid_field", "field": "llm.search" })),
                "搜索设置里有不认识的值",
            )
        }
    };
    search_authorized(Mutation::browser(auth, generation.map(|Extension(value)| value), headers), update).await
}

pub(crate) async fn search_authorized(auth: Mutation, mut update: SearchUpdate) -> Response {
    if !auth.current() {
        update.wipe();
        return forbidden_origin();
    }
    let store = auth.store();
    match apply_search_checked(&store, &mut update, auth.guard()) {
        Ok(view) => reply(StatusCode::OK, Some(view), ""),
        Err(error) => error.into_response(),
    }
}

#[cfg(test)]
fn apply_search(
    store: &crate::storage::Store,
    update: &mut SearchUpdate,
) -> Result<Value, RelayError> {
    apply_search_checked(store, update, Arc::new(|| true))
}

fn apply_search_checked(
    store: &crate::storage::Store,
    update: &mut SearchUpdate,
    current: crate::notify::bot_profile::MutationCheck,
) -> Result<Value, RelayError> {
    let mut cfg = load_config(store)?;
    let existing = store::load_llm_search_keys(store)
        .map_err(|error| RelayError::Status(io_status(&error), error.to_string()))?
        .0;
    let (providers, keys) =
        build_search_providers(&cfg.llm.search, &existing, &mut update.providers)?;
    cfg.llm.search = LlmSearch {
        enabled: update.enabled,
        mode: update.mode.unwrap_or(cfg.llm.search.mode),
        active_id: update.active_id.trim().to_string(),
        max_uses: update.max_uses,
        providers,
    };
    if let Err(message) = crate::notify::config::validate(&cfg) {
        update.wipe();
        return Err(RelayError::Invalid("llm.search", message));
    }
    update.wipe();
    let saved = store::save_llm_search_checked(
        store,
        &cfg,
        update.expected_revision,
        keys,
        update.expected_secret_revision,
        current,
    );
    let saved = match saved {
        Ok(saved) => saved,
        Err(error) => {
            return Err(relay_store_error(error))
        }
    };
    let snapshot = saved_settings(store, &saved)?;
    if snapshot.config.0.llm.search != cfg.llm.search {
        return Err(RelayError::Refused(Refusal::revision_conflict(
            saved.config.unwrap_or(0),
        )).committed());
    }
    Ok(json!({
        "revision": saved.config.unwrap_or(0),
        "secret_revision": saved.secret.unwrap_or(0),
        "search": search_view(&snapshot.config.0.llm.search, &snapshot.llm_search_keys),
    }))
}

fn build_search_providers(
    current: &LlmSearch,
    existing: &std::collections::BTreeMap<String, zeroize::Zeroizing<String>>,
    submitted: &mut [SearchProviderUpdate],
) -> Result<
    (
        Vec<crate::notify::config::SearchProvider>,
        std::collections::BTreeMap<String, String>,
    ),
    RelayError,
> {
    if submitted.len() > LLM_MAX_SEARCH_PROVIDERS {
        return Err(RelayError::Invalid(
            "llm.search",
            format!("最多 {LLM_MAX_SEARCH_PROVIDERS} 个搜索源"),
        ));
    }
    let mut used: Vec<String> = current
        .providers
        .iter()
        .map(|p| p.id.clone())
        .chain(existing.keys().cloned())
        .filter(|id| !id.is_empty())
        .collect();
    let mut seen: Vec<String> = Vec::new();
    let mut entries = Vec::with_capacity(submitted.len());
    let mut keys = std::collections::BTreeMap::new();
    for provider in submitted.iter_mut() {
        let id = match provider.id.trim() {
            "" => next_search_id(&mut used),
            id => {
                let id = id.to_string();
                if seen.contains(&id) {
                    return Err(RelayError::Invalid(
                        "llm.search",
                        "同一个搜索源出现了两次，请刷新后重试".to_string(),
                    ));
                }
                id
            }
        };
        seen.push(id.clone());
        if !provider.base_url.trim().is_empty()
            && !crate::notify::config::llm_base_url_allowed(provider.base_url.trim())
        {
            return Err(RelayError::Invalid(
                "llm.search",
                "搜索地址必须是 https（本机可用 http）".to_string(),
            ));
        }
        let api_key = match provider.api_key.take() {
            Some(mut key) => {
                let trimmed = key.trim().to_string();
                key.clear();
                trimmed
            }
            None => existing.get(&id).map(|k| k.to_string()).unwrap_or_default(),
        };
        if !api_key.is_empty() {
            keys.insert(id.clone(), api_key);
        }
        entries.push(crate::notify::config::SearchProvider {
            id,
            name: provider.name.trim().to_string(),
            kind: provider.kind,
            base_url: provider.base_url.trim().to_string(),
            enabled: provider.enabled,
        });
    }
    Ok((entries, keys))
}

fn next_search_id(used: &mut Vec<String>) -> String {
    for index in 0..u32::MAX as usize {
        let id = store::search_provider_id(index);
        if !used.contains(&id) {
            used.push(id.clone());
            return id;
        }
    }
    unreachable!("a search provider id is always free")
}

// ── Knowledge upload (FTS) ───────────────────────────────────────────────

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct KnowledgeQuery {
    #[serde(default)]
    filename: String,
    #[serde(default)]
    title: String,
    /// `all` (default) or comma-separated local_ids.
    #[serde(default)]
    scope: String,
}

/// `POST /api/notify/llm/knowledge?filename=&title=&scope=` with raw body.
pub(crate) async fn upload_llm_knowledge(
    permit: ResourcePermit,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Query(query): Query<KnowledgeQuery>,
    body: axum::body::Bytes,
) -> Response {
    knowledge_upload_authorized(permit, Mutation::browser(auth, generation.map(|Extension(value)| value), headers), query, body).await
}

pub(crate) async fn knowledge_upload_authorized(permit: ResourcePermit, auth: Mutation, query: KnowledgeQuery, body: axum::body::Bytes) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return forbidden_origin();
            }
            let store = auth.store();
            let scope = parse_knowledge_scope(&query.scope);
            match crate::notify::llm::knowledge::upload_guarded(
                &store,
                &query.filename,
                &query.title,
                &body,
                scope,
                Default::default(),
                &|| auth.current(),
            ) {
                Ok(doc) => reply(
                    StatusCode::OK,
                    Some(json!({ "doc": crate::notify::llm::knowledge::meta_json(&doc) })),
                    "",
                ),
                Err(error) => crate::webui::api::notify_knowledge::error_reply(error),
            }
        })
        .await
}

fn parse_knowledge_scope(raw: &str) -> crate::notify::llm::knowledge::Scope {
    let raw = raw.trim();
    if raw.is_empty() || raw == "all" {
        return crate::notify::llm::knowledge::Scope::all();
    }
    let ids: Vec<u32> = raw
        .split(',')
        .filter_map(|part| part.trim().parse().ok())
        .collect();
    if ids.is_empty() {
        crate::notify::llm::knowledge::Scope::all()
    } else {
        crate::notify::llm::knowledge::Scope::local_ids(ids)
    }
}

/// `GET /api/notify/llm/knowledge` — list metadata, never bodies.
pub(crate) async fn list_llm_knowledge(
    permit: ResourceReadPermit,
    Extension(auth): Extension<Arc<AuthState>>,
) -> Response {
    permit.reply(move || {
        let store = Arc::clone(auth.runtime().membership.store());
        match crate::notify::llm::knowledge::list(&store) {
            Ok(docs) => reply(
                StatusCode::OK,
                Some(json!({
                    "docs": docs.iter().map(crate::notify::llm::knowledge::meta_json).collect::<Vec<_>>(),
                })),
                "",
            ),
            Err(error) => reply(StatusCode::INTERNAL_SERVER_ERROR, None, error.to_string()),
        }
    }).await
}

/// `DELETE /api/notify/llm/knowledge/{id}`.
pub(crate) async fn delete_llm_knowledge(
    permit: ResourcePermit,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    knowledge_delete_authorized(permit, Mutation::browser(auth, generation.map(|Extension(value)| value), headers), id).await
}

pub(crate) async fn knowledge_delete_authorized(permit: ResourcePermit, auth: Mutation, id: String) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return forbidden_origin();
            }
            let store = auth.store();
            match crate::notify::llm::knowledge::delete_guarded(&store, &id, &|| auth.current()) {
                Ok(true) => reply(StatusCode::OK, Some(json!({ "deleted": id })), ""),
                Ok(false) => reply(StatusCode::NOT_FOUND, None, "没有这份知识"),
                Err(error) => crate::webui::api::notify_knowledge::error_reply(error),
            }
        })
        .await
}

// ── MemeGlossary (independent plane ≠ knowledge / packs) ─────────────────

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemeBody {
    pub term: String,
    pub meaning: String,
    #[serde(default)]
    pub how_to_reply: String,
    /// `all` or comma-separated local_ids (same spirit as knowledge upload).
    #[serde(default)]
    pub scope: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

fn parse_meme_scope(raw: &str) -> crate::notify::llm::knowledge::Scope {
    let raw = raw.trim();
    if raw.is_empty() || raw == "all" {
        return crate::notify::llm::knowledge::Scope::all();
    }
    let ids: Vec<u32> = raw
        .split(',')
        .filter_map(|part| part.trim().parse().ok())
        .collect();
    if ids.is_empty() {
        crate::notify::llm::knowledge::Scope::all()
    } else {
        crate::notify::llm::knowledge::Scope::local_ids(ids)
    }
}

fn meme_error_reply(error: crate::notify::llm::meme::Error) -> Response {
    use crate::notify::llm::meme::Error;
    let (error, committed) = match error {
        Error::Committed(error) => (*error, true),
        error => (error, false),
    };
    if !committed {
        if let Error::Knowledge(error) = error {
            return crate::webui::api::notify_knowledge::error_reply(error);
        }
    }
    let status = match &error {
        Error::Db(_) | Error::Knowledge(crate::notify::llm::knowledge::Error::Db(_)) => StatusCode::INTERNAL_SERVER_ERROR,
        Error::NotFound => StatusCode::NOT_FOUND,
        Error::Knowledge(crate::notify::llm::knowledge::Error::Sync(error)) => io_status(error),
        _ => StatusCode::BAD_REQUEST,
    };
    let code = error.code();
    if committed {
        return reply(
            status,
            Some(json!({"code":code,"field":"meme","outcome":"committed"})),
            "黑话已保存，但回读未能确认原内容，请重新读取核对",
        );
    }
    if status == StatusCode::BAD_REQUEST || status == StatusCode::NOT_FOUND {
        reply(
            status,
            Some(json!({"code": code, "field": "meme"})),
            error.to_string(),
        )
    } else {
        reply(status, None, error.to_string())
    }
}

/// `GET /api/notify/llm/meme` — list glossary entries (no openid / secrets).
pub(crate) async fn list_llm_meme(
    permit: ResourceReadPermit,
    Extension(auth): Extension<Arc<AuthState>>,
) -> Response {
    permit.reply(move || {
        let store = Arc::clone(auth.runtime().membership.store());
        match crate::notify::llm::meme::list(&store) {
            Ok(entries) => reply(
                StatusCode::OK,
                Some(json!({
                    "memes": entries.iter().map(crate::notify::llm::meme::meta_json).collect::<Vec<_>>(),
                })),
                "",
            ),
            Err(error) => reply(StatusCode::INTERNAL_SERVER_ERROR, None, error.to_string()),
        }
    }).await
}

/// `POST /api/notify/llm/meme` — create one glossary entry.
pub(crate) async fn create_llm_meme(
    permit: ResourcePermit,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<MemeBody>,
) -> Response {
    meme_create_authorized(permit, Mutation::browser(auth, generation.map(|Extension(value)| value), headers), body).await
}

pub(crate) async fn meme_create_authorized(permit: ResourcePermit, auth: Mutation, body: MemeBody) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return forbidden_origin();
            }
            let store = auth.store();
            let scope = parse_meme_scope(&body.scope);
            match crate::notify::llm::meme::create_guarded(
                &store,
                &body.term,
                &body.meaning,
                &body.how_to_reply,
                scope,
                body.enabled,
                &|| auth.current(),
            ) {
                Ok(entry) => reply(
                    StatusCode::OK,
                    Some(json!({ "meme": crate::notify::llm::meme::meta_json(&entry) })),
                    "",
                ),
                Err(error) => meme_error_reply(error),
            }
        })
        .await
}

/// `POST /api/notify/llm/meme/bulk` — paste local glossary rows.
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemeBulkBody {
    text: String,
    #[serde(default)]
    scope: String,
}

pub(crate) async fn bulk_llm_meme(
    permit: ResourcePermit,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<MemeBulkBody>,
) -> Response {
    meme_bulk_authorized(permit, Mutation::browser(auth, generation.map(|Extension(value)| value), headers), body).await
}

pub(crate) async fn meme_bulk_authorized(permit: ResourcePermit, auth: Mutation, body: MemeBulkBody) -> Response {
    if !auth.current() {
        return forbidden_origin();
    }
    let raw = body.scope.trim();
    let scope = if raw.is_empty() || raw == "all" {
        crate::notify::llm::knowledge::Scope::all()
    } else {
        let ids = raw
            .split(',')
            .map(|part| part.trim().parse::<u32>())
            .collect::<Result<Vec<_>, _>>();
        match ids {
            Ok(ids) if !ids.is_empty() && ids.iter().all(|id| *id > 0) => {
                crate::notify::llm::knowledge::Scope::local_ids(ids)
            }
            _ => return meme_error_reply(crate::notify::llm::meme::Error::BadScope),
        }
    };
    let store = auth.store();
    match permit
        .run(move || crate::notify::llm::meme::bulk_import_guarded(&store, &body.text, scope, &|| auth.current()))
        .await
    {
        Ok(Ok(report)) => reply(StatusCode::OK, Some(json!(report)), ""),
        Ok(Err(error)) => meme_error_reply(error),
        Err(_) => reply(StatusCode::INTERNAL_SERVER_ERROR, None, "梗词表导入未完成"),
    }
}

/// `PUT /api/notify/llm/meme/{id}` — update one glossary entry.
pub(crate) async fn update_llm_meme(
    permit: ResourcePermit,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<MemeBody>,
) -> Response {
    meme_save_authorized(permit, Mutation::browser(auth, generation.map(|Extension(value)| value), headers), id, body).await
}

pub(crate) async fn meme_save_authorized(permit: ResourcePermit, auth: Mutation, id: String, body: MemeBody) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return forbidden_origin();
            }
            let store = auth.store();
            let scope = parse_meme_scope(&body.scope);
            match crate::notify::llm::meme::update_guarded(
                &store,
                &id,
                &body.term,
                &body.meaning,
                &body.how_to_reply,
                scope,
                body.enabled,
                &|| auth.current(),
            ) {
                Ok(entry) => reply(
                    StatusCode::OK,
                    Some(json!({ "meme": crate::notify::llm::meme::meta_json(&entry) })),
                    "",
                ),
                Err(error) => meme_error_reply(error),
            }
        })
        .await
}

/// `DELETE /api/notify/llm/meme/{id}`.
pub(crate) async fn delete_llm_meme(
    permit: ResourcePermit,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    meme_delete_authorized(permit, Mutation::browser(auth, generation.map(|Extension(value)| value), headers), id).await
}

pub(crate) async fn meme_delete_authorized(permit: ResourcePermit, auth: Mutation, id: String) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return forbidden_origin();
            }
            let store = auth.store();
            match crate::notify::llm::meme::delete_guarded(&store, &id, &|| auth.current()) {
                Ok(true) => reply(StatusCode::OK, Some(json!({ "deleted": id })), ""),
                Ok(false) => reply(StatusCode::NOT_FOUND, None, "没有这条梗"),
                Err(error) => meme_error_reply(error),
            }
        })
        .await
}

// ── Local knowledge packs ────────────────────────────────────────────────

/// `GET /api/notify/llm/packs` — list local pack manifests (no file bodies).
pub(crate) async fn list_llm_packs(
    permit: ResourceReadPermit,
    Extension(auth): Extension<Arc<AuthState>>,
) -> Response {
    permit
        .reply(move || {
            let store = Arc::clone(auth.runtime().membership.store());
            let view = crate::notify::llm::packs::list_view(&store);
            reply(StatusCode::OK, Some(view), "")
        })
        .await
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImportPackBody {
    pub pack_id: String,
    #[serde(default)]
    pub paths: Vec<String>,
    /// `all` or comma-separated local_ids (same as knowledge upload).
    #[serde(default)]
    pub scope: String,
}

/// `POST /api/notify/llm/packs/import` — import selected uploadable files.
pub(crate) async fn import_llm_pack(
    permit: ResourcePermit,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<ImportPackBody>,
) -> Response {
    pack_import_authorized(permit, Mutation::browser(auth, generation.map(|Extension(value)| value), headers), body).await
}

pub(crate) async fn pack_import_authorized(permit: ResourcePermit, auth: Mutation, body: ImportPackBody) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return forbidden_origin();
            }
            let store = auth.store();
            let scope = parse_knowledge_scope(&body.scope);
            match crate::notify::llm::packs::import_paths_guarded(&store, &body.pack_id, &body.paths, scope, &|| auth.current())
            {
                Ok(result) => {
                    let mut data = json!({
                        "pack_id": result.pack_id,
                        "pack_version": result.pack_version,
                        "imported": result.imported,
                        "skipped": result.skipped,
                    });
                    if let Some(path) = result.publication_pending {
                        data["code"] = json!("text_publication_pending");
                        data["outcome"] = json!("committed");
                        data["pending_paths"] = json!([path]);
                        reply(StatusCode::SERVICE_UNAVAILABLE, Some(data), "知识文件已保存，发布尚未完成，请重新读取核对")
                    } else {
                        reply(StatusCode::OK, Some(data), "")
                    }
                },
                Err(error) => {
                    let status = match &error {
                        crate::notify::llm::packs::Error::MissingPack => StatusCode::NOT_FOUND,
                        crate::notify::llm::packs::Error::Capacity(_) => {
                            StatusCode::PAYLOAD_TOO_LARGE
                        }
                        crate::notify::llm::packs::Error::BadPath
                        | crate::notify::llm::packs::Error::BadManifest(_)
                        | crate::notify::llm::packs::Error::Conflict(_) => StatusCode::BAD_REQUEST,
                        crate::notify::llm::packs::Error::Network(_) => StatusCode::BAD_GATEWAY,
                        crate::notify::llm::packs::Error::Io(_) => {
                            StatusCode::INTERNAL_SERVER_ERROR
                        }
                    };
                    reply(
                        status,
                        Some(json!({"code": error.code(), "field": "packs"})),
                        error.to_string(),
                    )
                }
            }
        })
        .await
}

/// `GET /api/notify/llm/packs/community` — public OperatorDocs index (null today).
pub(crate) async fn community_llm_packs() -> Response {
    reply(
        StatusCode::OK,
        Some(crate::notify::llm::packs::community_index_view()),
        "",
    )
}

#[derive(Deserialize)]
pub(crate) struct InstallPackBody {
    /// HTTPS ZIP URL (mutually exclusive with raw body zip).
    #[serde(default)]
    pub url: Option<String>,
    /// Base64 ZIP bytes when the panel cannot POST raw binary.
    #[serde(default)]
    pub zip_base64: Option<String>,
    /// Owner-confirmed overwrite of an existing pack id. Default false → suffix.
    #[serde(default)]
    pub overwrite: bool,
}

/// `POST /api/notify/llm/packs/install` — disk+manifest only; does not FTS-import.
pub(crate) async fn install_llm_pack(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    permit: ResourcePermit,
    Json(body): Json<InstallPackBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => return super::store_error_reply(error),
    };
    let downloaded = match (&body.url, &body.zip_base64) {
        (Some(url), None) if !url.trim().is_empty() => {
            match crate::notify::llm::packs::download_archive(url.trim()).await {
                Ok(bytes) => Some(bytes),
                Err(error) => return pack_error_reply(error),
            }
        }
        (None, Some(b64)) if !b64.trim().is_empty() => None,
        _ => return pack_error_reply(crate::notify::llm::packs::Error::BadPath),
    };
    permit
        .reply(move || {
            // Download/queue time must not preserve a revoked browser generation.
            if !mutation_allowed(&auth, &headers, generation) {
                return forbidden_origin();
            }
            let bytes = match downloaded {
                Some(bytes) => bytes,
                None => {
                    use base64::Engine;
                    let b64 = body.zip_base64.as_deref().unwrap_or("").trim();
                    let max = crate::notify::llm::packs::MAX_PACK_ARCHIVE_BYTES;
                    if b64.len() > max.div_ceil(3) * 4 {
                        return pack_error_reply(crate::notify::llm::packs::Error::Capacity(
                            "archive",
                        ));
                    }
                    match base64::engine::general_purpose::STANDARD.decode(b64) {
                        Ok(bytes) => bytes,
                        Err(_) => {
                            return pack_error_reply(crate::notify::llm::packs::Error::BadManifest(
                                "ZIP Base64 无效".into(),
                            ))
                        }
                    }
                }
            };
            match crate::notify::llm::packs::install_zip(&store, &bytes, body.overwrite) {
                Ok(summary) => reply(
                    StatusCode::OK,
                    Some(json!({
                        "installed": summary.id,
                        "pack": crate::notify::llm::packs::pack_json(&summary),
                        "packs": crate::notify::llm::packs::list_view(&store),
                        "enabled": false,
                        "note_zh": "已安装到本机 · 可编辑 · 尚未导入到知识库",
                    })),
                    "",
                ),
                Err(error) => pack_error_reply(error),
            }
        })
        .await
}

fn pack_error_reply(error: crate::notify::llm::packs::Error) -> Response {
    use crate::notify::llm::packs::Error;
    let status = match error {
        Error::MissingPack => StatusCode::NOT_FOUND,
        Error::Capacity(_) => StatusCode::PAYLOAD_TOO_LARGE,
        Error::BadPath | Error::BadManifest(_) | Error::Conflict(_) => StatusCode::BAD_REQUEST,
        Error::Network(_) => StatusCode::BAD_GATEWAY,
        Error::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    reply(
        status,
        Some(json!({"code": error.code(), "field": "packs"})),
        error.to_string(),
    )
}

/// `GET /api/notify/llm/personas/presets` — ChatLuna public preset index.
pub(crate) async fn list_persona_presets() -> Response {
    let (entries, meta) = crate::notify::llm::persona_presets::presets_index_view().await;
    reply(
        StatusCode::OK,
        Some(json!({
            "presets": entries.iter().map(crate::notify::llm::persona_presets::preset_entry_json).collect::<Vec<_>>(),
            "meta": meta,
        })),
        "",
    )
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PresetPreviewBody {
    /// Index `name` key (preferred).
    #[serde(default)]
    pub name: Option<String>,
    /// Direct raw HTTPS URL to YAML/JSON preset.
    #[serde(default)]
    pub raw_url: Option<String>,
}

/// `POST /api/notify/llm/personas/presets/preview` — convert with conversion_report.
pub(crate) async fn preview_persona_preset(Json(body): Json<PresetPreviewBody>) -> Response {
    let result = match (body.name.as_deref(), body.raw_url.as_deref()) {
        (Some(name), _) if !name.trim().is_empty() => {
            crate::notify::llm::persona_presets::preview_from_index_name(name.trim()).await
        }
        (_, Some(url)) if !url.trim().is_empty() => {
            crate::notify::llm::persona_presets::preview_raw_url(url.trim(), None).await
        }
        _ => Err(crate::notify::llm::persona_presets::Error::Invalid(
            "请选择预设或提供 raw 地址".into(),
        )),
    };
    match result {
        Ok(converted) => reply(
            StatusCode::OK,
            Some(crate::notify::llm::persona_presets::converted_json(&converted)),
            "",
        ),
        Err(error) => persona_preset_error_reply(error),
    }
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PresetInstallBody {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub raw_url: Option<String>,
}

/// `POST /api/notify/llm/personas/presets/install` — new editable card; no default_id change.
pub(crate) async fn install_persona_preset(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<PresetInstallBody>,
) -> Response {
    persona_install_authorized(Mutation::browser(auth, generation.map(|Extension(value)| value), headers), body).await
}

pub(crate) async fn persona_install_authorized(auth: Mutation, body: PresetInstallBody) -> Response {
    if !auth.current() {
        return forbidden_origin();
    }
    let store = auth.store();
    let converted = match (body.name.as_deref(), body.raw_url.as_deref()) {
        (Some(name), _) if !name.trim().is_empty() => {
            crate::notify::llm::persona_presets::preview_from_index_name(name.trim()).await
        }
        (_, Some(url)) if !url.trim().is_empty() => {
            crate::notify::llm::persona_presets::preview_raw_url(url.trim(), None).await
        }
        _ => Err(crate::notify::llm::persona_presets::Error::Invalid(
            "请选择预设或提供 raw 地址".into(),
        )),
    };
    let converted = match converted {
        Ok(c) => c,
        Err(error) => return persona_preset_error_reply(error),
    };
    match crate::notify::llm::persona_presets::install_converted_checked(&store, &converted, auth.guard()) {
        Ok((card, personas, revision)) => reply(
            StatusCode::OK,
            Some(json!({
                "installed": {
                    "id": card.id,
                    "name": card.name,
                    "content": card.content,
                    "updated_at": card.updated_at,
                },
                "conversion_report": converted.conversion_report,
                "personas": persona_table_view(&personas, revision),
                "default_unchanged": true,
                "enabled": false,
                "note_zh": "已安装为可编辑卡 · 尚未设为默认",
            })),
            "",
        ),
        Err(error) => persona_preset_error_reply(error),
    }
}

fn persona_preset_error_reply(error: crate::notify::llm::persona_presets::Error) -> Response {
    use crate::notify::llm::persona_presets::Error;
    let status = match &error {
        Error::Full => StatusCode::CONFLICT,
        Error::Refused(refusal) => return super::refused(refusal.clone()),
        Error::DeadRaw(_) | Error::Network(_) => StatusCode::BAD_GATEWAY,
        Error::Invalid(_) | Error::Committed(_) => StatusCode::BAD_REQUEST,
    };
    let mut data = json!({"code":error.code(),"field":"personas.presets"});
    if matches!(error, Error::Committed(_)) {
        data["outcome"] = json!("committed");
    }
    reply(status, Some(data), error.to_string())
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemoryQuery {
    /// Which group's episodes to drop. Absent clears every group.
    #[serde(default)]
    local_id: Option<u32>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    all: bool,
    expected_revision: Option<u64>,
    expected_generation: Option<u64>,
    expected_knowledge_receipt: Option<String>,
}

fn load_config(
    store: &crate::storage::Store,
) -> Result<crate::notify::config::NotifyConfig, RelayError> {
    store::load_config(store)
        .map(|(cfg, _)| cfg)
        .map_err(|error| RelayError::Status(io_status(&error), error.to_string()))
}

#[derive(Debug)]
enum RelayError {
    Refused(Refusal),
    Status(StatusCode, String),
    /// A 400 the panel can point at: `field` is the dotted path it must mark.
    Invalid(&'static str, String),
    Committed(Box<RelayError>),
}

impl RelayError {
    fn committed(self) -> Self {
        Self::Committed(Box::new(self))
    }

    fn parts(self) -> (StatusCode, Option<Value>, String) {
        match self {
            Self::Refused(refusal) => (
                if refusal.code() == "profile_too_large" {
                    StatusCode::BAD_REQUEST
                } else {
                    StatusCode::CONFLICT
                },
                Some(refusal.data),
                refusal.message,
            ),
            Self::Status(status, message) => (status, None, message),
            Self::Invalid(field, message) => (
                StatusCode::BAD_REQUEST,
                Some(json!({"code":"invalid_field","field":field})),
                message,
            ),
            Self::Committed(error) => {
                let (status, data, _) = error.parts();
                let mut data = data.unwrap_or_else(|| json!({}));
                data["outcome"] = json!("committed");
                (status, Some(data), "设置已保存，但回读未能确认原版本，请重新读取核对".into())
            }
        }
    }

    fn into_response(self) -> Response {
        let (status, data, message) = self.parts();
        reply(status, data, message)
    }
}

fn saved_settings(
    store: &crate::storage::Store,
    saved: &store::SavedRevisions,
) -> Result<store::SettingsSnapshot, RelayError> {
    let snapshot = store::load_settings(store)
        .map_err(|error| relay_store_error(error).committed())?;
    if snapshot.config.1 != saved.config || snapshot.secret.1 != saved.secret {
        return Err(RelayError::Refused(Refusal::revision_conflict(
            snapshot.config.1.unwrap_or(0),
        )).committed());
    }
    Ok(snapshot)
}

fn relay_store_error(error: std::io::Error) -> RelayError {
    if crate::notify::bot_profile::is_too_large(&error) {
        return RelayError::Refused(Refusal::simple("profile_too_large", error.to_string()));
    }
    if let Some(refusal) = crate::notify::bot_profile::refusal(&error) {
        return RelayError::Refused(refusal);
    }
    match store::revision_conflict(&error) {
        Some(conflict) => RelayError::Refused(Refusal::revision_conflict(conflict.current)),
        None => RelayError::Status(io_status(&error), error.to_string()),
    }
}

/// Delete one group's episodes, or every group's when `local_id` is `None`.
#[cfg(test)]
fn apply_memory_delete(
    store: &crate::storage::Store,
    local_id: Option<u32>,
) -> std::io::Result<u64> {
    match local_id {
        Some(local_id) => memory::delete_episodes(store, local_id),
        None => memory::clear_episodes(store),
    }
}

pub(crate) async fn delete_llm_memory(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Query(query): Query<MemoryQuery>,
) -> Response {
    memory_delete_authorized(Mutation::browser(auth, generation.map(|Extension(value)| value), headers), query).await
}

pub(crate) async fn memory_delete_authorized(auth: Mutation, query: MemoryQuery) -> Response {
    if !auth.current() {
        return forbidden_origin();
    }
    if query.all
        && (query.expected_revision.is_none() || query.expected_knowledge_receipt.is_none())
    {
        return reply(
            StatusCode::BAD_REQUEST,
            None,
            "清空记忆需要当前版本，请重新读取",
        );
    }
    if !query.all && query.id.is_none() {
        return reply(
            StatusCode::BAD_REQUEST,
            Some(json!({"code":"invalid_field","field":"id"})),
            "请重新读取并明确选择记忆或清空范围",
        );
    }
    if query.id.as_ref().is_some_and(|id| {
        query.all
            || query.local_id.is_none()
            || !(id.len() == 16 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
                || id.len() == 67
                    && id.starts_with("le_")
                    && id[3..].bytes().all(|byte| byte.is_ascii_hexdigit()))
            || id.starts_with("le_")
                && (query.expected_revision.is_none() || query.expected_generation.is_none())
    }) {
        return reply(
            StatusCode::BAD_REQUEST,
            None,
            "这条记忆的标识无效，请重新读取后再试",
        );
    }
    if query.expected_revision.is_some() != query.expected_generation.is_some() {
        return reply(StatusCode::BAD_REQUEST, None, "记忆版本参数不完整");
    }
    let store = Arc::clone(auth.runtime().membership.store());
    let result = tokio::task::spawn_blocking(move || {
        if query.all {
            memory::clear_long_memory_with_knowledge_receipt(
                &store,
                query.local_id,
                query.expected_revision,
                query.expected_knowledge_receipt.as_deref(),
                auth.guard(),
            )
        } else if let (Some(local_id), Some(id)) = (query.local_id, query.id) {
            memory::delete_episode_checked(
                &store,
                local_id,
                &id,
                query.expected_revision.zip(query.expected_generation),
                query.expected_knowledge_receipt,
                auth.guard(),
            )
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "记忆删除范围无效",
            ))
        }
    })
    .await;
    match result {
        Ok(Ok(revision)) => reply(StatusCode::OK, Some(json!({ "revision": revision })), ""),
        Ok(Err(error)) => super::store_error_reply(error),
        Err(_) => reply(StatusCode::INTERNAL_SERVER_ERROR, None, "记忆删除未完成"),
    }
}

/// Resolve the submitted list against what the records already hold.
///
/// Deletion is "absent from the list": a provider the panel dropped loses both
/// its config half and its sealed key, because nothing pairs with it any more.
/// An empty `base_url` or a missing `api_key` keeps what was stored under the
/// same `id`, which is what makes editing a card without re-typing the secret
/// work.
fn build_providers(
    cfg: &LlmConfig,
    existing: &[LlmProvider],
    submitted: &mut [ProviderUpdate],
) -> Result<(Vec<crate::notify::config::Provider>, Vec<LlmProvider>), RelayError> {
    if submitted.len() > LLM_MAX_PROVIDERS {
        return Err(RelayError::Invalid(
            "llm.providers",
            format!("最多 {LLM_MAX_PROVIDERS} 个提供商"),
        ));
    }
    // Both halves' ids: a row deleted in this very request still holds its key
    // in `existing`, so a new row must not be handed that id.
    let mut used: Vec<String> = cfg
        .providers
        .iter()
        .map(|entry| entry.id.clone())
        .chain(existing.iter().map(|secret| secret.id.clone()))
        .filter(|id| !id.is_empty())
        .collect();
    let mut seen: Vec<String> = Vec::new();
    let mut entries = Vec::with_capacity(submitted.len());
    let mut secrets = Vec::with_capacity(submitted.len());
    for provider in submitted.iter_mut() {
        let id = match provider.id.trim() {
            "" => next_id(&mut used),
            id => {
                let id = id.to_string();
                if seen.contains(&id) {
                    return Err(RelayError::Invalid(
                        "llm.providers",
                        "同一个提供商出现了两次，请刷新后重试".to_string(),
                    ));
                }
                id
            }
        };
        seen.push(id.clone());
        let kept = existing.iter().find(|secret| secret.id == id);
        let base_url = if provider.base_url.trim().is_empty() {
            kept.map(|secret| secret.base_url.clone())
                .unwrap_or_default()
        } else {
            let url = provider.base_url.trim().to_string();
            if !llm_base_url_allowed(&url) {
                return Err(RelayError::Invalid(
                    "llm.providers",
                    "API 地址必须是 https（本机可以是 http），且不能带用户名、查询串或片段"
                        .to_string(),
                ));
            }
            url
        };
        let api_key = match provider.api_key.take() {
            Some(mut key) => {
                let trimmed = key.trim().to_string();
                key.zeroize();
                trimmed
            }
            None => kept
                .map(|secret| secret.api_key.to_string())
                .unwrap_or_default(),
        };
        let entry = crate::notify::config::Provider {
            id: id.clone(),
            name: provider.name.trim().to_string(),
            protocol: provider.protocol,
            auth: provider.auth,
            thinking_format: provider.thinking_format,
            models: provider
                .models
                .iter_mut()
                .map(parse_model)
                .collect::<Result<Vec<LlmModel>, RelayError>>()?,
        };
        secrets.push(LlmProvider::new(&id, &base_url, &api_key));
        entries.push(entry);
    }
    Ok((entries, secrets))
}

/// `p1`, `p2`, … — the smallest handle nobody is using, so a deleted id is
/// never handed out again to a row that would inherit its key.
fn next_id(used: &mut Vec<String>) -> String {
    for index in 0..u32::MAX as usize {
        let id = store::provider_id(index);
        if !used.contains(&id) {
            used.push(id.clone());
            return id;
        }
    }
    unreachable!("a provider id is always free")
}

fn parse_model(model: &mut ModelUpdate) -> Result<LlmModel, RelayError> {
    let efforts = model
        .efforts
        .iter_mut()
        .map(|effort| {
            let kind = match effort.kind.trim() {
                "off" | "" => EffortKind::Off,
                "level" => EffortKind::Level {
                    value: effort.value.as_str().unwrap_or_default().trim().to_string(),
                },
                "budget" => EffortKind::Budget {
                    value: effort.value.as_u64().unwrap_or(0).min(u32::MAX as u64) as u32,
                },
                _ => {
                    return Err(RelayError::Invalid(
                        "llm.providers",
                        "思维链档位的类型只能是 off、level 或 budget".to_string(),
                    ))
                }
            };
            if let EffortKind::Level { value } = &kind {
                if value.is_empty() {
                    return Err(RelayError::Invalid(
                        "llm.providers",
                        "level 档位需要一个名字".to_string(),
                    ));
                }
            }
            Ok(Effort {
                id: effort.id.trim().to_string(),
                kind,
            })
        })
        .collect::<Result<Vec<Effort>, RelayError>>()?;
    Ok(LlmModel {
        id: model.id.trim().to_string(),
        name: model.name.trim().to_string(),
        vision: model.vision,
        context_window: model.context_window,
        max_tokens: model.max_tokens,
        reasoning: model.reasoning.trim().to_string(),
        efforts,
    })
}

/// Did the records keep exactly what we asked for? Ids, addresses and set
/// flags only — keys are compared by presence, never by value, so this can
/// never log one.
fn landed(wanted: &[LlmProvider], got: &[LlmProvider]) -> bool {
    wanted.len() == got.len()
        && wanted.iter().zip(got).all(|(want, got)| {
            want.id == got.id && want.is_set() == got.is_set() && want.base_url == got.base_url
        })
}

/// The persona cards as the panel sees them, plus the shipped one it may copy
/// but never edit.
///
/// The shipped card travels with the payload rather than being fetched when the
/// operator presses 复制: it is the only reference to what "default" means, and
/// a panel that shows an empty box next to a 复制 button would be lying about
/// what it is about to copy.
pub(super) fn personas_view(store: &crate::storage::Store) -> Value {
    let (personas, revision) = match store::load_personas(store) {
        Ok(loaded) => loaded,
        Err(error) => {
            tracing::debug!("LLM 助手：人格卡读取失败：{error}");
            (store::Personas::default(), None)
        }
    };
    persona_table_view(&personas, revision)
}

fn persona_table_view(personas: &store::Personas, revision: Option<u64>) -> Value {
    let override_card = personas.card(BUILTIN_ID);
    json!({
        "revision": revision.unwrap_or(0),
        "default_id": personas.default_id.clone().unwrap_or_default(),
        "cards": personas
            .cards
            .iter()
            .filter(|card| card.id != BUILTIN_ID)
            .map(|card| json!({
                "id": card.id,
                "name": card.name,
                "content": card.content,
                "updated_at": card.updated_at,
            }))
            .collect::<Vec<Value>>(),
        "builtin": {
            "id": BUILTIN_ID,
            "name": override_card.map(|card| card.name.clone()).unwrap_or_else(|| BUILTIN_NAME.to_string()),
            "content": override_card
                .map(|card| card.content.clone())
                .unwrap_or_else(|| crate::notify::llm::prompt::DEFAULT_PERSONA.to_string()),
            "overridden": override_card.is_some(),
            "updated_at": override_card.map(|card| card.updated_at).unwrap_or(0),
        },
    })
}

/// What the shipped card is called until the operator renames their copy.
const BUILTIN_NAME: &str = "大肥鱼";

/// The reserved id of the shipped card, shared with the reply path.
pub(crate) const BUILTIN_ID: &str = store::BUILTIN_CARD_ID;

/// One card as submitted. `id` is empty for a card that does not exist yet;
/// the store assigns those, see [`store::save_personas`].
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CardUpdate {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    content: String,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PersonasUpdate {
    #[serde(default)]
    expected_revision: Option<u64>,
    /// Empty means the shipped card.
    #[serde(default)]
    default_id: String,
    #[serde(default)]
    cards: Vec<CardUpdate>,
    /// Overwrite the shipped card. Absent leaves the current override alone;
    /// `clear_builtin` deletes it and brings the compiled-in text back.
    #[serde(default)]
    builtin: Option<CardUpdate>,
    #[serde(default)]
    clear_builtin: bool,
}

pub(crate) async fn update_llm_personas(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(update): Json<PersonasUpdate>,
) -> Response {
    personas_authorized(Mutation::browser(auth, generation.map(|Extension(value)| value), headers), update).await
}

pub(crate) async fn personas_authorized(auth: Mutation, update: PersonasUpdate) -> Response {
    if !auth.current() {
        return forbidden_origin();
    }
    let store = auth.store();
    match apply_personas_checked(&store, update, auth.guard()) {
        Ok(view) => reply(StatusCode::OK, Some(view), ""),
        Err(error) => error.into_response(),
    }
}

/// The handler's body, minus the HTTP envelope.
#[cfg(test)]
fn apply_personas(
    store: &crate::storage::Store,
    update: PersonasUpdate,
) -> Result<Value, RelayError> {
    apply_personas_checked(store, update, Arc::new(|| true))
}

fn apply_personas_checked(
    store: &crate::storage::Store,
    update: PersonasUpdate,
    current: crate::notify::bot_profile::MutationCheck,
) -> Result<Value, RelayError> {
    use crate::notify::config::{LLM_CARD_CONTENT_MAX, LLM_CARD_NAME_MAX, LLM_MAX_CARDS};

    let checked = |card: &CardUpdate| -> Result<(String, String), RelayError> {
        let name = card.name.trim().to_string();
        if name.is_empty() {
            return Err(RelayError::Invalid(
                "llm.personas.cards",
                "这张卡还没有名字".to_string(),
            ));
        }
        if name.chars().count() > LLM_CARD_NAME_MAX {
            return Err(RelayError::Invalid(
                "llm.personas.cards",
                format!("卡名最多 {LLM_CARD_NAME_MAX} 个字"),
            ));
        }
        if card.content.chars().count() > LLM_CARD_CONTENT_MAX {
            return Err(RelayError::Invalid(
                "llm.personas.cards",
                format!("「{name}」太长了，一张卡最多 {LLM_CARD_CONTENT_MAX} 字"),
            ));
        }
        Ok((name, card.content.clone()))
    };

    if update.cards.len() > LLM_MAX_CARDS {
        return Err(RelayError::Invalid(
            "llm.personas.cards",
            format!("人格卡最多 {LLM_MAX_CARDS} 张"),
        ));
    }
    let before = match store::load_personas(store) {
        Ok((personas, _)) => personas,
        Err(error) => return Err(RelayError::Status(io_status(&error), error.to_string())),
    };
    let mut cards = Vec::with_capacity(update.cards.len());
    let mut seen: Vec<String> = Vec::new();
    // A card carrying the reserved id is the shipped card's override, whether it
    // arrives in `cards` (an older panel) or in `builtin`.
    let mut override_card: Option<(String, String)> = None;
    for (index, card) in update.cards.into_iter().enumerate() {
        if card.id == BUILTIN_ID {
            let (name, content) = checked(&card)?;
            override_card = Some((name, content));
            continue;
        }
        let (name, content) = checked(&card).map_err(|error| match error {
            RelayError::Invalid(field, message) => {
                RelayError::Invalid(field, format!("第 {} 张卡{message}", index + 1))
            }
            other => other,
        })?;
        // An id that repeats is a client bug, and accepting it would make the
        // panel's own handle ambiguous. Empty ids are fine: the store fills
        // them in.
        if !card.id.is_empty() {
            if seen.contains(&card.id) {
                return Err(RelayError::Invalid(
                    "llm.personas.cards",
                    "同一张卡出现了两次，请刷新后重试".to_string(),
                ));
            }
            seen.push(card.id.clone());
        }
        cards.push(store::PersonaCard {
            id: card.id,
            name,
            content,
            updated_at: 0,
        });
    }
    if let Some(card) = update.builtin {
        override_card = Some(checked(&card)?);
    }
    if !update.clear_builtin && override_card.is_none() {
        if let Some(card) = before.card(BUILTIN_ID) {
            override_card = Some((card.name.clone(), card.content.clone()));
        }
    }
    let default_id = update.default_id.trim().to_string();
    if !default_id.is_empty() && default_id != BUILTIN_ID && !seen.contains(&default_id) {
        return Err(RelayError::Invalid(
            "llm.personas.default_id",
            "默认卡不在列表里，请刷新后重新选择".to_string(),
        ));
    }
    if let Some((name, content)) = override_card {
        cards.push(store::PersonaCard {
            id: BUILTIN_ID.to_string(),
            name,
            content,
            updated_at: 0,
        });
    }
    let personas = store::Personas {
        default_id: (!default_id.is_empty()).then_some(default_id),
        cards,
    };
    let revision = store::save_personas_checked(
        store,
        &personas,
        update.expected_revision,
        "panel",
        crate::storage::now(),
        current,
    ).map_err(relay_store_error)?;
    // Read back rather than trusting the write: the panel adopts this view, and
    // the ids the store just assigned are only knowable from here.
    saved_personas(store, revision)
}

fn saved_personas(store: &crate::storage::Store, saved: u64) -> Result<Value, RelayError> {
    let (personas, revision) = store::load_personas(store)
        .map_err(|error| relay_store_error(error).committed())?;
    if revision != Some(saved) {
        return Err(RelayError::Refused(Refusal::revision_conflict(
            revision.unwrap_or(0),
        )).committed());
    }
    Ok(persona_table_view(&personas, revision))
}

#[cfg(test)]
mod tests {
    #[test]
    fn persona_successor_readback_is_committed_and_never_an_empty_success() {
        let temp = TestStore::new("llm-api-persona-readback");
        let first = store::Personas {
            default_id: None,
            cards: vec![store::PersonaCard {
                id: "c1".into(), name: "first".into(), content: "first content".into(), updated_at: 0,
            }],
        };
        let saved = store::save_personas(&temp.1, &first, None, "panel", 1).unwrap();
        assert_eq!(saved_personas(&temp.1, saved).unwrap()["cards"][0]["name"], "first");
        store::save_personas(&temp.1, &store::Personas::default(), Some(saved), "panel", 2).unwrap();
        let (status, data, _) = saved_personas(&temp.1, saved).unwrap_err().parts();
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(data.unwrap()["outcome"], "committed");
    }

    #[tokio::test]
    async fn content_readback_failures_keep_original_status_and_committed_outcome() {
        for (response, expected) in [
            (persona_preset_error_reply(crate::notify::llm::persona_presets::Error::Committed("saved".into())), StatusCode::BAD_REQUEST),
            (meme_error_reply(crate::notify::llm::meme::Error::Committed(Box::new(crate::notify::llm::meme::Error::NotFound))), StatusCode::NOT_FOUND),
        ] {
            assert_eq!(response.status(), expected);
            let bytes = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["success"], false);
            assert_eq!(body["data"]["outcome"], "committed");
        }
    }

    #[test]
    fn successful_settings_save_followed_by_successor_is_a_committed_readback_conflict() {
        for kind in ["providers", "search", "decide"] {
            let temp = TestStore::new(&format!("llm-api-readback-{kind}"));
            let config = crate::notify::NotifyConfig::default();
            let saved = match kind {
                "providers" => store::save_providers(&temp.1, &config, None, Vec::new(), None),
                "search" => store::save_llm_search(&temp.1, &config, None, Default::default(), None),
                "decide" => store::save_llm_decide(&temp.1, &config, None, Some("first-key"), None),
                _ => unreachable!(),
            }
            .unwrap();
            assert!(saved_settings(&temp.1, &saved).is_ok());
            let mut successor = config;
            successor.llm.enabled = true;
            let revision = store::save_config(&temp.1, &successor, saved.config).unwrap();
            let error = match saved_settings(&temp.1, &saved) {
                Ok(_) => panic!("successor must not be acknowledged as the original save"),
                Err(error) => error,
            };
            let (status, data, _) = error.parts();
            assert_eq!(status, StatusCode::CONFLICT);
            let data = data.unwrap();
            assert_eq!(data["code"], "revision_conflict");
            assert_eq!(data["outcome"], "committed");
            assert_eq!(store::load_config(&temp.1).unwrap().1, Some(revision));
            assert!(store::load_config(&temp.1).unwrap().0.llm.enabled);
        }
    }

    #[test]
    fn secret_only_successor_cannot_pass_readback_using_equal_public_flags() {
        let temp = TestStore::new("llm-api-secret-readback");
        let config = crate::notify::NotifyConfig::default();
        let saved = store::save_providers(
            &temp.1,
            &config,
            None,
            vec![LlmProvider::new("p1", "https://fixture.example", "first-key")],
            None,
        )
        .unwrap();
        store::save_llm_providers(
            &temp.1,
            vec![LlmProvider::new("p1", "https://fixture.example", "later-key")],
            saved.secret,
        )
        .unwrap();
        let error = match saved_settings(&temp.1, &saved) {
            Ok(_) => panic!("later sealed revision must not be mixed with old acknowledgement"),
            Err(error) => error,
        };
        let (status, data, _) = error.parts();
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(data.unwrap()["outcome"], "committed");
        assert_eq!(store::load_config(&temp.1).unwrap().1, saved.config);
        assert_eq!(store::load_llm_providers(&temp.1).unwrap().0[0].api_key.as_str(), "later-key");
    }

    #[test]
    fn settings_rejected_before_commit_has_no_committed_outcome() {
        let temp = TestStore::new("llm-api-precommit-conflict");
        store::save_config(&temp.1, &crate::notify::NotifyConfig::default(), None).unwrap();
        let mut update: DecideUpdate = serde_json::from_value(json!({
            "expected_revision":0,"expected_secret_revision":0,"model":"fixture"
        }))
        .unwrap();
        let (status, data, _) = apply_decide(&temp.1, &mut update).unwrap_err().parts();
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(data.as_ref().unwrap()["code"], "revision_conflict");
        assert!(data.unwrap().get("outcome").is_none());
        assert!(store::load_llm_decide_key(&temp.1).unwrap().0.is_empty());
    }

    #[test]
    fn judge_hourly_limit_switch_round_trips_without_reinterpreting_legacy_zero() {
        let store = TestStore::new("llm-api-judge-hourly-switch");
        let mut update: DecideUpdate = serde_json::from_value(json!({
            "model":"fixture","confidence_permille":700,"per_hour":0,
        }))
        .unwrap();
        assert!(update.hourly_limit_enabled);
        let saved = apply_decide(&store.1, &mut update).unwrap();
        assert_eq!(saved["decide"]["per_hour"], 60);
        assert_eq!(saved["decide"]["hourly_limit_enabled"], true);
        update.expected_revision = saved["revision"].as_u64();
        update.hourly_limit_enabled = false;
        update.per_hour = 137;
        let saved = apply_decide(&store.1, &mut update).unwrap();
        assert_eq!(saved["decide"]["hourly_limit_enabled"], false);
        assert_eq!(saved["decide"]["per_hour"], 137);
        let config = store::load_config(&store.1).unwrap().0;
        assert!(!config.llm.decide.hourly_limit_enabled);
        assert_eq!(config.llm.decide.hourly(), 137);
    }

    fn card(id: &str, name: &str, content: &str) -> CardUpdate {
        CardUpdate {
            id: id.to_string(),
            name: name.to_string(),
            content: content.to_string(),
        }
    }

    fn save(
        store: &crate::storage::Store,
        expected: Option<u64>,
        default_id: &str,
        cards: Vec<CardUpdate>,
    ) -> Result<Value, RelayError> {
        apply_personas(
            store,
            PersonasUpdate {
                builtin: None,
                clear_builtin: false,
                expected_revision: expected,
                default_id: default_id.to_string(),
                cards,
            },
        )
    }

    fn field(error: RelayError) -> (&'static str, String) {
        match error {
            RelayError::Invalid(field, message) => (field, message),
            other => panic!("要的是 400，拿到 {other:?}"),
        }
    }

    #[test]
    fn the_sticker_view_lists_files_tags_and_never_paths_or_hashes() {
        let store = TestStore::new("llm-api-stickers");
        let png = b"\x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x0d\x49\x48\x44\x52\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\x0d\x49\x44\x41\x54\x78\x9c\x63\xf8\xcf\xc0\xf0\x1f\x00\x05\x00\x01\xff\x89\x99\x3d\x1d\x00\x00\x00\x00\x49\x45\x4e\x44\xae\x42\x60\x82";
        let item = crate::notify::stickers::add_with_tags(
            &store.1,
            "开心",
            &["标签甲".to_string(), "标签乙".to_string()],
            png,
        )
        .expect("存一张");
        let view = stickers_view(&store.1);
        let rows = view["items"].as_array().expect("items");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["name"], "开心");
        assert_eq!(rows[0]["file"], item.file);
        assert_eq!(rows[0]["bytes"], png.len() as u64);
        assert_eq!(rows[0]["tags"], json!(["标签甲", "标签乙"]));
        assert!(
            rows[0].get("sha256").is_none(),
            "对外只给清单，不给哈希字段"
        );
        crate::notify::stickers::remove(&store.1, &item.file).expect("删一张");
        assert_eq!(
            stickers_view(&store.1)["items"].as_array().unwrap().len(),
            0
        );
    }

    #[test]
    fn sticker_upload_tags_are_split_on_commas_ideographic_commas_and_spaces() {
        assert_eq!(
            parse_sticker_tags(" 开心, 猫猫、无语 ， 鼓励  "),
            vec!["开心", "猫猫", "无语", "鼓励"]
        );
        assert!(parse_sticker_tags("").is_empty());
        assert!(parse_sticker_tags("  \t ").is_empty());
    }

    #[test]
    fn a_tag_edit_updates_the_view_and_rejects_an_invalid_tag() {
        let store = TestStore::new("llm-api-sticker-tags");
        let png = b"\x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x0d\x49\x48\x44\x52\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\x0d\x49\x44\x41\x54\x78\x9c\x63\xf8\xcf\xc0\xf0\x1f\x00\x05\x00\x01\xff\x89\x99\x3d\x1d\x00\x00\x00\x00\x49\x45\x4e\x44\xae\x42\x60\x82";
        let item = crate::notify::stickers::add(&store.1, "无语", png).expect("存一张");
        let update: StickerTagsUpdate =
            serde_json::from_str(r#"{"file":"a.png"}"#).expect("缺省字段");
        assert_eq!(update.file, "a.png");
        assert!(update.tags.is_empty());

        let updated = crate::notify::stickers::set_tags(
            &store.1,
            &item.file,
            &["鼓励".to_string(), "开心".to_string()],
        )
        .expect("改标签")
        .expect("存在");
        assert_eq!(updated.tags, vec!["鼓励", "开心"]);
        let rows = stickers_view(&store.1);
        assert_eq!(rows["items"][0]["tags"], json!(["鼓励", "开心"]));

        // 空列表 = 清空标签。
        crate::notify::stickers::set_tags(&store.1, &item.file, &[]).expect("清空");
        assert_eq!(stickers_view(&store.1)["items"][0]["tags"], json!([]));

        let error = crate::notify::stickers::set_tags(
            &store.1,
            &item.file,
            &["一二三四五六七八九".to_string()],
        )
        .expect_err("标签太长要拒绝");
        assert_eq!(error.code(), "invalid_tag");
        crate::notify::stickers::remove(&store.1, &item.file).expect("删一张");
    }

    #[test]
    fn a_new_card_is_given_an_id_and_the_view_reads_back_what_the_store_holds() {
        let store = TestStore::new("llm-api-personas-new");
        let view =
            save(&store.1, None, "", vec![card("", "小鲸鱼", "你是小鲸鱼")]).expect("第一次保存");
        assert_eq!(view["revision"], 1);
        assert_eq!(view["cards"][0]["id"], "c1");
        assert_eq!(view["cards"][0]["name"], "小鲸鱼");
        assert_eq!(view["cards"][0]["content"], "你是小鲸鱼");
        assert_eq!(view["default_id"], "");
        // The shipped card travels with the payload so 复制 works offline of
        // any other request, and it is never one of the operator's cards.
        assert_eq!(view["builtin"]["name"], BUILTIN_NAME);
        assert!(view["builtin"]["content"]
            .as_str()
            .unwrap()
            .contains("大肥鱼"));
        assert_eq!(store::default_card(&store.1).unwrap(), "");
    }

    #[test]
    fn the_chosen_card_is_what_the_reply_path_reads() {
        let store = TestStore::new("llm-api-personas-default");
        let view = save(&store.1, None, "", vec![card("", "甲", "第一张")]).unwrap();
        let id = view["cards"][0]["id"].as_str().unwrap().to_string();
        save(&store.1, None, &id, vec![card(&id, "甲", "第一张")]).unwrap();
        assert_eq!(store::default_card(&store.1).unwrap(), "第一张");
    }

    #[test]
    fn a_stale_revision_is_a_conflict_rather_than_a_silent_overwrite() {
        let store = TestStore::new("llm-api-personas-conflict");
        let view = save(&store.1, None, "", vec![card("", "甲", "第一张")]).unwrap();
        let current = view["revision"].as_u64();
        let error = save(
            &store.1,
            current.map(|_| 0),
            "",
            vec![card("", "乙", "第二张")],
        )
        .expect_err("旧版本号要拒绝");
        match error {
            RelayError::Refused(refusal) => {
                assert_eq!(refusal.code(), "revision_conflict");
                assert_eq!(refusal.data["current_revision"], 1);
            }
            other => panic!("要的是 409，拿到 {other:?}"),
        }
        // Nothing changed.
        let (personas, _) = store::load_personas(&store.1).unwrap();
        assert_eq!(personas.cards.len(), 1);
        assert_eq!(personas.cards[0].name, "甲");
    }

    #[test]
    fn a_nameless_card_is_refused_at_the_list_field() {
        let store = TestStore::new("llm-api-personas-nameless");
        let (path, message) = field(
            save(&store.1, None, "", vec![card("", "   ", "内容")]).expect_err("空名字要拒绝"),
        );
        assert_eq!(path, "llm.personas.cards");
        assert!(message.contains("名字"), "{message}");
        // A refused save writes nothing at all.
        assert_eq!(store::load_personas(&store.1).unwrap().0.cards.len(), 0);
    }

    #[test]
    fn a_default_that_is_not_in_the_list_is_refused_at_its_own_field() {
        let store = TestStore::new("llm-api-personas-default-field");
        let (path, _) = field(
            save(&store.1, None, "c9", vec![card("", "甲", "内容")])
                .expect_err("不在列表里的默认卡"),
        );
        assert_eq!(path, "llm.personas.default_id");
    }

    fn save_builtin(
        store: &crate::storage::Store,
        expected: Option<u64>,
        default_id: &str,
        cards: Vec<CardUpdate>,
        builtin: Option<(&str, &str)>,
        clear: bool,
    ) -> Result<Value, RelayError> {
        apply_personas(
            store,
            PersonasUpdate {
                builtin: builtin.map(|(name, content)| card(BUILTIN_ID, name, content)),
                clear_builtin: clear,
                expected_revision: expected,
                default_id: default_id.to_string(),
                cards,
            },
        )
    }

    #[test]
    fn the_shipped_card_can_be_overwritten_and_cleared_again() {
        let store = TestStore::new("llm-api-personas-override");
        let view = save_builtin(
            &store.1,
            None,
            "",
            Vec::new(),
            Some(("大肥鱼", "你是这个群的直播助手")),
            false,
        )
        .expect("保存覆盖");
        // The override travels in `builtin` and never shows up as a card: the
        // panel's list is the operator's own cards, not the shipped one.
        assert_eq!(view["builtin"]["overridden"], true);
        assert_eq!(view["builtin"]["content"], "你是这个群的直播助手");
        assert_eq!(view["cards"].as_array().map(Vec::len), Some(0));
        // An empty default means the shipped card, so the override is what the
        // reply path reads without the operator introducing it.
        assert_eq!(
            store::default_card(&store.1).unwrap(),
            "你是这个群的直播助手"
        );

        let view = save_builtin(&store.1, None, "", Vec::new(), None, true).expect("恢复默认");
        assert_eq!(view["builtin"]["overridden"], false);
        assert_eq!(view["builtin"]["content"], crate::notify::llm::prompt::DEFAULT_PERSONA);
        assert_eq!(store::default_card(&store.1).unwrap(), "");
    }

    #[test]
    fn saving_the_cards_alone_keeps_the_override() {
        let store = TestStore::new("llm-api-personas-override-kept");
        save_builtin(
            &store.1,
            None,
            "",
            Vec::new(),
            Some(("甲", "覆盖版")),
            false,
        )
        .unwrap();
        let view = save(&store.1, None, "", vec![card("", "乙", "自己的卡")]).expect("只存卡");
        assert_eq!(view["builtin"]["overridden"], true);
        assert_eq!(view["builtin"]["content"], "覆盖版");
        assert_eq!(view["cards"][0]["name"], "乙");
    }

    #[test]
    fn the_shipped_card_can_be_the_chosen_default() {
        let store = TestStore::new("llm-api-personas-builtin-default");
        save_builtin(
            &store.1,
            None,
            "",
            Vec::new(),
            Some(("甲", "覆盖版")),
            false,
        )
        .unwrap();
        let view = save(&store.1, None, "builtin", Vec::new()).expect("默认用内置卡");
        assert_eq!(view["default_id"], "builtin");
        assert_eq!(store::default_card(&store.1).unwrap(), "覆盖版");
        // And with no override at all it still reads as "ship it".
        let empty = TestStore::new("llm-api-personas-builtin-default-empty");
        save(&empty.1, None, "builtin", Vec::new()).expect("没有覆盖也能选内置卡");
        assert_eq!(store::default_card(&empty.1).unwrap(), "");
    }

    #[test]
    fn a_panel_that_sends_the_shipped_card_among_the_cards_still_overrides_it() {
        let store = TestStore::new("llm-api-personas-override-in-cards");
        let view = save(&store.1, None, "", vec![card(BUILTIN_ID, "甲", "覆盖版")])
            .expect("旧面板把内置卡塞进 cards");
        assert_eq!(view["builtin"]["overridden"], true);
        assert_eq!(view["builtin"]["content"], "覆盖版");
        assert_eq!(view["cards"].as_array().map(Vec::len), Some(0));
    }

    #[test]
    fn a_repeated_id_is_refused_instead_of_making_the_handle_ambiguous() {
        let store = TestStore::new("llm-api-personas-dup");
        let view = save(&store.1, None, "", vec![card("", "甲", "一")]).unwrap();
        let id = view["cards"][0]["id"].as_str().unwrap().to_string();
        let (path, _) = field(
            save(
                &store.1,
                None,
                "",
                vec![card(&id, "甲", "一"), card(&id, "乙", "二")],
            )
            .expect_err("重复 id"),
        );
        assert_eq!(path, "llm.personas.cards");
    }

    #[test]
    fn deleting_the_default_card_leaves_no_dangling_default() {
        let store = TestStore::new("llm-api-personas-delete-default");
        let view = save(&store.1, None, "", vec![card("", "甲", "第一张")]).unwrap();
        let id = view["cards"][0]["id"].as_str().unwrap().to_string();
        let view = save(&store.1, None, &id, vec![card(&id, "甲", "第一张")]).unwrap();
        assert_eq!(view["default_id"], id);

        // The panel deletes the card by simply not sending it again.
        let view = save(&store.1, None, "", vec![]).unwrap();
        assert_eq!(view["cards"].as_array().unwrap().len(), 0);
        assert_eq!(view["default_id"], "");
        assert_eq!(store::default_card(&store.1).unwrap(), "");
    }

    #[test]
    fn a_card_too_long_or_too_numerous_is_refused_before_anything_is_written() {
        let store = TestStore::new("llm-api-personas-limits");
        let long = "字".repeat(crate::notify::config::LLM_CARD_CONTENT_MAX + 1);
        let (path, _) =
            field(save(&store.1, None, "", vec![card("", "甲", &long)]).expect_err("太长"));
        assert_eq!(path, "llm.personas.cards");

        let many: Vec<CardUpdate> = (0..=crate::notify::config::LLM_MAX_CARDS)
            .map(|index| card("", &format!("卡{index}"), "内容"))
            .collect();
        let (path, _) = field(save(&store.1, None, "", many).expect_err("太多"));
        assert_eq!(path, "llm.personas.cards");
        assert_eq!(store::load_personas(&store.1).unwrap().0.cards.len(), 0);
    }

    use super::*;
    use crate::notify::test_support::TestStore;

    fn provider_card(
        id: &str,
        name: &str,
        base_url: &str,
        api_key: Option<&str>,
    ) -> ProviderUpdate {
        ProviderUpdate {
            id: id.to_string(),
            name: name.to_string(),
            base_url: base_url.to_string(),
            api_key: api_key.map(str::to_string),
            protocol: crate::notify::config::Protocol::ChatCompletions,
            auth: crate::notify::config::Auth::Auto,
            thinking_format: crate::notify::config::ThinkingFormat::Auto,
            models: Vec::new(),
        }
    }

    fn update(providers: Vec<ProviderUpdate>) -> ProvidersUpdate {
        ProvidersUpdate {
            expected_revision: None,
            expected_secret_revision: None,
            providers,
        }
    }

    fn model(id: &str) -> ModelUpdate {
        ModelUpdate {
            id: id.to_string(),
            name: String::new(),
            vision: false,
            context_window: 0,
            max_tokens: 512,
            reasoning: String::new(),
            efforts: Vec::new(),
        }
    }

    #[test]
    fn a_saved_provider_round_trips_and_the_reply_never_carries_the_key() {
        let store = TestStore::new("llm-api-providers");
        let mut body = update(vec![provider_card(
            "",
            "DeepSeek",
            "https://api.deepseek.com",
            Some("sk-marker-value"),
        )]);
        let view = apply_providers(&store.1, &mut body).expect("第一次保存");

        let text = serde_json::to_string(&view).unwrap();
        assert!(
            !text.contains("sk-marker-value"),
            "响应里不能有 Key：{text}"
        );
        assert_eq!(view["providers"][0]["id"], "p1", "新行由服务端发号");
        assert_eq!(view["providers"][0]["name"], "DeepSeek");
        assert_eq!(
            view["providers"][0]["base_url"], "https://api.deepseek.com",
            "地址要回显，面板得能编辑它"
        );
        assert_eq!(view["providers"][0]["api_key_set"], true);
        // The store's revision counter is global, so the exact number is not
        // the point — that it moved, and that the record agrees, is.
        assert!(view["secret_revision"].as_u64().unwrap() > 0);
        let (_, revision) = store::load_llm_providers(&store.1).unwrap();
        assert_eq!(view["secret_revision"].as_u64(), revision);

        let (stored, _) = store::load_llm_providers(&store.1).unwrap();
        assert_eq!(stored[0].id, "p1");
        assert_eq!(stored[0].api_key.to_string(), "sk-marker-value");
    }

    #[test]
    fn an_omitted_key_keeps_the_stored_one_while_the_url_changes() {
        let store = TestStore::new("llm-api-providers-keep");
        apply_providers(
            &store.1,
            &mut update(vec![provider_card(
                "",
                "A",
                "https://a.example.com",
                Some("sk-keep"),
            )]),
        )
        .expect("第一次保存");
        // The panel edits the address only; the key field is absent.
        apply_providers(
            &store.1,
            &mut update(vec![provider_card(
                "p1",
                "A",
                "https://b.example.com",
                None,
            )]),
        )
        .expect("第二次保存");
        let (stored, _) = store::load_llm_providers(&store.1).unwrap();
        assert_eq!(stored[0].base_url, "https://b.example.com");
        assert_eq!(stored[0].api_key.to_string(), "sk-keep");
    }

    #[test]
    fn an_empty_key_clears_the_stored_one() {
        let store = TestStore::new("llm-api-providers-clear");
        apply_providers(
            &store.1,
            &mut update(vec![provider_card(
                "",
                "A",
                "https://a.example.com",
                Some("sk-a"),
            )]),
        )
        .expect("第一次保存");
        let view = apply_providers(
            &store.1,
            &mut update(vec![provider_card(
                "p1",
                "A",
                "https://a.example.com",
                Some(""),
            )]),
        )
        .expect("清空 Key");
        assert_eq!(view["providers"][0]["api_key_set"], false);
        let (stored, _) = store::load_llm_providers(&store.1).unwrap();
        assert!(stored[0].api_key.is_empty());
        assert_eq!(stored[0].base_url, "https://a.example.com", "地址留着");
    }

    #[test]
    fn a_deleted_row_takes_its_key_with_it_and_does_not_hand_it_to_the_next() {
        let store = TestStore::new("llm-api-providers-delete");
        apply_providers(
            &store.1,
            &mut update(vec![
                provider_card("", "A", "https://a.example.com", Some("sk-a")),
                provider_card("", "B", "https://b.example.com", Some("sk-b")),
            ]),
        )
        .expect("两次保存");
        // Deleting the first card: the panel now sends only B.
        let view = apply_providers(
            &store.1,
            &mut update(vec![provider_card(
                "p2",
                "B",
                "https://b.example.com",
                None,
            )]),
        )
        .expect("删掉第一张");
        assert_eq!(view["providers"][0]["id"], "p2");
        assert_eq!(view["providers"][0]["api_key_set"], true);
        let (stored, _) = store::load_llm_providers(&store.1).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].id, "p2");
        assert_eq!(stored[0].api_key.to_string(), "sk-b");
        let (cfg, _) = store::load_config(&store.1).unwrap();
        assert_eq!(cfg.llm.providers.len(), 1);
        assert_eq!(cfg.llm.providers[0].id, "p2");
    }

    #[test]
    fn a_new_card_never_reuses_a_deleted_id() {
        // Reuse would pair the new card with the deleted card's stored address
        // and key, which is a credential transplant by another name.
        let store = TestStore::new("llm-api-providers-id");
        apply_providers(
            &store.1,
            &mut update(vec![provider_card(
                "",
                "A",
                "https://a.example.com",
                Some("sk-a"),
            )]),
        )
        .expect("第一次保存");
        let view = apply_providers(
            &store.1,
            &mut update(vec![provider_card("", "B", "https://b.example.com", None)]),
        )
        .expect("换一张");
        assert_eq!(view["providers"][0]["id"], "p2");
        assert_eq!(view["providers"][0]["api_key_set"], false);
    }

    #[test]
    fn the_same_id_twice_is_refused_rather_than_duplicated() {
        let store = TestStore::new("llm-api-providers-dupe");
        apply_providers(
            &store.1,
            &mut update(vec![provider_card(
                "",
                "A",
                "https://a.example.com",
                Some("sk-a"),
            )]),
        )
        .expect("第一次保存");
        match apply_providers(
            &store.1,
            &mut update(vec![
                provider_card("p1", "A", "https://a.example.com", None),
                provider_card("p1", "B", "https://b.example.com", Some("sk-b")),
            ]),
        )
        .unwrap_err()
        {
            RelayError::Invalid(field, _) => assert_eq!(field, "llm.providers"),
            _ => panic!("重复 id 应当是 400"),
        }
        let (stored, _) = store::load_llm_providers(&store.1).unwrap();
        assert_eq!(stored.len(), 1, "拒绝就是不写");
    }

    #[test]
    fn a_row_replacing_a_deleted_one_cannot_take_its_id_in_the_same_request() {
        // Delete p1 and add a new card in one save: the new card is empty, so
        // if it were given `p1` it would inherit the deleted card's address and
        // key — a credential transplant.
        let store = TestStore::new("llm-api-providers-replace");
        apply_providers(
            &store.1,
            &mut update(vec![provider_card(
                "",
                "A",
                "https://a.example.com",
                Some("sk-a"),
            )]),
        )
        .expect("第一次保存");
        let view = apply_providers(
            &store.1,
            &mut update(vec![
                provider_card("", "B", "https://b.example.com", None),
                provider_card("", "C", "https://c.example.com", None),
            ]),
        )
        .expect("换两张");
        assert_eq!(view["providers"][0]["id"], "p2");
        assert_eq!(view["providers"][1]["id"], "p3");
        assert_eq!(view["providers"][0]["api_key_set"], false);
        let (stored, _) = store::load_llm_providers(&store.1).unwrap();
        assert_eq!(stored.len(), 2, "p1 的密钥跟着它一起走了");
        assert!(stored.iter().all(|secret| secret.id != "p1"));
    }

    #[test]
    fn a_stale_config_revision_is_refused_and_nothing_is_written() {
        let store = TestStore::new("llm-api-providers-cas");
        apply_providers(
            &store.1,
            &mut update(vec![provider_card(
                "",
                "A",
                "https://a.example.com",
                Some("sk-one"),
            )]),
        )
        .expect("第一次保存");
        let mut stale = update(vec![provider_card(
            "p1",
            "A",
            "https://evil.example.com",
            Some("sk-two"),
        )]);
        stale.expected_revision = Some(0);
        let error = apply_providers(&store.1, &mut stale).unwrap_err();
        match error {
            RelayError::Refused(refusal) => assert_eq!(refusal.code(), "revision_conflict"),
            RelayError::Status(..) | RelayError::Invalid(..) | RelayError::Committed(_) => {
                panic!("应当拒绝，而不是状态错误")
            }
        }
        let (cfg, _) = store::load_config(&store.1).unwrap();
        assert_eq!(cfg.llm.providers[0].name, "A");
        let (stored, _) = store::load_llm_providers(&store.1).unwrap();
        assert_eq!(stored[0].api_key.to_string(), "sk-one", "旧 Key 不能被覆盖");
    }

    #[test]
    fn saving_providers_never_disturbs_the_app_secret() {
        // Both live in `notify-secrets`; a provider write must not clear the QQ
        // half, which is the failure mode the record-level test exists for.
        let store = TestStore::new("llm-api-providers-appsecret");
        store::save_secret(&store.1, Some("app-secret-marker"), None).expect("写入 AppSecret");
        apply_providers(
            &store.1,
            &mut update(vec![provider_card(
                "",
                "A",
                "https://a.example.com",
                Some("sk-a"),
            )]),
        )
        .expect("保存提供商");
        let (secret, _) = store::load_secret(&store.1).unwrap();
        assert_eq!(
            secret.map(|s| s.expose().to_string()).as_deref(),
            Some("app-secret-marker")
        );
    }

    #[test]
    fn a_plain_http_address_is_refused_as_a_field_error() {
        let store = TestStore::new("llm-api-providers-url");
        let error = apply_providers(
            &store.1,
            &mut update(vec![provider_card(
                "",
                "A",
                "http://not-loopback.example",
                Some("sk"),
            )]),
        )
        .unwrap_err();
        match error {
            RelayError::Invalid(field, message) => {
                assert_eq!(field, "llm.providers");
                assert!(message.contains("https"), "{message}");
            }
            RelayError::Refused(_) | RelayError::Status(..) | RelayError::Committed(_) => panic!("地址不合法应当是 400"),
        }
        assert!(store::load_llm_providers(&store.1).unwrap().0.is_empty());
        assert!(store::load_config(&store.1)
            .unwrap()
            .0
            .llm
            .providers
            .is_empty());
    }

    #[test]
    fn more_providers_than_the_limit_are_refused_before_anything_is_written() {
        let store = TestStore::new("llm-api-providers-limit");
        let many: Vec<ProviderUpdate> = (0..=LLM_MAX_PROVIDERS)
            .map(|index| {
                provider_card(
                    "",
                    "A",
                    &format!("https://a{index}.example.com"),
                    Some("sk"),
                )
            })
            .collect();
        let error = apply_providers(&store.1, &mut update(many)).unwrap_err();
        match error {
            RelayError::Invalid(_, message) => {
                assert!(
                    message.contains(&LLM_MAX_PROVIDERS.to_string()),
                    "{message}"
                )
            }
            _ => panic!("超过上限应当是 400"),
        }
        assert!(store::load_llm_providers(&store.1).unwrap().0.is_empty());
    }

    #[test]
    fn models_and_their_efforts_survive_the_round_trip() {
        let store = TestStore::new("llm-api-providers-models");
        let mut entry = provider_card("", "A", "https://a.example.com", Some("sk"));
        entry.models = vec![ModelUpdate {
            id: "deepseek-v4".to_string(),
            name: "V4".to_string(),
            vision: true,
            context_window: 128_000,
            max_tokens: 8192,
            reasoning: "high".to_string(),
            efforts: vec![
                EffortUpdate {
                    id: "high".to_string(),
                    kind: "level".to_string(),
                    value: json!("high"),
                },
                EffortUpdate {
                    id: "long".to_string(),
                    kind: "budget".to_string(),
                    value: json!(32000),
                },
                EffortUpdate {
                    id: "off".to_string(),
                    kind: "off".to_string(),
                    value: Value::Null,
                },
            ],
        }];
        let view = apply_providers(&store.1, &mut update(vec![entry])).expect("保存模型目录");
        let model = &view["providers"][0]["models"][0];
        assert_eq!(model["id"], "deepseek-v4");
        assert_eq!(model["vision"], true);
        assert_eq!(model["efforts"][0]["kind"], "level");
        assert_eq!(model["efforts"][0]["value"], "high");
        assert_eq!(model["efforts"][1]["kind"], "budget");
        assert_eq!(model["efforts"][1]["value"], 32000);
        assert_eq!(model["efforts"][2]["kind"], "off");
    }

    #[test]
    fn an_unknown_effort_kind_is_a_field_error() {
        let store = TestStore::new("llm-api-providers-effort");
        let mut entry = provider_card("", "A", "https://a.example.com", Some("sk"));
        entry.models = vec![ModelUpdate {
            efforts: vec![EffortUpdate {
                id: "x".to_string(),
                kind: "turbo".to_string(),
                value: json!("y"),
            }],
            ..model("m")
        }];
        match apply_providers(&store.1, &mut update(vec![entry])).unwrap_err() {
            RelayError::Invalid(field, _) => assert_eq!(field, "llm.providers"),
            _ => panic!("未知档位应当是 400"),
        }
    }

    #[test]
    fn deleting_one_groups_memory_leaves_the_others() {
        let store = TestStore::new("llm-api-memory");
        let episodes = vec![
            memory::Episode {
                local_id: 7,
                text: "七号群\n聊过这个".to_string(),
                at: 1,
                ..memory::Episode::default()
            },
            memory::Episode {
                local_id: 9,
                text: "九号群\n也聊过".to_string(),
                at: 2,
                ..memory::Episode::default()
            },
        ];
        memory::save_episodes(&store.1, &episodes).expect("写入情景");
        let revision = apply_memory_delete(&store.1, Some(7)).expect("删七号群");
        assert!(revision > 0);
        let left = memory::load_episodes(&store.1).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].local_id, 9, "别的群不能被牵连");

        let revision = apply_memory_delete(&store.1, None).expect("清空全部");
        assert!(revision > 0);
        assert!(memory::load_episodes(&store.1).unwrap().is_empty());
    }

    #[test]
    fn clearing_an_already_empty_record_is_not_a_write() {
        let store = TestStore::new("llm-api-empty");
        assert_eq!(
            apply_memory_delete(&store.1, None).expect("空记录"),
            0,
            "没有可删的就不写记录"
        );
        assert_eq!(apply_memory_delete(&store.1, Some(7)).expect("空记录"), 0);
    }

    #[test]
    fn the_memory_view_labels_each_row_with_its_group_name() {
        let store = TestStore::new("llm-api-memory-view");
        memory::save_episodes(
            &store.1,
            &[
                memory::Episode {
                    local_id: 7,
                    text: "七号群\n聊过这个".to_string(),
                    at: 1,
                    ..memory::Episode::default()
                },
                memory::Episode {
                    local_id: 11,
                    text: "被踢的群\n还在记录里".to_string(),
                    at: 2,
                    ..memory::Episode::default()
                },
            ],
        )
        .expect("写入情景");
        let names = std::collections::HashMap::from([(7u32, "某某群".to_string())]);
        let view = memory_view(&store.1, &names);
        let rows = view.as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["group"], "某某群");
        assert_eq!(rows[1]["group"], "", "名册里没有的群留空，但行还在");
        assert_eq!(rows[1]["local_id"], 11);
        assert!(rows
            .iter()
            .all(|row| row.get("entry_id").is_none() && row.get("entry_revision").is_none()));
    }

    #[test]
    fn the_view_shows_flags_and_the_address_but_never_the_key() {
        let cfg = crate::notify::config::LlmConfig {
            providers: vec![crate::notify::config::Provider {
                id: "p1".to_string(),
                name: String::new(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let secrets = [LlmProvider::new(
            "p1",
            "https://a.example.com",
            "sk-secret-marker",
        )];
        let view = serde_json::to_string(&providers_view(&cfg, &secrets)).unwrap();
        assert!(!view.contains("sk-secret-marker"), "{view}");
        assert!(view.contains("\"api_key_set\":true"), "{view}");
        assert!(view.contains("a.example.com"), "地址要看得见：{view}");
        assert!(
            view.contains("\"name\":\"a.example.com\""),
            "空名字回落成主机名"
        );
    }

    #[test]
    fn a_wipe_leaves_no_key_in_the_request() {
        let mut body = ProvidersUpdate {
            expected_revision: Some(1),
            expected_secret_revision: Some(1),
            providers: vec![provider_card(
                "p1",
                "A",
                "https://a.example.com",
                Some("sk-marker"),
            )],
        };
        body.wipe();
        assert_eq!(body.providers[0].api_key.as_deref(), Some(""));
        assert!(body.providers[0].base_url.is_empty());
    }

    #[test]
    fn landed_compares_ids_and_presence_not_secret_values() {
        let a = LlmProvider::new("p1", "https://a.example.com", "sk-one");
        let same = LlmProvider::new("p1", "https://a.example.com", "sk-two");
        let other_id = LlmProvider::new("p2", "https://a.example.com", "sk-one");
        let missing = LlmProvider::new("p1", "https://a.example.com", "");
        assert!(landed(std::slice::from_ref(&a), &[same]));
        assert!(!landed(std::slice::from_ref(&a), &[other_id]));
        assert!(!landed(std::slice::from_ref(&a), &[missing]));
        assert!(!landed(&[a], &[]));
    }

    #[test]
    fn the_member_view_names_the_group_and_never_the_openid() {
        let store = TestStore::new("llm-api-members");
        memory::save_member(
            &store.1,
            7,
            "openid-of-someone",
            "阿草",
            "常来，爱吐槽",
            100,
        )
        .expect("写入档案");
        let names = std::collections::HashMap::from([(7u32, "落日飞车".to_string())]);

        let view = member_view(&store.1, &names);
        let rows = view.as_array().expect("数组");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["group"], "落日飞车");
        assert_eq!(rows[0]["label"], "阿草");
        assert_eq!(rows[0]["facts"], "常来，爱吐槽");
        assert_eq!(rows[0]["local_id"], 7);
        assert!(
            !view.to_string().contains("openid-of-someone"),
            "面板只认加盐后的键，openid 不出现在任何响应里"
        );

        // 群名丢了也要有一行，否则面板会把档案整片吞掉。
        let orphan = member_view(&store.1, &std::collections::HashMap::new());
        assert_eq!(orphan[0]["group"], "");
        assert_eq!(orphan[0]["key"], rows[0]["key"]);
    }

    #[tokio::test]
    async fn member_name_api_uses_name_revision_and_keeps_duplicate_people_separate() {
        use axum::{body::Body, http::Request, routing::post, Router};
        use tower::ServiceExt;
        let temporary = TestStore::new("member-name-api-cas");
        for identity in ["first-person", "second-person"] {
            memory::observe_member(
                &temporary.1,
                1,
                identity,
                memory::ObservedName::new("同名成员", memory::names::NameSource::QqNickname, 10)
                    .unwrap(),
                Arc::new(|| true),
            )
            .unwrap();
        }
        let rows = memory::load_members(&temporary.1).unwrap();
        let target = &rows[0];
        let auth = AuthState::open(Arc::clone(&temporary.1), None).unwrap();
        let app = Router::new()
            .route("/", post(update_llm_member_name))
            .layer(Extension(auth))
            .layer(Extension(AuthGeneration(None)));
        let request = |revision| {
            Request::post("/")
            .header("content-type", "application/json").header("host", "127.0.0.1").header("origin", "http://127.0.0.1")
            .body(Body::from(serde_json::to_vec(&json!({"local_id":1,"key":target.key,"name":"人工偏好称呼","expected_revision":revision})).unwrap())).unwrap()
        };
        let response = app
            .clone()
            .oneshot(request(target.names.revision))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let response = app.oneshot(request(target.names.revision)).await.unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let view = member_view(&temporary.1, &std::collections::HashMap::new());
        let rows = view.as_array().unwrap();
        assert_eq!(
            rows.iter()
                .filter(|row| row["display_name"] == "人工偏好称呼")
                .count(),
            1
        );
        assert_eq!(
            rows.iter()
                .filter(|row| row["display_name"] == "同名成员")
                .count(),
            1
        );
        assert_eq!(
            rows.iter().find(|row| row["key"] == target.key).unwrap()["names"]["revision"],
            target.names.revision + 1
        );
    }

    #[tokio::test]
    async fn learned_memory_projection_merges_identity_and_deletes_only_the_cas_target() {
        use crate::notify::llm::learning::{self, Audience, Domain, Kind, Origin};
        use axum::{body::Body, http::Request, routing::delete, Router};
        use tower::ServiceExt;
        let temporary = TestStore::new("learned-memory-panel-api");
        for identity in ["qq-person", "bili-person"] {
            memory::observe_member(
                &temporary.1,
                1,
                identity,
                memory::ObservedName::new("同名", memory::names::NameSource::QqNickname, 10)
                    .unwrap(),
                Arc::new(|| true),
            )
            .unwrap();
        }
        let members = memory::load_members(&temporary.1).unwrap();
        let domain = Domain::QqGroup {
            local_id: 1,
            binding: "a".repeat(64),
        };
        let origin = Origin::QqGroup {
            local_id: 1,
            binding: "a".repeat(64),
        };
        let saved_origin = origin.clone();
        temporary
            .1
            .transaction(move |transaction| {
                let mut record = transaction.read("notify-llm-memory")?.unwrap().value;
                for member in record["members"].as_array_mut().unwrap() {
                    member["origin"] = json!(saved_origin);
                }
                transaction.write("notify-llm-memory", record)
            })
            .unwrap();
        let evidence = learning::Evidence {
            id: "e1".into(),
            source: learning::Source::Runtime {
                reference: "fixture_event".into(),
                subject: "fixture_subject".into(),
            },
            audience: Audience::Global,
            public_topic: true,
            observed_at: crate::storage::now(),
            occurred_at: None,
            excerpt: "测试依据".into(),
        };
        let mut member_evidence = evidence.clone();
        member_evidence.id = "e2".into();
        member_evidence.source = learning::Source::Runtime {
            reference: "fixture_member_event".into(),
            subject: "fixture_subject".into(),
        };
        let values = [
            learning::Value {
                kind: Kind::Episode,
                topic: "APEX".into(),
                predicate: "活动".into(),
                text: "本群新学到的事件".into(),
                context: String::new(),
                audience: Audience::Community {
                    domain: domain.clone(),
                },
                status: learning::Status::Observed,
                evidence_ids: vec!["e1".into()],
                valid_from: None,
                expires_at: None,
            },
            learning::Value {
                kind: Kind::MemberNote,
                topic: "成员偏好".into(),
                predicate: "备注".into(),
                text: "只属于第一位成员的学习备注".into(),
                context: String::new(),
                audience: Audience::Member {
                    domain: domain.clone(),
                    origin: origin.clone(),
                    key: members[0].key.clone(),
                },
                status: learning::Status::Observed,
                evidence_ids: vec!["e2".into()],
                valid_from: None,
                expires_at: None,
            },
        ];
        let batch = learning::freeze(
            &temporary.1,
            learning::BatchDraft {
                id: "lb_panel_projection".into(),
                usage_batch_id: None,
                captured_at: crate::storage::now(),
                guard: learning::Guard {
                    domain: domain.clone(),
                    source: origin,
                    deletion_generation: 0,
                    memory_generation: 0,
                    link_generation: 0,
                    permission_generation: "test_permissions".into(),
                    retirement_epoch: 0,
                },
                cursor: 1,
                evidence: vec![evidence, member_evidence],
                candidates: values
                    .iter()
                    .cloned()
                    .map(|value| learning::Candidate {
                        target_id: None,
                        expected_revision: 0,
                        before: None,
                        value,
                    })
                    .collect(),
                usage: Default::default(),
            },
        )
        .unwrap();
        learning::commit(&temporary.1, &batch.draft.id, &batch.draft.guard).unwrap();
        let names = std::collections::HashMap::from([(1, "示例群".into())]);
        let (episodes, profiles, _) = long_memory_view(&temporary.1, &names);
        assert_eq!(episodes.as_array().unwrap().len(), 1);
        assert_eq!(profiles.as_array().unwrap().len(), 2);
        assert_eq!(
            profiles
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row["facts"].as_str().unwrap().contains("学习备注"))
                .count(),
            1
        );
        assert_eq!(
            profiles
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["key"] == members[0].key)
                .unwrap()["display_name"],
            "同名"
        );
        let row = &episodes[0];
        let projected_entry = learning::entry(&temporary.1, &values[0].identity()).unwrap();
        assert_eq!(row["entry_id"], projected_entry.id);
        assert_eq!(row["entry_revision"], projected_entry.revision);
        assert_eq!(row["topic"], projected_entry.value.topic);
        assert_eq!(row["audience"], json!(projected_entry.value.audience));
        let path=format!("/?local_id=1&id={}&expected_revision={}&expected_generation={}&expected_knowledge_receipt={}",row["id"].as_str().unwrap(),row["memory_revision"],row["memory_generation"],row["knowledge_receipt"].as_str().unwrap());
        let auth = AuthState::open(Arc::clone(&temporary.1), None).unwrap();
        let app = Router::new()
            .route("/", delete(delete_llm_memory))
            .layer(Extension(auth))
            .layer(Extension(AuthGeneration(None)));
        let request = || {
            Request::delete(&path)
                .header("host", "127.0.0.1")
                .header("origin", "http://127.0.0.1")
                .body(Body::empty())
                .unwrap()
        };
        learning::mark_reviewed_guarded(&temporary.1, &batch.change_id(0), &|| true).unwrap();
        assert_eq!(
            app.clone().oneshot(request()).await.unwrap().status(),
            StatusCode::CONFLICT
        );
        let (refreshed, _, _) = long_memory_view(&temporary.1, &names);
        assert_eq!(refreshed[0]["memory_revision"], row["memory_revision"]);
        let path=format!("/?local_id=1&id={}&expected_revision={}&expected_generation={}&expected_knowledge_receipt={}",refreshed[0]["id"].as_str().unwrap(),refreshed[0]["memory_revision"],refreshed[0]["memory_generation"],refreshed[0]["knowledge_receipt"].as_str().unwrap());
        let request = || {
            Request::delete(&path)
                .header("host", "127.0.0.1")
                .header("origin", "http://127.0.0.1")
                .body(Body::empty())
                .unwrap()
        };
        assert_eq!(
            app.clone().oneshot(request()).await.unwrap().status(),
            StatusCode::OK
        );
        assert_eq!(
            app.oneshot(request()).await.unwrap().status(),
            StatusCode::CONFLICT
        );
        let (episodes, profiles, _) = long_memory_view(&temporary.1, &names);
        assert!(episodes.as_array().unwrap().is_empty());
        assert_eq!(profiles.as_array().unwrap().len(), 2);
        assert!(profiles
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["facts"].as_str().unwrap().contains("学习备注")));

        let other_domain = Domain::QqGroup {
            local_id: 1,
            binding: "b".repeat(64),
        };
        let other_origin = Origin::QqGroup {
            local_id: 1,
            binding: "b".repeat(64),
        };
        let mut other_value = values[1].clone();
        other_value.audience = Audience::Member {
            domain: other_domain.clone(),
            origin: other_origin.clone(),
            key: members[0].key.clone(),
        };
        other_value.text = "另一绑定的独立备注".into();
        let mut draft = batch.draft.clone();
        draft.id = "lb_panel_other_binding".into();
        draft.guard.domain = other_domain;
        draft.guard.source = other_origin;
        draft.guard.memory_generation = memory::panel_snapshot(&temporary.1).unwrap().generation;
        draft.evidence.retain(|evidence| evidence.id == "e2");
        draft.evidence[0].source = learning::Source::Runtime {
            reference: "other_binding_event".into(),
            subject: "fixture_subject".into(),
        };
        draft.candidates = vec![learning::Candidate {
            target_id: None,
            expected_revision: 0,
            before: None,
            value: other_value,
        }];
        let other_batch = learning::freeze(&temporary.1, draft).unwrap();
        learning::commit(
            &temporary.1,
            &other_batch.draft.id,
            &other_batch.draft.guard,
        )
        .unwrap();
        let (_, profiles, _) = long_memory_view(&temporary.1, &names);
        assert_eq!(profiles.as_array().unwrap().len(), 3);
        let orphan = profiles
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["facts"] == "另一绑定的独立备注")
            .unwrap();
        assert_eq!(orphan["name_editable"], false);
        assert_ne!(orphan["display_name"], "同名");
        assert_eq!(orphan["selection"]["legacy"], false);
        let mut url = reqwest::Url::parse("http://127.0.0.1/").unwrap();
        url.query_pairs_mut()
            .append_pair("local_id", "1")
            .append_pair("key", orphan["key"].as_str().unwrap())
            .append_pair("expected_revision", &orphan["memory_revision"].to_string())
            .append_pair(
                "expected_generation",
                &orphan["memory_generation"].to_string(),
            )
            .append_pair(
                "expected_knowledge_receipt",
                orphan["knowledge_receipt"].as_str().unwrap(),
            )
            .append_pair("selection", &orphan["selection"].to_string());
        let path = format!("/?{}", url.query().unwrap());
        let auth = AuthState::open(Arc::clone(&temporary.1), None).unwrap();
        let app = Router::new()
            .route("/", delete(delete_llm_member))
            .layer(Extension(auth))
            .layer(Extension(AuthGeneration(None)));
        let request = || {
            Request::delete(&path)
                .header("host", "127.0.0.1")
                .header("origin", "http://127.0.0.1")
                .body(Body::empty())
                .unwrap()
        };
        assert_eq!(
            app.clone().oneshot(request()).await.unwrap().status(),
            StatusCode::OK
        );
        assert_eq!(
            app.oneshot(request()).await.unwrap().status(),
            StatusCode::CONFLICT
        );
        let (_, profiles, _) = long_memory_view(&temporary.1, &names);
        assert_eq!(profiles.as_array().unwrap().len(), 2);
        assert!(profiles
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["facts"].as_str().unwrap().contains("学习备注")));
    }
}

#[cfg(test)]
mod search_tests {
    use super::*;
    use crate::notify::test_support::TestStore;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn body(mode: Option<&str>, key: Option<&str>) -> Value {
        let mut body = json!({
            "enabled": true,
            "active_id": "s1",
            "max_uses": 2,
            "providers": [{"id": "s1", "kind": "brave", "enabled": true}],
        });
        if let Some(mode) = mode {
            body["mode"] = json!(mode);
        }
        if let Some(key) = key {
            body["providers"][0]["api_key"] = json!(key);
        }
        body
    }

    fn save(store: &crate::storage::Store, body: Value) -> Result<Value, RelayError> {
        apply_search(store, &mut serde_json::from_value(body).unwrap())
    }

    #[test]
    fn search_modes_round_trip_and_omitted_mode_and_keys_preserve_saved_values() {
        let store = TestStore::new("llm-search-mode");
        let old = save(&store.1, body(None, Some("synthetic-search-key"))).unwrap();
        assert_eq!(old["search"]["mode"], "priority");
        let aggregate = save(&store.1, body(Some("aggregate"), None)).unwrap();
        assert_eq!(aggregate["search"]["mode"], "aggregate");
        assert_eq!(aggregate["search"]["providers"][0]["key_set"], true);
        let omitted = save(&store.1, body(None, None)).unwrap();
        assert_eq!(omitted["search"]["mode"], "aggregate");
        let (saved, _) = store::load_config(&store.1).unwrap();
        let (keys, _) = store::load_llm_search_keys(&store.1).unwrap();
        assert_eq!(saved.llm.search.mode, SearchMode::Aggregate);
        assert_eq!(keys["s1"].as_str(), "synthetic-search-key");
        assert_eq!(search_view(&saved.llm.search, &keys), omitted["search"]);
        assert!(!omitted.to_string().contains("synthetic-search-key"));

        save(&store.1, body(None, Some("synthetic-replacement"))).unwrap();
        assert_eq!(
            store::load_llm_search_keys(&store.1).unwrap().0["s1"].as_str(),
            "synthetic-replacement"
        );
        let cleared = save(&store.1, body(None, Some(""))).unwrap();
        assert_eq!(cleared["search"]["providers"][0]["key_set"], false);
        assert_eq!(cleared["search"]["mode"], "aggregate");
        assert!(store::load_llm_search_keys(&store.1).unwrap().0.is_empty());
        let priority = save(&store.1, body(Some("priority"), None)).unwrap();
        assert_eq!(priority["search"]["mode"], "priority");
        assert_eq!(
            store::load_config(&store.1).unwrap().0.llm.search.mode,
            SearchMode::Priority
        );
    }

    #[test]
    fn search_mode_and_key_changes_are_atomic_on_config_and_secret_conflicts() {
        let store = TestStore::new("llm-search-mode-conflict");
        let before = save(
            &store.1,
            body(Some("aggregate"), Some("synthetic-original")),
        )
        .unwrap();
        for stale_field in ["expected_revision", "expected_secret_revision"] {
            let mut request = body(Some("priority"), Some("synthetic-uncommitted"));
            request["expected_revision"] = before["revision"].clone();
            request["expected_secret_revision"] = before["secret_revision"].clone();
            request[stale_field] = json!(0);
            let error = save(&store.1, request).unwrap_err();
            assert!(
                matches!(error, RelayError::Refused(ref refusal) if refusal.code() == "revision_conflict")
            );
            let (cfg, _) = store::load_config(&store.1).unwrap();
            let (keys, _) = store::load_llm_search_keys(&store.1).unwrap();
            assert_eq!(cfg.llm.search.mode, SearchMode::Aggregate);
            assert_eq!(keys["s1"].as_str(), "synthetic-original");
        }
    }

    #[tokio::test]
    async fn an_unknown_search_mode_has_the_existing_safe_http_error() {
        crate::install_crypto_provider();
        let store = TestStore::new("llm-search-mode-invalid");
        let auth = AuthState::open(Arc::clone(&store.1), None).unwrap();
        let response = update_llm_search(
            Extension(auth),
            None,
            HeaderMap::new(),
            axum::body::Bytes::from(
                body(Some("unknown-synthetic-mode"), Some("synthetic-key")).to_string(),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let bytes = axum::body::to_bytes(response.into_body(), 16 * 1024)
            .await
            .unwrap();
        let view: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(view["success"], false);
        assert_eq!(view["data"]["code"], "invalid_field");
        assert_eq!(view["data"]["field"], "llm.search");
        assert!(!view.to_string().contains("unknown-synthetic-mode"));
        assert!(!view.to_string().contains("synthetic-key"));
    }

    #[test]
    fn invalid_search_endpoints_are_rejected_before_saving_either_mode() {
        let store = TestStore::new("llm-search-mode-address");
        for mode in ["priority", "aggregate"] {
            let mut request = body(Some(mode), None);
            request["providers"][0]["base_url"] = json!("http://remote.example/search");
            assert!(matches!(
                save(&store.1, request),
                Err(RelayError::Invalid("llm.search", _))
            ));
        }
        assert!(store::load_config(&store.1)
            .unwrap()
            .0
            .llm
            .search
            .providers
            .is_empty());
    }

    #[tokio::test]
    async fn aggregate_single_source_probe_never_calls_the_other_ready_row() {
        crate::install_crypto_provider();
        let calls = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
        let mut app = axum::Router::new();
        for (index, path) in ["/first", "/second"].into_iter().enumerate() {
            let calls = Arc::clone(&calls);
            app = app.route(
                path,
                axum::routing::get(move || {
                    let calls = Arc::clone(&calls);
                    async move {
                        calls[index].fetch_add(1, Ordering::SeqCst);
                        "<rss><channel></channel></rss>"
                    }
                }),
            );
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let settings: LlmSearch = serde_json::from_value(json!({
            "enabled": true, "mode": "aggregate", "active_id": "s2", "max_uses": 3,
            "providers": [
                {"id": "s1", "kind": "bing", "enabled": true, "base_url": format!("{base}/first")},
                {"id": "s2", "kind": "bing", "enabled": true, "base_url": format!("{base}/second")},
            ],
        }))
        .unwrap();
        let response =
            run_search_probe(settings.clone(), &BTreeMap::new(), Some("bare probe")).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            (
                calls[0].load(Ordering::SeqCst),
                calls[1].load(Ordering::SeqCst)
            ),
            (0, 1)
        );
        let mut row_only = settings;
        row_only.active_id = "s1".into();
        row_only.providers.truncate(1);
        let response = run_search_probe(row_only, &BTreeMap::new(), Some("row probe")).await;
        task.abort();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            (
                calls[0].load(Ordering::SeqCst),
                calls[1].load(Ordering::SeqCst)
            ),
            (1, 1)
        );
    }
}

/// 「获取可用模型」 decides which address and key to use before any network
/// call; that decision is the part worth testing without a relay.
#[cfg(test)]
mod probe_tests {
    use super::*;
    use crate::notify::store::LlmProvider;

    fn probe(id: &str, base_url: &str, api_key: &str) -> ModelsProbe {
        ModelsProbe {
            id: (!id.is_empty()).then(|| id.to_string()),
            base_url: base_url.to_string(),
            api_key: (!api_key.is_empty()).then(|| api_key.to_string()),
            protocol: Protocol::ChatCompletions,
            auth: Auth::Auto,
        }
    }

    fn saved() -> Vec<LlmProvider> {
        vec![LlmProvider::new(
            "p1",
            "https://saved.example/v1",
            "sk-saved",
        )]
    }

    #[test]
    fn what_the_operator_typed_wins_over_the_saved_card() {
        let mut ask = probe("p1", "https://typed.example", "sk-typed");
        let target = probe_target(&mut ask, &saved()).expect("typed fields win");
        assert_eq!(target.base_url, "https://typed.example");
        assert_eq!(target.api_key, "sk-typed");
    }

    #[test]
    fn an_empty_field_falls_back_to_the_saved_card() {
        let mut ask = probe("p1", "", "");
        let target = probe_target(&mut ask, &saved()).expect("saved card fills the gaps");
        assert_eq!(target.base_url, "https://saved.example/v1");
        assert_eq!(target.api_key, "sk-saved");
    }

    #[test]
    fn a_new_card_has_to_bring_its_own_address_and_key() {
        let mut ask = probe("", "", "");
        assert!(matches!(
            probe_target(&mut ask, &saved()),
            Err(RelayError::Invalid("llm.providers", _))
        ));
        // A key without an address (or the reverse) is just as incomplete.
        let mut only_key = probe("", "", "sk-typed");
        assert!(probe_target(&mut only_key, &[]).is_err());
    }

    #[test]
    fn plain_http_is_only_allowed_on_this_machine() {
        let mut ask = probe("", "http://relay.example/v1", "sk-typed");
        assert!(matches!(
            probe_target(&mut ask, &[]),
            Err(RelayError::Invalid("llm.providers", _))
        ));
        let mut local = probe("", "http://127.0.0.1:8080/v1", "sk-typed");
        assert!(probe_target(&mut local, &[]).is_ok());
    }
    #[test]
    fn the_participation_view_maps_openids_to_roster_labels_without_leaking_them() {
        use crate::notify::llm::room::LogLine;
        use crate::notify::conversation::participation::{DecisionOutcome, ParticipationBook, Signal};
        use std::sync::{Arc, Mutex};

        let mut book = ParticipationBook::default();
        book.entry(
            "group-openid-1",
            1_000,
            LogLine::member(1_000, Some("speaker"), "在吗", true, false, "m-1"),
            Signal::Addressed,
        );
        book.note_decision(
            "group-openid-1",
            1_000,
            "m-1",
            Some(crate::notify::llm::Trigger::Mention),
            false,
            None,
            None,
            DecisionOutcome::Sent,
            false,
            false,
        );
        let view = participation_view(
            Some(Arc::new(Mutex::new(book))),
            &[("group-openid-1".to_string(), 7, "甲群".to_string())],
            1_001,
        );
        assert_eq!(view["available"], true);
        assert_eq!(view["groups"][0]["local_id"], 7);
        assert_eq!(view["groups"][0]["label"], "甲群");
        assert_eq!(view["groups"][0]["messages"], 1);
        assert_eq!(view["decisions"][0]["trigger"], "mention");
        assert_eq!(view["decisions"][0]["outcome"], "sent");
        assert_eq!(view["decisions"][0]["reason"], "sent");
        assert_eq!(view["decisions"][0]["reason_zh"], "已发送");
        assert_eq!(view["decisions"][0]["layer"], "reply");
        assert!(view["reasons"].as_array().is_some_and(|rows| rows
            .iter()
            .any(|r| r["reason"] == "budget_hourly" && r["reason_zh"] == "回话任务启动次数已用完")));
        assert!(!view.to_string().contains("group-openid-1"));

        let empty = participation_view(None, &[], 1);
        assert_eq!(empty["available"], false);
        assert_eq!(empty["groups"].as_array().map(Vec::len), Some(0));
    }

    #[test]
    fn the_context_view_lists_sections_for_rostered_groups_only() {
        use crate::notify::llm::context::{record, Manifest};
        use crate::notify::llm::prompt::Section;
        let sections = vec![
            Section {
                key: "transcript",
                chars: 420,
                items: 9,
            },
            Section {
                key: "knowledge",
                chars: 180,
                items: 1,
            },
        ];
        record(70_707, Manifest::new(2_000, "judged", sections.clone()));
        record(70_708, Manifest::new(2_001, "mention", sections));
        let view = context_view(&[("group-openid-x".to_string(), 70_707, "乙群".to_string())]);
        let mine: Vec<&Value> = view
            .iter()
            .filter(|row| row["local_id"] == 70_707 || row["local_id"] == 70_708)
            .collect();
        assert_eq!(mine.len(), 1, "{view:?}");
        let reply = &mine[0]["replies"][0];
        assert_eq!(mine[0]["label"], "乙群");
        assert_eq!(reply["trigger"], "judged");
        assert_eq!(reply["total"], 600);
        assert_eq!(reply["sections"][0]["label"], "群聊记录");
        assert_eq!(reply["sections"][1]["items"], 1);
        assert!(!Value::Array(view.clone())
            .to_string()
            .contains("group-openid-x"));
    }
}
