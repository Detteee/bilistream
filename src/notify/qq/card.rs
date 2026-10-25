//! In-process PNG renderer for the compact QQ group status card.
//!
//! Design note: `.trellis/tasks/10-26-qq-group-chat/research/status-card-image.md`.
//! No browser is available, so the card is painted with plain pixel operations:
//! filled rects, a distance-masked avatar circle, and anti-aliased glyphs
//! rasterized by `ab_glyph` from a discovered system CJK
//! font, then encoded to
//! RGBA PNG by `image`. The font is read once and cached in a [`OnceLock`]; when
//! none parses, [`render`] returns `None` and the caller sends the text list.

use ab_glyph::{point, Font, FontArc, FontVec, PxScale, ScaleFont};
use image::codecs::png::PngEncoder;
use image::imageops::FilterType;
use image::{ExtendedColorType, ImageEncoder, RgbaImage};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

/// One row of the card.
#[derive(Debug, Clone, Default)]
pub struct CardEntry {
    pub title: String,
    pub channel_name: String,
    /// `Some(n)` = 直播中 with n viewers; `None` = no viewer count.
    pub viewers: Option<i32>,
    /// Raw image bytes (JPEG/PNG) for the channel avatar; `None` or
    /// undecodable draws a solid circle.
    pub avatar: Option<Vec<u8>>,
    /// Raw image bytes (JPEG/PNG) for the 16:9 cover on the right; `None`
    /// leaves the text column full width.
    pub thumbnail: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Default)]
pub struct CardData {
    /// 直播中 section, in display order.
    pub live: Vec<CardEntry>,
    /// 预告 section, in display order.
    pub upcoming: Vec<CardEntry>,
}

/// PNG bytes, or `None` when no usable CJK font is installed (caller then
/// falls back to the text list). Never panics, never blocks on IO beyond
/// reading a font/avatar once.
pub fn render(data: &CardData) -> Option<Vec<u8>> {
    let font = font()?;
    let font = font.as_ref();
    let plans = plan_sections(data);
    let mut canvas = Canvas::new(CARD_WIDTH, card_height(&plans).max(MIN_HEIGHT), BACKGROUND);
    let x = PAD_X as f32;
    let mut y = PAD_TOP as f32;
    for (index, plan) in plans.iter().enumerate() {
        if index > 0 {
            y += SECTION_GAP as f32;
        }
        let header = format!("{} {}", plan.title, plan.total);
        draw_text(&mut canvas, font, &header, HEADER_STYLE, (x, y + 30.0));
        y += HEADER_HEIGHT as f32;
        for entry in plan.rows {
            draw_row(&mut canvas, font, entry, plan.live, y);
            y += ROW_HEIGHT as f32;
        }
        if plan.hidden > 0 {
            let tail = format!("另有 {} 个", plan.hidden);
            draw_text(&mut canvas, font, &tail, TAIL_STYLE, (x, y + 23.0));
            y += TAIL_HEIGHT as f32;
        }
    }
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(
            &canvas.pixels,
            canvas.width,
            canvas.height,
            ExtendedColorType::Rgba8,
        )
        .ok()?;
    Some(png)
}

/// Whether `render` can produce a card (a usable CJK font was found).
pub fn available() -> bool {
    font().is_some()
}

const CARD_WIDTH: u32 = 720;
const PAD_X: u32 = 28;
const PAD_TOP: u32 = 24;
const PAD_BOTTOM: u32 = 24;
const AVATAR_SIZE: u32 = 56;
const AVATAR_RADIUS: f32 = AVATAR_SIZE as f32 / 2.0;
const AVATAR_GAP: u32 = 18;
const THUMB_WIDTH: u32 = 96;
const THUMB_HEIGHT: u32 = 54;
const THUMB_GAP: u32 = 14;
const ROW_HEIGHT: u32 = 76;
const HEADER_HEIGHT: u32 = 42;
const TAIL_HEIGHT: u32 = 34;
const SECTION_GAP: u32 = 12;
const MIN_HEIGHT: u32 = 120;
const MAX_ROWS: usize = 8;
/// Left edge of the text column, and its width when the cover is present.
const TEXT_X: u32 = PAD_X + AVATAR_SIZE + AVATAR_GAP;
const TEXT_MAX_WIDTH: f32 = (CARD_WIDTH - PAD_X - TEXT_X) as f32;
const TEXT_WITH_COVER_WIDTH: f32 = (CARD_WIDTH - PAD_X - THUMB_WIDTH - THUMB_GAP - TEXT_X) as f32;

