use super::*;
use image::codecs::gif::GifEncoder;
use image::{Delay as FrameDelay, Frame, Rgb, RgbImage};
use std::time::Duration;

const ANIMATIONS: [(&str, &[u8], &[usize]); 8] = [
    (
        "uniform6.gif",
        include_bytes!("fixtures/uniform6.gif"),
        &[0, 2, 4, 5],
    ),
    (
        "uniform6.webp",
        include_bytes!("fixtures/uniform6.webp"),
        &[0, 2, 4, 5],
    ),
    (
        "uniform26.gif",
        include_bytes!("fixtures/uniform26.gif"),
        &[0, 8, 17, 25],
    ),
    (
        "uniform26.webp",
        include_bytes!("fixtures/uniform26.webp"),
        &[0, 8, 17, 25],
    ),
    (
        "zero6.gif",
        include_bytes!("fixtures/zero6.gif"),
        &[0, 2, 4, 5],
    ),
    (
        "zero6.webp",
        include_bytes!("fixtures/zero6.webp"),
        &[0, 2, 4, 5],
    ),
    (
        "uneven6.gif",
        include_bytes!("fixtures/uneven6.gif"),
        &[0, 4, 5],
    ),
    (
        "uneven6.webp",
        include_bytes!("fixtures/uneven6.webp"),
        &[0, 4, 5],
    ),
];

fn selected_pixels(image: &Image) -> Vec<usize> {
    let pixels = decoded(image).into_rgb8();
    (0..4)
        .filter_map(|slot| {
            let x = GAP + (slot % 2) * (THUMB + GAP) + THUMB / 2;
            let y = GAP + (slot / 2) * (THUMB + GAP) + THUMB / 2;
            if y >= pixels.height() {
                return None;
            }
            let pixel = pixels.get_pixel(x, y).0;
            if pixel.iter().all(|value| *value > 245) {
                return None;
            }
            assert!(
                pixel[1].abs_diff(40) <= 3 && pixel[2].abs_diff(160) <= 3,
                "{pixel:?}"
            );
            Some(((f64::from(pixel[0]) - 10.0) / 8.0).round() as usize)
        })
        .collect()
}

#[test]
fn time_sampling_keeps_both_endpoints_and_the_active_display_intervals() {
    for (name, bytes, expected) in ANIMATIONS {
        let image = prepare(bytes).expect(name);
        assert_eq!(selected_pixels(&image), expected, "{name}");
        let Picture::Animation(info) = image.picture else {
            panic!("{name}")
        };
        let samples = &info.samples[..usize::from(info.sample_count)];
        assert_eq!(
            samples
                .iter()
                .map(|sample| sample.index as usize)
                .collect::<Vec<_>>(),
            expected
        );
        let count = if name.contains("26") { 26 } else { 6 };
        assert_eq!(info.scanned_frames, count);
        assert_eq!(info.end, AnimationEnd::Complete);
        assert_eq!(info.zero_delay_normalized, name.starts_with("zero"));
        assert_eq!(samples[0].start_ns, 0);
        assert_eq!(samples.last().unwrap().end_ns, info.observed_ns);
        assert_eq!(
            info.observed_ns,
            if name.starts_with("uneven") {
                1_140_000_000
            } else {
                u64::from(count) * 100_000_000
            }
        );
        if name.starts_with("uneven") {
            assert_eq!(
                (samples[1].start_ns, samples[1].end_ns),
                (130_000_000, 1_130_000_000)
            );
        }
    }
}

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
            let image = image::RgbaImage::from_pixel(64, 48, image::Rgba([shade, 80, 160, 255]));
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
    assert!(matches!(image.picture, Picture::Animation(_)));
    let picture = decoded(&image);
    assert_eq!(picture.width(), 2 * THUMB + 3 * GAP);
    assert_eq!(picture.height(), 2 * THUMB + 3 * GAP);
}

