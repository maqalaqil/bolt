//! Ask the user's own systemd manager for a delegated cgroup. One request on
//! its private socket needs neither a message bus nor a D-Bus library.
use anyhow::{bail, ensure, Context, Result};
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_REPLY: usize = 1 << 20;

fn runtime_dir() -> PathBuf {
    // Accounts switched with sudo or cron often lack the variable.
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", host_uid())))
}

/// The account's ID outside the mapped namespace that launchers may join.
fn host_uid() -> u32 {
    // SAFETY: getuid has no arguments or failure mode.
    let uid = unsafe { libc::getuid() };
    std::fs::read_to_string("/proc/self/uid_map")
        .ok()
        .and_then(|map| outer_id(&map, uid))
        .unwrap_or(uid)
}

fn outer_id(map: &str, id: u32) -> Option<u32> {
    map.lines().find_map(|line| {
        let mut fields = line.split_ascii_whitespace().map(str::parse::<u32>);
        let [inner, outer, count] = [(); 3].map(|()| fields.next().and_then(Result::ok));
        let offset = id.checked_sub(inner?)?;
        (offset < count?).then_some(outer?.checked_add(offset)?)
    })
}

/// The manager's socket, if this account has a running user session.
fn socket() -> Option<PathBuf> {
    let path = runtime_dir().join("systemd/private");
    path.exists().then_some(path)
}

fn session() -> Result<PathBuf> {
    socket().with_context(|| {
        format!(
            "this account has no systemd user session in {}. Log in as that user, or run: sudo loginctl enable-linger {}",
            runtime_dir().display(),
            host_uid()
        )
    })
}

/// Little-endian D-Bus marshalling for the few types used here.
#[derive(Default)]
struct Message(Vec<u8>);

impl Message {
    fn align(&mut self, to: usize) {
        self.0.resize(self.0.len().next_multiple_of(to), 0);
    }
    fn u32(&mut self, value: u32) {
        self.align(4);
        self.0.extend(value.to_le_bytes());
    }
    fn string(&mut self, value: &str) {
        self.u32(value.len() as u32);
        self.0.extend(value.as_bytes());
        self.0.push(0);
    }
    fn signature(&mut self, value: &str) {
        self.0.push(value.len() as u8);
        self.0.extend(value.as_bytes());
        self.0.push(0);
    }
    fn array(&mut self, align: usize, fill: impl FnOnce(&mut Self)) {
        self.u32(0);
        let length = self.0.len() - 4;
        self.align(align);
        let start = self.0.len();
        fill(self);
        let size = (self.0.len() - start) as u32;
        self.0[length..length + 4].copy_from_slice(&size.to_le_bytes());
    }
    fn property(&mut self, name: &str, signature: &str, value: impl FnOnce(&mut Self)) {
        self.align(8);
        self.string(name);
        self.signature(signature);
        value(self);
    }
}

fn request(method: &str, signature: &str, body: &Message) -> Vec<u8> {
    let mut message = Message(vec![b'l', 1, 0, 1]);
    message.u32(body.0.len() as u32);
    message.u32(1);
    message.array(8, |m| {
        for (code, kind, value) in [
            (1, "o", "/org/freedesktop/systemd1"),
            (2, "s", "org.freedesktop.systemd1.Manager"),
            (3, "s", method),
            (6, "s", "org.freedesktop.systemd1"),
            (8, "g", signature),
        ] {
            m.align(8);
            m.0.push(code);
            m.signature(kind);
            if kind == "g" {
                m.signature(value);
            } else {
                m.string(value);
            }
        }
    });
    message.align(8);
    message.0.extend(&body.0);
    message.0
}

fn start_scope(unit: &str, pid: u32) -> Vec<u8> {
    let mut body = Message::default();
    body.string(unit);
    body.string("fail");
    body.array(8, |m| {
        m.property("Description", "s", |m| m.string("Bolt containers"));
        m.property("Delegate", "b", |m| m.u32(1));
        m.property("PIDs", "au", |m| m.array(4, |m| m.u32(pid)));
        m.property("CollectMode", "s", |m| m.string("inactive-or-failed"));
    });
    body.array(8, |_| {});
    request("StartTransientUnit", "ssa(sv)a(sa(sv))", &body)
}

/// Total size of the first message and its type, once the header arrived.
fn frame(data: &[u8]) -> Result<Option<(usize, u8)>> {
    let Some(header) = data.get(..16) else {
        return Ok(None);
    };
    ensure!(header[0] == b'l', "unexpected byte order from systemd");
    let word = |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().unwrap()) as usize;
    let size = (16 + word(12)).next_multiple_of(8) + word(4);
    ensure!(size <= MAX_REPLY, "oversized reply from systemd");
    Ok(Some((size, header[1])))
}

/// The explanation is the body's first string, at an aligned offset.
fn explanation(message: &[u8]) -> String {
    let word = |at: usize| {
        message
            .get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize)
    };
    let text = word(12).and_then(|fields| {
        let start = (16 + fields).next_multiple_of(8);
        message.get(start + 4..(start + 4).checked_add(word(start)?)?)
    });
    text.map_or_else(
        || "no explanation".into(),
        |text| String::from_utf8_lossy(text).into_owned(),
    )
}

