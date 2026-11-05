use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::LockResult;

use std::time::Duration;

// Global download progress tracking
lazy_static::lazy_static! {
    static ref DOWNLOAD_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
    static ref DOWNLOAD_COMPLETE: AtomicBool = AtomicBool::new(false);
    static ref DOWNLOAD_PROGRESS: AtomicUsize = AtomicUsize::new(0);
    static ref DOWNLOAD_TOTAL: AtomicUsize = AtomicUsize::new(0);
    static ref DOWNLOAD_MESSAGE: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
}

pub fn is_download_in_progress() -> bool {
    DOWNLOAD_IN_PROGRESS.load(Ordering::Relaxed)
}

pub fn is_download_complete() -> bool {
    DOWNLOAD_COMPLETE.load(Ordering::Relaxed)
}

pub fn get_download_progress() -> (usize, usize, String) {
    let progress = DOWNLOAD_PROGRESS.load(Ordering::Relaxed);
    let total = DOWNLOAD_TOTAL.load(Ordering::Relaxed);
    let message = recover_lock(DOWNLOAD_MESSAGE.lock(), "dependency download message").clone();
    (progress, total, message)
}

fn set_download_message(msg: &str) {
    *recover_lock(DOWNLOAD_MESSAGE.lock(), "dependency download message") = msg.to_string();
    tracing::info!("{}", msg);
}

#[cfg(target_os = "windows")]
const YT_DLP_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe";
#[cfg(target_os = "windows")]
const FFMPEG_URL: &str = "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip";

/// Land this binary's own `webui/dist` beside the executable.
///
/// The panel is served from a snapshot of those files taken at startup, so the
/// copy on disk has to be this build's before the router loads it. This runs
/// on every boot, not only when a file is missing: a restart that keeps the
/// previous release's page makes every new control look like it was never
/// built. Cheap when nothing changed — one byte compare per asset.
pub fn refresh_bundled_assets() -> Result<usize, Box<dyn Error>> {
    let exe_dir = current_exe_dir()?;
    Ok(crate::webui::assets::install_missing_assets(&exe_dir)?)
}

// A failed or cancelled setup cannot leave the panel stuck at "downloading".
struct DownloadProgress;
impl Drop for DownloadProgress {
    fn drop(&mut self) {
        DOWNLOAD_IN_PROGRESS.store(false, Ordering::Relaxed);
    }
}

/// Ensure all required files and dependencies are present
pub async fn ensure_all_dependencies() -> Result<(), Box<dyn Error>> {
    if DOWNLOAD_IN_PROGRESS.swap(true, Ordering::Relaxed) {
        return Err("依赖检查已在进行".into());
    }
    let _progress = DownloadProgress;
    DOWNLOAD_COMPLETE.store(false, Ordering::Relaxed);

    // Count total items to download
    let mut total_items = 0;

    // Check what needs to be downloaded
    let exe_dir = current_exe_dir()?;

    // The panel is served from disk, so a new binary has to land its own
    // `webui/dist` before anything looks at it — otherwise last release's page
    // keeps running and every new button looks like it was never built. This
    // runs on every boot, not only when something is missing.
    match refresh_bundled_assets() {
        Ok(0) => {}
        Ok(refreshed) => tracing::info!("界面文件已更新（{refreshed} 个）"),
        Err(error) => tracing::warn!("界面文件更新失败：{error}"),
    }

    if !crate::storage::contains("areas.json").unwrap_or(false) {
        total_items += 1;
    }
    if !crate::storage::contains("channels.json").unwrap_or(false) {
        total_items += 1;
    }
    total_items += crate::webui::assets::missing_asset_count(&exe_dir);

    #[cfg(target_os = "windows")]
    {
        if !exe_dir.join("yt-dlp.exe").exists() {
            total_items += 1;
        }
        total_items += FFMPEG_EXECUTABLES
            .iter()
            .filter(|name| !exe_dir.join(name).exists())
            .count();
    }

    DOWNLOAD_TOTAL.store(total_items, Ordering::Relaxed);
    DOWNLOAD_PROGRESS.store(0, Ordering::Relaxed);

    if total_items == 0 {
        set_download_message("所有依赖已就绪");
        DOWNLOAD_COMPLETE.store(true, Ordering::Relaxed);
        return Ok(());
    }

    set_download_message(&format!("准备安装 {} 个文件…", total_items));

    // First, ensure required data files (cross-platform)
    ensure_required_files().await?;

    // Then, ensure platform-specific dependencies
    #[cfg(target_os = "windows")]
    ensure_windows_dependencies().await?;

    #[cfg(not(target_os = "windows"))]
    ensure_linux_dependencies().await?;

    set_download_message("所有依赖已就绪！");
    DOWNLOAD_COMPLETE.store(true, Ordering::Relaxed);

    Ok(())
}

