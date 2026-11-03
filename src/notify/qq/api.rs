//! QQ OpenAPI v2 request bodies and response parsing (research §3).

use super::errors::{classify, describe, ErrorClass};
use super::token::AccessToken;
use crate::notify::sink::AttemptContext;
use std::time::Duration;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QqMode {
    /// Reply to the admin's latest message (`msg_id` + `msg_seq`).
    Passive,
    /// Plain active message.
    Active,
    /// Interaction recall (`is_wakeup`).
    Wakeup,
}

impl QqMode {
    pub fn as_str(self) -> &'static str {
        match self {
            QqMode::Passive => "passive",
            QqMode::Active => "active",
            QqMode::Wakeup => "wakeup",
        }
    }
}

pub struct C2cMessage<'a> {
    pub openid: &'a str,
    pub content: &'a str,
    pub markdown: bool,
    pub mode: QqMode,
    pub msg_id: Option<&'a str>,
    /// Passive reply to an event (FRIEND_ADD) instead of a message.
    pub event_id: Option<&'a str>,
    pub msg_seq: u32,
}

/// A group text notice (active) or a passive group reply to `msg_id`.
pub struct GroupMessage<'a> {
    pub content: &'a str,
    pub msg_id: Option<&'a str>,
    pub msg_seq: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiResult {
    pub ok: bool,
    /// 0 for a network error or timeout.
    pub http_status: u16,
    pub code: Option<i64>,
    pub trace_id: Option<String>,
}

impl ApiResult {
    pub(crate) fn not_sent() -> Self {
        Self {
            ok: false,
            http_status: 0,
            code: None,
            trace_id: None,
        }
    }
    pub fn class(&self) -> ErrorClass {
        classify(self.http_status, self.code)
    }
    pub fn reason(&self) -> String {
        describe(self.code, self.http_status)
    }
}

pub fn c2c_body(message: &C2cMessage<'_>) -> serde_json::Value {
    let mut body = if message.markdown {
        serde_json::json!({"msg_type": 2, "markdown": {"content": message.content}})
    } else {
        serde_json::json!({"msg_type": 0, "content": message.content})
    };
    apply_c2c_mode(&mut body, message);
    body
}

fn apply_c2c_mode(body: &mut serde_json::Value, message: &C2cMessage<'_>) {
    match message.mode {
        QqMode::Passive => {
            match (message.msg_id, message.event_id) {
                (Some(msg_id), _) => body["msg_id"] = msg_id.into(),
                (None, Some(event_id)) => body["event_id"] = event_id.into(),
                (None, None) => {}
            }
            body["msg_seq"] = message.msg_seq.max(1).into();
        }
        QqMode::Wakeup => body["is_wakeup"] = true.into(),
        QqMode::Active => {}
    }
}

/// Path segments come from config; keep them to the openid alphabet.
fn safe_segment(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect()
}

pub async fn send_c2c(
    http: &reqwest::Client,
    api_base: &str,
    token: &AccessToken,
    message: &C2cMessage<'_>,
    context: &AttemptContext,
    at: u64,
) -> ApiResult {
    let url = format!(
        "{}/v2/users/{}/messages",
        api_base.trim_end_matches('/'),
        safe_segment(message.openid)
    );
    // Creating/polling the HTTP request is the attempt boundary. A cancelled
    // future still records an unknown result; token/quota preflights never
    // create this guard and cannot inflate message-attempt totals.
    post_api(
        http,
        url,
        token,
        &c2c_body(message),
        &[message.openid],
        Some((context, message.mode.as_str(), at)),
    )
    .await
    .result
}

/// Group text: active when `msg_id` is absent, passive when it replies to one.
pub fn group_text_body(message: &GroupMessage<'_>) -> serde_json::Value {
    let mut body = serde_json::json!({"msg_type": 0, "content": message.content});
    passive_group_fields(&mut body, message);
    body
}

/// `msg_type=7`. QQ rejects an empty `content` on media, so a blank caption
/// becomes a single space (the official image-only form).
fn media_body(content: &str, file_info: &str) -> serde_json::Value {
    serde_json::json!({
        "msg_type": 7,
        "content": if content.is_empty() { " " } else { content },
        "media": {"file_info": file_info},
    })
}

fn group_media_body(file_info: &str, message: &GroupMessage<'_>) -> serde_json::Value {
    let mut body = media_body(message.content, file_info);
    passive_group_fields(&mut body, message);
    body
}

fn c2c_media_body(file_info: &str, message: &C2cMessage<'_>) -> serde_json::Value {
    let mut body = media_body(message.content, file_info);
    apply_c2c_mode(&mut body, message);
    body
}

