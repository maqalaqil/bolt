//! Mac folders at their Mac paths, and the file changes made on the Mac.
use crate::sys;
use std::{
    collections::HashMap,
    ffi::CString,
    fs::{self, File},
    io::{self, Read},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Component, Path},
};

const PORT: u32 = 4224;
const FLAGS: libc::c_ulong = libc::MS_NODEV | libc::MS_NOSUID;
/// These folders exist in the read-only image as places to mount.
const ROOTS: [&str; 3] = ["/Users", "/Volumes", "/private"];
/// macOS links these names to /private. Containers get real folders, because
/// the engine refuses links in the path of a bind mount.
const ALIASES: [(&str, &str); 2] = [
    ("/private/tmp", "/tmp"),
    ("/private/var/folders", "/var/folders"),
];

pub fn folders(arguments: &str) -> Vec<&str> {
    let Some(list) = arguments
        .split_ascii_whitespace()
        .find_map(|word| word.strip_prefix("bolt.shares="))
    else {
        return Vec::new();
    };
    list.split(',').filter(|path| plain(path)).collect()
}

fn plain(path: &str) -> bool {
    path.starts_with('/')
        && Path::new(path)
            .components()
            .skip(1)
            .all(|part| matches!(part, Component::Normal(_)))
}

static GRANTED: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// Folders that Docker clients may mount. They reach only files that the Mac
/// user who owns the Docker socket can open anyway.
pub fn granted() -> &'static [String] {
    GRANTED.get().map_or(&[], Vec::as_slice)
}

pub fn mount_all(arguments: &str) -> io::Result<()> {
    let folders = folders(arguments);
    let mut granted = Vec::new();
    for root in ROOTS {
        if folders
            .iter()
            .any(|folder| Path::new(folder).starts_with(root))
        {
            sys::mount("tmpfs", root, "tmpfs", FLAGS, "mode=755,size=64k")?;
        }
    }
    for (number, folder) in folders.iter().enumerate() {
        if !ROOTS.iter().any(|root| Path::new(folder).starts_with(root)) {
            eprintln!("Bolt Linux: {folder} cannot be shared from this location");
            continue;
        }
        fs::create_dir_all(folder)?;
        sys::mount(&format!("mac{number}"), folder, "virtiofs", FLAGS, "")?;
        granted.push(folder.to_string());
        for (source, alias) in ALIASES {
            if source == *folder {
                sys::mount(source, alias, "", libc::MS_BIND, "")?;
                granted.push(alias.to_owned());
            }
        }
    }
    let _ = GRANTED.set(granted);
    Ok(())
}

/// Setting a modification time to its current value changes nothing in the
/// file, but Linux reports it to watchers as a modification. The Mac reports
/// this access in turn, so each version of a file is announced only once.
fn announce(path: &Path, seen: &mut HashMap<Vec<u8>, (i64, i64, u64)>) {
    const REMEMBERED: usize = 4096;
    let Ok(status) = fs::symlink_metadata(path) else {
        return;
    };
    let version = (status.mtime(), status.mtime_nsec(), status.size());
    if seen.len() >= REMEMBERED {
        seen.clear();
    }
    if seen.insert(path.as_os_str().as_bytes().to_vec(), version) == Some(version) {
        return;
    }
    let Ok(name) = CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    let times = [
        libc::timespec {
            tv_sec: 0,
            tv_nsec: libc::UTIME_OMIT,
        },
        libc::timespec {
            tv_sec: version.0,
            tv_nsec: version.1,
        },
    ];
    // SAFETY: the path and both times live for the duration of the call.
    unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            name.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
}

fn receive(mut mac: File) -> io::Result<()> {
    let mut seen = HashMap::new();
    loop {
        let mut size = [0u8; 4];
        mac.read_exact(&mut size)?;
        let size = u32::from_be_bytes(size) as usize;
        if size > 1 << 16 {
            return Err(io::Error::other("invalid list of changes"));
        }
        let mut paths = vec![0; size];
        mac.read_exact(&mut paths)?;
        for path in paths
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
        {
            let path = Path::new(std::ffi::OsStr::from_bytes(path));
            announce(path, &mut seen);
            // A watched folder also needs to learn about removed names.
            if let Some(parent) = path
                .parent()
                .filter(|_| fs::symlink_metadata(path).is_err())
            {
                announce(parent, &mut seen);
            }
        }
    }
}

pub fn watch(listener: File) {
    std::thread::spawn(move || loop {
        match sys::accept(&listener) {
            Ok(Some(mac)) => {
                let _ = receive(mac);
            }
            Ok(None) => {}
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(100)),
        }
    });
}

pub fn listen() -> io::Result<File> {
    sys::listen(PORT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_only_plain_absolute_folders() {
        assert_eq!(
            folders("quiet bolt.shares=/Users/a,/private/tmp"),
            ["/Users/a", "/private/tmp"]
        );
        assert!(folders("bolt.shares=relative,/a/../b,").is_empty());
        assert!(folders("quiet").is_empty());
    }
}
