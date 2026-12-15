//! UPOS and web submission fields checked against biliup 6235df6a861d2778aae5d55519cb87e9c9298a0b.
use super::{queue::Queue, Job, Network, Phase, Platform, Route, Service};
use crate::config::Credentials;
use crate::plugins::{bilibili::bili_credential_cookie, http};
use base64::Engine as _;
use futures_util::{stream, StreamExt};
use reqwest::{Client, RequestBuilder, Url};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

const MEMBER: &str = "https://member.bilibili.com";
type Failure = &'static str;

fn query(base: &str, fields: Value) -> Result<Url, Failure> {
    let mut url = Url::parse(base).map_err(|_| "投稿地址无效")?;
    url.set_query(Some(
        &serde_urlencoded::to_string(fields).map_err(|_| "投稿参数无效")?,
    ));
    Ok(url)
}

pub(super) fn client() -> Result<Client, Failure> {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .user_agent(
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/143.0.0.0 Safari/537.36",
        )
        .build()
        .map_err(|_| "无法初始化投稿连接")
}

async fn request(builder: RequestBuilder, failure: Failure) -> Result<Value, Failure> {
    let response = builder.send().await.map_err(|_| failure)?;
    if !response.status().is_success() {
        return Err(failure);
    }
    http::response_json_limited(response)
        .await
        .map_err(|_| failure)
}

pub(super) async fn valid_login(login: &Credentials) -> Option<bool> {
    let response = request(
        client()
            .ok()?
            .get("https://api.bilibili.com/x/web-interface/nav")
            .header("Cookie", bili_credential_cookie(login)),
        "无法验证登录",
    )
    .await
    .ok()?;
    response["data"]["isLogin"].as_bool()
}

#[derive(Deserialize)]
struct Bucket {
    endpoint: String,
    upos_uri: String,
    auth: String,
    biz_id: u64,
    chunk_size: u64,
}

impl Bucket {
    fn url(&self) -> Result<Url, Failure> {
        let invalid = "上传地址无效";
        let host = self
            .endpoint
            .strip_prefix("//")
            .or_else(|| self.endpoint.strip_prefix("https://"))
            .ok_or(invalid)?;
        let object = self.upos_uri.strip_prefix("upos://").ok_or(invalid)?;
        let url = Url::parse(&format!("https://{host}/{object}")).map_err(|_| invalid)?;
        if !url.domain().is_some_and(|d| {
            d.ends_with(".bilivideo.com")
                || d.ends_with(".bilivideo.cn")
                || d.ends_with(".bilibili.com")
        }) {
            return Err(invalid);
        }
        Ok(url)
    }
}

struct Multipart<'a> {
    client: &'a Client,
    network: &'a Network,
    bucket: Bucket,
    url: Url,
    upload_id: String,
    total: u64,
}

fn preupload_url(route: &Route, name: &str, total: u64) -> Result<Url, Failure> {
    query(
        &format!("{MEMBER}/preupload"),
        json!({"zone":route.zone, "upcdn":route.line, "probe_version":route.probe_version,
            "r":"upos", "profile":"ugcupos/bup", "ssl":0, "version":"2.14.0", "build":2140000,
            "name":name,"size":total}),
    )
}