const ELLIPSIS: &str = "…";

type Rgba = [u8; 4];

const BACKGROUND: Rgba = [20, 22, 28, 255];
const HEADER_COLOR: Rgba = [232, 236, 244, 255];
const TITLE_COLOR: Rgba = [242, 244, 248, 255];
const META_COLOR: Rgba = [154, 163, 178, 255];
const TAIL_COLOR: Rgba = [122, 130, 145, 255];
const LIVE_COLOR: Rgba = [255, 107, 129, 255];
/// The status page paints 「预告」 with `--text-dim`, never the live accent.
const UPCOMING_COLOR: Rgba = [169, 177, 205, 255];
/// Fallback avatar colours, `0xRRGGBB`.
const AVATAR_PALETTE: [u32; 6] = [0x3a5c8c, 0x5c4a8c, 0x306e64, 0x845640, 0x784058, 0x485c48];

/// Scale and colour of one text run.
#[derive(Clone, Copy)]
struct TextStyle {
    scale: PxScale,
    color: Rgba,
}

const fn style(size: f32, color: Rgba) -> TextStyle {
    TextStyle {
        scale: PxScale { x: size, y: size },
        color,
    }
}

const TITLE_STYLE: TextStyle = style(25.0, TITLE_COLOR);
const HEADER_STYLE: TextStyle = style(22.0, HEADER_COLOR);
const META_STYLE: TextStyle = style(19.0, META_COLOR);
const TAIL_STYLE: TextStyle = style(19.0, TAIL_COLOR);
const LIVE_STYLE: TextStyle = style(19.0, LIVE_COLOR);
const UPCOMING_STYLE: TextStyle = style(19.0, UPCOMING_COLOR);

/// One non-empty section after the 8-row cap.
struct SectionPlan<'a> {
    title: &'static str,
    rows: &'a [CardEntry],
    total: usize,
    hidden: usize,
    live: bool,
}

fn plan_sections(data: &CardData) -> Vec<SectionPlan<'_>> {
    let mut plans = Vec::new();
    let sections: [(&'static str, &[CardEntry], bool); 2] = [
        ("直播中", data.live.as_slice(), true),
        ("预告", data.upcoming.as_slice(), false),
    ];
    for (title, rows, live) in sections {
        if rows.is_empty() {
            continue;
        }
        plans.push(SectionPlan {
            title,
            rows: &rows[..rows.len().min(MAX_ROWS)],
            total: rows.len(),
            hidden: rows.len().saturating_sub(MAX_ROWS),
            live,
        });
    }
    plans
}

