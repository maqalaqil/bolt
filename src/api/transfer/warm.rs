//! Starting a transfer process takes about a millisecond, which a client of
//! a short request (a push of known layers, a removal) would wait for. So
//! after each transfer the server starts the next process at once, and that
//! one waits for its request: the request file and the client connection.
use anyhow::{bail, Context, Result};
use std::{
    fs::File,
    io,
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    path::Path,
    process::{Child, Command, Stdio},
};

/// The argument of a process that waits for its request.
pub(crate) const WAIT: &str = "--wait";

pub(super) struct Warm {
    child: Option<Child>,
    control: UnixStream,
}

impl Warm {
    pub(super) fn spawn(base: &Path) -> Result<Self> {
        let (control, theirs) = UnixStream::pair()?;
        let child = Command::new("/proc/self/exe")
            .args([super::COMMAND, WAIT])
            .env("BOLT_HOME", base)
            .process_group(0)
            .stdin(Stdio::from(OwnedFd::from(theirs)))
            .stdout(Stdio::null())
            .spawn()
            .context("starting an image transfer")?;
        Ok(Self {
            child: Some(child),
            control,
        })
    }

    /// The process that now owns the request, or an error if it has gone.
    pub(super) fn hand(mut self, request: &File, stream: &UnixStream) -> Result<Child> {
        let child = self.child.as_mut().context("no waiting transfer")?;
        if !matches!(child.try_wait(), Ok(None)) {
            bail!("the waiting transfer process has ended");
        }
        let fds = [request.as_raw_fd(), stream.as_fd().as_raw_fd()];
        crate::exec::send_fds_raw(&self.control, fds)?;
        self.child.take().context("no waiting transfer")
    }
}

impl Drop for Warm {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            // SAFETY: the unreaped child owns this process group ID.
            unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
            let _ = child.wait();
        }
    }
}

/// In the waiting process: make the request standard input and the client
/// standard output. False if the server ended without sending one.
pub(super) fn receive() -> Result<bool> {
    let control = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    let Ok([request, stream]) = crate::exec::receive_fds::<2>(&control) else {
        return Ok(false);
    };
    for (fd, target) in [(&request, 0), (&stream, 1)] {
        // SAFETY: both descriptors are live; dup2 replaces standard I/O.
        if unsafe { libc::dup2(fd.as_raw_fd(), target) } < 0 {
            return Err(io::Error::last_os_error().into());
        }
    }
    Ok(true)
}
