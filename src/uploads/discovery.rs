use super::model::{Job, Platform, WEEK};
use super::queue::Queue;
use crate::cluster::{YtIndexPayload, YtIndexRole};
use crate::plugins::{holodex, http, subprocess, twitch, youtube_data};
use chrono::{DateTime, Local};
use serde_json::{json, Value};
use std::{collections::HashSet, time::Duration};

fn timestamp(row: &Value) -> Option<DateTime<Local>> {
    ["start_actual", "available_at", "published_at", "createdAt"]
        .iter()
        .find_map(|field| {
            DateTime::parse_from_rfc3339(row[*field].as_str()?)
                .ok()
                .map(|t| t.with_timezone(&Local))
        })
}

pub(super) async fn scan(
    queue: &Queue,
    platform: Platform,
    channel: &str,
    preview: bool,
) -> Result<bool, &'static str> {
    let error = "保存录像列表失败";
    let (mut jobs, pending, found) = match platform {
        Platform::YouTube => (youtube(channel).await?, None, None),
        Platform::Twitch => {
            let pending = queue
                .pending_end(channel.to_owned())
                .await
                .map_err(|_| error)?;
            let (jobs, found) = twitch_videos(channel, pending, preview).await?;
            (jobs, pending, found)
        }
    };
    if preview {
        jobs.truncate(1);
    }
    let found = found.filter(|key| jobs.iter().any(|job| job.key == *key));
    queue.insert(jobs).await.map_err(|_| error)?;
    if let Some(ended) = pending {
        let Some(key) = found else {
            return Ok(true);
        };
        queue
            .finish_scan(channel.to_owned(), ended, key)
            .await
            .map_err(|_| error)?;
    }
    Ok(false)
}

pub(super) async fn event_date(job: &Job) -> Option<DateTime<Local>> {
    let key = holodex::holodex_api_key().await.ok()?;
    let client = http::pooled_client(None).ok()?;
    let url = format!("https://holodex.net/api/v2/videos/{}", job.video);
    let row = holodex::holodex_body(&client, &url, &key).await.ok()?;
    if row["id"] != job.video {
        return None;
    }
    timestamp(&row)
}

async fn youtube(channel: &str) -> Result<Vec<Job>, &'static str> {
    let index = match crate::cluster::yt_index_role() {
        YtIndexRole::Peer(index) => Some(index),
        _ => crate::plugins::youtube_index::published(),
    };
    let index_jobs = indexed_youtube_jobs(index.as_deref(), channel, Local::now());
    let primary = match holodex::holodex_api_key().await {
        Ok(key) => holodex_youtube(channel, &key).await,
        Err(_) => public_streams(channel).await,
    };
    match primary {
        Ok(jobs) => Ok(merge_youtube_jobs(jobs, index_jobs)),
        Err(error) => match index_fallback(error, index_jobs) {
            Ok(jobs) => {
                tracing::warn!(
                    reason = error,
                    "SG 投稿录像发现源失败，改用 YouTube 索引结果"
                );
                Ok(jobs)
            }
            Err(error) => Err(error),
        },
    }
}

async fn holodex_youtube(channel: &str, key: &str) -> Result<Vec<Job>, &'static str> {
    // The caller owns the API key and supplies it only for this request.
    let client = http::pooled_client(None).map_err(|_| "Holodex 连接失败")?;
    let since = Local::now() - chrono::Duration::seconds(WEEK as i64);
    let mut jobs = Vec::new();
    let mut offset = 0;
    let mut previous = None;
    loop {
        let url = format!("https://holodex.net/api/v2/videos?channel_id={channel}&type=stream&status=past&sort=available_at&order=desc&limit=50&offset={offset}");
        let body = holodex::holodex_body(&client, &url, key)
            .await
            .map_err(|_| "Holodex 回放列表查询失败")?;
        let items = holodex::videos(&body);
        if items.is_empty() {
            break;
        }
        let first = items[0]["id"].as_str().ok_or("Holodex 回放列表格式异常")?;
        if previous.as_deref() == Some(first) {
            return Err("Holodex 分页未前进");
        }
        previous = Some(first.to_owned());
        let mut older = true;
        for row in &items {
            let date = timestamp(row).unwrap_or_else(Local::now);
            if date < since {
                continue;
            }
            older = false;
            if row["channel"]["id"]
                .as_str()
                .is_some_and(|id| id != channel)
            {
                continue;
            }
            if let Some(job) = Job::new(
                Platform::YouTube,
                channel,
                row["id"].as_str().unwrap_or_default(),
                row["title"].as_str().unwrap_or_default(),
                date,
            ) {
                jobs.push(job);
            }
        }
        offset += items.len();
        if older || items.len() < 50 {
            break;
        }
    }
    Ok(jobs)
}

