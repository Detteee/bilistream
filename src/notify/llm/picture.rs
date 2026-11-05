//! Turning one attachment into at most one picture the relay will accept.
//!
//! Two problems in one place. A phone photo is twelve megapixels and four
//! megabytes, which the relay either refuses or bills by the pixel; an animated
//! sticker is a sequence, which a vision model reads as its first frame. So
//! stills are downscaled and re-encoded, and animation is sampled on its own
//! timeline and laid out as one contact sheet. Both come back as the [`Image`]
//! the rest of the crate already knows how to send.
//!
//! Everything here is CPU-bound and synchronous: callers run it in
//! `spawn_blocking`. Nothing touches the network, the store, or the clock.

use std::io::Cursor;

use base64::Engine as _;
use image::codecs::gif::GifDecoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::webp::WebPDecoder;
use image::imageops::FilterType;
use image::{
    AnimationDecoder, DynamicImage, ExtendedColorType, ImageDecoder, ImageFormat, ImageReader,
    Rgba, RgbaImage,
};

use super::{AnimationEnd, AnimationInfo, AnimationSample, Image, Picture, ANIMATION_SAMPLES};
#[cfg(test)]
use crate::notify::media::MAX_PIXEL_SIDE;
use crate::notify::media::{limits, MAX_PIXELS};

/// The long side every provider ends up scaling to anyway.
const MAX_SIDE: u32 = 2048;
/// A picture already this small is passed through untouched: re-encoding a
/// screenshot is how text goes soft.
const PASS_BYTES: usize = 1024 * 1024;
/// What one encoded picture may weigh. Base64 grows it by a third, so this
/// stays well under the smallest relay body limit we have seen.
const SEND_BYTES: usize = 3 * 1024 * 1024;
const JPEG_QUALITY: u8 = 90;
const FALLBACK_SIDE: u32 = 1024;
const FALLBACK_QUALITY: u8 = 75;
/// Contact-sheet geometry: four frames in a 2×2 grid, white gutters.
const THUMB: u32 = 256;
const GAP: u32 = 4;
const MAX_FRAMES: usize = 2_000;
const WORK_PIXELS: u64 = 128_000_000;
const ZERO_DELAY_NS: u64 = 100_000_000;

/// The four formats QQ can hand us and a vision model accepts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Png,
    Jpeg,
    Gif,
    Webp,
}

impl Format {
    fn media_type(self) -> &'static str {
        match self {
            Format::Png => "image/png",
            Format::Jpeg => "image/jpeg",
            Format::Gif => "image/gif",
            Format::Webp => "image/webp",
        }
    }

    fn image_format(self) -> ImageFormat {
        match self {
            Format::Png => ImageFormat::Png,
            Format::Jpeg => ImageFormat::Jpeg,
            Format::Gif => ImageFormat::Gif,
            Format::Webp => ImageFormat::WebP,
        }
    }
}

/// Sniff by magic bytes: QQ's `content_type` is a hint, never proof.
fn sniff(bytes: &[u8]) -> Option<Format> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(Format::Jpeg);
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(Format::Png);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(Format::Gif);
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some(Format::Webp);
    }
    None
}

/// Whatever QQ sent, reduced to one picture worth sending on.
///
/// `None` means "no picture this turn": an unsupported format, a corrupt
/// download, or something too large to decode. The reply is text, as before.
pub fn prepare(bytes: &[u8]) -> Option<Image> {
    let format = sniff(bytes)?;
    // Header-only, before any decoder allocates: an animation frame is as big
    // as the canvas, so this guard covers both paths.
    let (width, height) = dimensions(bytes, format)?;
    if too_large(width, height) {
        return None;
    }
    match format {
        Format::Gif => motion(bytes, format, width, height),
        Format::Webp if WebPDecoder::new(Cursor::new(bytes)).ok()?.has_animation() => {
            motion(bytes, format, width, height)
        }
        _ => still(bytes, format, width, height),
    }
}

fn too_large(width: u32, height: u32) -> bool {
    u64::from(width).saturating_mul(u64::from(height)) > MAX_PIXELS
}

