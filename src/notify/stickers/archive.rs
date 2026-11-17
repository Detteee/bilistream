use super::Error;
use std::cell::Cell;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use zip::ZipArchive;

const FOOTER_BYTES: usize = 22;
const SEARCH_BYTES: usize = 64 * 1024;
const MAX_ZIP64_METADATA_BYTES: u64 = 1024 * 1024;
const MAX_DIRECTORY_BYTES: u64 = 8 * 1024 * 1024;

fn invalid_directory() -> Error {
    super::invalid("ZIP 目录记录无效或不明确")
}

fn number(bytes: &[u8], at: usize, width: usize) -> Result<u64, Error> {
    let raw = bytes.get(at..at + width).ok_or_else(invalid_directory)?;
    Ok(raw.iter().enumerate().fold(0, |value, (index, byte)| {
        value | (u64::from(*byte) << (8 * index))
    }))
}

fn read_at(reader: &mut (impl Read + Seek), at: u64, bytes: &mut [u8]) -> Result<(), Error> {
    reader.seek(SeekFrom::Start(at))?;
    reader.read_exact(bytes).map_err(|_| invalid_directory())
}

fn zip64_record(reader: &mut (impl Read + Seek), locator: u64) -> Result<(u64, [u8; 56]), Error> {
    let mut end = locator;
    let mut buffer = vec![0; SEARCH_BYTES + 11];
    while end > 0 {
        let start = end.saturating_sub(SEARCH_BYTES as u64);
        let length = (locator.min(end + 11) - start) as usize;
        read_at(reader, start, &mut buffer[..length])?;
        for offset in (0..length.saturating_sub(11)).rev() {
            let at = start + offset as u64;
            if buffer[offset..].starts_with(b"PK\x06\x06")
                && number(&buffer[..length], offset + 4, 8)?
                    .checked_add(12)
                    .is_some_and(|size| size >= 56 && size == locator - at)
            {
                let mut record = [0; 56];
                read_at(reader, at, &mut record)?;
                if number(&record, 4, 8)? > MAX_ZIP64_METADATA_BYTES {
                    return Err(super::invalid("ZIP64 元信息最多 1 MiB"));
                }
                return Ok((at, record));
            }
        }
        end = start;
    }
    Err(invalid_directory())
}

fn validate_directory(
    reader: &mut (impl Read + Seek),
    start: u64,
    size: u64,
    end: u64,
    count: u64,
) -> Result<(), Error> {
    if size > MAX_DIRECTORY_BYTES {
        return Err(super::invalid("ZIP 目录元信息最多 8 MiB"));
    }
    let directory_end = start
        .checked_add(size)
        .filter(|position| *position <= end)
        .ok_or_else(invalid_directory)?;
    let mut position = start;
    let mut header = [0; 46];
    for _ in 0..count {
        if position
            .checked_add(header.len() as u64)
            .is_none_or(|position| position > directory_end)
        {
            return Err(invalid_directory());
        }
        read_at(reader, position, &mut header)?;
        if !header.starts_with(b"PK\x01\x02") {
            return Err(invalid_directory());
        }
        let name = number(&header, 28, 2)?;
        if name == 0 || name > 513 {
            return Err(super::invalid("ZIP 资源路径过长或为空"));
        }
        let entry_size = 46 + name + number(&header, 30, 2)? + number(&header, 32, 2)?;
        position = position
            .checked_add(entry_size)
            .filter(|position| *position <= directory_end)
            .ok_or_else(invalid_directory)?;
    }
    if position != directory_end {
        return Err(invalid_directory());
    }
    Ok(())
}