fn indexed_youtube_jobs(
    index: Option<&YtIndexPayload>,
    channel: &str,
    now: DateTime<Local>,
) -> Vec<Job> {
    let Some(index) = index else {
        return Vec::new();
    };
    let since = now - chrono::Duration::seconds(WEEK as i64);
    let mut seen = HashSet::new();
    index
        .videos
        .values()
        .filter_map(Option::as_ref)
        .filter_map(|video| {
            let (start, end) = indexed_ended_times(video, channel, now)?;
            if end < since || end > now || start > end || !seen.insert(video.id.as_str()) {
                return None;
            }
            let title = video.snippet.title.trim();
            if title.is_empty() {
                return None;
            }
            let mut job = Job::new(Platform::YouTube, channel, &video.id, title, start)?;
            // Refresh title/date from yt-dlp before preparing the recording.
            job.from_event = true;
            Some(job)
        })
        .collect()
}

/// Promote an exact YouTube job when the current NY peer index has already
/// confirmed its broadcast ended. This skips a redundant yt-dlp metadata
/// preflight; the actual download remains the media-access check.
pub(super) fn confirm_youtube_job_from_peer_index(job: &mut Job) -> bool {
    if job.platform != Platform::YouTube {
        return false;
    }
    let YtIndexRole::Peer(index) = crate::cluster::yt_index_role() else {
        return false;
    };
    confirm_youtube_job_from_index(job, &index, Local::now())
}

fn confirm_youtube_job_from_index(
    job: &mut Job,
    index: &YtIndexPayload,
    now: DateTime<Local>,
) -> bool {
    let Some(video) = index.videos.get(&job.video).and_then(Option::as_ref) else {
        return false;
    };
    if video.id != job.video {
        return false;
    }
    let Some((start, _end)) = indexed_ended_times(video, &job.channel, now) else {
        return false;
    };
    let title = video.snippet.title.trim();
    if title.is_empty() {
        return false;
    }
    if job.from_event {
        job.title = Job::dated_title(title, start.date_naive());
        job.desc = Job::description(start.date_naive());
        job.from_event = false;
    }
    true
}

fn indexed_ended_times(
    video: &youtube_data::YtVideo,
    channel: &str,
    now: DateTime<Local>,
) -> Option<(DateTime<Local>, DateTime<Local>)> {
    if video.snippet.channel_id.trim() != channel
        || youtube_data::classify(video) != youtube_data::YtLiveState::Ended
    {
        return None;
    }
    let details = video.live_streaming_details.as_ref()?;
    let start = DateTime::parse_from_rfc3339(details.actual_start_time.as_deref()?.trim())
        .ok()?
        .with_timezone(&Local);
    let end = DateTime::parse_from_rfc3339(details.actual_end_time.as_deref()?.trim())
        .ok()?
        .with_timezone(&Local);
    (start <= end && end <= now).then_some((start, end))
}

fn merge_youtube_jobs(mut primary: Vec<Job>, fallback: Vec<Job>) -> Vec<Job> {
    let mut seen: HashSet<String> = primary.iter().map(|job| job.key.clone()).collect();
    primary.extend(
        fallback
            .into_iter()
            .filter(|job| seen.insert(job.key.clone())),
    );
    primary
}

