//! A server leaves its mounts to a helper when it stops, and a killed one
//! leaves them to the kernel. OverlayFS does not allow a second mount of the
//! same files until the first one is gone, but does not refuse it either.
use super::check;
use anyhow::{anyhow, bail, Context, Result};
use std::{
    ffi::{CStr, CString},
    io,
    os::unix::ffi::OsStrExt,
    path::Path,
    thread,
    time::{Duration, Instant},
};

const FIRST_PAUSE: Duration = Duration::from_millis(1);
/// The kernel logs a line for every look at a busy layer.
const LONGEST_PAUSE: Duration = Duration::from_millis(100);
/// The old mount only waits for the disk. This is far longer than that takes.
const LIMIT: Duration = Duration::from_secs(300);
/// People start to wonder after this time.
const NOTICEABLE: Duration = Duration::from_secs(2);
/// For an answer that this code does not know.
const UNCLEAR_LIMIT: Duration = Duration::from_secs(5);

/// Options of a mount that never succeeds and never writes anything, because
/// one directory cannot have both roles. With an index, the kernel checks
/// before that whether another mount still uses the directory.
fn options(layer: &[u8]) -> Result<CString> {
    let upper = [layer, b"/upper"].concat();
    let fields = [
        b"userxattr,index=on,lowerdir=".as_slice(),
        layer,
        b"/work,upperdir=",
        &upper,
        b",workdir=",
        &upper,
    ];
    Ok(CString::new(fields.concat())?)
}

fn look(options: &CStr) -> Option<i32> {
    let (kind, target) = (c"overlay", c".");
    // SAFETY: all strings remain live and NUL-terminated for mount(2).
    let result = unsafe {
        libc::mount(
            kind.as_ptr(),
            target.as_ptr(),
            kind.as_ptr(),
            0,
            options.as_ptr().cast(),
        )
    };
    (result < 0).then(|| io::Error::last_os_error().raw_os_error().unwrap_or(0))
}

/// Return the last answer of the kernel if that was not a clear yes in time.
/// Only the expected refusal proves that the files are free. The caller hears
/// of every pause, once with the news that people can notice the wait by now,
/// and can give up.
fn wait(options: &CStr, mut go_on: impl FnMut(bool) -> bool) -> Result<(), Option<i32>> {
    let started = Instant::now();
    let mut pause = FIRST_PAUSE;
    let mut reported = false;
    loop {
        let answer = look(options);
        let limit = match answer {
            Some(libc::EINVAL) => return Ok(()),
            Some(libc::EBUSY) => LIMIT,
            _ => UNCLEAR_LIMIT,
        };
        let report = !reported && started.elapsed() > NOTICEABLE;
        reported |= report;
        if !go_on(report) || started.elapsed() > limit {
            return Err(answer);
        }
        thread::sleep(pause);
        pause = (pause * 2).min(LONGEST_PAUSE);
    }
}

/// Tell the owner why a container takes so long.
pub(crate) fn announce(container: &str) {
    eprintln!(
        "bolt: container {container} waits for its files, which are still mounted from an \
         earlier server. The disk is probably busy."
    );
}

fn explain(answer: Option<i32>) -> anyhow::Error {
    match answer {
        Some(libc::EBUSY) => anyhow!("another process still uses the files of this container"),
        Some(code) => anyhow!(
            "cannot check whether another process still uses the files of this container: {}",
            io::Error::from_raw_os_error(code)
        ),
        None => anyhow!("this kernel does not protect the files of containers"),
    }
}

/// The first mount of a layer creates this directory. A server can be killed
/// before that, even before the layer is complete. A failed look proves nothing.
fn unused(layer: &Path) -> bool {
    let found = layer.join("work/work").symlink_metadata();
    found.is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
}

/// Wait until no mount uses a layer any more. The caller has its own mount
/// namespace and works inside the store. A process that still has descriptors
/// of its server gives them up before it waits. Otherwise, connections and
/// input that the server closes meanwhile would stay open. See [`wait`] for
/// the last argument.
pub(super) fn settle(
    layer: &str,
    release: impl FnOnce() -> Result<()>,
    go_on: impl FnMut(bool) -> bool,
) -> Result<()> {
    if unused(Path::new(layer)) {
        return Ok(());
    }
    let options = options(layer.as_bytes())?;
    if look(&options) != Some(libc::EINVAL) {
        release()?;
        wait(&options, go_on).map_err(explain)?;
    }
    Ok(())
}

