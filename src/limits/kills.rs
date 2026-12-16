//! Count the processes that the kernel killed for lack of memory, in all
//! containers together. One number saves looking at every container's own.
use super::parent;
use std::{
    fs::{self, File},
    os::unix::fs::FileExt,
    sync::{
        atomic::{AtomicU64, Ordering},
        OnceLock,
    },
};

static KNOWN: AtomicU64 = AtomicU64::new(0);

/// The total at the last look. It is never too high.
pub(super) fn known() -> u64 {
    KNOWN.load(Ordering::Relaxed)
}

/// Nothing if this host does not offer it.
pub(super) fn total() -> Option<u64> {
    static EVENTS: OnceLock<Option<File>> = OnceLock::new();
    let events = EVENTS.get_or_init(|| {
        // With this mount option a cgroup does not count its children.
        let mounts = fs::read_to_string("/proc/self/mounts").ok()?;
        let local = |line: &str| line.contains(" cgroup2 ") && line.contains("memory_localevents");
        if mounts.lines().any(local) || !parent::ready() {
            return None;
        }
        File::open(parent::path().ok()?.join("memory.events")).ok()
    });
    let mut text = [0; 512];
    let size = events.as_ref()?.read_at(&mut text, 0).ok()?;
    let total = count(std::str::from_utf8(&text[..size]).ok()?)?;
    KNOWN.store(total, Ordering::Relaxed);
    Some(total)
}

pub(super) fn count(events: &str) -> Option<u64> {
    let value = events.lines().find_map(|l| l.strip_prefix("oom_kill "))?;
    value.trim().parse().ok()
}