fn card_height(plans: &[SectionPlan<'_>]) -> u32 {
    let rows: usize = plans.iter().map(|plan| plan.rows.len()).sum();
    let tails = plans.iter().filter(|plan| plan.hidden > 0).count();
    let gaps = plans.len().saturating_sub(1);
    PAD_TOP
        + PAD_BOTTOM
        + plans.len() as u32 * HEADER_HEIGHT
        + rows as u32 * ROW_HEIGHT
        + tails as u32 * TAIL_HEIGHT
        + gaps as u32 * SECTION_GAP
}

struct Canvas {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl Canvas {
    fn new(width: u32, height: u32, background: Rgba) -> Self {
        let mut canvas = Self {
            width,
            height,
            pixels: vec![0; width as usize * height as usize * 4],
        };
        canvas.fill_rect(0, 0, width, height, background);
        canvas
    }

    fn fill_rect(&mut self, x: u32, y: u32, width: u32, height: u32, color: Rgba) {
        for py in y..(y + height).min(self.height) {
            for px in x..(x + width).min(self.width) {
                self.write(px, py, color);
            }
        }
    }

    fn write(&mut self, x: u32, y: u32, color: Rgba) {
        let index = (y as usize * self.width as usize + x as usize) * 4;
        if let Some(pixel) = self.pixels.get_mut(index..index + 4) {
            pixel.copy_from_slice(&color);
        }
    }

    /// Alpha-blend one coverage-weighted pixel onto the opaque canvas.
    fn blend(&mut self, x: i32, y: i32, color: Rgba, coverage: f32) {
        if x < 0 || y < 0 {
            return;
        }
        let (x, y) = (x as u32, y as u32);
        if x >= self.width || y >= self.height {
            return;
        }
        let alpha = coverage.clamp(0.0, 1.0) * (f32::from(color[3]) / 255.0);
        if alpha <= 0.0 {
            return;
        }
        let index = (y as usize * self.width as usize + x as usize) * 4;
        let Some(pixel) = self.pixels.get_mut(index..index + 4) else {
            return;
        };
        for (dst, src) in pixel.iter_mut().zip(color.iter().take(3)) {
            let blended = (f32::from(*src) * alpha + f32::from(*dst) * (1.0 - alpha)).round();
            *dst = blended.clamp(0.0, 255.0) as u8;
        }
    }

    fn draw_disc(&mut self, cx: f32, cy: f32, radius: f32, sample: impl Fn(i32, i32) -> Rgba) {
        let left = (cx - radius).floor() as i32;
        let top = (cy - radius).floor() as i32;
        let span = (radius * 2.0).ceil() as i32 + 1;
        for dy in 0..span {
            for dx in 0..span {
                let (px, py) = (left + dx, top + dy);
                let off_x = px as f32 + 0.5 - cx;
                let off_y = py as f32 + 0.5 - cy;
                let distance = (off_x * off_x + off_y * off_y).sqrt();
                let coverage = (radius - distance + 0.5).clamp(0.0, 1.0);
                if coverage > 0.0 {
                    self.blend(px, py, sample(px, py), coverage);
                }
            }
        }
    }

    /// Blend an already-sized cover image at an integer position.
    fn draw_image(&mut self, x: u32, y: u32, image: &RgbaImage) {
        for (dx, dy, pixel) in image.enumerate_pixels() {
            let color = [pixel[0], pixel[1], pixel[2], pixel[3]];
            self.blend(x as i32 + dx as i32, y as i32 + dy as i32, color, 1.0);
        }
    }

    fn draw_avatar(&mut self, cx: f32, cy: f32, radius: f32, avatar: &RgbaImage) {
        let left = (cx - radius).floor();
        let top = (cy - radius).floor();
        let max_x = avatar.width().saturating_sub(1);
        let max_y = avatar.height().saturating_sub(1);
        self.draw_disc(cx, cy, radius, |px, py| {
            let sx = (px as f32 - left).clamp(0.0, max_x as f32) as u32;
            let sy = (py as f32 - top).clamp(0.0, max_y as f32) as u32;
            let pixel = avatar.get_pixel(sx, sy);
            [pixel[0], pixel[1], pixel[2], pixel[3]]
        });
    }
}

fn draw_row(canvas: &mut Canvas, font: &FontArc, entry: &CardEntry, live: bool, y: f32) {
    let center_x = PAD_X as f32 + AVATAR_RADIUS;
    let center_y = y + (ROW_HEIGHT - AVATAR_SIZE) as f32 / 2.0 + AVATAR_RADIUS;
    match entry.avatar.as_deref().and_then(decode_avatar) {
        Some(avatar) => canvas.draw_avatar(center_x, center_y, AVATAR_RADIUS, &avatar),
        None => canvas.draw_disc(center_x, center_y, AVATAR_RADIUS, |_, _| {
            avatar_fill(&entry.channel_name)
        }),
    }
    if let Some(cover) = entry.thumbnail.as_deref().and_then(decode_cover) {
        let cover_x = CARD_WIDTH - PAD_X - THUMB_WIDTH;
        let cover_y = y + (ROW_HEIGHT - THUMB_HEIGHT) as f32 / 2.0;
        canvas.draw_image(cover_x, cover_y.round() as u32, &cover);
    }
    let max_width = if entry.thumbnail.is_some() {
        TEXT_WITH_COVER_WIDTH
    } else {
        TEXT_MAX_WIDTH
    };
    let x = TEXT_X as f32;
    let title = clean(&entry.title);
    let title = truncate_to_width(&title, max_width, |text| {
        text_width(font, text, TITLE_STYLE.scale)
    });
    draw_text(canvas, font, &title, TITLE_STYLE, (x, y + 32.0));
    draw_meta(canvas, font, entry, live, max_width, (x, y + 58.0));
}

fn draw_meta(
    canvas: &mut Canvas,
    font: &FontArc,
    entry: &CardEntry,
    live: bool,
    text_max: f32,
    at: (f32, f32),
) {
    let viewer_text = match (live, entry.viewers) {
        (true, Some(count)) => format!(" · {count} 观看"),
        _ => String::new(),
    };
    let suffix = if live { " · 直播中" } else { " · 预告" };
    let scale = META_STYLE.scale;
    let reserved = text_width(font, suffix, scale) + text_width(font, &viewer_text, scale);
    let channel = clean(&entry.channel_name);
    let channel = truncate_to_width(&channel, text_max - reserved, |text| {
        text_width(font, text, scale)
    });
    let mut pen = at.0;
    if !channel.is_empty() {
        draw_text(canvas, font, &channel, META_STYLE, (pen, at.1));
        pen += text_width(font, &channel, scale);
    }
    let suffix = if channel.is_empty() {
        suffix.trim_start()
    } else {
        suffix
    };
    let status_style = if live { LIVE_STYLE } else { UPCOMING_STYLE };
    draw_text(canvas, font, suffix, status_style, (pen, at.1));
    pen += text_width(font, suffix, scale);
    draw_text(canvas, font, &viewer_text, META_STYLE, (pen, at.1));
}

/// Draw one run of `text` from `at` (left edge, baseline).
fn draw_text(canvas: &mut Canvas, font: &FontArc, text: &str, style: TextStyle, at: (f32, f32)) {
    let scaled = font.as_scaled(style.scale);
    let (mut pen, baseline) = at;
    for ch in text.chars() {
        let id = scaled.glyph_id(ch);
        let glyph = id.with_scale_and_position(style.scale, point(pen, baseline));
        if let Some(outlined) = scaled.outline_glyph(glyph) {
            // `draw` reports pixels relative to the glyph's own bounds.
            let origin = outlined.px_bounds().min;
            outlined.draw(|px, py, coverage| {
                let gx = origin.x as i32 + px as i32;
                let gy = origin.y as i32 + py as i32;
                canvas.blend(gx, gy, style.color, coverage);
            });
        }
        pen += scaled.h_advance(id);
    }
}

fn text_width(font: &FontArc, text: &str, scale: PxScale) -> f32 {
    let scaled = font.as_scaled(scale);
    text.chars()
        .map(|ch| scaled.h_advance(scaled.glyph_id(ch)))
        .sum()
}

/// Cut `text` to `max_px` measured width and mark the cut with `…`.
fn truncate_to_width(text: &str, max_px: f32, measure: impl Fn(&str) -> f32) -> String {
    if max_px <= 0.0 || text.is_empty() {
        return String::new();
    }
    if measure(text) <= max_px {
        return text.to_string();
    }
    let ellipsis_px = measure(ELLIPSIS);
    if ellipsis_px > max_px {
        return String::new();
    }
    let mut out = String::new();
    for ch in text.chars() {
        out.push(ch);
        if measure(&out) + ellipsis_px > max_px {
            out.pop();
            break;
        }
    }
    out.push_str(ELLIPSIS);
    out
}

/// Drop control characters so a title cannot break the single-line layout.
fn clean(text: &str) -> String {
    text.chars().filter(|ch| !ch.is_control()).collect()
}

fn avatar_fill(seed: &str) -> Rgba {
    let mut hash: u32 = 2_166_136_261;
    for byte in seed.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(16_777_619);
    }
    let rgb = AVATAR_PALETTE[hash as usize % AVATAR_PALETTE.len()];
    [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, 255]
}

fn decode_avatar(bytes: &[u8]) -> Option<RgbaImage> {
    if bytes.is_empty() {
        return None;
    }
    let decoded = image::load_from_memory(bytes).ok()?.to_rgba8();
    if decoded.width() == 0 || decoded.height() == 0 {
        return None;
    }
    Some(image::imageops::resize(
        &decoded,
        AVATAR_SIZE,
        AVATAR_SIZE,
        FilterType::Triangle,
    ))
}

/// Scale to fill the 16:9 slot, then crop the middle so covers are not
/// stretched.
fn decode_cover(bytes: &[u8]) -> Option<RgbaImage> {
    if bytes.is_empty() {
        return None;
    }
    let decoded = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (width, height) = (decoded.width(), decoded.height());
    if width == 0 || height == 0 {
        return None;
    }
    let scale = (THUMB_WIDTH as f32 / width as f32).max(THUMB_HEIGHT as f32 / height as f32);
    let scaled_width = ((width as f32 * scale).ceil() as u32).max(THUMB_WIDTH);
    let scaled_height = ((height as f32 * scale).ceil() as u32).max(THUMB_HEIGHT);
    let scaled =
        image::imageops::resize(&decoded, scaled_width, scaled_height, FilterType::Triangle);
    let left = (scaled_width - THUMB_WIDTH) / 2;
    let top = (scaled_height - THUMB_HEIGHT) / 2;
    Some(image::imageops::crop_imm(&scaled, left, top, THUMB_WIDTH, THUMB_HEIGHT).to_image())
}

static FONT: OnceLock<RwLock<FontCache>> = OnceLock::new();

/// The panel may install several fonts; every card picks one at random so a
/// mix of installed faces stays visibly in use.
#[derive(Default)]
struct FontCache {
    pool: Vec<Arc<FontArc>>,
    fallback: Option<Arc<FontArc>>,
}

static PICK: AtomicU64 = AtomicU64::new(0);

const MAX_FONT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_FONT_CANDIDATES: usize = 64;
const MAX_FONT_DEPTH: usize = 3;
const TTC_MAX_FACES: u32 = 8;
const FONT_EXTENSIONS: [&str; 4] = [".ttc", ".otc", ".ttf", ".otf"];
/// Every character a card can draw; a candidate font that cannot map all of
/// them would paint hollow boxes for that line, so it is skipped.
const FONT_PROBE: &str = "A1中观预ゆ·【】";

/// Preferred family substrings, best first (case-insensitive).
const FONT_FAMILIES: [&str; 11] = [
    "lxgwmarkergothic",
    "lxgw",
    "notosanscjk",
    "notosanssc",
    "sourcehansans",
    "wenquanyi",
    "droidsansfallback",
    "lxgwwenkai",
    "msyh",
    "simhei",
    "pingfang",
];

fn font() -> Option<Arc<FontArc>> {
    let cache = FONT.get_or_init(|| {
        RwLock::new(FontCache {
            pool: Vec::new(),
            fallback: discover_font().map(Arc::new),
        })
    });
    let cache = cache.read().ok()?;
    if cache.pool.is_empty() {
        return cache.fallback.clone();
    }
    let tick = PICK.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos() as u64)
        .unwrap_or(0);
    let index = ((nanos / 1000).wrapping_add(tick) as usize) % cache.pool.len();
    Some(cache.pool[index].clone())
}