#[test]
fn single_frame_gif_and_webp_are_still_images() {
    for bytes in [
        include_bytes!("fixtures/uniform1.gif").as_slice(),
        include_bytes!("fixtures/uniform1.webp").as_slice(),
    ] {
        let image = prepare(bytes).expect("prepared");
        assert_eq!(image.picture, Picture::Still);
        assert_eq!(image.base64, encode(bytes));
    }
}

#[test]
fn two_frame_gif_and_webp_keep_both_distinct_frames() {
    for bytes in [
        include_bytes!("fixtures/uniform2.gif").as_slice(),
        include_bytes!("fixtures/uniform2.webp").as_slice(),
    ] {
        let image = prepare(bytes).expect("prepared");
        assert_eq!(selected_pixels(&image), [0, 1]);
        let Picture::Animation(info) = image.picture else {
            panic!("animation")
        };
        assert_eq!(info.sample_count, 2);
        assert_eq!(info.end, AnimationEnd::Complete);
    }
}

#[test]
fn normalized_timing_preserves_positive_submillisecond_delays() {
    assert_eq!(
        delay_ns(FrameDelay::from_numer_denom_ms(0, 1)),
        (100_000_000, true)
    );
    assert_eq!(
        delay_ns(FrameDelay::from_numer_denom_ms(10, 1)),
        (10_000_000, false)
    );
    assert_eq!(
        delay_ns(FrameDelay::from_numer_denom_ms(1, 2)),
        (500_000, false)
    );
}

#[test]
fn corrupt_tails_retain_only_a_labelled_prefix_and_never_pass_through() {
    for bytes in [
        include_bytes!("fixtures/corrupt6.gif").as_slice(),
        include_bytes!("fixtures/corrupt6.webp").as_slice(),
    ] {
        let image = prepare(bytes).expect("valid prefix");
        let Picture::Animation(info) = image.picture else {
            panic!("corrupt animation is not still")
        };
        assert_eq!(info.end, AnimationEnd::DecodeError);
        assert_eq!(info.scanned_frames, 5);
        assert_eq!(info.observed_ns, 500_000_000);
        assert_eq!(selected_pixels(&image), [0, 1, 3, 4]);
        assert_eq!(image.media_type, "image/jpeg");
        assert!(image.picture.note().unwrap().contains("原动画结尾未知"));
    }
    let mut invalid = include_bytes!("fixtures/corrupt6.webp").to_vec();
    let first = invalid
        .windows(4)
        .position(|chunk| chunk == b"VP8L")
        .unwrap();
    invalid[first + 8] = 0;
    assert!(prepare(&invalid).is_none());
}

#[test]
fn work_limits_stop_before_requesting_another_frame_even_at_exact_eof() {
    assert_eq!(frame_limit(64, 48), MAX_FRAMES);
    assert_eq!(frame_limit(2048, 2048), 30);
    assert_eq!(frame_limit(8000, 4000), 4);
    for (format, bytes) in [
        (
            Format::Gif,
            include_bytes!("fixtures/uniform6.gif").as_slice(),
        ),
        (
            Format::Webp,
            include_bytes!("fixtures/uniform6.webp").as_slice(),
        ),
    ] {
        for limit in [1, 4, 6] {
            let mut calls = 0;
            let mut source = frames(bytes, format).unwrap();
            let source = std::iter::from_fn(|| {
                calls += 1;
                source.next()
            });
            let timeline = scan(source, limit);
            assert_eq!(calls, limit);
            let info = timeline.select().unwrap();
            assert_eq!(info.end, AnimationEnd::WorkLimit);
            assert_eq!(info.scanned_frames as usize, limit);
            assert_eq!(
                info.samples[usize::from(info.sample_count) - 1].index as usize,
                limit - 1
            );
            let picks = collect_selected(frames(bytes, format).unwrap(), &info).unwrap();
            let last = picks.last().unwrap().get_pixel(32, 24).0;
            let expected = [10 + (limit as u8 - 1) * 8, 40, 160, 255];
            assert!(
                last.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 3),
                "{last:?} != {expected:?}"
            );
        }
    }
}

