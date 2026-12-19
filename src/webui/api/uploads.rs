use super::notify::{forbidden_origin, mutation_allowed};
use super::ApiResponse;
use crate::plugins::bilibili;
use crate::uploads::{sg_config, Network, Phase, Route, Service, Settings, MAX_CHUNKS};
use crate::webui::listen::{AuthGeneration, AuthState};
use crate::AppState;
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::time::{Duration, Instant};

const UNAVAILABLE: &str = "录像队列暂时不可用";
const CHANGED: &str = "录像状态已变化，请刷新后重试";
const NETWORK_CHANGED: &str = "上传网络设置已更新，请重新核对后保存";
const HISTORY_LIMIT: usize = 50;

fn success(value: Value) -> Response {
    ApiResponse {
        success: true,
        data: Some(value),
        message: None,
    }
    .into_response()
}

fn error(message: &str) -> Response {
    let status = match message {
        CHANGED | NETWORK_CHANGED => StatusCode::CONFLICT,
        UNAVAILABLE => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::BAD_REQUEST,
    };
    (
        status,
        ApiResponse::<Value> {
            success: false,
            data: None,
            message: Some(message.into()),
        },
    )
        .into_response()
}

fn pending_jobs(mut jobs: Vec<crate::uploads::Job>) -> Vec<crate::uploads::Job> {
    jobs.retain(|job| job.phase != Phase::Submitted);
    jobs.reverse();
    jobs
}

fn recent_submissions(jobs: &[crate::uploads::Job]) -> Vec<Value> {
    let mut submitted: Vec<_> = jobs
        .iter()
        .filter(|job| job.phase == Phase::Submitted && job.submitted_at.is_some())
        .collect();
    submitted.sort_by_key(|job| std::cmp::Reverse(job.submitted_at));
    submitted.truncate(HISTORY_LIMIT);
    submitted
        .into_iter()
        .filter_map(|job| {
            Some(json!({
                "key":job.key, "platform":job.platform, "video":job.video,
                "title":job.title, "submitted_at":job.submitted_at?
            }))
        })
        .collect()
}

pub(crate) async fn list(State(state): State<AppState>) -> Response {
    if sg_config().is_none() {
        return success(json!({"available":false}));
    }
    let service = state.uploads();
    let Ok(queue) = service.queue().await else {
        return error(UNAVAILABLE);
    };
    let Ok((settings, jobs, login)) = queue.snapshot(true).await else {
        return error(UNAVAILABLE);
    };
    let Ok(network) = queue.network().await else {
        return error(UNAVAILABLE);
    };
    // Submitted jobs remain in the database for the seven-day media
    // retention window, but they are history rather than queue work. Keep
    // them out of the queue endpoint so the panel count matches pending work.
    let history = recent_submissions(&jobs);
    let jobs = pending_jobs(jobs);
    let entries = jobs
        .iter()
        .map(|job| json!({"job":job, "submission":job.submission("",Vec::new())}))
        .collect::<Vec<_>>();
    success(json!({
        "available":true, "preview":service.preview(), "settings":settings,
        "network":network, "max_chunks":MAX_CHUNKS, "entries":entries, "history":history,
        "login":login, "media_path_available":queue.media_path_available(),
        "status":&*service.status.read().await
    }))
}

#[cfg(test)]
mod tests {
    use super::{pending_jobs, recent_submissions, HISTORY_LIMIT};
    use crate::uploads::{Job, Phase, Platform};
    use chrono::Local;

    #[test]
    fn submitted_jobs_are_hidden_from_the_pending_list() {
        let pending = Job::new(
            Platform::YouTube,
            "channel",
            "abcdefghijk",
            "pending",
            Local::now(),
        )
        .expect("valid pending job");
        let mut submitted = Job::new(
            Platform::YouTube,
            "channel",
            "lmnopqrstuv",
            "submitted",
            Local::now(),
        )
        .expect("valid submitted job");
        submitted.accepted();

        let visible = pending_jobs(vec![pending, submitted]);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].phase, Phase::Waiting);
    }

    #[test]
    fn recent_submissions_are_separate_bounded_and_safe_for_display() {
        let mut jobs = Vec::new();
        for index in 0..HISTORY_LIMIT + 2 {
            let id = format!("{:011}", index + 10);
            let mut job = Job::new(
                Platform::YouTube,
                "channel",
                &id,
                &format!("submitted {index}"),
                Local::now(),
            )
            .expect("valid YouTube video ID");
            job.accepted();
            job.submitted_at = Some(index as u64 + 1);
            job.upload_line = Some("private-route-name".into());
            jobs.push(job);
        }
        let pending = Job::new(
            Platform::YouTube,
            "channel",
            "abcdefghijk",
            "pending",
            Local::now(),
        )
        .expect("valid pending job");
        jobs.push(pending);

        let history = recent_submissions(&jobs);
        assert_eq!(history.len(), HISTORY_LIMIT);
        assert_eq!(history[0]["submitted_at"], HISTORY_LIMIT as u64 + 2);
        assert!(history.iter().all(|entry| entry["title"].is_string()));
        assert!(history
            .iter()
            .all(|entry| entry.get("upload_line").is_none()));
        assert_eq!(pending_jobs(jobs).len(), 1);
    }
}

