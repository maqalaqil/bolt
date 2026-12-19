//! Unprivileged guest endpoint. No shell interpolation or host mounts.
//! One virtio socket per call keeps container monitoring independent of jobs.
use crate::{
    boot::engine,
    docker, names,
    policy::{permitted, valid},
    ports, shares, ssh, sys,
};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{fs::OpenOptionsExt, net::UnixStream, process::CommandExt},
    },
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

const PORT: u32 = 4221;
/// The Mac listens here for one connection that means "accepting requests".
const READY: u32 = 4220;
const END: u32 = 1 << 31;
const LIMIT: usize = 262_145;
const CLIENTS: usize = 16;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "Invalid Bolt request")
}

fn frame(out: &mut File, bytes: &[u8]) -> io::Result<()> {
    out.write_all(&(bytes.len() as u32).to_be_bytes())?;
    out.write_all(bytes)
}

fn execute(client: &mut File, args: &[&str], seconds: u64) -> io::Result<u32> {
    let (mut reader, writer) = UnixStream::pair()?;
    let mut child = engine()
        .args(args)
        .stdout(OwnedFd::from(writer.try_clone()?))
        .stderr(OwnedFd::from(writer))
        .process_group(0)
        .spawn()?;
    let until = Instant::now() + Duration::from_secs(seconds);
    let result = (|| {
        let mut left = LIMIT;
        let mut buf = [0u8; 8192];
        let mut fds = [
            libc::pollfd {
                fd: client.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: reader.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        loop {
            if Instant::now() >= until {
                return Ok(124);
            }
            // Reading/closing the client after its single request cancels a job.
            // SAFETY: both descriptors and the poll array are live for this call.
            if unsafe { libc::poll(fds.as_mut_ptr(), 2, 100) } < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(io::Error::last_os_error());
            }
            if fds[0].revents != 0 {
                return Ok(130);
            }
            if fds[1].revents != 0 {
                let count = reader.read(&mut buf)?;
                if count == 0 {
                    if let Some(status) = child.try_wait()? {
                        return Ok(status.code().unwrap_or(125) as u32);
                    }
                    std::thread::sleep(Duration::from_millis(2));
                } else if left > 0 {
                    frame(client, &buf[..count.min(left)])?;
                    left = left.saturating_sub(count);
                }
            }
        }
    })();
    if child.try_wait()?.is_none() {
        // SAFETY: the unreaped direct child still owns this process group ID.
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
        let _ = child.wait();
    }
    result
}

static IMPORT: std::sync::Mutex<()> = std::sync::Mutex::new(());
fn request(client: &mut File) -> io::Result<u32> {
    let mut header = [0u8; 8];
    client.read_exact(&mut header)?;
    let length = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
    let bytes = u32::from_be_bytes(header[4..].try_into().unwrap()) as u64;
    if !(1..=131_072).contains(&length) || bytes > 512 << 20 {
        return Err(invalid());
    }
    let mut data = vec![0; length];
    client.read_exact(&mut data)?;
    let text = std::str::from_utf8(&data).map_err(|_| invalid())?;
    let args = text
        .strip_suffix('\0')
        .ok_or_else(invalid)?
        .split('\0')
        .collect::<Vec<_>>();
    if bytes == 0 {
        match args.as_slice() {
            ["@shutdown"] => std::process::exit(0),
            ["@ping"] => return Ok(0),
            ["@idle"] => return Ok(u32::from(!docker::unused()?)),
            _ if permitted(&args) => return execute(client, &args, 60),
            _ => return Err(invalid()),
        }
    }
    let ["import", tag] = args.as_slice() else {
        return Err(invalid());
    };
    if !valid(tag, true) {
        return Err(invalid());
    }
    let _guard = IMPORT.lock().map_err(|_| invalid())?;
    const ARCHIVE: &str = "/store/.incoming";
    let _ = fs::remove_file(ARCHIVE);
    let mut archive = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(ARCHIVE)?;
    let result = (|| {
        if io::copy(&mut client.take(bytes), &mut archive)? != bytes {
            return Err(invalid());
        }
        drop(archive);
        if fs::symlink_metadata(format!("/store/tags/{tag}")).is_ok() {
            frame(client, b"That tag already exists. Choose another name.\n")?;
            return Ok(125);
        }
        execute(client, &["import", tag, ARCHIVE], 180)
    })();
    let _ = fs::remove_file(ARCHIVE);
    if matches!(result, Ok(0)) {
        // The VM may disappear as soon as the desktop receives the final frame.
        sys::sync_filesystem("/store")?;
    }
    result
}

static ACTIVE: AtomicUsize = AtomicUsize::new(0);

pub fn run() -> io::Result<()> {
    let listener = sys::listen(PORT)?;
    ports::run()?;
    ssh::run()?;
    shares::watch(shares::listen()?);
    let docker_listener = docker::listen()?;
    // Connections queue from here on, so the Mac may start sending now.
    sys::connect(READY)?;
    docker::run(docker_listener);
    names::run()?;
    loop {
        let mut client = match sys::accept(&listener) {
            Ok(Some(client)) => client,
            Ok(None) => continue,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if ACTIVE.load(Ordering::Relaxed) >= CLIENTS {
            continue;
        }
        ACTIVE.fetch_add(1, Ordering::Relaxed);
        std::thread::spawn(move || {
            let code = request(&mut client).unwrap_or_else(|error| {
                let _ = frame(&mut client, format!("Bolt Linux: {error}\n").as_bytes());
                125
            });
            let _ = client.write_all(&(END | code).to_be_bytes());
            ACTIVE.fetch_sub(1, Ordering::Relaxed);
        });
    }
}
