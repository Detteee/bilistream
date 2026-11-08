//! Knowledge-pack ZIP bounds and staged publication. Members stream to disk
//! through a fixed buffer; the old pack survives failed validation/extraction.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use zip::ZipArchive;

use super::{Error, PackManifest, PackSummary, Store, MANIFEST, MAX_PACK_ARCHIVE_BYTES};

const WORK_DIR: &str = ".knowledge-pack-install";
const BUFFER_BYTES: usize = 64 * 1024;
// The HTTP admission rejects busy callers before buffering. This lock also
// serializes direct synchronous callers and publication/recovery decisions.
static INSTALL: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy)]
pub(super) struct Limits {
    pub manifest: u64,
    pub member: u64,
    pub expanded: u64,
    pub entries: usize,
}

impl Limits {
    // Same manifest/count/expansion envelope as the sticker ZIP reader. The
    // formats retain their own publication and manifest contracts.
    pub const DEFAULT: Self = Self {
        manifest: 1024 * 1024,
        member: MAX_PACK_ARCHIVE_BYTES as u64,
        expanded: 128 * 1024 * 1024,
        entries: 5000,
    };
}

struct Entry {
    index: usize,
    path: String,
    directory: bool,
    bytes: u64,
}

fn io(error: std::io::Error) -> Error {
    Error::Io(error.to_string())
}

fn zip_error(_: zip::result::ZipError) -> Error {
    Error::BadManifest("ZIP 无法读取或已损坏".into())
}

fn zip_read_error(_: std::io::Error) -> Error {
    // The archive source is an in-memory Cursor. CRC/decompression/read errors
    // describe the supplied ZIP; only staging-file writes are server I/O errors.
    Error::BadManifest("ZIP 无法读取或已损坏".into())
}

fn read_limited(
    reader: impl Read,
    limit: u64,
    kind: &'static str,
    read_error: fn(std::io::Error) -> Error,
) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    reader
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(read_error)?;
    if bytes.len() as u64 > limit {
        return Err(Error::Capacity(kind));
    }
    Ok(bytes)
}

pub(super) fn read_manifest_file(path: &Path) -> Result<Vec<u8>, Error> {
    let file = File::open(path).map_err(io)?;
    if file.metadata().map_err(io)?.len() > Limits::DEFAULT.manifest {
        return Err(Error::Capacity("manifest"));
    }
    read_limited(file, Limits::DEFAULT.manifest, "manifest", io)
}

fn relative(raw: &str) -> Result<String, Error> {
    let raw = raw.replace('\\', "/");
    if raw.starts_with('/') || raw.contains([':', '\0']) {
        return Err(Error::BadPath);
    }
    let path = super::safe_rel_path(raw.trim_end_matches('/'))?;
    Ok(path.to_string_lossy().replace('\\', "/"))
}