pub(crate) async fn cover(State(state): State<AppState>, Path(key): Path<String>) -> Response {
    if sg_config().is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(queue) = state.uploads().queue().await else {
        return error(UNAVAILABLE);
    };
    let Ok(Some(job)) = queue.get(key).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if job.has_source_cover() {
        let Ok(directory) = queue.job_directory(&job.key) else {
            return error(UNAVAILABLE);
        };
        let path = directory.join("source.jpg");
        if let Ok(bytes) = tokio::fs::read(path).await {
            return ([("content-type", "image/jpeg")], bytes).into_response();
        }
    }
    StatusCode::NOT_FOUND.into_response()
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Change {
    SpeedTest,
    Network {
        revision: u64,
        line: String,
        limit: u8,
    },
    Settings {
        settings: Settings,
    },
    Login,
    Poll,
    Job {
        key: String,
        revision: u64,
        operation: Operation,
        title: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Operation {
    Check,
    Confirm,
    Retry,
    Verified,
    Missing,
}

pub(crate) async fn change(
    State(state): State<AppState>,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(change): Json<Change>,
) -> Response {
    let admission_auth = Arc::clone(&auth);
    let admission_headers = headers.clone();
    let admission_generation = generation.as_ref().map(|Extension(value)| *value);
    let admission = Arc::new(move || {
        admission_auth.browser_mutation_allowed(&admission_headers, admission_generation)
    });
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    if sg_config().is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    match apply(state.uploads(), change, admission).await {
        Ok(value) => success(value),
        Err(reason) => error(reason),
    }
}

async fn apply(
    service: &Service,
    change: Change,
    admission: Arc<dyn Fn() -> bool + Send + Sync>,
) -> Result<Value, &'static str> {
    if service.preview()
        && matches!(
            change,
            Change::Job {
                operation: Operation::Confirm,
                ..
            } | Change::Settings {
                settings: Settings {
                    automatic: true,
                    ..
                }
            }
        )
    {
        return Err("演练模式只准备样片，禁止投稿");
    }
    let queue = service.queue().await.map_err(|_| UNAVAILABLE)?;
    match change {
        Change::SpeedTest => {
            let _link = service
                .upload_link
                .try_lock()
                .map_err(|_| "SG 正在上传或测速，请稍后重试")?;
            return Ok(json!(service.test_lines().await?));
        }
        Change::Network {
            revision,
            line,
            limit,
        } => {
            if !(1..=MAX_CHUNKS).contains(&limit) {
                return Err("分片并发数须为 1 至 32 的整数");
            }
            let current = queue.network().await.map_err(|_| UNAVAILABLE)?;
            if current.revision != revision {
                return Err(NETWORK_CHANGED);
            }
            let route = service
                .status
                .read()
                .await
                .speed_test
                .as_ref()
                .and_then(|report| {
                    report
                        .results
                        .iter()
                        .find(|item| item.route.line == line && item.elapsed_ms.is_some())
                })
                .map(|item| item.route.clone())
                .or_else(|| (line == current.route.line).then_some(current.route))
                .or_else(|| Route::fixed(&line))
                .ok_or("请选择可用的 B 站上传线路或重新测速")?;
            let network = Network {
                revision,
                route,
                limit,
            };
            if !queue.save_network(network).await.map_err(|_| UNAVAILABLE)? {
                return Err(NETWORK_CHANGED);
            }
            return Ok(json!({"revision":revision+1}));
        }
        Change::Settings { mut settings } => {
            settings.validate()?;
            if !queue.save_settings(settings).await.map_err(|error| {
                tracing::warn!("录像投稿设置或存储路径保存失败");
                crate::uploads::settings_error_message(&error)
            })? {
                return Err(CHANGED);
            }
            service.wake(true);
        }
        Change::Login => {
            let mut pending = service.pending_login.lock().await;
            let (url, code) = bilibili::get_login_qrcode()
                .await
                .map_err(|_| "获取投稿登录二维码失败")?;
            let image = super::setup::qr_code_data_url(&url).map_err(|_| "生成二维码失败")?;
            *pending = Some((code, Instant::now()));
            return Ok(json!({"image":image}));
        }
        Change::Poll => {
            let _link = service
                .upload_link
                .try_lock()
                .map_err(|_| "SG 正在上传或测速，请稍后切换投稿账号")?;
            let mut pending = service.pending_login.lock().await;
            let expired = "二维码已失效，请重新扫码";
            let (code, _) = pending
                .as_ref()
                .filter(|(_, time)| time.elapsed() < Duration::from_secs(180))
                .ok_or(expired)?;
            let poll = bilibili::poll_login_info(code)
                .await
                .map_err(|_| "投稿登录验证失败")?;
            let info = match poll {
                bilibili::LoginPoll::Waiting => return Ok(json!({"waiting":true})),
                bilibili::LoginPoll::Expired => {
                    pending.take();
                    return Err(expired);
                }
                bilibili::LoginPoll::Ready(info) => info,
            };
            pending.take();
            let login = bilibili::login_credentials(&info).map_err(|_| "投稿登录信息无效")?;
            if !service.preview() {
                let store = crate::storage::global().map_err(|_| UNAVAILABLE)?;
                crate::bilibili_accounts::initialize(&store, queue.legacy_login().await.ok())
                    .map_err(|_| UNAVAILABLE)?;
                let bot_update =
                    super::bilibili_accounts::bot_update_context(&store, info.token_info.mid)
                        .map_err(|_| "请在当前活跃节点更新此直播间助手账号")?;
                let commit_admission = Arc::clone(&admission);
                let account = info.clone();
                tokio::task::spawn_blocking(move || {
                    store.transaction(move |tx| {
                        if !commit_admission() {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::WouldBlock,
                                "WebUI session changed",
                            ));
                        }
                        crate::bilibili_accounts::sync_role_login_tx(
                            tx,
                            crate::bilibili_accounts::Role::Upload,
                            account,
                            None,
                            bot_update,
                        )?;
                        Ok(())
                    })
                })
                .await
                .map_err(|_| UNAVAILABLE)?
                .map_err(|_| UNAVAILABLE)?;
                crate::config::bilibili_accounts_committed();
                service.status.write().await.login_valid = Some(true);
                service.wake(false);
                return Ok(json!({}));
            }
            let sealed = tokio::task::spawn_blocking(move || {
                crate::storage::global()?
                    .transaction(move |tx| tx.seal_upload_login(&serde_json::to_vec(&login)?))
            })
            .await
            .map_err(|_| UNAVAILABLE)?
            .map_err(|_| UNAVAILABLE)?;
            if sg_config().is_none() {
                return Err(UNAVAILABLE);
            }
            queue.save_login(sealed).await.map_err(|_| UNAVAILABLE)?;
            service.status.write().await.login_valid = Some(true);
            service.wake(false);
        }
        Change::Job {
            key,
            revision,
            operation,
            title,
        } => {
            let mut job = queue
                .get(key)
                .await
                .map_err(|_| UNAVAILABLE)?
                .ok_or(CHANGED)?;
            if job.revision != revision {
                return Err(CHANGED);
            }
            match (operation, job.phase) {
                (Operation::Check, Phase::Waiting) => job.next_check_at = 0,
                (Operation::Confirm, Phase::Review) => {
                    let title = title.as_deref().unwrap_or_default().trim();
                    if title.is_empty()
                        || title.chars().count() > 80
                        || title.chars().any(char::is_control)
                    {
                        return Err("投稿标题须为 1 至 80 个字符");
                    }
                    if queue.login().await.is_err() {
                        return Err("请先登录投稿账号");
                    }
                    job.title = title.to_owned();
                    job.confirmed = true;
                    if !job.can_submit(&queue.settings().await.map_err(|_| UNAVAILABLE)?) {
                        return Err("请启用录像投稿并核对来源频道");
                    }
                    job.phase = Phase::Queued;
                }
                (Operation::Retry, Phase::Failed) => {
                    job.phase = if job.parts.is_empty() {
                        Phase::Waiting
                    } else {
                        Phase::Review
                    };
                    job.next_check_at = 0;
                }
                (Operation::Verified, Phase::Uncertain) => job.accepted(),
                (Operation::Missing, Phase::Uncertain) => job.phase = Phase::Review,
                _ => return Err(CHANGED),
            }
            job.reason.clear();
            queue.save(&mut job).await.map_err(|_| CHANGED)?;
            service.wake(false);
        }
    }
    Ok(json!({}))
}
