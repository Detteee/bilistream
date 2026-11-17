use std::future::Future;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use image::{DynamicImage, Rgba, RgbaImage};
use serde::Deserialize;
use tokio::time::Instant;

use crate::notify::media;
use crate::plugins::subprocess::{
    command_output_cancellable, configure_no_window, executable_command,
};

pub(super) const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
pub(super) const MAX_INTERVAL_SECONDS: f64 = 300.0;
pub(super) const FRAME_COUNT: usize = 6;
const MAX_JPEG_BYTES: usize = 3 * 1024 * 1024;
const TILE: u32 = 500;
const GAP: u32 = 4;
const MAX_BOXES: usize = 4096;
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) struct Captured {
    pub jpeg: Vec<u8>,
    pub duration_ms: u64,
    pub interval_ms: (u64, u64),
    pub targets_ms: Vec<u64>,
    pub partial: bool,
}

pub(super) async fn capture(
    path: &Path,
    range: Option<(f64, f64)>,
    deadline: Instant,
    current: &(impl Fn() -> bool + Sync),
    cancelled: impl Future<Output = ()>,
) -> io::Result<Captured> {
    if !current() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "视频处理已取消"));
    }
    let input = path.to_path_buf();
    tokio::task::spawn_blocking(move || validate_container(&input))
        .await
        .map_err(|_| io::Error::other("视频容器检查失败"))??;
    tokio::pin!(cancelled);
    let probe = command_output_cancellable(
        probe_command(path),
        deadline.min(Instant::now() + PROBE_TIMEOUT),
        "video probe",
        super::while_current(current, &mut cancelled),
        None,
    )
    .await?;
    if !probe.status.success() {
        return Err(invalid("视频格式无法探测"));
    }
    let duration = probe_duration(&probe.stdout)?;
    let interval = visual_interval(duration, range)?;
    let targets = sample_times(interval);
    let mut frames = Vec::with_capacity(FRAME_COUNT);
    let mut successful = Vec::with_capacity(FRAME_COUNT);
    for seconds in &targets {
        let output = command_output_cancellable(
            frame_command(path, *seconds),
            deadline,
            "video frame",
            super::while_current(current, &mut cancelled),
            None,
        )
        .await;
        match output {
            Ok(output) if output.status.success() && output.stdout.len() <= MAX_JPEG_BYTES => {
                frames.push(output.stdout);
                successful.push(milliseconds(*seconds));
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => return Err(error),
            Err(error) if error.kind() == io::ErrorKind::TimedOut => break,
            _ => {}
        }
    }
    if frames.is_empty() {
        return Err(invalid("未提取到视频画面"));
    }
    let (jpeg, targets_ms) = media::run_admitted_until(
        deadline,
        super::while_current(current, &mut cancelled),
        move || contact_sheet(frames, successful),
    )
    .await??;
    if !current() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "视频处理已取消"));
    }
    Ok(Captured {
        jpeg,
        duration_ms: milliseconds(duration),
        interval_ms: (milliseconds(interval.0), milliseconds(interval.1)),
        partial: targets_ms.len() != targets.len(),
        targets_ms,
    })
}

fn local_input(command: &mut Command, path: &Path) {
    command
        .arg("-max_pixels")
        .arg(media::MAX_PIXELS.to_string())
        .args([
            "-threads",
            "1",
            "-max_alloc",
            "67108864",
            "-probesize",
            "2097152",
            "-analyzeduration",
            "3000000",
            "-protocol_whitelist",
            "file,pipe",
            "-enable_drefs",
            "0",
            "-use_absolute_path",
            "0",
            "-f",
            "mov",
            "-i",
        ])
        .arg(path);
}

fn probe_command(path: &Path) -> Command {
    let mut command = Command::new(executable_command("ffprobe.exe", "ffprobe"));
    configure_no_window(&mut command);
    command.args([
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-show_entries",
        "format=duration:stream=width,height,duration",
        "-of",
        "json",
    ]);
    local_input(&mut command, path);
    command
}

