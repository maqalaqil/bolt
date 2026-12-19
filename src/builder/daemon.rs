//! The process that starts, connects and stops BuildKit. All of it ends with
//! this process: the kernel kills each child when its parent is gone.
use super::{release, Home, RUNNING, STOP, USE};
use crate::runtime::identity;
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::CString,
    fs::{self, File},
    io::{self, Read, Write},
    net::Shutdown,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{
            net::{UnixListener, UnixStream},
            process::CommandExt,
        },
    },
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

/// How long BuildKit waits for another build.
const IDLE: Duration = Duration::from_secs(300);
const START: Duration = Duration::from_secs(30);
const TICK: Duration = Duration::from_millis(100);

fn follow_parent() -> io::Result<()> {
    // SAFETY: plain integers. The caller has just been forked.
    match unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// The first process of the new namespaces, seen from here.
struct Daemon {
    /// It owns the namespaces and waits for BuildKit.
    launcher: libc::pid_t,
    pid: libc::pid_t,
    network: Child,
}

impl Daemon {
    /// The caller must be single threaded.
    fn start(home: &Home) -> Result<Self> {
        let (mut mine, theirs) = UnixStream::pair()?;
        // SAFETY: this process has one thread. The child never returns.
        let launcher = match unsafe { libc::fork() } {
            -1 => return Err(io::Error::last_os_error()).context("starting BuildKit"),
            0 => {
                drop(mine);
                let code = match launch(home, theirs) {
                    Ok(code) => code,
                    Err(error) => {
                        eprintln!("bolt: {error:#}");
                        1
                    }
                };
                // SAFETY: leave without running the parent's destructors.
                unsafe { libc::_exit(code) }
            }
            pid => pid,
        };
        drop(theirs);
        let mut pid = [0; 4];
        mine.read_exact(&mut pid)
            .context("creating BuildKit's namespaces")?;
        let network = network(launcher)?;
        mine.write_all(b"N")?;
        Ok(Self {
            launcher,
            pid: i32::from_ne_bytes(pid),
            network,
        })
    }

    fn ended(&mut self) -> Result<bool> {
        let mut status = 0;
        // SAFETY: an unreaped child of this process and a live buffer.
        let ended = unsafe { libc::waitpid(self.launcher, &mut status, libc::WNOHANG) } != 0;
        Ok(ended || self.network.try_wait()?.is_some())
    }

    fn stop(mut self) {
        // SAFETY: the launcher is not reaped, so its child still has this ID
        // or is a zombie of the launcher.
        unsafe { libc::kill(self.pid, libc::SIGTERM) };
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end && !self.ended().unwrap_or(true) {
            thread::sleep(TICK);
        }
        // SAFETY: an own child, whose end also ends BuildKit.
        unsafe { libc::kill(self.launcher, libc::SIGKILL) };
        let _ = self.network.kill();
        let _ = self.network.wait();
    }
}

/// A network with outbound access, without the host's own services.
fn network(launcher: libc::pid_t) -> Result<Child> {
    let (mut ready, theirs) = UnixStream::pair()?;
    let descriptor = theirs.as_raw_fd();
    let mut command = Command::new("slirp4netns");
    command
        .args(["--configure", "--disable-host-loopback"])
        .args(["--enable-sandbox", "--enable-seccomp"])
        .arg(format!("--ready-fd={descriptor}"))
        .arg("--netns-type=path")
        .arg(format!("/proc/{launcher}/ns/net"))
        .arg("tap0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: async-signal-safe calls in the new child only.
    unsafe {
        command.pre_exec(move || {
            follow_parent()?;
            match libc::fcntl(descriptor, libc::F_SETFD, 0) {
                0 => Ok(()),
                _ => Err(io::Error::last_os_error()),
            }
        });
    }
    let child = command
        .spawn()
        .context("starting slirp4netns, which gives builds network access")?;
    drop(theirs);
    ready.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut byte = [0];
    ready
        .read_exact(&mut byte)
        .context("slirp4netns failed to start")?;
    Ok(child)
}

fn launch(home: &Home, mut parent: UnixStream) -> Result<i32> {
    follow_parent()?;
    let flags = libc::CLONE_NEWNET | libc::CLONE_NEWNS | libc::CLONE_NEWPID | libc::CLONE_NEWIPC;
    // SAFETY: plain flags, in a process with one thread.
    check(unsafe { libc::unshare(flags) }).context("creating BuildKit's namespaces")?;
    let (go, mut wait): (UnixStream, UnixStream) = UnixStream::pair()?;
    // SAFETY: this process has one thread. The child never returns.
    let pid = match unsafe { libc::fork() } {
        -1 => return Err(io::Error::last_os_error().into()),
        0 => {
            drop((go, parent));
            let result = follow_parent()
                .map_err(Into::into)
                .and_then(|()| Ok(wait.read_exact(&mut [0])?))
                .and_then(|()| run(home));
            if let Err(error) = result {
                eprintln!("bolt: {error:#}");
            }
            // SAFETY: leave without running the parent's destructors.
            unsafe { libc::_exit(1) }
        }
        pid => pid,
    };
    drop(wait);
    parent.write_all(&pid.to_ne_bytes())?;
    parent.read_exact(&mut [0])?;
    drop(parent);
    (&go).write_all(b"N")?;
    drop(go);
    let mut status = 0;
    // SAFETY: an own child and a live buffer.
    while unsafe { libc::waitpid(pid, &mut status, 0) } < 0 {
        let error = io::Error::last_os_error();
        ensure!(error.kind() == io::ErrorKind::Interrupted, error);
    }
    Ok(i32::from(status != 0))
}

fn check(result: i32) -> io::Result<()> {
    match result {
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

fn mount(source: &Path, target: &Path, kind: &str, flags: libc::c_ulong) -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let text = |path: &Path| CString::new(path.as_os_str().as_bytes());
    let (from, to, name) = (text(source)?, text(target)?, CString::new(kind)?);
    // SAFETY: live strings and no mount data.
    check(unsafe {
        libc::mount(
            from.as_ptr(),
            to.as_ptr(),
            name.as_ptr(),
            flags,
            std::ptr::null(),
        )
    })
    .with_context(|| format!("mounting {target:?}"))
}

/// The first process of BuildKit's namespaces.
fn run(home: &Home) -> Result<()> {
    let none = Path::new("none");
    mount(
        none,
        Path::new("/"),
        "none",
        libc::MS_REC | libc::MS_PRIVATE,
    )?;
    let flags = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
    mount(Path::new("proc"), Path::new("/proc"), "proc", flags)?;
    let resolver = home.run.join("resolv.conf");
    fs::write(&resolver, "nameserver 10.0.2.3\n")?;
    // It is often a link into /run.
    let target = fs::canonicalize("/etc/resolv.conf").context("locating /etc/resolv.conf")?;
    mount(&resolver, &target, "none", libc::MS_BIND)?;
    crate::network::allow_low_ports()?;
    let programs = release::directory(home);
    let mut path = programs.clone().into_os_string();
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    let error = Command::new(programs.join("buildkitd"))
        .args(["--rootless", "--containerd-worker=false"])
        .args(["--oci-worker-net=host", "--root"])
        .arg(home.data.join("state"))
        .arg("--addr")
        .arg(format!("unix://{}", backend(home).display()))
        .arg("--oci-worker-binary")
        .arg(programs.join("buildkit-runc"))
        .env("PATH", path)
        .env("HOME", &home.data)
        .env("XDG_RUNTIME_DIR", &home.run)
        .env_remove("NOTIFY_SOCKET")
        .stdin(Stdio::null())
        .stdout(io::stderr())
        .exec();
    Err(error).context("starting buildkitd")
}

fn backend(home: &Home) -> std::path::PathBuf {
    home.run.join("daemon.sock")
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Counts as long as a client is connected.
struct Active(Arc<AtomicUsize>);

impl Drop for Active {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn relay(client: UnixStream, backend: &Path) -> io::Result<()> {
    let server = UnixStream::connect(backend)?;
    let (from, to) = (server.try_clone()?, client.try_clone()?);
    let back = thread::spawn(move || pass(&from, &to));
    let sent = pass(&client, &server);
    let _ = back.join();
    sent
}

fn pass(mut from: &UnixStream, mut to: &UnixStream) -> io::Result<()> {
    let mut buffer = vec![0; 1 << 16];
    let result = loop {
        match from.read(&mut buffer) {
            Ok(0) => break Ok(()),
            Ok(size) => {
                if let Err(error) = to.write_all(&buffer[..size]) {
                    break Err(error);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => break Err(error),
        }
    };
    let _ = to.shutdown(Shutdown::Write);
    if result.is_err() {
        let _ = from.shutdown(Shutdown::Both);
    }
    result
}

pub fn serve(home: &Home) -> Result<i32> {
    let Some(_running) = home.lock(RUNNING, libc::LOCK_EX | libc::LOCK_NB)? else {
        bail!("another builder is running");
    };
    // SAFETY: umask has no failure mode.
    unsafe { libc::umask(0o022) };
    identity::enter(&home.store)?;
    identity::require()?;
    let front = home.socket();
    for path in [&front, &backend(home), &home.run.join(STOP)] {
        remove(path)?;
    }
    let mut daemon = Daemon::start(home)?;
    let end = Instant::now() + START;
    while UnixStream::connect(backend(home)).is_err() {
        ensure!(!daemon.ended()?, "BuildKit failed to start");
        ensure!(Instant::now() < end, "BuildKit does not answer");
        thread::sleep(Duration::from_millis(10));
    }
    let listener = UnixListener::bind(&front)?;
    let active = Arc::new(AtomicUsize::new(0));
    let used = Arc::new(AtomicUsize::new(0));
    accept(listener, backend(home), &active, &used);
    announce()?;
    let (mut seen, mut since) = (0, Instant::now());
    loop {
        thread::sleep(TICK);
        ensure!(!daemon.ended()?, "BuildKit stopped unexpectedly");
        let now = used.load(Ordering::SeqCst);
        if now != seen || active.load(Ordering::SeqCst) > 0 {
            (seen, since) = (now, Instant::now());
            continue;
        }
        if since.elapsed() < IDLE && !home.run.join(STOP).exists() {
            continue;
        }
        // A client that comes now waits for this lock and starts a new one.
        let Some(_alone) = home.lock(USE, libc::LOCK_EX | libc::LOCK_NB)? else {
            continue;
        };
        remove(&front)?;
        daemon.stop();
        remove(&home.run.join(STOP))?;
        return Ok(0);
    }
}

fn accept(
    listener: UnixListener,
    backend: std::path::PathBuf,
    active: &Arc<AtomicUsize>,
    used: &Arc<AtomicUsize>,
) {
    let (active, used) = (active.clone(), used.clone());
    thread::spawn(move || {
        for client in listener.incoming().flatten() {
            active.fetch_add(1, Ordering::SeqCst);
            used.fetch_add(1, Ordering::SeqCst);
            let guard = Active(active.clone());
            let backend = backend.clone();
            thread::spawn(move || {
                let _guard = guard;
                let _ = relay(client, &backend);
            });
        }
    });
}

/// Tell the client that started this, and let go of its pipe.
fn announce() -> Result<()> {
    let mut output = io::stdout();
    output.write_all(b"R")?;
    output.flush()?;
    let null = OwnedFd::from(File::options().write(true).open("/dev/null")?);
    // SAFETY: two live descriptors.
    check(unsafe { libc::dup2(null.as_raw_fd(), 1) })?;
    Ok(())
}
