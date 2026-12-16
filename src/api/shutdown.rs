//! Give every container the time to stop that its stop options allow, when
//! the server itself is asked to stop.
use super::{ChildWatch, Container, State, FORCE};
use anyhow::Result;
use std::{
    fs::File,
    io,
    os::{fd::AsRawFd, unix::net::UnixListener},
    sync::atomic::Ordering,
};

impl Container {
    fn running(&self) -> bool {
        self.child.is_some() && self.exit.get().is_none()
    }
}

/// Refuse new connections at once, instead of letting them wait for a server
/// that does not answer any more.
pub(super) fn refuse(listener: &UnixListener) {
    // SAFETY: a live socket and an integer operation.
    unsafe { libc::shutdown(listener.as_raw_fd(), libc::SHUT_RDWR) };
}

/// Closing the last reference to a writable layer waits until the disk has its
/// files. Layers that are closed together share that wait. All threads have
/// ended when this returns, so processes can be started safely afterwards.
pub(super) fn unmount(mut layers: Vec<File>) {
    const THREADS: usize = 16;
    let share = layers.len().div_ceil(THREADS).max(1);
    let mut threads = Vec::new();
    while layers.len() > share {
        let part = layers.split_off(layers.len() - share);
        // If no thread can start, the files are closed right here.
        if let Ok(thread) = std::thread::Builder::new().spawn(move || drop(part)) {
            threads.push(thread);
        }
    }
    drop(layers);
    for thread in threads {
        let _ = thread.join();
    }
}

impl State {
    /// All containers stop at the same time, so that this takes as long as
    /// the slowest one.
    pub(super) fn stop_containers(&mut self) -> Result<()> {
        for (id, container) in self.jobs.iter_mut().filter(|(_, c)| c.running()) {
            if let Err(error) = container.control(true, "") {
                eprintln!("bolt: stopping container {id}: {error:#}");
            }
        }
        let mut fds = Vec::new();
        loop {
            let mut timeout = 500;
            let force = FORCE.load(Ordering::Relaxed);
            let mut running = false;
            fds.clear();
            for container in self.jobs.values_mut().filter(|c| c.running()) {
                running = true;
                container.check_stop(&mut timeout);
                container.watch = ChildWatch::register(
                    &mut fds,
                    container.startup.as_ref(),
                    container.pidfd.as_ref(),
                    &mut timeout,
                    0,
                );
                container.logs.watch(&mut fds);
            }
            if !running || force {
                // The caller kills and reaps the rest.
                return Ok(());
            }
            // SAFETY: the descriptors stay open until the call returns.
            if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout) } < 0 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error.into());
                }
                continue;
            }
            for container in self.jobs.values_mut().filter(|c| c.running()) {
                if container.watch.should_reap(&fds) && container.reap(false)?.is_some() {
                    continue;
                }
                // A full pipe would keep the container from stopping.
                container.logs.drain(Some(&fds));
            }
        }
    }
}
