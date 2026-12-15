use super::http::{pooled_client, response_json_limited};
use super::stream_item::StreamItem;
use crate::config::load_config;
use base64::{engine::general_purpose::URL_SAFE, Engine as _};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::error::Error;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Refresh Holodex JWT when within this many seconds of `exp`.
pub const HOLODEX_JWT_REFRESH_BEFORE_EXPIRY_SECS: u64 = 3600 * 24 * 30;

#[derive(Serialize, Deserialize, Debug)]
pub struct HolodexFavoriteChannel {
    pub id: String,
    #[serde(default)]
    pub name: String,
}

pub async fn get_holodex_streams(
    channel_ids: Vec<String>,
    include_placeholder: bool,
) -> Result<Vec<StreamItem>, Box<dyn Error>> {
    let cfg = load_config().await?;
    let api_key = match cfg.holodex_api_key {
        Some(key) if !key.is_empty() => key,
        _ => return Err("尚未配置 Holodex API Key".into()),
    };

    if channel_ids.is_empty() {
        return Err("未提供频道 ID".into());
    }

    let channels_param = channel_ids.join(",");
    let url = if include_placeholder {
        format!(
            "https://holodex.net/api/v2/users/live?channels={channels_param}&includePlaceholder=true"
        )
    } else {
        format!("https://holodex.net/api/v2/users/live?channels={channels_param}")
    };

    let client = pooled_client(None)?;
    let response = client
        .get(&url)
        .timeout(Duration::from_secs(15))
        .header("X-APIKEY", api_key)
        .send()
        .await
        .map_err(|error| {
            format!(
                "Holodex live 查询失败（频道数={}）: {}",
                channel_ids.len(),
                error.without_url()
            )
        })?;

    if !response.status().is_success() {
        return Err(format!(
            "Holodex live 查询失败（频道数={}）: HTTP {}",
            channel_ids.len(),
            response.status()
        )
        .into());
    }

    Ok(response_json_limited(response).await?)
}

fn holodex_get(
    client: &reqwest::Client,
    url: &str,
    api_key: &str,
    jwt: &str,
) -> reqwest::RequestBuilder {
    let mut request = client
        .get(url)
        .timeout(Duration::from_secs(20))
        .header("User-Agent", "bilistream/1.0");
    for (name, value) in [
        ("X-APIKEY", api_key.to_owned()),
        (
            "Authorization",
            format!("BEARER {}", normalize_holodex_jwt(jwt)),
        ),
    ] {
        request = match reqwest::header::HeaderValue::from_str(&value) {
            Ok(mut header) => {
                header.set_sensitive(true);
                request.header(name, header)
            }
            Err(_) => request.header(name, value), // Let reqwest reject invalid header input.
        };
    }
    request
}

pub fn normalize_holodex_jwt(jwt: &str) -> &str {
    let jwt = jwt.trim();
    match jwt.split_once(char::is_whitespace) {
        Some((prefix, token)) if prefix.eq_ignore_ascii_case("bearer") => token.trim(),
        _ => jwt,
    }
}

/// Complete account roster, including channels with no live/upcoming videos.
/// This request neither refreshes credentials nor writes configuration.
pub async fn get_holodex_favorite_channels(
    api_key: &str,
    jwt: &str,
) -> Result<Vec<HolodexFavoriteChannel>, String> {
    let client = pooled_client(None).map_err(|_| "无法创建 Holodex 连接")?;
    favorite_channels_from(
        &client,
        "https://holodex.net/api/v2/users/favorites",
        api_key,
        jwt,
    )
    .await
}

async fn favorite_channels_from(
    client: &reqwest::Client,
    url: &str,
    api_key: &str,
    jwt: &str,
) -> Result<Vec<HolodexFavoriteChannel>, String> {
    let jwt = normalize_holodex_jwt(jwt);
    if api_key.trim().is_empty() || jwt.is_empty() {
        return Err("请填写 Holodex API Key 和 JWT，或跳过收藏导入".into());
    }
    let response = holodex_get(client, url, api_key.trim(), jwt)
        .send()
        .await
        .map_err(|_| "无法连接 Holodex，请检查网络后重试，或跳过收藏导入")?;
    match response.status().as_u16() {
        200..=299 => {}
        401 | 403 => {
            return Err("Holodex 凭据无效或已失效，请检查 API Key 并重新登录获取 JWT".into())
        }
        429 => return Err("Holodex 请求过于频繁，请稍后重试".into()),
        status => {
            return Err(format!(
                "Holodex 暂不可用（HTTP {status}），可稍后重试或手动添加"
            ))
        }
    }
    response_json_limited(response)
        .await
        .map_err(|_| "Holodex 收藏响应无效或过大，请稍后重试".into())
}