impl<'a> Multipart<'a> {
    async fn begin(
        client: &'a Client,
        network: &'a Network,
        login: &Credentials,
        name: &str,
        total: u64,
    ) -> Result<Self, Failure> {
        let url = preupload_url(&network.route, name, total)?;
        let response = request(
            client
                .get(url)
                .header("Cookie", bili_credential_cookie(login)),
            "申请上传地址失败，请检查投稿登录",
        )
        .await?;
        let bucket: Bucket = serde_json::from_value(response).map_err(|_| "B 站未返回上传参数")?;
        if !(1..=128 * 1024 * 1024).contains(&bucket.chunk_size)
            || total.div_ceil(bucket.chunk_size) > 100_000
        {
            return Err("分片大小或数量异常");
        }
        let url = bucket.url()?;
        let response = request(
            client
                .post(format!("{url}?uploads&output=json"))
                .header("X-Upos-Auth", &bucket.auth),
            "初始化分片上传失败",
        )
        .await?;
        let upload_id = response["upload_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("缺少上传编号")?
            .to_owned();
        Ok(Self {
            client,
            network,
            bucket,
            url,
            upload_id,
            total,
        })
    }

    async fn send_chunk(&self, path: &Path, index: u64, count: u64) -> Result<u64, Failure> {
        let start = index * self.bucket.chunk_size;
        let size = (self.total - start).min(self.bucket.chunk_size);
        let mut file = tokio::fs::File::open(path)
            .await
            .map_err(|_| "分 P 文件不可用")?;
        file.seek(std::io::SeekFrom::Start(start))
            .await
            .map_err(|_| "无法定位分片")?;
        let mut data = vec![0; size as usize];
        file.read_exact(&mut data)
            .await
            .map_err(|_| "分片读取失败")?;
        let url = query(
            self.url.as_str(),
            json!({"uploadId":self.upload_id,"chunk":index,"chunks":count,"total":self.total,
                "size":size,"partNumber":index+1,"start":start,"end":start+size}),
        )?;
        let response = self
            .client
            .put(url)
            .header("X-Upos-Auth", &self.bucket.auth)
            .timeout(Duration::from_secs(240))
            .body(data)
            .send()
            .await
            .map_err(|_| "分片上传连接中断")?;
        if !response.status().is_success() {
            return Err("B 站拒绝分片上传");
        }
        http::response_bytes_limited(response, 64 * 1024)
            .await
            .map_err(|_| "分片上传响应异常")?;
        Ok(size)
    }

    async fn transfer(&self, path: &Path, queue: &Queue, job: &mut Job) -> Result<String, Failure> {
        let count = self.total.div_ceil(self.bucket.chunk_size);
        // Concurrent chunks can finish out of order. Each successful range is
        // accounted exactly once, and completion lists them in file order.
        let parallel = self.network.parallelism(self.bucket.chunk_size);
        let mut chunks = stream::iter(0..count)
            .map(|i| self.send_chunk(path, i, count))
            .buffer_unordered(parallel);
        while let Some(sent) = chunks.next().await {
            job.parts[job.current - 1].sent += sent?;
            queue.save(job).await.map_err(|_| "无法保存上传进度")?;
        }
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("文件名无效")?;
        let parts: Vec<_> = (1..=count)
            .map(|index| json!({"partNumber":index,"eTag":"etag"}))
            .collect();
        let url = query(
            self.url.as_str(),
            json!({"name":name,"uploadId":self.upload_id,"biz_id":self.bucket.biz_id,"output":"json","profile":"ugcupos/bup"}),
        )?;
        let result = request(
            self.client
                .post(url)
                .header("X-Upos-Auth", &self.bucket.auth)
                .json(&json!({"parts":parts})),
            "分片合并请求失败",
        )
        .await?;
        if result["OK"] != 1 {
            return Err("B 站未完成分片合并");
        }
        Path::new(&self.bucket.upos_uri)
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_owned)
            .ok_or("分 P 标识无效")
    }
}

async fn cover(
    client: &Client,
    member: &str,
    login: &Credentials,
    platform: Platform,
    directory: &Path,
) -> Result<String, Failure> {
    if platform == Platform::Twitch {
        return Ok(String::new());
    }
    let data = tokio::fs::read(directory.join("source.jpg"))
        .await
        .map_err(|_| "YouTube 缩略图不可用")?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(data);
    let result = request(
        client
            .post(format!("{member}/x/vu/web/cover/up"))
            .header("Cookie", bili_credential_cookie(login))
            .form(
                &json!({"csrf":login.bili_jct,"cover":format!("data:image/jpeg;base64,{encoded}")}),
            ),
        "封面上传失败",
    )
    .await?;
    if result["code"] != 0 {
        return Err("B 站拒绝封面");
    }
    result["data"]["url"]
        .as_str()
        .filter(|url| !url.is_empty())
        .map(str::to_owned)
        .ok_or("B 站未返回封面地址")
}

