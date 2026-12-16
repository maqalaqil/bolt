//! Hide or protect the parts of /proc and /sys that describe or control the
//! host instead of the container. The lists match Docker Engine.
use super::{capabilities::Privileges, mount};
use anyhow::{bail, ensure, Context, Result};
use std::{ffi::CStr, fs, io, path::Path};

const FLAGS: libc::c_ulong = libc::MS_NODEV | libc::MS_NOSUID | libc::MS_NOEXEC;

/// Readable, but never writable.
const READ_ONLY: [&CStr; 5] = [
    c"proc/bus",
    c"proc/fs",
    c"proc/irq",
    c"proc/sys",
    c"proc/sysrq-trigger",
];

/// Empty for the container. Those that are directories come with `true`.
const MASKED: [(&CStr, bool); 12] = [
    (c"proc/acpi", true),
    (c"proc/asound", true),
    (c"proc/interrupts", false),
    (c"proc/kcore", false),
    (c"proc/keys", false),
    (c"proc/latency_stats", false),
    (c"proc/sched_debug", false),
    (c"proc/scsi", true),
    (c"proc/timer_list", false),
    (c"proc/timer_stats", false),
    (c"sys/devices/virtual/powercap", true),
    (c"sys/firmware", true),
];

/// Docker clients send empty lists for `--security-opt systempaths=unconfined`.
pub(crate) fn unconfined(host: &serde_json::Value) -> Result<bool> {
    let empty = |key: &str| match &host[key] {
        serde_json::Value::Null => Ok(false),
        serde_json::Value::Array(paths) if paths.is_empty() => Ok(true),
        _ => bail!("{key} must be null for Docker's list or empty for none"),
    };
    let (masked, read_only) = (empty("MaskedPaths")?, empty("ReadonlyPaths")?);
    ensure!(
        masked == read_only,
        "MaskedPaths and ReadonlyPaths must both be null or both be empty"
    );
    Ok(masked)
}

fn listed<'a>(paths: impl Iterator<Item = &'a CStr>, privileges: &Privileges) -> Vec<String> {
    if privileges.privileged || privileges.paths_unconfined {
        return Vec::new();
    }
    paths
        .map(|path| format!("/{}", path.to_string_lossy()))
        .collect()
}

/// The lists for `docker inspect`.
pub(crate) fn masked(privileges: &Privileges) -> Vec<String> {
    listed(MASKED.iter().map(|(path, _)| *path), privileges)
}

pub(crate) fn read_only(privileges: &Privileges) -> Vec<String> {
    listed(READ_ONLY.into_iter(), privileges)
}

/// Mount a process filesystem in the new root. A program can change its own
/// entries. Only an unconfined one can change settings of its namespaces.
pub(super) fn mount_proc(unconfined: bool) -> Result<()> {
    mount(c"proc", c"proc", c"proc", FLAGS, None)?;
    if unconfined {
        return Ok(());
    }
    // A bind mount copies the flags of its source. Protecting the source for
    // a moment saves a second call for each path.
    let protect = libc::MS_BIND | libc::MS_REMOUNT | FLAGS;
    mount(c"none", c"proc", c"", protect | libc::MS_RDONLY, None)?;
    for path in READ_ONLY {
        present(mount(path, path, c"", libc::MS_BIND, None))?;
    }
    mount(c"none", c"proc", c"", protect, None)
}

/// Cover the masked paths. /proc, /sys and /dev/null must be in place.
pub(super) fn mask() -> Result<()> {
    let mut empty = None;
    for (path, directory) in MASKED {
        cover(path, directory, &mut empty)?;
    }
    // Only some x86 machines report how often each processor throttled.
    if Path::new("sys/devices/system/cpu/cpu0/thermal_throttle").exists() {
        for entry in fs::read_dir("sys/devices/system/cpu")? {
            let path = entry?.path().join("thermal_throttle");
            let path = std::ffi::CString::new(path.into_os_string().into_encoded_bytes())?;
            cover(&path, true, &mut empty)?;
        }
    }
    Ok(())
}

/// Put /dev/null over a file, or the same empty directory over directories.
/// The kernel undoes a mount of the wrong kind slowly, so the likely kind
/// comes first. The other one is for a kernel that differs.
fn cover(path: &CStr, directory: bool, empty: &mut Option<std::ffi::CString>) -> Result<()> {
    let result = cover_as(path, directory, empty);
    match result.as_ref().map_err(kind) {
        Err(Some(io::ErrorKind::NotADirectory)) => present(cover_as(path, !directory, empty)),
        _ => present(result),
    }
}

fn cover_as(path: &CStr, directory: bool, empty: &mut Option<std::ffi::CString>) -> Result<()> {
    if !directory {
        return mount(c"dev/null", path, c"", libc::MS_BIND, None);
    }
    if let Some(empty) = empty {
        return mount(empty, path, c"", libc::MS_BIND, None);
    }
    let flags = FLAGS | libc::MS_RDONLY;
    let options = Some(c"size=4k,nr_inodes=1");
    mount(c"tmpfs", path, c"tmpfs", flags, options)?;
    *empty = Some(path.to_owned());
    Ok(())
}

fn kind(error: &anyhow::Error) -> Option<io::ErrorKind> {
    error.downcast_ref::<io::Error>().map(io::Error::kind)
}

/// Kernels differ in the files they offer.
fn present(result: Result<()>) -> Result<()> {
    match result {
        Err(e) if kind(&e) == Some(io::ErrorKind::NotFound) => Ok(()),
        result => result.context("protecting a kernel path"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn clients_choose_all_paths_or_none() {
        assert!(!unconfined(&json!({})).unwrap());
        assert!(!unconfined(&json!({"MaskedPaths": null, "ReadonlyPaths": null})).unwrap());
        assert!(unconfined(&json!({"MaskedPaths": [], "ReadonlyPaths": []})).unwrap());
        for host in [
            json!({"MaskedPaths": []}),
            json!({"MaskedPaths": ["/proc/keys"], "ReadonlyPaths": []}),
            json!({"MaskedPaths": "none", "ReadonlyPaths": []}),
        ] {
            assert!(unconfined(&host).is_err(), "{host}");
        }
    }
}