fn frame_command(path: &Path, seconds: f64) -> Command {
    let mut command = Command::new(executable_command("ffmpeg.exe", "ffmpeg"));
    configure_no_window(&mut command);
    command
        .args(["-nostdin", "-v", "error", "-filter_threads", "1", "-ss"])
        .arg(format!("{seconds:.3}"));
    local_input(&mut command, path);
    command.args([
        "-map",
        "0:v:0",
        "-an",
        "-sn",
        "-dn",
        "-frames:v",
        "1",
        "-vf",
        "scale=500:500:force_original_aspect_ratio=decrease",
        "-c:v",
        "mjpeg",
        "-q:v",
        "3",
        "-threads:v",
        "1",
        "-f",
        "image2pipe",
        "pipe:1",
    ]);
    command
}

#[derive(Deserialize)]
struct Probe {
    #[serde(default)]
    streams: Vec<Stream>,
    format: Option<Format>,
}

#[derive(Deserialize)]
struct Stream {
    width: Option<u32>,
    height: Option<u32>,
    duration: Option<String>,
}

#[derive(Deserialize)]
struct Format {
    duration: Option<String>,
}

fn probe_duration(bytes: &[u8]) -> io::Result<f64> {
    let probe: Probe = serde_json::from_slice(bytes).map_err(|_| invalid("视频探测结果无效"))?;
    let stream = probe
        .streams
        .first()
        .ok_or_else(|| invalid("没有视频画面轨道"))?;
    if !stream
        .width
        .zip(stream.height)
        .is_some_and(|(w, h)| media::dimensions_allowed(w, h))
    {
        return Err(invalid("视频画面尺寸超过上限"));
    }
    stream
        .duration
        .as_deref()
        .and_then(|v| v.parse::<f64>().ok())
        .or_else(|| probe.format.as_ref()?.duration.as_deref()?.parse().ok())
        .filter(|duration| duration.is_finite() && *duration > 0.0 && *duration < u32::MAX as f64)
        .ok_or_else(|| invalid("视频时长无效"))
}

fn visual_interval(duration: f64, range: Option<(f64, f64)>) -> io::Result<(f64, f64)> {
    let (start, end) = range.unwrap_or((0.0, duration));
    if !start.is_finite()
        || !end.is_finite()
        || start < 0.0
        || end <= start
        || end - start > MAX_INTERVAL_SECONDS
        || end > duration + 0.001
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "画面区间须在视频内且不超过300秒",
        ));
    }
    Ok((start, end.min(duration)))
}

fn sample_times((start, end): (f64, f64)) -> Vec<f64> {
    let last = end - ((end - start) / 12.0).min(0.25);
    let mut times: Vec<_> = (0..FRAME_COUNT)
        .map(|index| start + (last - start) * index as f64 / (FRAME_COUNT - 1) as f64)
        .collect();
    times.dedup_by_key(|value| milliseconds(*value));
    times
}

fn milliseconds(seconds: f64) -> u64 {
    (seconds * 1000.0).round() as u64
}

fn contact_sheet(frames: Vec<Vec<u8>>, targets: Vec<u64>) -> io::Result<(Vec<u8>, Vec<u64>)> {
    let mut decoded = Vec::with_capacity(FRAME_COUNT);
    let mut retained = Vec::with_capacity(FRAME_COUNT);
    for (bytes, timestamp) in frames.into_iter().zip(targets) {
        if let Some(image) = media::decode_rgba(&bytes)
            .filter(|image| image.width() <= TILE && image.height() <= TILE)
        {
            decoded.push(image);
            retained.push(timestamp);
        }
    }
    if decoded.is_empty() {
        return Err(invalid("视频帧无法解码"));
    }
    let columns = 3;
    let rows = (decoded.len() as u32).div_ceil(columns);
    let mut canvas = RgbaImage::from_pixel(
        columns * TILE + (columns + 1) * GAP,
        rows * TILE + (rows + 1) * GAP,
        Rgba([255, 255, 255, 255]),
    );
    for (index, frame) in decoded.into_iter().enumerate() {
        let x = GAP + (index as u32 % columns) * (TILE + GAP) + (TILE - frame.width()) / 2;
        let y = GAP + (index as u32 / columns) * (TILE + GAP) + (TILE - frame.height()) / 2;
        image::imageops::overlay(&mut canvas, &frame, i64::from(x), i64::from(y));
    }
    let image = DynamicImage::ImageRgba8(canvas).into_rgb8();
    let mut encoded = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, 85)
        .encode(
            image.as_raw(),
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|_| invalid("视频拼图编码失败"))?;
    if encoded.len() > MAX_JPEG_BYTES {
        return Err(invalid("视频拼图超过容量上限"));
    }
    Ok((encoded, retained))
}