/// One still image: passed through when already small, otherwise fitted and
/// re-encoded until it fits the budget.
fn still(bytes: &[u8], format: Format, width: u32, height: u32) -> Option<Image> {
    if width <= MAX_SIDE && height <= MAX_SIDE && bytes.len() <= PASS_BYTES {
        // A truncated download still has a valid header, and sending the
        // fragment would reach the model as a corrupt image. Decoding an image
        // this small is cheap; the bytes only go out if they actually read.
        decode(bytes, format)?;
        return Some(Image {
            media_type: format.media_type(),
            base64: encode(bytes),
            picture: Picture::Still,
        });
    }
    let decoded = decode(bytes, format)?;
    let fitted = fit(decoded, MAX_SIDE);
    // Screenshots are PNG for a reason: JPEG makes small text fuzzy. Keep the
    // lossless encoding when the fitted picture is still within the budget.
    if format == Format::Png {
        if let Some(png) = within_png(&fitted) {
            return Some(Image {
                media_type: "image/png",
                base64: encode(&png),
                picture: Picture::Still,
            });
        }
    }
    if let Some(jpeg) = within(&fitted, JPEG_QUALITY) {
        return Some(Image {
            media_type: "image/jpeg",
            base64: encode(&jpeg),
            picture: Picture::Still,
        });
    }
    let smaller = fit(fitted, FALLBACK_SIDE);
    let jpeg = within(&smaller, FALLBACK_QUALITY)?;
    Some(Image {
        media_type: "image/jpeg",
        base64: encode(&jpeg),
        picture: Picture::Still,
    })
}

/// An animation: up to [`ANIMATION_SAMPLES`] frames on their own timeline, tiled.
fn motion(bytes: &[u8], format: Format, width: u32, height: u32) -> Option<Image> {
    let timeline = scan(frames(bytes, format)?, frame_limit(width, height));
    if timeline.frames.len() == 1 && timeline.end == AnimationEnd::Complete {
        return still(bytes, format, width, height);
    }
    let info = timeline.select()?;
    let picks = collect_selected(frames(bytes, format)?, &info)?;
    let picture = DynamicImage::ImageRgb8(sheet(&picks)?);
    // The sheet is already small; the second attempt only matters for a very
    // detailed animation, where four 256 px frames still carry a lot of edges.
    let jpeg = within(&picture, JPEG_QUALITY)
        .or_else(|| within(&fit(picture, FALLBACK_SIDE), FALLBACK_QUALITY))?;
    Some(Image {
        media_type: "image/jpeg",
        base64: encode(&jpeg),
        picture: Picture::Animation(info),
    })
}

fn frame_limit(width: u32, height: u32) -> usize {
    let pixels = u64::from(width) * u64::from(height);
    (WORK_PIXELS / pixels.max(1)).min(MAX_FRAMES as u64) as usize
}

fn frames(bytes: &[u8], format: Format) -> Option<image::Frames<'_>> {
    match format {
        Format::Gif => {
            let mut decoder = GifDecoder::new(Cursor::new(bytes)).ok()?;
            decoder.set_limits(limits()).ok()?;
            Some(decoder.into_frames())
        }
        Format::Webp => {
            let mut decoder = WebPDecoder::new(Cursor::new(bytes)).ok()?;
            decoder.set_limits(limits()).ok()?;
            decoder
                .set_background_color(Rgba([255, 255, 255, 255]))
                .ok()?;
            Some(decoder.into_frames())
        }
        Format::Png | Format::Jpeg => None,
    }
}

fn delay_ns(delay: image::Delay) -> (u64, bool) {
    let (numerator, denominator) = delay.numer_denom_ms();
    if numerator == 0 {
        (ZERO_DELAY_NS, true)
    } else {
        (
            (u64::from(numerator) * 1_000_000 / u64::from(denominator.max(1))).max(1),
            false,
        )
    }
}

struct Timeline {
    frames: Vec<AnimationSample>,
    end: AnimationEnd,
    zero_delay_normalized: bool,
}

impl Timeline {
    fn select(&self) -> Option<AnimationInfo> {
        let total = self.frames.last()?.end_ns;
        let at = |target| self.frames.partition_point(|frame| frame.end_ns <= target);
        let chosen = [
            0,
            at(total / 3),
            at((u128::from(total) * 2 / 3) as u64),
            self.frames.len() - 1,
        ];
        let mut info = AnimationInfo {
            samples: [AnimationSample::default(); ANIMATION_SAMPLES],
            sample_count: 0,
            scanned_frames: self.frames.len() as u32,
            observed_ns: total,
            end: self.end,
            zero_delay_normalized: self.zero_delay_normalized,
        };
        for index in chosen {
            let count = usize::from(info.sample_count);
            if count == 0 || info.samples[count - 1].index != index as u32 {
                info.samples[count] = self.frames[index];
                info.sample_count += 1;
            }
        }
        Some(info)
    }
}

