//! BuildKit for what Bolt's own engine does not support. It is downloaded
//! for the first build that needs it, runs without root in a private network,
//! and stops when nobody has used it for a while.
mod daemon;
mod release;
use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs::{self, DirBuilder, File},
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt},
            net::UnixStream,
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

const USAGE: &str =
    "usage: bolt builder status | use auto|native|buildkit | start | stop | install [ARCHIVE]";

/// `data` holds the programs and BuildKit's cache. `run` is for sockets and
/// locks, because the path of a socket may only have about 100 bytes.
struct Home {
    store: PathBuf,
    data: PathBuf,
    run: PathBuf,
}

impl Home {
    fn new(base: &Path) -> Result<Self> {
        let private = |path: &Path| DirBuilder::new().recursive(true).mode(0o700).create(path);
        private(base)?;
        let store = fs::canonicalize(base)?;
        let data = store.join("builder");
        // SAFETY: getuid has no arguments or failure mode.
        let uid = unsafe { libc::getuid() };
        let safe = |path: &Path| {
            path.symlink_metadata()
                .is_ok_and(|m| m.is_dir() && m.uid() == uid && m.mode() & 0o077 == 0)
        };
        let login = PathBuf::from(format!("/run/user/{uid}"));
        let run = if safe(&login) {
            let key = format!("{:x}", Sha256::digest(store.as_os_str().as_bytes()));
            login.join(format!("bolt-builder-{}", &key[..16]))
        } else {
            data.join("run")
        };
        for path in [&data, &run] {
            private(path)?;
            ensure!(safe(path), "{path:?} must be a private directory");
        }
        ensure!(
            run.as_os_str().len() <= 80,
            "BOLT_HOME is too long for the builder's socket, use a shorter path"
        );
        Ok(Self { store, data, run })
    }

    /// Where clients connect. The supervisor passes them on to BuildKit.
    fn socket(&self) -> PathBuf {
        self.run.join("buildkit.sock")
    }

    fn log(&self) -> PathBuf {
        self.data.join("buildkit.log")
    }

    /// None if somebody else has the lock and `mode` does not wait.
    fn lock(&self, name: &str, mode: i32) -> Result<Option<File>> {
        let file = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.run.join(name))?;
        loop {
            // SAFETY: the returned file owns this descriptor and its lock.
            if unsafe { libc::flock(file.as_raw_fd(), mode) } == 0 {
                return Ok(Some(file));
            }
            match io::Error::last_os_error() {
                error if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                error if error.kind() == io::ErrorKind::Interrupted => {}
                error => return Err(error.into()),
            }
        }
    }
}

// Clients share USE. Only its sole owner may stop BuildKit. START makes sure
// that one client starts it, and the supervisor holds RUNNING.
const USE: &str = "use.lock";
const START: &str = "start.lock";
const RUNNING: &str = "running.lock";
const STOP: &str = "stop";

/// BuildKit stays available until this is dropped.
pub struct Lease {
    home: Home,
    _use: File,
}

impl Lease {
    pub fn new(base: &Path, offline: bool) -> Result<Self> {
        let home = Home::new(base)?;
        usable().context(
            "cannot run BuildKit without root. Fix this, or put buildctl into PATH and set BUILDKIT_HOST to a daemon of your own",
        )?;
        if !release::installed(&home) {
            ensure!(
                !offline,
                "BuildKit is not installed, run `bolt builder install` with network access"
            );
            release::download(&home)?;
        }
        let held = home
            .lock(USE, libc::LOCK_SH)?
            .context("using the builder")?;
        if UnixStream::connect(home.socket()).is_err() {
            let _starting = home.lock(START, libc::LOCK_EX)?;
            if UnixStream::connect(home.socket()).is_err() {
                start(&home)?;
            }
        }
        Ok(Self { home, _use: held })
    }

    /// The client of the same release.
    pub fn client(&self) -> Command {
        let mut command = Command::new(release::program(&self.home, "buildctl"));
        command
            .env_remove("BUILDKIT_HOST")
            .arg("--addr")
            .arg(format!("unix://{}", self.home.socket().display()));
        command
    }
}

fn start(home: &Home) -> Result<()> {
    let mut command = Command::new("/proc/self/exe");
    command
        .arg("__builder")
        .env("BOLT_HOME", &home.store)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(File::create(home.log())?);
    // SAFETY: setsid is async-signal-safe and runs in the new child only.
    unsafe {
        command.pre_exec(|| match libc::setsid() {
            -1 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
    let mut child = command.spawn().context("starting the builder")?;
    let mut ready = [0];
    let output = child.stdout.as_mut().context("starting the builder")?;
    output.read_exact(&mut ready).map_err(|_| {
        let log = fs::read_to_string(home.log()).unwrap_or_default();
        let reason = log.lines().last().unwrap_or("no message").to_owned();
        anyhow::anyhow!(
            "BuildKit did not start: {reason} (more in {})",
            home.log().display()
        )
    })
}

fn in_path(program: &str) -> bool {
    let found = |directory: PathBuf| directory.join(program).is_file();
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(found))
}

/// Whether the host already has a BuildKit client. Then its settings apply.
pub fn external() -> bool {
    std::env::var_os("BUILDKIT_HOST").is_some() || in_path("buildctl")
}

/// Find out what is missing before a large download.
fn usable() -> Result<()> {
    crate::runtime::identity::delegated()?;
    ensure!(
        in_path("slirp4netns"),
        "missing slirp4netns, install the package of that name"
    );
    Ok(())
}

fn running(home: &Home) -> Result<bool> {
    Ok(home.lock(RUNNING, libc::LOCK_SH | libc::LOCK_NB)?.is_none())
}

fn stop(home: &Home) -> Result<()> {
    if !running(home)? {
        return Ok(());
    }
    File::create(home.run.join(STOP))?;
    for _ in 0..1200 {
        if !running(home)? {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = fs::remove_file(home.run.join(STOP));
    bail!("a build is still running")
}

pub fn execute(base: &Path, args: Vec<OsString>) -> Result<i32> {
    let args: Vec<_> = args.iter().map(|arg| arg.to_str()).collect();
    match args.as_slice() {
        [Some("status")] => {
            let home = Home::new(base)?;
            let state = match (running(&home)?, release::installed(&home)) {
                (true, _) => "running",
                (false, true) => "stopped, starts with the next build that needs it",
                (false, false) => "not installed, downloaded by the first build that needs it",
            };
            println!("BuildKit {}: {state}", release::VERSION);
            println!("bolt build uses: {}", crate::build::chosen_name(base)?);
        }
        [Some("use"), Some(name)] => {
            println!("bolt build uses: {}", crate::build::choose(base, name)?);
        }
        [Some("start")] => {
            let lease = Lease::new(base, false)?;
            println!("unix://{}", lease.home.socket().display());
        }
        [Some("stop")] => stop(&Home::new(base)?)?,
        [Some("install")] => release::download(&Home::new(base)?)?,
        [Some("install"), Some(archive)] => {
            release::install(&Home::new(base)?, File::open(archive)?)?;
        }
        _ => bail!("{USAGE}"),
    }
    Ok(0)
}

/// The supervisor. It runs until BuildKit is idle or fails.
pub fn serve(base: &Path) -> Result<i32> {
    daemon::serve(&Home::new(base)?)
}