fn preflight(
    reader: &mut (impl Read + Seek),
    max_bytes: usize,
    max_entries: usize,
) -> Result<(zip::read::Config, usize, u64), Error> {
    let length = reader.seek(SeekFrom::End(0))?;
    if length > max_bytes as u64 {
        return Err(super::invalid(&format!(
            "ZIP 最多 {} MiB",
            max_bytes / (1024 * 1024)
        )));
    }
    let start = length.saturating_sub((u16::MAX as usize + FOOTER_BYTES) as u64);
    let mut tail = vec![0; (length - start) as usize];
    read_at(reader, start, &mut tail)?;
    let terminal = tail
        .windows(4)
        .enumerate()
        .rev()
        .find_map(|(at, signature)| {
            (signature == b"PK\x05\x06"
                && at
                    .checked_add(FOOTER_BYTES)?
                    .checked_add(number(&tail, at + 20, 2).ok()? as usize)?
                    == tail.len())
            .then_some(at)
        })
        .ok_or_else(invalid_directory)?;
    let footer = &tail[terminal..];
    if number(footer, 4, 2)? != 0 || number(footer, 6, 2)? != 0 {
        return Err(invalid_directory());
    }
    for at in [8, 10] {
        let count = number(footer, at, 2)?;
        if count != u64::from(u16::MAX) && count > max_entries as u64 {
            return Err(super::invalid("ZIP 中的文件过多"));
        }
    }
    let terminal = start + terminal as u64;
    let mut locator = [0; 20];
    if terminal >= 20 {
        read_at(reader, terminal - 20, &mut locator)?;
    }
    let (archive_offset, count, central_start, central_size, central_end) =
        if locator.starts_with(b"PK\x06\x07") {
            let uses_zip64 = number(footer, 10, 2)? == u64::from(u16::MAX)
                || number(footer, 12, 4)? == u64::from(u32::MAX)
                || number(footer, 16, 4)? == u64::from(u32::MAX);
            if !uses_zip64 || number(&locator, 4, 4)? != 0 || number(&locator, 16, 4)? != 1 {
                return Err(invalid_directory());
            }
            let (at, record) = zip64_record(reader, terminal - 20)?;
            if number(&record, 16, 4)? != 0 || number(&record, 20, 4)? != 0 {
                return Err(invalid_directory());
            }
            let on_disk = number(&record, 24, 8)?;
            let count = number(&record, 32, 8)?;
            if on_disk != count {
                return Err(invalid_directory());
            }
            let offset = at
                .checked_sub(number(&locator, 8, 8)?)
                .ok_or_else(invalid_directory)?;
            let start = offset
                .checked_add(number(&record, 48, 8)?)
                .ok_or_else(invalid_directory)?;
            (offset, count, start, number(&record, 40, 8)?, at)
        } else {
            let on_disk = number(footer, 8, 2)?;
            let count = number(footer, 10, 2)?;
            if on_disk != count {
                return Err(invalid_directory());
            }
            let offset = terminal
                .checked_sub(number(footer, 12, 4)?)
                .and_then(|at| at.checked_sub(number(footer, 16, 4).ok()?))
                .ok_or_else(invalid_directory)?;
            let size = number(footer, 12, 4)?;
            let start = terminal.checked_sub(size).ok_or_else(invalid_directory)?;
            (offset, count, start, size, terminal)
        };
    if count > max_entries as u64 {
        return Err(super::invalid("ZIP 中的文件过多"));
    }
    validate_directory(reader, central_start, central_size, central_end, count)?;
    Ok((
        zip::read::Config {
            archive_offset: zip::read::ArchiveOffset::Known(archive_offset),
        },
        count as usize,
        terminal,
    ))
}

pub(super) struct ArchiveReader<'a, R> {
    reader: R,
    terminal: u64,
    position: u64,
    metadata: &'a Cell<bool>,
    selected: bool,
}

impl<R: Read> Read for ArchiveReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let length = if self.metadata.get() {
            buffer
                .len()
                .min((self.terminal + FOOTER_BYTES as u64).saturating_sub(self.position) as usize)
        } else {
            buffer.len()
        };
        let count = self.reader.read(&mut buffer[..length])?;
        if self.metadata.get() {
            for offset in [self.terminal + 20, self.terminal + 21] {
                if let Some(index) = offset
                    .checked_sub(self.position)
                    .filter(|index| *index < count as u64)
                {
                    buffer[index as usize] = 0;
                }
            }
        }
        self.position += count as u64;
        Ok(count)
    }
}

impl<R: Read + Seek> Seek for ArchiveReader<'_, R> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let from = match from {
            SeekFrom::End(offset) if self.metadata.get() => SeekFrom::Start(
                (self.terminal + FOOTER_BYTES as u64)
                    .checked_add_signed(offset)
                    .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?,
            ),
            from => from,
        };
        self.position = self.reader.seek(from)?;
        if self.metadata.get() {
            if self.position == self.terminal {
                self.selected = true;
            } else if self.selected
                && self.position < self.terminal
                && matches!(from, SeekFrom::Start(_))
            {
                let mut signature = [0; 4];
                self.reader.read_exact(&mut signature)?;
                self.reader.seek(SeekFrom::Start(self.position))?;
                if signature == *b"PK\x05\x06" {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "ZIP directory cannot fall back to an unchecked footer",
                    ));
                }
            }
        }
        Ok(self.position)
    }
}