fn passive_group_fields(body: &mut serde_json::Value, message: &GroupMessage<'_>) {
    if let Some(msg_id) = message.msg_id {
        body["msg_id"] = msg_id.into();
        body["msg_seq"] = message.msg_seq.max(1).into();
    }
}

pub async fn send_group_text(
    http: &reqwest::Client,
    api_base: &str,
    token: &AccessToken,
    group_openid: &str,
    message: &GroupMessage<'_>,
) -> ApiResult {
    post_group(
        http,
        api_base,
        token,
        group_openid,
        &group_text_body(message),
    )
    .await
}

/// The handles QQ gave a group message it accepted.
///
/// A later message that quotes this one names it by `ref_idx` (as
/// `ref_msg_idx`), so these are the only proof a quote was of us. Both are
/// `None` when QQ took the message but answered without them: the reply still
/// happened, the quote simply cannot be recognised by id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SentIds {
    /// `id`: the message id.
    pub id: Option<String>,
    /// `ext_info.ref_idx`: the index a quote of this message carries.
    pub ref_idx: Option<String>,
}

impl SentIds {
    fn of(reply: &ApiReply) -> Self {
        if !reply.result.ok {
            return Self::default();
        }
        let id = |value: Option<&serde_json::Value>| {
            value
                .and_then(|id| id.as_str())
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
        };
        Self {
            id: id(reply.body.get("id")),
            ref_idx: id(reply
                .body
                .get("ext_info")
                .and_then(|info| info.get("ref_idx"))),
        }
    }
}

/// [`send_group_text`], plus the handles QQ gave the message it accepted.
pub async fn send_group_text_tracked(
    http: &reqwest::Client,
    api_base: &str,
    token: &AccessToken,
    group_openid: &str,
    message: &GroupMessage<'_>,
) -> (ApiResult, SentIds) {
    let reply = post_group_reply(
        http,
        api_base,
        token,
        group_openid,
        &group_text_body(message),
    )
    .await;
    let ids = SentIds::of(&reply);
    (reply.result, ids)
}

pub async fn send_group_image(
    http: &reqwest::Client,
    api_base: &str,
    token: &AccessToken,
    group_openid: &str,
    file_info: &str,
    message: &GroupMessage<'_>,
) -> ApiResult {
    post_group(
        http,
        api_base,
        token,
        group_openid,
        &group_media_body(file_info, message),
    )
    .await
}

/// [`send_group_image`], plus the handles QQ gave the message it accepted.
pub async fn send_group_image_tracked(
    http: &reqwest::Client,
    api_base: &str,
    token: &AccessToken,
    group_openid: &str,
    file_info: &str,
    message: &GroupMessage<'_>,
) -> (ApiResult, SentIds) {
    let reply = post_group_reply(
        http,
        api_base,
        token,
        group_openid,
        &group_media_body(file_info, message),
    )
    .await;
    let ids = SentIds::of(&reply);
    (reply.result, ids)
}

async fn post_group(
    http: &reqwest::Client,
    api_base: &str,
    token: &AccessToken,
    group_openid: &str,
    body: &serde_json::Value,
) -> ApiResult {
    post_group_reply(http, api_base, token, group_openid, body)
        .await
        .result
}

async fn post_group_reply(
    http: &reqwest::Client,
    api_base: &str,
    token: &AccessToken,
    group_openid: &str,
    body: &serde_json::Value,
) -> ApiReply {
    let url = format!(
        "{}/v2/groups/{}/messages",
        api_base.trim_end_matches('/'),
        safe_segment(group_openid)
    );
    post_api(http, url, token, body, &[group_openid], None).await
}

/// What `GET /v2/groups/{id}/info` reported. Only the name is used here;
/// the endpoint is whitelist-only, so a 11253 simply leaves it absent.
pub struct GroupInfo {
    pub name: Option<String>,
    pub result: ApiResult,
}

/// `GET /v2/groups/{id}/info`: the whitelisted source of the real group name.
pub async fn group_info(
    http: &reqwest::Client,
    api_base: &str,
    token: &AccessToken,
    group_openid: &str,
) -> GroupInfo {
    let url = format!(
        "{}/v2/groups/{}/info",
        api_base.trim_end_matches('/'),
        safe_segment(group_openid)
    );
    let response = http
        .get(url)
        .timeout(REQUEST_TIMEOUT)
        .header("Authorization", format!("QQBot {}", token.expose()))
        .send()
        .await;
    let (status, body) = match response {
        Ok(response) => (response.status().as_u16(), read_document(response).await),
        Err(_) => (0, serde_json::Value::Null),
    };
    group_info_from(status, &body)
}

