//! In-process PNG renderer for the compact QQ group status card.
//!
//! Design note: `.trellis/tasks/10-26-qq-group-chat/research/status-card-image.md`.
//! No browser is available, so the card is painted with plain pixel operations:
//! filled rects, a distance-masked avatar circle, and anti-aliased glyphs
//! rasterized by `ab_glyph` from a discovered system CJK
//! font, then encoded to
//! RGBA PNG by `image`. The font is read once and cached in a [`OnceLock`]; when
//! none parses, [`render`] returns `None` and the caller sends the text list.

use ab_glyph::{point, Font, FontArc, FontVec, GlyphId, PxScale, ScaleFont};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::imageops::FilterType;
use image::{ExtendedColorType, ImageEncoder, RgbaImage};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use crate::notify::media;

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
    /// The owner is pushing this live row (直播与预告 `is-on-air`).
    pub on_air: bool,
    /// Live elapsed `H:MM:SS` / `M:SS` from `start_actual`.
    pub elapsed: Option<String>,
    /// Upcoming copy from 直播与预告 `formatScheduledStart`.
    pub scheduled: Option<String>,
    /// YouTube Premiere: live word `Premiere`, upcoming verb `首映`.
    pub is_premiere: bool,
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
    canvas_dimensions(data.live.len(), data.upcoming.len())?;
    render_with_faces(data, faces()?)
}

/// Draw `data` with an explicit installed face. Does **not** change the active
/// production pool ([`set_font_pool`]); used for 「我的字体」 preview.
pub fn render_with_font(path: &Path, data: &CardData) -> Option<Vec<u8>> {
    let _permit = media::try_acquire()?;
    canvas_dimensions(data.live.len(), data.upcoming.len())?;
    let primary = Arc::new(load_font(path)?);
    let emoji = emoji_font();
    render_with_faces(data, Faces { primary, emoji })
}

