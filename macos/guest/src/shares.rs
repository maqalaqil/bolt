//! Mac folders at their Mac paths, and the file changes made on the Mac.
use crate::sys;
use std::{
    collections::{HashMap, HashSet},
    ffi::{CString, OsStr},
    fs::{self, File},
    io::{self, Read},
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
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

static SHARED: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
static GRANTED: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
static API_PROXIES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// A boot-only grant from the Mac helper. Never infer it from files on a share.
pub fn api_proxies() -> &'static [String] {
    API_PROXIES.get().map_or(&[], Vec::as_slice)
}

fn proxy_paths(arguments: &str) -> Option<Vec<String>> {
    let mut aliases = Vec::new();
    for hex in arguments
        .split_ascii_whitespace()
        .filter_map(|word| word.strip_prefix("bolt.api_socket="))
    {
        if aliases.len() == 2
            || hex.len() > 206
            || hex.len() % 2 != 0
            || !hex.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return None;
        }
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
            .collect::<Option<Vec<_>>>()?;
        let path = String::from_utf8(bytes).ok()?;
        if !plain(&path)
            || !path.ends_with("/docker.sock")
            || path.contains('\0')
            || path.contains("//")
            || path.contains("/./")
        {
            return None;
        }
        aliases.push(path);
    }
    Some(aliases)
}

/// Folders that Docker clients may mount. They reach only files that the Mac
/// user who owns the Docker socket can open anyway.
pub fn granted() -> &'static [String] {
    GRANTED.get().map_or(&[], Vec::as_slice)
}

pub fn mount_all(arguments: &str) -> io::Result<()> {
    let _ = API_PROXIES.set(proxy_paths(arguments).unwrap_or_default());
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
    let _ = SHARED.set(folders.iter().map(ToString::to_string).collect());
    let _ = GRANTED.set(granted);
    Ok(())
}

/// The Mac folders that running containers have mounted. Only these matter:
/// the rest of the home folder must never be touched from here.
fn mounted(folders: &[String]) -> Vec<PathBuf> {
    let own = root_device("/proc/self/mountinfo");
    let mut namespaces = HashSet::new();
    let mut found = Vec::new();
    let Ok(processes) = fs::read_dir("/proc") else {
        return found;
    };
    for process in processes.flatten() {
        let path = process.path();
        let Ok(namespace) = fs::read_link(path.join("ns/mnt")) else {
            continue;
        };
        if !namespaces.insert(namespace) {
            continue;
        }
        let Ok(mounts) = fs::read_to_string(path.join("mountinfo")) else {
            continue;
        };
        // Programs of the engine itself still see the root of this system.
        if device_at_root(&mounts) == own {
            continue;
        }
        found.extend(binds(&mounts, folders));
    }
    found
}

fn root_device(path: &str) -> Option<String> {
    device_at_root(&fs::read_to_string(path).ok()?)
}

/// The device of the last mount on `/`, which hides earlier ones.
fn device_at_root(mounts: &str) -> Option<String> {
    mounts.lines().rev().find_map(|line| {
        let fields: Vec<_> = line.split(' ').collect();
        (fields.get(4) == Some(&"/")).then(|| fields[2].to_owned())
    })
}

/// A line reads: ID PARENT DEVICE ROOT TARGET OPTIONS... - TYPE SOURCE OPTIONS.
fn binds(mounts: &str, folders: &[String]) -> Vec<PathBuf> {
    mounts
        .lines()
        .filter_map(|line| {
            let (mount, filesystem) = line.split_once(" - ")?;
            let tag = filesystem.strip_prefix("virtiofs mac")?;
            let folder = folders.get(tag.split(' ').next()?.parse::<usize>().ok()?)?;
            let root = unescape(mount.split(' ').nth(3)?);
            let inside = Path::new(OsStr::from_bytes(&root)).strip_prefix("/").ok()?;
            Some(Path::new(folder).join(inside))
        })
        .collect()
}

/// The kernel writes spaces and some other bytes as a backslash and three
/// octal digits.
fn unescape(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let code = (bytes[at] == b'\\')
            .then(|| text.get(at + 1..at + 4))
            .flatten()
            .and_then(|digits| u8::from_str_radix(digits, 8).ok());
        out.push(code.unwrap_or(bytes[at]));
        at += if code.is_some() { 4 } else { 1 };
    }
    out
}