/// The ZIP reader reserves its index before exposing `len()`. Resolve and bound
/// the terminal footer; `ArchiveReader` prevents fallback to an unchecked one.
fn preflight_entry_count(
    bytes: &[u8],
    limit: usize,
) -> Result<(zip::read::Config, usize, usize), Error> {
    fn number(bytes: &[u8], at: usize, width: usize) -> Option<u64> {
        let raw = bytes.get(at..at.checked_add(width)?)?;
        Some(
            raw.iter()
                .enumerate()
                .fold(0, |n, (i, byte)| n | (u64::from(*byte) << (8 * i))),
        )
    }
    let invalid = || Error::BadManifest("ZIP 目录记录无效或不明确".into());
    let terminal = bytes
        .windows(4)
        .enumerate()
        .rev()
        .find_map(|(at, signature)| {
            (signature == b"PK\x05\x06"
                && at
                    .checked_add(22)?
                    .checked_add(number(bytes, at + 20, 2)? as usize)?
                    == bytes.len())
            .then_some(at)
        })
        .ok_or_else(invalid)?;
    let footer = &bytes[terminal..];
    for at in [8, 10] {
        let count = number(footer, at, 2).ok_or_else(invalid)?;
        if count != u64::from(u16::MAX) && count > limit as u64 {
            return Err(Error::Capacity("entry_count"));
        }
    }
    let locator = terminal
        .checked_sub(20)
        .filter(|at| bytes[*at..].starts_with(b"PK\x06\x07"));
    let (archive_offset, count) = if let Some(locator) = locator {
        let relative = number(bytes, locator + 8, 8).ok_or_else(invalid)?;
        let zip64 = bytes[..locator]
            .windows(4)
            .enumerate()
            .rev()
            .find_map(|(at, signature)| {
                (signature == b"PK\x06\x06"
                    && number(bytes, at + 4, 8)?.checked_add(12)? == (locator - at) as u64)
                    .then_some(at)
            })
            .ok_or_else(invalid)?;
        let offset = (zip64 as u64).checked_sub(relative).ok_or_else(invalid)?;
        let on_disk = number(bytes, zip64 + 24, 8).ok_or_else(invalid)?;
        let total = number(bytes, zip64 + 32, 8).ok_or_else(invalid)?;
        if on_disk != total {
            return Err(invalid());
        }
        (offset, total)
    } else {
        let size = number(footer, 12, 4).ok_or_else(invalid)?;
        let relative = number(footer, 16, 4).ok_or_else(invalid)?;
        let offset = (terminal as u64)
            .checked_sub(size)
            .and_then(|start| start.checked_sub(relative))
            .ok_or_else(invalid)?;
        let on_disk = number(footer, 8, 2).ok_or_else(invalid)?;
        let total = number(footer, 10, 2).ok_or_else(invalid)?;
        if on_disk != total {
            return Err(invalid());
        }
        (offset, total)
    };
    if count > limit as u64 {
        return Err(Error::Capacity("entry_count"));
    }
    Ok((
        zip::read::Config {
            archive_offset: zip::read::ArchiveOffset::Known(archive_offset),
        },
        count as usize,
        terminal,
    ))
}

/// During metadata construction zip may seek an earlier EOCD after failing to
/// parse the real directory, then reserve from that unchecked footer. Stop at
/// that boundary, not by rejecting signature bytes inside valid member data.
/// Archive comments are irrelevant to installation: the metadata view ends at
/// the real footer and presents its comment length as zero, so comment contents
/// cannot be mistaken for another footer. After construction all reads use the
/// original bytes, including exact member payloads and CRCs.
struct ArchiveReader<'a> {
    cursor: Cursor<&'a [u8]>,
    terminal: usize,
    metadata: &'a Cell<bool>,
    selected: bool,
}

impl Read for ArchiveReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if !self.metadata.get() {
            return self.cursor.read(buffer);
        }
        let position = usize::try_from(self.cursor.position()).unwrap_or(usize::MAX);
        let bytes = self.cursor.get_ref();
        let tail = bytes[..self.terminal + 22].get(position..).unwrap_or(&[]);
        let count = tail.len().min(buffer.len());
        buffer[..count].copy_from_slice(&tail[..count]);
        for offset in [self.terminal + 20, self.terminal + 21] {
            if let Some(index) = offset.checked_sub(position).filter(|index| *index < count) {
                buffer[index] = 0;
            }
        }
        self.cursor
            .set_position(self.cursor.position() + count as u64);
        Ok(count)
    }
}

impl Seek for ArchiveReader<'_> {
    fn seek(&mut self, from: SeekFrom) -> std::io::Result<u64> {
        if !self.metadata.get() {
            return self.cursor.seek(from);
        }
        let from = match from {
            SeekFrom::End(offset) => {
                let position = (self.terminal as u64 + 22)
                    .checked_add_signed(offset)
                    .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
                SeekFrom::Start(position)
            }
            from => from,
        };
        let position = self.cursor.seek(from)?;
        if position == self.terminal as u64 {
            self.selected = true;
        } else if self.selected && matches!(from, SeekFrom::Start(_)) {
            let earlier_footer = usize::try_from(position)
                .ok()
                .filter(|at| *at < self.terminal)
                .and_then(|at| self.cursor.get_ref().get(at..))
                .is_some_and(|tail| tail.starts_with(b"PK\x05\x06"));
            if earlier_footer {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "ZIP directory cannot fall back to an unchecked footer",
                ));
            }
        }
        Ok(position)
    }
}