fn validate_container(path: &Path) -> io::Result<()> {
    let mut file = std::fs::File::open(path)?;
    let length = file.metadata()?.len();
    if !(24..=MAX_FILE_BYTES).contains(&length) {
        return Err(invalid("视频文件大小无效"));
    }
    let mut header = [0u8; 16];
    file.read_exact(&mut header)?;
    let first_size = u32::from_be_bytes(header[..4].try_into().unwrap()) as u64;
    if &header[4..8] != b"ftyp" || first_size < 16 || first_size > length {
        return Err(invalid("仅支持本地MP4视频容器"));
    }
    let mut budget = MAX_BOXES;
    let mut position = 0;
    let mut has_movie = false;
    let mut has_data = false;
    while position < length {
        let (kind, content, end) = read_box(&mut file, position, length, &mut budget)?;
        match &kind {
            b"moov" => {
                has_movie = true;
                validate_children(&mut file, content, end, 0, &mut budget)?;
            }
            b"mdat" => has_data = true,
            _ => {}
        }
        position = end;
    }
    if !has_movie || !has_data {
        return Err(invalid("MP4视频缺少完整媒体结构"));
    }
    Ok(())
}

fn read_box(
    file: &mut std::fs::File,
    position: u64,
    boundary: u64,
    budget: &mut usize,
) -> io::Result<([u8; 4], u64, u64)> {
    if *budget == 0 || boundary.saturating_sub(position) < 8 {
        return Err(invalid("MP4结构超过上限或损坏"));
    }
    *budget -= 1;
    file.seek(SeekFrom::Start(position))?;
    let mut header = [0u8; 8];
    file.read_exact(&mut header)?;
    let size = u32::from_be_bytes(header[..4].try_into().unwrap());
    let kind = header[4..].try_into().unwrap();
    let (size, header_length) = match size {
        0 => (boundary - position, 8),
        1 if boundary - position >= 16 => {
            file.read_exact(&mut header)?;
            (u64::from_be_bytes(header), 16)
        }
        size => (u64::from(size), 8),
    };
    if size < header_length || size > boundary - position {
        return Err(invalid("MP4结构长度无效"));
    }
    Ok((kind, position + header_length, position + size))
}

fn validate_children(
    file: &mut std::fs::File,
    mut position: u64,
    boundary: u64,
    depth: usize,
    budget: &mut usize,
) -> io::Result<()> {
    if depth > 8 {
        return Err(invalid("MP4结构层级超过上限"));
    }
    while position < boundary {
        let (kind, content, end) = read_box(file, position, boundary, budget)?;
        match &kind {
            b"trak" | b"mdia" | b"minf" | b"dinf" => {
                validate_children(file, content, end, depth + 1, budget)?;
            }
            b"dref" => validate_references(file, content, end, budget)?,
            b"cmov" => return Err(invalid("不支持压缩或引用型视频容器")),
            _ => {}
        }
        position = end;
    }
    Ok(())
}

fn validate_references(
    file: &mut std::fs::File,
    mut position: u64,
    boundary: u64,
    budget: &mut usize,
) -> io::Result<()> {
    if boundary.saturating_sub(position) < 8 {
        return Err(invalid("MP4数据引用损坏"));
    }
    file.seek(SeekFrom::Start(position))?;
    let mut header = [0u8; 8];
    file.read_exact(&mut header)?;
    let count = u32::from_be_bytes(header[4..].try_into().unwrap());
    position += 8;
    for _ in 0..count {
        let (kind, content, end) = read_box(file, position, boundary, budget)?;
        if &kind != b"url " || end - content != 4 {
            return Err(invalid("视频包含外部数据引用"));
        }
        file.seek(SeekFrom::Start(content))?;
        let mut flags = [0u8; 4];
        file.read_exact(&mut flags)?;
        if flags != [0, 0, 0, 1] {
            return Err(invalid("视频包含外部数据引用"));
        }
        position = end;
    }
    if position != boundary {
        return Err(invalid("MP4数据引用数量无效"));
    }
    Ok(())
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
#[path = "frames_tests.rs"]
mod tests;