/// Live/upcoming streams for configured channels plus Holodex account favorites.
pub async fn get_holodex_streams_with_favorites(
    api_key: &str,
    jwt: &str,
    channel_ids: &[String],
) -> Result<(HashSet<String>, Vec<StreamItem>), Box<dyn Error>> {
    let client = pooled_client(None)?;
    streams_with_favorites_from(
        &client,
        "https://holodex.net/api/v2",
        api_key,
        jwt,
        channel_ids,
    )
    .await
}

async fn streams_with_favorites_from(
    client: &reqwest::Client,
    base: &str,
    api_key: &str,
    jwt: &str,
    channel_ids: &[String],
) -> Result<(HashSet<String>, Vec<StreamItem>), Box<dyn Error>> {
    let favorites =
        favorite_channels_from(client, &format!("{base}/users/favorites"), api_key, jwt).await?;
    let fav_ids: HashSet<String> = favorites.into_iter().map(|c| c.id).collect();
    let allowed: HashSet<_> = channel_ids.iter().chain(&fav_ids).cloned().collect();
    if allowed.is_empty() {
        return Ok((fav_ids, Vec::new()));
    }
    let mut requested: Vec<_> = allowed.iter().map(String::as_str).collect();
    requested.sort_unstable();

    let mut url = reqwest::Url::parse(&format!("{base}/users/live"))?;
    url.query_pairs_mut()
        .append_pair("channels", &requested.join(","))
        .append_pair("includePlaceholder", "true");
    let live_resp = holodex_get(client, url.as_str(), api_key, jwt)
        .send()
        .await
        .map_err(reqwest::Error::without_url)?;

    if !live_resp.status().is_success() {
        return Err(format!("Holodex favorites live error: {}", live_resp.status()).into());
    }

    let streams: Vec<StreamItem> = response_json_limited(live_resp).await?;
    let filtered = streams
        .into_iter()
        .filter(|s| allowed.contains(&s.channel.id))
        .collect();

    Ok((fav_ids, filtered))
}

pub struct HolodexJwtRefresh {
    pub username: Option<String>,
    pub jwt: Option<String>,
}

pub async fn refresh_holodex_jwt(
    api_key: &str,
    jwt: &str,
) -> Result<Option<HolodexJwtRefresh>, String> {
    let client = pooled_client(None).map_err(|e| e.to_string())?;

    let response = holodex_get(
        &client,
        "https://holodex.net/api/v2/user/refresh",
        api_key,
        jwt,
    )
    .timeout(Duration::from_secs(10))
    .send()
    .await
    .map_err(|e| e.without_url().to_string())?;

    if !response.status().is_success() {
        return Ok(None);
    }

    let body: serde_json::Value = response_json_limited(response)
        .await
        .map_err(|e| e.to_string())?;
    let username = body
        .get("user")
        .and_then(|u| u.get("username"))
        .and_then(|n| n.as_str())
        .map(|s| s.to_string());
    let jwt = body
        .get("jwt")
        .and_then(|j| j.as_str())
        .filter(|token| !token.is_empty())
        .map(|s| s.to_string());

    if username.is_some() || jwt.is_some() {
        Ok(Some(HolodexJwtRefresh { username, jwt }))
    } else {
        Ok(None)
    }
}

pub fn holodex_unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn holodex_jwt_exp(jwt: &str) -> Option<u64> {
    let payload_b64 = jwt.split('.').nth(1)?;
    let mut padded = payload_b64.to_string();
    let rem = padded.len() % 4;
    if rem != 0 {
        padded.push_str(&"=".repeat(4 - rem));
    }
    let bytes = URL_SAFE.decode(padded.as_bytes()).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    value.get("exp").and_then(|exp| exp.as_u64())
}

pub fn holodex_jwt_is_expired(jwt: &str) -> bool {
    holodex_jwt_exp(jwt).is_some_and(|exp| holodex_unix_now() >= exp)
}

/// True when `now > exp - 30 days` (JWT is inside the renewal window).
pub fn holodex_jwt_should_refresh(jwt: &str) -> bool {
    match holodex_jwt_exp(jwt) {
        Some(exp) => holodex_unix_now() + HOLODEX_JWT_REFRESH_BEFORE_EXPIRY_SECS > exp,
        None => true,
    }
}

