//! Closing a connection with unread input resets it. A client that is still
//! sending an upload could then miss why it was refused. So the answer goes
//! out first, and some of the remaining input is read and thrown away.
use std::{
    io::{self, Read},
    net::Shutdown,
    os::unix::net::UnixStream,
    time::{Duration, Instant},
};

/// Clients stop when they see the answer. The rest get no more than this.
const MAX_BYTES: usize = 4 << 20;
pub(super) const MAX_TIME: Duration = Duration::from_secs(15);

/// What a refused client may still send.
pub(super) struct Rest(usize);

impl Default for Rest {
    fn default() -> Self {
        Self(MAX_BYTES)
    }
}

impl Rest {
    /// Read once. Returns false at the end of the input or of the limit.
    pub(super) fn discard(&mut self, mut stream: &UnixStream) -> io::Result<bool> {
        let count = stream.read(&mut [0; 8192])?;
        self.0 = self.0.saturating_sub(count);
        Ok(count > 0 && self.0 > 0)
    }
}

/// The same for a process of its own, which may wait for its client.
pub(super) fn close(stream: &UnixStream) -> io::Result<()> {
    stream.shutdown(Shutdown::Write)?;
    let deadline = Instant::now() + MAX_TIME;
    let mut rest = Rest::default();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        stream.set_read_timeout(Some(left))?;
        if !rest.discard(stream)? {
            return Ok(());
        }
    }
}
