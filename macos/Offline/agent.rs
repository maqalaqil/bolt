//! Unprivileged guest endpoint. No networking, shell interpolation or host mounts.
//! One virtio socket per call keeps container monitoring independent of jobs.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::{fs::OpenOptionsExt, net::UnixStream, process::CommandExt};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const PORT: u32 = 4221;
const HOST: u32 = 2;
const END: u32 = 1 << 31;
const LIMIT: usize = 262_145;

// Linux sockaddr_vm and pollfd ABI for aarch64-unknown-linux-musl.
#[repr(C)]
#[derive(Default)]
struct Address {
    family: u16,
    reserved: u16,
    port: u32,
    cid: u32,
    padding: [u8; 4],
}
#[repr(C)]
struct Poll {
    fd: i32,
    events: i16,
    returned: i16,
}
extern "C" {
    fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
    fn bind(fd: i32, address: *const Address, size: u32) -> i32;
    fn listen(fd: i32, backlog: i32) -> i32;
    fn accept4(fd: i32, address: *mut Address, size: *mut u32, flags: i32) -> i32;
    fn poll(fds: *mut Poll, count: usize, ms: i32) -> i32;
    fn kill(pid: i32, signal: i32) -> i32;
    fn syncfs(fd: i32) -> i32;
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "Invalid Bolt request")
}

fn valid(value: &str, image: bool) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b) || (image && b == b':'))
}

fn restart(value: &str) -> bool {
    matches!(value, "no" | "always" | "unless-stopped" | "on-failure")
        || value
            .strip_prefix("on-failure:")
            .is_some_and(|n| n.parse::<u32>().is_ok_and(|n| n > 0))
}

// Accept typed options only. In particular, never expose bind mounts, outbound
// networking, arbitrary entrypoints or privilege escalation through the VM.
fn detached(mut args: &[&str]) -> bool {
    if let ["--read-only", rest @ ..] = args {
        args = rest;
    }
    loop {
        match args {
            [tag] => return valid(tag, true),
            ["--entrypoint", "/bin/sh", tag, "-ec", script] => {
                return valid(tag, true) && !script.is_empty() && script.len() <= 16_384
            }
            [flag, value, rest @ ..] if !value.is_empty() => {
                let allowed = match *flag {
                    "--restart" => restart(value),
                    "--volume" => value.split_once(':').is_some_and(|(name, target)| {
                        valid(name, false) && target.starts_with('/')
                    }),
                    "--env" => value.contains('='),
                    "--workdir" => value.starts_with('/'),
                    "--hostname" | "--user" | "--scratch-mb" | "--health-cmd"
                    | "--health-interval" | "--health-retries" => true,
                    "--security-opt" => *value == "no-new-privileges",
                    _ => false,
                };
                if !allowed {
                    return false;
                }
                args = rest;
            }
            _ => return false,
        }
    }
}

fn permitted(args: &[&str]) -> bool {
    match args {
        ["--version"] | ["images"] | ["ps"] | ["ps", "--json"] => true,
        ["image", "inspect", tag] => valid(tag, true),
        ["logs" | "stop", "--id", id, name] => {
            valid(name, false) && id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
        }
        ["update", "--id", id, "--restart", policy, name] => {
            valid(name, false)
                && id.len() == 32
                && id.bytes().all(|b| b.is_ascii_hexdigit())
                && restart(policy)
        }
        ["run", "-d", "--name", name, "--network", "none" | "loopback", rest @ ..] => {
            valid(name, false) && detached(rest)
        }
        ["run", rest @ ..] => {
            let tail = match rest {
                ["--rm", tail @ ..] => tail,
                _ => return false,
            };
            match tail {
                ["--network", "none", "--read-only", "--entrypoint", "/bin/sh", tag, "-ec", script]
                | ["--network", "none", "--entrypoint", "/bin/sh", tag, "-ec", script] => {
                    valid(tag, true) && !script.is_empty() && script.len() <= 16_384
                }
                _ => false,
            }
        }
        _ => false,
    }
}

fn frame(out: &mut File, bytes: &[u8]) -> io::Result<()> {
    out.write_all(&(bytes.len() as u32).to_be_bytes())?;
    out.write_all(bytes)
}

