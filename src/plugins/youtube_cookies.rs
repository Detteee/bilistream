//! A managed Cookie jar with serialized, private-file yt-dlp round trips.
use crate::storage::{self, paths, Store};
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;

pub const MAX_COOKIE_BYTES: usize = 1024 * 1024;
const NAME: &str = "cookies.txt";

#[derive(Debug, Serialize)]
pub struct CookieSummary {
    pub count: usize,
}
#[derive(Serialize)]
pub struct CookieStatus {
    pub configured: bool,
    pub count: usize,
    pub revision: u64,
    pub updated_at: u64,
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "Cookie 文件格式无效，请导出 Netscape 格式",
    )
}

pub fn validate_netscape(input: &str) -> io::Result<CookieSummary> {
    if input.len() > MAX_COOKIE_BYTES || input.contains('\0') {
        return Err(invalid());
    }
    if !input.is_empty()
        && !input.lines().next().is_some_and(|line| {
            let line = line.trim_end_matches('\r');
            line == "# Netscape HTTP Cookie File" || line == "# HTTP Cookie File"
        })
    {
        return Err(invalid());
    }
    let mut count = 0;
    let mut keys = HashSet::new();
    for line in input.lines() {
        let line = line.trim_end_matches('\r');
        let line = if let Some(value) = line.strip_prefix("#HttpOnly_") {
            value
        } else {
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            line
        };
        let parts = line.split('\t').collect::<Vec<_>>();
        if parts.len() != 7
            || parts[0].is_empty()
            || parts[0]
                .chars()
                .any(|c| c.is_whitespace() || c == '/' || c == ':')
            || !matches!(parts[1], "TRUE" | "FALSE")
            || !parts[2].starts_with('/')
            || !matches!(parts[3], "TRUE" | "FALSE")
            || (!parts[4].is_empty() && parts[4].parse::<u64>().is_err())
            || parts[5..]
                .iter()
                .any(|part| part.chars().any(char::is_control))
        {
            return Err(invalid());
        }
        if !keys.insert((parts[0], parts[2], parts[5])) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Cookie 文件包含重复记录",
            ));
        }
        count += 1;
    }
    Ok(CookieSummary { count })
}

fn status_from(store: &Store) -> io::Result<CookieStatus> {
    let Some(doc) = store.read(NAME)? else {
        return Ok(CookieStatus {
            configured: false,
            count: 0,
            revision: 0,
            updated_at: 0,
        });
    };
    let text = doc.value.as_str().ok_or_else(invalid)?;
    let count = validate_netscape(text)?.count;
    Ok(CookieStatus {
        configured: count != 0,
        count,
        revision: doc.revision,
        updated_at: doc.updated_at,
    })
}

pub fn status() -> io::Result<CookieStatus> {
    status_from(storage::global()?.as_ref())
}

pub async fn import(input: String, expected_revision: u64) -> io::Result<CookieStatus> {
    if validate_netscape(&input)?.count == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "文件中没有 Cookie；清除登录请使用清除按钮",
        ));
    }
    let store = storage::global()?;
    tokio::task::spawn_blocking(move || {
        store.compare_exchange(NAME, expected_revision, Value::String(input))?;
        status_from(&store)
    })
    .await
    .map_err(io::Error::other)?
}

pub async fn clear(expected_revision: u64) -> io::Result<CookieStatus> {
    let store = storage::global()?;
    tokio::task::spawn_blocking(move || {
        store.compare_exchange(NAME, expected_revision, Value::String(String::new()))?;
        status_from(&store)
    })
    .await
    .map_err(io::Error::other)?
}

fn queue(store: &Store) -> Arc<AsyncMutex<()>> {
    static QUEUES: OnceLock<Mutex<HashMap<PathBuf, Arc<AsyncMutex<()>>>>> = OnceLock::new();
    let mut queues = QUEUES
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    Arc::clone(
        queues
            .entry(store.data_dir().to_path_buf())
            .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
    )
}

