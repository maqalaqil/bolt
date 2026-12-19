//! Map namespace root to the launcher and nonzero IDs to ranges delegated
//! to that launcher. Only the distribution's mapping helpers authorize IDs.
//!
//! The helpers are setuid programs, too slow to run for every container.
//! One idle process per login account keeps a fully mapped user namespace
//! alive. Launchers join it and create the remaining namespaces inside.
use super::check;
use anyhow::{ensure, Context, Result};
use std::{
    ffi::OsString,
    fs::{self, DirBuilder, File},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            fs::{symlink, DirBuilderExt, MetadataExt},
            net::UnixStream,
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
    time::Duration,
};

pub(crate) const IDS: u32 = 65536;
// Only the single-threaded launcher changes this, before its first clone.
static JOINED: AtomicBool = AtomicBool::new(false);
static REASON: OnceLock<String> = OnceLock::new();

fn range(text: &str, login: &str, uid: u32, own_id: u32) -> Result<u32> {
    let numeric = uid.to_string();
    text.lines()
        .find_map(|line| {
            let mut parts = line.split(':');
            let name = parts.next()?;
            if name != login && name != numeric {
                return None;
            }
            let start = parts.next()?.parse::<u32>().ok()?;
            let count = parts.next()?.parse::<u32>().ok()?;
            let end = start.checked_add(IDS)?;
            (parts.next().is_none() && start > 0 && count >= IDS && !(start..end).contains(&own_id))
                .then_some(start)
        })
        .context("need 65536 contiguous subordinate IDs delegated to the current user")
}

const HELPERS: [&str; 2] = ["/usr/bin/newuidmap", "/usr/bin/newgidmap"];

struct Delegation {
    uid: u32,
    gid: u32,
    subuid: u32,
    subgid: u32,
}

impl Delegation {
    fn prepare(uid: u32, gid: u32) -> Result<Self> {
        ensure!(uid != 0, "run Bolt from an unprivileged account");
        // Without the helpers, starting a keeper would fail on every launch.
        for helper in HELPERS {
            let usable =
                fs::metadata(helper).is_ok_and(|file| file.is_file() && file.mode() & 0o111 != 0);
            ensure!(usable, "missing {helper}, install the uidmap package");
        }
        let accounts = fs::read_to_string("/etc/passwd")?;
        let name = accounts
            .lines()
            .find_map(|record| {
                let mut fields = record.split(':');
                let name = fields.next()?;
                (fields.nth(1)?.parse::<u32>().ok()? == uid).then_some(name)
            })
            .context("no local account for subordinate UID and GID mappings")?;
        let delegated =
            |path: &str, own| -> Result<_> { range(&fs::read_to_string(path)?, name, uid, own) };
        let subuid = delegated("/etc/subuid", uid).context("checking /etc/subuid")?;
        let subgid = delegated("/etc/subgid", gid).context("checking /etc/subgid")?;
        Ok(Self {
            uid,
            gid,
            subuid,
            subgid,
        })
    }

    fn install(&self, pid: libc::pid_t) -> Result<()> {
        // The launcher's unreaped child owns this PID until install returns.
        // Always use the system path and a clean environment, never PATH or
        // content from an image. The helpers enforce the kernel mapping rules.
        let [uidmap, gidmap] = HELPERS;
        for (program, kind, caller, first) in [
            (uidmap, "uid", self.uid, self.subuid),
            (gidmap, "gid", self.gid, self.subgid),
        ] {
            let status = Command::new(program)
                .env_clear()
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .arg(pid.to_string())
                .arg("0")
                .arg(caller.to_string())
                .args(["1", "1"])
                .arg(first.to_string())
                .arg(IDS.to_string())
                .status()
                .with_context(|| format!("starting {program} to map subordinate IDs"))?;
            ensure!(status.success(), "{program} failed to map subordinate IDs");
            let file = format!("/proc/{pid}/{kind}_map");
            let map = fs::read_to_string(&file)?;
            let ids = map
                .split_ascii_whitespace()
                .map(str::parse::<u32>)
                .collect::<Result<Vec<_>, _>>()?;
            ensure!(
                ids == [0, caller, 1, 1, first, IDS],
                "unexpected mapping in {file}"
            );
        }
        Ok(())
    }
}

/// Check the helpers and the delegated ranges without starting a keeper.
pub(crate) fn delegated() -> Result<()> {
    // SAFETY: these calls have no arguments or failure mode.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    Delegation::prepare(uid, gid).map(drop)
}