/// The same for a process that cannot mount anything itself.
pub(crate) fn released(layer: &Path) -> Result<()> {
    const UNPREPARED: i32 = 255;
    if unused(layer) {
        return Ok(());
    }
    let directory = CString::new(layer.as_os_str().as_bytes())?;
    let options = options(b".")?;
    // SAFETY: the child only makes system calls on memory prepared above, so
    // that other threads of this process do not matter to it.
    let child = unsafe { libc::fork() };
    check(child).context("starting a process that waits for a mount")?;
    if child == 0 {
        // SAFETY: as above. The child never returns from here.
        unsafe {
            // It must not outlive this process, or keep anybody's mounts.
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0);
            libc::syscall(libc::SYS_close_range, 0u32, u32::MAX, 0u32);
            let ready = libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) == 0
                && libc::chdir(directory.as_ptr()) == 0;
            libc::_exit(match ready.then(|| wait(&options, |_| true)) {
                Some(Ok(())) => 0,
                Some(Err(answer)) => answer.unwrap_or(UNPREPARED),
                None => UNPREPARED,
            });
        }
    }
    let mut status = 0;
    loop {
        // SAFETY: waits for the child above, which only this thread reaps.
        match check(unsafe { libc::waitpid(child, &mut status, 0) }) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => break result?,
        }
    }
    match libc::WIFEXITED(status).then(|| libc::WEXITSTATUS(status)) {
        Some(0) => Ok(()),
        Some(UNPREPARED) | None => bail!("cannot check whether {layer:?} is in use"),
        Some(code) => Err(explain(Some(code))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::fd::AsRawFd};

    /// The check depends on the order in which a kernel looks at the options.
    #[test]
    #[ignore = "requires Linux user namespaces"]
    fn the_kernel_tells_whether_a_mount_uses_the_files() -> Result<()> {
        let layer = std::env::temp_dir().join(format!("bolt-occupied-{}", std::process::id()));
        for name in ["upper", "work", "lower", "root"] {
            fs::create_dir_all(layer.join(name))?;
        }
        let path = CString::new(layer.as_os_str().as_bytes())?;
        let probe = options(b".")?;
        // SAFETY: plain credential queries.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let identity = [
            (c"/proc/self/setgroups", CString::new("deny")?),
            (c"/proc/self/uid_map", CString::new(format!("0 {uid} 1"))?),
            (c"/proc/self/gid_map", CString::new(format!("0 {gid} 1"))?),
        ];
        // SAFETY: the child only makes system calls on memory prepared above.
        let child = unsafe { libc::fork() };
        check(child)?;
        if child == 0 {
            // SAFETY: as above. Each exit status names the step that failed.
            unsafe {
                // Other tests wait for the end of their connections.
                libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32);
                let flags = libc::CLONE_NEWUSER | libc::CLONE_NEWNS;
                if libc::unshare(flags) != 0 || libc::chdir(path.as_ptr()) != 0 {
                    libc::_exit(1);
                }
                for (path, text) in &identity {
                    let file = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
                    let text = text.as_bytes();
                    if libc::write(file, text.as_ptr().cast(), text.len()) != text.len() as isize {
                        libc::_exit(1);
                    }
                }
                let free = || look(&probe) == Some(libc::EINVAL);
                let busy = || look(&probe) == Some(libc::EBUSY);
                let overlay = c"userxattr,lowerdir=lower,upperdir=upper,workdir=work";
                let (kind, root) = (c"overlay".as_ptr(), c"root".as_ptr());
                if !free() {
                    libc::_exit(2);
                }
                if libc::mount(kind, root, kind, 0, overlay.as_ptr().cast()) != 0 {
                    libc::_exit(3);
                }
                if !busy() {
                    libc::_exit(4);
                }
                // A detached mount lives on in a descriptor.
                let held = libc::open(root, libc::O_PATH | libc::O_CLOEXEC);
                if held < 0 || libc::umount2(root, libc::MNT_DETACH) != 0 || !busy() {
                    libc::_exit(5);
                }
                libc::close(held);
                libc::_exit(if wait(&probe, |_| true).is_ok() { 0 } else { 6 });
            }
        }
        let mut status = 0;
        // SAFETY: waits for the child above.
        check(unsafe { libc::waitpid(child, &mut status, 0) })?;
        assert_eq!(status, 0, "step {}", libc::WEXITSTATUS(status));
        // Looking has left nothing behind.
        assert_eq!(fs::read_dir(layer.join("upper"))?.count(), 0);
        released(&layer)?;
        crate::runtime::scratch::remove(&layer)?;
        let missing = fs::File::open("/dev/null")?;
        let missing = format!("/proc/self/fd/{}", missing.as_raw_fd());
        assert!(released(Path::new(&missing)).is_err());
        Ok(())
    }
}