/// Ensure required data files (areas.json, channels.json, webui)
async fn ensure_required_files() -> Result<(), Box<dyn Error>> {
    let exe_dir = current_exe_dir()?;

    let initialized = initialize_user_data(&exe_dir).await?;
    DOWNLOAD_PROGRESS.fetch_add(initialized, Ordering::Relaxed);
    Ok(())
}

/// New installations start with user-owned data, never the developer's roster.
pub(crate) async fn initialize_user_data(_directory: &Path) -> Result<usize, String> {
    tokio::task::spawn_blocking(crate::storage::global)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    Ok(0)
}

/// Ensure Windows-specific dependencies (yt-dlp, ffmpeg)
#[cfg(target_os = "windows")]
async fn ensure_windows_dependencies() -> Result<(), Box<dyn Error>> {
    let exe_dir = current_exe_dir()?;

    println!("检查 Windows 依赖项…");

    // Check and download yt-dlp
    let yt_dlp_path = exe_dir.join("yt-dlp.exe");
    if !yt_dlp_path.exists() {
        println!("下载 yt-dlp.exe…");
        download_file_to_path(YT_DLP_URL, &yt_dlp_path).await?;
        println!("yt-dlp.exe 下载完成");
    } else {
        println!("yt-dlp.exe 已存在");
    }

    if FFMPEG_EXECUTABLES
        .iter()
        .any(|name| !exe_dir.join(name).exists())
    {
        println!("补齐 FFmpeg / ffprobe（这可能需要几分钟）…");
        let installed = download_and_extract_ffmpeg(&exe_dir).await?;
        DOWNLOAD_PROGRESS.fetch_add(installed, Ordering::Relaxed);
        println!("FFmpeg / ffprobe 已就绪");
    } else {
        println!("FFmpeg / ffprobe 已存在");
    }

    // Check for streamlink (needs to be installed separately)
    if !check_command_installed("streamlink").await {
        println!("streamlink 未安装");
        println!("   对于 Twitch 支持，请安装 streamlink：");
        println!("   1. 下载：https://github.com/streamlink/windows-builds/releases");
        println!("   2. 或使用：pip install streamlink");
        println!("   3. 安装 ttvlol 插件：https://github.com/2bc4/streamlink-ttvlol");
        println!();
    } else {
        println!("streamlink 已安装");
    }

    // Check for Deno (required by yt-dlp)
    if !check_command_installed("deno").await {
        println!("Deno 未安装");
        println!("   yt-dlp 需要 Deno 获取 m3u8");
        println!("   正在自动安装 Deno…");

        match install_deno_windows().await {
            Ok(_) => {
                println!("Deno 安装成功");
                println!("   请重启程序以使 Deno 生效");
            }
            Err(e) => {
                println!("Deno 自动安装失败：{}", e);
                println!("   请手动安装：");
                println!("   PowerShell: irm https://deno.land/install.ps1 | iex");
            }
        }
        println!();
    } else {
        println!("Deno 已安装");
    }

    println!("核心依赖项已就绪\n");
    Ok(())
}