struct TemporaryJar {
    directory: PathBuf,
    path: PathBuf,
}
impl TemporaryJar {
    fn create(store: &Store, text: &str) -> io::Result<Self> {
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|_| io::Error::other("无法创建私有 Cookie 文件"))?;
        let suffix: String = nonce.iter().map(|n| format!("{n:02x}")).collect();
        let directory = store
            .runtime_dir()
            .join(format!("yt-cookie-{}-{suffix}", std::process::id()));
        cleanup_stale(store.runtime_dir());
        paths::private_dir(&directory)?;
        let path = directory.join("cookies.txt");
        if let Err(error) = paths::write_private(&path, text.as_bytes()) {
            let _ = fs::remove_dir(&directory);
            return Err(error);
        }
        Ok(Self { directory, path })
    }
}
impl Drop for TemporaryJar {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_file(self.directory.join("child.pid"));
        let _ = fs::remove_dir(&self.directory);
    }
}

pub(crate) fn cleanup_stale(directory: &std::path::Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with("yt-cookie-")
            || !entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            continue;
        }
        let path = entry.path();
        let Some(pid) = fs::read_to_string(path.join("child.pid"))
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        #[cfg(unix)]
        let alive = unsafe { libc::kill(pid as i32, 0) == 0 }
            || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH);
        #[cfg(windows)]
        let alive = windows_process_alive(pid);
        if !alive {
            let _ = fs::remove_file(path.join("cookies.txt"));
            let _ = fs::remove_file(path.join("child.pid"));
            let _ = fs::remove_dir(path);
        }
    }
}

#[cfg(windows)]
fn windows_process_alive(pid: u32) -> bool {
    use winapi::um::{
        handleapi::CloseHandle, processthreadsapi::OpenProcess, synchapi::WaitForSingleObject,
        winbase::WAIT_OBJECT_0, winnt::SYNCHRONIZE,
    };
    let process = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
    if process.is_null() {
        // Invalid process ID means it exited; access denied is not evidence.
        return io::Error::last_os_error().raw_os_error() != Some(87);
    }
    let state = unsafe { WaitForSingleObject(process, 0) };
    unsafe {
        CloseHandle(process);
    }
    state != WAIT_OBJECT_0
}

pub async fn run(command: Command, browser: Option<String>, limit: Duration) -> io::Result<Output> {
    run_with_store(storage::global()?, command, browser, limit).await
}

/// Run metadata-only yt-dlp work against a private cookie snapshot without
/// writing extractor-side cookie changes back to the managed jar. A status
/// preflight must not silently replace an operator-imported cookie export.
pub(crate) async fn run_read_only(
    command: Command,
    browser: Option<String>,
    limit: Duration,
) -> io::Result<Output> {
    let store = storage::global()?;
    let (mut sender, receiver) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let result = run_owned(
            store,
            command,
            browser,
            tokio::time::Instant::now() + limit,
            sender.closed(),
            false,
            None,
        )
        .await;
        let _ = sender.send(result);
    });
    receiver
        .await
        .map_err(|_| io::Error::other("Cookie 元数据检查已停止"))?
}

/// A replay can take hours. Give it an isolated, read-only snapshot so live
/// probes never wait on a download or receive an old jar on completion.
pub(crate) async fn download(
    command: Command,
    browser: Option<String>,
    limit: Duration,
) -> io::Result<Output> {
    let store = storage::global()?;
    let (mut sender, receiver) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let result = run_owned(
            store,
            command,
            browser,
            tokio::time::Instant::now() + limit,
            sender.closed(),
            false,
            None,
        )
        .await;
        let _ = sender.send(result);
    });
    receiver
        .await
        .map_err(|_| io::Error::other("录像下载已停止"))?
}

pub(crate) async fn download_with_progress(
    command: Command,
    browser: Option<String>,
    limit: Duration,
    progress: tokio::sync::mpsc::Sender<super::subprocess::ProcessProgress>,
) -> io::Result<Output> {
    let store = storage::global()?;
    let (mut sender, receiver) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let result = run_owned(
            store,
            command,
            browser,
            tokio::time::Instant::now() + limit,
            sender.closed(),
            false,
            Some(progress),
        )
        .await;
        let _ = sender.send(result);
    });
    receiver
        .await
        .map_err(|_| io::Error::other("录像下载已停止"))?
}

async fn run_with_store(
    store: Arc<Store>,
    command: Command,
    browser: Option<String>,
    limit: Duration,
) -> io::Result<Output> {
    let deadline = tokio::time::Instant::now() + limit;
    let (mut sender, receiver) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let result = run_owned(
            store,
            command,
            browser,
            deadline,
            sender.closed(),
            true,
            None,
        )
        .await;
        let _ = sender.send(result);
    });
    receiver
        .await
        .map_err(|_| io::Error::other("Cookie 查询已停止"))?
}

