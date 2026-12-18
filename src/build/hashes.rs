//! Content digests of context files. An unchanged file is not read again: the
//! saved digest counts while inode, size and both times stay the same.
//!
//! A file can change twice within one tick of the filesystem's clock. Digests
//! of files that changed just before a scan are therefore never saved, except
//! in a context that only Bolt writes: it replaces a file only in a later
//! build, never within the same tick.
use super::{
    beneath,
    tree::{Entry, Item, Type},
};
use crate::image::digest::Hasher;
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const MAGIC: &[u8; 8] = b"BOLTHSH1";
const RECORD: usize = 7 * 8 + 32;
const MAX_SAVED: u64 = 1 << 30;
/// Covers filesystems and network shares that only keep whole seconds.
const SETTLE: i64 = 3;
/// Below this, starting threads costs more than it saves.
const PARALLEL: u64 = 1 << 20;

type Key = [i64; 7];

fn key(entry: &Entry) -> Key {
    [
        entry.inode.0 as i64,
        entry.inode.1 as i64,
        entry.size as i64,
        entry.mtime.0,
        entry.mtime.1,
        entry.ctime.0,
        entry.ctime.1,
    ]
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    let mut hash = Hasher::new();
    hash.update(bytes);
    hash.bytes()
}

#[derive(Default)]
pub struct Hashes {
    file: Option<PathBuf>,
    saved: HashMap<Key, [u8; 32]>,
    used: HashMap<Key, [u8; 32]>,
    changed: bool,
    /// Save digests of new files too.
    private: bool,
}

impl Hashes {
    /// Other stages are identified without reading this file.
    pub fn none() -> Self {
        Self::default()
    }

    /// A missing or damaged file only costs time.
    pub fn load(path: &Path) -> Self {
        let mut hashes = Self {
            file: Some(path.to_owned()),
            ..Self::default()
        };
        let Ok(bytes) = File::open(path).and_then(|file| {
            let mut bytes = Vec::new();
            file.take(MAX_SAVED).read_to_end(&mut bytes)?;
            Ok(bytes)
        }) else {
            return hashes;
        };
        let Some(records) = bytes.strip_prefix(MAGIC) else {
            return hashes;
        };
        let (records, sum) = records.split_at(records.len().saturating_sub(32));
        if records.len() % RECORD != 0 || digest(records) != sum {
            return hashes;
        }
        for record in records.chunks_exact(RECORD) {
            let mut key = [0; 7];
            for (slot, bytes) in key.iter_mut().zip(record.chunks_exact(8)) {
                *slot = i64::from_le_bytes(bytes.try_into().expect("eight bytes"));
            }
            let digest = record[56..].try_into().expect("a SHA-256 digest");
            hashes.saved.insert(key, digest);
        }
        hashes
    }

    /// For a context that only Bolt writes.
    pub fn private(self, private: bool) -> Self {
        Self { private, ..self }
    }

    /// Set the content of every regular file.
    pub fn fill(&mut self, root: &File, items: &mut [Item]) -> Result<()> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_secs() as i64);
        let mut work: Vec<&mut Entry> = Vec::new();
        for entry in items.iter_mut().flat_map(|item| &mut item.entries) {
            if entry.kind != Type::File {
                continue;
            }
            let key = key(entry);
            match self.used.get(&key).or_else(|| self.saved.get(&key)) {
                Some(digest) => {
                    entry.content = digest.to_vec();
                    self.used.insert(key, *digest);
                }
                None => work.push(entry),
            }
        }
        let total: u64 = work.iter().map(|entry| entry.size).sum();
        let workers = if total < PARALLEL {
            1
        } else {
            std::thread::available_parallelism()
                .map_or(1, usize::from)
                .min(16)
        };
        // Every worker takes the next file. All threads end before this
        // returns, so the caller can fork again.
        let digests: Vec<Vec<(usize, Key, [u8; 32])>> = {
            let next = AtomicUsize::new(0);
            let work = &work;
            let run = || -> Result<Vec<(usize, Key, [u8; 32])>> {
                let mut done = Vec::new();
                let mut buffer = vec![0; 128 * 1024];
                loop {
                    let at = next.fetch_add(1, Ordering::Relaxed);
                    let Some(entry) = work.get(at) else {
                        return Ok(done);
                    };
                    let (key, digest) = hash(root, entry, &mut buffer)
                        .with_context(|| format!("reading {:?}", entry.source))?;
                    done.push((at, key, digest));
                }
            };
            std::thread::scope(|scope| {
                let others: Vec<_> = (1..workers).map(|_| scope.spawn(run)).collect();
                let mut all = vec![run()];
                all.extend(
                    others
                        .into_iter()
                        .map(|thread| thread.join().expect("hash worker panicked")),
                );
                all.into_iter().collect::<Result<_>>()
            })?
        };
        for (at, key, digest) in digests.into_iter().flatten() {
            work[at].content = digest.to_vec();
            // The times in the key come from the open file itself.
            if self.private || key[3].max(key[5]) < now - SETTLE {
                self.used.insert(key, digest);
                self.changed = true;
            }
        }
        Ok(())
    }

    /// Keep only the files this build used, so the record cannot grow.
    pub fn store(&self) -> Result<()> {
        let Some(path) = &self.file else {
            return Ok(());
        };
        if !self.changed {
            return Ok(());
        }
        let mut bytes = Vec::with_capacity(self.used.len() * RECORD + 40);
        bytes.extend_from_slice(MAGIC);
        for (key, digest) in &self.used {
            key.iter()
                .for_each(|n| bytes.extend_from_slice(&n.to_le_bytes()));
            bytes.extend_from_slice(digest);
        }
        let sum = digest(&bytes[MAGIC.len()..]);
        bytes.extend_from_slice(&sum);
        let staged = path.with_extension(format!("new-{}", std::process::id()));
        File::create(&staged)?.write_all(&bytes)?;
        fs::rename(staged, path)?;
        Ok(())
    }
}

// Stat before and after reading. A file that changes meanwhile gets a key of
// its final state and is too recent to be saved.
fn hash(root: &File, entry: &Entry, buffer: &mut [u8]) -> Result<(Key, [u8; 32])> {
    use std::os::unix::fs::MetadataExt;
    let mut file = beneath::open(
        root,
        &entry.source,
        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK,
    )??;
    let mut hash = Hasher::new();
    loop {
        match file.read(buffer) {
            Ok(0) => break,
            Ok(count) => hash.update(&buffer[..count]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    let meta = file.metadata()?;
    let key = [
        meta.dev() as i64,
        meta.ino() as i64,
        meta.size() as i64,
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    ];
    Ok((key, hash.bytes()))
}
