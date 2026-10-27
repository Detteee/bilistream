//! 表情包图库：admin 喂进来的本地素材。
//!
//! 图库是**本地文件**，不是模型生成、不从网络拉：文件落在
//! `data_dir/stickers/<sha256[..32]>.<ext>`，清单落在 `data_dir/stickers.json`。
//! 模型只拿得到名字（见 `names`），输出的 `[[sticker:名字]]` 只按名字查清单，
//! 永远不拼路径 —— 所以清单里的 `file` 字段必须是本模块写进去的哈希名。
//!
//! 上限（prd R53）：单文件 1 MiB、最多 50 个、总量 20 MiB、名字 ≤12 字。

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
/// 注入提示词的名字最多几个。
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

/// 注入提示词的名字，最多 `PROMPT_NAMES` 个，重复的只留一次。
pub fn names(store: &Store) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in items(store) {
        if !out.contains(&item.name) {
            out.push(item.name);
        }
        if out.len() >= PROMPT_NAMES {
            break;
        }
    }
    out
}

/// 按名字取第一个文件（同名可以有多张，先喂的先用）。
pub fn by_name(store: &Store, name: &str) -> Option<Item> {
    let mut found = items(store).into_iter().filter(|item| item.name == name);
    let first = found.next()?;
    let rest: Vec<Item> = found.collect();
    if rest.is_empty() {
        return Some(first);
    }
    // 同一个名字下放了几张就轮流取，不然「开心」永远只有第一张。
    let mut bytes = [0u8; 8];
    let pick = match getrandom::fill(&mut bytes) {
        Ok(()) => (u64::from_le_bytes(bytes) % (rest.len() as u64 + 1)) as usize,
        // 取不到随机数就退回第一张：不轮换也比不发强。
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

/// 存一张。同名同内容幂等；同名不同内容就是同一个名字下的另一张。
pub fn add(store: &Store, name: &str, bytes: &[u8]) -> Result<Item, Error> {
    let name = check_name(name)?;
    let ext = sniff(bytes).ok_or(Error::Unsupported)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(Error::TooLarge);
    }
    let digest = hex(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref());
    let file = file_for(&digest, ext);
    let existing = items(store);
    if let Some(item) = existing
        .iter()
        .find(|item| item.file == file && item.name == name)
    {
        return Ok(item.clone());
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
    };
    let mut next = existing;
    next.push(item.clone());
    save(store, &next).map_err(Error::Io)?;
    Ok(item)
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
}