fn scan(
    mut frames: impl Iterator<Item = image::ImageResult<image::Frame>>,
    limit: usize,
) -> Timeline {
    let mut timeline = Timeline {
        frames: Vec::with_capacity(limit),
        end: AnimationEnd::WorkLimit,
        zero_delay_normalized: false,
    };
    let mut clock = 0u64;
    for index in 0..limit {
        let frame = match frames.next() {
            Some(Ok(frame)) => frame,
            Some(Err(_)) => {
                timeline.end = AnimationEnd::DecodeError;
                break;
            }
            None => {
                timeline.end = AnimationEnd::Complete;
                break;
            }
        };
        let (delay, normalized) = delay_ns(frame.delay());
        let end_ns = clock.saturating_add(delay);
        timeline.frames.push(AnimationSample {
            index: index as u32,
            start_ns: clock,
            end_ns,
        });
        clock = end_ns;
        timeline.zero_delay_normalized |= normalized;
    }
    timeline
}

fn collect_selected(
    frames: impl Iterator<Item = image::ImageResult<image::Frame>>,
    info: &AnimationInfo,
) -> Option<Vec<RgbaImage>> {
    let count = usize::from(info.sample_count);
    let mut picks = Vec::with_capacity(count);
    for (index, frame) in frames.take(info.scanned_frames as usize).enumerate() {
        let frame = frame.ok()?;
        if picks.len() < count && index as u32 == info.samples[picks.len()].index {
            picks.push(thumbnail(frame.into_buffer()));
        }
    }
    (picks.len() == count).then_some(picks)
}

fn thumbnail(pixels: RgbaImage) -> RgbaImage {
    fit(DynamicImage::ImageRgba8(pixels), THUMB).into_rgba8()
}

/// Lay the sampled frames out in a 2×2 grid on white. A grid rather than four
/// separate images: one picture costs one picture's tokens, and the model still
/// sees the order of the motion.
fn sheet(picks: &[RgbaImage]) -> Option<image::RgbImage> {
    let count = u32::try_from(picks.len()).ok()?;
    let columns = 2u32;
    let rows = count.div_ceil(columns);
    let width = columns * THUMB + (columns + 1) * GAP;
    let height = rows * THUMB + (rows + 1) * GAP;
    let mut canvas = RgbaImage::from_pixel(width, height, Rgba([255, 255, 255, 255]));
    for (index, pick) in picks.iter().enumerate() {
        let index = u32::try_from(index).ok()?;
        let column = index % columns;
        let row = index / columns;
        let x = GAP + column * (THUMB + GAP);
        let y = GAP + row * (THUMB + GAP);
        let ox = x + (THUMB - pick.width()) / 2;
        let oy = y + (THUMB - pick.height()) / 2;
        image::imageops::overlay(&mut canvas, pick, i64::from(ox), i64::from(oy));
    }
    Some(DynamicImage::ImageRgba8(canvas).into_rgb8())
}

/// Fit inside a `side`×`side` box, never enlarging.
fn fit(image: DynamicImage, side: u32) -> DynamicImage {
    if image.width() <= side && image.height() <= side {
        image
    } else {
        image.resize(side, side, FilterType::Triangle)
    }
}

/// Encode as JPEG, or `None` when that would still be too heavy.
fn within(image: &DynamicImage, quality: u8) -> Option<Vec<u8>> {
    let jpeg = jpeg(image, quality)?;
    (jpeg.len() <= SEND_BYTES).then_some(jpeg)
}

/// Re-encode as PNG (lossless), or `None` when that would be too heavy.
fn within_png(image: &DynamicImage) -> Option<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, ImageFormat::Png).ok()?;
    let png = out.into_inner();
    (png.len() <= SEND_BYTES).then_some(png)
}

/// JPEG has no alpha: composite onto white first, or every transparent sticker
/// arrives with black corners.
fn jpeg(image: &DynamicImage, quality: u8) -> Option<Vec<u8>> {
    let pixels = image.to_rgba8();
    let mut canvas =
        RgbaImage::from_pixel(pixels.width(), pixels.height(), Rgba([255, 255, 255, 255]));
    image::imageops::overlay(&mut canvas, &pixels, 0, 0);
    let rgb = DynamicImage::ImageRgba8(canvas).into_rgb8();
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, quality)
        .encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            ExtendedColorType::Rgb8,
        )
        .ok()?;
    Some(out)
}

fn reader(bytes: &[u8], format: Format) -> ImageReader<Cursor<&[u8]>> {
    let mut reader = ImageReader::new(Cursor::new(bytes));
    reader.set_format(format.image_format());
    reader.limits(limits());
    reader
}

/// Dimensions only: cheap enough to run before deciding to decode at all.
fn dimensions(bytes: &[u8], format: Format) -> Option<(u32, u32)> {
    reader(bytes, format).into_dimensions().ok()
}

fn decode(bytes: &[u8], format: Format) -> Option<DynamicImage> {
    reader(bytes, format).decode().ok()
}

fn encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[cfg(test)]
mod tests;