/// Load the fonts the panel activated; an empty list falls back to the
/// system/env font.
pub(crate) fn set_font_pool(paths: Vec<PathBuf>) {
    let pool: Vec<Arc<FontArc>> = paths
        .iter()
        .filter_map(|path| match load_font(path) {
            Some(font) => {
                tracing::debug!("QQ 状态卡字体（面板启用）：{}", path.display());
                Some(Arc::new(font))
            }
            None => {
                tracing::warn!("面板启用的字体无法解析，已跳过：{}", path.display());
                None
            }
        })
        .collect();
    let mut cache = FONT
        .get_or_init(|| {
            RwLock::new(FontCache {
                pool: Vec::new(),
                fallback: discover_font().map(Arc::new),
            })
        })
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.pool = pool;
    if cache.pool.is_empty() {
        cache.fallback = discover_font().map(Arc::new);
        tracing::debug!("没有启用的面板字体，查询卡改用系统字体");
    }
}

/// Whether downloaded bytes are a font this card can draw every probe glyph
/// with. Used before an installed font replaces the system one.
pub(crate) fn validate_font_bytes(bytes: &[u8]) -> bool {
    FontVec::try_from_vec(bytes.to_vec())
        .ok()
        .is_some_and(|font| covers_probe(&font))
}

fn discover_font() -> Option<FontArc> {
    // An explicit file wins, so a server can use any font by path without
    // relying on the file name matching the family list.
    if let Some(path) = std::env::var_os("BILISTREAM_CARD_FONT") {
        let path = PathBuf::from(path);
        match load_font(&path) {
            Some(font) => {
                tracing::debug!("QQ 状态卡字体（BILISTREAM_CARD_FONT）：{}", path.display());
                return Some(font);
            }
            None => tracing::warn!(
                "BILISTREAM_CARD_FONT 指向的字体不可用，改按系统字体查找：{}",
                path.display()
            ),
        }
    }
    let mut candidates: Vec<(usize, usize, PathBuf)> = Vec::new();
    for dir in font_dirs() {
        collect_candidates(&dir, 0, &mut candidates);
        if candidates.len() >= MAX_FONT_CANDIDATES {
            break;
        }
    }
    // Family first, then regular weight before bold/light, then path for
    // deterministic choice between multiple files of the same family.
    candidates.sort();
    for (_, _, path) in candidates {
        if let Some(font) = load_font(&path) {
            tracing::debug!("QQ 状态卡字体：{}", path.display());
            return Some(font);
        }
    }
    tracing::warn!("QQ 状态卡没有可用中文字体，改发文字列表");
    None
}

