//! 表情包图库：admin 喂进来的本地素材。
//!
//! 图库是**本地文件**，不是模型生成、不从网络拉：文件落在
//! `data_dir/stickers/<sha256[..32]>.<ext>`，清单落在 `data_dir/stickers.json`。
//! 模型只拿得到名字和标签（见 `names`），输出的 `[[sticker:名字或标签]]` 只按清单
//! 查找，永远不拼路径 —— 所以清单里的 `file` 字段必须是本模块写进去的哈希名。
//!
//! 上限（prd R53）：单文件 1 MiB、最多 50 个、总量 20 MiB、名字 ≤12 字、
//! 每张图最多 4 个标签且每个标签 ≤8 字。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::storage::Store;

/// 单个文件的上限。
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// 图库里最多放几个文件。
pub const MAX_FILES: usize = 50;
/// 图库总量上限。
pub const MAX_TOTAL_BYTES: u64 = 20 * 1024 * 1024;
/// 名字最多几个字。
pub const MAX_NAME_CHARS: usize = 12;
/// 一张图最多几个标签。
pub const MAX_TAGS: usize = 4;
/// 单个标签最多几个字。
pub const MAX_TAG_CHARS: usize = 8;
/// 注入提示词的名字与标签合计最多几个。
pub const PROMPT_NAMES: usize = 20;

const DIR: &str = "stickers";
const MANIFEST: &str = "stickers.json";

