//! A helper process that makes and removes cgroups while a server is so busy
//! that it has no quiet moment for that. It exists only during such times.
use super::{leaf, remove as remove_all, NESTING};
use std::{
    fs,
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::net::UnixStream},
    path::Path,
};

/// Messages are cgroup numbers in both directions, with these flags.
const REMOVE: u64 = 1 << 63;
const FAILED: u64 = 1 << 62;
const SIZE: usize = size_of::<u64>();

pub(super) enum Report {
    Made(u64),
    /// A process that is still exiting keeps this cgroup.
    Kept(u64),
}

pub(super) struct Maker {
    pid: libc::pid_t,
    channel: UnixStream,
    /// Requests without an answer.
    making: Vec<u64>,
    removing: Vec<u64>,
    partial: Vec<u8>,
    collected: bool,
}

fn serve(parent: &Path, mut channel: UnixStream, server: u32) -> io::Result<()> {
    // SAFETY: integer arguments and a literal only. The parent check covers
    // a server that ended before the first call.
    unsafe {
        let signal = libc::SIGKILL as libc::c_ulong;
        if libc::prctl(libc::PR_SET_PDEATHSIG, signal, 0, 0, 0) != 0
            || libc::getppid() as u32 != server
        {
            return Err(io::Error::last_os_error());
        }
        libc::prctl(libc::PR_SET_NAME, c"bolt-cgroups".as_ptr());
    }
    // Sockets and pipes of the server's clients must not stay open.
    crate::runtime::close_except([channel.as_raw_fd() as u32]).map_err(io::Error::other)?;
    let mut message = [0; SIZE];
    loop {
        // The server closes the channel when it is quiet again.
        channel.read_exact(&mut message)?;
        let asked = u64::from_ne_bytes(message);
        let path = leaf(parent, server, asked & !REMOVE);
        let result = if asked & REMOVE == 0 {
            fs::create_dir(path)
        } else {
            remove_all(&path, NESTING)
        };
        let answer = asked | if result.is_ok() { 0 } else { FAILED };
        channel.write_all(&answer.to_ne_bytes())?;
    }
}

impl Maker {
    pub(super) fn start(parent: &Path) -> io::Result<Self> {
        let (channel, peer) = UnixStream::pair()?;
        channel.set_nonblocking(true)?;
        let server = std::process::id();
        // SAFETY: the server is single threaded. The child never returns to
        // the caller's code and never runs the server's exit handlers.
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(io::Error::last_os_error());
        }
        if pid == 0 {
            let _ = serve(parent, peer, server);
            // SAFETY: see above.
            unsafe { libc::_exit(0) }
        }
        Ok(Self {
            pid,
            channel,
            making: Vec::new(),
            removing: Vec::new(),
            partial: Vec::new(),
            collected: false,
        })
    }

    pub(super) fn making(&self) -> usize {
        self.making.len()
    }

    pub(super) fn idle(&self) -> bool {
        self.making.is_empty() && self.removing.is_empty()
    }

    pub(super) fn idle_removal(&self) -> bool {
        self.removing.is_empty()
    }

    /// Callers keep few requests open, so a channel that is full or closed
    /// means that the helper does not work any more.
    pub(super) fn ask(&mut self, make: &[u64], remove: &[u64]) -> io::Result<()> {
        self.making.extend(make);
        self.removing.extend(remove);
        let all = make
            .iter()
            .copied()
            .chain(remove.iter().map(|n| n | REMOVE));
        let bytes: Vec<u8> = all.flat_map(u64::to_ne_bytes).collect();
        // SAFETY: a live socket and buffer. Without a reader this returns an
        // error instead of a signal.
        let sent = unsafe {
            libc::send(
                self.channel.as_raw_fd(),
                bytes.as_ptr().cast(),
                bytes.len(),
                libc::MSG_NOSIGNAL,
            )
        };
        if sent < 0 {
            return Err(io::Error::last_os_error());
        }
        if sent as usize != bytes.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        Ok(())
    }

    /// Everything that the helper has done since the last call.
    pub(super) fn reports(&mut self) -> io::Result<Vec<Report>> {
        if self.idle() {
            return Ok(Vec::new());
        }
        let mut buffer = [0; 64 * SIZE];
        match self.channel.read(&mut buffer) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(size) => self.partial.extend_from_slice(&buffer[..size]),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(Vec::new()),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Ok(Vec::new()),
            Err(e) => return Err(e),
        }
        let whole = self.partial.len() / SIZE * SIZE;
        let mut reports = Vec::new();
        for answer in self.partial[..whole].chunks_exact(SIZE) {
            let answer = u64::from_ne_bytes(answer.try_into().unwrap_or_default());
            let number = answer & !(REMOVE | FAILED);
            let list = if answer & REMOVE == 0 {
                &mut self.making
            } else {
                &mut self.removing
            };
            list.retain(|n| *n != number);
            reports.push(match (answer & REMOVE != 0, answer & FAILED != 0) {
                (false, false) => Report::Made(number),
                // Removed, or the server makes one itself if it needs it.
                (true, false) | (false, true) => continue,
                (true, true) => Report::Kept(number),
            });
        }
        self.partial.drain(..whole);
        Ok(reports)
    }

    /// End the helper and return all requests without an answer, those to
    /// make and those to remove. Each of them may have been done.
    pub(super) fn end(mut self) -> (Vec<u64>, Vec<u64>) {
        self.collect(libc::SIGKILL);
        (
            std::mem::take(&mut self.making),
            std::mem::take(&mut self.removing),
        )
    }

    fn collect(&mut self, signal: libc::c_int) {
        if std::mem::replace(&mut self.collected, true) {
            return;
        }
        // SAFETY: the uncollected child still owns its ID. It is blocked in
        // a read or ends after the call in progress.
        unsafe {
            libc::kill(self.pid, signal);
            while libc::waitpid(self.pid, std::ptr::null_mut(), 0) < 0
                && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
            {}
        }
    }
}

impl Drop for Maker {
    fn drop(&mut self) {
        self.collect(libc::SIGKILL);
    }
}
