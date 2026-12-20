//! The Docker API server of this VM and its virtio socket.
use crate::{boot::engine, pump, sys};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    process::Child,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

const PORT: u32 = 4222;
const SOCKET: &str = "/run/bolt/docker.sock";
const CLIENTS: usize = 512;
const START_LIMIT: Duration = Duration::from_secs(10);

static ACTIVE: AtomicUsize = AtomicUsize::new(0);

fn start_server() -> io::Result<Child> {
    let _ = std::fs::remove_file(SOCKET);
    let mut server = engine();
    server.args(["serve", "--socket", SOCKET]);
    let proxies = crate::shares::api_proxies();
    if !proxies.is_empty() {
        server.arg("--allow-api-socket");
        for proxy in proxies {
            server.args(["--api-socket-alias", proxy]);
        }
    }
    for folder in crate::shares::granted() {
        server.args(["--allow-bind", folder]);
    }
    server.args(["--allow-bind", crate::ssh::FOLDER]);
    server.spawn()
}

/// The first client can arrive while the server is still starting.
fn connect() -> io::Result<File> {
    let until = Instant::now() + START_LIMIT;
    loop {
        match UnixStream::connect(SOCKET) {
            Ok(stream) => return Ok(pump::file(std::os::fd::OwnedFd::from(stream))),
            Err(error) if Instant::now() > until => return Err(error),
            Err(_) => std::thread::sleep(Duration::from_millis(1)),
        }
    }
}

/// Containers of this server end with it. A crash is reported by the next
/// client as missing containers, so restart it instead of failing every call.
fn supervise() {
    loop {
        let started = Instant::now();
        match start_server().and_then(|mut server| server.wait()) {
            Ok(status) => eprintln!("Docker API server stopped: {status}"),
            Err(error) => eprintln!("Docker API server did not start: {error}"),
        }
        if started.elapsed() < Duration::from_secs(1) {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

/// Whether the VM may sleep: no container runs, and all files are on disk.
pub fn unused() -> io::Result<bool> {
    let mut server = UnixStream::connect(SOCKET)?;
    server.set_read_timeout(Some(Duration::from_secs(5)))?;
    server
        .write_all(b"GET /containers/json HTTP/1.1\r\nHost: bolt\r\nConnection: close\r\n\r\n")?;
    let mut reply = String::new();
    server.take(1 << 20).read_to_string(&mut reply)?;
    if !reply.starts_with("HTTP/1.1 200 ") || !reply.contains("\r\n\r\n[]") {
        return Ok(false);
    }
    // Containers of the desktop app and of the command line.
    let jobs = engine().args(["ps", "--json"]).output()?;
    if !jobs.status.success() || jobs.stdout.trim_ascii() != b"[]" {
        return Ok(false);
    }
    sys::sync_filesystem("/store")?;
    Ok(true)
}

/// Connections queue from here on, before the server itself is up.
pub fn listen() -> io::Result<File> {
    sys::listen(PORT)
}

pub fn run(listener: File) {
    std::thread::spawn(supervise);
    std::thread::spawn(move || loop {
        let client = match sys::accept(&listener) {
            Ok(Some(client)) => client,
            Ok(None) => continue,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                eprintln!("Docker API connection: {error}");
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        if ACTIVE.load(Ordering::Relaxed) >= CLIENTS {
            continue;
        }
        ACTIVE.fetch_add(1, Ordering::Relaxed);
        std::thread::spawn(move || {
            if let Err(error) = connect().and_then(|server| pump::join(client, server)) {
                eprintln!("Docker API connection: {error}");
            }
            ACTIVE.fetch_sub(1, Ordering::Relaxed);
        });
    });
}