fn render_with_faces(data: &CardData, faces: Faces) -> Option<Vec<u8>> {
    let (width, height) = canvas_dimensions(data.live.len(), data.upcoming.len())?;
    let plans = plan_sections(data);
    let columns = columns_for(data.live.len() + data.upcoming.len());
    let mut canvas = Canvas::new(width, height, BACKGROUND);
    let mut y = PAD_TOP as f32;
    for (index, plan) in plans.iter().enumerate() {
        if index > 0 {
            y += SECTION_GAP as f32;
        }
        let header = format!("{} {}", plan.title, plan.rows.len());
        draw_text(
            &mut canvas,
            &faces,
            &header,
            HEADER_STYLE,
            (PAD_X as f32, y + 30.0),
        );
        y += HEADER_HEIGHT as f32;
        for (slot, entry) in plan.rows.iter().enumerate() {
            let column = if columns == 1 { 0 } else { slot % columns };
            let line = if columns == 1 { slot } else { slot / columns };
            draw_row(
                &mut canvas,
                &faces,
                entry,
                plan.live,
                CellGeom::two_col(column),
                y + line as f32 * ROW_HEIGHT as f32,
            );
        }
        y += section_row_lines(plan.rows.len(), columns) as f32 * ROW_HEIGHT as f32;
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

/// Whether `render` can probably produce a card (a usable CJK font is
/// configured). Deliberately does not read the face — only paths are checked.
pub fn available() -> bool {
    configured()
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
/// Live-notice media is 16:9. YouTube `sddefault.jpg` is 640×480 with
/// letterbox bars; uploading that file as-is is what puts 黑边 on the QQ
/// thumbnail. Query cards already fill-crop to [`THUMB_WIDTH`]×[`THUMB_HEIGHT`].
pub(crate) const LIVE_COVER_WIDTH: u32 = 640;
pub(crate) const LIVE_COVER_HEIGHT: u32 = 360;
const LIVE_COVER_JPEG_QUALITY: u8 = 85;
const THUMB_GAP: u32 = 14;
const ROW_HEIGHT: u32 = 76;
const HEADER_HEIGHT: u32 = 42;
const SECTION_GAP: u32 = 12;
const MIN_HEIGHT: u32 = 120;
/// Total live+upcoming rows that switch the card to two columns.
const TWO_COL_MIN: usize = 10;
/// Final RGBA pixels, checked before fetching row media or loading fonts.
const MAX_CANVAS_BYTES: u64 = 32 * 1024 * 1024;

const ELLIPSIS: &str = "…";

type Rgba = [u8; 4];

const BACKGROUND: Rgba = [20, 22, 28, 255];
const HEADER_COLOR: Rgba = [232, 236, 244, 255];
const TITLE_COLOR: Rgba = [242, 244, 248, 255];
const META_COLOR: Rgba = [154, 163, 178, 255];
const LIVE_COLOR: Rgba = [255, 107, 129, 255];
/// The status page paints 「预告」 with `--text-dim`, never the live accent.
const UPCOMING_COLOR: Rgba = [169, 177, 205, 255];
/// Wash behind the 正在转播 row (`is-on-air` mix of live over the card).
const ON_AIR_FILL: Rgba = [52, 30, 36, 255];
const ON_AIR_INSET_X: u32 = 12;
const ON_AIR_INSET_Y: u32 = 2;
const ON_AIR_BORDER: u32 = 2;
/// Same `--r-md` the 直播与预告 cards use.
const ON_AIR_RADIUS: u32 = 12;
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
const LIVE_STYLE: TextStyle = style(19.0, LIVE_COLOR);
const UPCOMING_STYLE: TextStyle = style(19.0, UPCOMING_COLOR);

/// One non-empty section. Every live and upcoming row is painted.
struct SectionPlan<'a> {
    title: &'static str,
    rows: &'a [CardEntry],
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
        plans.push(SectionPlan { title, rows, live });
    }
    plans
}

fn columns_for(row_count: usize) -> usize {
    if row_count >= TWO_COL_MIN {
        2
    } else {
        1
    }
}

fn canvas_width(columns: usize) -> u32 {
    CARD_WIDTH * columns.max(1) as u32
}

fn section_row_lines(rows: usize, columns: usize) -> u32 {
    rows.div_ceil(columns.max(1)) as u32
}

#[cfg(test)]
fn card_height(plans: &[SectionPlan<'_>], columns: usize) -> u32 {
    let lines: u32 = plans
        .iter()
        .map(|plan| section_row_lines(plan.rows.len(), columns))
        .sum();
    let gaps = plans.len().saturating_sub(1);
    PAD_TOP
        + PAD_BOTTOM
        + plans.len() as u32 * HEADER_HEIGHT
        + lines * ROW_HEIGHT
        + gaps as u32 * SECTION_GAP
}

pub(crate) fn canvas_dimensions(live: usize, upcoming: usize) -> Option<(u32, u32)> {
    let total = live.checked_add(upcoming)?;
    let columns = columns_for(total);
    let sections = usize::from(live > 0) + usize::from(upcoming > 0);
    let lines = live
        .div_ceil(columns)
        .checked_add(upcoming.div_ceil(columns))?;
    let height = u64::from(PAD_TOP + PAD_BOTTOM)
        .checked_add(sections as u64 * u64::from(HEADER_HEIGHT))?
        .checked_add(
            u64::try_from(lines)
                .ok()?
                .checked_mul(u64::from(ROW_HEIGHT))?,
        )?
        .checked_add(sections.saturating_sub(1) as u64 * u64::from(SECTION_GAP))?
        .max(u64::from(MIN_HEIGHT));
    let width = canvas_width(columns);
    (u64::from(width).checked_mul(height)?.checked_mul(4)? <= MAX_CANVAS_BYTES)
        .then_some((width, height as u32))
}

#[derive(Clone, Copy)]
struct CellGeom {
    x: u32,
    width: u32,
    frame_x: u32,
    frame_width: u32,
}

impl CellGeom {
    fn one_col() -> Self {
        Self {
            x: PAD_X,
            width: CARD_WIDTH - PAD_X * 2,
            frame_x: ON_AIR_INSET_X,
            frame_width: CARD_WIDTH - ON_AIR_INSET_X * 2,
        }
    }

    fn two_col(column: usize) -> Self {
        Self::one_col().shifted(column as u32 * CARD_WIDTH)
    }

    fn shifted(self, dx: u32) -> Self {
        Self {
            x: self.x + dx,
            width: self.width,
            frame_x: self.frame_x + dx,
            frame_width: self.frame_width,
        }
    }

    fn avatar_cx(&self) -> f32 {
        self.x as f32 + AVATAR_RADIUS
    }

    fn text_x(&self) -> f32 {
        (self.x + AVATAR_SIZE + AVATAR_GAP) as f32
    }

    fn cover_x(&self) -> u32 {
        self.x + self.width - THUMB_WIDTH
    }

    fn text_max(&self, has_cover: bool) -> f32 {
        let right = if has_cover {
            self.x + self.width - THUMB_WIDTH - THUMB_GAP
        } else {
            self.x + self.width
        };
        right.saturating_sub(self.x + AVATAR_SIZE + AVATAR_GAP) as f32
    }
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

    fn fill_rounded_rect(
        &mut self,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        radius: u32,
        color: Rgba,
    ) {
        if width == 0 || height == 0 {
            return;
        }
        let radius = radius.min(width / 2).min(height / 2) as f32;
        let left = x as f32;
        let top = y as f32;
        let cx = left + width as f32 * 0.5;
        let cy = top + height as f32 * 0.5;
        let half_w = width as f32 * 0.5;
        let half_h = height as f32 * 0.5;
        let y0 = y.min(self.height);
        let y1 = y.saturating_add(height).min(self.height);
        let x0 = x.min(self.width);
        let x1 = x.saturating_add(width).min(self.width);
        for py in y0..y1 {
            for px in x0..x1 {
                let coverage = rounded_rect_coverage(
                    px as f32 + 0.5,
                    py as f32 + 0.5,
                    cx,
                    cy,
                    half_w,
                    half_h,
                    radius,
                );
                if coverage >= 1.0 {
                    self.write(px, py, color);
                } else if coverage > 0.0 {
                    self.blend(px as i32, py as i32, color, coverage);
                }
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

fn draw_row(
    canvas: &mut Canvas,
    faces: &Faces,
    entry: &CardEntry,
    live: bool,
    geom: CellGeom,
    y: f32,
) {
    if live && entry.on_air {
        draw_on_air_frame(canvas, geom, y);
    }
    let center_x = geom.avatar_cx();
    let center_y = y + (ROW_HEIGHT - AVATAR_SIZE) as f32 / 2.0 + AVATAR_RADIUS;
    match entry.avatar.as_deref().and_then(decode_avatar) {
        Some(avatar) => canvas.draw_avatar(center_x, center_y, AVATAR_RADIUS, &avatar),
        None => canvas.draw_disc(center_x, center_y, AVATAR_RADIUS, |_, _| {
            avatar_fill(&entry.channel_name)
        }),
    }
    let cover = entry.thumbnail.as_deref().and_then(decode_cover);
    if let Some(cover) = cover {
        let cover_x = geom.cover_x();
        let cover_y = (y + (ROW_HEIGHT - THUMB_HEIGHT) as f32 / 2.0).round() as u32;
        canvas.draw_image(cover_x, cover_y, &cover);
    }
    let max_width = geom.text_max(entry.thumbnail.is_some());
    let x = geom.text_x();
    let title = clean(&entry.title);
    let title = truncate_to_width(&title, max_width, |text| {
        text_width(faces, text, TITLE_STYLE.scale)
    });
    draw_text(canvas, faces, &title, TITLE_STYLE, (x, y + 32.0));
    draw_meta(canvas, faces, entry, live, max_width, (x, y + 58.0));
}

fn draw_on_air_frame(canvas: &mut Canvas, geom: CellGeom, y: f32) {
    let x = geom.frame_x;
    let top = y.round() as u32 + ON_AIR_INSET_Y;
    let width = geom.frame_width;
    let height = ROW_HEIGHT.saturating_sub(ON_AIR_INSET_Y * 2);
    canvas.fill_rounded_rect(x, top, width, height, ON_AIR_RADIUS, LIVE_COLOR);
    canvas.fill_rounded_rect(
        x + ON_AIR_BORDER,
        top + ON_AIR_BORDER,
        width.saturating_sub(ON_AIR_BORDER * 2),
        height.saturating_sub(ON_AIR_BORDER * 2),
        ON_AIR_RADIUS.saturating_sub(ON_AIR_BORDER),
        ON_AIR_FILL,
    );
}

fn rounded_rect_coverage(
    px: f32,
    py: f32,
    cx: f32,
    cy: f32,
    half_w: f32,
    half_h: f32,
    radius: f32,
) -> f32 {
    let qx = (px - cx).abs() - (half_w - radius);
    let qy = (py - cy).abs() - (half_h - radius);
    let sdf = qx.max(0.0).hypot(qy.max(0.0)) + qx.min(0.0).max(qy.min(0.0)) - radius;
    (0.5 - sdf).clamp(0.0, 1.0)
}

fn draw_meta(
    canvas: &mut Canvas,
    faces: &Faces,
    entry: &CardEntry,
    live: bool,
    text_max: f32,
    at: (f32, f32),
) {
    let viewer_text = match (live, entry.viewers) {
        (true, Some(count)) => format!(" · {count} 观看"),
        _ => String::new(),
    };
    let status = status_word(
        live,
        entry.on_air,
        entry.is_premiere,
        entry.scheduled.as_deref(),
    );
    let elapsed_text = match (live, entry.elapsed.as_deref()) {
        (true, Some(elapsed)) => format!(" · {elapsed}"),
        _ => String::new(),
    };
    let scale = META_STYLE.scale;
    let dot = " · ";
    let reserved = text_width(faces, dot, scale)
        + text_width(faces, &status, scale)
        + text_width(faces, &viewer_text, scale)
        + text_width(faces, &elapsed_text, scale);
    let channel = clean(&entry.channel_name);
    let channel = truncate_to_width(&channel, text_max - reserved, |text| {
        text_width(faces, text, scale)
    });
    let mut pen = at.0;
    if !channel.is_empty() {
        draw_text(canvas, faces, &channel, META_STYLE, (pen, at.1));
        pen += text_width(faces, &channel, scale);
        draw_text(canvas, faces, dot, META_STYLE, (pen, at.1));
        pen += text_width(faces, dot, scale);
    }
    let status_style = if live { LIVE_STYLE } else { UPCOMING_STYLE };
    draw_text(canvas, faces, &status, status_style, (pen, at.1));
    pen += text_width(faces, &status, scale);
    draw_text(canvas, faces, &viewer_text, META_STYLE, (pen, at.1));
    pen += text_width(faces, &viewer_text, scale);
    draw_text(canvas, faces, &elapsed_text, META_STYLE, (pen, at.1));
}

fn status_word(live: bool, on_air: bool, premiere: bool, scheduled: Option<&str>) -> String {
    if !live {
        scheduled
            .filter(|text| !text.is_empty())
            .unwrap_or("预告")
            .to_string()
    } else if on_air {
        "正在转播".into()
    } else if premiere {
        "Premiere".into()
    } else {
        "直播中".into()
    }
}

/// Same clock 直播与预告 paints (`formatDuration` in `webui/src/js/format.js`).
pub(crate) fn format_elapsed(secs: u64) -> String {
    let hours = secs / 3600;
    let minutes = (secs % 3600) / 60;
    let seconds = secs % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

pub(crate) fn elapsed_since(
    start_actual: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<String> {
    let start = chrono::DateTime::parse_from_rfc3339(start_actual).ok()?;
    let secs = (now - start.with_timezone(&chrono::Utc)).num_seconds();
    Some(format_elapsed(secs.max(0) as u64))
}

/// Same upcoming line 直播与预告 paints (`formatScheduledStart`).
/// Clock and calendar day are UTC+8, matching the rest of QQ notify copy.
pub(crate) fn format_scheduled_start(
    start_scheduled: &str,
    now: chrono::DateTime<chrono::Utc>,
    premiere: bool,
) -> Option<String> {
    use chrono::Datelike;
    let start = chrono::DateTime::parse_from_rfc3339(start_scheduled)
        .ok()?
        .with_timezone(&chrono::Utc);
    let offset = chrono::FixedOffset::east_opt(8 * 3600).expect("UTC+8 offset");
    let local = start.with_timezone(&offset);
    let clock = local.format("%H:%M").to_string();
    let verb = if premiere { "首映" } else { "开播" };
    let diff_ms = (start - now).num_milliseconds();
    if diff_ms <= 0 {
        return Some(format!("即将{verb} ({clock})"));
    }
    if diff_ms < 60 * 60_000 {
        let minutes = ((diff_ms + 59_999) / 60_000).max(1);
        return Some(format!("将在 {minutes} 分钟内{verb} ({clock})"));
    }
    if diff_ms < 24 * 3_600_000 {
        let hours = (diff_ms + 3_599_999) / 3_600_000;
        return Some(format!("将在 {hours} 小时内{verb} ({clock})"));
    }
    Some(format!(
        "将在 {}/{}/{}{verb} ({clock})",
        local.year(),
        local.month(),
        local.day()
    ))
}

/// Draw one run of `text` from `at` (left edge, baseline).
fn draw_text(canvas: &mut Canvas, faces: &Faces, text: &str, style: TextStyle, at: (f32, f32)) {
    let (mut pen, baseline) = at;
    for ch in text.chars() {
        let Some((font, id)) = resolve_glyph(faces, ch) else {
            continue;
        };
        let scaled = font.as_scaled(style.scale);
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

fn text_width(faces: &Faces, text: &str, scale: PxScale) -> f32 {
    text.chars()
        .filter_map(|ch| resolve_glyph(faces, ch))
        .map(|(font, id)| font.as_scaled(scale).h_advance(id))
        .sum()
}

/// CJK first, then the outline emoji face. Glyph 0 is `.notdef` (the boxed
/// "?" CJK fonts paint for missing emoji). Variation selectors and ZWJ are
/// dropped so they cannot occupy width or paint empty marks.
fn resolve_glyph(faces: &Faces, ch: char) -> Option<(&FontArc, GlyphId)> {
    if format_mark(ch) {
        return None;
    }
    let primary = faces.primary.as_ref();
    if let Some(id) = mapped_glyph(primary, ch) {
        return Some((primary, id));
    }
    let emoji = faces.emoji.as_deref()?;
    mapped_glyph(emoji, ch).map(|id| (emoji, id))
}

fn mapped_glyph(font: &impl Font, ch: char) -> Option<GlyphId> {
    let id = font.glyph_id(ch);
    (id != GlyphId(0)).then_some(id)
}

fn format_mark(ch: char) -> bool {
    matches!(
        ch,
        '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FE0E}' | '\u{FE0F}'
    ) || (0xE0100..=0xE01EF).contains(&(ch as u32))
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
    let decoded = media::decode_rgba(bytes)?;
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

/// Scale to fill `target_width`×`target_height`, then crop the middle so
/// covers are not stretched and letterbox bars are not kept.
fn fill_crop(bytes: &[u8], target_width: u32, target_height: u32) -> Option<RgbaImage> {
    if bytes.is_empty() || target_width == 0 || target_height == 0 {
        return None;
    }
    let decoded = media::decode_rgba(bytes)?;
    let (width, height) = (decoded.width(), decoded.height());
    if width == 0 || height == 0 {
        return None;
    }
    // Crop in source coordinates before resizing. Scaling a 128×1 source to
    // fill 640×360 first would allocate 46,080×360 pixels that are then discarded.
    let (crop_width, crop_height) = if u64::from(width) * u64::from(target_height)
        > u64::from(height) * u64::from(target_width)
    {
        (
            ((u64::from(height) * u64::from(target_width)) / u64::from(target_height)).max(1)
                as u32,
            height,
        )
    } else {
        (
            width,
            ((u64::from(width) * u64::from(target_height)) / u64::from(target_width)).max(1) as u32,
        )
    };
    let cropped = image::imageops::crop_imm(
        &decoded,
        (width - crop_width) / 2,
        (height - crop_height) / 2,
        crop_width,
        crop_height,
    );
    Some(image::imageops::resize(
        &*cropped,
        target_width,
        target_height,
        FilterType::Triangle,
    ))
}

/// Scale to fill the 16:9 slot, then crop the middle so covers are not
/// stretched.
fn decode_cover(bytes: &[u8]) -> Option<RgbaImage> {
    fill_crop(bytes, THUMB_WIDTH, THUMB_HEIGHT)
}

/// JPEG for a C2C/group 开播 media image: 640×360, fill-cropped so a YouTube
/// `sddefault` letterbox does not ship as 黑边.
pub(crate) fn live_cover_jpeg(bytes: &[u8]) -> Option<Vec<u8>> {
    let rgba = fill_crop(bytes, LIVE_COVER_WIDTH, LIVE_COVER_HEIGHT)?;
    let rgb = image::DynamicImage::ImageRgba8(rgba).into_rgb8();
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, LIVE_COVER_JPEG_QUALITY)
        .encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            ExtendedColorType::Rgb8,
        )
        .ok()?;
    Some(out)
}

/// A busy/invalid/over-budget cover uses the caller's existing text fallback.
/// The worker retains its permit even if the send deadline cancels its waiter.
pub(crate) async fn prepare_live_cover(bytes: Vec<u8>) -> Option<Vec<u8>> {
    media::run(move || live_cover_jpeg(&bytes)).await.flatten()
}

/// Retain only final-size row media while the rest of the card is fetched.
/// Called within the one shared CPU slot, never while awaiting the network.
pub(crate) fn prepare_entry_images(mut entry: CardEntry) -> CardEntry {
    fn encode(image: RgbaImage) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        PngEncoder::new(&mut bytes)
            .write_image(
                image.as_raw(),
                image.width(),
                image.height(),
                ExtendedColorType::Rgba8,
            )
            .ok()?;
        Some(bytes)
    }
    entry.avatar = entry
        .avatar
        .take()
        .and_then(|bytes| decode_avatar(&bytes))
        .and_then(encode);
    entry.thumbnail = entry
        .thumbnail
        .take()
        .and_then(|bytes| decode_cover(&bytes))
        .and_then(encode);
    entry
}

static FONT: OnceLock<RwLock<FontCache>> = OnceLock::new();

/// The panel may install several fonts; every card picks one at random so a
/// mix of installed faces stays visibly in use. Emoji is a separate fallback
/// face, never a member of that random pool.
/// Where the faces live, not the faces themselves. A card reads the one face it
/// picked, uses it, and lets it go, so asking "is a font available?" costs no
/// memory and a node that never draws a card keeps none. Holding all activated
/// faces was 80 MB on a five-font install.
#[derive(Default)]
struct FontCache {
    /// Paths the panel activated, in order. Every card picks one at random so a
    /// mix of installed faces stays visibly in use.
    pool: Vec<PathBuf>,
    /// System faces in preference order; used when no panel font is activated.
    fallback: Vec<PathBuf>,
    /// Whether that list was built; a probed-but-empty list means "no face".
    fallback_probed: bool,
    /// Emoji is a separate fallback face, never a member of the random pool.
    emoji: Option<PathBuf>,
    emoji_probed: bool,
}

struct Faces {
    primary: Arc<FontArc>,
    emoji: Option<Arc<FontArc>>,
}

static PICK: AtomicU64 = AtomicU64::new(0);

const MAX_FONT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_FONT_CANDIDATES: usize = 64;
const MAX_FONT_DEPTH: usize = 3;
const TTC_MAX_FACES: u32 = 8;
const FONT_EXTENSIONS: [&str; 4] = [".ttc", ".otc", ".ttf", ".otf"];
/// Every character a card can draw; a candidate font that cannot map all of
/// them would paint hollow boxes for that line, so it is skipped.
const FONT_PROBE: &str = "A1中观预ゆ·【】转播:";
/// Title-symbol probe. Requires outlines so COLR/CBDT color emoji fonts fail.
const EMOJI_PROBE: &str = "✨😀💕";
const EMOJI_FAMILIES: [&str; 2] = ["openmoji", "notoemoji"];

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

fn empty_cache() -> FontCache {
    // Nothing is scanned here: walking the font directories costs more RSS than
    // the panel's availability badge is worth on a node that never draws a card.
    FontCache::default()
}

fn font_cache() -> &'static RwLock<FontCache> {
    FONT.get_or_init(|| RwLock::new(empty_cache()))
}

fn faces() -> Option<Faces> {
    Some(Faces {
        primary: font()?,
        emoji: emoji_font(),
    })
}

/// Whether a card can probably be drawn. Answered from paths alone: the panel
/// polls this on every refresh, and reading the font here used to cost a CJK
/// face's worth of RAM on nodes that never render one.
fn configured() -> bool {
    let Ok(cache) = font_cache().read() else {
        return false;
    };
    if !cache.pool.is_empty() || !cache.fallback.is_empty() {
        return true;
    }
    !cache.fallback_probed && system_dirs_present()
}

fn system_dirs_present() -> bool {
    font_dirs().iter().any(|dir| dir.is_dir())
}

fn pick_index(len: usize) -> usize {
    let tick = PICK.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos() as u64)
        .unwrap_or(0);
    ((nanos / 1000).wrapping_add(tick) as usize) % len
}

fn font() -> Option<Arc<FontArc>> {
    let len = font_cache().read().ok()?.pool.len();
    if len == 0 {
        return fallback_face();
    }
    let path = font_cache().read().ok()?.pool.get(pick_index(len))?.clone();
    match load_font(&path) {
        Some(font) => Some(Arc::new(font)),
        None => {
            tracing::warn!("面板启用的字体无法解析，已跳过：{}", path.display());
            if let Ok(mut cache) = font_cache().write() {
                cache.pool.retain(|candidate| candidate != &path);
            }
            None
        }
    }
}

/// The system face, read the first time a card needs it. Candidates keep their
/// preference order, so a broken one falls through to the next.
fn fallback_face() -> Option<Arc<FontArc>> {
    let paths = system_font_paths()?;
    for path in paths {
        let Some(font) = load_font(&path) else {
            continue;
        };
        tracing::debug!("QQ 状态卡字体：{}", path.display());
        return Some(Arc::new(font));
    }
    tracing::warn!("QQ 状态卡没有可用CJK字体，改发文字列表");
    if let Ok(mut cache) = font_cache().write() {
        cache.fallback.clear();
    }
    None
}

/// The candidate list, built the first time a card actually needs it.
fn system_font_paths() -> Option<Vec<PathBuf>> {
    let mut cache = font_cache().write().ok()?;
    if !cache.fallback_probed {
        cache.fallback = discover_font_paths();
        cache.fallback_probed = true;
    }
    Some(cache.fallback.clone())
}

fn emoji_font() -> Option<Arc<FontArc>> {
    let path = emoji_path()?;
    match load_emoji_font(&path) {
        Some(font) => Some(Arc::new(font)),
        None => {
            tracing::warn!("表情字体无法解析，已跳过：{}", path.display());
            if let Ok(mut cache) = font_cache().write() {
                cache.emoji = None;
            }
            None
        }
    }
}

/// Where the emoji face would come from, searched once.
fn emoji_path() -> Option<PathBuf> {
    let mut cache = font_cache().write().ok()?;
    if !cache.emoji_probed {
        cache.emoji = display_emoji_path();
        cache.emoji_probed = true;
    }
    cache.emoji.clone()
}

/// Whether an outline emoji face is configured (panel install or system).
pub(crate) fn emoji_available() -> bool {
    let Ok(cache) = font_cache().read() else {
        return false;
    };
    if cache.emoji.is_some() {
        return true;
    }
    !cache.emoji_probed && system_dirs_present()
}

/// Point the card at the faces the panel activated; an empty CJK list falls
/// back to the system font. `emoji` is the independent title-symbol face.
pub(crate) fn set_font_pool(paths: Vec<PathBuf>, emoji: Option<PathBuf>) {
    // Nothing is read here: the panel only installs fonts it already validated,
    // and a file that turns out to be unusable is dropped on the render that
    // finds out. Keeping the file resident just to learn it parses is what made
    // a five-font install cost 80 MB.
    let pool: Vec<PathBuf> = paths.into_iter().filter(|path| path.is_file()).collect();
    let emoji = emoji.filter(|path| path.is_file());
    let mut cache = font_cache()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.pool = pool;
    cache.emoji_probed = emoji.is_some();
    cache.emoji = emoji;
    cache.fallback.clear();
    cache.fallback_probed = false;
    if cache.pool.is_empty() {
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

/// Whether downloaded bytes can outline title emoji. Color emoji fonts fail.
pub(crate) fn validate_emoji_font_bytes(bytes: &[u8]) -> bool {
    FontVec::try_from_vec(bytes.to_vec())
        .ok()
        .is_some_and(|font| covers_emoji(&font))
}

fn discover_font_paths() -> Vec<PathBuf> {
    // An explicit file wins, so a server can use any font by path without
    // relying on the file name matching the family list.
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Some(path) = env_path("BILISTREAM_CARD_FONT") {
        paths.push(path);
    }
    paths.extend(discovered_paths(font_rank));
    paths
}

/// The panel's emoji choice when set, otherwise the first system candidate.
fn display_emoji_path() -> Option<PathBuf> {
    env_path("BILISTREAM_CARD_EMOJI_FONT").or_else(|| {
        discovered_paths(emoji_font_rank)
            .into_iter()
            .find(|path| load_emoji_font(path).is_some())
    })
}

/// `$VAR` when it names a readable file. The face is validated later, when a
/// card actually needs its bytes.
fn env_path(var: &str) -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var_os(var)?);
    if std::fs::metadata(&path).is_ok_and(|meta| meta.is_file()) {
        tracing::debug!("QQ 状态卡字体（{var}）：{}", path.display());
        Some(path)
    } else {
        tracing::warn!(
            "{var} 指向的字体不可用，改按系统字体查找：{}",
            path.display()
        );
        None
    }
}

/// Candidate files in preference order, collected without opening any of them.
fn discovered_paths(rank: fn(&Path) -> Option<(usize, usize, PathBuf)>) -> Vec<PathBuf> {
    let mut candidates: Vec<(usize, usize, PathBuf)> = Vec::new();
    for dir in font_dirs() {
        collect_candidates(&dir, 0, &mut candidates, rank);
        if candidates.len() >= MAX_FONT_CANDIDATES {
            break;
        }
    }
    candidates.sort();
    candidates.into_iter().map(|(_, _, path)| path).collect()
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

fn collect_candidates(
    dir: &Path,
    depth: usize,
    out: &mut Vec<(usize, usize, PathBuf)>,
    rank: fn(&Path) -> Option<(usize, usize, PathBuf)>,
) {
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
            collect_candidates(&path, depth + 1, out, rank);
        } else if file_type.is_file() {
            if let Some(candidate) = rank(&path) {
                out.push(candidate);
            }
        }
    }
}

fn font_rank(path: &Path) -> Option<(usize, usize, PathBuf)> {
    let name = font_name(path)?;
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

fn emoji_font_rank(path: &Path) -> Option<(usize, usize, PathBuf)> {
    let name = font_name(path)?;
    if name.contains("color")
        || name.contains("colr")
        || name.contains("cbdt")
        || name.contains("sbix")
    {
        return None;
    }
    let family = EMOJI_FAMILIES
        .iter()
        .position(|family| name.contains(family))?;
    Some((family, 0, path.to_path_buf()))
}

fn font_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    FONT_EXTENSIONS
        .iter()
        .any(|ext| name.ends_with(ext))
        .then_some(name)
}

fn covers_probe(font: &FontVec) -> bool {
    FONT_PROBE
        .chars()
        .all(|ch| mapped_glyph(font, ch).is_some())
}

fn covers_emoji(font: &FontVec) -> bool {
    EMOJI_PROBE
        .chars()
        .all(|ch| mapped_glyph(font, ch).is_some_and(|id| font.outline(id).is_some()))
}

fn load_font(path: &Path) -> Option<FontArc> {
    load_font_if(path, covers_probe, "常用字形")
}

fn load_emoji_font(path: &Path) -> Option<FontArc> {
    load_font_if(path, covers_emoji, "符号轮廓")
}

fn load_font_if(path: &Path, accept: fn(&FontVec) -> bool, missing: &str) -> Option<FontArc> {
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
        if accept(&font) {
            return Some(FontArc::new(font));
        }
        tracing::debug!(
            "QQ 状态卡字体缺少{missing}，已跳过：{} face={}",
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
            ..CardEntry::default()
        }
    }

    fn encode_solid_png(color: [u8; 4]) -> Vec<u8> {
        let pixels = image::RgbaImage::from_pixel(64, 32, image::Rgba(color));
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(pixels)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .expect("encode test cover");
        bytes
    }

    fn first_live_row_y() -> u32 {
        PAD_TOP + HEADER_HEIGHT
    }

    fn rows(count: usize, live: bool) -> Vec<CardEntry> {
        (0..count)
            .map(|i| entry(&format!("条目 {i}"), "频道", live.then_some(i as i32)))
            .collect()
    }

    fn test_faces() -> Option<Faces> {
        static PRIMARY: OnceLock<Option<Arc<FontArc>>> = OnceLock::new();
        let primary = PRIMARY
            .get_or_init(|| {
                discover_font_paths()
                    .into_iter()
                    .find_map(|path| load_font(&path).map(Arc::new))
            })
            .clone()?;
        Some(Faces {
            primary,
            emoji: None,
        })
    }

    #[test]
    fn canvas_budget_preserves_normal_rows_and_rejects_overflow_before_rendering() {
        assert_eq!(canvas_dimensions(20, 0), Some((1440, 850)));
        assert_eq!(canvas_dimensions(60, 40), Some((1440, 3944)));
        assert_eq!(canvas_dimensions(150, 0), Some((1440, 5790)));
        assert_eq!(canvas_dimensions(151, 0), None);
        assert_eq!(canvas_dimensions(74, 74), Some((1440, 5768)));
        assert_eq!(canvas_dimensions(75, 74), None);
        assert_eq!(canvas_dimensions(usize::MAX, 1), None);
        assert_eq!(canvas_dimensions(usize::MAX, 0), None);
        assert!(render(&CardData {
            live: rows(151, true),
            upcoming: Vec::new(),
        })
        .is_none());
    }

    #[test]
    fn thin_sources_crop_the_center_before_resizing_in_both_directions() {
        for (width, height) in [(128, 1), (1, 128)] {
            let mut image = RgbaImage::from_pixel(width, height, image::Rgba([255, 0, 0, 255]));
            image.put_pixel(
                (width - 1) / 2,
                (height - 1) / 2,
                image::Rgba([0, 255, 0, 255]),
            );
            let cover = fill_crop(&encode_png(image), LIVE_COVER_WIDTH, LIVE_COVER_HEIGHT).unwrap();
            assert_eq!(cover.dimensions(), (LIVE_COVER_WIDTH, LIVE_COVER_HEIGHT));
            assert!(cover.pixels().all(|pixel| pixel.0 == [0, 255, 0, 255]));
        }
        let too_wide = encode_png(RgbaImage::new(media::MAX_PIXEL_SIDE + 1, 1));
        assert!(live_cover_jpeg(&too_wide).is_none());
    }

    #[test]
    fn card_rows_retain_only_final_size_media_and_keep_their_text() {
        let source = encode_png(RgbaImage::from_fn(512, 384, |x, y| {
            image::Rgba([x as u8, y as u8, (x.wrapping_mul(y)) as u8, 255])
        }));
        let original_len = source.len();
        let row = prepare_entry_images(CardEntry {
            title: "retained row".into(),
            avatar: Some(source.clone()),
            thumbnail: Some(source),
            ..CardEntry::default()
        });
        assert_eq!(row.title, "retained row");
        for (bytes, dimensions) in [
            (row.avatar.unwrap(), (AVATAR_SIZE, AVATAR_SIZE)),
            (row.thumbnail.unwrap(), (THUMB_WIDTH, THUMB_HEIGHT)),
        ] {
            assert!(bytes.len() < original_len);
            assert_eq!(
                image::load_from_memory(&bytes)
                    .unwrap()
                    .to_rgba8()
                    .dimensions(),
                dimensions
            );
        }
    }

    #[test]
    fn every_live_and_upcoming_row_is_kept() {
        let data = CardData {
            live: rows(9, true),
            upcoming: rows(10, false),
        };
        let plans = plan_sections(&data);
        assert_eq!(plans.len(), 2);
        assert_eq!(plans[0].title, "直播中");
        assert_eq!(plans[0].rows.len(), 9);
        assert_eq!(plans[1].title, "预告");
        assert_eq!(plans[1].rows.len(), 10);
        let columns = columns_for(9 + 10);
        assert_eq!(columns, 2);
        assert_eq!(
            card_height(&plans, columns),
            PAD_TOP + PAD_BOTTOM + HEADER_HEIGHT * 2 + ROW_HEIGHT * 10 + SECTION_GAP
        );
    }

    #[test]
    fn ten_stream_rows_pack_into_two_columns() {
        assert_eq!(columns_for(9), 1);
        assert_eq!(columns_for(10), 2);
        assert_eq!(canvas_width(1), CARD_WIDTH);
        assert_eq!(canvas_width(2), CARD_WIDTH * 2);
        let nine = CardData {
            live: rows(9, true),
            upcoming: vec![],
        };
        let ten = CardData {
            live: rows(10, true),
            upcoming: vec![],
        };
        let nine_height = card_height(&plan_sections(&nine), 1);
        let ten_height = card_height(&plan_sections(&ten), 2);
        assert_eq!(
            nine_height,
            PAD_TOP + PAD_BOTTOM + HEADER_HEIGHT + ROW_HEIGHT * 9
        );
        assert_eq!(
            ten_height,
            PAD_TOP + PAD_BOTTOM + HEADER_HEIGHT + ROW_HEIGHT * 5
        );
        assert!(ten_height < nine_height);
        let Some(faces) = test_faces() else {
            return;
        };
        let mut packed = rows(10, true);
        packed[0].on_air = true;
        packed[0].thumbnail = Some(encode_solid_png([0, 255, 0, 255]));
        packed[1].thumbnail = Some(encode_solid_png([0, 0, 255, 255]));
        let png = render_with_faces(
            &CardData {
                live: packed,
                upcoming: vec![],
            },
            faces,
        )
        .expect("the validated CJK face renders the packed card");
        let image = image::load_from_memory(&png)
            .expect("rendered PNG decodes")
            .to_rgba8();
        assert_eq!(image.width(), CARD_WIDTH * 2);
        assert_eq!(image.height(), ten_height.max(MIN_HEIGHT));
        let y = first_live_row_y();
        let left = CellGeom::two_col(0);
        let right = CellGeom::two_col(1);
        let cover_y = y + (ROW_HEIGHT - THUMB_HEIGHT) / 2;
        assert_eq!(
            rgba_at(
                &image,
                left.cover_x() + THUMB_WIDTH / 2,
                cover_y + THUMB_HEIGHT / 2
            ),
            [0, 255, 0]
        );
        assert_eq!(
            rgba_at(
                &image,
                right.cover_x() + THUMB_WIDTH / 2,
                cover_y + THUMB_HEIGHT / 2
            ),
            [0, 0, 255]
        );
        let mid_y = y + ON_AIR_INSET_Y + (ROW_HEIGHT - ON_AIR_INSET_Y * 2) / 2;
        assert_eq!(
            rgba_at(&image, left.frame_x, mid_y),
            [LIVE_COLOR[0], LIVE_COLOR[1], LIVE_COLOR[2]]
        );
        assert_eq!(
            rgba_at(&image, right.frame_x, mid_y),
            [BACKGROUND[0], BACKGROUND[1], BACKGROUND[2]],
            "on-air wash stays in the left cell"
        );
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
        let Some(faces) = test_faces() else {
            return;
        };
        let data = CardData {
            live: vec![entry("测试直播标题", "测试频道", Some(1234))],
            upcoming: vec![entry("即将开始", "预告频道", None)],
        };
        let png = render_with_faces(&data, faces).expect("the validated CJK face renders");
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
        let geom = CellGeom::one_col();
        assert!(geom.text_max(true) < geom.text_max(false));
        assert_eq!(CellGeom::two_col(0).text_max(true), geom.text_max(true));
        assert_eq!(CellGeom::two_col(1).cover_x(), geom.cover_x() + CARD_WIDTH);
        let cover = decode_cover(&encode_solid_png([200, 50, 50, 255])).expect("cover decodes");
        assert_eq!((cover.width(), cover.height()), (THUMB_WIDTH, THUMB_HEIGHT));
    }

    fn encode_png(image: image::RgbaImage) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(image)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .expect("encode test cover");
        bytes
    }

    /// YouTube `sddefault`: 640×480 4:3 with a 640×360 16:9 picture and 60 px
    /// black bars. The live-notice upload used to send this file as-is.
    fn letterboxed_sddefault() -> Vec<u8> {
        let mut image = image::RgbaImage::from_pixel(640, 480, image::Rgba([0, 0, 0, 255]));
        for y in 60..420 {
            for x in 0..640 {
                image.put_pixel(x, y, image::Rgba([200, 50, 50, 255]));
            }
        }
        encode_png(image)
    }

    #[test]
    fn live_cover_crops_youtube_letterbox_bars() {
        let cover = fill_crop(
            &letterboxed_sddefault(),
            LIVE_COVER_WIDTH,
            LIVE_COVER_HEIGHT,
        )
        .expect("cover decodes");
        assert_eq!(
            (cover.width(), cover.height()),
            (LIVE_COVER_WIDTH, LIVE_COVER_HEIGHT)
        );
        for (x, y) in [(0, 0), (639, 0), (0, 359), (639, 359), (320, 180)] {
            assert_eq!(
                cover.get_pixel(x, y).0,
                [200, 50, 50, 255],
                "letterbox pixel kept at {x},{y}"
            );
        }
        let jpeg = live_cover_jpeg(&letterboxed_sddefault()).expect("jpeg");
        assert!(
            jpeg.starts_with(&[0xFF, 0xD8, 0xFF]),
            "live cover must be JPEG for QQ file_type=1"
        );
        let decoded = image::load_from_memory(&jpeg).expect("jpeg decodes");
        assert_eq!(
            (decoded.width(), decoded.height()),
            (LIVE_COVER_WIDTH, LIVE_COVER_HEIGHT)
        );
        assert!(live_cover_jpeg(b"not-an-image").is_none());
    }

    #[test]
    fn query_cover_also_crops_letterbox_bars() {
        let mut image = image::RgbaImage::from_pixel(64, 48, image::Rgba([0, 0, 0, 255]));
        for y in 6..42 {
            for x in 0..64 {
                image.put_pixel(x, y, image::Rgba([200, 50, 50, 255]));
            }
        }
        let cover = decode_cover(&encode_png(image)).expect("cover decodes");
        assert_eq!((cover.width(), cover.height()), (THUMB_WIDTH, THUMB_HEIGHT));
        let [r, g, b, _] = cover.get_pixel(THUMB_WIDTH / 2, THUMB_HEIGHT / 2).0;
        assert!(
            r > 150 && g < 80 && b < 80,
            "query thumb kept the letterbox: {:?}",
            cover.get_pixel(THUMB_WIDTH / 2, THUMB_HEIGHT / 2).0
        );
    }

    #[test]
    fn a_row_with_a_cover_still_renders() {
        let Some(faces) = test_faces() else {
            return;
        };
        let mut row = entry("测试直播标题", "测试频道", Some(1234));
        row.thumbnail = Some(encode_solid_png([200, 50, 50, 255]));
        let data = CardData {
            live: vec![row],
            upcoming: vec![],
        };
        let png = render_with_faces(&data, faces)
            .expect("the validated CJK face renders a row with a cover");
        let image = image::load_from_memory(&png).expect("rendered PNG decodes");
        assert_eq!(image.width(), CARD_WIDTH);
    }

    #[test]
    fn elapsed_clock_matches_the_stream_cards() {
        assert_eq!(format_elapsed(5), "0:05");
        assert_eq!(format_elapsed(65), "1:05");
        assert_eq!(format_elapsed(3600 + 8 * 60 + 24), "1:08:24");
        assert_eq!(format_elapsed(6 * 3600 + 8 * 60 + 24), "6:08:24");
    }

    #[test]
    fn elapsed_since_clamps_and_parses_rfc3339() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-10-26T06:08:24Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        assert_eq!(
            elapsed_since("2026-10-26T00:00:00Z", now).as_deref(),
            Some("6:08:24")
        );
        assert_eq!(
            elapsed_since("2026-10-26T06:08:30Z", now).as_deref(),
            Some("0:00")
        );
        assert_eq!(elapsed_since("not-a-date", now), None);
    }

    #[test]
    fn on_air_status_replaces_live_copy() {
        assert_eq!(status_word(true, true, true, None), "正在转播");
        assert_eq!(status_word(true, false, true, None), "Premiere");
        assert_eq!(status_word(true, false, false, None), "直播中");
        assert_eq!(status_word(false, true, false, None), "预告");
        assert_eq!(
            status_word(false, false, false, Some("将在 13 小时内开播 (20:30)")),
            "将在 13 小时内开播 (20:30)"
        );
        assert!(!status_word(true, false, false, None).contains('·'));
        assert!(!status_word(true, false, true, None).contains('·'));
        assert!(!status_word(true, true, false, None).contains('·'));
    }

    #[test]
    fn scheduled_copy_matches_the_stream_cards() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-10-26T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        assert_eq!(
            format_scheduled_start("2026-10-26T12:30:00Z", now, false).as_deref(),
            Some("将在 13 小时内开播 (20:30)")
        );
        assert_eq!(
            format_scheduled_start("2026-10-26T00:25:00Z", now, false).as_deref(),
            Some("将在 25 分钟内开播 (08:25)")
        );
        assert_eq!(
            format_scheduled_start("2026-10-25T23:00:00Z", now, false).as_deref(),
            Some("即将开播 (07:00)")
        );
        assert_eq!(
            format_scheduled_start("2026-10-28T12:30:00Z", now, false).as_deref(),
            Some("将在 2026/10/28开播 (20:30)")
        );
        assert_eq!(
            format_scheduled_start("2026-10-26T12:30:00Z", now, true).as_deref(),
            Some("将在 13 小时内首映 (20:30)")
        );
        assert_eq!(
            format_scheduled_start("2026-10-26T00:25:00Z", now, true).as_deref(),
            Some("将在 25 分钟内首映 (08:25)")
        );
        assert_eq!(
            format_scheduled_start("2026-10-25T23:00:00Z", now, true).as_deref(),
            Some("即将首映 (07:00)")
        );
        assert_eq!(
            format_scheduled_start("2026-10-28T12:30:00Z", now, true).as_deref(),
            Some("将在 2026/10/28首映 (20:30)")
        );
        assert_eq!(format_scheduled_start("not-a-date", now, false), None);
    }

    #[test]
    fn rounded_rect_coverage_keeps_corners_empty() {
        assert_eq!(
            rounded_rect_coverage(0.5, 0.5, 50.0, 20.0, 50.0, 20.0, 12.0),
            0.0
        );
        assert_eq!(
            rounded_rect_coverage(50.0, 20.0, 50.0, 20.0, 50.0, 20.0, 12.0),
            1.0
        );
        assert_eq!(
            rounded_rect_coverage(0.5, 20.0, 50.0, 20.0, 50.0, 20.0, 12.0),
            1.0
        );
    }

    fn rgba_at(image: &image::RgbaImage, x: u32, y: u32) -> [u8; 3] {
        let pixel = image.get_pixel(x, y).0;
        [pixel[0], pixel[1], pixel[2]]
    }

    #[test]
    fn on_air_row_paints_the_live_highlight() {
        let Some(faces) = test_faces() else {
            return;
        };
        let mut on_air = entry("测试直播标题", "测试频道", Some(1234));
        on_air.on_air = true;
        on_air.elapsed = Some("6:08:24".into());
        on_air.thumbnail = Some(encode_solid_png([0, 255, 0, 255]));
        let idle = entry("另一场", "其他频道", Some(10));
        let png = render_with_faces(
            &CardData {
                live: vec![on_air, idle],
                upcoming: vec![],
            },
            faces,
        )
        .expect("the validated CJK face renders the live highlight");
        let image = image::load_from_memory(&png)
            .expect("rendered PNG decodes")
            .to_rgba8();
        let on_air_y = first_live_row_y();
        assert_eq!(
            rgba_at(&image, ON_AIR_INSET_X, on_air_y + ON_AIR_INSET_Y),
            [BACKGROUND[0], BACKGROUND[1], BACKGROUND[2]],
            "on-air frame corner should be rounded off"
        );
        let mid_y = on_air_y + ON_AIR_INSET_Y + (ROW_HEIGHT - ON_AIR_INSET_Y * 2) / 2;
        assert_eq!(
            rgba_at(&image, ON_AIR_INSET_X, mid_y),
            [LIVE_COLOR[0], LIVE_COLOR[1], LIVE_COLOR[2]]
        );
        let idle_y = on_air_y + ROW_HEIGHT;
        assert_eq!(
            rgba_at(&image, ON_AIR_INSET_X, idle_y + ON_AIR_INSET_Y),
            [BACKGROUND[0], BACKGROUND[1], BACKGROUND[2]]
        );
        let cover_x = CARD_WIDTH - PAD_X - THUMB_WIDTH;
        let cover_y = on_air_y + (ROW_HEIGHT - THUMB_HEIGHT) / 2;
        assert_eq!(
            rgba_at(
                &image,
                cover_x + THUMB_WIDTH / 2,
                cover_y + THUMB_HEIGHT - 4
            ),
            [0, 255, 0],
            "elapsed clock belongs after 观看, not on the cover"
        );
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

    fn cjk_only_faces() -> Option<Faces> {
        Some(Faces {
            primary: font()?,
            emoji: None,
        })
    }

    fn paint_title(faces: &Faces, text: &str) -> Vec<u8> {
        let mut canvas = Canvas::new(400, 48, BACKGROUND);
        draw_text(&mut canvas, faces, text, TITLE_STYLE, (8.0, 32.0));
        canvas.pixels
    }

    #[test]
    fn unmapped_emoji_are_omitted_not_drawn_as_tofu() {
        let Some(faces) = cjk_only_faces() else {
            return;
        };
        if mapped_glyph(faces.primary.as_ref(), '✨').is_some() {
            return;
        }
        let title = "【BIRTHDAY LIVE】";
        assert_eq!(
            text_width(&faces, &format!("✨\u{FE0F}{title}"), TITLE_STYLE.scale),
            text_width(&faces, title, TITLE_STYLE.scale)
        );
        assert_eq!(
            paint_title(&faces, &format!("✨\u{FE0F}{title}")),
            paint_title(&faces, title),
            "unmapped ✨ must be omitted, not drawn as .notdef"
        );
    }

    #[test]
    fn emoji_fallback_paints_sparkles_the_cjk_face_lacks() {
        let Some(primary) = font() else {
            return;
        };
        if mapped_glyph(primary.as_ref(), '✨').is_some() {
            return;
        }
        let Some(emoji) = emoji_font() else {
            return;
        };
        let with_emoji = Faces {
            primary: primary.clone(),
            emoji: Some(emoji),
        };
        let cjk_only = Faces {
            primary,
            emoji: None,
        };
        assert_ne!(
            paint_title(&with_emoji, "✨A"),
            paint_title(&cjk_only, "A"),
            "✨ from the emoji face must change the pixels"
        );
        assert_eq!(
            paint_title(&cjk_only, "✨A"),
            paint_title(&cjk_only, "A"),
            "without an emoji face, ✨ stays omitted"
        );
    }

    #[test]
    fn emoji_font_bytes_need_outlines_not_cjk() {
        assert!(!validate_emoji_font_bytes(b"not a font"));
        assert!(!validate_emoji_font_bytes(b""));
    }

    #[test]
    fn empty_card_does_not_panic() {
        let _ = render(&CardData::default());
    }
}