fn font_dirs() -> Vec<PathBuf> {
    // Unix and Windows candidates are listed together: the wrong ones simply
    // fail to read. macOS/Linux extra dirs are appended from `$HOME`.
    let mut dirs: Vec<PathBuf> = [
        "/usr/share/fonts",
        "/usr/local/share/fonts",
        "/System/Library/Fonts",
        "/Library/Fonts",
        r"C:\Windows\Fonts",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        dirs.push(home.join(".local/share/fonts"));
        dirs.push(home.join(".fonts"));
        dirs.push(home.join("Library/Fonts"));
    }
    dirs
}

fn collect_candidates(dir: &Path, depth: usize, out: &mut Vec<(usize, usize, PathBuf)>) {
    if depth > MAX_FONT_DEPTH || out.len() >= MAX_FONT_CANDIDATES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_FONT_CANDIDATES {
            return;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if file_type.is_dir() {
            collect_candidates(&path, depth + 1, out);
        } else if file_type.is_file() {
            if let Some(candidate) = font_rank(&path) {
                out.push(candidate);
            }
        }
    }
}

fn font_rank(path: &Path) -> Option<(usize, usize, PathBuf)> {
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    if !FONT_EXTENSIONS.iter().any(|ext| name.ends_with(ext)) {
        return None;
    }
    let family = FONT_FAMILIES
        .iter()
        .position(|family| name.contains(family))?;
    let weight = if name.contains("bold") || name.contains("black") || name.contains("heavy") {
        2
    } else if name.contains("light") || name.contains("thin") {
        1
    } else {
        0
    };
    Some((family, weight, path.to_path_buf()))
}

