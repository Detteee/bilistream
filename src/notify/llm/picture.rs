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
use std::time::Duration;

use base64::Engine as _;
use image::codecs::gif::GifDecoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::webp::WebPDecoder;
use image::imageops::FilterType;
use image::{
    AnimationDecoder, DynamicImage, ExtendedColorType, ImageDecoder, ImageFormat, ImageReader,
    Limits, Rgba, RgbaImage,
};

use super::{Image, Picture};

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
/// Decoding a 100-megapixel PNG is how a reply turns into an OOM.
const MAX_PIXEL_SIDE: u32 = 16_384;
/// The area that actually matters: a 16000×16000 picture is inside the side
/// limit and still 1 GiB as RGBA. `Limits::max_alloc` does not cover the
/// decoder's output buffer (image-rs#1052), so the only cheap guard is the
/// pixel count from the header. 32 MP is 128 MB — one reply's whole budget.
const MAX_PIXELS: u64 = 32_000_000;
const MAX_ALLOC: u64 = 256 * 1024 * 1024;
/// Contact-sheet geometry: four frames in a 2×2 grid, white gutters.
const THUMB: u32 = 256;
const GAP: u32 = 4;
const PICKS: usize = 4;
/// Frames kept while sampling. Reaching this halves the set and doubles the
/// stride, so a two-thousand-frame animation still costs the same 24 thumbnails.
const KEEP: usize = 24;
const MAX_FRAMES: usize = 2_000;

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

    fn animated(self) -> bool {
        matches!(self, Format::Gif | Format::Webp)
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
    if format.animated() {
        if let Some(picture) = motion(bytes, format) {
            return Some(picture);
        }
    }
    still(bytes, format, width, height)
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
            picture: kind(format),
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
                picture: kind(format),
            });
        }
    }
    if let Some(jpeg) = within(&fitted, JPEG_QUALITY) {
        return Some(Image {
            media_type: "image/jpeg",
            base64: encode(&jpeg),
            picture: kind(format),
        });
    }
    let smaller = fit(fitted, FALLBACK_SIDE);
    let jpeg = within(&smaller, FALLBACK_QUALITY)?;
    Some(Image {
        media_type: "image/jpeg",
        base64: encode(&jpeg),
        picture: kind(format),
    })
}

/// Gif and webp are sticker formats; png and jpeg are what cameras and
/// screenshots produce.
fn kind(format: Format) -> Picture {
    match format {
        Format::Gif | Format::Webp => Picture::Sticker,
        _ => Picture::Still,
    }
}

/// An animation: up to [`PICKS`] frames on their own timeline, tiled.
fn motion(bytes: &[u8], format: Format) -> Option<Image> {
    let picks = sample(bytes, format)?;
    let picture = DynamicImage::ImageRgb8(sheet(&picks)?);
    // The sheet is already small; the second attempt only matters for a very
    // detailed animation, where four 256 px frames still carry a lot of edges.
    let jpeg = within(&picture, JPEG_QUALITY)
        .or_else(|| within(&fit(picture, FALLBACK_SIDE), FALLBACK_QUALITY))?;
    Some(Image {
        media_type: "image/jpeg",
        base64: encode(&jpeg),
        picture: Picture::Sticker,
    })
}

/// Sample up to [`PICKS`] frames by *time*, not by frame index: a GIF may hold
/// one frame for two seconds and then thirty frames in a third of a second.
fn sample(bytes: &[u8], format: Format) -> Option<Vec<RgbaImage>> {
    let mut kept: Vec<(Duration, RgbaImage)> = Vec::new();
    let mut stride = 1usize;
    let mut clock = Duration::ZERO;
    let mut index = 0usize;
    each_frame(bytes, format, |pixels, delay| {
        clock = clock.saturating_add(delay);
        if index.is_multiple_of(stride) {
            kept.push((clock, thumbnail(pixels)));
            if kept.len() > KEEP {
                let thinned: Vec<(Duration, RgbaImage)> =
                    std::mem::take(&mut kept).into_iter().step_by(2).collect();
                kept = thinned;
                stride *= 2;
            }
        }
        index += 1;
    })?;
    if kept.len() < 2 {
        return None;
    }
    Some(pick(kept))
}