/// True once this process and all of its children can use every container ID.
pub(crate) fn mapped() -> bool {
    JOINED.load(Ordering::Relaxed)
}

/// A container shares the launcher's mapped namespace. Without delegated
/// IDs each container gets its own namespace with just one mapped identity.
pub(crate) fn namespace_flag() -> i32 {
    if mapped() {
        0
    } else {
        libc::CLONE_NEWUSER
    }
}

/// Explain why only root can run, or nothing on a delegated host.
pub(crate) fn limitation() -> Option<&'static str> {
    (!mapped()).then(|| REASON.get().map_or("not configured", String::as_str))
}

pub(crate) fn require() -> Result<()> {
    ensure!(
        mapped(),
        "containers with several Linux users need 65536 subordinate UIDs and GIDs ({}). See docs/registry.md#run-as-a-non-root-user",
        limitation().unwrap_or_default()
    );
    Ok(())
}

struct Record {
    pid: libc::pid_t,
    namespace: u64,
}

impl Record {
    // Every native launch reads this. A symlink's text takes one system call
    // and is replaced atomically. Nothing ever follows it as a path.
    fn read(path: &Path) -> Option<Self> {
        let text = fs::read_link(path).ok()?;
        let (pid, namespace) = text.to_str()?.split_once(' ')?;
        Some(Self {
            pid: pid.parse().ok().filter(|pid| *pid > 1)?,
            namespace: namespace.parse().ok()?,
        })
    }

    fn publish(&self, path: &Path) -> Result<()> {
        let staged = path.with_extension(std::process::id().to_string());
        // An earlier launcher with this PID may have been interrupted.
        let _ = fs::remove_file(&staged);
        symlink(format!("{} {}", self.pid, self.namespace), &staged)?;
        fs::rename(&staged, path).context("publishing the identity keeper")
    }

    // The inode identifies the namespace even if its keeper exited and the
    // PID now belongs to another process. setns also checks our authority.
    fn open(&self) -> Option<File> {
        let file = File::open(format!("/proc/{}/ns/user", self.pid)).ok()?;
        (file.metadata().ok()?.ino() == self.namespace).then_some(file)
    }
}

// One keeper serves every store of this account. Systems without a login
// runtime directory fall back to the store's private run directory.
fn record_path(base: &Path) -> Result<PathBuf> {
    // SAFETY: getuid has no arguments or failure mode.
    let uid = unsafe { libc::getuid() };
    let runtime = PathBuf::from(format!("/run/user/{uid}"));
    let usable = runtime
        .symlink_metadata()
        .is_ok_and(|m| m.is_dir() && m.uid() == uid && m.mode() & 0o077 == 0);
    if usable {
        return Ok(runtime.join("bolt-identity"));
    }
    let run = base.join("run");
    DirBuilder::new().recursive(true).mode(0o700).create(&run)?;
    Ok(run.join("identity"))
}

/// A process that a Bolt server starts is already in the mapped namespace.
/// Only such processes may call this, before anything else. Others must not
/// take the namespace of a container that they run in for their own.
pub(crate) fn inherit() -> Result<()> {
    // SAFETY: getuid has no arguments or failure mode.
    if unsafe { libc::getuid() } != 0 {
        return Ok(());
    }
    for map in ["/proc/self/uid_map", "/proc/self/gid_map"] {
        let text = fs::read_to_string(map).with_context(|| format!("reading {map}"))?;
        if !delegates(&text) {
            return Ok(());
        }
    }
    JOINED.store(true, Ordering::Relaxed);
    Ok(())
}

// Every container ID is mapped, and container root is not the host's root.
fn delegates(map: &str) -> bool {
    let mut ranges: Vec<(u32, u32, u32)> = map
        .lines()
        .filter_map(|line| {
            let mut numbers = line.split_whitespace().map(|number| number.parse().ok());
            Some((numbers.next()??, numbers.next()??, numbers.next()??))
        })
        .collect();
    ranges.sort_unstable();
    let end = ranges.iter().fold(0, |end, &(inside, _, count)| {
        if inside == end {
            end.saturating_add(count)
        } else {
            end
        }
    });
    end >= IDS && ranges[0].1 != 0
}