async fn send(
    service: &Service,
    queue: &Queue,
    job: &mut Job,
    mut network: Network,
) -> Result<(), Failure> {
    if network.route.line == "auto" {
        let report = service.test_lines().await?;
        network.route = report
            .fastest()
            .ok_or("所有上传线路测速失败，请重试或指定线路")?
            .clone();
    }
    job.upload_line = Some(network.route.line.clone());
    job.chunk_limit = Some(network.limit);
    queue.save(job).await.map_err(|_| "无法保存上传线路")?;
    let login = queue.login().await.map_err(|_| "请重新登录投稿账号")?;
    let client = client()?;
    let dir = queue
        .job_directory(&job.key)
        .map_err(|_| "录像存储路径不可用，请检查挂载目录后重试")?;
    let cover = cover(&client, MEMBER, &login, job.platform, &dir).await?;
    let mut videos = Vec::new();
    for number in 1..=job.parts.len() {
        job.current = number;
        let name = format!("part-{number}.mp4");
        let path = dir.join(&name);
        let total = tokio::fs::metadata(&path)
            .await
            .map_err(|_| "分 P 文件不可用")?
            .len();
        if total == 0 || job.parts[number - 1].size.is_some_and(|size| size != total) {
            return Err("分 P 文件大小已变化");
        }
        job.parts[number - 1].size = Some(total);
        queue.save(job).await.map_err(|_| "无法保存当前分 P")?;
        let multipart = Multipart::begin(&client, &network, &login, &name, total).await?;
        let filename = multipart.transfer(&path, queue, job).await?;
        videos.push(json!({"filename":filename, "title":format!("P{number}"), "desc":""}));
    }
    if videos.is_empty() || super::sg_config().is_none() {
        return Err("投稿已暂停或来源已变化");
    }
    // A crash or lost response after this durable boundary needs human review.
    queue
        .begin_submission(job)
        .await
        .map_err(|_| "投稿配置已变化或无法保存提交状态")?;
    submit(&client, MEMBER, &login, job, &cover, videos).await
}

async fn submit(
    client: &Client,
    member: &str,
    login: &Credentials,
    job: &mut Job,
    cover: &str,
    videos: Vec<Value>,
) -> Result<(), Failure> {
    let url = query(
        &format!("{member}/x/vu/web/add/v3"),
        json!({"t":chrono::Utc::now().timestamp_millis(),"csrf":login.bili_jct}),
    )?;
    let result = request(
        client
            .post(url)
            .header("Cookie", bili_credential_cookie(login))
            .json(&job.submission(cover, videos)),
        "投稿响应不可用",
    )
    .await;
    finish(job, result.ok().and_then(|value| value["code"].as_i64()));
    Ok(())
}

fn finish(job: &mut Job, code: Option<i64>) {
    match code {
        Some(0) => job.accepted(),
        Some(code) => job.fail(format!("B 站拒绝投稿（错误码 {code}）")),
        None => job.uncertain(),
    }
}

