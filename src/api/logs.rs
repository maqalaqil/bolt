//! Retain a bounded tail in the daemon, independent of API reader speed.
//! Only the daemon's pipe ends are nonblocking. Applications keep normal
//! blocking stdio and never have to wait for a client to request their logs.
use super::{pollfd, runtime, Reply};
use anyhow::{ensure, Result};
use std::{
    collections::VecDeque,
    fs::File,
    io::{self, Read},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::Path,
};

const MAX_BYTES: usize = 256 * 1024;
// Alternating one-byte writes must also have a bounded metadata cost.
const MAX_SPANS: usize = 1024;

struct Reader {
    file: File,
    slot: usize,
}

impl Reader {
    fn ready(&self, fds: &[libc::pollfd]) -> bool {
        fds.get(self.slot)
            .is_some_and(|fd| fd.fd == self.file.as_raw_fd() && fd.revents != 0)
    }
}

// Make only the daemon's end nonblocking. The payload sees an ordinary
// blocking pipe regardless of which direction the bytes travel.
pub(super) fn output_pipe() -> io::Result<(File, OwnedFd)> {
    pipe(0)
}

pub(super) fn input_pipe() -> io::Result<(File, OwnedFd)> {
    pipe(1)
}

fn pipe(daemon: usize) -> io::Result<(File, OwnedFd)> {
    let mut pair = [-1; 2];
    // SAFETY: pipe2 initializes both unique descriptors on success.
    unsafe {
        if libc::pipe2(pair.as_mut_ptr(), libc::O_CLOEXEC) < 0 {
            return Err(io::Error::last_os_error());
        }
        let file = File::from_raw_fd(pair[daemon]);
        let payload = OwnedFd::from_raw_fd(pair[1 - daemon]);
        if libc::fcntl(file.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((file, payload))
    }
}

#[derive(Default)]
pub(crate) struct Logs {
    readers: [Option<Reader>; 2],
    // Each span describes a contiguous run of stdout (0) or stderr (1).
    spans: VecDeque<(usize, usize)>,
    bytes: VecDeque<u8>,
    pub(crate) truncated: bool,
}

impl Logs {
    pub(crate) fn raw(&self) -> impl Iterator<Item = u8> + '_ {
        self.bytes.iter().copied()
    }

    pub(crate) fn spawn_gated(
        &mut self,
        image: &Path,
        job: &runtime::Job,
        gate: Option<crate::pool::Gate>,
    ) -> Result<runtime::Child> {
        let (out, stdout) = output_pipe()?;
        let (err, stderr) = output_pipe()?;
        let child = runtime::spawn_captured(image, job, stdout, stderr, gate)?;
        self.readers = [out, err].map(|file| {
            Some(Reader {
                file,
                slot: usize::MAX,
            })
        });
        Ok(child)
    }

    pub(crate) fn watch(&mut self, fds: &mut Vec<libc::pollfd>) {
        for reader in self.readers.iter_mut().flatten() {
            reader.slot = fds.len();
            fds.push(pollfd(reader.file.as_raw_fd(), libc::POLLIN));
        }
    }

    pub(crate) fn drain(&mut self, events: Option<&[libc::pollfd]>) {
        // Most daemon turns concern another container or a client socket.
        // Skip the 16 KiB buffer and leave both pipes untouched in that case.
        if !self
            .readers
            .iter()
            .flatten()
            .any(|r| events.is_none_or(|fds| r.ready(fds)))
        {
            return;
        }
        let mut buf = [0u8; 16 * 1024];
        for stream in 0..2 {
            let Some(mut reader) = self.readers[stream].take() else {
                continue;
            };
            // Bound work per turn even if both streams are perpetually ready.
            // After waitpid, the PID namespace has exited. Drain final pipe
            // contents before making the exit status observable to clients.
            let mut remaining = match events {
                Some(fds) if !reader.ready(fds) => 0,
                Some(_) => 4,
                None => usize::MAX,
            };
            let mut keep = true;
            while remaining > 0 {
                match reader.file.read(&mut buf) {
                    Ok(0) => {
                        keep = false;
                        break;
                    }
                    Ok(n) => {
                        self.append(stream, &buf[..n]);
                        remaining -= 1;
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        self.truncated = true;
                        keep = false;
                        break;
                    }
                }
            }
            if keep && events.is_some() {
                self.readers[stream] = Some(reader);
            }
        }
    }

    fn append(&mut self, stream: usize, data: &[u8]) {
        if let Some((_, len)) = self.spans.back_mut().filter(|(s, _)| *s == stream) {
            *len += data.len();
        } else {
            self.spans.push_back((stream, data.len()));
        }
        self.bytes.extend(data);
        while self.spans.len() > MAX_SPANS || self.bytes.len() > MAX_BYTES {
            self.truncated = true;
            let (kind, len) = self.spans.pop_front().unwrap();
            let remove = if self.spans.len() >= MAX_SPANS {
                len
            } else {
                len.min(self.bytes.len() - MAX_BYTES)
            };
            self.bytes.drain(..remove);
            if remove < len {
                self.spans.push_front((kind, len - remove));
            }
        }
    }

    pub(super) fn reply(&mut self, query: &str) -> Result<Reply> {
        let mut args = super::query_args(query)?;
        let enabled = [
            super::boolean(args.remove("stdout"))?,
            super::boolean(args.remove("stderr"))?,
        ];
        ensure!(enabled.contains(&true), "select stdout or stderr");
        let tail = match args.remove("tail") {
            None | Some("all") => None,
            Some(n) => Some(n.parse::<usize>()?),
        };
        ensure!(args.is_empty(), "unsupported logs query");
        let data = self.bytes.make_contiguous();
        let mut skip = 0;
        if let Some(lines) = tail {
            // Count backwards in the selected byte stream only. A terminal
            // newline ends the last line, without introducing an empty one.
            let mut end = data.len();
            let mut seen = 0;
            let mut last = true;
            'outer: for &(stream, len) in self.spans.iter().rev() {
                end -= len;
                if enabled[stream] {
                    for i in (end..end + len).rev() {
                        if !last && data[i] == b'\n' {
                            seen += 1;
                        }
                        if seen == lines {
                            skip = i + 1;
                            break 'outer;
                        }
                        last = false;
                    }
                }
            }
        }
        let mut body = Vec::new();
        let mut offset = 0;
        for &(stream, len) in &self.spans {
            let start = offset.max(skip);
            offset += len;
            if enabled[stream] && offset > start {
                // Docker's non-TTY stream header includes a big-endian length.
                body.extend_from_slice(&[stream as u8 + 1, 0, 0, 0]);
                body.extend_from_slice(&((offset - start) as u32).to_be_bytes());
                body.extend_from_slice(&data[start..offset]);
            }
        }
        Ok(Reply::Logs(body, self.truncated))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unrelated_poll_events_leave_logs_pending_until_ready_or_final_drain() -> Result<()> {
        use std::io::Write;
        let mut logs = Logs::default();
        let (file, writer) = output_pipe()?;
        let mut writer = File::from(writer);
        logs.readers[0] = Some(Reader { file, slot: 0 });
        let mut fds = vec![pollfd(writer.as_raw_fd(), libc::POLLOUT)];
        fds[0].revents = libc::POLLOUT;
        writer.write_all(b"pending")?;
        // Ignore a stale slot, a previously empty table and an idle reader.
        logs.drain(Some(&fds));
        logs.drain(Some(&[]));
        logs.watch(&mut fds);
        logs.drain(Some(&fds));
        assert!(logs.bytes.is_empty());
        fds[1].revents = libc::POLLIN;
        logs.drain(Some(&fds));
        assert_eq!(logs.bytes.make_contiguous(), b"pending");
        writer.write_all(b" at exit")?;
        drop(writer);
        logs.drain(None);
        assert_eq!(logs.bytes.make_contiguous(), b"pending at exit");
        assert!(logs.readers[0].is_none());
        Ok(())
    }

    #[test]
    fn selected_stream_tail_counts_partial_lines_and_preserves_binary() -> Result<()> {
        let mut logs = Logs::default();
        logs.append(0, b"first\npa");
        logs.append(1, b"err\n");
        logs.append(0, b"rtial\n\xff");
        let Reply::Logs(data, false) = logs.reply("stdout=1&tail=2")? else {
            panic!("expected a complete log response")
        };
        assert_eq!(
            data,
            b"\x01\0\0\0\0\0\0\x02pa\x01\0\0\0\0\0\0\x07rtial\n\xff"
        );
        assert!(
            matches!(logs.reply("stderr=true&tail=1")?, Reply::Logs(b, false) if b == b"\x02\0\0\0\0\0\0\x04err\n")
        );
        assert!(matches!(logs.reply("stderr=true&tail=0")?, Reply::Logs(b, false) if b.is_empty()));
        for bad in [
            "",
            "stdout=0",
            "stdout=1&follow=1",
            "stdout=1&tail=-1",
            "stdout=1&stdout=0",
            "stderr=yes",
        ] {
            assert!(logs.reply(bad).is_err(), "{bad}");
        }
        Ok(())
    }

    #[test]
    fn retention_bounds_payload_and_metadata() {
        let mut logs = Logs::default();
        logs.append(0, &vec![0; MAX_BYTES]);
        logs.append(1, b"last");
        assert_eq!(logs.bytes.len(), MAX_BYTES);
        assert_eq!(logs.spans[0], (0, MAX_BYTES - 4));
        assert!(logs.truncated);
        for i in 0..MAX_SPANS {
            logs.append(i % 2, b"x");
        }
        assert_eq!(logs.spans.len(), MAX_SPANS);
        assert_eq!(logs.bytes.len(), MAX_SPANS);
    }
}