fn group_info_from(status: u16, body: &serde_json::Value) -> GroupInfo {
    let code = body
        .get("err_code")
        .or_else(|| body.get("code"))
        .and_then(|value| value.as_i64())
        .filter(|code| *code != 0);
    let ok = matches!(status, 200..=202) && code.is_none();
    let name = ok
        .then(|| body.get("group_name"))
        .flatten()
        .and_then(|value| value.as_str())
        .map(str::to_string)
        .filter(|name| !name.trim().is_empty());
    GroupInfo {
        name,
        result: ApiResult {
            ok,
            http_status: status,
            code,
            trace_id: None,
        },
    }
}

/// Uploaded rich-media handle plus the upload's result.
pub struct UploadedFile {
    pub file_info: Option<String>,
    pub result: ApiResult,
}

/// `POST /v2/groups/{id}/files` with JPEG/PNG as base64 `file_data`.
pub async fn upload_group_image(
    http: &reqwest::Client,
    api_base: &str,
    token: &AccessToken,
    group_openid: &str,
    png: &[u8],
) -> UploadedFile {
    upload_image(http, api_base, token, "groups", group_openid, png).await
}

/// `POST /v2/users/{id}/files` with JPEG/PNG as base64 `file_data`.
pub async fn upload_c2c_image(
    http: &reqwest::Client,
    api_base: &str,
    token: &AccessToken,
    openid: &str,
    png: &[u8],
) -> UploadedFile {
    upload_image(http, api_base, token, "users", openid, png).await
}

/// QQ takes PNG and JPEG for `file_type: 1` and nothing else. The panel accepts
/// whatever people upload, so the conversion happens here, once, at the boundary
/// — a GIF or WebP sticker is decoded and its first frame re-encoded as PNG
/// instead of failing with 850019 far away from the cause.
fn as_qq_image(bytes: &[u8]) -> Option<(std::borrow::Cow<'_, [u8]>, &'static str)> {
    use std::borrow::Cow;
    match image::guess_format(bytes) {
        Ok(image::ImageFormat::Png) => return Some((Cow::Borrowed(bytes), "sticker.png")),
        Ok(image::ImageFormat::Jpeg) => return Some((Cow::Borrowed(bytes), "sticker.jpg")),
        _ => {}
    }
    let decoded = image::load_from_memory(bytes).ok()?;
    let mut png = Vec::new();
    decoded
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some((Cow::Owned(png), "sticker.png"))
}

async fn upload_image(
    http: &reqwest::Client,
    api_base: &str,
    token: &AccessToken,
    kind: &str,
    openid: &str,
    png: &[u8],
) -> UploadedFile {
    let Some((bytes, file_name)) = as_qq_image(png) else {
        tracing::warn!("QQ 图片上传：这张图既不是 PNG/JPEG 也解不出来，已跳过");
        return UploadedFile {
            file_info: None,
            result: ApiResult {
                ok: false,
                http_status: 0,
                code: None,
                trace_id: None,
            },
        };
    };
    let url = format!(
        "{}/v2/{kind}/{}/files",
        api_base.trim_end_matches('/'),
        safe_segment(openid)
    );
    let body = serde_json::json!({
        "file_type": 1,
        "srv_send_msg": false,
        "file_name": file_name,
        "file_data": base64(&bytes),
    });
    let reply = post_api(http, url, token, &body, &[openid], None).await;
    let file_info = reply
        .body
        .get("file_info")
        .or_else(|| {
            reply
                .body
                .get("data")
                .and_then(|data| data.get("file_info"))
        })
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    UploadedFile {
        file_info,
        result: reply.result,
    }
}

pub async fn send_c2c_image(
    http: &reqwest::Client,
    api_base: &str,
    token: &AccessToken,
    file_info: &str,
    message: &C2cMessage<'_>,
    context: &AttemptContext,
    at: u64,
) -> ApiResult {
    let url = format!(
        "{}/v2/users/{}/messages",
        api_base.trim_end_matches('/'),
        safe_segment(message.openid)
    );
    post_api(
        http,
        url,
        token,
        &c2c_media_body(file_info, message),
        &[message.openid],
        Some((context, message.mode.as_str(), at)),
    )
    .await
    .result
}

struct ApiReply {
    result: ApiResult,
    body: serde_json::Value,
}