#[cfg(target_os = "windows")]
async fn install_deno_windows() -> Result<(), Box<dyn Error>> {
    println!("下载 Deno 安装脚本…");
    let client = dependency_client()?;
    let script = crate::plugins::http::download_file_limited(
        client.get("https://deno.land/install.ps1"),
        &std::env::temp_dir(),
        "ps1",
        1024 * 1024,
        DEPENDENCY_TIMEOUT,
    )
    .await?;
    println!("运行安装脚本…");
    let deadline = tokio::time::Instant::now() + DEPENDENCY_TIMEOUT;
    let (mut sender, receiver) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        // Keep the script until the installer/tree has stopped even if setup
        // is cancelled. The subprocess boundary owns output/deadline cleanup.
        let mut command = std::process::Command::new("powershell");
        crate::plugins::subprocess::configure_no_window(&mut command);
        command
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(script.path());
        let output = crate::plugins::subprocess::command_output_cancellable(
            command,
            deadline,
            "Deno installer",
            sender.closed(),
            None,
        )
        .await;
        drop(script);
        let _ = sender.send(output);
    });
    let output = receiver
        .await
        .map_err(|_| std::io::Error::other("安装任务已停止"))??;
    if output.status.success() {
        println!("安装输出：");
        println!("{}", String::from_utf8_lossy(&output.stdout));
        Ok(())
    } else {
        Err(format!(
            "安装失败：{}",
            crate::logging::safe_diagnostic(&String::from_utf8_lossy(&output.stderr))
        )
        .into())
    }
}

/// Ensure Linux-specific dependencies (yt-dlp, ffmpeg, streamlink, deno)
#[cfg(not(target_os = "windows"))]
async fn ensure_linux_dependencies() -> Result<(), Box<dyn Error>> {
    println!("检查 Linux 依赖项…");

    // Check for yt-dlp
    if !check_command_installed("yt-dlp").await {
        println!("yt-dlp 未安装");
        println!("   安装方法：");
        println!("   sudo curl -L https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp -o /usr/local/bin/yt-dlp");
        println!("   sudo chmod a+rx /usr/local/bin/yt-dlp");
        println!("   或使用：pip install yt-dlp");
        println!();
    } else {
        println!("yt-dlp 已安装");
    }

    // Check for ffmpeg
    if !check_command_installed("ffmpeg").await {
        println!("ffmpeg 未安装");
        println!("   安装方法：");
        println!("   Ubuntu/Debian: sudo apt install ffmpeg");
        println!("   Fedora: sudo dnf install ffmpeg");
        println!("   Arch: sudo pacman -S ffmpeg");
        println!();
    } else {
        println!("ffmpeg 已安装");
    }

    // Check for streamlink
    if !check_command_installed("streamlink").await {
        println!("streamlink 未安装");
        println!("   对于 Twitch 支持，请安装 streamlink：");
        println!("   pip install streamlink");
        println!("   安装 ttvlol 插件：https://github.com/2bc4/streamlink-ttvlol");
        println!();
    } else {
        println!("streamlink 已安装");
    }

    // Check for Deno
    if !check_command_installed("deno").await {
        println!("Deno 未安装");
        println!("   yt-dlp 需要 Deno 来处理某些网站（如 YouTube）");
        println!("   安装方法：");
        println!("   curl -fsSL https://deno.land/install.sh | sh");
        println!("   然后将 Deno 添加到 PATH：");
        println!("   export PATH=\"$HOME/.deno/bin:$PATH\"");
        println!();
    } else {
        println!("Deno 已安装");
    }

    println!("依赖项检查完成\n");
    Ok(())
}

const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(target_os = "windows")]
const DEPENDENCY_TIMEOUT: Duration = Duration::from_secs(300);
// Release metadata recorded in task research; leave generous headroom without
// treating large executable/archive payloads as in-memory response bodies.
#[cfg(target_os = "windows")]
const MAX_YT_DLP_BYTES: u64 = 128 * 1024 * 1024;
#[cfg(any(windows, test))]
const MAX_FFMPEG_BYTES: u64 = 512 * 1024 * 1024;
#[cfg(any(windows, test))]
const FFMPEG_EXECUTABLES: [&str; 2] = ["ffmpeg.exe", "ffprobe.exe"];

async fn check_command_installed(command: &str) -> bool {
    let mut process = std::process::Command::new(command);
    crate::plugins::subprocess::configure_no_window(&mut process);
    process.arg(if matches!(command, "ffmpeg" | "ffprobe") {
        "-version"
    } else {
        "--version"
    });
    crate::plugins::subprocess::command_output_with_timeout(
        process,
        VERSION_TIMEOUT,
        "dependency version",
    )
    .await
    .map(|output| output.status.success())
    .unwrap_or(false)
}