#[test]
fn second_pass_failure_cannot_publish_complete_metadata() {
    let bytes = include_bytes!("fixtures/uniform6.gif");
    let info = scan(frames(bytes, Format::Gif).unwrap(), MAX_FRAMES)
        .select()
        .unwrap();
    assert_eq!(info.end, AnimationEnd::Complete);
    assert!(collect_selected(
        frames(include_bytes!("fixtures/corrupt6.gif"), Format::Gif).unwrap(),
        &info
    )
    .is_none());
    assert!(collect_selected(frames(bytes, Format::Gif).unwrap().take(5), &info).is_none());
}

#[test]
fn transparent_disposed_frames_have_no_ghosts_and_composite_on_white() {
    for bytes in [
        include_bytes!("fixtures/disposal3.gif").as_slice(),
        include_bytes!("fixtures/disposal3.webp").as_slice(),
    ] {
        let image = prepare(bytes).unwrap();
        let Picture::Animation(info) = image.picture else {
            panic!("animation")
        };
        assert_eq!(info.sample_count, 3);
        let pixels = decoded(&image).into_rgb8();
        for (slot, color) in [[240u8, 10, 10], [10, 10, 240], [10, 240, 10]]
            .into_iter()
            .enumerate()
        {
            let x = GAP + (slot as u32 % 2) * (THUMB + GAP) + (THUMB - 64) / 2;
            let y = GAP + (slot as u32 / 2) * (THUMB + GAP) + (THUMB - 48) / 2 + 24;
            for cell in 0..3 {
                let actual = pixels.get_pixel(x + 14 + cell * 16, y).0;
                let expected = if cell as usize == slot {
                    color
                } else {
                    [255; 3]
                };
                assert!(
                    actual
                        .iter()
                        .zip(expected)
                        .all(|(a, b)| a.abs_diff(b) <= 12),
                    "slot={slot}, cell={cell}, {actual:?} != {expected:?}"
                );
            }
        }
    }
}

#[test]
fn a_final_reversal_remains_visible_after_twenty_six_frames() {
    let mut bytes = Vec::new();
    {
        let mut encoder = GifEncoder::new(&mut bytes);
        for index in 0..26 {
            let color = if index == 25 {
                [240, 10, 10, 255]
            } else {
                [10, 160, index * 8, 255]
            };
            encoder
                .encode_frame(Frame::from_parts(
                    RgbaImage::from_pixel(64, 48, Rgba(color)),
                    0,
                    0,
                    FrameDelay::from_numer_denom_ms(100, 1),
                ))
                .unwrap();
        }
    }
    let image = prepare(&bytes).unwrap();
    let pixels = decoded(&image).into_rgb8();
    let last = pixels
        .get_pixel(GAP * 2 + THUMB + THUMB / 2, GAP * 2 + THUMB + THUMB / 2)
        .0;
    assert!(last[0] > 230 && last[1] < 20 && last[2] < 20, "{last:?}");
}

#[test]
#[ignore = "manual bounded animation decode timing"]
fn animation_decode_workload_timing() {
    for (width, height, count) in [(64, 48, 26), (640, 480, 26), (2048, 2048, 4)] {
        let mut bytes = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut bytes);
            for index in 0..count {
                encoder
                    .encode_frame(Frame::from_parts(
                        RgbaImage::from_pixel(width, height, Rgba([index * 8, 40, 160, 255])),
                        0,
                        0,
                        FrameDelay::from_numer_denom_ms(100, 1),
                    ))
                    .unwrap();
            }
        }
        let started = std::time::Instant::now();
        let image = prepare(&bytes).unwrap();
        let Picture::Animation(info) = image.picture else {
            panic!("animation")
        };
        eprintln!(
            "{width}x{height}, {count} frames, {} pixels/pass, {} samples, {:?}",
            u64::from(width) * u64::from(height) * u64::from(info.scanned_frames),
            info.sample_count,
            started.elapsed()
        );
        assert_eq!(info.end, AnimationEnd::Complete);
    }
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