pub(super) async fn upload(service: &Service, queue: &Queue, job: &mut Job) -> anyhow::Result<()> {
    // Freeze the selection for the entire recording, including all of its parts.
    let network = queue.network().await?;
    job.upload_line = None;
    job.chunk_limit = None;
    job.current = 1;
    job.phase = Phase::Uploading;
    for part in &mut job.parts {
        part.sent = 0;
    }
    queue.save(job).await?;
    if let Err(reason) = send(service, queue, job, network).await {
        job.fail(reason);
    }
    queue.save(job).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::uploads::model::Part;
    use axum::{
        extract::Query,
        routing::{post, put},
        Json, Router,
    };
    use std::collections::HashMap;

    #[tokio::test]
    async fn out_of_order_chunks_and_submission_boundary() {
        crate::install_crypto_provider();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        async fn receive_chunk(
            Query(fields): Query<HashMap<String, String>>,
            bytes: axum::body::Bytes,
        ) -> &'static str {
            let start: usize = fields["start"].parse().unwrap();
            let end: usize = fields["end"].parse().unwrap();
            assert_eq!(&bytes[..], &b"abcdefghijk"[start..end]);
            assert_eq!(fields["chunks"], "3");
            if start == 0 {
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
            "OK"
        }
        async fn complete(Json(payload): Json<Value>) -> Json<Value> {
            assert_eq!(payload["parts"].as_array().unwrap().len(), 3);
            for (index, part) in payload["parts"].as_array().unwrap().iter().enumerate() {
                assert_eq!(part["partNumber"], index + 1);
            }
            Json(json!({"OK":1}))
        }
        async fn accept(Json(payload): Json<Value>) -> Json<Value> {
            assert_eq!(payload["copyright"], 2);
            assert_eq!(payload["tid"], 65);
            assert_eq!(payload["videos"][0]["filename"], "part");
            if payload["source"] == Platform::Twitch.source() {
                assert_eq!(payload["cover"], "");
                Json(json!({"code":0}))
            } else {
                assert_eq!(payload["source"], Platform::YouTube.source());
                assert_eq!(payload["cover"], "cover.jpg");
                Json(json!({"code":-1}))
            }
        }
        let app = Router::new()
            .route("/file", put(receive_chunk).post(complete))
            .route(
                "/x/vu/web/cover/up",
                post(|| async { Json(json!({"code":0,"data":{"url":"cover.jpg"}})) }),
            )
            .route("/x/vu/web/add/v3", post(accept));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = Client::builder().no_proxy().build().unwrap();
        let network = Network {
            revision: 0,
            route: Route::fixed("txa").unwrap(),
            limit: 2,
        };
        let url = preupload_url(&network.route, "part-1.mp4", 11).unwrap();
        assert!(url
            .query_pairs()
            .any(|(name, value)| name == "upcdn" && value == "txa"));
        let multipart = Multipart {
            client: &client,
            network: &network,
            bucket: Bucket {
                endpoint: String::new(),
                upos_uri: "upos://media/part.mp4".into(),
                auth: String::new(),
                biz_id: 1,
                chunk_size: 4,
            },
            url: Url::parse(&format!("http://{addr}/file")).unwrap(),
            upload_id: "fixture".into(),
            total: 11,
        };
        let root = std::env::temp_dir().join(format!("bilistream-multipart-{}", addr.port()));
        let queue = Queue::open(&root, false).unwrap();
        let path = root.join("part-1.mp4");
        tokio::fs::write(&path, b"abcdefghijk").await.unwrap();
        let mut job = Job::new(
            Platform::Twitch,
            "test",
            "123",
            "recording",
            chrono::Local::now(),
        )
        .unwrap();
        job.phase = Phase::Uploading;
        job.current = 1;
        job.parts.push(Part {
            size: Some(11),
            sent: 0,
        });
        queue.insert(vec![job.clone()]).await.unwrap();
        assert_eq!(
            multipart.transfer(&path, &queue, &mut job).await.unwrap(),
            "part"
        );
        let mut saved = queue.get(job.key.clone()).await.unwrap().unwrap();
        assert_eq!(saved.parts[0].sent, 11);
        assert_eq!(saved.phase, Phase::Uploading);
        finish(&mut saved, None);
        assert_eq!(saved.phase, Phase::Uncertain);
        let login = Credentials::default();
        let member = format!("http://{addr}");
        let videos = vec![json!({"filename":"part","title":"P1","desc":""})];
        let mut youtube = Job::new(
            Platform::YouTube,
            "test",
            "abcdefghijk",
            "test",
            chrono::Local::now(),
        )
        .unwrap();
        assert!(cover(&client, &member, &login, youtube.platform, &root)
            .await
            .is_err());
        tokio::fs::write(root.join("source.jpg"), b"sample thumbnail")
            .await
            .unwrap();
        let image = cover(&client, &member, &login, youtube.platform, &root)
            .await
            .unwrap();
        submit(
            &client,
            &member,
            &login,
            &mut youtube,
            &image,
            videos.clone(),
        )
        .await
        .unwrap();
        assert_eq!(youtube.phase, Phase::Failed);
        let config = super::super::Settings {
            enabled: true,
            twitch: "test".into(),
            ..Default::default()
        };
        queue.save_settings(config).await.unwrap();
        assert!(queue.begin_submission(&mut job).await.is_err());
        job.confirmed = true;
        queue.begin_submission(&mut job).await.unwrap();
        saved = queue.get(job.key.clone()).await.unwrap().unwrap();
        assert_eq!(saved.phase, Phase::Submitting);
        let twitch_cover = cover(&client, &member, &login, saved.platform, &root)
            .await
            .unwrap();
        assert!(twitch_cover.is_empty());
        submit(&client, &member, &login, &mut saved, &twitch_cover, videos)
            .await
            .unwrap();
        assert_eq!(saved.phase, Phase::Submitted);
        server.abort();
        drop(queue);
        std::fs::remove_dir_all(root).unwrap();
    }
}