/// 清单里的一行。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub name: String,
    /// 磁盘上的文件名，形如 `<hash[..32]>.<ext>`。来自本模块，不接受外部拼接。
    pub file: String,
    pub bytes: u64,
    pub sha256: String,
    pub at: u64,
    /// 面板额外给的检索词：模型写 `[[sticker:标签]]` 也能取到这张图。
    /// 旧清单没有这个字段，反序列化成空表。
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug)]
pub enum Error {
    /// 不是 jpeg / png / gif / webp。
    Unsupported,
    /// 超过单文件上限。
    TooLarge,
    /// 图库满了。
    Full,
    /// 加上这个会超过总量上限。
    Total,
    /// 名字空、太长或带控制字符。
    Name(&'static str),
    /// 标签太多、太长或带控制字符。
    Tag(&'static str),
    Io(io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported => f.write_str("只收 jpeg / png / gif / webp"),
            Self::TooLarge => f.write_str("单个文件不能超过 1 MiB"),
            Self::Full => f.write_str("图库最多 50 个文件"),
            Self::Total => f.write_str("图库总量不能超过 20 MiB"),
            Self::Name(why) => f.write_str(why),
            Self::Tag(why) => f.write_str(why),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl Error {
    /// 面板用的稳定错误码。
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported_type",
            Self::TooLarge => "too_large",
            Self::Full => "gallery_full",
            Self::Total => "gallery_total",
            Self::Name(_) => "invalid_name",
            Self::Tag(_) => "invalid_tag",
            Self::Io(_) => "io",
        }
    }
}

fn dir(store: &Store) -> PathBuf {
    store.data_dir().join(DIR)
}

fn manifest_path(store: &Store) -> PathBuf {
    store.data_dir().join(MANIFEST)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// 清单，按写入顺序；读的时候顺手把磁盘上已经没有的行摘掉。
pub fn items(store: &Store) -> Vec<Item> {
    let Ok(bytes) = fs::read(manifest_path(store)) else {
        return Vec::new();
    };
    let Ok(manifest) = serde_json::from_slice::<Manifest>(&bytes) else {
        return Vec::new();
    };
    let dir = dir(store);
    let mut kept = Vec::with_capacity(manifest.items.len());
    for item in manifest.items {
        if item.file == file_for(&item.sha256, ext_of(&item.file)) && dir.join(&item.file).is_file()
        {
            kept.push(item);
        }
    }
    kept
}

/// 注入提示词的可选词：每张图先名字、后标签，去重并保持清单顺序，最多
/// `PROMPT_NAMES` 个。模型因此既能写名字也能写标签来要图。
pub fn names(store: &Store) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in items(store) {
        for token in std::iter::once(&item.name).chain(item.tags.iter()) {
            if out.iter().any(|seen| seen == token) {
                continue;
            }
            out.push(token.clone());
            if out.len() >= PROMPT_NAMES {
                return out;
            }
        }
    }
    out
}

/// `names` 的别名：给把「名字 + 标签」统称 keys 的调用方。
pub fn keys(store: &Store) -> Vec<String> {
    names(store)
}

/// 按名字取第一个文件（同名可以有多张，先喂的先用）。
pub fn by_name(store: &Store, name: &str) -> Option<Item> {
    pick_rotating(items(store).into_iter().filter(|item| item.name == name))
}

/// 按模型给出的键取图：先当名字查，再当标签查。同名多张时仍按名字轮换；
/// 标签命中多张时每张等概率 —— 否则常用标签永远只发第一张。
pub fn by_key(store: &Store, key: &str) -> Option<Item> {
    let all = items(store);
    if let Some(item) = pick_rotating(all.iter().filter(|item| item.name == key).cloned()) {
        return Some(item);
    }
    pick_rotating(
        all.into_iter()
            .filter(|item| item.tags.iter().any(|tag| tag == key)),
    )
}

/// 同一组候选里随机取一个；取不到随机数就退回第一个：不轮换也比不发强。
fn pick_rotating(mut found: impl Iterator<Item = Item>) -> Option<Item> {
    let first = found.next()?;
    let rest: Vec<Item> = found.collect();
    if rest.is_empty() {
        return Some(first);
    }
    let mut bytes = [0u8; 8];
    let pick = match getrandom::fill(&mut bytes) {
        Ok(()) => (u64::from_le_bytes(bytes) % (rest.len() as u64 + 1)) as usize,
        Err(_) => 0,
    };
    std::iter::once(first).chain(rest).nth(pick)
}

/// 按文件名取文件；名字必须是清单里的哈希名，别的一律当作不存在。
pub fn read(store: &Store, file: &str) -> Option<(Vec<u8>, &'static str)> {
    let item = items(store).into_iter().find(|item| item.file == file)?;
    let bytes = fs::read(dir(store).join(&item.file)).ok()?;
    Some((
        bytes,
        media_type(&item.file).unwrap_or("application/octet-stream"),
    ))
}

/// 存一张，不带标签。
pub fn add(store: &Store, name: &str, bytes: &[u8]) -> Result<Item, Error> {
    add_with_tags(store, name, &[], bytes)
}

/// 存一张并带上标签。同名同内容幂等：再传一次时，带了新标签就更新标签，
/// 没带就保持原标签（旧面板重传不会把人工加的标签抹掉）。
pub fn add_with_tags(
    store: &Store,
    name: &str,
    tags: &[String],
    bytes: &[u8],
) -> Result<Item, Error> {
    let name = check_name(name)?;
    let tags = check_tags(tags)?;
    let ext = sniff(bytes).ok_or(Error::Unsupported)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(Error::TooLarge);
    }
    let digest = hex(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref());
    let file = file_for(&digest, ext);
    let existing = items(store);
    if let Some(index) = existing
        .iter()
        .position(|item| item.file == file && item.name == name)
    {
        let mut item = existing[index].clone();
        if tags.is_empty() {
            return Ok(item);
        }
        item.tags = tags;
        let mut next = existing;
        next[index] = item.clone();
        save(store, &next).map_err(Error::Io)?;
        return Ok(item);
    }
    if existing.len() >= MAX_FILES {
        return Err(Error::Full);
    }
    let total: u64 = existing.iter().map(|item| item.bytes).sum();
    if total + bytes.len() as u64 > MAX_TOTAL_BYTES {
        return Err(Error::Total);
    }
    fs::create_dir_all(dir(store)).map_err(Error::Io)?;
    fs::write(dir(store).join(&file), bytes).map_err(Error::Io)?;
    let item = Item {
        name,
        file,
        bytes: bytes.len() as u64,
        sha256: digest,
        at: now(),
        tags,
    };
    let mut next = existing;
    next.push(item.clone());
    save(store, &next).map_err(Error::Io)?;
    Ok(item)
}

/// 改一张图的标签；`Ok(None)` 表示清单里没有这个文件。
pub fn set_tags(store: &Store, file: &str, tags: &[String]) -> Result<Option<Item>, Error> {
    let mut existing = items(store);
    let Some(index) = existing.iter().position(|item| item.file == file) else {
        return Ok(None);
    };
    let tags = check_tags(tags)?;
    let mut item = existing[index].clone();
    item.tags = tags;
    existing[index] = item.clone();
    save(store, &existing).map_err(Error::Io)?;
    Ok(Some(item))
}

/// 删一张。文件与清单行一起删；删完这个名字没有图了，名字自然消失。
pub fn remove(store: &Store, file: &str) -> Result<bool, Error> {
    let existing = items(store);
    let Some(index) = existing.iter().position(|item| item.file == file) else {
        return Ok(false);
    };
    let item = existing[index].clone();
    let mut next = existing;
    next.remove(index);
    save(store, &next).map_err(Error::Io)?;
    // 同名还有别的图时文件也可能被另一行引用，所以只看文件名。
    if !next.iter().any(|other| other.file == item.file) {
        let _ = fs::remove_file(dir(store).join(&item.file));
    }
    Ok(true)
}

fn save(store: &Store, items: &[Item]) -> io::Result<()> {
    let manifest = Manifest {
        items: items.to_vec(),
    };
    let bytes = serde_json::to_vec_pretty(&manifest)?;
    fs::create_dir_all(dir(store))?;
    let path = manifest_path(store);
    let temp = path.with_extension("json.tmp");
    fs::write(&temp, bytes)?;
    fs::rename(&temp, &path)
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Manifest {
    #[serde(default)]
    items: Vec<Item>,
}

fn check_name(name: &str) -> Result<String, Error> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(Error::Name("名字不能为空"));
    }
    if trimmed.chars().count() > MAX_NAME_CHARS {
        return Err(Error::Name("名字最多 12 个字"));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(Error::Name("名字里不能有控制字符"));
    }
    Ok(trimmed.to_string())
}