/// An outer operation owns admission until this completes. Signal cancellation
/// and await the result; dropping this future would bypass jar/reap ordering.
pub(crate) async fn run_cancellable(
    command: Command,
    browser: Option<String>,
    deadline: tokio::time::Instant,
    cancelled: impl std::future::Future<Output = ()>,
) -> io::Result<Output> {
    run_owned(
        storage::global()?,
        command,
        browser,
        deadline,
        cancelled,
        true,
        None,
    )
    .await
}

async fn run_owned(
    store: Arc<Store>,
    mut command: Command,
    browser: Option<String>,
    deadline: tokio::time::Instant,
    cancelled: impl std::future::Future<Output = ()>,
    write_back: bool,
    progress: Option<tokio::sync::mpsc::Sender<super::subprocess::ProcessProgress>>,
) -> io::Result<Output> {
    tokio::pin!(cancelled);
    let queue = queue(&store);
    let _guard = if write_back {
        Some(tokio::select! {
            biased;
            _ = &mut cancelled => return Err(io::Error::new(io::ErrorKind::Interrupted, "Cookie 查询已取消")),
            result = tokio::time::timeout_at(deadline, queue.lock()) => result.map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Cookie 查询等待超时"))?,
        })
    } else {
        None
    };
    let mut jar = None;
    let mut expected = 0;
    // Ignore external yt-dlp config; it could override the managed jar.
    command.args([
        "--ignore-config",
        "--no-cookies",
        "--no-cookies-from-browser",
    ]);
    if let Some(browser) = browser.filter(|s| !s.trim().is_empty()) {
        command.arg("--cookies-from-browser").arg(browser);
    } else if let Some(doc) = store.read(NAME)? {
        expected = doc.revision;
        let text = doc.value.as_str().ok_or_else(invalid)?;
        if validate_netscape(text)?.count > 0 {
            let temporary = TemporaryJar::create(&store, text)?;
            command.arg("--cookies").arg(&temporary.path);
            jar = Some(temporary);
        }
    }
    let pid_file = jar.as_ref().map(|jar| jar.directory.join("child.pid"));
    let mut output = if let Some(progress) = progress {
        super::subprocess::command_output_cancellable_with_progress(
            command,
            deadline,
            "yt-dlp",
            &mut cancelled,
            pid_file.as_deref(),
            progress,
        )
        .await?
    } else {
        super::subprocess::command_output_cancellable(
            command,
            deadline,
            "yt-dlp",
            &mut cancelled,
            pid_file.as_deref(),
        )
        .await?
    };
    if let Some(jar) = jar.filter(|_| write_back) {
        let current = store.read(NAME)?.map(|d| d.revision).unwrap_or(0);
        if current != expected {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Cookie 已更新，请重试查询",
            ));
        }
        if output.status.success() {
            let metadata = fs::metadata(&jar.path)?;
            if metadata.len() > MAX_COOKIE_BYTES as u64 {
                return Err(invalid());
            }
            let updated = fs::read_to_string(&jar.path)?;
            if updated.is_empty() || !updated.ends_with('\n') {
                return Err(invalid());
            }
            validate_netscape(&updated)?;
            let store = Arc::clone(&store);
            tokio::task::spawn_blocking(move || {
                store.compare_exchange(NAME, expected, Value::String(updated))
            })
            .await
            .map_err(io::Error::other)??;
        }
        drop(jar);
    }
    output.stderr = safe_stderr(&output.stderr);
    Ok(output)
}

/// Sentences that mean the channel is offline or the broadcast has ended.
/// Checked before the schedule rewrite: an ended line can also mention a
/// duration ("ended after 2 hours") and must not become a start time.
const ENDED_SENTENCE: &[(&str, &str)] = &[
    (
        "is not currently live",
        "ERROR: [youtube] The channel is not currently live",
    ),
    (
        "This live event has ended",
        "ERROR: [youtube] This live event has ended",
    ),
];

/// Start wording kept when it carries no delay the schedule rewrite can use.
const UNSCHEDULED_SENTENCE: &[(&str, &str)] = &[
    ("Premieres in", "ERROR: [youtube] Premieres in"),
    (
        "Premiere will begin",
        "ERROR: [youtube] Premiere will begin",
    ),
    (
        "This live event will begin",
        "ERROR: [youtube] This live event will begin",
    ),
];

