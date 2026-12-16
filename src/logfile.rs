//! Container output on disk. Each record is one read of the container's
//! output: a header, the bytes and their length again, so that a reader can
//! also walk backwards to find the last lines.
use anyhow::{Context, Result};
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAGIC: u8 = 0xb1;
pub(crate) const HEADER: usize = 16;
const TRAILER: usize = 4;
/// Far above a single read from a pipe. Anything else is damage.
const MAX_RECORD: usize = 1 << 20;
const DELAY: Duration = Duration::from_millis(100);
const MAX_PENDING: usize = 64 << 10;

/// Rotate after this many bytes, and keep this many files.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Limits {
    pub(crate) size: u64,
    pub(crate) files: u32,
}

impl Default for Limits {
    fn default() -> Self {
        // As in Docker's "local" driver.
        Self {
            size: 20 << 20,
            files: 5,
        }
    }
}

pub(crate) struct Record {
    pub(crate) stream: usize,
    pub(crate) at: SystemTime,
    pub(crate) data: Vec<u8>,
}

fn encode(out: &mut Vec<u8>, stream: usize, at: SystemTime, data: &[u8]) {
    let nanos = at.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() as u64;
    let size = (data.len() as u32).to_le_bytes();
    out.extend_from_slice(&[MAGIC, stream as u8, 0, 0]);
    out.extend_from_slice(&size);
    out.extend_from_slice(&nanos.to_le_bytes());
    out.extend_from_slice(data);
    out.extend_from_slice(&size);
}

/// The size of the first of several complete records.
fn record_size(data: &[u8]) -> usize {
    let size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    HEADER + size + TRAILER
}

/// How many bytes of complete records fit into the room that is left.
fn fitting(data: &[u8], room: u64) -> usize {
    let mut end = 0;
    while end < data.len() {
        let next = end + record_size(&data[end..]);
        if next as u64 > room {
            break;
        }
        end = next;
    }
    end
}

fn read_at(file: &File, buffer: &mut [u8], offset: u64) -> io::Result<bool> {
    match file.read_exact_at(buffer, offset) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e),
    }
}

/// Read the record at an offset and return the offset after it. Nothing
/// means that no complete record follows yet.
pub(crate) fn next(file: &File, offset: u64) -> io::Result<Option<(Record, u64)>> {
    let mut header = [0; HEADER];
    if !read_at(file, &mut header, offset)? {
        return Ok(None);
    }
    let size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if header[0] != MAGIC || header[1] > 1 || size > MAX_RECORD {
        return Ok(None);
    }
    let mut data = vec![0; size + TRAILER];
    if !read_at(file, &mut data, offset + HEADER as u64)? || data[size..] != header[4..8] {
        return Ok(None);
    }
    data.truncate(size);
    let mut nanos = [0; 8];
    nanos.copy_from_slice(&header[8..]);
    let record = Record {
        stream: header[1].into(),
        at: UNIX_EPOCH + Duration::from_nanos(u64::from_le_bytes(nanos)),
        data,
    };
    let end = offset + (HEADER + size + TRAILER) as u64;
    Ok(Some((record, end)))
}

/// Read the record that ends at an offset and return where it starts.
pub(crate) fn previous(file: &File, end: u64) -> io::Result<Option<(Record, u64)>> {
    let mut trailer = [0; TRAILER];
    let Some(at) = end.checked_sub(TRAILER as u64) else {
        return Ok(None);
    };
    if !read_at(file, &mut trailer, at)? {
        return Ok(None);
    }
    let size = u64::from(u32::from_le_bytes(trailer));
    let Some(start) = at.checked_sub(size + HEADER as u64) else {
        return Ok(None);
    };
    Ok(next(file, start)?
        .filter(|(_, after)| *after == end)
        .map(|(record, _)| (record, start)))
}

/// The current file has no number. Higher numbers are older.
pub(crate) fn path(base: &Path, number: u32) -> PathBuf {
    if number == 0 {
        return base.to_owned();
    }
    let mut name = OsString::from(base);
    name.push(format!(".{number}"));
    name.into()
}