/// Join the account's mapped namespace before starting any container. The
/// caller must be single threaded. Missing delegation is not an error here,
/// because a root-only container can still run with one mapped identity.
pub(crate) fn enter(base: &Path) -> Result<()> {
    if mapped() || REASON.get().is_some() {
        return Ok(());
    }
    let path = record_path(base)?;
    let current = Record::read(&path).and_then(|record| record.open());
    let namespace = match current {
        Some(namespace) => namespace,
        None => match keep(&path) {
            Ok(namespace) => namespace,
            Err(error) => {
                let _ = REASON.set(format!("{error:#}"));
                return Ok(());
            }
        },
    };
    // A program started by one that has joined, such as an upload of the
    // server, is a member already. Joining again would fail with EINVAL.
    if member_of(&namespace) {
        JOINED.store(true, Ordering::Relaxed);
        return Ok(());
    }
    // SAFETY: a user namespace of this account, entered before any clone.
    // A change of credentials clears the dumpable flag, which the parent
    // of a container needs to pin that container's mount namespace.
    unsafe {
        check(libc::setns(namespace.as_raw_fd(), libc::CLONE_NEWUSER))
            .context("joining the mapped user namespace")?;
        check(libc::prctl(libc::PR_SET_DUMPABLE, 1, 0, 0, 0))?;
        ensure!(
            libc::getuid() == 0,
            "unexpected identity in the mapped user namespace"
        );
    }
    JOINED.store(true, Ordering::Relaxed);
    Ok(())
}

/// True if this process is in that user namespace already.
/// It allocates nothing, so a forked child of a threaded process may call it.
fn member_of(namespace: &File) -> bool {
    // SAFETY: both calls fill zeroed structures; the path ends with zero.
    unsafe {
        let (mut joined, mut own): (libc::stat, libc::stat) =
            (std::mem::zeroed(), std::mem::zeroed());
        libc::fstat(namespace.as_raw_fd(), &mut joined) == 0
            && libc::stat(c"/proc/self/ns/user".as_ptr(), &mut own) == 0
            && (joined.st_dev, joined.st_ino) == (own.st_dev, own.st_ino)
    }
}

// Start a detached keeper and publish it only after both maps are complete.
// Concurrent first launches may each start one. The last published record
// wins and every other keeper notices that and exits.
fn keep(path: &Path) -> Result<File> {
    // SAFETY: these calls have no arguments or failure mode.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    let delegation = Delegation::prepare(uid, gid)?;
    let (mut parent, child) = UnixStream::pair()?;
    parent.set_read_timeout(Some(Duration::from_secs(10)))?;
    // SAFETY: the single-threaded caller owns and reaps the intermediate
    // process. Neither child returns through the caller's stack.
    let helper = unsafe { libc::fork() };
    check(helper).context("starting the identity keeper")?;
    if helper == 0 {
        drop(parent);
        // SAFETY: setsid and fork in a disposable child.
        let code = unsafe {
            if libc::setsid() < 0 {
                1
            } else {
                match libc::fork() {
                    0 => {
                        let error = become_keeper(child, path);
                        // The launcher closes the channel when it gives up
                        // and reports the reason itself.
                        let closed = error
                            .downcast_ref::<io::Error>()
                            .is_some_and(|e| e.kind() == io::ErrorKind::UnexpectedEof);
                        if !closed {
                            eprintln!("bolt: identity keeper: {error:#}");
                        }
                        1
                    }
                    pid => i32::from(pid < 0),
                }
            }
        };
        unsafe { libc::_exit(code) }
    }
    drop(child);
    let mut status = 0;
    // SAFETY: wait only for the intermediate process forked above.
    while unsafe { libc::waitpid(helper, &mut status, 0) } < 0 {
        let error = io::Error::last_os_error();
        ensure!(error.kind() == io::ErrorKind::Interrupted, error);
    }
    ensure!(status == 0, "cannot start the identity keeper");
    let mut pid = [0; 4];
    parent
        .read_exact(&mut pid)
        .context("creating a user namespace for subordinate IDs")?;
    let pid = libc::pid_t::from_ne_bytes(pid);
    // The keeper cannot exit, and so cannot release its PID, before it
    // reads the final byte or sees this socket close.
    delegation.install(pid)?;
    let namespace = File::open(format!("/proc/{pid}/ns/user"))?;
    Record {
        pid,
        namespace: namespace.metadata()?.ino(),
    }
    .publish(path)?;
    parent.write_all(&[1])?;
    Ok(namespace)
}