fn covers_probe(font: &FontVec) -> bool {
    FONT_PROBE
        .chars()
        .all(|ch| font.glyph_id(ch) != ab_glyph::GlyphId(0))
}

fn load_font(path: &Path) -> Option<FontArc> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_FONT_BYTES {
        return None;
    }
    let collection = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ttc") || ext.eq_ignore_ascii_case("otc"));
    let faces = if collection { TTC_MAX_FACES } else { 1 };
    let data = std::fs::read(path).ok()?;
    for index in 0..faces {
        // The collection parser consumes the buffer, so hand it a fresh copy.
        let Ok(font) = FontVec::try_from_vec_and_index(data.clone(), index) else {
            continue;
        };
        if covers_probe(&font) {
            return Some(FontArc::new(font));
        }
        tracing::debug!(
            "QQ 状态卡字体缺少常用字形，已跳过：{} face={}",
            path.display(),
            index
        );
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(title: &str, channel: &str, viewers: Option<i32>) -> CardEntry {
        CardEntry {
            title: title.to_string(),
            channel_name: channel.to_string(),
            viewers,
            avatar: None,
            thumbnail: None,
        }
    }

    fn rows(count: usize, live: bool) -> Vec<CardEntry> {
        (0..count)
            .map(|i| entry(&format!("条目 {i}"), "频道", live.then_some(i as i32)))
            .collect()
    }

    #[test]
    fn overflow_rows_become_tail_counts() {
        let data = CardData {
            live: rows(9, true),
            upcoming: rows(10, false),
        };
        let plans = plan_sections(&data);
        assert_eq!(plans.len(), 2);
        assert_eq!(plans[0].title, "直播中");
        assert_eq!(plans[0].rows.len(), MAX_ROWS);
        assert_eq!(plans[0].total, 9);
        assert_eq!(plans[0].hidden, 1);
        assert_eq!(plans[1].title, "预告");
        assert_eq!(plans[1].rows.len(), MAX_ROWS);
        assert_eq!(plans[1].total, 10);
        assert_eq!(plans[1].hidden, 2);
    }

    #[test]
    fn truncation_fits_and_marks_omission() {
        // 10 px per character, measured additively.
        let measure = |text: &str| text.chars().count() as f32 * 10.0;
        assert_eq!(truncate_to_width("abc", 100.0, measure), "abc");
        assert_eq!(truncate_to_width("", 100.0, measure), "");
        assert_eq!(truncate_to_width("abc", 0.0, measure), "");

        let cut = truncate_to_width("abcdefghij", 55.0, measure);
        assert!(cut.ends_with(ELLIPSIS));
        assert!(measure(&cut) <= 55.0);
        assert_eq!(cut.chars().count(), 5);

        // A width that cannot hold the ellipsis yields nothing.
        assert_eq!(truncate_to_width("abcdefghij", 5.0, measure), "");
    }

    #[test]
    fn render_emits_a_720_pixel_png() {
        if !available() {
            return;
        }
        let data = CardData {
            live: vec![entry("测试直播标题", "测试频道", Some(1234))],
            upcoming: vec![entry("即将开始", "预告频道", None)],
        };
        let png = render(&data).expect("a CJK font is available");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        let image = image::load_from_memory(&png).expect("rendered PNG decodes");
        assert_eq!(image.width(), CARD_WIDTH);
        assert!(image.height() > MIN_HEIGHT);
    }

    #[test]
    fn live_and_upcoming_use_different_status_colours() {
        assert_ne!(LIVE_STYLE.color, UPCOMING_STYLE.color);
        assert_eq!(UPCOMING_STYLE.color, UPCOMING_COLOR);
    }

    #[test]
    fn a_cover_narrows_the_text_column_and_fills_the_slot() {
        const { assert!(TEXT_WITH_COVER_WIDTH < TEXT_MAX_WIDTH) };
        let pixels = image::RgbaImage::from_pixel(64, 32, image::Rgba([200, 50, 50, 255]));
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(pixels)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .expect("encode test cover");
        let cover = decode_cover(&bytes).expect("cover decodes");
        assert_eq!((cover.width(), cover.height()), (THUMB_WIDTH, THUMB_HEIGHT));
    }

    #[test]
    fn a_row_with_a_cover_still_renders() {
        if !available() {
            return;
        }
        let pixels = image::RgbaImage::from_pixel(64, 32, image::Rgba([200, 50, 50, 255]));
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(pixels)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .expect("encode test cover");
        let mut row = entry("测试直播标题", "测试频道", Some(1234));
        row.thumbnail = Some(bytes);
        let data = CardData {
            live: vec![row],
            upcoming: vec![],
        };
        let png = render(&data).expect("a CJK font is available");
        let image = image::load_from_memory(&png).expect("rendered PNG decodes");
        assert_eq!(image.width(), CARD_WIDTH);
    }

    #[test]
    fn the_selected_font_covers_the_probe_set() {
        let Some(font) = font() else {
            return;
        };
        for ch in FONT_PROBE.chars() {
            assert_ne!(font.glyph_id(ch), ab_glyph::GlyphId(0), "缺少字形 {ch:?}");
        }
    }

    #[test]
    fn empty_card_does_not_panic() {
        let _ = render(&CardData::default());
    }
}