pub struct HolodexJwtSyncResult {
    pub jwt: String,
    /// True when Holodex returned a different JWT string.
    pub token_rotated: bool,
    pub username: Option<String>,
    pub refreshed_at: Option<u64>,
}

/// Calls Holodex `/user/refresh` when `now > exp - 30 days`, or when username is unknown.
pub async fn sync_holodex_jwt_if_needed(
    api_key: &str,
    jwt: &str,
    last_refreshed_at: Option<u64>,
    cached_username: Option<String>,
) -> Result<HolodexJwtSyncResult, String> {
    if !holodex_jwt_should_refresh(jwt) && cached_username.is_some() {
        return Ok(HolodexJwtSyncResult {
            jwt: jwt.to_string(),
            token_rotated: false,
            username: cached_username,
            refreshed_at: last_refreshed_at,
        });
    }

    match refresh_holodex_jwt(api_key, jwt).await? {
        Some(refresh) => {
            let new_jwt = refresh
                .jwt
                .filter(|token| !token.is_empty())
                .unwrap_or_else(|| jwt.to_string());
            Ok(HolodexJwtSyncResult {
                token_rotated: new_jwt != jwt,
                jwt: new_jwt,
                username: refresh.username.or(cached_username),
                refreshed_at: Some(holodex_unix_now()),
            })
        }
        None if holodex_jwt_is_expired(jwt) => Err("Holodex JWT 已过期且刷新失败".into()),
        None => Ok(HolodexJwtSyncResult {
            jwt: jwt.to_string(),
            token_rotated: false,
            username: cached_username,
            refreshed_at: last_refreshed_at,
        }),
    }
}

/// One past stream: what it was, when it went live, and who was in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentStream {
    pub title: String,
    /// When it went live, when Holodex knows (unix seconds).
    pub at: Option<u64>,
    /// The channels this stream mentioned — in practice, the collab partners.
    pub collabs: Vec<String>,
}

/// How many names one stream may contribute.
const MENTION_MAX: usize = 3;
/// Room for one title on the caption's own context line.
const TITLE_MAX: usize = 60;

/// A streamer's last few streams, newest first, with times and collab partners.
///
/// Holodex answers from its own index, so this costs no YouTube quota, and a
/// single call covers a long history — the caption asks for a whole window so
/// it can notice a streak instead of reading one title. Takes a YouTube
/// channel id (`UC…`), never a display name: `/channels/{name}` is a 404.
pub async fn recent_streams(channel_id: &str, limit: usize) -> Result<Vec<RecentStream>, String> {
    if channel_id.trim().is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let api_key = holodex_api_key().await?;
    let client = pooled_client(None).map_err(|error| error.to_string())?;
    recent_streams_with(
        &client,
        "https://holodex.net/api/v2",
        &api_key,
        channel_id,
        limit,
    )
    .await
}

/// Same bounded history reader with an explicitly captured key. Reply tools
/// use their own Store snapshot; captions keep the configured wrapper above.
pub(crate) async fn recent_streams_with(
    client: &reqwest::Client,
    base: &str,
    api_key: &str,
    channel_id: &str,
    limit: usize,
) -> Result<Vec<RecentStream>, String> {
    if channel_id.trim().is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let mut url = reqwest::Url::parse(base).map_err(|_| "Holodex URL 无效")?;
    url.path_segments_mut()
        .map_err(|_| "Holodex URL 无效")?
        .pop_if_empty()
        .extend(["channels", channel_id, "videos"]);
    url.query_pairs_mut()
        .append_pair("include", "mentions")
        .append_pair("limit", &limit.min(50).to_string());
    let body = holodex_body(client, url.as_str(), api_key).await?;
    Ok(recent_from(&body, limit.min(50)))
}

/// Who the streamer is live with right now, according to Holodex.
///
/// The `/live` endpoint is the one that fills `mentions`; the cached
/// `/users/live` answer does not, which is why this asks for a single channel.
pub async fn live_collabs(channel_id: &str) -> Result<Vec<String>, String> {
    if channel_id.trim().is_empty() {
        return Ok(Vec::new());
    }
    let api_key = holodex_api_key().await?;
    let client = pooled_client(None).map_err(|error| error.to_string())?;
    let url = format!("https://holodex.net/api/v2/live?channel_id={channel_id}&include=mentions");
    let body = holodex_body(&client, &url, &api_key).await?;
    Ok(live_mentions(&body))
}

