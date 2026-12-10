use std::cell::Cell;
use std::io::{self, Read, Seek, SeekFrom};

const FOOTER_BYTES: u64 = 22;
const MAX_DIRECTORY_BYTES: u64 = 8 * 1024 * 1024;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "ZIP目录无效或超出限制")
}

pub(crate) struct ZipReader<'a, R> {
    inner: R,
    position: u64,
    terminal: u64,
    metadata: &'a Cell<bool>,
}

impl<R: Read> Read for ZipReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let capacity = if self.metadata.get() {
            buffer
                .len()
                .min((self.terminal + FOOTER_BYTES).saturating_sub(self.position) as usize)
        } else {
            buffer.len()
        };
        let count = self.inner.read(&mut buffer[..capacity])?;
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

impl<R: Read + Seek> Seek for ZipReader<'_, R> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let from = if self.metadata.get() {
            match from {
                SeekFrom::End(offset) => SeekFrom::Start(
                    (self.terminal + FOOTER_BYTES)
                        .checked_add_signed(offset)
                        .ok_or_else(invalid)?,
                ),
                from => from,
            }
        } else {
            from
        };
        self.position = self.inner.seek(from)?;
        if self.metadata.get()
            && self.position < self.terminal
            && matches!(from, SeekFrom::Start(_))
        {
            let mut signature = [0; 4];
            self.inner.read_exact(&mut signature)?;
            self.inner.seek(SeekFrom::Start(self.position))?;
            if signature == *b"PK\x05\x06" {
                return Err(invalid());
            }
        }
        Ok(self.position)
    }
}

pub(crate) fn open_zip<R: Read + Seek>(
    mut input: R,
    metadata: &Cell<bool>,
    max_bytes: u64,
    max_entries: usize,
) -> io::Result<zip::ZipArchive<ZipReader<'_, R>>> {
    let length = input.seek(SeekFrom::End(0))?;
    if !(FOOTER_BYTES..=max_bytes).contains(&length) {
        return Err(invalid());
    }
    let tail_len = length.min(FOOTER_BYTES + u64::from(u16::MAX));
    input.seek(SeekFrom::End(-(tail_len as i64)))?;
    let mut tail = vec![0; tail_len as usize];
    input.read_exact(&mut tail)?;
    let terminal = (0..=tail.len() - FOOTER_BYTES as usize)
        .rev()
        .find(|at| {
            tail[*at..].starts_with(b"PK\x05\x06")
                && *at
                    + FOOTER_BYTES as usize
                    + usize::from(u16::from_le_bytes([tail[*at + 20], tail[*at + 21]]))
                    == tail.len()
        })
        .ok_or_else(invalid)?;
    let footer = &tail[terminal..];
    let number16 = |at| u16::from_le_bytes([footer[at], footer[at + 1]]);
    let number32 = |at| u32::from_le_bytes(footer[at..at + 4].try_into().unwrap());
    let count = usize::from(number16(10));
    let directory = u64::from(number32(16));
    let directory_bytes = u64::from(number32(12));
    let terminal = length - tail_len + terminal as u64;
    if count == 0
        || count > max_entries
        || count == usize::from(u16::MAX)
        || number16(4) != 0
        || number16(6) != 0
        || number16(8) != number16(10)
        || directory_bytes > MAX_DIRECTORY_BYTES
        || directory + directory_bytes != terminal
    {
        return Err(invalid());
    }
    let mut position = directory;
    for _ in 0..count {
        if terminal.saturating_sub(position) < 46 {
            return Err(invalid());
        }
        input.seek(SeekFrom::Start(position))?;
        let mut header = [0; 46];
        input.read_exact(&mut header)?;
        let name_len = u16::from_le_bytes([header[28], header[29]]);
        if !header.starts_with(b"PK\x01\x02") || name_len == 0 || name_len > 513 {
            return Err(invalid());
        }
        position += 46;
        for offset in [28, 30, 32] {
            position += u64::from(u16::from_le_bytes([header[offset], header[offset + 1]]));
        }
        if position > terminal {
            return Err(invalid());
        }
    }
    if position != terminal {
        return Err(invalid());
    }
    input.seek(SeekFrom::Start(0))?;
    metadata.set(true);
    let archive = zip::ZipArchive::with_config(
        zip::read::Config {
            archive_offset: zip::read::ArchiveOffset::Known(0),
        },
        ZipReader {
            inner: input,
            position: 0,
            terminal,
            metadata,
        },
    )?;
    metadata.set(false);
    if archive.len() != count || archive.central_directory_start() != directory {
        return Err(invalid());
    }
    Ok(archive)
}
