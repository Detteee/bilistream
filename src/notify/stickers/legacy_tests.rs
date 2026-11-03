use super::*;
use crate::storage;

const PNG: &[u8] = b"\x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x0d\x49\x48\x44\x52\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\x0d\x49\x44\x41\x54\x78\x9c\x63\xf8\xcf\xc0\xf0\x1f\x00\x05\x00\x01\xff\x89\x99\x3d\x1d\x00\x00\x00\x00\x49\x45\x4e\x44\xae\x42\x60\x82";

/// 所有用例共用一个进程级 store 目录，清单文件也只有一份：必须串行跑，
/// 否则两个用例的 `save` 会互相覆盖。
fn store() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|error| error.into_inner())
}

fn store_handle() -> std::sync::Arc<Store> {
    storage::global().expect("store")
}

#[test]
fn a_sticker_is_stored_under_its_hash_and_keeps_its_name() {
    let _guard = store();
    let store = store_handle();
    let item = add(&store, "开心", PNG).expect("store");
    assert_eq!(item.name, "开心");
    assert!(item.file.starts_with(&item.sha256[..32]));
    assert_eq!(read(&store, &item.file).expect("read").1, "image/png");
    assert!(names(&store).contains(&"开心".to_string()));
    assert!(remove(&store, &item.file).expect("remove"));
    assert!(by_name(&store, "开心").is_none() || by_name(&store, "开心") != Some(item));
}

#[test]
fn several_images_under_one_name_actually_rotate() {
    let _guard = store();
    let store = store_handle();
    let a = add(&store, "轮换", &png("aaa")).expect("a");
    let b = add(&store, "轮换", &png("bbb")).expect("b");
    let mut seen = std::collections::HashSet::new();
    for _ in 0..200 {
        seen.insert(by_name(&store, "轮换").expect("one").file);
    }
    assert!(seen.contains(&a.file) && seen.contains(&b.file), "{seen:?}");
    remove(&store, &a.file).expect("rm");
    remove(&store, &b.file).expect("rm");
}

#[test]
fn the_same_name_and_bytes_are_idempotent() {
    let _guard = store();
    let store = store_handle();
    let first = add(&store, "无语", PNG).expect("store");
    let before = items(&store).len();
    let again = add(&store, "无语", PNG).expect("store");
    assert_eq!(first, again);
    assert_eq!(items(&store).len(), before);
    remove(&store, &first.file).expect("remove");
}

#[test]
fn only_real_images_are_accepted_and_names_are_checked() {
    let _guard = store();
    let store = store_handle();
    assert!(matches!(
        add(&store, "x", b"<html>"),
        Err(Error::Unsupported)
    ));
    assert!(matches!(add(&store, "", PNG), Err(Error::Name(_))));
    assert!(matches!(
        add(&store, "一二三四五六七八九十十一十二", PNG),
        Err(Error::Name(_))
    ));
    assert!(matches!(add(&store, "a\u{7}", PNG), Err(Error::Name(_))));
    assert_eq!(sniff(b"GIF89a---"), Some("gif"));
    assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 "), Some("webp"));
}

#[test]
fn deleting_an_unknown_file_is_not_an_error() {
    let _guard = store();
    let store = store_handle();
    assert!(!remove(&store, "nope.png").expect("remove"));
    assert!(read(&store, "nope.png").is_none());
    assert!(read(&store, "../../etc/passwd").is_none());
}

fn png(label: &str) -> Vec<u8> {
    let color = ring::digest::digest(&ring::digest::SHA256, label.as_bytes());
    let pixel = image::Rgba([color.as_ref()[0], color.as_ref()[1], color.as_ref()[2], 255]);
    let image = image::RgbaImage::from_pixel(1, 1, pixel);
    let mut buffer = Cursor::new(Vec::new());
    image
        .write_to(&mut buffer, image::ImageFormat::Png)
        .unwrap();
    buffer.into_inner()
}

fn tags(list: &[&str]) -> Vec<String> {
    list.iter().map(|tag| (*tag).to_string()).collect()
}

#[test]
fn tag_rules_trim_dedupe_reject_and_bound() {
    assert_eq!(
        check_tags(&tags(&[" 开心 ", "开心", "", "猫猫"])).expect("合法标签"),
        tags(&["开心", "猫猫"])
    );
    assert!(check_tags(&[]).expect("空标签").is_empty());
    assert!(matches!(
        check_tags(&tags(&["一二三四五六七八九"])),
        Err(Error::Tag(_))
    ));
    assert!(matches!(check_tags(&tags(&["a\u{7}"])), Err(Error::Tag(_))));
    assert!(matches!(
        check_tags(&tags(&["一", "二", "三", "四", "五"])),
        Err(Error::Tag(_))
    ));
}