/// The configured key, or why there is none. String, not `Box<dyn Error>`:
/// these run inside a spawned task that must stay `Send`.
pub(crate) async fn holodex_api_key() -> Result<String, String> {
    let cfg = load_config().await.map_err(|error| error.to_string())?;
    match cfg.holodex_api_key {
        Some(key) if !key.is_empty() => Ok(key),
        _ => Err("尚未配置 Holodex API Key".to_string()),
    }
}

pub(crate) async fn holodex_body(
    client: &reqwest::Client,
    url: &str,
    api_key: &str,
) -> Result<serde_json::Value, String> {
    let response = client
        .get(url)
        .timeout(Duration::from_secs(10))
        .header("X-APIKEY", api_key)
        .send()
        .await
        .map_err(|error| error.without_url().to_string())?;
    if !response.status().is_success() {
        return Err(format!("Holodex API error: {}", response.status()));
    }
    response_json_limited(response)
        .await
        .map_err(|error| error.to_string())
}

/// The video objects of an answer: a bare array, or the `items` of a paginated
/// one. `/channels/{id}/videos` answers with either.
pub(crate) fn videos(body: &serde_json::Value) -> Vec<&serde_json::Value> {
    match body {
        serde_json::Value::Array(items) => items.iter().collect(),
        serde_json::Value::Object(fields) => fields
            .get("items")
            .and_then(serde_json::Value::as_array)
            .map(|items| items.iter().collect())
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// Streams out of a `/channels/{id}/videos` body, newest first. A placeholder
/// is a scheduled slot, not something that happened, so it says nothing about
/// what the streamer is like; the same goes for what is on air now and for what
/// is only scheduled.
fn recent_from(body: &serde_json::Value, limit: usize) -> Vec<RecentStream> {
    let mut out = Vec::new();
    for video in videos(body) {
        if video["type"].as_str() == Some("placeholder") {
            continue;
        }
        if let Some(status) = video["status"].as_str() {
            if status != "past" {
                continue;
            }
        }
        let Some(title) = video["title"]
            .as_str()
            .map(|title| clip(title, TITLE_MAX))
            .filter(|title| !title.is_empty())
        else {
            continue;
        };
        out.push(RecentStream {
            title,
            at: ["available_at", "start_actual", "published_at"]
                .iter()
                .find_map(|field| video[*field].as_str())
                .and_then(crate::notify::format::unix_secs_from_rfc3339),
            collabs: mentions(video),
        });
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// The channels a video's `mentions` names, in Holodex's order, deduped.
///
/// Holodex writes a name as "橘ひなの / Hinano Tachibana"; the caption speaks
/// the one the group uses, and the latin half is also what would stop the
/// channel's own name from being recognised and filtered out.
fn mentions(video: &serde_json::Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for mention in video["mentions"].as_array().into_iter().flatten() {
        let Some(name) = mention["name"]
            .as_str()
            .or_else(|| mention["english_name"].as_str())
            .map(|name| name.split(" / ").next().unwrap_or(name))
            .map(|name| clip(name, 40))
        else {
            continue;
        };
        if name.is_empty() || out.contains(&name) {
            continue;
        }
        out.push(name);
        if out.len() >= MENTION_MAX {
            break;
        }
    }
    out
}

/// Who the channel is live with: the mentions of the live item, if any.
fn live_mentions(body: &serde_json::Value) -> Vec<String> {
    videos(body)
        .into_iter()
        .map(mentions)
        .find(|names| !names.is_empty())
        .unwrap_or_default()
}

fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().take(max).collect()
}

pub async fn get_holodex_live_title(
    api_key: &str,
    channel_id: &str,
    channel_name: Option<&str>,
) -> Result<Option<String>, Box<dyn Error>> {
    let client = pooled_client(None)?;
    let url = format!("https://holodex.net/api/v2/users/live?channels={channel_id}");

    let response = client
        .get(&url)
        .timeout(Duration::from_secs(15))
        .header("X-APIKEY", api_key)
        .send()
        .await?;
    if !response.status().is_success() {
        return Err(format!("Holodex API error: {}", response.status()).into());
    }

    let videos: Vec<StreamItem> = response_json_limited(response).await?;
    for video in videos.iter().rev() {
        if !video
            .channel
            .name
            .replace(' ', "")
            .contains(channel_name.unwrap_or(""))
        {
            continue;
        }

        if video
            .topic_id
            .as_deref()
            .is_some_and(|topic| topic.contains("membersonly"))
        {
            continue;
        }

        return Ok(Some(video.title.clone()));
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_streams_carry_when_and_who_else_was_in_them() {
        let body = serde_json::json!([
            {
                "title": "【APEX】大会ぶりに起動していくう",
                "type": "stream",
                "available_at": "2026-10-27T12:00:00Z",
                "status": "past",
                "mentions": [
                    {"id": "UC1", "name": "花芽すみれ / Sumire Hanabusa"},
                    {"id": "UC2", "name": "小雀都都"},
                    {"id": "UC1", "name": "花芽すみれ"},
                    {"id": "UC3", "name": "第三个人"}
                ]
            },
            {"title": "杂谈", "type": "stream", "status": "past", "start_actual": "2026-10-26T12:00:00Z"},
            {"title": "配信予定", "type": "placeholder"},
            {"title": "  "},
            {"title": "预告", "type": "stream", "status": "upcoming"},
            {"title": "正在播", "type": "stream", "status": "live"}
        ]);
        let streams = recent_from(&body, 50);
        assert_eq!(streams.len(), 2, "{streams:?}");
        // "過去 / Latin" is one name, and it is the half the group uses.
        assert_eq!(streams[0].collabs[0], "花芽すみれ");
        assert_eq!(streams[0].title, "【APEX】大会ぶりに起動していくう");
        assert_eq!(
            streams[0].at,
            crate::notify::format::unix_secs_from_rfc3339("2026-10-27T12:00:00Z")
        );
        // Deduped and capped: three names are plenty for one line.
        assert_eq!(
            streams[0].collabs,
            vec![
                "花芽すみれ".to_string(),
                "小雀都都".to_string(),
                "第三个人".to_string()
            ]
        );
        assert!(streams[1].collabs.is_empty());
        assert_eq!(
            streams[1].at,
            crate::notify::format::unix_secs_from_rfc3339("2026-10-26T12:00:00Z")
        );
    }

    #[test]
    fn a_paginated_answer_is_read_the_same_way_and_a_stranger_says_nothing() {
        let body = serde_json::json!({"total": 1, "items": [{"title": "歌回", "type": "stream"}]});
        assert_eq!(recent_from(&body, 50).len(), 1);
        assert!(recent_from(&serde_json::json!({}), 50).is_empty());
        assert!(recent_from(&serde_json::json!([]), 50).is_empty());
    }

    #[test]
    fn live_mentions_come_from_the_item_that_is_on_air() {
        let body = serde_json::json!([
            {"title": "x", "mentions": [{"name": "花芽すみれ"}, {"name": "花芽すみれ"}, {"name": "小雀都都"}]}
        ]);
        assert_eq!(
            live_mentions(&body),
            vec!["花芽すみれ".to_string(), "小雀都都".to_string()]
        );
        assert!(live_mentions(&serde_json::json!([])).is_empty());
        assert!(live_mentions(&serde_json::json!([{"title": "x"}])).is_empty());
    }

    #[tokio::test]
    async fn favorites_extend_configured_channels_in_one_live_request() {
        use axum::extract::Query;
        use axum::http::HeaderMap;
        use axum::{routing::get, Json, Router};
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};

        crate::install_crypto_provider();
        let observed = Arc::new(Mutex::new(Vec::new()));
        let requests = observed.clone();
        let app = Router::new()
            .route(
                "/users/favorites",
                get(|headers: HeaderMap| async move {
                    assert_eq!(headers["x-apikey"], "test-key");
                    Json(if headers["authorization"] == "BEARER empty" {
                        serde_json::json!([])
                    } else {
                        serde_json::json!([
                            {"id": "UCfavorite"}, {"id": "UCshared"}, {"id": "UCshared"}
                        ])
                    })
                }),
            )
            .route(
                "/users/live",
                get(move |Query(query): Query<HashMap<String, String>>| {
                    requests.lock().unwrap().push(query);
                    async {
                        Json(serde_json::json!([
                            {"id":"configured-live", "title":"Configured", "type":"stream", "status":"live", "channel":{"id":"UCconfigured"}},
                            {"id":"configured-watchparty", "title":"Watchparty", "type":"stream", "status":"live", "channel":{"id":"UCconfigured"}},
                            {"id":"favorite-live", "title":"Favorite", "type":"stream", "status":"live", "channel":{"id":"UCfavorite"}},
                            {"id":"shared-live", "title":"Shared", "type":"stream", "status":"live", "channel":{"id":"UCshared"}},
                            {"id":"unrelated-live", "title":"Unrelated", "type":"stream", "status":"live", "channel":{"id":"UCunrelated"}}
                        ]))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://{address}");
        let roster = ["UCconfigured", "UCshared"].map(str::to_string);
        let (favorites, items) =
            streams_with_favorites_from(&client, &base, "test-key", "test-jwt", &roster)
                .await
                .unwrap();
        assert_eq!(
            favorites,
            ["UCfavorite", "UCshared"].map(str::to_string).into()
        );
        assert_eq!(
            items
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            [
                "configured-live",
                "configured-watchparty",
                "favorite-live",
                "shared-live"
            ]
        );
        assert_eq!(
            observed.lock().unwrap().as_slice(),
            [HashMap::from([
                ("channels".into(), "UCconfigured,UCfavorite,UCshared".into()),
                ("includePlaceholder".into(), "true".into()),
            ])]
        );

        let (favorites, items) =
            streams_with_favorites_from(&client, &base, "test-key", "empty", &roster)
                .await
                .unwrap();
        assert!(favorites.is_empty());
        assert_eq!(
            items
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["configured-live", "configured-watchparty", "shared-live"]
        );
        assert_eq!(
            observed.lock().unwrap()[1]["channels"],
            "UCconfigured,UCshared"
        );

        let (_, items) = streams_with_favorites_from(&client, &base, "test-key", "test-jwt", &[])
            .await
            .unwrap();
        assert_eq!(
            items
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["favorite-live", "shared-live"]
        );
        let (_, items) = streams_with_favorites_from(&client, &base, "test-key", "empty", &[])
            .await
            .unwrap();
        assert!(items.is_empty());
        assert_eq!(observed.lock().unwrap().len(), 3);
        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    async fn favorite_roster_includes_offline_channels_and_reports_provider_failures() {
        use axum::http::{HeaderMap, StatusCode, Uri};
        use axum::{routing::get, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        crate::install_crypto_provider();
        let requests = Arc::new(AtomicUsize::new(0));
        let observed = requests.clone();
        let app = Router::new().fallback(get(move |uri: Uri, headers: HeaderMap| {
            let observed = observed.clone();
            async move {
                observed.fetch_add(1, Ordering::SeqCst);
                assert_eq!(headers["authorization"], "BEARER test-jwt");
                assert_eq!(headers["x-apikey"], "test-key");
                match uri.path() {
                    "/favorites" => (StatusCode::OK, r#"[{"id":"UCabcdefghijklmnopqrstuv","name":"Offline favorite","live":false,"private":"omit"},{"id":"UC1234567890123456789012"}]"#),
                    "/empty" => (StatusCode::OK, "[]"),
                    "/invalid" => (StatusCode::OK, "not JSON"),
                    "/401" => (StatusCode::UNAUTHORIZED, "private upstream detail"),
                    "/403" => (StatusCode::FORBIDDEN, "private upstream detail"),
                    "/429" => (StatusCode::TOO_MANY_REQUESTS, "private upstream detail"),
                    _ => (StatusCode::INTERNAL_SERVER_ERROR, "private upstream detail"),
                }
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = |path| format!("http://{address}/{path}");
        let channels = favorite_channels_from(
            &client,
            &url("favorites"),
            " test-key ",
            " bEaReR test-jwt ",
        )
        .await
        .unwrap();
        assert_eq!(channels.len(), 2);
        assert_eq!(channels[0].name, "Offline favorite");
        assert!(channels[1].name.is_empty());
        assert_eq!(
            serde_json::to_value(&channels[0]).unwrap(),
            serde_json::json!({
                "id": "UCabcdefghijklmnopqrstuv", "name": "Offline favorite"
            })
        );
        assert!(
            favorite_channels_from(&client, &url("empty"), "test-key", "test-jwt")
                .await
                .unwrap()
                .is_empty()
        );
        for (path, expected) in [
            ("invalid", "响应无效"),
            ("401", "凭据无效"),
            ("403", "凭据无效"),
            ("429", "过于频繁"),
            ("500", "HTTP 500"),
        ] {
            let error = favorite_channels_from(&client, &url(path), "test-key", "test-jwt")
                .await
                .unwrap_err();
            assert!(error.contains(expected), "{path}: {error}");
            assert!(!error.contains("private upstream detail"));
        }
        assert!(
            favorite_channels_from(&client, &url("favorites"), "", "test-jwt")
                .await
                .is_err()
        );
        assert_eq!(
            requests.load(Ordering::SeqCst),
            7,
            "one GET per roster request; no refresh or live lookup"
        );
        server.abort();
        let _ = server.await;
    }
}