fn index_fallback(error: &'static str, jobs: Vec<Job>) -> Result<Vec<Job>, &'static str> {
    if jobs.is_empty() {
        Err(error)
    } else {
        Ok(jobs)
    }
}

// Enumerate public replays when no Holodex key is configured. The individual
// probe resolves the actual start time.
async fn public_streams(channel: &str) -> Result<Vec<Job>, &'static str> {
    // Flat playlists do not consistently honor --dateafter. Ask for one page
    // at a time and stop once the list is older than the lookback window.
    const PAGE: usize = 30;
    let error = "YouTube 公开回放列表查询失败";
    let mut jobs = Vec::new();
    let since = Local::now() - chrono::Duration::days(7);
    let mut offset = 0;
    loop {
        let mut cmd =
            std::process::Command::new(subprocess::executable_command("yt-dlp.exe", "yt-dlp"));
        subprocess::configure_no_window(&mut cmd);
        cmd.args([
            "--ignore-config",
            "--no-cookies",
            "--no-cookies-from-browser",
            "--flat-playlist",
            "--extractor-args",
            "youtubetab:approximate_date",
            "--playlist-items",
            &format!("{}:{}", offset + 1, offset + PAGE),
            "--print",
            "%(.{id,title,live_status,timestamp})j",
        ])
        .arg(format!("https://www.youtube.com/channel/{channel}/streams"));
        let output =
            subprocess::command_output_with_timeout(cmd, Duration::from_secs(45), "yt-dlp")
                .await
                .map_err(|_| error)?;
        if !output.status.success() {
            return Err(error);
        }
        let rows = String::from_utf8_lossy(&output.stdout);
        let mut older = false;
        for line in rows.lines() {
            let row: Value = serde_json::from_str(line).map_err(|_| error)?;
            if row["live_status"] != "was_live" {
                continue;
            }
            let Some(date) = row["timestamp"]
                .as_i64()
                .and_then(|t| DateTime::from_timestamp(t, 0))
            else {
                continue;
            };
            if date < since {
                older = true;
                continue;
            }
            if let Some(mut job) = Job::new(
                Platform::YouTube,
                channel,
                row["id"].as_str().unwrap_or_default(),
                row["title"].as_str().unwrap_or_default(),
                date.with_timezone(&Local),
            ) {
                job.from_event = true;
                jobs.push(job);
            }
        }
        if older || rows.lines().count() < PAGE {
            break;
        }
        offset += PAGE;
    }
    Ok(jobs)
}

async fn graphql(query: &'static str, variables: Value) -> Result<Value, &'static str> {
    let error = "Twitch 录像查询失败";
    let response = http::pooled_client(None)
        .map_err(|_| error)?
        .post("https://gql.twitch.tv/gql")
        .timeout(Duration::from_secs(15))
        .header("Client-ID", twitch::GQL_CLIENT_ID)
        .json(&json!({"query":query, "variables":variables}))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|_| error)?;
    let value: Value = http::response_json_limited(response)
        .await
        .map_err(|_| error)?;
    if value["errors"].as_array().is_some_and(|e| !e.is_empty()) {
        return Err(error);
    }
    Ok(value["data"].clone())
}

async fn twitch_videos(
    channel: &str,
    pending: Option<u64>,
    preview: bool,
) -> Result<(Vec<Job>, Option<String>), &'static str> {
    let mut jobs = Vec::new();
    let mut found = None;
    let mut after = None;
    let today = Local::now();
    let since = today - chrono::Duration::seconds(WEEK as i64);
    loop {
        let result = graphql(
            "query Archives($login:String!, $after:Cursor) {
                user(login:$login) {
                    videos(first:30, after:$after, type:ARCHIVE, sort:TIME) {
                        edges { cursor node { id title createdAt lengthSeconds } }
                        pageInfo { hasNextPage }
                    }
                }
            }",
            json!({"login":channel,"after":after}),
        )
        .await?;
        let videos = &result["user"]["videos"];
        let rows = videos["edges"]
            .as_array()
            .ok_or("Twitch 频道录像列表不可用")?;
        for row in rows {
            let video = &row["node"];
            let Some(mut job) = Job::new(
                Platform::Twitch,
                channel,
                video["id"].as_str().unwrap_or_default(),
                video["title"].as_str().unwrap_or_default(),
                today,
            ) else {
                continue;
            };
            if let Some(date) = timestamp(video) {
                // Match yt-dlp's UTC upload_date for the recording title.
                job.title = Job::dated_title(
                    video["title"].as_str().unwrap_or_default(),
                    date.naive_utc().date(),
                );
                if date < since && !(preview && jobs.is_empty()) {
                    return Ok((jobs, found));
                }
                if let (Some(ended), Some(length)) = (pending, video["lengthSeconds"].as_u64()) {
                    let start = date.timestamp().max(0) as u64;
                    // A VOD may already have been listed while recording was in progress.
                    if found.is_none()
                        && start <= ended
                        && start.saturating_add(length).saturating_add(300) >= ended
                    {
                        found = Some(job.key.clone());
                    }
                }
            }
            jobs.push(job);
        }
        if videos["pageInfo"]["hasNextPage"] != true {
            break;
        }
        let cursor = rows
            .last()
            .and_then(|row| row["cursor"].as_str())
            .ok_or("Twitch 分页异常")?;
        if after.as_deref() == Some(cursor) {
            return Err("Twitch 分页未前进");
        }
        after = Some(cursor.to_owned());
    }
    Ok((jobs, found))
}

