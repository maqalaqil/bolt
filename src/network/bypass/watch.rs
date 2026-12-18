//! A small process that keeps a copy of every container's filter. While the
//! API server runs, it only waits. Once the server is gone, it lets each
//! reported connection take the container's usual path, so that containers
//! that outlive the server keep their network.
use super::{listen_for, receive_descriptor, send_descriptor};
use anyhow::{Context, Result};
use std::{
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
};

pub(super) struct Watcher(UnixStream);

impl Watcher {
    /// Fork the watcher. Call while the process still has a single thread.
    pub(super) fn start() -> Result<Self> {
        let status = std::fs::read_to_string("/proc/self/status")?;
        let threads = status
            .lines()
            .find_map(|line| line.strip_prefix("Threads:"));
        anyhow::ensure!(
            threads.map(str::trim) == Some("1"),
            "the tcp bypass watcher must start before any other thread"
        );
        let (server, watcher) = UnixStream::pair()?;
        // SAFETY: the process has one thread here, so the child may run Rust
        // code; it never returns into the caller.
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(io::Error::last_os_error()).context("starting the tcp bypass watcher");
        }
        if pid == 0 {
            drop(server);
            watch(watcher);
        }
        Ok(Self(server))
    }

    /// Keep a copy of one container's filter.
    pub(super) fn keep(&self, listener: &OwnedFd) -> io::Result<()> {
        send_descriptor(&self.0, listener)
    }
}

const CONTROL: u64 = u64::MAX;

fn watch(control: UnixStream) -> ! {
    // SAFETY: plain system calls in a fresh single-threaded child.
    unsafe {
        // Keep only standard streams and the channel from the server.
        libc::dup2(control.as_raw_fd(), 3);
        libc::syscall(libc::SYS_close_range, 4u32, u32::MAX, 0u32);
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::signal(signal, libc::SIG_DFL);
        }
        libc::prctl(libc::PR_SET_NAME, c"bolt-bypass".as_ptr());
    }
    std::mem::forget(control);
    // SAFETY: descriptor 3 is the channel, duplicated above.
    let control = unsafe { UnixStream::from_raw_fd(3) };
    let code = match serve(&control) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("bolt: tcp bypass watcher: {error}");
            1
        }
    };
    // SAFETY: the child ends without running the parent's exit handlers.
    unsafe { libc::_exit(code) }
}

fn poller() -> io::Result<OwnedFd> {
    // SAFETY: epoll_create1 returns a new descriptor or -1.
    let fd = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn change(poll: &OwnedFd, operation: i32, fd: i32, token: u64, events: u32) -> io::Result<()> {
    let mut event = libc::epoll_event { events, u64: token };
    // SAFETY: a live epoll descriptor and event.
    if unsafe { libc::epoll_ctl(poll.as_raw_fd(), operation, fd, &mut event) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// While the server lives, listen only for the end of each container (the
/// kernel always reports that). Afterwards, also answer reports.
pub(super) fn serve(control: &UnixStream) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let namespace = std::fs::metadata("/proc/thread-self/ns/net")?.ino();
    let poll = poller()?;
    change(
        &poll,
        libc::EPOLL_CTL_ADD,
        control.as_raw_fd(),
        CONTROL,
        libc::EPOLLIN as u32,
    )?;
    let mut listeners: Vec<Option<OwnedFd>> = Vec::new();
    let mut alive = true;
    let mut events = [libc::epoll_event { events: 0, u64: 0 }; 64];
    loop {
        if !alive && listeners.iter().all(Option::is_none) {
            return Ok(());
        }
        // SAFETY: the kernel fills at most the stated number of events.
        let count = unsafe { libc::epoll_wait(poll.as_raw_fd(), events.as_mut_ptr(), 64, -1) };
        if count < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(io::Error::last_os_error());
        }
        for event in &events[..count as usize] {
            let (token, flags) = (event.u64, event.events);
            if token == CONTROL {
                match receive_descriptor(control) {
                    Ok(Some(listener)) => {
                        let wanted = if alive { 0 } else { libc::EPOLLIN as u32 };
                        let index = listeners.len();
                        change(
                            &poll,
                            libc::EPOLL_CTL_ADD,
                            listener.as_raw_fd(),
                            index as u64,
                            wanted,
                        )?;
                        listeners.push(Some(listener));
                    }
                    // The server has ended: answer from now on.
                    _ => {
                        alive = false;
                        change(&poll, libc::EPOLL_CTL_DEL, control.as_raw_fd(), CONTROL, 0)?;
                        for (index, listener) in listeners.iter().enumerate() {
                            if let Some(listener) = listener {
                                let fd = listener.as_raw_fd();
                                change(
                                    &poll,
                                    libc::EPOLL_CTL_MOD,
                                    fd,
                                    index as u64,
                                    libc::EPOLLIN as u32,
                                )?;
                            }
                        }
                    }
                }
                continue;
            }
            let index = token as usize;
            let Some(listener) = listeners.get(index).and_then(Option::as_ref) else {
                continue;
            };
            if flags & libc::EPOLLIN as u32 != 0 {
                pass(listener, namespace);
            } else if flags & (libc::EPOLLHUP | libc::EPOLLERR) as u32 != 0 {
                // Every process of that container has ended.
                listeners[index] = None;
            }
        }
    }
}

/// Let one reported connection run on the container's own socket, and
/// check a reported `listen()` as the server would.
fn pass(listener: &OwnedFd, namespace: u64) {
    // SAFETY: all-zero is a valid request buffer.
    let mut request: libc::seccomp_notif = unsafe { std::mem::zeroed() };
    // SAFETY: a buffer of the type that this request fills.
    if unsafe {
        libc::ioctl(
            listener.as_raw_fd(),
            libc::SECCOMP_IOCTL_NOTIF_RECV,
            &mut request,
        )
    } < 0
    {
        return;
    }
    let response = if request.data.nr == libc::SYS_listen as i32 {
        libc::seccomp_notif_resp {
            id: request.id,
            val: 0,
            error: -listen_for(&request, namespace),
            flags: 0,
        }
    } else {
        libc::seccomp_notif_resp {
            id: request.id,
            val: 0,
            error: 0,
            flags: libc::SECCOMP_USER_NOTIF_FLAG_CONTINUE as u32,
        }
    };
    // SAFETY: a response of the type that this request reads.
    unsafe {
        libc::ioctl(
            listener.as_raw_fd(),
            libc::SECCOMP_IOCTL_NOTIF_SEND,
            &response,
        )
    };
}