pub(super) fn open<R: Read + Seek>(
    mut reader: R,
    metadata: &Cell<bool>,
    max_bytes: usize,
    max_entries: usize,
) -> Result<ZipArchive<ArchiveReader<'_, R>>, Error> {
    let (config, count, terminal) = preflight(&mut reader, max_bytes, max_entries)?;
    reader.seek(SeekFrom::Start(0))?;
    metadata.set(true);
    let archive = ZipArchive::with_config(
        config,
        ArchiveReader {
            reader,
            terminal,
            position: 0,
            metadata,
            selected: false,
        },
    )
    .map_err(|_| super::invalid("ZIP 无法读取或已损坏"))?;
    metadata.set(false);
    if archive.len() != count {
        return Err(super::invalid("ZIP 条目数量不符或路径重复"));
    }
    Ok(archive)
}

pub(crate) fn text_members(
    bytes: &[u8],
    max_bytes: usize,
    max_entries: usize,
    max_expanded: usize,
    max_member: usize,
) -> Result<std::collections::BTreeMap<String, Vec<u8>>, Error> {
    let metadata = Cell::new(false);
    let mut archive = open(Cursor::new(bytes), &metadata, max_bytes, max_entries)?;
    let mut declared = 0u64;
    let mut paths = std::collections::BTreeSet::new();
    for index in 0..archive.len() {
        let file = archive
            .by_index(index)
            .map_err(|_| super::invalid("ZIP 无法读取或已损坏"))?;
        let name = file.name().trim_end_matches('/');
        super::protocol::relative_path(name)?;
        if !paths.insert(file.name().to_string())
            || file
                .unix_mode()
                .is_some_and(|mode| mode & 0o170000 == 0o120000)
            || file.size() > max_member as u64
        {
            return Err(super::invalid("文本插件成员重复、链接或超过容量"));
        }
        declared = declared
            .checked_add(file.size())
            .ok_or_else(|| super::invalid("文本插件展开容量无效"))?;
        if declared > max_expanded as u64 {
            return Err(super::invalid("文本插件展开内容超过容量"));
        }
    }
    let mut members = std::collections::BTreeMap::new();
    let mut expanded = 0usize;
    for index in 0..archive.len() {
        let mut file = archive
            .by_index(index)
            .map_err(|_| super::invalid("ZIP 无法读取或已损坏"))?;
        if file.is_dir() {
            continue;
        }
        let name = file.name().to_string();
        let expected = file.size();
        let mut content = Vec::new();
        file.by_ref()
            .take(max_member as u64 + 1)
            .read_to_end(&mut content)
            .map_err(|_| super::invalid("文本插件内容损坏"))?;
        expanded = expanded
            .checked_add(content.len())
            .ok_or_else(|| super::invalid("文本插件展开容量无效"))?;
        if content.len() as u64 != expected
            || content.len() > max_member
            || expanded > max_expanded
            || std::str::from_utf8(&content).is_err()
        {
            return Err(super::invalid("文本插件长度、编码或容量无效"));
        }
        members.insert(name, content);
    }
    Ok(members)
}

pub(super) struct BoundedWriter {
    output: Cursor<Vec<u8>>,
    limit: usize,
}

impl BoundedWriter {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            output: Cursor::new(Vec::new()),
            limit,
        }
    }

    pub(super) fn into_inner(self) -> Vec<u8> {
        self.output.into_inner()
    }

    fn check_position(&self, position: Option<u64>) -> io::Result<u64> {
        position
            .filter(|position| *position <= self.limit as u64)
            .ok_or_else(|| io::Error::other("导出 ZIP 超过容量上限"))
    }
}

impl Write for BoundedWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let end =
            self.check_position(self.output.position().checked_add(bytes.len() as u64))? as usize;
        let held = self.output.get_mut();
        if end > held.capacity() {
            let target = end.max(held.capacity().saturating_mul(2).min(self.limit));
            held.try_reserve_exact(target - held.len())
                .map_err(io::Error::other)?;
        }
        self.output.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

impl Seek for BoundedWriter {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let position = match from {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::End(offset) => {
                (self.output.get_ref().len() as u64).checked_add_signed(offset)
            }
            SeekFrom::Current(offset) => self.output.position().checked_add_signed(offset),
        };
        let position = self.check_position(position)?;
        self.output.seek(SeekFrom::Start(position))
    }
}

#[cfg(test)]
mod tests;