type Version = (i64, i64, u64);

/// Setting a modification time to its current value changes nothing in the
/// file, but Linux reports it to watchers as a modification. The Mac reports
/// this access in turn, so each version of a file is announced only once.
fn announce(path: &Path, seen: &mut HashMap<Vec<u8>, Version>) {
    const REMEMBERED: usize = 4096;
    let Ok(name) = CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    // Cached attributes could hide the change, or put an old time back.
    let Ok(version) = sys::fresh_version(&name) else {
        return;
    };
    if seen.len() >= REMEMBERED {
        seen.clear();
    }
    if seen.insert(name.as_bytes().to_vec(), version) != Some(version) {
        let _ = sys::set_modified(&name, version.0, version.1);
    }
}

fn receive(mut mac: File, folders: &[String]) -> io::Result<()> {
    const REFRESH: Duration = Duration::from_millis(500);
    let mut seen = HashMap::new();
    let mut active = Vec::new();
    let mut checked: Option<Instant> = None;
    loop {
        let mut size = [0u8; 4];
        mac.read_exact(&mut size)?;
        let size = u32::from_be_bytes(size) as usize;
        if size > 1 << 16 {
            return Err(io::Error::other("invalid list of changes"));
        }
        let mut paths = vec![0; size];
        mac.read_exact(&mut paths)?;
        if checked.is_none_or(|time| time.elapsed() > REFRESH) {
            active = mounted(folders);
            checked = Some(Instant::now());
        }
        for path in paths.split(|byte| *byte == 0) {
            let path = Path::new(OsStr::from_bytes(path));
            if !active.iter().any(|folder| path.starts_with(folder)) {
                continue;
            }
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
            // After a sleep the Mac opens a new connection.
            Ok(Some(mac)) => {
                std::thread::spawn(move || receive(mac, SHARED.get().map_or(&[], Vec::as_slice)));
            }
            Ok(None) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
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
    fn invalid_proxy_arguments_never_grant_even_a_partial_alias_list() {
        let arg = |path: &str| {
            format!(
                "bolt.api_socket={}",
                path.as_bytes()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            )
        };
        let good = arg("/tmp/Bolt Linux/docker.sock");
        let real = arg("/private/tmp/Bolt Linux/docker.sock");
        assert_eq!(proxy_paths("quiet").unwrap(), Vec::<String>::new());
        assert_eq!(
            proxy_paths(&format!("{good} {real}")).unwrap(),
            [
                "/tmp/Bolt Linux/docker.sock",
                "/private/tmp/Bolt Linux/docker.sock"
            ]
        );
        for invalid in [
            "bolt.api_socket=+f".to_owned(),
            "bolt.api_socket=0".to_owned(),
            "bolt.api_socket=ff".to_owned(),
            arg("relative/docker.sock"),
            arg("/tmp/../docker.sock"),
            arg("/tmp/./docker.sock"),
            arg("/tmp//docker.sock"),
            arg("/tmp/other.sock"),
            arg("/tmp/\0/docker.sock"),
            format!("{real} {good}"),
            arg(&format!("/{}/docker.sock", "a".repeat(100))),
        ] {
            assert!(
                proxy_paths(&format!("{good} {invalid}")).is_none(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn takes_only_plain_absolute_folders() {
        assert_eq!(
            folders("quiet bolt.shares=/Users/a,/private/tmp"),
            ["/Users/a", "/private/tmp"]
        );
        assert!(folders("bolt.shares=relative,/a/../b,").is_empty());
        assert!(folders("quiet").is_empty());
    }

    #[test]
    fn finds_only_mounted_folders() {
        let shared = ["/Users/a".to_owned(), "/private/tmp".to_owned()];
        let mounts = "30 29 0:40 / / rw - overlay overlay rw\n\
            31 30 0:27 /my\\040app /work rw,nosuid - virtiofs mac0 rw\n\
            32 30 0:28 / /tmp ro master:3 - virtiofs mac1 rw\n\
            33 30 0:29 /x /x rw - virtiofs mac7 rw\n\
            34 30 0:30 /y /y rw - tmpfs tmpfs rw\n";
        assert_eq!(
            binds(mounts, &shared),
            [Path::new("/Users/a/my app"), Path::new("/private/tmp")]
        );
        assert_eq!(device_at_root(mounts).as_deref(), Some("0:40"));
    }
}
