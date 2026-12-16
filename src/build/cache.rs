//! What earlier builds produced. A key covers everything that can change a
//! step's result, so a hit needs no further comparison.
use crate::image::{
    digest::Hasher,
    layers::{self, Layer},
};
use anyhow::{Context, Result};
use std::{
    fs::{self, DirBuilder, File},
    io::{Read, Write},
    os::{fd::AsRawFd, unix::fs::DirBuilderExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// Change this whenever the same step could give a different result.
const VERSION: &str = "bolt-build-1";
const MAX_RECORD: u64 = 4096;

/// A key under construction. Every part is length-prefixed, so different
/// lists of parts never meet in one key.
pub struct Key(Hasher);

impl Key {
    pub fn new(kind: &str) -> Self {
        Self(Hasher::new()).part(VERSION).part(kind)
    }

    pub fn part(mut self, bytes: impl AsRef<[u8]>) -> Self {
        let bytes = bytes.as_ref();
        self.0.update(&(bytes.len() as u64).to_le_bytes());
        self.0.update(bytes);
        self
    }

    pub fn finish(self) -> String {
        self.0.finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub layer: Layer,
    /// When the step really ran, for the image history.
    pub created: String,
}

pub struct Cache {
    base: PathBuf,
    records: PathBuf,
    boot: String,
}

impl Cache {
    pub fn open(base: &Path) -> Result<Self> {
        let records = base.join("build/steps");
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&records)
            .context("creating the build cache")?;
        let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
        Ok(Self {
            base: base.to_owned(),
            records,
            boot: boot.trim().to_owned(),
        })
    }

    /// Where the digests of one context's files are kept.
    pub fn hashes(&self, context: &Path) -> PathBuf {
        use std::os::unix::ffi::OsStrExt;
        let name = Key::new("context")
            .part(context.as_os_str().as_bytes())
            .finish();
        self.records
            .with_file_name(format!("files-{}", &name[..32]))
    }

    /// A missing, damaged or unfinished record is a miss, never an error.
    pub fn get(&self, key: &str) -> Option<Hit> {
        let mut text = String::new();
        File::open(self.records.join(key))
            .ok()?
            .take(MAX_RECORD)
            .read_to_string(&mut text)
            .ok()?;
        let fields: Vec<&str> = text.strip_suffix('\n')?.split('\n').collect();
        let [layer, created, boot, time] = fields.as_slice() else {
            return None;
        };
        if !self.survives(boot, time.parse().ok()?) {
            return None;
        }
        let layer = Layer::from_key(&self.base, layer).ok()??;
        Some(Hit {
            layer,
            created: (*created).to_owned(),
        })
    }

    pub fn put(&self, key: &str, hit: &Hit) -> Result<()> {
        // Removing images must not remove what only the cache uses.
        let pin = format!("build-{}", hit.layer.key());
        if !self.base.join("pins").join(&pin).exists() {
            layers::pin(&self.base, &pin, std::slice::from_ref(&hit.layer))?;
        }
        let staged = self.records.join(format!(".{}", std::process::id()));
        fs::write(
            &staged,
            format!(
                "{}\n{}\n{}\n{}\n",
                hit.layer.key(),
                hit.created,
                self.boot,
                uptime()?
            ),
        )?;
        fs::rename(staged, self.records.join(key)).context("recording a build step")
    }

    fn synced(&self, boot: &str) -> PathBuf {
        // The text comes from a record, so never use it as a path directly.
        let name = Key::new("boot").part(boot).finish();
        self.records
            .with_file_name(format!("synced-{}", &name[..32]))
    }

    /// After a crash, only what a flush included can be trusted: the layers
    /// that were complete before the last finished flush began.
    fn survives(&self, boot: &str, time: u64) -> bool {
        let flushed = || fs::read_to_string(self.synced(boot)).ok()?.parse().ok();
        boot == self.boot || flushed().is_some_and(|start: u64| time < start)
    }

    /// Flush everything written so far. A restart of the machine discards the
    /// records that no finished flush includes.
    pub fn sync(&self) -> Result<()> {
        let start = uptime()?;
        let directory = File::open(&self.records)?;
        // SAFETY: a live descriptor.
        if unsafe { libc::syncfs(directory.as_raw_fd()) } < 0 {
            return Err(std::io::Error::last_os_error()).context("flushing the build cache");
        }
        let marker = self.synced(&self.boot);
        let staged = marker.with_extension(std::process::id().to_string());
        let mut file = File::create(&staged)?;
        file.write_all(start.to_string().as_bytes())?;
        file.sync_all()?;
        Ok(fs::rename(staged, marker)?)
    }
}

/// Nanoseconds since the machine started. Unlike the date, it never goes back.
fn uptime() -> Result<u64> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the structure is writable for the call.
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut time) } < 0 {
        return Err(std::io::Error::last_os_error()).context("reading the clock");
    }
    Ok(time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64)
}

/// The current time as RFC 3339 in UTC, with nanoseconds.
pub fn now() -> String {
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    timestamp(time.as_secs(), time.subsec_nanos())
}

fn timestamp(seconds: u64, nanoseconds: u32) -> String {
    let (days, rest) = (seconds / 86400, seconds % 86400);
    // Count years from March, so that a leap day is the last one.
    let shifted = days + 719_468;
    let era = shifted / 146_097;
    let day = shifted % 146_097;
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let date = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{date:02}T{:02}:{:02}:{:02}.{nanoseconds:09}Z",
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_calendar_dates() {
        for (seconds, expected) in [
            (0, "1970-01-01T00:00:00"),
            (951_782_399, "2000-02-28T23:59:59"),
            (951_782_400, "2000-02-29T00:00:00"),
            (1_709_251_200, "2024-03-01T00:00:00"),
            (4_102_444_799, "2099-12-31T23:59:59"),
        ] {
            assert_eq!(timestamp(seconds, 5), format!("{expected}.000000005Z"));
        }
    }

    #[test]
    fn a_crash_discards_what_was_not_flushed() -> Result<()> {
        let base = std::env::temp_dir().join(format!("bolt-records-{}", std::process::id()));
        let boot = |name: &str| -> Result<Cache> {
            Ok(Cache {
                boot: name.into(),
                ..Cache::open(&base)?
            })
        };
        let (first, second) = (boot("first")?, boot("second")?);
        let before = uptime()?;
        assert!(first.survives("first", before) && !second.survives("first", before));
        first.sync()?;
        // A later build of the same boot is not covered by the earlier flush.
        let after = uptime()?;
        assert!(second.survives("first", before) && !second.survives("first", after));
        first.sync()?;
        assert!(second.survives("first", after) && !second.survives("other", before));
        Ok(fs::remove_dir_all(base)?)
    }

    #[test]
    fn keys_separate_their_parts() {
        let key = |parts: &[&str]| {
            parts
                .iter()
                .fold(Key::new("x"), |key, part| key.part(part))
                .finish()
        };
        assert_ne!(key(&["ab", "c"]), key(&["a", "bc"]));
        assert_ne!(key(&["a"]), key(&["a", ""]));
    }
}
