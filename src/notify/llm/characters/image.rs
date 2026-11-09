use super::*;
use ::image::imageops::FilterType;
use ::image::{DynamicImage, Rgba, RgbaImage};
use base64::Engine as _;
use tokio::time::{timeout_at, Instant};

const TILE: u32 = 1000;
const GAP: u32 = 4;
const PIXEL_BYTES: usize = 3 * 1024 * 1024;

pub(super) async fn prepare(
    http: &reqwest::Client,
    store: &Arc<Store>,
    plan: &Plan,
    input: Image,
    slots: usize,
    deadline: Instant,
) -> Visual {
    let fallback = || Visual {
        image: input.clone(),
        references: Vec::new(),
        layout: "整张图片为当前输入；没有附带参考像素。".into(),
    };
    let current = plan.guard(Arc::clone(store));
    let available = MAX_REFERENCES.saturating_sub(slots).min(MAX_REFERENCES);
    if available == 0 || plan.exact.is_some() || !current() {
        return fallback();
    }
    let mut references = Vec::new();
    for reference in plan.references.iter().take(available) {
        if Instant::now() >= deadline || !current() {
            break;
        }
        let loaded = match reference {
            Reference::Public {
                character_id,
                reference,
            } => {
                match timeout_at(
                    deadline,
                    super::super::complete::fetch_image_bytes(http, &reference.url, true),
                )
                .await
                {
                    Ok(Some(image))
                        if image.sha256.as_deref() == Some(&reference.sha256)
                            && matches!(image.image.picture, Picture::Still) =>
                    {
                        Some((character_id.clone(), image.image))
                    }
                    _ => None,
                }
            }
            Reference::Gallery {
                character_id,
                file,
                sha256,
            } => {
                let store = Arc::clone(store);
                let file = file.clone();
                let sha256 = sha256.clone();
                let bytes = timeout_at(
                    deadline,
                    tokio::task::spawn_blocking(move || {
                        stickers::read(&store, &file)
                            .filter(|(bytes, _)| fingerprint(bytes) == sha256)
                            .map(|(bytes, _)| bytes)
                    }),
                )
                .await
                .ok()
                .and_then(Result::ok)
                .flatten();
                match bytes {
                    Some(bytes) => crate::notify::media::run_admitted_until(
                        deadline,
                        std::future::pending(),
                        move || super::super::picture::prepare(&bytes),
                    )
                    .await
                    .ok()
                    .flatten()
                    .filter(|image| matches!(image.picture, Picture::Still))
                    .map(|image| (character_id.clone(), image)),
                    None => None,
                }
            }
        };
        if !current() {
            return fallback();
        }
        if let Some(reference) = loaded {
            references.push(reference);
        }
    }
    if references.is_empty() {
        return fallback();
    }
    let ids: Vec<_> = references.iter().map(|(id, _)| id.clone()).collect();
    let original = input.clone();
    let result =
        crate::notify::media::run_admitted_until(deadline, std::future::pending(), move || {
            combine(
                original,
                references.into_iter().map(|(_, image)| image).collect(),
            )
        })
        .await
        .ok()
        .flatten();
    if !current() {
        return fallback();
    }
    match result {
        Some(image) => Visual {
            image,
            layout: format!(
                "拼图按左上、右上、左下、右下顺序：第1格是当前输入（内含的采样顺序保持原样）；{}。参考格不是当前输入中出现的人物，未用格为空白。",
                ids.iter()
                    .enumerate()
                    .map(|(index, id)| format!("第{}格是角色{}的真实参考图", index + 2, id))
                    .collect::<Vec<_>>()
                    .join("；")
            ),
            references: ids,
        },
        None => fallback(),
    }
}

fn combine(input: Image, references: Vec<Image>) -> Option<Image> {
    if references.is_empty() || references.len() > 3 {
        return None;
    }
    let picture = input.picture;
    let mut all = vec![input];
    all.extend(references);
    let mut canvas =
        RgbaImage::from_pixel(2 * TILE + GAP, 2 * TILE + GAP, Rgba([255, 255, 255, 255]));
    for (index, image) in all.into_iter().enumerate() {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(image.base64)
            .ok()?;
        if bytes.len() > PIXEL_BYTES {
            return None;
        }
        let decoded = crate::notify::media::decode_rgba(&bytes)?;
        let thumb = DynamicImage::ImageRgba8(decoded)
            .resize(TILE, TILE, FilterType::Triangle)
            .to_rgba8();
        let left = (index % 2) as u32 * (TILE + GAP) + (TILE - thumb.width()) / 2;
        let top = (index / 2) as u32 * (TILE + GAP) + (TILE - thumb.height()) / 2;
        ::image::imageops::overlay(&mut canvas, &thumb, i64::from(left), i64::from(top));
    }
    let mut bytes = Vec::new();
    ::image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 85)
        .encode_image(&DynamicImage::ImageRgba8(canvas).to_rgb8())
        .ok()?;
    if bytes.len() > PIXEL_BYTES {
        return None;
    }
    Some(Image {
        media_type: "image/jpeg",
        base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        picture,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn solid(red: u8, green: u8, blue: u8) -> Image {
        let mut bytes = std::io::Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(RgbaImage::from_pixel(10, 10, Rgba([red, green, blue, 255])))
            .write_to(&mut bytes, ::image::ImageFormat::Png)
            .unwrap();
        Image {
            media_type: "image/png",
            base64: base64::engine::general_purpose::STANDARD.encode(bytes.into_inner()),
            picture: Picture::Still,
        }
    }

    #[test]
    fn comparison_sheet_has_input_first_and_real_reference_pixels_with_one_body_limit() {
        let result = combine(solid(255, 0, 0), vec![solid(0, 0, 255)]).unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(result.base64)
            .unwrap();
        assert!(bytes.len() <= PIXEL_BYTES);
        let image = crate::notify::media::decode_rgba(&bytes).unwrap();
        assert!(image.get_pixel(500, 500)[0] > 240);
        assert!(image.get_pixel(1504, 500)[2] > 240);
        assert!(image.get_pixel(500, 1504)[0] > 240 && image.get_pixel(500, 1504)[2] > 240);
        assert_eq!(result.picture, Picture::Still);
    }
}
