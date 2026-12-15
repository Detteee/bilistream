//! SG measures the UPOS routes advertised by Bilibili. Only the selected
//! route's public preupload parameters are needed after the test.
use super::submit;
use crate::plugins::http;
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::{Duration, Instant};

const PROBE_LIST: &str = "https://member.bilibili.com/preupload?r=probe";
const MAX_LINES: usize = 8;
const LINE_TIMEOUT: Duration = Duration::from_secs(5);
const MIB: usize = 1024 * 1024;
pub(crate) const MAX_CHUNKS: u8 = 32;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(crate) struct Route {
    #[serde(rename(deserialize = "upcdn"))]
    pub line: String,
    pub zone: String,
    pub probe_version: u32,
}

impl Route {
    pub(crate) fn fixed(line: &str) -> Option<Self> {
        matches!(line, "alia" | "txa" | "auto").then(|| Self {
            line: line.into(),
            zone: "cs".into(),
            probe_version: 20221109,
        })
    }
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub(crate) struct Network {
    pub revision: u64,
    #[serde(flatten)]
    pub route: Route,
    pub limit: u8,
}

impl Network {
    pub(super) fn parallelism(&self, chunk_size: u64) -> usize {
        // The queue has one recording in flight and a 128 MiB chunk budget.
        usize::from(self.limit).min((128 * MIB as u64 / chunk_size) as usize)
    }
}

#[derive(Clone, Serialize)]
pub(crate) struct Measurement {
    #[serde(flatten)]
    pub route: Route,
    pub elapsed_ms: Option<f64>,
    pub error: Option<&'static str>,
}

#[derive(Clone, Serialize)]
pub(crate) struct Report {
    pub tested_at: u64,
    pub sample_bytes: usize,
    pub results: Vec<Measurement>,
}

impl Report {
    pub(super) fn fastest(&self) -> Option<&Route> {
        self.results
            .iter()
            .find(|item| item.elapsed_ms.is_some())
            .map(|item| &item.route)
    }
}

fn candidate(row: &Value) -> Option<(Route, Url)> {
    if row["os"] != "upos" {
        return None;
    }
    let route: Route = serde_urlencoded::from_str(row["query"].as_str()?).ok()?;
    let valid_code = |s: &str| {
        !s.is_empty()
            && s.len() <= 24
            && s.bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    };
    if !valid_code(&route.line) || !valid_code(&route.zone) || route.line == "auto" {
        return None;
    }
    let raw = row["probe_url"].as_str()?;
    let url = if raw.starts_with("//") {
        Url::parse(&format!("https:{raw}")).ok()?
    } else {
        Url::parse(raw).ok()?
    };
    let domain = url.domain()?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/OK"
        || !domain.starts_with("upos-")
        || !(domain.ends_with(".bilivideo.com") || domain.ends_with(".bilivideo.cn"))
    {
        return None;
    }
    Some((route, url))
}

fn sample_size(probe: &Value) -> usize {
    // biliup's GET probes measure request time only. POST sizes are in MiB.
    if !probe["get"].is_null() {
        return 0;
    }
    let size = probe["post"].as_f64().filter(|v| *v > 0.0).unwrap_or(0.1);
    ((size * MIB as f64) as usize).clamp(1, 4 * MIB)
}

async fn measure(client: &Client, url: Url, bytes: usize) -> Result<f64, &'static str> {
    let request = if bytes == 0 {
        client.get(url)
    } else {
        client.post(url).body(vec![0u8; bytes])
    };
    let start = Instant::now();
    let response = request.timeout(LINE_TIMEOUT).send().await.map_err(|e| {
        if e.is_timeout() {
            "测速超时"
        } else {
            "连接失败"
        }
    })?;
    if !response.status().is_success() {
        return Err("测速请求被拒绝");
    }
    http::response_bytes_limited(response, 64 * 1024)
        .await
        .map_err(|_| "测速响应异常")?;
    Ok(start.elapsed().as_secs_f64() * 1000.0)
}

async fn compare(client: &Client, candidates: Vec<(Route, Url)>, sample_bytes: usize) -> Report {
    let mut results = Vec::new();
    for (route, url) in candidates {
        let result = measure(client, url, sample_bytes).await;
        results.push(Measurement {
            route,
            elapsed_ms: result.ok(),
            error: result.err(),
        });
    }
    results.sort_by(|a, b| {
        a.elapsed_ms
            .unwrap_or(f64::INFINITY)
            .total_cmp(&b.elapsed_ms.unwrap_or(f64::INFINITY))
    });
    Report {
        tested_at: crate::storage::now(),
        sample_bytes,
        results,
    }
}

