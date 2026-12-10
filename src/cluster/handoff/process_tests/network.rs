use super::*;
use axum::body::{to_bytes, Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use std::collections::HashSet;
use tokio::io::AsyncReadExt;

#[derive(Default, Serialize)]
pub(super) struct Faults {
    #[serde(skip)]
    pub names: HashMap<String, String>,
    #[serde(skip)]
    pub blocked: HashSet<(String, String)>,
    pub blocked_stops: HashSet<String>,
    pub drop_stop_replies: usize,
    pub dropped_replies: usize,
    pub drop_handoff_replies: usize,
    pub dropped_handoff_replies: usize,
    pub blocked_requests: usize,
    pub signed_requests: usize,
    pub stop_request_ids: HashMap<String, usize>,
    pub mode_events: Vec<Value>,
    pub mode_payloads: Vec<Value>,
    pub handoff_requests: Vec<Value>,
}

#[derive(Default, Serialize)]
pub(super) struct Media {
    pub bytes: HashMap<String, u64>,
    pub active: HashMap<String, usize>,
    pub max_active: usize,
    pub events: Vec<Value>,
}

#[derive(Clone)]
struct Proxy {
    target: String,
    internal: SocketAddr,
    faults: Arc<Mutex<Faults>>,
    client: reqwest::Client,
}

fn field<'a>(bytes: &mut &'a [u8]) -> Option<&'a [u8]> {
    let length = u64::from_be_bytes(bytes.get(..8)?.try_into().ok()?) as usize;
    let value = bytes.get(8..8usize.checked_add(length)?)?;
    *bytes = bytes.get(8 + length..)?;
    Some(value)
}

fn sender(headers: &axum::http::HeaderMap) -> Option<String> {
    let encoded = headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix(crate::cluster::peer_auth::AUTH_SCHEME)?;
    let bytes = URL_SAFE_NO_PAD.decode(encoded).ok()?;
    let mut envelope = bytes.as_slice();
    let mut metadata = field(&mut envelope)?;
    field(&mut metadata)?;
    field(&mut metadata)?;
    String::from_utf8(field(&mut metadata)?.to_vec()).ok()
}

async fn forward(State(proxy): State<Proxy>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let Ok(body) = to_bytes(body, 3 * 1024 * 1024).await else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let sender = sender(&parts.headers)
        .and_then(|sender| proxy.faults.lock().unwrap().names.get(&sender).cloned());
    let is_mode = parts.uri.path() == "/api/cluster/apply-node-mode";
    let mode: Value = if is_mode {
        serde_json::from_slice(&body).unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    {
        let mut faults = proxy.faults.lock().unwrap();
        if let Some(sender) = sender.as_ref() {
            faults.signed_requests += 1;
            if faults
                .blocked
                .contains(&(sender.clone(), proxy.target.clone()))
            {
                faults.blocked_requests += 1;
                return StatusCode::GATEWAY_TIMEOUT.into_response();
            }
        }
        if parts.uri.path() == "/api/cluster/handoff" {
            faults.handoff_requests.push(json!({
                "sender": sender,
                "target": proxy.target,
                "payload": serde_json::from_slice::<Value>(&body).unwrap()
            }));
        }
        if is_mode {
            if mode["active"] == false && faults.blocked_stops.contains(&proxy.target) {
                faults.blocked_requests += 1;
                return StatusCode::GATEWAY_TIMEOUT.into_response();
            }
            faults.mode_events.push(json!({"sender":sender,"target":proxy.target,"active":mode["active"],"request_id":mode["precondition"]["request_id"]}));
            faults
                .mode_payloads
                .push(json!({"target":proxy.target,"payload":mode}));
            if mode["active"] == false {
                if let Some(id) = mode["precondition"]["request_id"].as_str() {
                    *faults.stop_request_ids.entry(id.into()).or_default() += 1;
                }
            }
        }
    }
    let url = format!("http://{}{}", proxy.internal, parts.uri);
    let reply = proxy
        .client
        .request(parts.method, url)
        .headers(parts.headers)
        .body(body)
        .send()
        .await;
    let Ok(reply) = reply else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let status = reply.status();
    let headers = reply.headers().clone();
    let Ok(body) = reply.bytes().await else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    {
        let mut faults = proxy.faults.lock().unwrap();
        if parts.uri.path() == "/api/cluster/handoff"
            && faults.drop_handoff_replies > 0
            && serde_json::from_slice::<Value>(&body)
                .ok()
                .is_some_and(|value| value["success"] == true)
        {
            faults.drop_handoff_replies -= 1;
            faults.dropped_handoff_replies += 1;
            return StatusCode::GATEWAY_TIMEOUT.into_response();
        }
        if proxy.target == "jp"
            && is_mode
            && mode["active"] == false
            && faults.drop_stop_replies > 0
            && serde_json::from_slice::<Value>(&body)
                .ok()
                .is_some_and(|value| value["success"] == true)
        {
            faults.drop_stop_replies -= 1;
            faults.dropped_replies += 1;
            return StatusCode::GATEWAY_TIMEOUT.into_response();
        }
    }
    let mut response = Response::new(Body::from(Bytes::from(body.to_vec())));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}

pub(super) fn proxy(
    listener: tokio::net::TcpListener,
    target: String,
    internal: SocketAddr,
    faults: Arc<Mutex<Faults>>,
) -> tokio::task::JoinHandle<()> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap();
    let app = Router::new().fallback(forward).with_state(Proxy {
        target,
        internal,
        faults,
        client,
    });
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    })
}

pub(super) fn receiver(
    listener: tokio::net::TcpListener,
    node: String,
    media: Arc<Mutex<Media>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut connections = tokio::task::JoinSet::new();
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            {
                let mut media = media.lock().unwrap();
                *media.active.entry(node.clone()).or_default() += 1;
                media.max_active = media.max_active.max(media.active.values().sum());
                media
                    .events
                    .push(json!({"node":node,"event":"connect","at":crate::cluster::now_secs()}));
            }
            let media = media.clone();
            let node = node.clone();
            connections.spawn(async move {
                let mut buffer = [0u8; 32 * 1024];
                loop {
                    match stream.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(count) => {
                            *media.lock().unwrap().bytes.entry(node.clone()).or_default() +=
                                count as u64
                        }
                    }
                }
                let mut media = media.lock().unwrap();
                *media.active.get_mut(&node).unwrap() -= 1;
                media.events.push(
                    json!({"node":node,"event":"disconnect","at":crate::cluster::now_secs()}),
                );
            });
            while connections.try_join_next().is_some() {}
        }
    })
}