fn kept_sentence<'a>(text: &str, sentences: &'a [(&str, &str)]) -> Option<&'a str> {
    sentences
        .iter()
        .find(|(marker, _)| text.contains(marker))
        .map(|(_, line)| *line)
}

pub(crate) fn safe_stderr(bytes: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(bytes);
    let lower = text.to_ascii_lowercase();
    if has_http_403(&lower) {
        let phase = extraction_phase(&lower);
        return format!("ERROR: [youtube] 提取阶段：{phase}；错误类别：http_403").into_bytes();
    }
    let Some(failure) = text
        .lines()
        .map(str::trim_start)
        .rev()
        .find(|line| line.starts_with("ERROR:"))
    else {
        return Vec::new();
    };
    if let Some(line) = kept_sentence(failure, ENDED_SENTENCE) {
        return line.as_bytes().to_vec();
    }
    if let Some(line) = kept_sentence(failure, UNSCHEDULED_SENTENCE) {
        static DELAY: OnceLock<regex::Regex> = OnceLock::new();
        let pattern = DELAY.get_or_init(|| {
            regex::Regex::new(r"(?i)\b([0-9]{1,6})\s+(minutes?|hours?|days?)\b")
                .expect("valid scheduled live delay")
        });
        if let Some(delay) = pattern.captures(failure) {
            return format!(
                "ERROR: [youtube] This live event will begin in {} {}",
                &delay[1], &delay[2]
            )
            .into_bytes();
        }
        return line.as_bytes().to_vec();
    }
    let phase = extraction_phase(&text.to_ascii_lowercase());
    let error_class = extraction_error_class(&failure.to_ascii_lowercase());
    if phase == "unknown" && error_class == "unclassified" {
        return b"ERROR: [youtube] stream unavailable".to_vec();
    }
    format!("ERROR: [youtube] 提取阶段：{phase}；错误类别：{error_class}").into_bytes()
}

pub(crate) fn is_http_403_diagnostic(stderr: &[u8]) -> bool {
    stderr.ends_with("错误类别：http_403".as_bytes())
}

fn has_http_403(text: &str) -> bool {
    http_status_pattern().captures_iter(text).any(|capture| {
        capture
            .get(1)
            .is_some_and(|status| status.as_str() == "403")
    })
}

fn extraction_phase(lower: &str) -> &'static str {
    let mut phase = "unknown";
    for line in lower.lines() {
        if !line.starts_with("[youtube]")
            && !line.starts_with("[youtube:tab]")
            && !line.starts_with("[debug] [youtube]")
        {
            continue;
        }
        if line.contains("downloading webpage") {
            phase = "watch_page";
        } else if line.contains("downloading") && line.contains("player api json") {
            phase = "player_api";
        } else if line.contains("downloading m3u8 information") {
            phase = "manifest";
        } else if line.contains("solving js challenge") || line.contains("challenge solver") {
            phase = "js_challenge";
        } else if line.contains("downloading") && line.contains("player") {
            phase = "player_asset";
        }
    }
    phase
}

fn extraction_error_class(lower: &str) -> &'static str {
    if lower.contains("sign in to confirm") || lower.contains("confirm you're not a bot") {
        return "signin_or_bot_check";
    }
    if lower.contains("members-only") || lower.contains("private video") {
        return "access_restricted";
    }
    if let Some(class) = http_error_class(lower) {
        return class;
    }
    if lower.contains("video unavailable") || lower.contains("video has been removed") {
        return "video_unavailable";
    }
    if lower.contains("no video formats found") || lower.contains("no formats found") {
        return "no_playable_formats";
    }
    if lower.contains("challenge") && (lower.contains("fail") || lower.contains("unable")) {
        return "js_challenge_failed";
    }
    if lower.contains("timed out")
        || lower.contains("temporary failure in name resolution")
        || lower.contains("failed to resolve")
        || lower.contains("connection reset")
        || lower.contains("connection refused")
        || lower.contains("network is unreachable")
    {
        return "network_error";
    }
    "unclassified"
}

fn http_error_class(text: &str) -> Option<&'static str> {
    let status = http_status_pattern().captures_iter(text).last()?[1]
        .parse::<u16>()
        .ok()?;
    match status {
        401 => Some("http_401"),
        403 => Some("http_403"),
        429 => Some("http_429"),
        400..=499 => Some("http_4xx"),
        500..=599 => Some("http_5xx"),
        _ => None,
    }
}