#[cfg(target_os = "windows")]
fn dependency_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(DEPENDENCY_TIMEOUT)
        .build()
}

#[cfg(target_os = "windows")]
async fn download_file_to_path(url: &str, dest: &Path) -> Result<(), Box<dyn Error>> {
    let parent = dest.parent().ok_or("依赖文件目录无效")?;
    let download = crate::plugins::http::download_file_limited(
        dependency_client()?.get(url),
        parent,
        "exe",
        MAX_YT_DLP_BYTES,
        DEPENDENCY_TIMEOUT,
    )
    .await?;
    let dest = dest.to_path_buf();
    tokio::task::spawn_blocking(move || download.persist(&dest)).await??;
    Ok(())
}

#[cfg(target_os = "windows")]
async fn download_and_extract_ffmpeg(dest_dir: &Path) -> Result<usize, Box<dyn Error>> {
    let download = crate::plugins::http::download_file_limited(
        dependency_client()?.get(FFMPEG_URL),
        dest_dir,
        "zip",
        MAX_FFMPEG_BYTES,
        DEPENDENCY_TIMEOUT,
    )
    .await?;
    let dest_dir = dest_dir.to_path_buf();
    Ok(tokio::task::spawn_blocking(move || extract_ffmpeg(download.path(), &dest_dir)).await??)
}

#[cfg(any(windows, test))]
fn extract_ffmpeg(archive_path: &Path, dest_dir: &Path) -> std::io::Result<usize> {
    extract_ffmpeg_limited(archive_path, dest_dir, MAX_FFMPEG_BYTES)
}

