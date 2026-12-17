//! Closing a connection with unread input resets it. A client that is still
//! sending an upload could then miss why it was refused. So the answer goes
//! out first, and the remaining input is read and thrown away until the client
//! closes or its time is up.
use std::{
    io::{self, Read},
    net::Shutdown,
    os::unix::net::UnixStream,
    time::{Duration, Instant},
};

/// Read this much as fast as it comes. Most uploads end earlier.
const FAST: usize = 4 << 20;
/// Then read in steps with pauses. The connection fills up meanwhile, so a
/// client has to stop sending and finds the answer. This also bounds what one
/// that never stops can send.
const STEP: usize = 64 << 10;
const PAUSE: Duration = Duration::from_millis(15);
/// The time for all of it, and the longest wait for more input.
const MAX_TIME: Duration = Duration::from_secs(10);
const MAX_SILENCE: Duration = Duration::from_secs(5);

/// What a refused client may still send, from the moment it was answered.
pub(super) struct Rest {
    end: Instant,
    heard: Instant,
    /// How much to read before the next pause.
    quota: usize,
    resume: Instant,
}

impl Default for Rest {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            end: now + MAX_TIME,
            heard: now,
            quota: FAST,
            resume: now,
        }
    }
}

impl Rest {
    /// When to close the connection in any case.
    pub(super) fn deadline(&self) -> Instant {
        self.end.min(self.heard + MAX_SILENCE)
    }

    /// How long to leave the input where it is.
    pub(super) fn pause(&self) -> Option<Duration> {
        let left = self.resume.saturating_duration_since(Instant::now());
        (!left.is_zero()).then_some(left)
    }

    /// Read once. Returns false at the end of the input.
    pub(super) fn discard(&mut self, mut stream: &UnixStream) -> io::Result<bool> {
        let count = stream.read(&mut [0; 8192])?;
        self.heard = Instant::now();
        self.quota = self.quota.saturating_sub(count);
        if self.quota == 0 {
            self.quota = STEP;
            self.resume = self.heard + PAUSE;
        }
        Ok(count > 0)
    }
}

/// The same for a process of its own, which may wait for its client.
pub(super) fn close(stream: &UnixStream) -> io::Result<()> {
    stream.shutdown(Shutdown::Write)?;
    let mut rest = Rest::default();
    loop {
        if let Some(pause) = rest.pause() {
            std::thread::sleep(pause);
        }
        let left = rest.deadline().saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        stream.set_read_timeout(Some(left))?;
        if !rest.discard(stream)? {
            return Ok(());
        }
    }
}
