//! Keep a ready standby's mount namespace alive until its child is reaped.
//! The last close can tear down the whole mount tree. Try to move that work
//! off the API loop without ever waiting for queue space or reusing a tree.
use anyhow::{ensure, Result};
use std::{
    fs::File,
    io,
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    process::{Child, Command, Stdio},
    rc::{Rc, Weak},
};

#[derive(Default)]
pub(super) struct Cleanup {
    worker: Option<Worker>,
    retired: Option<Child>,
}

struct Worker {
    sender: Rc<UnixStream>,
    child: Child,
}

pub(super) struct Pin {
    namespace: OwnedFd,
    sender: Weak<UnixStream>,
}

impl Cleanup {
    pub(super) fn pin(&mut self, pid: libc::pid_t) -> Option<Pin> {
        if self.retired.is_some() {
            return None;
        }
        // procfs policy may deny this optimization even for our own child.
        let namespace = File::open(format!("/proc/{pid}/ns/mnt")).ok()?.into();
        if let Some(worker) = &mut self.worker {
            if worker.child.try_wait().ok()?.is_some() {
                self.worker = None;
            }
        }
        if self.worker.is_none() {
            self.worker = Some(Worker::start().ok()?);
        }
        Some(Pin {
            namespace,
            sender: Rc::downgrade(&self.worker.as_ref()?.sender),
        })
    }

    // A removed container's detached root can also be the final
    // reference to an overlay. Use the same bounded, nonblocking handoff.
    pub(super) fn release(&self, root: File) {
        if let Some(worker) = &self.worker {
            let _ = crate::exec::send_fds_raw(&worker.sender, [root.as_raw_fd()]);
        }
    }

    pub(super) fn idle(&mut self) {
        if let Some(Worker { mut child, .. }) = self.worker.take() {
            // Drop the sender now, invalidating all outstanding weak pins.
            // SIGKILL also wakes a stopped helper. Reap it on a later turn.
            let _ = child.kill();
            self.retired = Some(child);
        }
    }

    pub(super) fn reap(&mut self) -> bool {
        if let Some(child) = &mut self.retired {
            match child.try_wait() {
                Ok(None) => return false,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => return false,
                // A terminal error such as ECHILD must not block a new batch.
                Ok(Some(_)) | Err(_) => (),
            }
            self.retired = None;
        }
        true
    }
}

impl Pin {
    pub(super) fn stale(&self) -> bool {
        self.sender.strong_count() == 0
    }
}

impl Drop for Pin {
    fn drop(&mut self) {
        if let Some(sender) = self.sender.upgrade() {
            // SCM_RIGHTS duplicates the reference only on success. The local
            // OwnedFd always closes, including on EAGAIN or worker failure.
            let _ = crate::exec::send_fds_raw(&sender, [self.namespace.as_raw_fd()]);
        }
    }
}

