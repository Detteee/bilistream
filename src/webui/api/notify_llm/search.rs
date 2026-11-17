//! Search-source probes. Saving remains in the parent settings transaction.

use super::*;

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
        Err(error) => return super::super::store_error_reply(error),
    };
    let (cfg, _) = match store::load_config(&store) {
        Ok(loaded) => loaded,
        Err(error) => return super::super::store_error_reply(error),
    };
    let stored_keys = match store::load_llm_search_keys(&store) {
        Ok((keys, _)) => keys,
        Err(error) => return super::super::store_error_reply(error),
    };
    let (settings, keys) = match probe_settings(&cfg.llm.search, &stored_keys, &probe) {
        Ok(value) => value,
        Err(()) => return invalid_probe(),
    };
    run_search_probe(settings, &keys, probe.query.as_deref()).await
}

fn invalid_probe() -> Response {
    reply(
        StatusCode::BAD_REQUEST,
        Some(json!({ "code": "invalid_field", "field": "llm.search" })),
        "搜索地址或密钥不可用；更换地址或类型后请填写该来源的 Key",
    )
}

fn probe_settings(
    saved: &LlmSearch,
    stored_keys: &std::collections::BTreeMap<String, zeroize::Zeroizing<String>>,
    probe: &SearchProbe,
) -> Result<
    (
        LlmSearch,
        std::collections::BTreeMap<String, zeroize::Zeroizing<String>>,
    ),
    (),
> {
    let mut settings = saved.clone();
    settings.enabled = true;
    let mut keys = stored_keys.clone();
    // Optional overlay: probe a single unsaved row.
    if probe.kind.is_some() || probe.base_url.is_some() || probe.id.is_some() {
        let id = probe
            .id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .unwrap_or("probe")
            .to_string();
        let previous = saved.providers.iter().find(|row| row.id == id);
        let kind = probe
            .kind
            .or_else(|| previous.map(|row| row.kind))
            .unwrap_or(SearchKind::Bing);
        let base_url = probe
            .base_url
            .clone()
            .or_else(|| previous.map(|row| row.base_url.clone()))
            .unwrap_or_default();
        let endpoint = |kind: SearchKind, base: &str| {
            if base.trim().is_empty() {
                kind.default_endpoint().to_string()
            } else {
                base.trim().to_string()
            }
        };
        let destination = endpoint(kind, &base_url);
        if !crate::notify::llm::search::endpoint_allowed(&destination) {
            return Err(());
        }
        // A stored credential belongs to its saved kind/destination. An unsaved
        // endpoint change may only send a newly supplied credential.
        let same_destination = previous.is_some_and(|row| {
            row.kind == kind && endpoint(row.kind, &row.base_url) == destination
        });
        if !same_destination {
            keys.remove(&id);
        }
        settings.active_id = id.clone();
        settings.providers = vec![crate::notify::config::SearchProvider {
            id: id.clone(),
            name: kind.label().to_string(),
            kind,
            base_url,
            enabled: true,
        }];
        let typed = probe.api_key.clone().unwrap_or_default();
        if !typed.trim().is_empty() {
            keys.insert(id, zeroize::Zeroizing::new(typed));
        }
    }
    Ok((settings, keys))
}

pub(super) async fn run_search_probe(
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
    // Search::probe only calls the selected source and bypasses result cache.
    let search = built;
    let query = query
        .map(str::trim)
        .filter(|query| !query.is_empty())
        .unwrap_or(SEARCH_SAMPLE_QUERY);
    let started = std::time::Instant::now();
    match search.probe(query).await {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsaved_destination_never_inherits_the_saved_credential() {
        let settings: LlmSearch = serde_json::from_value(json!({
            "enabled": true, "active_id": "s1", "providers": [{
                "id": "s1", "kind": "brave", "enabled": true,
                "base_url": "https://original.example/search"
            }]
        }))
        .unwrap();
        let keys = std::collections::BTreeMap::from([(
            "s1".to_string(),
            zeroize::Zeroizing::new("saved-test-key".to_string()),
        )]);
        let mut probe: SearchProbe = serde_json::from_value(json!({
            "id": "s1", "kind": "brave", "base_url": "https://changed.example/search"
        }))
        .unwrap();
        let (_, staged) = probe_settings(&settings, &keys, &probe).unwrap();
        assert!(!staged.contains_key("s1"));
        probe.api_key = Some("typed-test-key".into());
        let (_, staged) = probe_settings(&settings, &keys, &probe).unwrap();
        assert_eq!(staged["s1"].as_str(), "typed-test-key");
        probe.api_key = None;
        probe.base_url = None;
        let (_, staged) = probe_settings(&settings, &keys, &probe).unwrap();
        assert_eq!(staged["s1"].as_str(), "saved-test-key");
        for invalid in [
            "http://remote.example/search",
            "https://user:secret@example.test",
            "https://example.test/?key=secret",
        ] {
            probe.base_url = Some(invalid.into());
            assert!(probe_settings(&settings, &keys, &probe).is_err());
        }
    }
}
