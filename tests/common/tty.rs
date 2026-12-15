//! A real outer Linux terminal, with bounded waits and teardown on assertion failure.
use std::{
    fs::File,
    io::{self, Read},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::process::CommandExt,
    },
    process::{Child, Command, ExitStatus},
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(10);

pub struct Client(pub Child);
impl Client {
    pub fn interactive(cmd: &mut Command, slave: &File) -> Self {
        cmd.stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave.try_clone().unwrap());
        // SAFETY: only async-signal-safe syscalls in the fresh child. Make the
        // outer PTY its controlling terminal so the kernel delivers SIGWINCH.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Self(cmd.spawn().unwrap())
    }

    pub fn wait(&mut self) -> Option<ExitStatus> {
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if let Some(status) = self.0.try_wait().unwrap() {
                return Some(status);
            }
            thread::sleep(Duration::from_millis(10));
        }
        None
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn size(rows: u16, cols: u16) -> libc::winsize {
    libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

pub fn pty() -> (File, File) {
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: openpty initializes two owned descriptors on success. Both
    // original descriptors must be closed at exec, leaving only stdio.
    unsafe {
        assert_eq!(
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                &size(37, 101)
            ),
            0,
            "{}",
            io::Error::last_os_error()
        );
        let pair = (File::from_raw_fd(master), File::from_raw_fd(slave));
        for fd in [master, slave] {
            assert_eq!(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC), 0);
        }
        assert_eq!(libc::fcntl(master, libc::F_SETFL, libc::O_NONBLOCK), 0);
        pair
    }
}

pub fn attributes(slave: &File) -> libc::termios {
    // SAFETY: tcgetattr initializes the terminal settings for this open PTY.
    unsafe {
        let mut settings = std::mem::zeroed();
        assert_eq!(libc::tcgetattr(slave.as_raw_fd(), &mut settings), 0);
        settings
    }
}

pub fn read_until(master: &mut File, marker: &str) -> String {
    let deadline = Instant::now() + TIMEOUT;
    let mut output = String::new();
    let mut buf = [0; 1024];
    while !output.contains(marker) {
        assert!(
            Instant::now() < deadline && output.len() < 16384,
            "waiting for {marker:?}: {output:?}"
        );
        match master.read(&mut buf) {
            Ok(0) => panic!("terminal closed: {output:?}"),
            Ok(n) => output.push_str(&String::from_utf8_lossy(&buf[..n])),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10))
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
            Err(e) => panic!("{e}: {output:?}"),
        }
    }
    output
}

pub fn resize(master: &File, rows: u16, cols: u16) {
    // SAFETY: TIOCSWINSZ reads this live winsize on the test PTY.
    assert_eq!(
        unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ as _, &size(rows, cols)) },
        0
    );
}