#[cfg(any(windows, test))]
fn extract_ffmpeg_limited(
    archive_path: &Path,
    dest_dir: &Path,
    limit: u64,
) -> std::io::Result<usize> {
    use std::io::{self, Read};
    let missing = FFMPEG_EXECUTABLES.map(|name| !dest_dir.join(name).exists());
    if !missing.iter().any(|missing| *missing) {
        return Ok(0);
    }
    let mut input = std::fs::File::open(archive_path)?;
    let (count, directory) = dependency_archive_directory(&mut input)?;
    let mut archive = zip::ZipArchive::with_config(
        zip::read::Config {
            archive_offset: zip::read::ArchiveOffset::Known(0),
        },
        input,
    )?;
    if archive.len() != count || archive.central_directory_start() != directory {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "依赖包目录或成员数量无效",
        ));
    }
    let mut seen = [false; 2];
    let mut staged = Vec::with_capacity(2);
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let Some(tool) = FFMPEG_EXECUTABLES
            .iter()
            .position(|name| entry.name().rsplit(['/', '\\']).next() == Some(*name))
        else {
            continue;
        };
        let valid_path = entry.enclosed_name().is_some_and(|path| {
            path.parent()
                .and_then(Path::file_name)
                .is_some_and(|name| name == "bin")
        });
        if seen[tool] || !valid_path || entry.name().contains('\\') || entry.is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "依赖包成员路径无效或重复",
            ));
        }
        seen[tool] = true;
        if !missing[tool] {
            continue;
        }
        if entry.size() > limit || entry.size() == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "依赖可执行文件大小无效",
            ));
        }
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|_| io::Error::other("无法创建依赖临时文件"))?;
        let suffix = nonce.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let temporary = StagedExecutable(dest_dir.join(format!(".ffmpeg-{suffix}.part")));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut output = options.open(&temporary.0)?;
        let written = io::copy(
            &mut entry.by_ref().take(limit.saturating_add(1)),
            &mut output,
        )?;
        if written > limit || written == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "依赖可执行文件大小无效",
            ));
        }
        output.sync_all()?;
        drop(output);
        staged.push((tool, temporary));
    }
    if missing
        .iter()
        .zip(seen)
        .any(|(missing, seen)| *missing && !seen)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "下载包内缺少 FFmpeg / ffprobe",
        ));
    }
    let mut installed = 0;
    for (tool, temporary) in staged {
        match publish_missing_executable(&temporary.0, &dest_dir.join(FFMPEG_EXECUTABLES[tool])) {
            Ok(()) => installed += 1,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Ok(installed)
}

#[cfg(any(windows, test))]
fn dependency_archive_directory(file: &mut std::fs::File) -> std::io::Result<(usize, u64)> {
    use std::io::{self, Read, Seek, SeekFrom};
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "依赖包ZIP目录无效");
    let length = file.metadata()?.len();
    if !(22..=MAX_FFMPEG_BYTES).contains(&length) {
        return Err(invalid());
    }
    let tail_len = length.min(22 + u64::from(u16::MAX));
    file.seek(SeekFrom::End(-(tail_len as i64)))?;
    let mut tail = vec![0; tail_len as usize];
    file.read_exact(&mut tail)?;
    let terminal = (0..=tail.len() - 22)
        .rev()
        .find(|at| {
            tail[*at..].starts_with(b"PK\x05\x06")
                && *at + 22 + usize::from(u16::from_le_bytes([tail[*at + 20], tail[*at + 21]]))
                    == tail.len()
        })
        .ok_or_else(invalid)?;
    let footer = &tail[terminal..];
    let number16 = |at| u16::from_le_bytes([footer[at], footer[at + 1]]);
    let number32 = |at| u32::from_le_bytes(footer[at..at + 4].try_into().unwrap());
    let count = usize::from(number16(10));
    let directory = u64::from(number32(16));
    let directory_bytes = u64::from(number32(12));
    if count == 0
        || count > 8192
        || number16(4) != 0
        || number16(6) != 0
        || number16(8) != number16(10)
        || directory_bytes > 8 * 1024 * 1024
        || directory + directory_bytes != length - tail_len + terminal as u64
    {
        return Err(invalid());
    }
    let end = directory + directory_bytes;
    let mut position = directory;
    for _ in 0..count {
        if end.saturating_sub(position) < 46 {
            return Err(invalid());
        }
        file.seek(SeekFrom::Start(position))?;
        let mut header = [0; 46];
        file.read_exact(&mut header)?;
        if !header.starts_with(b"PK\x01\x02") {
            return Err(invalid());
        }
        position += 46;
        for offset in [28, 30, 32] {
            position += u64::from(u16::from_le_bytes([header[offset], header[offset + 1]]));
        }
        if position > end {
            return Err(invalid());
        }
    }
    if position != end {
        return Err(invalid());
    }
    file.seek(SeekFrom::Start(0))?;
    Ok((count, directory))
}