/// Walk the animation once, handing each composited frame to `step`.
fn each_frame(
    bytes: &[u8],
    format: Format,
    mut step: impl FnMut(RgbaImage, Duration),
) -> Option<()> {
    match format {
        Format::Gif => {
            let mut decoder = GifDecoder::new(Cursor::new(bytes)).ok()?;
            decoder.set_limits(limits()).ok()?;
            for frame in decoder.into_frames().take(MAX_FRAMES) {
                let Ok(frame) = frame else { break };
                let pause = delay(frame.delay());
                step(frame.into_buffer(), pause);
            }
        }
        Format::Webp => {
            let mut decoder = WebPDecoder::new(Cursor::new(bytes)).ok()?;
            if !decoder.has_animation() {
                return None;
            }
            decoder.set_limits(limits()).ok()?;
            for frame in decoder.into_frames().take(MAX_FRAMES) {
                let Ok(frame) = frame else { break };
                let pause = delay(frame.delay());
                step(frame.into_buffer(), pause);
            }
        }
        Format::Png | Format::Jpeg => return None,
    }
    Some(())
}

/// Frame delays are rational milliseconds; a zero denominator is a broken
/// file, not a stopwatch.
fn delay(delay: image::Delay) -> Duration {
    let (numerator, denominator) = delay.numer_denom_ms();
    Duration::from_millis(u64::from(numerator) / u64::from(denominator.max(1)))
}

/// `PICKS` evenly spaced frames across the animation's own duration.
fn pick(kept: Vec<(Duration, RgbaImage)>) -> Vec<RgbaImage> {
    let total = kept.last().map(|(at, _)| *at).unwrap_or_default();
    let mut chosen: Vec<usize> = Vec::with_capacity(PICKS);
    for slot in 0..PICKS {
        let target = total.mul_f64(slot as f64 / (PICKS - 1) as f64);
        let nearest = kept
            .iter()
            .enumerate()
            .map(|(index, (at, _))| (index, gap(*at, target)))
            .min_by_key(|(_, gap)| *gap)
            .map(|(index, _)| index);
        if let Some(index) = nearest {
            if chosen.last() != Some(&index) {
                chosen.push(index);
            }
        }
    }
    chosen
        .into_iter()
        .map(|index| kept[index].1.clone())
        .collect()
}

fn gap(left: Duration, right: Duration) -> Duration {
    left.abs_diff(right)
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

fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_PIXEL_SIDE);
    limits.max_image_height = Some(MAX_PIXEL_SIDE);
    limits.max_alloc = Some(MAX_ALLOC);
    limits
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
mod tests {
    use super::*;
    use image::codecs::gif::GifEncoder;
    use image::{Delay as FrameDelay, Frame, Rgb, RgbImage};

    fn rgb(width: u32, height: u32, colour: [u8; 3]) -> DynamicImage {
        DynamicImage::ImageRgb8(RgbImage::from_pixel(width, height, Rgb(colour)))
    }

