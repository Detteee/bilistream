use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(super) const MAX_COMPRESSED_BYTES: u64 = 256 * 1024 * 1024;
const BUFFER_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy)]
pub(super) struct Limits {
    pub(super) expanded: u64,
    pub(super) member: u64,
    pub(super) entries: usize,
    pub(super) timeout: Duration,
}

impl Limits {
    pub(super) const DEFAULT: Self = Self {
        expanded: 512 * 1024 * 1024,
        member: 256 * 1024 * 1024,
        entries: 4096,
        timeout: Duration::from_secs(120),
    };
}

pub(super) struct Stage(PathBuf);

impl Stage {
    pub(super) fn path(&self) -> &Path {
        &self.0
    }

    fn new(install: &Path) -> io::Result<Self> {
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|error| io::Error::other(error.to_string()))?;
        let name = nonce
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let path = install.join(format!(".update-extract-{name}"));
        let builder = fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = builder;
            builder.mode(0o700);
            builder
        };
        builder.create(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "更新包损坏、路径无效或超过解压限制",
    )
}

fn check_deadline(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        Err(io::Error::new(io::ErrorKind::TimedOut, "更新包处理超时"))
    } else {
        Ok(())
    }
}

struct Bounded<R> {
    inner: R,
    remaining: u64,
    deadline: Instant,
}

impl<R: Read> Read for Bounded<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        check_deadline(self.deadline)?;
        let length = buffer
            .len()
            .min(BUFFER_BYTES)
            .min(self.remaining.saturating_add(1) as usize);
        let count = self.inner.read(&mut buffer[..length])?;
        if count as u64 > self.remaining {
            return Err(invalid());
        }
        self.remaining -= count as u64;
        Ok(count)
    }
}

fn relative(raw: &str, root: &str) -> io::Result<PathBuf> {
    if raw.len() > 512 || raw.contains(['\\', ':']) || raw.chars().any(char::is_control) {
        return Err(invalid());
    }
    let raw = raw.trim_end_matches('/');
    let parts: Vec<_> = raw.split('/').collect();
    if parts.first().copied() != Some(root)
        || parts.len() > 16
        || parts.iter().any(|part| {
            let stem = part
                .split('.')
                .next()
                .unwrap_or_default()
                .to_ascii_uppercase();
            part.is_empty()
                || *part == "."
                || *part == ".."
                || part.ends_with(['.', ' '])
                || ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
                || (stem.len() == 4
                    && (stem.starts_with("COM") || stem.starts_with("LPT"))
                    && stem.as_bytes()[3].is_ascii_digit())
        })
    {
        return Err(invalid());
    }
    Ok(parts.iter().collect())
}

struct Extractor<'a> {
    stage: &'a Path,
    root: &'a str,
    limits: Limits,
    deadline: Instant,
    paths: HashSet<String>,
    total: u64,
}

impl Extractor<'_> {
    fn entry(
        &mut self,
        name: &str,
        size: u64,
        directory: bool,
        reader: impl Read,
    ) -> io::Result<()> {
        check_deadline(self.deadline)?;
        let relative = relative(name, self.root)?;
        if self.paths.len() >= self.limits.entries
            || !self.paths.insert(relative.to_string_lossy().to_lowercase())
            || size > self.limits.member
            || size > self.limits.expanded.saturating_sub(self.total)
            || (directory && size != 0)
        {
            return Err(invalid());
        }
        self.total += size;
        let path = self.stage.join(relative);
        if directory {
            return fs::create_dir_all(path);
        }
        fs::create_dir_all(path.parent().ok_or_else(invalid)?)?;
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut output = options.open(path)?;
        let mut input = Bounded {
            inner: reader,
            remaining: size,
            deadline: self.deadline,
        };
        if io::copy(&mut input, &mut output)? != size {
            return Err(invalid());
        }
        output.flush()?;
        output.sync_all()?;
        Ok(())
    }
}

pub(super) fn prepare(
    path: &Path,
    install: &Path,
    root: &str,
    digest: &[u8; 32],
    limits: Limits,
) -> io::Result<Stage> {
    let deadline = Instant::now() + limits.timeout;
    let mut input = File::open(path)?;
    let mut hash = Sha256::new();
    {
        let mut bounded = Bounded {
            inner: &mut input,
            remaining: MAX_COMPRESSED_BYTES,
            deadline,
        };
        let mut buffer = [0; BUFFER_BYTES];
        loop {
            let count = bounded.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            hash.update(&buffer[..count]);
        }
    }
    if hash.finalize().as_slice() != digest {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "更新包SHA256校验失败",
        ));
    }
    input.seek(SeekFrom::Start(0))?;
    let stage = Stage::new(install)?;
    let mut extractor = Extractor {
        stage: stage.path(),
        root,
        limits,
        deadline,
        paths: HashSet::new(),
        total: 0,
    };
    if root == "bilistream_windows" {
        let metadata = std::cell::Cell::new(false);
        let mut archive =
            crate::archive::open_zip(input, &metadata, MAX_COMPRESSED_BYTES, limits.entries)?;
        for index in 0..archive.len() {
            let entry = archive.by_index(index)?;
            let name = entry.name().to_owned();
            let directory = entry.is_dir();
            let kind = entry.unix_mode().unwrap_or_default() & 0o170000;
            if entry.is_symlink() || ![0, 0o100000, 0o040000].contains(&kind) {
                return Err(invalid());
            }
            extractor.entry(&name, entry.size(), directory, entry)?;
        }
    } else {
        let compressed = Bounded {
            inner: input,
            remaining: MAX_COMPRESSED_BYTES,
            deadline,
        };
        let decoder = flate2::read::MultiGzDecoder::new(compressed);
        let bounded = Bounded {
            inner: decoder,
            remaining: limits.expanded + limits.entries as u64 * 1024 + 10240,
            deadline,
        };
        let mut archive = tar::Archive::new(bounded);
        for entry in archive.entries()?.raw(true) {
            let entry = entry?;
            let kind = entry.header().entry_type();
            if !kind.is_file() && !kind.is_dir() {
                return Err(invalid());
            }
            let path = entry.path_bytes();
            let name = std::str::from_utf8(&path)
                .map_err(|_| invalid())?
                .to_owned();
            extractor.entry(&name, entry.size(), kind.is_dir(), entry)?;
        }
        let mut trailing = archive.into_inner();
        let mut buffer = [0; BUFFER_BYTES];
        loop {
            let count = trailing.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            if buffer[..count].iter().any(|byte| *byte != 0) {
                return Err(invalid());
            }
        }
    }
    check_deadline(deadline)?;
    Ok(stage)
}

#[cfg(test)]
mod tests;
