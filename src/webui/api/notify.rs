//! `/api/notify*`: QQ 通知 settings, status, test send and openid binding.
//!
//! Settings live in their own store records (`notify-config`,
//! `notify-secrets`, `notify-openid`) with their own revisions, so saving
//! here never makes `/api/config` answer 409, and the other way round.
//!
//! The admin openid is write-only: responses carry `openid_set`,
//! `openid_bound_at` and `openid_revision`, never the value. Writes go
//! through the single writer (`notify::check_writer`) and refusals use the
//! contract's 409 body `{success:false, message, data:{code, ...}}`.

use super::ApiResponse;
use crate::notify::{
    self, bind::BindMode, config::validate, store, Command, NotifyConfig, Refusal,
};
use crate::webui::listen::{AuthGeneration, AuthState};
use axum::http::HeaderMap;
use axum::{http::StatusCode, response::IntoResponse, response::Response, Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

#[path = "notify_forward.rs"]
pub(crate) mod forwarded;

/// `/api/notify/llm/*`: relay credentials and the assistant's memory.
#[path = "notify_llm.rs"]
pub(crate) mod llm_api;

#[path = "notify_fonts.rs"]
pub(crate) mod fonts_api;

/// Stable code on a 503 that carries none of its own (never a bare 503).
pub const UNAVAILABLE_CODE: &str = "notify_unavailable";

pub(super) fn reply(
    status: StatusCode,
    data: Option<Value>,
    message: impl Into<String>,
) -> Response {
    let message = message.into();
    let data = if status == StatusCode::SERVICE_UNAVAILABLE {
        match data {
            Some(Value::Object(mut map)) => {
                map.entry("code").or_insert_with(|| json!(UNAVAILABLE_CODE));
                Some(Value::Object(map))
            }
            None => Some(json!({ "code": UNAVAILABLE_CODE })),
            other => other,
        }
    } else {
        data
    };
    (
        status,
        Json(ApiResponse {
            success: status.is_success(),
            data,
            message: (!message.is_empty()).then_some(message),
        }),
    )
        .into_response()
}

/// Same check as the membership routes: same Origin and the credential
/// generation that admitted the request (no cross-site simple POSTs).
pub(super) fn mutation_allowed(
    auth: &AuthState,
    headers: &HeaderMap,
    generation: Option<Extension<AuthGeneration>>,
) -> bool {
    auth.browser_mutation_allowed(headers, generation.map(|Extension(g)| g))
}

fn refused(refusal: Refusal) -> Response {
    let status = if refusal.code() == "profile_too_large" {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::CONFLICT
    };
    reply(status, Some(refusal.data), refusal.message)
}

pub(super) fn forbidden_origin() -> Response {
    reply(
        StatusCode::FORBIDDEN,
        None,
        "登录已失效或请求来源无效，请刷新页面",
    )
}

fn io_status(error: &std::io::Error) -> StatusCode {
    match error.kind() {
        std::io::ErrorKind::WouldBlock => StatusCode::CONFLICT,
        std::io::ErrorKind::InvalidInput | std::io::ErrorKind::InvalidData => {
            StatusCode::BAD_REQUEST
        }
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

mod projection;
pub use projection::*;
mod settings;
pub use settings::*;
mod credentials;
pub use credentials::*;
mod binding;
pub use binding::*;
mod peer;
pub(crate) use peer::*;
mod status;
pub use status::*;
mod groups;
pub use groups::*;

#[cfg(test)]
mod tests;
