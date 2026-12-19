//! Build independent stages in separate processes. A launch needs a
//! single-threaded process, so threads cannot do this.
use super::plan::Unsupported;
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::net::UnixStream,
    },
};

#[derive(Serialize, Deserialize)]
enum Outcome<T> {
    Done(T),
    Unsupported(String),
    Failed(String),
}

/// A running process. Dropping it stops everything that it started.
pub struct Worker {
    pid: libc::pid_t,
    output: File,
    pub stage: usize,
}

pub fn pipe() -> Result<(File, File)> {
    let mut fds = [0; 2];
    // SAFETY: room for both descriptors, which get one owner each.
    unsafe {
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) < 0 {
            return Err(io::Error::last_os_error()).context("creating a pipe for a build stage");
        }
        Ok((File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])))
    }
}

impl Worker {
    pub fn start<T: Serialize>(stage: usize, run: impl FnOnce() -> Result<T>) -> Result<Self> {
        let (output, mut input) = pipe()?;
        let parent = std::process::id();
        // SAFETY: the launcher is single threaded.
        match unsafe { libc::fork() } {
            -1 => Err(io::Error::last_os_error()).context("starting a build stage"),
            0 => {
                let code = i32::from(child(parent, &mut input, run).is_err());
                // SAFETY: leave without running the parent's destructors.
                unsafe { libc::_exit(code) }
            }
            pid => Ok(Self { pid, output, stage }),
        }
    }

    /// Whether its result is there.
    pub fn ended(&self) -> bool {
        let mut own = self.waiting();
        // SAFETY: one live entry and descriptor. This does not wait.
        unsafe { libc::poll(&raw mut own, 1, 0) != 0 }
    }

    /// Wait for the result, but only as long as the client is there.
    pub fn attended<T: DeserializeOwned>(self, client: &UnixStream) -> Result<T> {
        let client = libc::pollfd {
            fd: client.as_raw_fd(),
            events: libc::POLLRDHUP,
            revents: 0,
        };
        let mut fds = [self.waiting(), client];
        // SAFETY: the list and its descriptors stay live during the call.
        while unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
            let error = io::Error::last_os_error();
            ensure!(error.kind() == io::ErrorKind::Interrupted, error);
        }
        ensure!(fds[0].revents != 0, "the client has cancelled the build");
        self.result()
    }

    fn waiting(&self) -> libc::pollfd {
        libc::pollfd {
            fd: self.output.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }
    }

    fn result<T: DeserializeOwned>(mut self) -> Result<T> {
        let mut bytes = Vec::new();
        self.output.read_to_end(&mut bytes)?;
        ensure!(!bytes.is_empty(), "a build stage stopped unexpectedly");
        match serde_json::from_slice(&bytes).context("reading the result of a build stage")? {
            Outcome::Done(value) => Ok(value),
            Outcome::Unsupported(reason) => Err(Unsupported(reason).into()),
            Outcome::Failed(error) => bail!("{error}"),
        }
    }
}

/// Die with the parent process.
pub fn follow_parent() -> Result<()> {
    // SAFETY: integer arguments only.
    ensure!(unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) } == 0);
    Ok(())
}

fn child<T: Serialize>(
    parent: u32,
    output: &mut File,
    run: impl FnOnce() -> Result<T>,
) -> Result<()> {
    follow_parent()?;
    // SAFETY: no arguments. The parent may have gone already.
    ensure!(unsafe { libc::getppid() } as u32 == parent);
    let outcome = match run() {
        Ok(value) => Outcome::Done(value),
        Err(error) if error.is::<Unsupported>() => Outcome::Unsupported(error.to_string()),
        Err(error) => Outcome::Failed(format!("{error:#}")),
    };
    Ok(output.write_all(&serde_json::to_vec(&outcome)?)?)
}

/// Wait until one worker has finished or failed, and take it off the list.
pub fn wait_any<T: DeserializeOwned>(workers: &mut Vec<Worker>) -> Result<(usize, T)> {
    let mut fds: Vec<_> = workers.iter().map(Worker::waiting).collect();
    // SAFETY: the list and its descriptors stay live during the call.
    while unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, -1) } < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error).context("waiting for build stages");
        }
    }
    let ready = fds
        .iter()
        .position(|fd| fd.revents != 0)
        .ok_or_else(|| anyhow!("no build stage is running"))?;
    let worker = workers.swap_remove(ready);
    let stage = worker.stage;
    Ok((stage, worker.result()?))
}

impl Drop for Worker {
    fn drop(&mut self) {
        // SAFETY: an unreaped child of this process.
        unsafe {
            libc::kill(self.pid, libc::SIGKILL);
            while libc::waitpid(self.pid, std::ptr::null_mut(), 0) < 0
                && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
            {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_and_errors_come_back() {
        let mut workers = vec![
            Worker::start(1, || Ok("one".to_owned())).unwrap(),
            Worker::start(2, || Ok("two".to_owned())).unwrap(),
        ];
        let mut results: Vec<(usize, String)> =
            (0..2).map(|_| wait_any(&mut workers).unwrap()).collect();
        results.sort();
        assert_eq!(results, [(1, "one".into()), (2, "two".into())]);

        let start = |error: fn() -> anyhow::Error| {
            let mut workers = vec![Worker::start::<()>(0, || Err(error())).unwrap()];
            wait_any::<()>(&mut workers).unwrap_err()
        };
        assert!(start(|| Unsupported("x".into()).into()).is::<Unsupported>());
        assert_eq!(
            start(|| anyhow!("in").context("out")).to_string(),
            "out: in"
        );
    }
}