fn entries<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    limits: Limits,
) -> Result<Vec<Entry>, Error> {
    if archive.is_empty() {
        return Err(Error::BadManifest("知识包 ZIP 为空".into()));
    }
    if archive.len() > limits.entries {
        return Err(Error::Capacity("entry_count"));
    }
    let mut entries = Vec::with_capacity(archive.len());
    let mut names = BTreeSet::new();
    let mut files = BTreeSet::new();
    let mut expanded = 0u64;
    for index in 0..archive.len() {
        let file = archive.by_index(index).map_err(zip_error)?;
        let path = relative(file.name())?;
        if file.enclosed_name().is_none()
            || file
                .unix_mode()
                .is_some_and(|mode| mode & 0o170000 == 0o120000)
        {
            return Err(Error::BadPath);
        }
        if file.size() > limits.member {
            return Err(Error::Capacity("entry"));
        }
        expanded = expanded
            .checked_add(file.size())
            .ok_or(Error::Capacity("expanded_total"))?;
        if expanded > limits.expanded {
            return Err(Error::Capacity("expanded_total"));
        }
        // Detect normalized/case collisions consistently on Windows and Unix.
        let key = path.to_lowercase();
        if !names.insert(key.clone()) {
            return Err(Error::BadManifest("ZIP 中的路径重复".into()));
        }
        if !file.is_dir() {
            files.insert(key);
        }
        entries.push(Entry {
            index,
            path,
            directory: file.is_dir(),
            bytes: file.size(),
        });
    }
    for name in &names {
        let mut parent = name.as_str();
        while let Some((prefix, _)) = parent.rsplit_once('/') {
            if files.contains(prefix) {
                return Err(Error::BadManifest("ZIP 文件和目录路径冲突".into()));
            }
            parent = prefix;
        }
    }
    Ok(entries)
}

fn copy_limited(reader: impl Read, mut writer: impl Write, limit: u64) -> Result<u64, Error> {
    let mut input = reader.take(limit + 1);
    let mut buffer = [0u8; BUFFER_BYTES];
    let mut written = 0u64;
    loop {
        let n = input.read(&mut buffer).map_err(zip_read_error)?;
        if n == 0 {
            return Ok(written);
        }
        written += n as u64;
        if written > limit {
            return Err(Error::Capacity("expanded_entry"));
        }
        writer.write_all(&buffer[..n]).map_err(io)?;
    }
}

/// Stage and backup are siblings of the installed-pack root, never listable
/// packs. The small target journal survives a crash between the two renames.
struct Workspace {
    path: PathBuf,
    root: PathBuf,
}

impl Drop for Workspace {
    fn drop(&mut self) {
        // Also repair an error after old→backup but before stage→target. If
        // repair itself fails, keep the journal/backup for the next public read.
        let _ = recover(&self.root, &self.path);
    }
}

#[cfg(unix)]
fn sync_dir(path: &Path) -> Result<(), Error> {
    File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(io)
}

#[cfg(not(unix))]
fn sync_dir(_path: &Path) -> Result<(), Error> {
    Ok(())
}

fn recover(root: &Path, work: &Path) -> Result<(), Error> {
    if !work.exists() {
        return Ok(());
    }
    let old = work.join("old");
    if old.exists() {
        let target = read_limited(
            File::open(work.join("target")).map_err(io)?,
            128,
            "target",
            io,
        )?;
        let id = std::str::from_utf8(&target).map_err(|_| Error::BadPath)?;
        if super::sanitize_pack_id(id)? != id {
            return Err(Error::BadPath);
        }
        let target = root.join(id);
        if target.exists() {
            // stage→target succeeded: the new complete pack wins.
            fs::remove_dir_all(old).map_err(io)?;
        } else {
            // old→backup succeeded but stage→target did not: restore the old pack.
            fs::rename(old, target).map_err(io)?;
            sync_dir(root)?;
        }
    }
    fs::remove_dir_all(work).map_err(io)
}

