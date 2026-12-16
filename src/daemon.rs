//! Reach the server that owns a store, and start it when it is not running.
//! Every command uses the same socket, so nobody has to choose or manage one.
use anyhow::{bail, ensure, Context, Result};
use std::{
    fs::{self, DirBuilder, File},
    io::{self, Read, Seek, SeekFrom},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{symlink, DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
            net::{UnixListener, UnixStream},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const DIRECTORY: &str = "run";
const SOCKET: &str = "bolt.sock";
const LOG: &str = "server.log";
const MAX_LOG: u64 = 1 << 20;
const START: Duration = Duration::from_secs(15);
/// Holders of this lock only look at a socket and bind it.
const LOCK: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(2);

/// The default socket of a store.
fn socket(base: &Path) -> Result<PathBuf> {
    let base = std::path::absolute(base)?;
    Ok(base.join(DIRECTORY).join(SOCKET))
}

/// The default socket, in a directory that exists.
pub(crate) fn default_socket(base: &Path) -> Result<PathBuf> {
    drop(open(base)?);
    socket(base)
}

/// Connect to the server of a store. Start it first if necessary. Callers that
/// arrive together wait for the same server.
pub(crate) fn connect(base: &Path) -> Result<UnixStream> {
    let directory = open(base)?;
    if let Some(stream) = attempt(&directory)? {
        return Ok(stream);
    }
    // The lock ends with this descriptor, also if the command is interrupted.
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(base.join(DIRECTORY).join("start.lock"))?;
    // SAFETY: a live descriptor and an integer operation.
    while unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error).context("waiting for the server to start");
        }
    }
    if let Some(stream) = attempt(&directory)? {
        return Ok(stream);
    }
    start(base, &directory)
}

/// The directory that holds the socket.
fn open(base: &Path) -> Result<File> {
    let path = base.join(DIRECTORY);
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&path)?;
    let found = fs::symlink_metadata(&path)?;
    // SAFETY: geteuid has no preconditions.
    let owner = unsafe { libc::geteuid() };
    // The socket itself is private. Nobody else may replace it.
    ensure!(
        found.is_dir() && found.mode() & 0o022 == 0 && found.uid() == owner,
        "only you may have write access to {path:?}"
    );
    Ok(File::open(path)?)
}

/// Reach a socket in a directory whose path alone exceeds the limit of the
/// kernel, which is 107 bytes.
pub(crate) fn with_short_path<T>(
    path: &Path,
    action: impl FnOnce(&Path) -> io::Result<T>,
) -> io::Result<T> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return action(path);
    };
    if path.as_os_str().len() <= 107 {
        return action(path);
    }
    let parent = File::open(parent)?;
    let short = format!("/proc/self/fd/{}", parent.as_raw_fd());
    action(&Path::new(&short).join(name))
}

/// Connect through the open directory, because a socket path has at most 107
/// bytes and a store can be anywhere.
fn attempt(directory: &File) -> Result<Option<UnixStream>> {
    let path = format!("/proc/self/fd/{}/{SOCKET}", directory.as_raw_fd());
    match UnixStream::connect(path) {
        Ok(stream) => Ok(Some(stream)),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e).context("connecting to the server"),
    }
}

