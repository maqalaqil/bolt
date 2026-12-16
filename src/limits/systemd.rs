//! Ask the user's own systemd manager for a delegated cgroup. One request on
//! its private socket needs neither a message bus nor a D-Bus library.
use anyhow::{bail, ensure, Context, Result};
use std::{
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// For the whole exchange, from the connection to the finished move.
pub(super) const TIMEOUT: Duration = Duration::from_secs(5);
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

/// Connect without waiting, even if the manager's queue is full.
fn connect(path: &Path) -> Result<Option<UnixStream>> {
    // SAFETY: zero is valid for every field of this plain C structure.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as _;
    let name = path.as_os_str().as_bytes();
    ensure!(
        name.len() < address.sun_path.len(),
        "{} is too long for a socket",
        path.display()
    );
    for (to, from) in address.sun_path.iter_mut().zip(name) {
        *to = *from as _;
    }
    // SAFETY: the new descriptor has no other owner, and the address lives
    // on the stack with the given size.
    let (stream, connected) = unsafe {
        let kind = libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;
        let fd = libc::socket(libc::AF_UNIX, kind, 0);
        if fd < 0 {
            return Err(io::Error::last_os_error()).context("creating a socket");
        }
        let stream = UnixStream::from_raw_fd(fd);
        let size = size_of_val(&address) as libc::socklen_t;
        let address = std::ptr::from_ref(&address).cast();
        (stream, libc::connect(fd, address, size) == 0)
    };
    if connected {
        return Ok(Some(stream));
    }
    let error = io::Error::last_os_error();
    match error.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => Ok(None),
        _ => Err(error).with_context(|| format!("connecting to {}", path.display())),
    }
}

/// One request to the manager. No step waits, because a server has other
/// clients, and a manager can hang.
struct Call {
    stream: Option<UnixStream>,
    output: Vec<u8>,
    sent: usize,
    input: Vec<u8>,
    greeted: bool,
}

impl Call {
    fn new(request: &[u8]) -> Self {
        // The socket already proves who we are, so leave the identity out.
        let mut output = b"\0AUTH EXTERNAL\r\nDATA\r\nBEGIN\r\n".to_vec();
        output.extend(request);
        Self {
            stream: None,
            output,
            sent: 0,
            input: Vec::new(),
            greeted: false,
        }
    }

    /// Sleep until systemd may have answered, at most 20 ms.
    fn wait(&self) {
        let Some(stream) = &self.stream else {
            return std::thread::sleep(Duration::from_micros(100));
        };
        let mut event = libc::pollfd {
            fd: stream.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: the stream stays open and event is the only entry. An
        // error or a signal only means an earlier look.
        unsafe { libc::poll(&mut event, 1, 20) };
    }

    /// Go on as far as possible. Returns true once systemd accepted.
    fn advance(&mut self) -> Result<bool> {
        if self.stream.is_none() {
            self.stream = connect(&session()?)?;
        }
        let Some(mut stream) = self.stream.as_ref() else {
            return Ok(false);
        };
        while self.sent < self.output.len() {
            match stream.write(&self.output[self.sent..]) {
                Ok(n) => self.sent += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e).context("asking the systemd user manager"),
            }
        }
        let mut chunk = [0; 4096];
        loop {
            if accepted(&mut self.input, &mut self.greeted)? {
                return Ok(true);
            }
            match stream.read(&mut chunk) {
                Ok(0) => bail!("the systemd user manager closed the connection"),
                Ok(n) => self.input.extend(&chunk[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e).context("reading from the systemd user manager"),
            }
            ensure!(
                self.input.len() <= MAX_REPLY,
                "oversized reply from systemd"
            );
        }
    }
}

/// Whether the data so far holds the answer to the request.
fn accepted(data: &mut Vec<u8>, greeted: &mut bool) -> Result<bool> {
    if !*greeted {
        // The server answers DATA and then OK, each on its own line.
        let Some(at) = data.windows(3).position(|w| w == b"OK ") else {
            ensure!(
                !data.starts_with(b"REJECTED") && !data.starts_with(b"ERROR"),
                "the systemd user manager refused this account"
            );
            return Ok(false);
        };
        let Some(end) = data[at..].windows(2).position(|w| w == b"\r\n") else {
            return Ok(false);
        };
        data.drain(..at + end + 2);
        *greeted = true;
    }
    while let Some((size, kind)) = frame(data)? {
        if data.len() < size {
            break;
        }
        match kind {
            2 => return Ok(true),
            3 => bail!("systemd: {}", explanation(&data[..size])),
            _ => drop(data.drain(..size)),
        }
    }
    Ok(false)
}

/// Move other processes of this account into a directory of our unit. This
/// waits for systemd, so a server calls it in a process of its own.
pub(super) fn attach(directory: &Path, pids: &[libc::pid_t]) -> Result<()> {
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
    body.array(4, |m| pids.iter().for_each(|pid| m.u32(*pid as u32)));
    let mut call = Call::new(&request("AttachProcessesToUnit", "ssau", &body));
    let since = Instant::now();
    while !call.advance()? {
        ensure!(
            since.elapsed() < TIMEOUT,
            "the systemd user manager did not answer"
        );
        call.wait();
    }
    Ok(())
}

const LOOK: Duration = Duration::from_micros(100);

/// A new unit for this process that its account may subdivide.
pub(super) struct Scope {
    unit: String,
    /// Open until the end. systemd would handle a closed connection before it
    /// starts the unit.
    call: Call,
    accepted: bool,
    since: Instant,
}

impl Scope {
    pub(super) fn new(unit: String) -> Self {
        Self {
            call: Call::new(&start_scope(&unit, std::process::id())),
            accepted: false,
            unit,
            since: Instant::now(),
        }
    }

    /// Returns true once this process is in the unit. Never waits.
    pub(super) fn advance(&mut self) -> Result<bool> {
        self.accepted = self.accepted || self.call.advance()?;
        // The answer only says that systemd queued the job to start the unit.
        if self.accepted && super::parent::own_cgroup()?.ends_with(&self.unit) {
            return Ok(true);
        }
        ensure!(
            self.since.elapsed() < TIMEOUT,
            "the systemd user manager did not set up a cgroup within {} seconds, check: systemctl --user status",
            TIMEOUT.as_secs()
        );
        Ok(false)
    }

    /// How long a server can leave this request alone.
    pub(super) fn pause(&self) -> Duration {
        // systemd usually needs a few milliseconds. Look less often later.
        let elapsed = self.since.elapsed();
        if elapsed < Duration::from_millis(10) {
            return LOOK;
        }
        (elapsed / 4).min(Duration::from_millis(20))
    }

    /// For a command that has nothing else to do.
    pub(super) fn finish(mut self) -> Result<()> {
        while !self.advance()? {
            if self.accepted {
                std::thread::sleep(LOOK);
            } else {
                self.call.wait();
            }
        }
        Ok(())
    }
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
    fn a_full_queue_is_no_reason_to_wait() -> Result<()> {
        let path = std::env::temp_dir().join(format!("bolt-queue-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = std::os::unix::net::UnixListener::bind(&path)?;
        // SAFETY: a live listening socket. Linux applies the shorter queue.
        ensure!(unsafe { libc::listen(listener.as_raw_fd(), 0) } == 0);
        let mut waiting = Vec::new();
        while let Some(stream) = connect(&path)? {
            waiting.push(stream);
            ensure!(waiting.len() < 8, "the queue never filled up");
        }
        drop(listener.accept()?);
        assert!(connect(&path)?.is_some());
        std::fs::remove_file(&path)?;
        assert!(connect(&path).is_err());
        Ok(())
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