fn become_keeper(mut channel: UnixStream, path: &Path) -> anyhow::Error {
    let mut run = || -> Result<()> {
        // SAFETY: a private, single-threaded child.
        check(unsafe { libc::unshare(libc::CLONE_NEWUSER) })?;
        channel.write_all(&(std::process::id() as libc::pid_t).to_ne_bytes())?;
        channel.read_exact(&mut [0])?;
        // Replace the launcher's memory, arguments and descriptors. Only the
        // record's path reaches the new program.
        super::close_except([])?;
        std::env::set_current_dir("/")?;
        // Run from memory so that a long-lived keeper never prevents an
        // upgrade from overwriting the installed program.
        let copy = private_program().ok();
        let program = copy.as_ref().map_or_else(
            || "/proc/self/exe".to_owned(),
            |file| format!("/proc/self/fd/{}", file.as_raw_fd()),
        );
        let start = |program: &str| {
            Command::new(program)
                .arg("__identity")
                .arg(path)
                .env_clear()
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .exec()
        };
        // Host policy can forbid running memory files.
        start(&program);
        Err(start("/proc/self/exe").into())
    };
    run().expect_err("exec returns only on failure")
}

fn private_program() -> Result<File> {
    // SAFETY: memfd_create returns a new owned descriptor on success.
    let mut copy = unsafe {
        let fd = libc::memfd_create(c"bolt-identity".as_ptr(), libc::MFD_CLOEXEC);
        check(fd)?;
        File::from_raw_fd(fd)
    };
    io::copy(&mut File::open("/proc/self/exe")?, &mut copy)?;
    Ok(copy)
}

/// Private exec entry point. Hold the namespace until the record is removed
/// or names another keeper, for example after the store is deleted.
pub(crate) fn hold(path: OsString) -> Result<i32> {
    let path = PathBuf::from(path);
    // SAFETY: integer arguments in a fresh, single-threaded process.
    unsafe {
        check(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0))?;
        for signal in [libc::SIGHUP, libc::SIGINT] {
            ensure!(libc::signal(signal, libc::SIG_IGN) != libc::SIG_ERR);
        }
    }
    let own = std::process::id() as libc::pid_t;
    loop {
        std::thread::sleep(Duration::from_secs(30));
        if Record::read(&path).is_none_or(|record| record.pid != own) {
            return Ok(0);
        }
    }
}

/// Run a host command as container root with every mapped ID. This lets an
/// account inspect or delete files that its containers own.
pub(crate) fn unshare(base: &Path, mut args: impl Iterator<Item = OsString>) -> Result<i32> {
    let program = args
        .next()
        .context("usage: bolt unshare PROGRAM [args...]")?;
    enter(base)?;
    require()?;
    let error = Command::new(&program).args(args).exec();
    Err(error).with_context(|| format!("running {program:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_complete_map_without_the_hosts_root_is_inherited() {
        assert!(delegates("0 1000 1\n1 100000 65536\n"));
        assert!(delegates("1 100000 65535\n0 1000 1\n"));
        for map in [
            "",
            "0 0 4294967295\n",
            "0 1000 1\n",
            "0 1000 1\n2 100000 65536\n",
            "1 100000 65536\n",
        ] {
            assert!(!delegates(map), "{map:?}");
        }
    }

    #[test]
    fn only_usable_ranges_for_the_calling_account_are_selected() {
        for text in [
            "other:100000:65536",
            "app:500:65536",
            "app:0:65536",
            "app:100000:65535",
            "app:4294967290:65536",
            "app:100000:65536:extra",
        ] {
            assert!(range(text, "app", 1000, 1000).is_err(), "{text}");
        }
        assert_eq!(
            range("other:5:65536\napp:100000:65536", "app", 1000, 1000).unwrap(),
            100000
        );
        assert_eq!(
            range("1000:150000:65536", "app", 1000, 2000).unwrap(),
            150000
        );
    }

    #[test]
    fn a_member_is_recognised_and_a_stranger_is_not() {
        let own = File::open("/proc/self/ns/user").unwrap();
        assert!(member_of(&own));
        // The init process of a test machine is in the first user namespace,
        // and a new namespace is never that one.
        // SAFETY: the child only calls async-signal-safe functions and exits.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            // SAFETY: a single-threaded child changes only itself.
            let unshared = unsafe { libc::unshare(libc::CLONE_NEWUSER) } == 0;
            let code = match (unshared, member_of(&own)) {
                (false, _) => 2,
                (true, false) => 0,
                (true, true) => 1,
            };
            // SAFETY: end the child without the test harness's destructors.
            unsafe { libc::_exit(code) }
        }
        let mut status = 0;
        // SAFETY: wait for the child forked above.
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        let code = libc::WEXITSTATUS(status);
        assert!(code != 1, "a new namespace counted as the old one");
        if code == 2 && std::env::var_os("CI").is_some() {
            panic!("CI must allow unprivileged user namespaces");
        }
    }
}