#[test]
fn a_legacy_manifest_row_without_tags_still_loads() {
    let item: Item =
        serde_json::from_str(r#"{"name":"旧图","file":"abc.png","bytes":1,"sha256":"abc","at":1}"#)
            .expect("旧清单");
    assert!(item.tags.is_empty());
}

#[test]
fn tags_round_trip_and_a_reupload_can_update_them() {
    let _guard = store();
    let store = store_handle();
    let bytes = png("tags-round-trip");
    let first = add_with_tags(&store, "标签往返", &tags(&["开心", "猫猫"]), &bytes).expect("存图");
    assert_eq!(first.tags, tags(&["开心", "猫猫"]));
    assert_eq!(
        items(&store)
            .into_iter()
            .find(|item| item.file == first.file)
            .expect("清单行")
            .tags,
        tags(&["开心", "猫猫"])
    );
    // 同名同内容再传一次：带了标签就更新，没带就保持原标签。
    let updated = add_with_tags(&store, "标签往返", &tags(&["鼓励"]), &bytes).expect("重传");
    assert_eq!(updated.file, first.file);
    assert_eq!(updated.tags, tags(&["鼓励"]));
    let kept = add(&store, "标签往返", &bytes).expect("空标签重传");
    assert_eq!(kept.tags, tags(&["鼓励"]));
    remove(&store, &first.file).expect("清理");
}

#[test]
fn set_tags_edits_one_row_and_unknown_files_are_none() {
    let _guard = store();
    let store = store_handle();
    let item = add(&store, "改标签", &png("tags-edit")).expect("存图");
    let updated = set_tags(&store, &item.file, &tags(&["鼓励", "鼓励", " 猫猫 "]))
        .expect("改标签")
        .expect("存在");
    assert_eq!(updated.tags, tags(&["鼓励", "猫猫"]));
    assert_eq!(
        by_key(&store, "鼓励").map(|found| found.file),
        Some(item.file.clone())
    );
    assert!(set_tags(&store, "nope.png", &tags(&["x"]))
        .expect("未知文件")
        .is_none());
    assert!(matches!(
        set_tags(&store, &item.file, &tags(&["一二三四五六七八九"])),
        Err(Error::Tag(_))
    ));
    // 清空标签是合法的。
    let cleared = set_tags(&store, &item.file, &[])
        .expect("清空")
        .expect("存在");
    assert!(cleared.tags.is_empty());
    remove(&store, &item.file).expect("清理");
}

#[test]
fn by_key_prefers_names_then_rotates_tags() {
    let _guard = store();
    let store = store_handle();
    let named = add(&store, "键名", &png("by-key-name")).expect("名字图");
    let tagged_a =
        add_with_tags(&store, "标签图甲", &tags(&["键标签"]), &png("by-key-a")).expect("甲");
    let tagged_b =
        add_with_tags(&store, "标签图乙", &tags(&["键标签"]), &png("by-key-b")).expect("乙");
    let mut seen = std::collections::HashSet::new();
    for _ in 0..200 {
        seen.insert(by_key(&store, "键标签").expect("标签命中").file);
    }
    assert!(
        seen.contains(&tagged_a.file) && seen.contains(&tagged_b.file),
        "{seen:?}"
    );
    // 名字优先于标签，未知键返回 None。
    assert_eq!(
        by_key(&store, "键名").map(|item| item.file),
        Some(named.file.clone())
    );
    assert!(by_key(&store, "不存在的键").is_none());
    for item in [named, tagged_a, tagged_b] {
        remove(&store, &item.file).expect("清理");
    }
}

#[test]
fn by_key_rotates_items_that_share_a_name() {
    let _guard = store();
    let store = store_handle();
    let a = add(&store, "键轮换", &png("by-key-rot-a")).expect("甲");
    let b = add(&store, "键轮换", &png("by-key-rot-b")).expect("乙");
    let mut seen = std::collections::HashSet::new();
    for _ in 0..200 {
        seen.insert(by_key(&store, "键轮换").expect("命中").file);
    }
    assert!(seen.contains(&a.file) && seen.contains(&b.file), "{seen:?}");
    remove(&store, &a.file).expect("清理");
    remove(&store, &b.file).expect("清理");
}

#[test]
fn names_lists_names_and_tags_in_manifest_order_without_duplicates() {
    let _guard = store();
    let store = store_handle();
    let item = add_with_tags(
        &store,
        "顺序名",
        &tags(&["顺序标签", "顺序名"]),
        &png("names-order"),
    )
    .expect("存图");
    let names = names(&store);
    assert!(names.len() <= PROMPT_NAMES);
    let name_pos = names
        .iter()
        .position(|token| token == "顺序名")
        .expect("名字");
    let tag_pos = names
        .iter()
        .position(|token| token == "顺序标签")
        .expect("标签");
    assert!(name_pos < tag_pos);
    assert_eq!(names.iter().filter(|token| *token == "顺序名").count(), 1);
    assert_eq!(keys(&store), names);
    remove(&store, &item.file).expect("清理");
}
