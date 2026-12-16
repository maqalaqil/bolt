//! The CLI owns the private PTY master. Keep the user's terminal settings
//! scoped to the relay, including errors, supervisor disconnects and signals.
use anyhow::{ensure, Context, Result};
use std::{
    fs::File,
    io::{self, IsTerminal, Read, Write},
    ops::Range,
    os::{
        fd::{AsFd, AsRawFd, FromRawFd},
        unix::fs::{FileTypeExt, OpenOptionsExt},
    },
};

pub(crate) fn dimensions() -> [u16; 2] {
    for fd in [1, 0, 2] {
        // SAFETY: TIOCGWINSZ writes one winsize on success.
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ as _, &mut size) } == 0
            && size.ws_row > 0
            && size.ws_col > 0
        {
            return [size.ws_row, size.ws_col];
        }
    }
    [24, 80]
}

fn resize(master: &File) -> io::Result<()> {
    match super::resize_terminal(master, dimensions()) {
        Err(e) if e.raw_os_error() == Some(libc::EIO) => Ok(()),
        result => result,
    }
}

// A shell can launch this client in the background or resume it there.
// Do not apply raw settings to a terminal that another group controls.
pub(crate) fn check_foreground() -> io::Result<()> {
    // SAFETY: these calls only inspect stdin and our own process group.
    let foreground = unsafe { libc::tcgetpgrp(0) };
    if foreground < 0 {
        let e = io::Error::last_os_error();
        // An explicitly passed PTY need not be our controlling terminal.
        if e.raw_os_error() != Some(libc::ENOTTY) {
            return Err(e);
        }
    } else if foreground != unsafe { libc::getpgrp() } {
        return Err(io::Error::other(
            "interactive exec requires a foreground terminal",
        ));
    }
    Ok(())
}

pub(crate) struct Raw(libc::termios);

impl Raw {
    pub(crate) fn enable() -> io::Result<Self> {
        check_foreground()?;
        // SAFETY: tcgetattr initializes saved on success, cfmakeraw updates
        // only a copy. No async signal handler touches the terminal.
        unsafe {
            let mut saved = std::mem::zeroed();
            if libc::tcgetattr(0, &mut saved) < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut raw = saved;
            libc::cfmakeraw(&mut raw);
            if libc::tcsetattr(0, libc::TCSANOW, &raw) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(saved))
        }
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        // SAFETY: restore stdin from the saved, unmodified termios.
        while unsafe { libc::tcsetattr(0, libc::TCSANOW, &self.0) } < 0
            && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
        {}
    }
}

// This relay runs on the single CLI thread. Blocking signals before raw
// mode lets us poll them without a check-then-sleep race or a signal handler.
pub(crate) struct Signals {
    fd: File,
    previous: libc::sigset_t,
}

impl Signals {
    pub(crate) fn block() -> io::Result<Self> {
        // SAFETY: all signal sets are initialized before use. signalfd
        // returns a new close-on-exec descriptor, owned only by the CLI.
        unsafe {
            let mut mask = std::mem::zeroed();
            let mut previous = std::mem::zeroed();
            libc::sigemptyset(&mut mask);
            for sig in [
                libc::SIGWINCH,
                libc::SIGHUP,
                libc::SIGINT,
                libc::SIGTERM,
                libc::SIGQUIT,
                libc::SIGTSTP,
                libc::SIGTTOU,
            ] {
                libc::sigaddset(&mut mask, sig);
            }
            let fd = libc::signalfd(-1, &mask, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let fd = File::from_raw_fd(fd);
            if libc::sigprocmask(libc::SIG_BLOCK, &mask, &mut previous) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { fd, previous })
        }
    }

    pub(crate) fn read(&mut self) -> io::Result<i32> {
        let mut info = [0; std::mem::size_of::<libc::signalfd_siginfo>()];
        self.fd.read_exact(&mut info)?;
        // The first field in a Linux signalfd record is a native u32 signo.
        Ok(i32::from_ne_bytes(info[..4].try_into().unwrap()))
    }
}