async fn post_api(
    http: &reqwest::Client,
    url: String,
    token: &AccessToken,
    body: &serde_json::Value,
    sensitive: &[&str],
    attempt: Option<(&AttemptContext, &'static str, u64)>,
) -> ApiReply {
    let mut record = attempt.map(|(context, mode, at)| AttemptRecord::new(context, mode, at));
    let response = http
        .post(url)
        .timeout(REQUEST_TIMEOUT)
        .header("Authorization", format!("QQBot {}", token.expose()))
        .json(body)
        .send()
        .await;
    let response = match response {
        Ok(response) => response,
        Err(_) => {
            let result = ApiResult {
                ok: false,
                http_status: 0,
                code: None,
                trace_id: None,
            };
            if let Some(record) = record.as_mut() {
                record.complete(&result);
            }
            return ApiReply {
                result,
                body: serde_json::Value::Null,
            };
        }
    };
    let status = response.status().as_u16();
    let clean_trace = |raw: &str| {
        let mut clean = raw.to_string();
        for secret in std::iter::once(token.expose()).chain(sensitive.iter().copied()) {
            if !secret.is_empty() {
                clean = clean.replace(secret, "<set>");
            }
        }
        crate::logging::safe_text(&clean, 80)
    };
    let header_trace = response
        .headers()
        .get("x-tps-trace-id")
        .and_then(|value| value.to_str().ok())
        .map(clean_trace);
    let body: serde_json::Value = read_document(response).await;
    let code = body
        .get("err_code")
        .or_else(|| body.get("code"))
        .and_then(|value| value.as_i64())
        .filter(|code| *code != 0);
    let trace_id = header_trace.or_else(|| {
        body.get("trace_id")
            .and_then(|value| value.as_str())
            .map(clean_trace)
    });
    // 201/202 are "async success" but may carry an error body instead of
    // the message id.
    let ok = matches!(status, 200..=202) && code.is_none() && body.get("id").is_some();
    let result = ApiResult {
        ok,
        http_status: status,
        code,
        trace_id,
    };
    if let Some(record) = record.as_mut() {
        record.complete(&result);
    }
    ApiReply { result, body }
}

/// RFC 4648 base64. The upload API takes `file_data` as a string and the
/// dependency would only be used here, so the alphabet lives next to it.
fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let word = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[(word >> 18) as usize & 63] as char);
        out.push(ALPHABET[(word >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(word >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[word as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

struct AttemptRecord<'a> {
    context: &'a AttemptContext,
    mode: &'static str,
    at: u64,
    result: Option<ApiResult>,
}

impl<'a> AttemptRecord<'a> {
    fn new(context: &'a AttemptContext, mode: &'static str, at: u64) -> Self {
        Self {
            context,
            mode,
            at,
            result: None,
        }
    }

    fn complete(&mut self, result: &ApiResult) {
        self.result = Some(result.clone());
    }
}

impl Drop for AttemptRecord<'_> {
    fn drop(&mut self) {
        let result = self.result.as_ref();
        crate::events::emit_at(
            self.at,
            self.context.event(
                self.mode,
                result.is_some_and(|result| result.ok),
                result.and_then(|result| result.code),
                result.and_then(|result| result.trace_id.clone()),
            ),
        );
    }
}

/// `GET {api_base}/gateway` → the WebSocket URL.
pub async fn gateway_url(
    http: &reqwest::Client,
    api_base: &str,
    token: &AccessToken,
) -> Result<String, ApiResult> {
    let response = http
        .get(format!("{}/gateway", api_base.trim_end_matches('/')))
        .timeout(REQUEST_TIMEOUT)
        .header("Authorization", format!("QQBot {}", token.expose()))
        .send()
        .await
        .map_err(|_| ApiResult {
            ok: false,
            http_status: 0,
            code: None,
            trace_id: None,
        })?;
    let status = response.status().as_u16();
    let body: serde_json::Value = read_document(response).await;
    match body.get("url").and_then(|url| url.as_str()) {
        Some(url) if status == 200 && (url.starts_with("wss://") || url.starts_with("ws://")) => {
            Ok(url.to_string())
        }
        _ => Err(ApiResult {
            ok: false,
            http_status: status,
            code: body
                .get("code")
                .or_else(|| body.get("err_code"))
                .and_then(|code| code.as_i64()),
            trace_id: None,
        }),
    }
}

/// QQ bodies are small; cap them (64 KiB) so a broken proxy cannot fill memory.
pub(crate) async fn read_document<T: serde::de::DeserializeOwned + Default>(
    response: reqwest::Response,
) -> T {
    crate::plugins::http::response_bytes_limited(response, 64 * 1024)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sticker_is_converted_to_something_qq_accepts() {
        // PNG and JPEG go up untouched: re-encoding a JPEG would only lose
        // quality and time.
        let png = {
            let image = image::RgbaImage::from_pixel(2, 2, image::Rgba([1, 2, 3, 255]));
            let mut bytes = Vec::new();
            image
                .write_to(
                    &mut std::io::Cursor::new(&mut bytes),
                    image::ImageFormat::Png,
                )
                .unwrap();
            bytes
        };
        let (bytes, name) = as_qq_image(&png).expect("a png is already fine");
        assert_eq!(bytes.as_ref(), png.as_slice());
        assert_eq!(name, "sticker.png");

        let mut jpeg = Vec::new();
        let image = image::RgbImage::from_pixel(2, 2, image::Rgb([9, 9, 9]));
        image
            .write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        let (bytes, name) = as_qq_image(&jpeg).expect("a jpeg is already fine");
        assert_eq!(bytes.as_ref(), jpeg.as_slice());
        assert_eq!(name, "sticker.jpg");

        // A one-frame GIF is not PNG/JPEG, so it is decoded and re-encoded:
        // that is the difference between a sticker that sends and 850019.
        let mut gif = Vec::new();
        {
            use image::codecs::gif::GifEncoder;
            let mut encoder = GifEncoder::new(&mut gif);
            encoder
                .encode(
                    image::RgbaImage::from_pixel(2, 2, image::Rgba([7, 8, 9, 255])).as_raw(),
                    2,
                    2,
                    image::ExtendedColorType::Rgba8,
                )
                .unwrap();
        }
        let (bytes, name) = as_qq_image(&gif).expect("a gif is converted");
        assert_eq!(name, "sticker.png");
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");

        // Garbage is refused here, with a log line, instead of at QQ.
        assert!(as_qq_image(b"not an image").is_none());
    }

    #[test]
    fn base64_pads_like_rfc4648() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn group_text_reply_carries_msg_id() {
        let active = group_text_body(&GroupMessage {
            content: "hi",
            msg_id: None,
            msg_seq: 1,
        });
        assert_eq!(active["msg_type"], 0);
        assert!(active.get("msg_id").is_none());
        assert!(active.get("msg_seq").is_none());

        let passive = group_text_body(&GroupMessage {
            content: "hi",
            msg_id: Some("m1"),
            msg_seq: 0,
        });
        assert_eq!(passive["msg_id"], "m1");
        assert_eq!(passive["msg_seq"], 1);
    }

    #[test]
    fn group_info_reads_the_name_and_surfaces_the_whitelist_error() {
        let info = group_info_from(
            200,
            &serde_json::json!({"group_openid": "id", "group_name": "读书分享会"}),
        );
        assert_eq!(info.name.as_deref(), Some("读书分享会"));
        assert!(info.result.ok);

        let denied = group_info_from(403, &serde_json::json!({"code": 11253}));
        assert_eq!(denied.name, None);
        assert_eq!(denied.result.code, Some(11253));
        assert!(!denied.result.ok);
    }

    #[test]
    fn group_image_is_msg_type_7_with_file_info() {
        let body = group_media_body(
            "info",
            &GroupMessage {
                content: "",
                msg_id: Some("m1"),
                msg_seq: 1,
            },
        );
        assert_eq!(body["msg_type"], 7);
        assert_eq!(body["content"], " ");
        assert_eq!(body["media"]["file_info"], "info");
        assert_eq!(body["msg_id"], "m1");
        assert_eq!(body["msg_seq"], 1);
    }

    #[test]
    fn c2c_image_carries_the_passive_seq() {
        let body = c2c_media_body(
            "info",
            &C2cMessage {
                openid: "o",
                content: "封面",
                markdown: false,
                mode: QqMode::Passive,
                msg_id: Some("m1"),
                event_id: None,
                msg_seq: 3,
            },
        );
        assert_eq!(body["msg_type"], 7);
        assert_eq!(body["content"], "封面");
        assert_eq!(body["msg_id"], "m1");
        assert_eq!(body["msg_seq"], 3);
        assert!(body.get("is_wakeup").is_none());
    }

    #[test]
    fn active_group_cover_has_no_msg_id() {
        let body = group_media_body(
            "info",
            &GroupMessage {
                content: "🟢 主频道 开播了",
                msg_id: None,
                msg_seq: 1,
            },
        );
        assert_eq!(body["msg_type"], 7);
        assert_eq!(body["content"], "🟢 主频道 开播了");
        assert!(body.get("msg_id").is_none());
        assert!(body.get("msg_seq").is_none());
    }
}