/// Send one request and wait until systemd accepts it.
fn call(request: &[u8]) -> Result<()> {
    let path = session()?;
    let mut stream =
        UnixStream::connect(&path).with_context(|| format!("connecting to {}", path.display()))?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    // The socket already proves who we are, so leave the identity out.
    stream.write_all(b"\0AUTH EXTERNAL\r\nDATA\r\nBEGIN\r\n")?;
    stream.write_all(request)?;
    let mut data = Vec::new();
    let mut chunk = [0; 4096];
    let mut greeted = false;
    let mut read = |data: &mut Vec<u8>| -> Result<()> {
        let n = stream
            .read(&mut chunk)
            .context("waiting for the systemd user manager")?;
        ensure!(n != 0, "the systemd user manager closed the connection");
        data.extend(&chunk[..n]);
        ensure!(data.len() <= MAX_REPLY, "oversized reply from systemd");
        Ok(())
    };
    loop {
        if !greeted {
            // The server answers DATA and then OK, each on its own line.
            match data.windows(3).position(|w| w == b"OK ") {
                Some(at) => {
                    if let Some(end) = data[at..].windows(2).position(|w| w == b"\r\n") {
                        data.drain(..at + end + 2);
                        greeted = true;
                        continue;
                    }
                }
                None => ensure!(
                    !data.starts_with(b"REJECTED") && !data.starts_with(b"ERROR"),
                    "the systemd user manager refused this account"
                ),
            }
        } else if let Some((size, kind)) = frame(&data)? {
            if data.len() >= size {
                match kind {
                    2 => return Ok(()),
                    3 => bail!("systemd: {}", explanation(&data[..size])),
                    _ => {
                        data.drain(..size);
                        continue;
                    }
                }
            }
        }
        read(&mut data)?;
    }
}

/// Move this process into a new unit that its account may subdivide. The
/// move has finished, and /proc/self/cgroup shows the unit, on success.
pub(super) fn delegate(unit: &str) -> Result<()> {
    call(&start_scope(unit, std::process::id()))?;
    // The reply only says that systemd queued the job to start the unit.
    let deadline = std::time::Instant::now() + TIMEOUT;
    while !super::parent::own_cgroup()?.ends_with(unit) {
        ensure!(
            std::time::Instant::now() < deadline,
            "systemd did not start {unit} in time"
        );
        std::thread::sleep(Duration::from_micros(100));
    }
    Ok(())
}

/// Move another process of this account into a directory of our unit.
pub(super) fn attach(directory: &Path, pid: libc::pid_t) -> Result<()> {
    let name = |path: &Path| path.file_name().and_then(|n| n.to_str()).map(str::to_owned);
    let unit = directory.parent().and_then(name);
    let (Some(unit), Some(child)) = (unit.filter(|u| u.ends_with(".scope")), name(directory))
    else {
        bail!(
            "no permission to move the container into {}",
            directory.display()
        );
    };
    let mut body = Message::default();
    body.string(&unit);
    body.string(&format!("/{child}"));
    body.array(4, |m| m.u32(pid as u32));
    call(&request("AttachProcessesToUnit", "ssau", &body))
}

/// Where the user manager keeps its units, if it is running.
pub(super) fn manager_cgroup() -> Result<PathBuf> {
    session()?;
    let uid = host_uid();
    let path = PathBuf::from(format!(
        "/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service"
    ));
    ensure!(path.exists(), "missing cgroup {}", path.display());
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_aligned_and_sized() {
        let message = start_scope("bolt-1.scope", 4242);
        // The header describes this one message exactly.
        assert_eq!(frame(&message).unwrap(), Some((message.len(), 1)));
        assert!(message.windows(4).any(|w| w == 4242u32.to_le_bytes()));
        assert_eq!(frame(&message[..15]).unwrap(), None);
        let mut other = message.clone();
        other[0] = b'B';
        assert!(frame(&other).is_err());
        other[0] = b'l';
        other[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(frame(&other).is_err());
    }

    #[test]
    fn errors_show_the_first_string() {
        let mut reply = Message(vec![b'l', 3, 0, 1]);
        reply.u32(11);
        reply.u32(2);
        reply.array(8, |m| m.0.extend([4, 1, b's', 0]));
        reply.align(8);
        reply.string("denied");
        assert_eq!(explanation(&reply.0), "denied");
        for end in 0..reply.0.len() {
            explanation(&reply.0[..end]);
        }
    }

    #[test]
    fn outer_ids_follow_the_mapping() {
        let map = "         0       1002          1\n         1     231072      65536\n";
        assert_eq!(outer_id(map, 0), Some(1002));
        assert_eq!(outer_id(map, 5), Some(231076));
        assert_eq!(outer_id(map, 70000), None);
        assert_eq!(outer_id("0 0 4294967295", 1000), Some(1000));
    }
}