pub(super) async fn probe() -> Result<Report, &'static str> {
    let client = submit::client()?;
    let error = "获取 B 站上传线路失败，请稍后重试";
    let response = client
        .get(PROBE_LIST)
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .and_then(|response| response.error_for_status())
        .map_err(|_| error)?;
    let bytes = http::response_bytes_limited(response, 128 * 1024)
        .await
        .map_err(|_| error)?;
    let body: Value = serde_json::from_slice(&bytes).map_err(|_| error)?;
    if body["OK"] != 1 {
        return Err(error);
    }
    let mut candidates = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (route, url) in body["lines"]
        .as_array()
        .ok_or(error)?
        .iter()
        .filter_map(candidate)
    {
        if seen.insert(route.line.clone()) {
            candidates.push((route, url));
        }
        if candidates.len() == MAX_LINES {
            break;
        }
    }
    if candidates.is_empty() {
        return Err("B 站未提供可测速的 UPOS 线路");
    }
    Ok(compare(&client, candidates, sample_size(&body["probe"])).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::uploads::Queue;
    use serde_json::json;

    #[test]
    fn upos_routes_keep_advertised_parameters_and_bounded_transfer() {
        let mut row = json!({"os":"upos","query":"probe_version=20250923&upcdn=txa&zone=cs",
            "probe_url":"//upos-cs-upcdntxa.bilivideo.com/OK"});
        let (line, url) = candidate(&row).unwrap();
        assert_eq!(line.line, "txa");
        assert_eq!(line.probe_version, 20250923);
        assert_eq!(url.scheme(), "https");
        assert_eq!(sample_size(&json!({"post":1})), MIB);
        assert_eq!(sample_size(&json!({"get":1})), 0);
        assert_eq!(sample_size(&json!({"post":128})), 4 * MIB);
        for invalid in [
            "http://upos-cs-upcdntxa.bilivideo.com/OK",
            "https://example.org/OK",
            "//upos-test.bilivideo.com/other",
        ] {
            row["probe_url"] = json!(invalid);
            assert!(candidate(&row).is_none());
        }
    }

    #[tokio::test]
    async fn rank_only_completed_routes_and_send_the_requested_bytes() {
        use axum::{
            body::Bytes,
            routing::{get, post},
            Router,
        };
        crate::install_crypto_provider();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new()
            .route(
                "/post",
                post(|body: Bytes| async move {
                    assert_eq!(body.len(), 1024);
                    assert!(body.iter().all(|byte| *byte == 0));
                    "OK"
                }),
            )
            .route("/get", get(|| async { "OK" }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = Client::builder().no_proxy().build().unwrap();
        let target = |line: &str, path: &str| {
            (
                Route::fixed(line).unwrap(),
                Url::parse(&format!("http://{addr}/{path}")).unwrap(),
            )
        };
        let report = compare(
            &client,
            vec![target("alia", "missing"), target("txa", "post")],
            1024,
        )
        .await;
        assert_eq!(report.fastest().unwrap().line, "txa");
        assert_eq!(report.results.len(), 2);
        assert!(report.results[1].error.is_some());
        assert!(compare(&client, vec![target("alia", "missing")], 1024)
            .await
            .fastest()
            .is_none());
        assert!(compare(&client, vec![target("alia", "get")], 0)
            .await
            .fastest()
            .is_some());
        server.abort();
    }

    #[tokio::test]
    async fn preview_and_live_share_selection_and_keep_revision_checks() {
        let path = std::env::temp_dir().join(format!("bilistream-network-{}", std::process::id()));
        let preview = Queue::open(&path, true).unwrap();
        let mut network = preview.network().await.unwrap();
        assert_eq!(network.route.line, "alia");
        assert_eq!(network.limit, 8);
        network.limit = 0;
        assert!(preview.save_network(network.clone()).await.is_err());
        network.limit = MAX_CHUNKS + 1;
        assert!(preview.save_network(network.clone()).await.is_err());
        network.route = Route::fixed("txa").unwrap();
        network.limit = 12;
        assert_eq!(network.parallelism(4 * MIB as u64), 12);
        assert_eq!(network.parallelism(32 * MIB as u64), 4);
        assert!(preview.save_network(network.clone()).await.unwrap());
        assert!(!preview.save_network(network.clone()).await.unwrap());
        drop(preview);
        network.revision = 1;
        let live = Queue::open(&path, false).unwrap();
        assert_eq!(live.network().await.unwrap(), network);
        drop(live);
        std::fs::remove_dir_all(path).unwrap();
    }
}