pub(super) async fn twitch_ready(job: &Job) -> Result<(), &'static str> {
    let result = graphql(
        "query Recording($id:ID!) { video(id:$id) { id status animatedPreviewURL } }",
        json!({"id":job.video}),
    )
    .await?;
    let video = &result["video"];
    if video["id"] == job.video
        && video["status"] == "RECORDED"
        && video["animatedPreviewURL"]
            .as_str()
            .is_some_and(|url| !url.is_empty())
    {
        Ok(())
    } else {
        Err("Twitch 录像仍在处理")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::youtube_data::{YtLiveDetails, YtSnippet, YtVideo};
    use std::collections::BTreeMap;

    fn video(
        id: &str,
        channel: &str,
        title: &str,
        start: Option<&str>,
        end: Option<&str>,
    ) -> YtVideo {
        YtVideo {
            id: id.to_owned(),
            snippet: YtSnippet {
                title: title.to_owned(),
                channel_id: channel.to_owned(),
            },
            live_streaming_details: start.map(|actual_start_time| YtLiveDetails {
                actual_start_time: Some(actual_start_time.to_owned()),
                actual_end_time: end.map(str::to_owned),
                ..Default::default()
            }),
            content_details: None,
        }
    }

    fn payload(videos: impl IntoIterator<Item = YtVideo>) -> YtIndexPayload {
        YtIndexPayload {
            version: "test".into(),
            videos: videos
                .into_iter()
                .map(|video| (video.id.clone(), Some(video)))
                .collect::<BTreeMap<_, _>>(),
            discovered: Vec::new(),
        }
    }

    #[test]
    fn twitch_filename_date_and_processing_day_can_differ() {
        let started = timestamp(&json!({"createdAt":"2026-12-06T01:00:00Z"})).unwrap();
        let processed = chrono::NaiveDate::from_ymd_opt(2026, 12, 7).unwrap();
        assert_eq!(
            Job::dated_title("配信", started.naive_utc().date()),
            "【12.06】配信"
        );
        assert!(
            Job::description(processed).starts_with(" 直播日期：2026年12月07日 Kamito YouTube ➡ ")
        );
    }

    #[test]
    fn youtube_index_adds_only_recent_ended_broadcasts_for_the_configured_channel() {
        let now = DateTime::parse_from_rfc3339("2026-12-19T12:00:00+08:00")
            .unwrap()
            .with_timezone(&Local);
        let index = payload([
            video(
                "abcdefghijk",
                "UCtarget",
                "ended broadcast",
                Some("2026-12-18T03:00:00Z"),
                Some("2026-12-18T06:00:00Z"),
            ),
            video(
                "lmnopqrstuv",
                "UCother",
                "other channel",
                Some("2026-12-18T03:00:00Z"),
                Some("2026-12-18T06:00:00Z"),
            ),
            video("12345678901", "UCtarget", "ordinary vod", None, None),
            video(
                "23456789012",
                "UCtarget",
                "still live",
                Some("2026-12-19T09:00:00Z"),
                None,
            ),
            video(
                "34567890123",
                "UCtarget",
                "old broadcast",
                Some("2026-12-10T03:00:00Z"),
                Some("2026-12-10T06:00:00Z"),
            ),
            video(
                "45678901234",
                "UCtarget",
                "future end",
                Some("2026-12-19T13:00:00Z"),
                Some("2026-12-19T14:00:00Z"),
            ),
        ]);

        let jobs = indexed_youtube_jobs(Some(&index), "UCtarget", now);
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].video, "abcdefghijk");
        assert!(jobs[0].from_event);
        assert!(jobs[0].title.ends_with("ended broadcast"));
    }

    #[test]
    fn exact_ended_peer_index_confirms_download_and_refreshes_event_metadata() {
        let now = DateTime::parse_from_rfc3339("2026-12-19T12:00:00+08:00")
            .unwrap()
            .with_timezone(&Local);
        let index = payload([video(
            "abcdefghijk",
            "UCtarget",
            "indexed title",
            Some("2026-12-18T03:00:00Z"),
            Some("2026-12-18T06:00:00Z"),
        )]);
        let mut job = Job::new(
            Platform::YouTube,
            "UCtarget",
            "abcdefghijk",
            "old title",
            now,
        )
        .unwrap();
        job.from_event = true;

        assert!(confirm_youtube_job_from_index(&mut job, &index, now));
        assert!(!job.from_event);
        assert!(job.title.ends_with("indexed title"));
        assert!(job.desc.contains("2026年12月18日"));
    }

    #[tokio::test]
    async fn queue_shortcut_reads_only_the_current_peer_index() {
        let now = DateTime::parse_from_rfc3339("2026-12-19T12:00:00+08:00")
            .unwrap()
            .with_timezone(&Local);
        let index = std::sync::Arc::new(payload([video(
            "abcdefghijk",
            "UCtarget",
            "indexed title",
            Some("2026-12-18T03:00:00Z"),
            Some("2026-12-18T06:00:00Z"),
        )]));
        let mut job = Job::new(Platform::YouTube, "UCtarget", "abcdefghijk", "title", now).unwrap();

        let confirmed = crate::cluster::with_yt_index_role(YtIndexRole::Peer(index), async {
            confirm_youtube_job_from_peer_index(&mut job)
        })
        .await;
        assert!(confirmed);

        let standalone = crate::cluster::with_yt_index_role(YtIndexRole::Standalone, async {
            confirm_youtube_job_from_peer_index(&mut job)
        })
        .await;
        assert!(!standalone);
    }

    #[test]
    fn index_confirmation_requires_exact_id_channel_and_complete_past_end_times() {
        let now = DateTime::parse_from_rfc3339("2026-12-19T12:00:00+08:00")
            .unwrap()
            .with_timezone(&Local);
        let make_job =
            || Job::new(Platform::YouTube, "UCtarget", "abcdefghijk", "title", now).unwrap();
        let cases = [
            payload([video(
                "abcdefghijk",
                "UCother",
                "wrong channel",
                Some("2026-12-18T03:00:00Z"),
                Some("2026-12-18T06:00:00Z"),
            )]),
            payload([video(
                "abcdefghijk",
                "UCtarget",
                "still live",
                Some("2026-12-18T03:00:00Z"),
                None,
            )]),
            payload([video(
                "abcdefghijk",
                "UCtarget",
                "missing start",
                None,
                Some("2026-12-18T06:00:00Z"),
            )]),
            payload([video(
                "abcdefghijk",
                "UCtarget",
                "future end",
                Some("2026-12-19T13:00:00Z"),
                Some("2026-12-19T14:00:00Z"),
            )]),
            payload([video(
                "lmnopqrstuv",
                "UCtarget",
                "wrong video",
                Some("2026-12-18T03:00:00Z"),
                Some("2026-12-18T06:00:00Z"),
            )]),
        ];
        for index in cases {
            let mut job = make_job();
            assert!(!confirm_youtube_job_from_index(&mut job, &index, now));
        }
        let mut twitch = Job::new(Platform::Twitch, "UCtarget", "123", "title", now).unwrap();
        assert!(!confirm_youtube_job_from_index(
            &mut twitch,
            &payload([video(
                "abcdefghijk",
                "UCtarget",
                "ended",
                Some("2026-12-18T03:00:00Z"),
                Some("2026-12-18T06:00:00Z"),
            )]),
            now
        ));
    }

    #[test]
    fn youtube_index_is_used_after_primary_failure_and_deduped_after_primary_success() {
        let date = Local::now();
        let indexed = Job::new(
            Platform::YouTube,
            "UCtarget",
            "abcdefghijk",
            "indexed",
            date,
        )
        .unwrap();
        let primary_duplicate = Job::new(
            Platform::YouTube,
            "UCtarget",
            "abcdefghijk",
            "primary",
            date,
        )
        .unwrap();
        let primary_other = Job::new(
            Platform::YouTube,
            "UCtarget",
            "lmnopqrstuv",
            "primary other",
            date,
        )
        .unwrap();

        let fallback = index_fallback("Holodex failure", vec![indexed.clone()]).unwrap();
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].key, indexed.key);
        assert!(matches!(
            index_fallback("Holodex failure", Vec::new()),
            Err("Holodex failure")
        ));

        let merged = merge_youtube_jobs(vec![primary_duplicate, primary_other], vec![indexed]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].video, "abcdefghijk");
        assert_eq!(
            merged[0].title,
            Job::dated_title("primary", date.date_naive())
        );
    }
}