fn http_status_pattern() -> &'static regex::Regex {
    static STATUS: OnceLock<regex::Regex> = OnceLock::new();
    STATUS.get_or_init(|| {
        regex::Regex::new(r"\b(?:http (?:error|status)|status code)[\t :]*([45][0-9]{2})\b")
            .expect("valid HTTP failure status")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const JAR: &str = "# Netscape HTTP Cookie File\n#HttpOnly_.example.invalid\tTRUE\t/\tTRUE\t0\tsession\tsynthetic\n";
    #[test]
    fn validates_http_only_session_and_rejects_bad_rows_without_echo() {
        assert_eq!(validate_netscape(JAR).unwrap().count, 1);
        assert!(!validate_netscape("bad\tsecret-value")
            .unwrap_err()
            .to_string()
            .contains("secret-value"));
        assert!(validate_netscape(&format!("{JAR}{}", JAR.lines().last().unwrap())).is_err());
        assert_eq!(
            validate_netscape("# Netscape HTTP Cookie File\n")
                .unwrap()
                .count,
            0
        );
    }
    #[test]
    fn stderr_never_returns_secret_cookie_lines() {
        assert_eq!(
            safe_stderr(b"WARNING: skipping cookie file entry: secret-value\nERROR: broken"),
            b"ERROR: [youtube] stream unavailable"
        );
        assert_eq!(
            safe_stderr(b"ERROR: [youtube] This live event will begin in 12 minutes secret"),
            b"ERROR: [youtube] This live event will begin in 12 minutes"
        );
    }

    #[test]
    fn stderr_reports_phase_and_http_class_without_echoing_sensitive_details() {
        let raw = concat!(
            "[youtube] Downloading webpage\n",
            "[youtube] Downloading tv player API JSON\n",
            "ERROR: [youtube] HTTP Error 403: Forbidden https://googlevideo.com/live?token=SYNTHETIC_TOKEN_VALUE\n",
            "SYNTHETIC_CREDENTIAL_SENTINEL"
        );
        let safe = String::from_utf8(safe_stderr(raw.as_bytes())).unwrap();

        assert_eq!(
            safe,
            "ERROR: [youtube] 提取阶段：player_api；错误类别：http_403"
        );
        assert!(!safe.contains("googlevideo.com"));
        assert!(!safe.contains("token="));
        assert!(!safe.contains("SYNTHETIC_TOKEN_VALUE"));
        assert!(!safe.contains("SYNTHETIC_CREDENTIAL_SENTINEL"));
    }

    #[test]
    fn earlier_http_403_survives_a_later_no_formats_error() {
        let raw = concat!(
            "[youtube] Downloading webpage\n",
            "WARNING: HTTP Error 403: Forbidden https://googlevideo.com/live?token=SYNTHETIC_TOKEN\n",
            "ERROR: [youtube] No video formats found\n",
            "SYNTHETIC_CREDENTIAL_SENTINEL"
        );
        let safe = safe_stderr(raw.as_bytes());

        assert_eq!(
            safe,
            "ERROR: [youtube] 提取阶段：watch_page；错误类别：http_403".as_bytes()
        );
        assert!(is_http_403_diagnostic(&safe));
        assert!(!String::from_utf8_lossy(&safe).contains("SYNTHETIC_TOKEN"));
        assert!(!String::from_utf8_lossy(&safe).contains("SYNTHETIC_CREDENTIAL_SENTINEL"));
        assert!(!is_http_403_diagnostic(b"network_error"));
    }

    #[test]
    fn stderr_reports_manifest_network_failures() {
        let raw = concat!(
            "[youtube] Downloading m3u8 information\n",
            "ERROR: Unable to download manifest: The read operation timed out"
        );

        assert_eq!(
            safe_stderr(raw.as_bytes()),
            "ERROR: [youtube] 提取阶段：manifest；错误类别：network_error".as_bytes()
        );
    }

    #[test]
    fn stderr_ignores_debug_durations_and_prior_recoverable_errors() {
        for prefix in [
            "[debug] cache age: 12 hours\n",
            "[debug] config: This live event has ended\n",
            "ERROR: [youtube] This live event has ended\n",
            "WARNING: [youtube] This live event will begin in 12 minutes\n",
        ] {
            let raw = format!("{prefix}ERROR: [youtube] HTTP Error 503: Service Unavailable");
            assert_eq!(
                String::from_utf8(safe_stderr(raw.as_bytes())).unwrap(),
                "ERROR: [youtube] 提取阶段：unknown；错误类别：http_5xx"
            );
        }
        let warning_403 = safe_stderr(b"[debug] ERROR in config\nWARNING: HTTP Error 403");
        assert!(is_http_403_diagnostic(&warning_403));
        assert!(!String::from_utf8_lossy(&warning_403).contains("WARNING"));
    }

    #[test]
    fn http_class_requires_an_adjacent_complete_status_code() {
        for raw in [
            "http error: unavailable\n403",
            "http error: synthetic-id-403",
            "http error 4037",
            "http error 40",
            "http status 200",
            "error code 403",
        ] {
            assert_eq!(http_error_class(raw), None, "{raw}");
        }
        assert_eq!(http_error_class("http status: 404"), Some("http_4xx"));
        assert_eq!(
            http_error_class("http error 403 then status code: 503"),
            Some("http_5xx")
        );
    }

    #[test]
    fn stderr_uses_only_prefixed_stages_and_the_terminal_error_class() {
        for (progress, expected_phase) in [
            ("[youtube] Downloading webpage", "watch_page"),
            ("[youtube:tab] Downloading webpage", "watch_page"),
            ("[youtube] Downloading player synthetic", "player_asset"),
            (
                "[youtube] [jsc:deno] Solving JS challenges using deno",
                "js_challenge",
            ),
            ("arbitrary text Downloading webpage", "unknown"),
        ] {
            let raw = format!(
                "{progress}\nWARNING: challenge solving failed earlier\nERROR: HTTP Error 429"
            );
            assert_eq!(
                String::from_utf8(safe_stderr(raw.as_bytes())).unwrap(),
                format!("ERROR: [youtube] 提取阶段：{expected_phase}；错误类别：http_429")
            );
        }
        assert_eq!(
            extraction_error_class("challenge solving failed: http error 403"),
            "http_403"
        );
        assert_eq!(
            extraction_error_class("challenge solving failed"),
            "js_challenge_failed"
        );
    }

    #[test]
    fn stderr_maps_http_and_access_errors_to_fixed_classes() {
        for (message, expected) in [
            ("ERROR: HTTP Error 401: Unauthorized", "http_401"),
            ("ERROR: HTTP Error 429: Too Many Requests", "http_429"),
            ("ERROR: HTTP Error 503: Service Unavailable", "http_5xx"),
            (
                "ERROR: Sign in to confirm you're not a bot",
                "signin_or_bot_check",
            ),
            ("ERROR: This video is members-only", "access_restricted"),
            ("ERROR: No video formats found", "no_playable_formats"),
        ] {
            let safe = String::from_utf8(safe_stderr(message.as_bytes())).unwrap();
            assert!(safe.ends_with(expected), "{message}: {safe}");
            assert!(!safe.contains(message));
        }
    }

    #[test]
    fn stderr_keeps_an_ended_sentence_ahead_of_a_duration() {
        assert_eq!(
            safe_stderr(b"ERROR: [youtube:tab] UC: The channel is not currently live secret-value"),
            b"ERROR: [youtube] The channel is not currently live"
        );
        assert_eq!(
            safe_stderr(b"ERROR: [youtube] abc: This live event has ended after 2 hours secret"),
            b"ERROR: [youtube] This live event has ended"
        );
        assert_eq!(
            safe_stderr(b"ERROR: [youtube] abc: Premieres in secret-value"),
            b"ERROR: [youtube] Premieres in"
        );
    }
}

#[cfg(all(test, unix))]
mod process_tests {
    use super::*;
    use serde_json::json;
    use std::path::Path;

    const INITIAL: &str =
        "# Netscape HTTP Cookie File\n.example.invalid\tTRUE\t/\tTRUE\t0\tvalue\t1\n";
    const SCRIPT: &str = r#"
import pathlib,sys,time
mode,marker,release=sys.argv[1:4]
path=pathlib.Path(sys.argv[sys.argv.index('--cookies')+1])
if mode in ('wait','sleep'):
    pathlib.Path(marker).write_text('started')
    if mode=='sleep': time.sleep(60)
    else:
        while not pathlib.Path(release).exists(): time.sleep(.01)
if mode=='truncate': path.write_text('')
elif mode=='bad': path.write_text('# Netscape HTTP Cookie File\ninvalid-secret-row\n')
elif mode=='delete': path.write_text('# Netscape HTTP Cookie File\n')
else:
    count=int(path.read_text().splitlines()[-1].split('\t')[-1])
    path.write_text('# Netscape HTTP Cookie File\n.example.invalid\tTRUE\t/\tTRUE\t0\tvalue\t'+str(count+1)+'\n')
if mode=='failure':
    print('ERROR: synthetic-secret-row',file=sys.stderr)
    sys.exit(1)
print('synthetic-result')
"#;

    struct Directory(PathBuf);
    impl Directory {
        fn new() -> Self {
            let mut nonce = [0u8; 12];
            getrandom::fill(&mut nonce).unwrap();
            let name: String = nonce.iter().map(|n| format!("{n:02x}")).collect();
            let root = std::env::temp_dir().join(format!("bilistream-cookie-test-{name}"));
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }
        fn store(&self) -> Arc<Store> {
            let store = Store::open(self.0.join("data"), self.0.join("keys/master")).unwrap();
            store.write(NAME, json!(INITIAL)).unwrap();
            store
        }
        fn command(&self, mode: &str) -> Command {
            let mut command = Command::new("python3");
            command
                .arg("-c")
                .arg(SCRIPT)
                .arg(mode)
                .arg(self.0.join("started"))
                .arg(self.0.join("release"));
            command
        }
    }
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    async fn wait_for(path: &Path) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !path.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
    fn clean(store: &Store) {
        assert_eq!(fs::read_dir(store.runtime_dir()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn playback_command_captures_phases_without_exposing_raw_diagnostics() {
        let directory = Directory::new();
        let store = directory.store();
        const DIAGNOSTICS: &str = r#"
import sys
assert {'--quiet', '--verbose', '--no-colors'} <= set(sys.argv)
print('[youtube] Downloading webpage', file=sys.stderr)
print('[youtube] Downloading tv player API JSON', file=sys.stderr)
print('WARNING: skipped Cookie: PRIVATE_COOKIE_SENTINEL', file=sys.stderr)
print('ERROR: [youtube] Unable to download API page: HTTP Error 403 https://media.invalid/live?token=PRIVATE_URL_SENTINEL', file=sys.stderr)
sys.exit(1)
"#;
        let config = crate::test_support::config("diagnostic-test", 0);
        for video_id in [None, Some("Synthetic01")] {
            let target =
                crate::plugins::youtube::YoutubeTarget::new("UCexample", video_id).unwrap();
            let playback =
                crate::plugins::youtube::playback_command("yt-dlp", &target, &config.youtube);
            let mut command = Command::new("python3");
            command.args(["-c", DIAGNOSTICS]).args(playback.get_args());
            let output = run_with_store(Arc::clone(&store), command, None, Duration::from_secs(5))
                .await
                .unwrap();
            assert!(!output.status.success());
            assert_eq!(
                output.stderr,
                "ERROR: [youtube] 提取阶段：player_api；错误类别：http_403".as_bytes()
            );
            let error = crate::plugins::youtube::playback_status(
                &output.stdout,
                &output.stderr,
                false,
                &target,
            )
            .unwrap_err();
            let target_kind = if video_id.is_some() {
                "精确视频"
            } else {
                "频道直播页"
            };
            assert_eq!(
                error,
                format!("yt-dlp 取流失败（目标：{target_kind}）：ERROR: [youtube] 提取阶段：player_api；错误类别：http_403")
            );
            assert_eq!(store.read(NAME).unwrap().unwrap().value, INITIAL);
            clean(&store);
        }
    }

    #[tokio::test]
    async fn concurrent_queries_observe_previous_cookie_writeback_and_cleanup() {
        let dir = Directory::new();
        let store = dir.store();
        let first = run_with_store(
            Arc::clone(&store),
            dir.command("increment"),
            None,
            Duration::from_secs(5),
        );
        let second = run_with_store(
            Arc::clone(&store),
            dir.command("increment"),
            None,
            Duration::from_secs(5),
        );
        let (a, b) = tokio::join!(first, second);
        assert!(a.unwrap().status.success());
        assert!(b.unwrap().status.success());
        assert!(store
            .read(NAME)
            .unwrap()
            .unwrap()
            .value
            .as_str()
            .unwrap()
            .ends_with("\t3\n"));
        clean(&store);
    }

    #[tokio::test]
    async fn rejected_partial_and_failed_output_preserve_original_jar() {
        let dir = Directory::new();
        let store = dir.store();
        for mode in ["truncate", "bad", "failure"] {
            let result = run_with_store(
                Arc::clone(&store),
                dir.command(mode),
                None,
                Duration::from_secs(5),
            )
            .await;
            if mode == "failure" {
                let output = result.unwrap();
                assert!(!output.status.success());
                assert!(!String::from_utf8_lossy(&output.stderr).contains("secret-row"));
            } else {
                assert!(result.is_err());
            }
            assert_eq!(store.read(NAME).unwrap().unwrap().value, INITIAL);
            clean(&store);
        }
    }

    #[tokio::test]
    async fn successful_cookie_deletion_is_not_resurrected() {
        let dir = Directory::new();
        let store = dir.store();
        run_with_store(
            Arc::clone(&store),
            dir.command("delete"),
            None,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert!(!status_from(&store).unwrap().configured);
        clean(&store);
    }

    #[tokio::test]
    async fn read_only_metadata_check_discards_extractor_cookie_updates() {
        let dir = Directory::new();
        let store = dir.store();
        let output = run_owned(
            Arc::clone(&store),
            dir.command("update"),
            None,
            tokio::time::Instant::now() + Duration::from_secs(5),
            std::future::pending(),
            false,
            None,
        )
        .await
        .unwrap();
        assert!(output.status.success());
        assert_eq!(store.read(NAME).unwrap().unwrap().value, INITIAL);
        clean(&store);
    }

    #[tokio::test]
    async fn clear_during_query_rejects_old_output_and_writeback() {
        let dir = Directory::new();
        let store = dir.store();
        let copy = Arc::clone(&store);
        let command = dir.command("wait");
        let query = tokio::spawn(async move {
            run_with_store(copy, command, None, Duration::from_secs(5)).await
        });
        wait_for(&dir.0.join("started")).await;
        let revision = store.revision(NAME).unwrap().unwrap();
        store.compare_exchange(NAME, revision, json!("")).unwrap();
        fs::write(dir.0.join("release"), b"ready").unwrap();
        assert_eq!(
            query.await.unwrap().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(!status_from(&store).unwrap().configured);
        clean(&store);
    }

    #[tokio::test]
    async fn cancelled_query_reaps_child_before_removing_cookie_file() {
        let dir = Directory::new();
        let store = dir.store();
        let copy = Arc::clone(&store);
        let command = dir.command("sleep");
        let query = tokio::spawn(async move {
            run_with_store(copy, command, None, Duration::from_secs(10)).await
        });
        wait_for(&dir.0.join("started")).await;
        let job = fs::read_dir(store.runtime_dir())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let pid: i32 = fs::read_to_string(job.join("child.pid"))
            .unwrap()
            .parse()
            .unwrap();
        query.abort();
        assert!(query.await.unwrap_err().is_cancelled());
        tokio::time::timeout(Duration::from_secs(5), async {
            while job.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
        assert_eq!(store.read(NAME).unwrap().unwrap().value, INITIAL);
        clean(&store);
    }

    #[tokio::test]
    async fn outer_operation_cancellation_waits_for_reap_and_preserves_cookie_generation() {
        let dir = Directory::new();
        let store = dir.store();
        let copy = Arc::clone(&store);
        let command = dir.command("sleep");
        let (cancel, cancelled) = tokio::sync::oneshot::channel();
        let query = tokio::spawn(async move {
            run_owned(
                copy,
                command,
                None,
                tokio::time::Instant::now() + Duration::from_secs(10),
                async {
                    let _ = cancelled.await;
                },
                true,
                None,
            )
            .await
        });
        wait_for(&dir.0.join("started")).await;
        let job = fs::read_dir(store.runtime_dir())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let pid: i32 = fs::read_to_string(job.join("child.pid"))
            .unwrap()
            .parse()
            .unwrap();
        cancel.send(()).unwrap();
        assert_eq!(
            query.await.unwrap().unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
        assert!(!job.exists(), "acknowledgement follows jar cleanup");
        assert_eq!(store.read(NAME).unwrap().unwrap().value, INITIAL);
        clean(&store);
    }

    #[tokio::test]
    async fn timed_out_query_keeps_data_and_cleans_runtime_directory() {
        let dir = Directory::new();
        let store = dir.store();
        let result = run_with_store(
            Arc::clone(&store),
            dir.command("sleep"),
            None,
            Duration::from_millis(150),
        )
        .await;
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(store.read(NAME).unwrap().unwrap().value, INITIAL);
        clean(&store);
    }
}
