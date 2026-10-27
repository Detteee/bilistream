//! `/api/notify/llm/*`: the relay credentials and the assistant's memory.
//!
//! Two writes the panel needs, and nothing else lives here. Relay keys sit in
//! the sealed `notify-secrets` record, so they are never part of the config
//! merge-patch: a save takes the whole slot list, pairs it with
//! `config.llm.catalogs` by index, and bumps the same `secret_revision` the
//! AppSecret uses. Responses carry `set` flags and a revision — never a key and
//! never a base URL.
//!
//! The delete route is here rather than in `llm::memory` because the panel is
//! its only caller: the module that owns the merge rules exposes
//! [`crate::notify::llm::memory::delete_episodes`], and this layer owns the
//! HTTP shape.

use super::{forbidden_origin, io_status, mutation_allowed, reply};
use crate::notify::{
    config::{llm_base_url_allowed, LLM_MAX_CATALOGS},
    llm::memory,
    store::{self, LlmProvider},
    Refusal,
};
use crate::webui::listen::{AuthGeneration, AuthState};
use axum::{
    extract::Query,
    http::{HeaderMap, StatusCode},
    response::Response,
    Extension, Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use zeroize::Zeroize;

/// One relay slot as the panel submits it.
#[derive(Deserialize)]
pub(crate) struct RelaySlot {
    #[serde(default)]
    base_url: String,
    /// Three states, and the difference matters: omitted keeps the stored key
    /// (so editing a URL never means re-typing the secret), an empty string
    /// clears the slot, a value replaces it.
    #[serde(default)]
    api_key: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct RelaysUpdate {
    /// The `secret_revision` the panel read. A stale value is a 409, so a
    /// second tab cannot overwrite a key it never saw.
    #[serde(default)]
    expected_secret_revision: Option<u64>,
    #[serde(default)]
    providers: Vec<RelaySlot>,
}

impl RelaysUpdate {
    /// Drop the secrets as soon as the request is done with them. Every exit
    /// path calls it, including the failures: a rejected save must not leave a
    /// key sitting in a buffer for the rest of the allocation's life.
    fn wipe(&mut self) {
        for slot in &mut self.providers {
            if let Some(key) = slot.api_key.as_mut() {
                key.zeroize();
            }
            slot.base_url.zeroize();
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct MemoryQuery {
    /// Which group's episodes to drop. Absent clears every group.
    #[serde(default)]
    local_id: Option<u32>,
}

/// The only thing the panel learns about a stored credential.
pub(super) fn providers_view(providers: &[LlmProvider]) -> Vec<Value> {
    providers
        .iter()
        .enumerate()
        .map(|(index, provider)| json!({ "index": index, "set": provider.is_set() }))
        .collect()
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
pub(super) fn memory_view(
    store: &crate::storage::Store,
    names: &std::collections::HashMap<u32, String>,
) -> Value {
    match memory::load_episodes(store) {
        Ok(episodes) => json!(episodes
            .iter()
            .map(|episode| json!({
                "local_id": episode.local_id,
                "group": names.get(&episode.local_id).cloned().unwrap_or_default(),
                "text": episode.text,
                "at": episode.at,
            }))
            .collect::<Vec<Value>>()),
        Err(error) => {
            tracing::debug!("LLM 助手：情景记忆读取失败：{error}");
            json!([])
        }
    }
}

pub(crate) async fn update_llm_relays(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(mut update): Json<RelaysUpdate>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => {
            update.wipe();
            return reply(io_status(&error), None, error.to_string());
        }
    };
    match apply_relays(&store, &mut update) {
        Ok(view) => reply(StatusCode::OK, Some(view), ""),
        Err(RelayError::Refused(refusal)) => super::refused(refusal),
        Err(RelayError::Status(status, message)) => reply(status, None, message),
    }
}

/// The handler's body, minus the HTTP envelope: everything here takes the store
/// so a test can drive it without the process-global database.
fn apply_relays(
    store: &crate::storage::Store,
    update: &mut RelaysUpdate,
) -> Result<Value, RelayError> {
    let (existing, _) = store::load_llm_providers(store)
        .map_err(|error| RelayError::Status(io_status(&error), error.to_string()))?;
    let built = merge_relays(&existing, &mut update.providers)
        .map_err(|message| RelayError::Status(StatusCode::BAD_REQUEST, message))?;
    let expected = update.expected_secret_revision;
    // The keys are already resolved into `built`; nothing below needs the
    // request body again, so it is scrubbed before the write.
    update.wipe();
    if let Err(error) = store::save_llm_providers(store, built.clone(), expected) {
        return Err(match store::revision_conflict(&error) {
            Some(conflict) => RelayError::Refused(Refusal::revision_conflict(conflict.current)),
            None => RelayError::Status(io_status(&error), error.to_string()),
        });
    }
    // Read back instead of trusting the write's return value: "已保存" in the
    // panel has to mean the record says so, not that a call came back `Ok`.
    let (providers, revision) = store::load_llm_providers(store)
        .map_err(|error| RelayError::Status(io_status(&error), error.to_string()))?;
    if !landed(&built, &providers) {
        return Err(RelayError::Refused(Refusal::revision_conflict(
            revision.unwrap_or(0),
        )));
    }
    Ok(json!({
        "secret_revision": revision.unwrap_or(0),
        "providers": providers_view(&providers),
    }))
}

#[derive(Debug)]
enum RelayError {
    Refused(Refusal),
    Status(StatusCode, String),
}

/// Delete one group's episodes, or every group's when `local_id` is `None`.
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
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => return reply(io_status(&error), None, error.to_string()),
    };
    match apply_memory_delete(&store, query.local_id) {
        Ok(revision) => reply(StatusCode::OK, Some(json!({ "revision": revision })), ""),
        Err(error) => reply(io_status(&error), None, error.to_string()),
    }
}

/// Resolve the submitted slots against what the record already holds.
///
/// A cleared slot stays in the list as an empty placeholder rather than closing
/// the gap: providers are paired with `config.llm.catalogs` **by index**, so
/// dropping one would silently hand the next relay's key to the wrong catalog.
/// Only trailing empty slots are trimmed, because nothing pairs with them.
fn merge_relays(
    existing: &[LlmProvider],
    slots: &mut [RelaySlot],
) -> Result<Vec<LlmProvider>, String> {
    if slots.len() > LLM_MAX_CATALOGS {
        return Err(format!("最多 {LLM_MAX_CATALOGS} 条中转"));
    }
    let mut out = Vec::with_capacity(slots.len());
    for (index, slot) in slots.iter_mut().enumerate() {
        let kept = existing.get(index);
        let base_url = if slot.base_url.trim().is_empty() {
            kept.map(|provider| provider.base_url.clone())
                .unwrap_or_default()
        } else {
            let url = slot.base_url.trim().to_string();
            if !llm_base_url_allowed(&url) {
                return Err("中转地址必须是 https，或本机 127.0.0.1/localhost".to_string());
            }
            url
        };
        let api_key = match slot.api_key.take() {
            Some(mut key) => {
                let trimmed = key.trim().to_string();
                key.zeroize();
                trimmed
            }
            None => kept
                .map(|provider| provider.api_key.to_string())
                .unwrap_or_default(),
        };
        // A URL with no key is a half slot. Keeping it empty (instead of
        // storing a keyless entry) is what `LlmProvider::is_set` and `ready`
        // already mean by "not configured".
        out.push(if api_key.is_empty() || base_url.is_empty() {
            LlmProvider::new("", "")
        } else {
            LlmProvider::new(&base_url, &api_key)
        });
    }
    while out.last().is_some_and(|provider| !provider.is_set()) {
        out.pop();
    }
    Ok(out)
}

/// Did the record keep exactly what we asked for? Counts, set flags and URLs
/// only — the keys are compared by presence, never by value, so this can never
/// log one.
fn landed(wanted: &[LlmProvider], got: &[LlmProvider]) -> bool {
    wanted.len() == got.len()
        && wanted
            .iter()
            .zip(got)
            .all(|(want, got)| want.is_set() == got.is_set() && want.base_url == got.base_url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::test_support::TestStore;

    fn update(base_url: &str, api_key: Option<&str>) -> RelaysUpdate {
        RelaysUpdate {
            expected_secret_revision: None,
            providers: vec![RelaySlot {
                base_url: base_url.to_string(),
                api_key: api_key.map(str::to_string),
            }],
        }
    }

    #[test]
    fn a_saved_relay_round_trips_and_the_reply_only_carries_flags() {
        let store = TestStore::new("llm-api-relays");
        let mut body = update("https://api.deepseek.com", Some("sk-marker-value"));
        let view = apply_relays(&store.1, &mut body).expect("第一次保存");

        let text = serde_json::to_string(&view).unwrap();
        assert!(
            !text.contains("sk-marker-value"),
            "响应里不能有 Key：{text}"
        );
        assert!(
            !text.contains("api.deepseek.com"),
            "响应里不能有 URL：{text}"
        );
        assert_eq!(view["providers"][0]["set"], true);
        assert_eq!(view["secret_revision"], 1);

        let (stored, _) = store::load_llm_providers(&store.1).unwrap();
        assert_eq!(stored[0].base_url, "https://api.deepseek.com");
        assert_eq!(stored[0].api_key.to_string(), "sk-marker-value");
    }

    #[test]
    fn a_second_save_that_omits_the_key_keeps_it_and_bumps_the_revision() {
        let store = TestStore::new("llm-api-keep");
        apply_relays(
            &store.1,
            &mut update("https://a.example.com", Some("sk-keep")),
        )
        .expect("第一次保存");
        // Only the URL changes: the key field is absent from the patch.
        let view =
            apply_relays(&store.1, &mut update("https://b.example.com", None)).expect("第二次保存");
        assert_eq!(view["secret_revision"], 2);
        let (stored, _) = store::load_llm_providers(&store.1).unwrap();
        assert_eq!(stored[0].base_url, "https://b.example.com");
        assert_eq!(stored[0].api_key.to_string(), "sk-keep");
    }

    #[test]
    fn a_stale_secret_revision_is_refused_and_nothing_is_written() {
        let store = TestStore::new("llm-api-cas");
        apply_relays(
            &store.1,
            &mut update("https://a.example.com", Some("sk-one")),
        )
        .expect("第一次保存");
        let mut stale = update("https://evil.example.com", Some("sk-two"));
        stale.expected_secret_revision = Some(0);
        let error = apply_relays(&store.1, &mut stale).unwrap_err();
        match error {
            RelayError::Refused(refusal) => {
                assert_eq!(refusal.code(), "revision_conflict");
                assert_eq!(refusal.data["current_revision"], 1);
            }
            RelayError::Status(..) => panic!("应当拒绝，而不是状态错误"),
        }
        let (stored, _) = store::load_llm_providers(&store.1).unwrap();
        assert_eq!(stored[0].base_url, "https://a.example.com");
        assert_eq!(stored[0].api_key.to_string(), "sk-one", "旧 Key 不能被覆盖");
    }

    #[test]
    fn saving_relays_never_disturbs_the_app_secret() {
        // Both live in `notify-secrets`; a relay write must not clear the QQ
        // half, which is the failure mode the record-level test exists for.
        let store = TestStore::new("llm-api-appsecret");
        store::save_secret(&store.1, Some("app-secret-marker"), None).expect("写入 AppSecret");
        apply_relays(&store.1, &mut update("https://a.example.com", Some("sk-a")))
            .expect("保存中转");
        let (secret, _) = store::load_secret(&store.1).unwrap();
        assert_eq!(
            secret.map(|s| s.expose().to_string()).as_deref(),
            Some("app-secret-marker")
        );
    }

    #[test]
    fn a_malformed_relay_is_refused_and_leaves_the_record_alone() {
        let store = TestStore::new("llm-api-refuse");
        let error = apply_relays(
            &store.1,
            &mut update("http://not-loopback.example", Some("sk")),
        )
        .unwrap_err();
        match error {
            RelayError::Status(status, message) => {
                assert_eq!(status, StatusCode::BAD_REQUEST);
                assert!(message.contains("https"), "{message}");
            }
            RelayError::Refused(_) => panic!("地址不合法应当是 400"),
        }
        let (stored, _) = store::load_llm_providers(&store.1).unwrap();
        assert!(stored.is_empty());
    }

    #[test]
    fn deleting_one_groups_memory_leaves_the_others() {
        let store = TestStore::new("llm-api-memory");
        let episodes = vec![
            memory::Episode {
                local_id: 7,
                text: "七号群\n聊过这个".to_string(),
                at: 1,
            },
            memory::Episode {
                local_id: 9,
                text: "九号群\n也聊过".to_string(),
                at: 2,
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
                },
                memory::Episode {
                    local_id: 11,
                    text: "被踢的群\n还在记录里".to_string(),
                    at: 2,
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
    }

    fn slot(base_url: &str, api_key: Option<&str>) -> RelaySlot {
        RelaySlot {
            base_url: base_url.to_string(),
            api_key: api_key.map(str::to_string),
        }
    }

    fn provider(base_url: &str, api_key: &str) -> LlmProvider {
        LlmProvider::new(base_url, api_key)
    }

    #[test]
    fn an_omitted_key_keeps_the_stored_one_and_only_the_url_changes() {
        let existing = [provider("https://old.example.com", "sk-stored-marker")];
        let mut slots = [slot("https://new.example.com/v1", None)];
        let merged = merge_relays(&existing, &mut slots).unwrap();
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].base_url, "https://new.example.com/v1");
        assert_eq!(merged[0].api_key.to_string(), "sk-stored-marker");
    }

    #[test]
    fn an_empty_key_clears_the_slot_without_closing_the_gap() {
        // The second slot is cleared while the third still holds a key. The
        // list must keep its length: slot three is paired with catalog three.
        let existing = [
            provider("https://a.example.com", "sk-a"),
            provider("https://b.example.com", "sk-b"),
            provider("https://c.example.com", "sk-c"),
        ];
        let mut slots = [slot("", Some("")), slot("", Some("")), slot("", None)];
        let merged = merge_relays(&existing, &mut slots).unwrap();
        assert_eq!(merged.len(), 3);
        assert!(!merged[0].is_set());
        assert!(!merged[1].is_set());
        assert_eq!(merged[2].api_key.to_string(), "sk-c");
    }

    #[test]
    fn trailing_empty_slots_are_trimmed_but_a_hole_in_the_middle_is_not() {
        // Both slots ask to be cleared, so nothing is left to pair with.
        let existing = [provider("https://a.example.com", "sk-a")];
        let mut slots = [slot("", Some("")), slot("", Some(""))];
        assert!(merge_relays(&existing, &mut slots).unwrap().is_empty());

        let mut slots = [
            slot("https://a.example.com", None),
            slot("", Some("")),
            slot("https://c.example.com", Some("sk-c")),
        ];
        let merged =
            merge_relays(&[provider("https://a.example.com", "sk-a")], &mut slots).unwrap();
        assert_eq!(merged.len(), 3);
        assert!(merged[0].is_set() && !merged[1].is_set() && merged[2].is_set());
    }

    #[test]
    fn a_plain_http_relay_is_refused_and_a_loopback_one_is_not() {
        let mut slots = [slot("http://relay.example.com", Some("sk-a"))];
        assert!(merge_relays(&[], &mut slots).is_err());

        let mut slots = [slot("http://127.0.0.1:8080/v1", Some("sk-a"))];
        assert!(merge_relays(&[], &mut slots).is_ok());
    }

    #[test]
    fn a_key_without_a_url_is_not_stored() {
        let mut slots = [slot("", Some("sk-orphan"))];
        assert!(merge_relays(&[], &mut slots).unwrap().is_empty());
    }

    #[test]
    fn four_slots_are_refused_before_anything_is_written() {
        let mut slots = [
            slot("https://a.example.com", Some("sk-a")),
            slot("https://b.example.com", Some("sk-b")),
            slot("https://c.example.com", Some("sk-c")),
            slot("https://d.example.com", Some("sk-d")),
        ];
        let error = merge_relays(&[], &mut slots).unwrap_err();
        assert!(error.contains("最多 3 条中转"), "{error}");
    }

    #[test]
    fn the_view_carries_flags_and_never_a_key_or_a_url() {
        let providers = [
            provider("https://a.example.com", "sk-secret-marker"),
            provider("", ""),
        ];
        let view = serde_json::to_string(&providers_view(&providers)).unwrap();
        assert!(view.contains("\"set\":true"));
        assert!(view.contains("\"set\":false"));
        assert!(!view.contains("sk-secret-marker"));
        assert!(!view.contains("a.example.com"));
    }

    #[test]
    fn a_wipe_leaves_no_key_in_the_request() {
        let mut update = RelaysUpdate {
            expected_secret_revision: Some(1),
            providers: vec![slot("https://a.example.com", Some("sk-marker"))],
        };
        update.wipe();
        assert_eq!(update.providers[0].api_key.as_deref(), Some(""));
        assert!(update.providers[0].base_url.is_empty());
    }

    #[test]
    fn landed_compares_presence_not_secret_values() {
        let wanted = [provider("https://a.example.com", "sk-one")];
        let same = [provider("https://a.example.com", "sk-two")];
        let missing = [provider("", "")];
        assert!(landed(&wanted, &same));
        assert!(!landed(&wanted, &missing));
        assert!(!landed(&wanted, &[]));
    }
}