fn start(base: &Path, directory: &File) -> Result<UnixStream> {
    let path = base.join(DIRECTORY).join(LOG);
    let mut log = File::options()
        .create(true)
        .append(true)
        .read(true)
        .mode(0o600)
        .open(&path)?;
    if log.metadata()?.len() > MAX_LOG {
        log.set_len(0)?;
    }
    let before = log.seek(SeekFrom::End(0))?;
    let deadline = Instant::now() + START;
    // An earlier server can still be stopping its containers, or one with
    // another socket has not linked it yet.
    while crate::api::owned(base)? {
        if let Some(stream) = attempt(directory)? {
            return Ok(stream);
        }
        ensure!(
            Instant::now() < deadline,
            "another server uses {base:?}, but does not listen on its default socket"
        );
        std::thread::sleep(POLL);
    }
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("serve")
        .env("BOLT_HOME", std::path::absolute(base)?)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log.try_clone()?);
    // SAFETY: both calls are async-signal-safe and touch no memory.
    unsafe {
        command.pre_exec(|| {
            // Files of the caller must not stay open, such as a lock or the
            // pipe that a script reads until its end. Before Linux 5.11 only
            // the standard streams are replaced.
            let last = libc::c_uint::MAX;
            libc::syscall(libc::SYS_close_range, 3, last, libc::CLOSE_RANGE_CLOEXEC);
            // Closing the terminal must not stop the server.
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut server = command.spawn().context("starting the server")?;
    loop {
        if let Some(stream) = attempt(directory)? {
            return Ok(stream);
        }
        if let Some(status) = server.try_wait()? {
            bail!("the server did not start ({status}): {}", tail(log, before));
        }
        if Instant::now() > deadline {
            stop(&mut server);
            bail!("the server did not answer within {START:?}, see {path:?}");
        }
        std::thread::sleep(POLL);
    }
}

fn stop(server: &mut Child) {
    let _ = server.kill();
    let _ = server.wait();
}

fn tail(mut log: File, from: u64) -> String {
    let mut text = String::new();
    let read = log
        .seek(SeekFrom::Start(from))
        .and_then(|_| log.take(4096).read_to_string(&mut text));
    match read {
        Ok(_) if !text.trim().is_empty() => text.trim().to_owned(),
        _ => "no message".to_owned(),
    }
}

/// Let clients find a server that listens elsewhere.
pub(crate) struct Link(Option<PathBuf>);

impl Link {
    /// Call this only as the owner of the store.
    pub(crate) fn create(base: &Path, listening: &Path) -> Result<Self> {
        let path = socket(base)?;
        if path == listening {
            return Ok(Self(None));
        }
        drop(open(base)?);
        let same = |a: &Path, b: &Path| match (fs::metadata(a), fs::metadata(b)) {
            (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
            _ => false,
        };
        // Another spelling of the same path.
        if same(&path, listening) {
            return Ok(Self(None));
        }
        match fs::symlink_metadata(&path) {
            Ok(found) if found.is_symlink() || found.file_type().is_socket() => {
                fs::remove_file(&path)?;
            }
            Ok(_) => bail!("refusing to replace {path:?}"),
            Err(_) => {}
        }
        symlink(listening, &path).context("linking the default socket")?;
        Ok(Self(Some(path)))
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

/// Start the server if necessary, and print where other clients reach it.
pub(crate) fn command(base: &Path) -> Result<()> {
    drop(connect(base)?);
    println!("{}", socket(base)?.display());
    Ok(())
}

/// Listen on the socket of a server. A killed server leaves its socket behind,
/// which is removed here. Anything else at this path stays.
pub(crate) fn listen(base: &Path, socket: &Path) -> Result<(UnixListener, fs::Metadata)> {
    let lock = lock_directory(socket)?;
    // Without the lock, the socket of a server that is just starting could
    // look abandoned.
    if lock.is_some() {
        clear_stale(base, socket)?;
    }
    crate::supervisor::private_listener(socket)
}

/// Remove the socket of a server that ends, but not the one of a successor.
pub(crate) fn unlink(socket: &Path, bound: &fs::Metadata) -> Result<()> {
    let _lock = lock_directory(socket)?;
    let same = |found: fs::Metadata| (found.dev(), found.ino()) == (bound.dev(), bound.ino());
    if fs::symlink_metadata(socket).is_ok_and(same) {
        fs::remove_file(socket)?;
    }
    Ok(())
}

/// Servers of different stores can be given the same socket path. They take
/// turns with its directory, which needs no file that would stay behind. A
/// directory that this account cannot read gives no lock.
fn lock_directory(socket: &Path) -> Result<Option<File>> {
    let parent = socket.parent().context("missing socket directory")?;
    let directory = match File::open(parent) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return Ok(None),
        result => result.with_context(|| format!("opening {parent:?}"))?,
    };
    let deadline = Instant::now() + LOCK;
    loop {
        // SAFETY: a live descriptor and integer flags.
        if unsafe { libc::flock(directory.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(Some(directory));
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::WouldBlock {
            return Err(error).with_context(|| format!("locking {parent:?}"));
        }
        ensure!(
            Instant::now() < deadline,
            "another process keeps {parent:?} locked"
        );
        std::thread::sleep(POLL);
    }
}

/// The caller owns the store and has locked the directory of the socket.
fn clear_stale(base: &Path, path: &Path) -> Result<()> {
    let Ok(found) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    // SAFETY: geteuid has no preconditions.
    if found.uid() != unsafe { libc::geteuid() } {
        return Ok(());
    }
    // The only link that Bolt creates, see Link. Its server is gone as well,
    // because this one owns the store now.
    let link = found.is_symlink() && path == socket(base)?;
    if !link && !found.file_type().is_socket() {
        return Ok(());
    }
    match with_short_path(path, |path| UnixStream::connect(path)) {
        Ok(_) if link => Ok(()),
        Ok(_) => bail!("another server already listens on {path:?}"),
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
            fs::remove_file(path).context("removing the socket of an earlier server")
        }
        Err(e) if link && e.kind() == io::ErrorKind::NotFound => {
            fs::remove_file(path).context("removing the link of an earlier server")
        }
        Err(_) => Ok(()),
    }
}
