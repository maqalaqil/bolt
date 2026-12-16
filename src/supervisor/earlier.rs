//! Projects of earlier versions are known only by a hash of their Compose
//! file's path. After that file moved, nothing connects them to it any more.
use super::{connect, project::OWNER, response};
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read},
    mem,
    os::{
        fd::AsRawFd,
        unix::{fs::MetadataExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    time::Duration,
};

/// Device and inode, which stay the same under every mount.
type Identity = (u64, u64);

/// Refuse to share a volume or a bind source with a running project of an
/// earlier version. Warn about the others, which may be this project too.
pub fn check_earlier(base: &Path, sources: &BTreeSet<PathBuf>) -> Result<()> {
    let running = running(base)?;
    if running.is_empty() {
        return Ok(());
    }
    let mut wanted = BTreeMap::new();
    for source in sources {
        match fs::metadata(source) {
            Ok(found) => {
                wanted.insert((found.dev(), found.ino()), source);
            }
            // Nothing can use a source that does not exist yet.
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e).with_context(|| format!("reading {}", source.display())),
        }
    }
    for (name, supervisor) in running {
        let stop = format!("bolt compose -p {name} down");
        // Only what is mounted right now can be compared.
        let before = services(base, &name)?;
        let mut complete = before.is_some();
        let parents = parents()?;
        let mut seen = BTreeSet::new();
        for process in descendants(&parents, supervisor) {
            let own = own_program(process, supervisor);
            let Some(mounts) = mounts(process) else {
                complete = false;
                continue;
            };
            // A process that ended meanwhile showed nothing or only a part.
            if own && own_program(process, supervisor) {
                seen.insert(process);
            }
            for mounted in mounts {
                if let Some(source) = wanted.get(&mounted) {
                    bail!(
                        "a project that an earlier version of Bolt started is still running and uses {}. Stop it first with {stop}",
                        source.display()
                    );
                }
            }
        }
        // The supervisor can list a service that ended a moment ago.
        let shown = |service: &u32| {
            let mut tree = descendants(&parents, *service);
            tree.push(*service);
            tree.iter().any(|process| seen.contains(process))
        };
        complete &= before.iter().flatten().all(shown);
        ensure!(
            wanted.is_empty() || complete && services(base, &name)? == before,
            "a project that an earlier version of Bolt started is still running, and Bolt cannot tell whether it uses the same data because a service is restarting or cannot be read. Stop it first with {stop}"
        );
        eprintln!("bolt: warning: a project that an earlier version of Bolt started is still running. If its Compose file was moved or renamed, this may be the same project. Stop it with {stop}");
    }
    Ok(())
}

/// Names and process IDs of the supervisors that did not record a file.
fn running(base: &Path) -> Result<Vec<(String, u32)>> {
    let services = base.join("services");
    let entries = match fs::read_dir(&services) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).context("listing projects"),
    };
    let mut out = Vec::new();
    for entry in entries {
        let key = entry?.file_name().into_string().unwrap_or_default();
        let Some(name) = key.strip_prefix("compose-") else {
            continue;
        };
        let hash = name.len() == 20 && name.bytes().all(|b| b.is_ascii_hexdigit());
        if !hash || services.join(&key).join(OWNER).try_exists()? {
            continue;
        }
        // A project that does not answer has ended.
        if let Ok(stream) = connect(base, &key) {
            out.push((name.to_owned(), peer(&stream)?));
        }
    }
    out.sort();
    Ok(out)
}

/// The processes of a running project's services, unless one of them waits
/// for a start and therefore has none.
fn services(base: &Path, name: &str) -> Result<Option<Vec<u32>>> {
    let key = format!("compose-{name}");
    let mut text = String::new();
    response(base, &key, "ps ", Duration::ZERO)?.read_to_string(&mut text)?;
    Ok(processes(&text))
}

fn processes(list: &str) -> Option<Vec<u32>> {
    let mut out = Vec::new();
    for line in list.lines().skip(1) {
        let mut fields = line.split('\t').skip(1);
        let (process, status) = (fields.next()?, fields.next()?);
        if process != "-" {
            out.push(process.parse().ok()?);
        } else if !status.starts_with("exited") {
            return None;
        }
    }
    Some(out)
}

