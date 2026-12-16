//! A foreground container gets a terminal of its own, like an interactive
//! exec. Bolt copies between it and the terminal that the user sees.
use super::{Capture, Child, Job};
use crate::{exec, network::Session};
use anyhow::Result;
use std::{
    fs::File,
    io::{stderr, stdin, stdout, IsTerminal},
    os::fd::{FromRawFd, OwnedFd},
    path::Path,
};

pub(super) struct Private {
    master: File,
    capture: Capture,
}

impl Private {
    /// Nothing unless both standard input and output are a terminal. Nothing
    /// as well on a host without pseudoterminals.
    pub(super) fn allocate() -> Result<Option<Self>> {
        if !stdout().is_terminal() || !stdin().is_terminal() {
            return Ok(None);
        }
        let Ok((master, [input, output, error])) =
            exec::terminal_pair(exec::terminal::dimensions())
        else {
            return Ok(None);
        };
        let error = if stderr().is_terminal() {
            error
        } else {
            // SAFETY: returns a new descriptor above the standard streams.
            let copy = unsafe { libc::fcntl(2, libc::F_DUPFD_CLOEXEC, 3) };
            super::check(copy)?;
            // SAFETY: fcntl succeeded, so this descriptor is ours alone.
            unsafe { OwnedFd::from_raw_fd(copy) }
        };
        Ok(Some(Self {
            master,
            capture: Capture {
                stdin: Some(input),
                stdout: output,
                stderr: error,
                tty: true,
            },
        }))
    }

    pub(super) fn run(
        self,
        image: &Path,
        job: &Job,
        session: &mut Session,
    ) -> Result<(Child, i32)> {
        // A background job can write to the terminal but must not read it.
        let interactive = exec::terminal::check_foreground().is_ok();
        let mut child = super::spawn_captured(image, job, self.capture, None)?;
        let watch = session.watch(&mut child)?;
        let main = Some(child.pid());
        let code = exec::terminal::relay(&watch, self.master, interactive, main, || {
            session.wait(&mut child)
        })?;
        Ok((child, code))
    }
}