fn channel() -> io::Result<(Rc<UnixStream>, UnixStream)> {
    let (sender, receiver) = UnixStream::pair()?;
    sender.set_nonblocking(true)?;
    // A queued message pins a complete mount tree. Bound the buffer even
    // on systems with large defaults, allowing a short burst of reaps.
    let bytes: libc::c_int = 16 * 1024;
    // SAFETY: setsockopt reads exactly one integer from a live stack slot.
    if unsafe {
        libc::setsockopt(
            sender.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            std::ptr::addr_of!(bytes).cast(),
            size_of_val(&bytes) as libc::socklen_t,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok((Rc::new(sender), receiver))
}

impl Worker {
    fn start() -> io::Result<Self> {
        let (sender, receiver) = channel()?;
        let child = Command::new("/proc/self/exe")
            .arg("__mount-cleanup")
            .env_clear()
            .stdin(Stdio::from(OwnedFd::from(receiver)))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Self { sender, child })
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        self.idle();
        if let Some(mut child) = self.retired.take() {
            let _ = child.wait();
        }
    }
}

// sendmsg makes a second reference. If a fast helper immediately closes it,
// the API thread may still own the last reference and pay for tearing down
// the mount tree. The next message from the single-threaded daemon proves
// that the previous Pin has finished dropping its local descriptor. Hold
// only that most recent reference until the next message or idle shutdown.
#[derive(Default)]
struct Handoff(Option<OwnedFd>);

impl Handoff {
    fn advance(&mut self, receiver: &UnixStream) -> Result<()> {
        let [next] = crate::exec::receive_fds::<1>(receiver)?;
        self.0 = Some(next);
        Ok(())
    }
}

/// Private exec entry point. Only receive and close descriptors, never
/// interpret them as paths, enter namespaces, or perform mount operations.
pub(crate) fn run() -> Result<i32> {
    // SAFETY: fresh exec with a private descriptor table. Only stdio is used.
    unsafe {
        ensure!(libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32) == 0);
        ensure!(libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) == 0);
        ensure!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0);
    }
    let receiver = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    receiver.peer_addr()?;
    // EOF also covers a daemon exit before PR_SET_PDEATHSIG was armed.
    let mut handoff = Handoff::default();
    while handoff.advance(&receiver).is_ok() {}
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    // A concurrent test may briefly hold a copy between fork and exec.
    // Require actual EOF, with a deadline in case a descriptor leaked.
    fn assert_closed(mut peer: UnixStream) {
        peer.set_nonblocking(false).unwrap();
        peer.set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    }

    // A socket as the test pin lets its peer observe the last close.
    fn pin(sender: &Rc<UnixStream>) -> (Pin, UnixStream) {
        let (fd, peer) = UnixStream::pair().unwrap();
        peer.set_nonblocking(true).unwrap();
        (
            Pin {
                namespace: fd.into(),
                sender: Rc::downgrade(sender),
            },
            peer,
        )
    }

    #[test]
    fn idle_releases_pin_ownership_before_reaping_the_helper() -> Result<()> {
        let (sender, receiver) = channel()?;
        let (pin, _peer) = pin(&sender);
        let child = Command::new("sleep").arg("60").spawn()?;
        let mut cleanup = Cleanup {
            worker: Some(Worker { sender, child }),
            retired: None,
        };
        cleanup.idle();
        assert!(pin.stale());
        assert!(cleanup.worker.is_none());
        assert!(cleanup.retired.is_some());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !cleanup.reap() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(cleanup.retired.is_none());
        drop(receiver);
        Ok(())
    }

    #[test]
    fn detached_roots_use_the_existing_helper_or_close_locally() -> Result<()> {
        let mut cleanup = Cleanup::default();
        let (root, peer) = UnixStream::pair()?;
        cleanup.release(File::from(OwnedFd::from(root)));
        assert_closed(peer);
        let (sender, receiver) = channel()?;
        receiver.set_nonblocking(true)?;
        let child = Command::new("sleep").arg("60").spawn()?;
        cleanup.worker = Some(Worker { sender, child });
        let (root, peer) = UnixStream::pair()?;
        cleanup.release(File::from(OwnedFd::from(root)));
        let [held] = crate::exec::receive_fds::<1>(&receiver)?;
        drop(held);
        assert_closed(peer);
        Ok(())
    }

    #[test]
    fn last_close_moves_to_receiver() {
        let (sender, receiver) = channel().unwrap();
        receiver.set_nonblocking(true).unwrap();
        let (pin, mut peer) = pin(&sender);
        drop(pin);
        let [fd] = crate::exec::receive_fds::<1>(&receiver).unwrap();
        assert_eq!(
            peer.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(fd);
        assert_closed(peer);
    }

    #[test]
    fn fast_receiver_waits_for_the_next_transfer_or_shutdown() {
        let (sender, receiver) = channel().unwrap();
        let mut handoff = Handoff::default();
        let (first, mut first_peer) = UnixStream::pair().unwrap();
        first_peer.set_nonblocking(true).unwrap();

        // Make the helper win the race with the sender's local close.
        crate::exec::send_fds_raw(&sender, [first.as_raw_fd()]).unwrap();
        handoff.advance(&receiver).unwrap();
        drop(first);
        assert_eq!(
            first_peer.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );

        let (last, mut last_peer) = pin(&sender);
        drop(last);
        handoff.advance(&receiver).unwrap();
        assert_closed(first_peer);
        assert_eq!(
            last_peer.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(sender);
        assert!(handoff.advance(&receiver).is_err());
        drop(handoff);
        assert_closed(last_peer);
    }

    #[test]
    fn expired_or_broken_channel_closes_locally() {
        let (sender, receiver) = channel().unwrap();
        let (first, a) = pin(&sender);
        let (second, b) = pin(&sender);
        drop(receiver);
        drop(first);
        assert_closed(a);
        drop(sender);
        assert!(second.stale());
        drop(second);
        assert_closed(b);
    }

    #[test]
    fn full_channel_closes_locally() {
        let (sender, _receiver) = channel().unwrap();
        let file = File::open("/dev/null").unwrap();
        for _ in 0..256 {
            if let Err(err) = crate::exec::send_fds_raw(&sender, [file.as_raw_fd()]) {
                assert_eq!(
                    err.downcast_ref::<io::Error>().unwrap().kind(),
                    io::ErrorKind::WouldBlock
                );
                let (pin, peer) = pin(&sender);
                drop(pin);
                assert_closed(peer);
                return;
            }
        }
        panic!("unexpectedly large cleanup queue");
    }
}