/// Every file of a log, oldest first, even while it is being rotated.
pub(crate) fn open_all(base: &Path) -> io::Result<Vec<File>> {
    let mut files: Vec<File> = Vec::new();
    for number in 0.. {
        match File::open(path(base, number)) {
            Ok(file) => {
                let id = |f: &File| f.metadata().map(|m| (m.dev(), m.ino()));
                // Renamed since the one before it was opened.
                if files
                    .last()
                    .is_none_or(|last| id(last).ok() != id(&file).ok())
                {
                    files.push(file);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            Err(e) => return Err(e),
        }
    }
    files.reverse();
    Ok(files)
}

pub(crate) fn remove(base: &Path) {
    for number in 0.. {
        match fs::remove_file(path(base, number)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return,
            Err(e) => {
                eprintln!("bolt: removing log {base:?}: {e}");
                return;
            }
        }
    }
}

/// Collects output in memory and writes it a moment later, so that a short
/// job that is removed at once never touches the disk.
pub(crate) struct Writer {
    base: PathBuf,
    limits: Limits,
    file: Option<(File, u64)>,
    pending: Vec<u8>,
    due: Option<Instant>,
    stored: bool,
    failed: bool,
    lost: bool,
}

impl Writer {
    pub(crate) fn new(base: PathBuf, limits: Limits) -> Self {
        Self {
            base,
            limits,
            file: None,
            pending: Vec::new(),
            due: None,
            stored: false,
            failed: false,
            lost: false,
        }
    }

    /// Continue the log of an earlier server.
    pub(crate) fn reopen(base: PathBuf, limits: Limits) -> Self {
        let stored = base.exists();
        // With every file in use, an older one was most likely deleted.
        let lost = limits.files > 1 && path(&base, limits.files.saturating_sub(1)).exists();
        Self {
            stored,
            lost,
            ..Self::new(base, limits)
        }
    }

    pub(crate) fn base(&self) -> &Path {
        &self.base
    }

    pub(crate) fn stored(&self) -> bool {
        self.stored
    }

    /// Whether some output is not in the files any more.
    pub(crate) fn lost(&self) -> bool {
        self.lost
    }

    pub(crate) fn due(&self) -> Option<Instant> {
        self.due
    }

    pub(crate) fn append(&mut self, stream: usize, at: SystemTime, data: &[u8]) {
        encode(&mut self.pending, stream, at, data);
        if self.pending.len() >= MAX_PENDING {
            self.flush();
        } else {
            self.due.get_or_insert_with(|| Instant::now() + DELAY);
        }
    }

    pub(crate) fn flush(&mut self) {
        self.due = None;
        if self.pending.is_empty() {
            return;
        }
        match self.write() {
            Ok(()) => self.failed = false,
            Err(error) => {
                // Report a full disk once. The container has to go on.
                if !std::mem::replace(&mut self.failed, true) {
                    eprintln!("bolt: writing log {:?}: {error:#}", self.base);
                }
                self.lost = true;
                // A part of the record may be in the file.
                self.file = None;
            }
        }
        self.pending.clear();
    }

    /// Create the file now, so that a reader can open it before the
    /// container writes anything and is removed.
    pub(crate) fn create(&mut self) -> Result<()> {
        if self.file.is_none() {
            self.file = Some(self.open()?);
            self.stored = true;
        }
        Ok(())
    }

    fn write(&mut self) -> Result<()> {
        let mut written = 0;
        while written < self.pending.len() {
            self.create()?;
            let used = self.file.as_ref().map_or(0, |(_, size)| *size);
            let left = &self.pending[written..];
            let mut part = fitting(left, self.limits.size.saturating_sub(used));
            if part == 0 && used > 0 {
                self.file = None;
                self.rotate().context("rotating")?;
                continue;
            }
            if part == 0 {
                // A single record above the limit gets a file of its own.
                part = record_size(left);
            }
            let (file, size) = self.file.as_mut().context("missing log file")?;
            file.write_all(&left[..part])?;
            *size += part as u64;
            written += part;
        }
        Ok(())
    }

    fn open(&self) -> Result<(File, u64)> {
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .mode(0o600)
            .open(&self.base)?;
        let size = file.metadata()?.len();
        let intact = intact(&file, size)?;
        if intact < size {
            file.set_len(intact)?;
        }
        Ok((file, intact))
    }

    fn rotate(&mut self) -> io::Result<()> {
        self.lost |= path(&self.base, self.limits.files.saturating_sub(1)).exists();
        if self.limits.files <= 1 {
            return fs::remove_file(&self.base);
        }
        for number in (1..self.limits.files).rev() {
            match fs::rename(path(&self.base, number - 1), path(&self.base, number)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }
}

/// The length without a record that a killed server left incomplete.
fn intact(file: &File, size: u64) -> io::Result<u64> {
    if size == 0 || previous(file, size)?.is_some() {
        return Ok(size);
    }
    let mut end = 0;
    while let Some((_, after)) = next(file, end)? {
        end = after;
    }
    Ok(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn dir(name: &str) -> Dir {
        let path = std::env::temp_dir().join(format!("bolt-log-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        Dir(path)
    }

    fn all(base: &Path) -> Vec<(usize, Vec<u8>)> {
        let mut found = Vec::new();
        for file in open_all(base).unwrap() {
            let mut at = 0;
            while let Some((record, after)) = next(&file, at).unwrap() {
                found.push((record.stream, record.data));
                at = after;
            }
            assert_eq!(at, file.metadata().unwrap().len());
        }
        found
    }

    #[test]
    fn records_are_read_in_both_directions() {
        let dir = dir("both");
        let base = dir.0.join("a.log");
        let mut writer = Writer::new(base.clone(), Limits::default());
        let at = UNIX_EPOCH + Duration::from_nanos(1_700_000_000_123_456_789);
        writer.append(0, at, b"one\n");
        assert!(!base.exists() && writer.due().is_some() && !writer.stored());
        writer.append(1, at, b"");
        writer.flush();
        writer.append(0, at, b"two\n");
        writer.flush();
        assert!(writer.stored() && writer.due().is_none());
        let expected = [
            (0, b"one\n".to_vec()),
            (1, Vec::new()),
            (0, b"two\n".to_vec()),
        ];
        assert_eq!(all(&base), expected);
        let file = File::open(&base).unwrap();
        let mut end = file.metadata().unwrap().len();
        for (stream, data) in expected.iter().rev() {
            let (record, start) = previous(&file, end).unwrap().unwrap();
            assert_eq!(
                (record.stream, &record.data, record.at),
                (*stream, data, at)
            );
            end = start;
        }
        assert!(end == 0 && previous(&file, 0).unwrap().is_none());
        assert_eq!(file.metadata().unwrap().mode() & 0o777, 0o600);
        remove(&base);
        assert!(fs::read_dir(&dir.0).unwrap().next().is_none());
    }

    #[test]
    fn rotation_keeps_the_newest_files() {
        let dir = dir("rotate");
        for files in [1, 3] {
            let base = dir.0.join(format!("{files}.log"));
            let limits = Limits { size: 100, files };
            let mut writer = Writer::new(base.clone(), limits);
            for i in 0..20 {
                writer.append(0, UNIX_EPOCH, format!("{i:030}").as_bytes());
                writer.flush();
            }
            let found = all(&base);
            let first: usize = std::str::from_utf8(&found[0].1).unwrap().parse().unwrap();
            assert_eq!(found.len(), 20 - first);
            assert!(found.len() as u32 > files - 1 && found.len() as u32 <= 2 * files);
            assert!(!path(&base, files).exists() && writer.lost());
            assert_eq!(Writer::reopen(base, limits).lost(), files > 1);
        }
    }

    #[test]
    fn one_write_of_many_records_respects_the_limit() {
        let dir = dir("split");
        let base = dir.0.join("a.log");
        let limits = Limits {
            size: 100,
            files: 99,
        };
        let mut writer = Writer::new(base.clone(), limits);
        for i in 0..20 {
            writer.append(0, UNIX_EPOCH, format!("{i:030}").as_bytes());
        }
        // Larger than a whole file is allowed to be.
        writer.append(0, UNIX_EPOCH, &[b'x'; 300]);
        writer.append(0, UNIX_EPOCH, b"end");
        writer.flush();
        let sizes: Vec<_> = (0..12)
            .map(|n| fs::metadata(path(&base, n)).unwrap().len())
            .collect();
        assert_eq!(sizes, [vec![23, 320], vec![100; 10]].concat());
        assert_eq!(all(&base).len(), 22);
        assert!(!writer.lost());
    }

    #[test]
    fn a_torn_record_is_dropped_before_the_next_one() {
        let dir = dir("torn");
        let base = dir.0.join("a.log");
        let mut writer = Writer::new(base.clone(), Limits::default());
        writer.append(0, UNIX_EPOCH, b"whole");
        writer.flush();
        let size = fs::metadata(&base).unwrap().len();
        writer.append(0, UNIX_EPOCH, b"interrupted");
        writer.flush();
        let file = OpenOptions::new().write(true).open(&base).unwrap();
        for cut in [1, 10, HEADER as u64 + 2] {
            file.set_len(size + cut).unwrap();
            let mut writer = Writer::reopen(base.clone(), Limits::default());
            assert!(writer.stored());
            writer.append(1, UNIX_EPOCH, b"next");
            writer.flush();
            assert_eq!(all(&base), [(0, b"whole".to_vec()), (1, b"next".to_vec())]);
        }
    }
}