pub(super) fn read_guard(store: &Store) -> Result<MutexGuard<'static, ()>, Error> {
    let guard = INSTALL.lock().unwrap_or_else(|error| error.into_inner());
    recover(&super::packs_root(store), &store.data_dir().join(WORK_DIR))?;
    Ok(guard)
}

pub(super) fn install(
    store: &Store,
    bytes: &[u8],
    overwrite: bool,
    limits: Limits,
) -> Result<PackSummary, Error> {
    if bytes.len() > MAX_PACK_ARCHIVE_BYTES {
        return Err(Error::Capacity("archive"));
    }
    let _publication = read_guard(store)?;
    let root = super::packs_root(store);
    let work = store.data_dir().join(WORK_DIR);
    fs::create_dir_all(&root).map_err(io)?;
    let (config, count, terminal) = preflight_entry_count(bytes, limits.entries)?;
    let metadata = Cell::new(true);
    let reader = ArchiveReader {
        cursor: Cursor::new(bytes),
        terminal,
        metadata: &metadata,
        selected: false,
    };
    let mut archive = ZipArchive::with_config(config, reader).map_err(zip_error)?;
    metadata.set(false);
    if archive.len() != count {
        return Err(Error::BadManifest("ZIP 条目数量不符或路径重复".into()));
    }
    let entries = entries(&mut archive, limits)?;
    let manifest_entry = entries
        .iter()
        .filter(|entry| !entry.directory)
        .filter(|entry| {
            entry.path == MANIFEST
                || entry
                    .path
                    .split_once('/')
                    .is_some_and(|(_, rest)| rest == MANIFEST)
        })
        .min_by_key(|entry| entry.path.matches('/').count())
        .ok_or_else(|| Error::BadManifest("ZIP 内缺少 manifest.json".into()))?;
    if manifest_entry.bytes > limits.manifest {
        return Err(Error::Capacity("manifest"));
    }
    let manifest_bytes = read_limited(
        archive.by_index(manifest_entry.index).map_err(zip_error)?,
        limits.manifest,
        "manifest",
        zip_read_error,
    )?;
    if manifest_bytes.len() as u64 != manifest_entry.bytes {
        return Err(Error::BadManifest("ZIP 条目长度与声明不符".into()));
    }
    let mut manifest: PackManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|error| Error::BadManifest(error.to_string()))?;
    if manifest.files.len() > limits.entries {
        return Err(Error::Capacity("entry_count"));
    }
    for member in &manifest.files {
        relative(&member.path)?;
    }
    let prefix = manifest_entry.path.strip_suffix(MANIFEST).unwrap_or("");
    let desired = if !manifest.id.trim().is_empty() {
        manifest.id.trim()
    } else if !manifest.name.trim().is_empty() {
        manifest.name.trim()
    } else if !prefix.is_empty() {
        prefix.trim_end_matches('/')
    } else {
        "pack"
    };
    let id = if overwrite {
        super::sanitize_pack_id(desired)?
    } else {
        super::unique_dir_id(&root, desired)?
    };
    manifest = manifest.normalize(&id);
    manifest.id.clone_from(&id);
    let encoded = serde_json::to_vec_pretty(&manifest)
        .map_err(|error| Error::BadManifest(error.to_string()))?;
    if encoded.len() as u64 > limits.manifest {
        return Err(Error::Capacity("manifest"));
    }
    let workspace = Workspace {
        path: work,
        root: root.clone(),
    };
    let stage = workspace.path.join("stage");
    fs::create_dir_all(&stage).map_err(io)?;
    let mut expanded = 0u64;
    for entry in &entries {
        let Some(rel) = entry
            .path
            .strip_prefix(prefix)
            .filter(|rel| !rel.is_empty())
        else {
            continue;
        };
        let output = stage.join(rel);
        if entry.directory {
            fs::create_dir_all(output).map_err(io)?;
            continue;
        }
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent).map_err(io)?;
        }
        let mut file = File::create(&output).map_err(io)?;
        let max = limits.member.min(limits.expanded.saturating_sub(expanded));
        expanded += if rel == MANIFEST {
            if encoded.len() as u64 > max {
                return Err(Error::Capacity("expanded_total"));
            }
            file.write_all(&encoded).map_err(io)?;
            encoded.len() as u64
        } else {
            let copied = copy_limited(
                archive.by_index(entry.index).map_err(zip_error)?,
                &mut file,
                max,
            )?;
            if copied != entry.bytes {
                return Err(Error::BadManifest("ZIP 条目长度与声明不符".into()));
            }
            copied
        };
        file.sync_all().map_err(io)?;
        // Persist nested directory entries as well as file contents before the
        // stage can replace a known-good pack.
        let mut parent = output.parent();
        while let Some(directory) = parent.filter(|path| path.starts_with(&stage)) {
            sync_dir(directory)?;
            parent = directory.parent();
        }
    }
    sync_dir(&stage)?;
    super::export::validate_directory(&stage, &manifest)?;
    let target = root.join(&id);
    let mut journal = File::create(workspace.path.join("target")).map_err(io)?;
    journal.write_all(id.as_bytes()).map_err(io)?;
    journal.sync_all().map_err(io)?;
    sync_dir(&workspace.path)?;
    sync_dir(store.data_dir())?;
    if target.exists() {
        fs::rename(&target, workspace.path.join("old")).map_err(io)?;
        sync_dir(&root)?;
        sync_dir(&workspace.path)?;
    }
    if let Err(error) = fs::rename(&stage, &target) {
        // Recovery either restores old now or leaves its journal for next install.
        let _ = recover(&root, &workspace.path);
        return Err(io(error));
    }
    sync_dir(&root)?;
    // A complete new target is now published. Cleanup is retried by Drop and by
    // the next public read; a stale backup is not a failed installation.
    tracing::info!(pack_id = %id, overwrite, "packs.install_ok");
    Ok(super::summary_from_manifest(&target, manifest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::test_support::TestStore;

    fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
        archive_with(files, zip::CompressionMethod::Deflated)
    }

    fn archive_with(files: &[(&str, &[u8])], method: zip::CompressionMethod) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in files {
            writer
                .start_file(
                    *name,
                    zip::write::SimpleFileOptions::default().compression_method(method),
                )
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    const MANIFEST_BYTES: &[u8] =
        br#"{"id":"bounded","files":[{"path":"note.md","uploadable":true}]}"#;

    #[test]
    fn bounded_stream_stops_before_writing_excess_even_without_a_declared_size() {
        let mut output = Vec::new();
        assert!(matches!(
            copy_limited(std::io::repeat(b'x').take(1000), &mut output, 64),
            Err(Error::Capacity(_))
        ));
        assert!(output.len() <= 64);
        assert_eq!(
            copy_limited(&b"complete"[..], &mut Vec::new(), 8).unwrap(),
            8
        );
    }

    fn zip64(bytes: Vec<u8>) -> Vec<u8> {
        let offset = bytes.len() - 22;
        let mut footer = bytes[offset..].to_vec();
        let entries = u16::from_le_bytes(footer[10..12].try_into().unwrap()) as u64;
        let size = u32::from_le_bytes(footer[12..16].try_into().unwrap()) as u64;
        let start = u32::from_le_bytes(footer[16..20].try_into().unwrap()) as u64;
        let mut result = bytes[..offset].to_vec();
        result.extend_from_slice(b"PK\x06\x06");
        result.extend_from_slice(&44u64.to_le_bytes());
        result.extend_from_slice(&45u16.to_le_bytes());
        result.extend_from_slice(&45u16.to_le_bytes());
        result.extend_from_slice(&[0; 8]);
        for value in [entries, entries, size, start] {
            result.extend_from_slice(&value.to_le_bytes());
        }
        result.extend_from_slice(b"PK\x06\x07");
        result.extend_from_slice(&[0; 4]);
        result.extend_from_slice(&(offset as u64).to_le_bytes());
        result.extend_from_slice(&1u32.to_le_bytes());
        footer[8..12].copy_from_slice(&[0xff; 4]);
        result.extend_from_slice(&footer);
        result
    }

    #[test]
    fn index_preflight_accepts_zip64_and_embedded_signatures_but_caps_real_footer_counts() {
        let embedded = archive(&[("a", b"1"), ("b", b"2"), ("c", b"3"), ("d", b"4")]);
        let mut signature_text = [0u8; 22];
        signature_text[..4].copy_from_slice(b"PK\x05\x06");
        signature_text[8..12].copy_from_slice(&[0xfe; 4]);
        // Stored members leave every embedded signature visible to preflight.
        // Their fake counts and the nested ZIP's four entries are not ours.
        let normal = archive_with(
            &[
                (MANIFEST, MANIFEST_BYTES),
                ("note.md", &signature_text),
                ("nested.zip", &embedded),
            ],
            zip::CompressionMethod::Stored,
        );
        for bytes in [normal.clone(), zip64(normal.clone())] {
            assert_eq!(preflight_entry_count(&bytes, 3).unwrap().1, 3);
            let temp = TestStore::new("zip64-knowledge-pack");
            install(&temp.1, &bytes, false, Limits::DEFAULT).unwrap();
            assert_eq!(
                fs::read(super::super::packs_root(&temp.1).join("bounded/nested.zip")).unwrap(),
                embedded
            );
            assert!(matches!(
                preflight_entry_count(&bytes, 2),
                Err(Error::Capacity("entry_count"))
            ));
        }
        let mut false_count = normal;
        let footer = false_count.len() - 22;
        false_count[footer + 8..footer + 12].copy_from_slice(&[0xfe; 4]);
        assert!(matches!(
            preflight_entry_count(&false_count, 5000),
            Err(Error::Capacity("entry_count"))
        ));
    }

    #[test]
    fn unchecked_empty_footer_never_reaches_metadata_allocation_but_valid_payloads_survive() {
        struct Observe<R> {
            reader: R,
            position: u64,
            selected: std::rc::Rc<Cell<usize>>,
        }
        impl<R: Read> Read for Observe<R> {
            fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
                self.reader.read(output)
            }
        }
        impl<R: Seek> Seek for Observe<R> {
            fn seek(&mut self, from: SeekFrom) -> std::io::Result<u64> {
                let result = self.reader.seek(from)?;
                if matches!(from, SeekFrom::Start(at) if at == self.position) {
                    self.selected.set(self.selected.get() + 1);
                }
                Ok(result)
            }
        }

        // zip treats total=0 as an empty directory before validating the start,
        // but then reserves from on-disk count=100. Keep that negative control
        // small: it demonstrates the unchecked footer without large allocation.
        let mut fake = [0u8; 22];
        fake[..4].copy_from_slice(b"PK\x05\x06");
        fake[8..10].copy_from_slice(&100u16.to_le_bytes());
        let mut payload = vec![b'x'; 512];
        payload.extend_from_slice(&fake);
        let normal = archive_with(
            &[(MANIFEST, MANIFEST_BYTES), ("note.md", &payload)],
            zip::CompressionMethod::Stored,
        );
        for mut bytes in [normal.clone(), zip64(normal.clone())] {
            let footer = bytes.len() - 22;
            let mut comment = fake.to_vec();
            comment.extend_from_slice(b" trailing comment text");
            bytes[footer + 20..footer + 22].copy_from_slice(&(comment.len() as u16).to_le_bytes());
            bytes.extend_from_slice(&comment);
            let temp = TestStore::new("footer-payload-and-comment");
            install(&temp.1, &bytes, false, Limits::DEFAULT).unwrap();
            assert_eq!(
                fs::read(super::super::packs_root(&temp.1).join("bounded/note.md")).unwrap(),
                payload,
                "metadata-only comment handling must leave member bytes intact"
            );
        }

        let mut broken = normal;
        let footer = broken.len() - 22;
        let central =
            u32::from_le_bytes(broken[footer + 16..footer + 20].try_into().unwrap()) as usize;
        let fake_at = broken[..central]
            .windows(fake.len())
            .position(|part| part == fake)
            .unwrap();
        broken[central] = 0;
        let (config, count, terminal) = preflight_entry_count(&broken, 2).unwrap();
        assert_eq!(count, 2);
        let selected = std::rc::Rc::new(Cell::new(0));
        let plain = Observe {
            reader: Cursor::new(broken.as_slice()),
            position: fake_at as u64,
            selected: selected.clone(),
        };
        assert!(ZipArchive::with_config(config, plain).is_err());
        assert!(
            selected.get() > 0,
            "negative control must reach the unchecked footer"
        );

        selected.set(0);
        let metadata = Cell::new(true);
        let guarded = Observe {
            reader: ArchiveReader {
                cursor: Cursor::new(broken.as_slice()),
                terminal,
                metadata: &metadata,
                selected: false,
            },
            position: fake_at as u64,
            selected: selected.clone(),
        };
        assert!(ZipArchive::with_config(config, guarded).is_err());
        assert_eq!(
            selected.get(),
            0,
            "reject selection before zip reads or reserves from it"
        );
    }

    #[test]
    fn expansion_manifest_and_count_limits_preserve_existing_installation() {
        let temp = TestStore::new("bounded-packs");
        let store = &temp.1;
        let original = archive(&[(MANIFEST, MANIFEST_BYTES), ("note.md", b"original")]);
        install(store, &original, false, Limits::DEFAULT).unwrap();
        let replacement = archive(&[(MANIFEST, MANIFEST_BYTES), ("note.md", &[b'x'; 2048])]);
        for limits in [
            Limits {
                manifest: 8,
                ..Limits::DEFAULT
            },
            Limits {
                member: 1024,
                ..Limits::DEFAULT
            },
            Limits {
                expanded: 1500,
                ..Limits::DEFAULT
            },
            Limits {
                entries: 1,
                ..Limits::DEFAULT
            },
        ] {
            assert!(matches!(
                install(store, &replacement, true, limits),
                Err(Error::Capacity(_))
            ));
            assert_eq!(
                fs::read(super::super::packs_root(store).join("bounded/note.md")).unwrap(),
                b"original"
            );
            assert!(!store.data_dir().join(WORK_DIR).exists());
        }
        let replacement = archive(&[(MANIFEST, MANIFEST_BYTES), ("note.md", b"replacement")]);
        install(store, &replacement, true, Limits::DEFAULT).unwrap();
        assert_eq!(
            fs::read(super::super::packs_root(store).join("bounded/note.md")).unwrap(),
            b"replacement"
        );
    }

    #[test]
    fn normalized_collisions_and_parent_files_are_rejected_before_publication() {
        let temp = TestStore::new("bounded-packs");
        for files in [
            vec![
                (MANIFEST, MANIFEST_BYTES),
                ("a.txt", &b"one"[..]),
                ("./a.txt", &b"two"[..]),
            ],
            vec![
                (MANIFEST, MANIFEST_BYTES),
                ("dir", &b"file"[..]),
                ("dir/a.txt", &b"child"[..]),
            ],
            vec![(MANIFEST, MANIFEST_BYTES), ("../escape", &b"no"[..])],
        ] {
            assert!(install(&temp.1, &archive(&files), false, Limits::DEFAULT).is_err());
            assert!(super::super::list_packs(&temp.1).0.is_empty());
        }
    }

    #[test]
    fn corrupt_late_entry_and_misleading_size_cannot_replace_an_installed_pack() {
        let temp = TestStore::new("bounded-pack-rollback");
        let original = archive(&[(MANIFEST, MANIFEST_BYTES), ("note.md", b"original")]);
        install(&temp.1, &original, false, Limits::DEFAULT).unwrap();
        let replacement = archive(&[
            (MANIFEST, MANIFEST_BYTES),
            ("note.md", b"replacement staged before failure"),
            ("late.bin", &[b'x'; 4096]),
        ]);
        let (data, central) = {
            let mut zip = ZipArchive::new(Cursor::new(replacement.as_slice())).unwrap();
            let entry = zip.by_name("late.bin").unwrap();
            (
                entry.data_start().unwrap() as usize,
                entry.central_header_start() as usize,
            )
        };
        let mut corrupt = replacement.clone();
        corrupt[data] ^= 0xff;
        let mut misleading = replacement;
        // Central-directory uncompressed length claims only 8 bytes. Streaming
        // bounds and ZIP validation must still refuse the 4096-byte body.
        misleading[central + 24..central + 28].copy_from_slice(&8u32.to_le_bytes());
        for (bytes, limits) in [
            (corrupt, Limits::DEFAULT),
            (misleading.clone(), Limits::DEFAULT),
            (
                misleading.clone(),
                Limits {
                    member: 1024,
                    ..Limits::DEFAULT
                },
            ),
            (
                misleading,
                Limits {
                    expanded: 1024,
                    ..Limits::DEFAULT
                },
            ),
        ] {
            assert!(install(&temp.1, &bytes, true, limits).is_err());
            assert_eq!(
                fs::read(super::super::packs_root(&temp.1).join("bounded/note.md")).unwrap(),
                b"original"
            );
            assert!(!temp.1.data_dir().join(WORK_DIR).exists());
        }
    }

    #[test]
    fn corrupt_manifest_and_member_crc_are_bad_archives_and_preserve_the_old_pack() {
        let temp = TestStore::new("bounded-pack-crc");
        let original = archive(&[(MANIFEST, MANIFEST_BYTES), ("note.md", b"original")]);
        install(&temp.1, &original, false, Limits::DEFAULT).unwrap();
        let replacement = archive_with(
            &[(MANIFEST, MANIFEST_BYTES), ("note.md", b"replacement")],
            zip::CompressionMethod::Stored,
        );
        for name in [MANIFEST, "note.md"] {
            let mut corrupt = replacement.clone();
            let offset = {
                let mut zip = ZipArchive::new(Cursor::new(corrupt.as_slice())).unwrap();
                let offset = zip.by_name(name).unwrap().data_start().unwrap() as usize;
                offset
            };
            corrupt[offset] ^= 1;
            let error = install(&temp.1, &corrupt, true, Limits::DEFAULT).unwrap_err();
            assert!(matches!(error, Error::BadManifest(_)), "{name}: {error}");
            assert_eq!(error.code(), "packs_bad_manifest");
            assert_eq!(
                fs::read(super::super::packs_root(&temp.1).join("bounded/note.md")).unwrap(),
                b"original"
            );
            assert!(!temp.1.data_dir().join(WORK_DIR).exists());
        }
    }

    #[test]
    fn interrupted_replacement_restores_old_or_keeps_complete_new_target() {
        let temp = TestStore::new("bounded-packs");
        let root = super::super::packs_root(&temp.1);
        let work = temp.1.data_dir().join(WORK_DIR);
        for published in [false, true] {
            fs::create_dir_all(work.join("old")).unwrap();
            fs::write(work.join("old/value"), b"old").unwrap();
            fs::write(work.join("old/manifest.json"), MANIFEST_BYTES).unwrap();
            fs::write(work.join("target"), b"bounded").unwrap();
            fs::create_dir_all(&root).unwrap();
            if published {
                fs::create_dir_all(root.join("bounded")).unwrap();
                fs::write(root.join("bounded/value"), b"new").unwrap();
                fs::write(root.join("bounded/manifest.json"), MANIFEST_BYTES).unwrap();
            }
            let (listed, errors) = super::super::list_packs(&temp.1);
            assert_eq!(errors, 0);
            assert_eq!(listed.len(), 1);
            assert_eq!(listed[0].id, "bounded");
            assert_eq!(
                fs::read(root.join("bounded/value")).unwrap(),
                if published { b"new" } else { b"old" }
            );
            assert!(!work.exists());
            fs::remove_dir_all(root.join("bounded")).unwrap();
        }
    }
}
