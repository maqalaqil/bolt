//! The Linux end of the Windows Docker endpoint: every client that
//! `bolt-engine.exe` accepts becomes one connection to the local API socket.
mod mux;
use anyhow::{anyhow, bail, ensure, Context, Result};
use mux::{Endpoint, Link};
use std::{
    ffi::OsString,
    fs,
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt},
        net::UnixStream,
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

const CLIENTS: usize = 512;
const START_LIMIT: Duration = Duration::from_secs(15);

struct Socket(UnixStream);

impl Endpoint for Socket {
    fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        (&self.0).read(buffer)
    }
    fn write_all(&self, bytes: &[u8]) -> io::Result<()> {
        (&self.0).write_all(bytes)
    }
    fn finish_writing(&self) {
        let _ = self.0.shutdown(Shutdown::Write);
    }
    fn abort(&self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

/// The API server ends with the relay, however the relay ends.
struct Server(Child);

impl Server {
    fn start(socket: &Path) -> Result<Self> {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .arg("serve")
            .arg("--socket")
            .arg(socket)
            .stdin(Stdio::null())
            // Standard output carries the link.
            .stdout(Stdio::null());
        // SAFETY: prctl is async-signal-safe.
        unsafe {
            command.pre_exec(|| {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut server = Self(command.spawn().context("start the API server")?);
        let until = Instant::now() + START_LIMIT;
        while UnixStream::connect(socket).is_err() {
            if let Some(status) = server.0.try_wait()? {
                bail!("the API server stopped: {status}");
            }
            ensure!(Instant::now() < until, "the API server did not start");
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(server)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // SAFETY: our own unreaped child.
        unsafe { libc::kill(self.0.id() as libc::pid_t, libc::SIGTERM) };
        let _ = self.0.wait();
    }
}

fn serve(socket: &Path) -> Result<Option<Server>> {
    ensure!(socket.is_absolute(), "the socket path must be absolute");
    match UnixStream::connect(socket) {
        Ok(_) => return Ok(None),
        // Left behind by a server that could not clean up, as after a crash.
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
            let kind = fs::symlink_metadata(socket)?.file_type();
            ensure!(
                kind.is_socket(),
                "refusing to replace a file that is not a socket"
            );
            fs::remove_file(socket)?;
        }
        Err(_) => {}
    }
    if let Some(folder) = socket.parent().filter(|folder| !folder.exists()) {
        fs::DirBuilder::new().mode(0o700).create(folder)?;
    }
    Server::start(socket).map(Some)
}

/// `bolt relay SOCKET...` joins clients from standard input and output to the
/// first SOCKET that works, and starts a server there unless one answers.
/// Windows names a socket that all WSL distributions see, then a private one.
pub fn execute(args: Vec<OsString>) -> Result<()> {
    ensure!(!args.is_empty(), "usage: bolt relay SOCKET...");
    let mut started = Err(anyhow!("no socket"));
    for socket in args.iter().map(PathBuf::from) {
        started = serve(&socket).map(|server| (socket, server));
        match &started {
            Ok(_) => break,
            Err(error) => eprintln!("bolt relay: {error:#}"),
        }
    }
    let (socket, _server) = started?;
    let mut output = io::stdout();
    // The first line tells the other end that frames follow.
    output.write_all(mux::GREETING)?;
    output.flush()?;
    let link = Link::new(output, CLIENTS);
    link.run(io::stdin().lock(), move || {
        Ok(Arc::new(Socket(UnixStream::connect(&socket)?)) as Arc<dyn Endpoint>)
    })?;
    Ok(())
}