impl AsRawFd for Signals {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.fd.as_raw_fd()
    }
}

impl Drop for Signals {
    fn drop(&mut self) {
        // SAFETY: the raw guard has already restored the terminal.
        unsafe {
            libc::sigprocmask(libc::SIG_SETMASK, &self.previous, std::ptr::null_mut());
        }
    }
}

// A dup shares status flags with the shell. Reopen terminal and pipe
// endpoints independently for nonblocking I/O. Preserve the shared file
// offset for ordinary redirected files.
pub(crate) fn endpoint(stream: impl AsFd, input: bool) -> io::Result<File> {
    let file = File::from(stream.as_fd().try_clone_to_owned()?);
    if file.is_terminal() || file.metadata()?.file_type().is_fifo() {
        if let Ok(handle) = File::options()
            .read(input)
            .write(!input)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(format!("/proc/self/fd/{}", file.as_raw_fd()))
        {
            return Ok(handle);
        }
    }
    Ok(file)
}

struct Buffer {
    bytes: [u8; 4096],
    pending: Range<usize>,
}

impl Buffer {
    fn new() -> Self {
        Self {
            bytes: [0; 4096],
            pending: 0..0,
        }
    }

    fn read(&mut self, source: &mut File) -> io::Result<bool> {
        match source.read(&mut self.bytes) {
            Ok(n) => {
                self.pending = 0..n;
                Ok(n > 0)
            }
            Err(e) if e.raw_os_error() == Some(libc::EIO) => Ok(false),
            Err(e) if transient(&e) => Ok(true),
            Err(e) => Err(e),
        }
    }

    fn write(&mut self, dest: &mut File) -> io::Result<()> {
        match dest.write(&self.bytes[self.pending.clone()]) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => self.pending.start += n,
            Err(e) if transient(&e) => (),
            Err(e) => return Err(e),
        }
        Ok(())
    }
}

pub(crate) fn transient(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
    )
}

pub(crate) fn event(file: &impl AsRawFd, flags: i16) -> libc::pollfd {
    libc::pollfd {
        fd: if flags == 0 { -1 } else { file.as_raw_fd() },
        events: flags,
        revents: 0,
    }
}

/// The signal that a typed key sends to the first process of a container when
/// that process keeps the default action. The kernel spares such a process,
/// but Ctrl-C must end a program that does not know that it is PID 1.
fn ends(master: &File, main: libc::pid_t, typed: &[u8]) -> Option<i32> {
    // SAFETY: the kernel fills both values through live pointers.
    let (mode, group) = unsafe {
        let (mut mode, mut group): (libc::termios, libc::pid_t) = std::mem::zeroed();
        if libc::tcgetattr(master.as_raw_fd(), &mut mode) != 0
            || libc::ioctl(master.as_raw_fd(), libc::TIOCGPGRP as _, &mut group) != 0
        {
            return None;
        }
        (mode, group)
    };
    if mode.c_lflag & libc::ISIG == 0 || group != main {
        return None;
    }
    let keys = [(libc::VINTR, libc::SIGINT), (libc::VQUIT, libc::SIGQUIT)];
    let (_, signal) = keys
        .into_iter()
        .find(|(key, _)| mode.c_cc[*key] != 0 && typed.contains(&mode.c_cc[*key]))?;
    let status = std::fs::read_to_string(format!("/proc/{main}/status")).ok()?;
    let chosen = ["SigIgn:", "SigCgt:"].iter().any(|field| {
        let line = status.lines().find_map(|line| line.strip_prefix(field));
        let set = line.and_then(|set| u64::from_str_radix(set.trim(), 16).ok());
        set.is_none_or(|set| set & 1 << (signal - 1) != 0)
    });
    (!chosen).then_some(signal)
}