fn execute(client: &mut File, args: &[&str], seconds: u64) -> io::Result<u32> {
    let (mut reader, writer) = UnixStream::pair()?;
    let mut child = Command::new("/bin/bolt")
        .args(args)
        .stdin(Stdio::null())
        .stdout(OwnedFd::from(writer.try_clone()?))
        .stderr(OwnedFd::from(writer))
        .process_group(0)
        .spawn()?;
    let until = Instant::now() + Duration::from_secs(seconds);
    let result = (|| {
        let mut left = LIMIT;
        let mut buf = [0u8; 8192];
        let mut fds = [
            Poll {
                fd: client.as_raw_fd(),
                events: 1,
                returned: 0,
            },
            Poll {
                fd: reader.as_raw_fd(),
                events: 1,
                returned: 0,
            },
        ];
        loop {
            if Instant::now() >= until {
                return Ok(124);
            }
            // Reading/closing the client after its single request cancels a job.
            // SAFETY: both descriptors and the poll array are live for this call.
            if unsafe { poll(fds.as_mut_ptr(), 2, 100) } < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(io::Error::last_os_error());
            }
            if fds[0].returned != 0 {
                return Ok(130);
            }
            if fds[1].returned != 0 {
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
            kill(-(child.id() as i32), 9);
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
        flush_store()?;
    }
    result
}

// The VM may disappear as soon as the desktop receives the final frame.
// Drain dirty image files, tag metadata and the filesystem journal before
// acknowledging either an import or the initial starter on a brand-new disk.
fn flush_store() -> io::Result<()> {
    let store = File::open("/store")?;
    // SAFETY: store owns the descriptor until syncfs returns.
    if unsafe { syncfs(store.as_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

static ACTIVE: AtomicUsize = AtomicUsize::new(0);
fn main() -> io::Result<()> {
    flush_store()?;
    const CLOEXEC: i32 = 0x80000;
    const SIZE: u32 = std::mem::size_of::<Address>() as u32;
    let address = Address {
        family: 40,
        port: PORT,
        cid: u32::MAX,
        ..Default::default()
    };
    // SAFETY: AF_VSOCK, SOCK_STREAM. The listener lives until process exit.
    let fd = unsafe { socket(40, 1 | CLOEXEC, 0) };
    if fd < 0 || unsafe { bind(fd, &address, SIZE) } < 0 || unsafe { listen(fd, 16) } < 0 {
        return Err(io::Error::last_os_error());
    }
    loop {
        let mut source = Address::default();
        let mut size = SIZE;
        // SAFETY: accept4 initializes at most SIZE bytes in source and returns
        // a new descriptor, which is immediately transferred to File.
        let peer = unsafe { accept4(fd, &mut source, &mut size, CLOEXEC) };
        if peer < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(io::Error::last_os_error());
        }
        let mut client = unsafe { File::from_raw_fd(peer) };
        if size != SIZE || source.cid != HOST || ACTIVE.load(Ordering::Relaxed) >= 16 {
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_command_requires_a_named_isolated_container() {
        let mut args = vec![
            "run",
            "-d",
            "--name",
            "server-1",
            "--network",
            "none",
            "web:1",
        ];
        assert!(permitted(&args));
        args.insert(6, "--read-only");
        assert!(permitted(&args));
        for (i, value) in [
            (3, "--bad"),
            (3, ""),
            (5, "host"),
            (6, "--privileged"),
            (7, "a/../b"),
            (7, "--privileged"),
            (7, ""),
        ] {
            let mut bad = args.clone();
            bad[i] = value;
            assert!(!permitted(&bad));
        }
        args.push("extra");
        assert!(!permitted(&args));
        assert!(!permitted(&["run", "--rm", "--network", "none", "web:1"]));
    }

    #[test]
    fn restrict_desktop_requests() {
        let prefix = ["run", "-d", "--name", "demo", "--network", "loopback"];
        let check = |tail: &[&str]| permitted(&[prefix.as_slice(), tail].concat());
        assert!(check(&[
            "--env",
            "FLAG=1",
            "--volume",
            "data:/tmp",
            "--restart",
            "always",
            "app"
        ]));
        assert!(!check(&["--volume", "/store:/tmp", "app"]));
        assert!(!check(&["--privileged", "app"]));
        assert!(!check(&["--network", "slirp", "app"]));
        assert!(permitted(&[
            "update",
            "--id",
            &"a".repeat(32),
            "--restart",
            "on-failure:2",
            "app"
        ]));
        assert!(permitted(&[
            "run",
            "--rm",
            "--network",
            "none",
            "--entrypoint",
            "/bin/sh",
            "alpine:demo",
            "-ec",
            "echo hello"
        ]));
        assert!(permitted(&["logs", "--id", &"0".repeat(32), "test"]));
        for bad in [
            &["logs", "test"][..],
            &["run", "--privileged"],
            &["image", "inspect", "../foo"],
            &["api"],
            &["import", "tag", "/dev/vdb"],
        ] {
            assert!(!permitted(bad));
        }
    }
}