#[cfg(windows)]
fn publish_missing_executable(source: &Path, destination: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let source: Vec<_> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let destination: Vec<_> = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    if unsafe { winapi::um::winbase::MoveFileW(source.as_ptr(), destination.as_ptr()) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(all(not(windows), test))]
fn publish_missing_executable(source: &Path, destination: &Path) -> std::io::Result<()> {
    std::fs::hard_link(source, destination)
}

#[cfg(any(windows, test))]
struct StagedExecutable(PathBuf);
#[cfg(any(windows, test))]
impl Drop for StagedExecutable {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub fn check_files_exist() -> bool {
    let Ok(exe_dir) = current_exe_dir() else {
        return false;
    };

    let webui_index = exe_dir.join("webui").join("dist").join("index.html");

    crate::storage::contains("areas.json").unwrap_or(false)
        && crate::storage::contains("channels.json").unwrap_or(false)
        && webui_index.exists()
}

fn current_exe_dir() -> Result<PathBuf, Box<dyn Error>> {
    let exe = std::env::current_exe()?;
    executable_parent_dir(&exe)
}

fn executable_parent_dir(exe: &Path) -> Result<PathBuf, Box<dyn Error>> {
    exe.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("Failed to get executable directory: {}", exe.display()).into())
}

fn recover_lock<T>(lock: LockResult<T>, name: &str) -> T {
    lock.unwrap_or_else(|poisoned| {
        tracing::warn!("检测到 Poisoned 锁，已强制恢复 ({})", name);
        poisoned.into_inner()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ExtractionFixture(PathBuf);
    impl ExtractionFixture {
        fn new(name: &str, bytes: &[u8]) -> Self {
            Self::entries(&[(name, bytes)])
        }

        fn entries(entries: &[(&str, &[u8])]) -> Self {
            use std::io::Write;
            let mut nonce = [0u8; 8];
            getrandom::fill(&mut nonce).unwrap();
            let path = std::env::temp_dir().join(format!(
                "bilistream-extract-test-{:x}",
                u64::from_le_bytes(nonce)
            ));
            std::fs::create_dir(&path).unwrap();
            let file = std::fs::File::create(path.join("ffmpeg.zip")).unwrap();
            let mut archive = zip::ZipWriter::new(file);
            for (name, bytes) in entries {
                archive
                    .start_file(
                        *name,
                        zip::write::SimpleFileOptions::default()
                            .compression_method(zip::CompressionMethod::Deflated),
                    )
                    .unwrap();
                archive.write_all(bytes).unwrap();
            }
            archive.finish().unwrap();
            Self(path)
        }
    }
    impl Drop for ExtractionFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn dependency_extraction_publishes_only_a_complete_nonempty_executable() {
        let fixture = ExtractionFixture::entries(&[
            ("ffmpeg-master/bin/ffmpeg.exe", b"completed executable"),
            ("ffmpeg-master/bin/ffprobe.exe", b"completed probe"),
        ]);
        assert_eq!(
            extract_ffmpeg(&fixture.0.join("ffmpeg.zip"), &fixture.0).unwrap(),
            2
        );
        assert_eq!(
            std::fs::read(fixture.0.join("ffmpeg.exe")).unwrap(),
            b"completed executable"
        );
        assert_eq!(
            std::fs::read(fixture.0.join("ffprobe.exe")).unwrap(),
            b"completed probe"
        );
        assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 3);
    }

    #[test]
    fn missing_probe_is_installed_without_replacing_ffmpeg() {
        let fixture = ExtractionFixture::entries(&[
            (
                "release/bin/ffmpeg.exe",
                b"replacement must not be published",
            ),
            ("release/bin/ffprobe.exe", b"new probe"),
        ]);
        std::fs::write(fixture.0.join("ffmpeg.exe"), b"in use").unwrap();
        assert_eq!(
            extract_ffmpeg(&fixture.0.join("ffmpeg.zip"), &fixture.0).unwrap(),
            1
        );
        assert_eq!(
            std::fs::read(fixture.0.join("ffmpeg.exe")).unwrap(),
            b"in use"
        );
        assert_eq!(
            std::fs::read(fixture.0.join("ffprobe.exe")).unwrap(),
            b"new probe"
        );
        assert_eq!(
            extract_ffmpeg(&fixture.0.join("ffmpeg.zip"), &fixture.0).unwrap(),
            0
        );
        assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 3);
    }

    #[test]
    fn invalid_missing_or_oversized_executable_preserves_installed_binary() {
        for (name, bytes, limit) in [
            ("../bin/ffprobe.exe", b"new".as_slice(), 100),
            ("wrong/ffprobe.exe", b"new", 100),
            ("bin/ffmpeg.exe", b"new", 100),
            ("bin/ffprobe.exe", b"large", 4),
            ("bin/ffprobe.exe", b"", 100),
        ] {
            let fixture = ExtractionFixture::new(name, bytes);
            std::fs::write(fixture.0.join("ffmpeg.exe"), b"existing").unwrap();
            assert!(
                extract_ffmpeg_limited(&fixture.0.join("ffmpeg.zip"), &fixture.0, limit).is_err()
            );
            assert_eq!(
                std::fs::read(fixture.0.join("ffmpeg.exe")).unwrap(),
                b"existing"
            );
            assert_eq!(
                std::fs::read_dir(&fixture.0).unwrap().count(),
                2,
                "no incomplete executable remains"
            );
        }
    }

    #[test]
    fn duplicate_or_missing_member_cannot_publish_half_an_installation() {
        for entries in [
            vec![("bin/ffmpeg.exe", b"valid".as_slice())],
            vec![
                ("a/bin/ffmpeg.exe", b"first".as_slice()),
                ("b/bin/ffmpeg.exe", b"second".as_slice()),
                ("a/bin/ffprobe.exe", b"probe".as_slice()),
            ],
            vec![
                ("bin/ffmpeg.exe", b"valid".as_slice()),
                ("bin/ffprobe.exe", b"".as_slice()),
            ],
        ] {
            let fixture = ExtractionFixture::entries(&entries);
            assert!(extract_ffmpeg(&fixture.0.join("ffmpeg.zip"), &fixture.0).is_err());
            assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 1);
        }
    }

    #[test]
    fn identical_zip_names_are_rejected_before_publication() {
        let fixture = ExtractionFixture::entries(&[
            ("bin/ffmpeg.exe", b"ffmpeg"),
            ("bin/ffprobe.exe", b"first probe"),
            ("bin/ffprobe.exf", b"second probe"),
        ]);
        let archive = fixture.0.join("ffmpeg.zip");
        let bytes = std::fs::read(&archive).unwrap();
        let old = b"bin/ffprobe.exf";
        let mut replaced = bytes.clone();
        for position in bytes
            .windows(old.len())
            .enumerate()
            .filter_map(|(position, bytes)| (bytes == old).then_some(position))
        {
            replaced[position + old.len() - 1] = b'e';
        }
        std::fs::write(&archive, replaced).unwrap();
        assert_eq!(
            zip::ZipArchive::new(std::fs::File::open(&archive).unwrap())
                .unwrap()
                .len(),
            2
        );
        assert!(extract_ffmpeg(&archive, &fixture.0).is_err());
        assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 1);
    }

    #[test]
    fn excessive_zip_directory_count_is_rejected_without_index_allocation() {
        let fixture = ExtractionFixture::entries(&[
            ("bin/ffmpeg.exe", b"ffmpeg"),
            ("bin/ffprobe.exe", b"probe"),
        ]);
        let archive = fixture.0.join("ffmpeg.zip");
        let mut bytes = std::fs::read(&archive).unwrap();
        let end = bytes.len() - 22;
        for invalid_count in [8193u16, 1] {
            for offset in [8, 10] {
                bytes[end + offset..end + offset + 2].copy_from_slice(&invalid_count.to_le_bytes());
            }
            std::fs::write(&archive, &bytes).unwrap();
            assert!(
                dependency_archive_directory(&mut std::fs::File::open(&archive).unwrap()).is_err()
            );
        }
        assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 1);
    }

    #[test]
    fn publication_never_replaces_an_existing_destination() {
        let fixture = ExtractionFixture::new("bin/ffprobe.exe", b"archive");
        let source = fixture.0.join("staged.exe");
        let destination = fixture.0.join("ffprobe.exe");
        std::fs::write(&source, b"new").unwrap();
        std::fs::write(&destination, b"existing").unwrap();
        assert_eq!(
            publish_missing_executable(&source, &destination)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read(&destination).unwrap(), b"existing");
        assert_eq!(std::fs::read(&source).unwrap(), b"new");
    }

    #[test]
    fn zip_archives_round_trip_deflate() {
        use std::io::{Cursor, Read, Write};
        use zip::write::SimpleFileOptions;

        let body = "ffmpeg".repeat(512);
        let mut buffer = Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(&mut buffer);
        writer
            .start_file(
                "ffmpeg-master/bin/ffmpeg.exe",
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
            )
            .unwrap();
        writer.write_all(body.as_bytes()).unwrap();
        writer.finish().unwrap();

        let compressed = buffer.into_inner();
        assert!(
            compressed.len() < body.len(),
            "entry was stored, not deflated, so this would not exercise the backend"
        );

        let mut archive = zip::ZipArchive::new(Cursor::new(compressed)).unwrap();
        assert_eq!(archive.len(), 1);
        let mut entry = archive.by_index(0).unwrap();
        assert_eq!(entry.name(), "ffmpeg-master/bin/ffmpeg.exe");
        let mut extracted = String::new();
        entry.read_to_string(&mut extracted).unwrap();
        assert_eq!(extracted, body);
    }
}