/// 标签的规范形：去首尾空白、丢掉空项、去重并保持输入顺序；最多 `MAX_TAGS`
/// 个，每个 ≤`MAX_TAG_CHARS` 字，且不能带控制字符。
fn check_tags(tags: &[String]) -> Result<Vec<String>, Error> {
    let mut out: Vec<String> = Vec::new();
    for tag in tags {
        let tag = tag.trim();
        if tag.is_empty() {
            continue;
        }
        if tag.chars().any(char::is_control) {
            return Err(Error::Tag("标签里不能有控制字符"));
        }
        if tag.chars().count() > MAX_TAG_CHARS {
            return Err(Error::Tag("每个标签最多 8 个字"));
        }
        if !out.iter().any(|seen| seen == tag) {
            out.push(tag.to_string());
        }
    }
    if out.len() > MAX_TAGS {
        return Err(Error::Tag("标签最多 4 个"));
    }
    Ok(out)
}

fn file_for(sha256: &str, ext: &str) -> String {
    format!("{}.{ext}", &sha256[..32.min(sha256.len())])
}

fn ext_of(file: &str) -> &str {
    file.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("")
}

/// 只认这四种：都是 QQ 能当图片直接发的格式，且都不需要转码。
pub fn sniff(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("gif")
    } else if bytes.len() > 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

/// 文件名 → Content-Type。清单里只会有这四种扩展名。
pub fn media_type(file: &str) -> Option<&'static str> {
    match ext_of(file) {
        "png" => Some("image/png"),
        "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

/// 图库目录，给启动期的自检用。
pub fn dir_of(store: &Store) -> &Path {
    store.data_dir()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nnot-really-but-a-header";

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
        let a = add(&store, "轮换", b"\x89PNG\r\n\x1a\naaa").expect("a");
        let b = add(&store, "轮换", b"\x89PNG\r\n\x1a\nbbb").expect("b");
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
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend_from_slice(label.as_bytes());
        bytes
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
        let item: Item = serde_json::from_str(
            r#"{"name":"旧图","file":"abc.png","bytes":1,"sha256":"abc","at":1}"#,
        )
        .expect("旧清单");
        assert!(item.tags.is_empty());
    }

    #[test]
    fn tags_round_trip_and_a_reupload_can_update_them() {
        let _guard = store();
        let store = store_handle();
        let bytes = png("tags-round-trip");
        let first =
            add_with_tags(&store, "标签往返", &tags(&["开心", "猫猫"]), &bytes).expect("存图");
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
}