    fn png(image: &DynamicImage) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        image.write_to(&mut out, ImageFormat::Png).expect("encode");
        out.into_inner()
    }

    fn gif(frames: usize) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut out);
            for index in 0..frames {
                let shade = u8::try_from(index * 40 % 255).expect("shade");
                let image =
                    image::RgbaImage::from_pixel(64, 48, image::Rgba([shade, 80, 160, 255]));
                encoder
                    .encode_frame(Frame::from_parts(
                        image,
                        0,
                        0,
                        FrameDelay::from_saturating_duration(Duration::from_millis(100)),
                    ))
                    .expect("frame");
            }
        }
        out
    }

    fn decoded(image: &Image) -> DynamicImage {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&image.base64)
            .expect("base64");
        image::load_from_memory(&bytes).expect("decode")
    }

    #[test]
    fn a_small_picture_is_passed_through_untouched() {
        let bytes = png(&rgb(8, 8, [10, 20, 30]));
        let image = prepare(&bytes).expect("prepared");
        assert_eq!(image.media_type, "image/png");
        assert_eq!(image.picture, Picture::Still);
        assert_eq!(image.base64, encode(&bytes));
    }

    #[test]
    fn a_big_screenshot_stays_lossless_and_is_fitted() {
        let bytes = png(&rgb(3000, 2000, [200, 100, 50]));
        let image = prepare(&bytes).expect("prepared");
        assert_eq!(image.media_type, "image/png");
        assert_eq!(image.picture, Picture::Still);
        let picture = decoded(&image);
        assert_eq!(picture.width(), MAX_SIDE);
        assert_eq!(picture.height(), 1365);
    }

    #[test]
    fn a_big_jpeg_photo_is_fitted_and_re_encoded() {
        let bytes = jpeg(&rgb(3000, 2000, [200, 100, 50]), 80).expect("jpeg");
        let image = prepare(&bytes).expect("prepared");
        assert_eq!(image.media_type, "image/jpeg");
        assert_eq!(image.picture, Picture::Still);
        let picture = decoded(&image);
        assert_eq!(picture.width(), MAX_SIDE);
        assert_eq!(picture.height(), 1365);
    }

    #[test]
    fn an_animation_becomes_one_contact_sheet() {
        let bytes = gif(6);
        let image = prepare(&bytes).expect("prepared");
        assert_eq!(image.media_type, "image/jpeg");
        assert_eq!(image.picture, Picture::Sticker);
        let picture = decoded(&image);
        assert_eq!(picture.width(), 2 * THUMB + 3 * GAP);
        assert_eq!(picture.height(), 2 * THUMB + 3 * GAP);
    }

    #[test]
    fn a_one_frame_gif_is_still_a_sticker() {
        // The platform never says "sticker", but gif does: a single-frame gif
        // is still something saved from a sticker gallery, and the model should
        // answer the mood rather than describe the frame.
        let bytes = gif(1);
        let image = prepare(&bytes).expect("prepared");
        assert_eq!(image.picture, Picture::Sticker);
    }

    #[test]
    fn a_non_image_and_a_truncated_png_are_refused() {
        assert!(prepare(b"<html>not an image</html>").is_none());
        assert!(prepare(b"").is_none());
        let bytes = png(&rgb(8, 8, [1, 2, 3]));
        assert!(prepare(&bytes[..bytes.len() / 2]).is_none());
    }

    #[test]
    fn an_absurd_pixel_count_is_refused_before_decoding() {
        // Signature + IHDR claiming 40000×40000: the header alone must be enough
        // to refuse, because decoding it would want six gigabytes.
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut chunk = Vec::new();
        chunk.extend_from_slice(&13u32.to_be_bytes());
        chunk.extend_from_slice(b"IHDR");
        chunk.extend_from_slice(&40_000u32.to_be_bytes());
        chunk.extend_from_slice(&40_000u32.to_be_bytes());
        chunk.extend_from_slice(&[8, 6, 0, 0, 0]);
        let crc = crc32(&chunk[4..]);
        chunk.extend_from_slice(&crc.to_be_bytes());
        bytes.extend_from_slice(&chunk);
        assert!(prepare(&bytes).is_none());
    }

    #[test]
    fn a_picture_inside_the_side_limit_is_still_refused_by_area() {
        // 16000×16000 passes the 16 384 px side limit and would decode to a
        // gigabyte; the area guard is what stops it.
        assert!(too_large(MAX_PIXEL_SIDE, MAX_PIXEL_SIDE));
        assert!(too_large(16_000, 16_000));
        assert!(too_large(8_000, 5_000));
        assert!(!too_large(8_000, 4_000));
        assert!(!too_large(4_000, 3_000));
        assert!(prepare(&png_with_size(16_000, 16_000)).is_none());
    }

    /// PNG signature plus an IHDR claiming `width`×`height`, nothing else.
    fn png_with_size(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut chunk = Vec::new();
        chunk.extend_from_slice(&13u32.to_be_bytes());
        chunk.extend_from_slice(b"IHDR");
        chunk.extend_from_slice(&width.to_be_bytes());
        chunk.extend_from_slice(&height.to_be_bytes());
        chunk.extend_from_slice(&[8, 6, 0, 0, 0]);
        let crc = crc32(&chunk[4..]);
        chunk.extend_from_slice(&crc.to_be_bytes());
        bytes.extend_from_slice(&chunk);
        bytes
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for byte in bytes {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }
}