/// Copy between the user's terminal and a private one until `done` becomes
/// readable and `finish` returns the exit status of the program. `main` is
/// set when that program is the first process of its container.
pub(crate) fn relay(
    done: &impl AsRawFd,
    mut master: File,
    interactive: bool,
    main: Option<libc::pid_t>,
    mut finish: impl FnMut() -> Result<i32>,
) -> Result<i32> {
    let mut number: libc::c_uint = 0;
    // SAFETY: TIOCGPTN writes a single unsigned integer for a PTY master.
    ensure!(
        unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCGPTN as _, &mut number) } == 0,
        "expected a PTY master"
    );
    // SAFETY: only this client owns the fresh PTY master.
    ensure!(
        unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } == 0,
        "cannot set nonblocking PTY mode"
    );
    let mut signals = Signals::block()?;
    let mut stdin = interactive
        .then(|| endpoint(io::stdin(), true))
        .transpose()?;
    let mut stdout = endpoint(io::stdout(), false)?;
    let mut raw = interactive.then(Raw::enable).transpose()?;
    resize(&master)?;
    let mut input = Buffer::new();
    let mut output = Buffer::new();
    let mut status = None;
    let mut open = true;
    // Descendants may keep the slave open after their command exits. Drain
    // queued output, without waiting indefinitely for EOF or a busy writer.
    let mut remaining = 1024usize * 1024;
    loop {
        let sending = open && status.is_none() && interactive;
        let mut master_events = if open && output.pending.is_empty() {
            libc::POLLIN
        } else {
            0
        };
        if sending && !input.pending.is_empty() {
            master_events |= libc::POLLOUT;
        }
        let draining = status.is_some() && output.pending.is_empty();
        if draining && (!open || remaining == 0) {
            break;
        }
        let mut fds = [
            event(&signals.fd, libc::POLLIN),
            event(done, if status.is_none() { libc::POLLIN } else { 0 }),
            event(&master, master_events),
            event(
                stdin.as_ref().unwrap_or(&master),
                if sending && input.pending.is_empty() {
                    libc::POLLIN
                } else {
                    0
                },
            ),
            event(
                &stdout,
                if !output.pending.is_empty() {
                    libc::POLLOUT
                } else {
                    0
                },
            ),
        ];
        // SAFETY: each descriptor and the full array remain live through poll.
        let n = unsafe {
            libc::poll(
                fds.as_mut_ptr(),
                fds.len() as _,
                if draining { 0 } else { -1 },
            )
        };
        if n == 0 {
            break;
        }
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err.into());
        }
        if fds[0].revents != 0 {
            match signals.read()? {
                libc::SIGWINCH => resize(&master)?,
                libc::SIGTSTP => {
                    drop(raw.take());
                    // SAFETY: suspend this CLI only, with the host tty restored.
                    unsafe {
                        libc::raise(libc::SIGSTOP);
                    }
                    raw = interactive.then(Raw::enable).transpose()?;
                    resize(&master)?;
                }
                sig => return Ok(128 + sig),
            }
        }
        if fds[1].revents != 0 {
            status = Some(finish()?);
        }
        if fds[4].revents != 0 {
            output.write(&mut stdout)?;
        }
        if fds[2].revents != 0 {
            if master_events & libc::POLLIN != 0 {
                open = output.read(&mut master)?;
                if status.is_some() {
                    remaining = remaining.saturating_sub(output.pending.len());
                }
            }
            if open && status.is_none() && master_events & libc::POLLOUT != 0 {
                if let Err(e) = input.write(&mut master) {
                    if e.raw_os_error() != Some(libc::EIO) {
                        return Err(e.into());
                    }
                    input.pending = 0..0;
                }
            }
        }
        if status.is_none() && open && fds[3].revents != 0 {
            if let Some(source) = &mut stdin {
                if !input.read(source)? {
                    return Ok(128 + libc::SIGHUP);
                }
                let typed = &input.bytes[input.pending.clone()];
                if let Some(signal) = main.and_then(|pid| ends(&master, pid, typed)) {
                    return Ok(128 + signal);
                }
            }
        }
    }
    drop(raw);
    drop(signals);
    status.context("missing exec status")
}