/// The process that listens on the other end.
fn peer(stream: &UnixStream) -> Result<u32> {
    // SAFETY: plain integers, for which zero is valid.
    let mut found: libc::ucred = unsafe { mem::zeroed() };
    let mut size = mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the buffer and its size describe one ucred.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut found).cast(),
            &mut size,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error()).context("identifying a running project");
    }
    Ok(found.pid as u32)
}

/// The parent of every visible process.
fn parents() -> Result<BTreeMap<u32, u32>> {
    let mut out = BTreeMap::new();
    for entry in fs::read_dir("/proc").context("listing processes")? {
        let name = entry?.file_name();
        let Some(process) = name.to_str().and_then(|name| name.parse().ok()) else {
            continue;
        };
        // The process may be gone already.
        if let Ok(stat) = fs::read_to_string(format!("/proc/{process}/stat")) {
            out.extend(parent(&stat).map(|parent| (process, parent)));
        }
    }
    Ok(out)
}

/// The program's name is in parentheses and can contain anything.
fn parent(stat: &str) -> Option<u32> {
    let (_, rest) = stat.rsplit_once(')')?;
    rest.split_whitespace().nth(1)?.parse().ok()
}

fn descendants(parents: &BTreeMap<u32, u32>, root: u32) -> Vec<u32> {
    let mut out = vec![root];
    let mut next = 0;
    while let Some(parent) = out.get(next).copied() {
        let children = parents.iter().filter(|(_, of)| **of == parent);
        out.extend(children.map(|(process, _)| *process));
        next += 1;
    }
    out.remove(0);
    out
}

/// Whether a process runs the container's program. Bolt's own processes may
/// still see the host's mounts.
fn own_program(process: u32, supervisor: u32) -> bool {
    let program = |process: u32| {
        let found = fs::metadata(format!("/proc/{process}/exe")).ok()?;
        Some((found.dev(), found.ino()))
    };
    let own = program(process);
    own.is_some() && own != program(supervisor)
}

/// What is mounted in a container, or nothing if this user may not know. A
/// process can also end while this reads it.
fn mounts(process: u32) -> Option<Vec<Identity>> {
    let denied = |e: &io::Error| e.kind() == io::ErrorKind::PermissionDenied;
    let text = match fs::read_to_string(format!("/proc/{process}/mountinfo")) {
        Err(e) if denied(&e) => return None,
        text => text.unwrap_or_default(),
    };
    let root = PathBuf::from(format!("/proc/{process}/root"));
    let mut out = Vec::new();
    for point in text.lines().filter_map(|line| line.split(' ').nth(4)) {
        let inside = unescape(point);
        match fs::metadata(root.join(inside.trim_start_matches('/'))) {
            Ok(found) if point != "/" => out.push((found.dev(), found.ino())),
            Err(e) if denied(&e) => return None,
            _ => (),
        }
    }
    Some(out)
}

/// The kernel writes spaces, tabs, newlines and backslashes in octal.
fn unescape(text: &str) -> String {
    [
        ("\\040", " "),
        ("\\011", "\t"),
        ("\\012", "\n"),
        ("\\134", "\\"),
    ]
    .iter()
    .fold(text.to_owned(), |text, (code, c)| text.replace(code, c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_trees_survive_odd_program_names() {
        assert_eq!(parent("7 (a) S 3) (x) S 42 7 7"), Some(42));
        assert_eq!(parent("7 (broken"), None);
        let tree = BTreeMap::from([(1, 0), (5, 1), (6, 5), (7, 6), (8, 1)]);
        assert_eq!(descendants(&tree, 5), [6, 7]);
        let list = "SERVICE\tPID\tSTATUS\na\t12\trunning [restarts=1]\nb\t-\texited (0)\n";
        assert_eq!(processes(list), Some(vec![12]));
        for odd in ["restarting (exit 1) [restarts=3]", "starting", "pending"] {
            assert_eq!(processes(&format!("{list}c\t-\t{odd}\n")), None);
        }
        assert_eq!(unescape("/a\\040b\\134c"), "/a b\\c");
    }
}
