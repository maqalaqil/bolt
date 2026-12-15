//! Retain a bounded tail in the daemon, independent of API reader speed.
//! Only the daemon's pipe ends are nonblocking. Applications keep normal
//! blocking stdio and never have to wait for a client to request their logs.
use super::{exec, pollfd, runtime, stdio, Exit, Pending, Reply};
use anyhow::{ensure, Context, Result};
use std::{
    cell::RefCell,
    collections::VecDeque,
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::Path,
    rc::{Rc, Weak},
};

const MAX_BYTES: usize = 256 * 1024;
// Alternating one-byte writes must also have a bounded metadata cost.
const MAX_SPANS: usize = 1024;

// The history snapshot and each subsequent batch are separately bounded.
// A slow socket may hold one batch in Client::output and one in this queue.
// No producer ever waits for a subscriber. None signals an overrun.
type Batch = RefCell<Option<Vec<u8>>>;

struct Subscriber {
    enabled: [bool; 2],
    batch: Weak<Batch>,
    tty: bool,
}

impl Subscriber {
    fn push(&self, stream: usize, data: &[u8]) -> bool {
        let Some(batch) = self.batch.upgrade() else {
            return false; // the reader disconnected
        };
        if self.enabled[stream] {
            let mut pending = batch.borrow_mut();
            let Some(bytes) = pending.as_mut() else {
                return false;
            };
            if bytes.len() + 8 + data.len() > MAX_BYTES + 8 * MAX_SPANS {
                *pending = None;
                return false;
            }
            if self.tty {
                bytes.extend_from_slice(data);
            } else {
                frame(bytes, stream, data);
            }
        }
        true
    }
}

#[derive(Debug)]
pub(super) struct Follower {
    exit: Exit,
    batch: Rc<Batch>,
    history: Vec<u8>,
    upgrade: bool,
    tty: bool,
    writer: Option<stdio::Writer>,
    truncated: bool,
}

impl Follower {
    pub(super) fn wants_input(&self) -> bool {
        self.writer.as_ref().is_some_and(stdio::Writer::wants_input)
    }

    pub(super) fn watch_input(&self, fds: &mut Vec<libc::pollfd>) {
        if let Some(writer) = &self.writer {
            writer.watch(fds);
        }
    }

    pub(super) fn forward_input(
        &mut self,
        socket: &mut std::os::unix::net::UnixStream,
        pending: &mut Vec<u8>,
        events: i16,
    ) -> io::Result<bool> {
        if let Some(writer) = &mut self.writer {
            match writer.forward(socket, pending, events)? {
                stdio::Progress::Active => {}
                stdio::Progress::EndInput => self.writer = None,
                stdio::Progress::Detach => return Ok(false),
            }
        }
        Ok(true)
    }

    pub(super) fn ready(&self) -> bool {
        self.exit.get().is_some() || self.batch.borrow().as_ref().is_none_or(|b| !b.is_empty())
    }

    pub(super) fn start(&mut self, output: &mut Vec<u8>) -> io::Result<()> {
        let kind = if self.tty { "raw" } else { "multiplexed" };
        if self.upgrade {
            return write!(output, "HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: tcp\r\nContent-Type: application/vnd.docker.{kind}-stream\r\n\r\n");
        }
        write!(output, "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.docker.{kind}-stream\r\nX-Bolt-Logs-Truncated: {}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n", self.truncated)?;
        chunk(output, &std::mem::take(&mut self.history))
    }

    // The container sets exit only after draining both pipes. A follower
    // retains the batch and exit even when another client removes the job.
    pub(super) fn advance(&self, output: &mut Vec<u8>) -> io::Result<bool> {
        let mut pending = self.batch.borrow_mut();
        if self.upgrade {
            // Upgraded attach streams carry Docker frames directly. The
            // reserved system-error stream (3) reports an overrun.
            let Some(bytes) = pending.as_mut() else {
                if self.tty {
                    output.extend_from_slice(b"\r\nbolt: terminal reader fell behind\r\n");
                } else {
                    frame(output, 2, b"bolt: attached log reader fell behind");
                }
                return Ok(false);
            };
            output.append(bytes);
            return Ok(self.exit.get().is_none());
        }
        let bytes = pending.as_mut().ok_or_else(|| {
            // Abort without the terminal HTTP chunk so clients can detect
            // missing bytes rather than silently accepting incomplete logs.
            io::Error::other("log follower fell behind")
        })?;
        chunk(output, bytes)?;
        bytes.clear();
        if self.exit.get().is_some() {
            output.extend_from_slice(b"0\r\n\r\n");
            return Ok(false);
        }
        Ok(true)
    }
}

fn chunk(output: &mut Vec<u8>, data: &[u8]) -> io::Result<()> {
    if !data.is_empty() {
        write!(output, "{:x}\r\n", data.len())?;
        output.extend_from_slice(data);
        output.extend_from_slice(b"\r\n");
    }
    Ok(())
}

fn frame(output: &mut Vec<u8>, stream: usize, data: &[u8]) {
    output.extend_from_slice(&[stream as u8 + 1, 0, 0, 0]);
    output.extend_from_slice(&(data.len() as u32).to_be_bytes());
    output.extend_from_slice(data);
}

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
    terminal: Option<[u16; 2]>,
    input: Option<stdio::Input>,
    subscribers: Vec<Subscriber>,
    // Each span describes a contiguous run of stdout (0) or stderr (1).
    spans: VecDeque<(usize, usize)>,
    bytes: VecDeque<u8>,
    pub(crate) truncated: bool,
}

impl Logs {
    pub(super) fn new(config: stdio::Config) -> Self {
        Self {
            terminal: config.terminal,
            input: config.open.then(|| stdio::Input::new(config)),
            ..Self::default()
        }
    }

    pub(super) fn resize(&mut self, size: [u16; 2]) -> Result<()> {
        let reader = self.readers[0].as_ref().context("terminal is closed")?;
        crate::exec::resize_terminal(&reader.file, size)?;
        self.terminal = Some(size);
        Ok(())
    }

    pub(crate) fn raw(&self) -> impl Iterator<Item = u8> + '_ {
        self.bytes.iter().copied()
    }

    pub(crate) fn spawn_gated(
        &mut self,
        image: &Path,
        job: &runtime::Job,
        gate: Option<crate::pool::Gate>,
    ) -> Result<runtime::Child> {
        self.spawn_with(|capture| runtime::spawn_captured(image, job, capture, gate))
    }

    pub(super) fn spawn_with(
        &mut self,
        launch: impl FnOnce(runtime::Capture) -> Result<runtime::Child>,
    ) -> Result<runtime::Child> {
        let reader = |file| {
            Some(Reader {
                file,
                slot: usize::MAX,
            })
        };
        let (capture, writer, readers) = if let Some(size) = self.terminal {
            let (master, [stdin, stdout, stderr]) = exec::terminal(size)?;
            let writer = self
                .input
                .as_ref()
                .map(|_| master.try_clone())
                .transpose()?;
            (
                runtime::Capture {
                    stdin: Some(stdin),
                    stdout,
                    stderr,
                    tty: true,
                },
                writer,
                [reader(master), None],
            )
        } else {
            let (out, stdout) = output_pipe()?;
            let (err, stderr) = output_pipe()?;
            let (writer, stdin) = if self.input.is_some() {
                let (writer, stdin) = input_pipe()?;
                (Some(writer), Some(stdin))
            } else {
                (None, None)
            };
            (
                runtime::Capture {
                    stdin,
                    stdout,
                    stderr,
                    tty: false,
                },
                writer,
                [reader(out), reader(err)],
            )
        };
        let child = launch(capture)?;
        self.readers = readers;
        if let (Some(input), Some(writer)) = (&self.input, writer) {
            input.start(writer);
        }
        Ok(child)
    }

    pub(crate) fn watch(&mut self, fds: &mut Vec<libc::pollfd>) {
        for reader in self.readers.iter_mut().flatten() {
            reader.slot = fds.len();
            fds.push(pollfd(reader.file.as_raw_fd(), libc::POLLIN));
        }
    }

    pub(crate) fn drain(&mut self, events: Option<&[libc::pollfd]>) {
        if events.is_none() {
            if let Some(input) = &self.input {
                input.finish();
            }
        }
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
                    // A PTY master reports EIO when the last slave closes.
                    Err(e) if self.terminal.is_some() && e.raw_os_error() == Some(libc::EIO) => {
                        keep = false;
                        break;
                    }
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
        self.subscribers.retain(|s| s.push(stream, data));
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

    pub(super) fn attach(&mut self, query: &str, exit: &Exit) -> Result<Reply> {
        let mut args = super::query_args(query)?;
        let enabled = [
            super::boolean(args.remove("stdout"))?,
            super::boolean(args.remove("stderr"))?,
        ];
        let stdin = super::boolean(args.remove("stdin"))?;
        ensure!(
            stdin || enabled.contains(&true),
            "select at least one stream"
        );
        ensure!(
            super::boolean(args.remove("stream"))?,
            "attach requires stream=1"
        );
        ensure!(args.is_empty(), "unsupported attach option");
        let writer = if stdin {
            Some(
                self.input
                    .as_ref()
                    .context("stdin was not enabled at create")?
                    .reserve()?,
            )
        } else {
            None
        };
        Ok(self.subscribe(exit, enabled, Vec::new(), true, writer))
    }

    pub(super) fn reply(&mut self, query: &str, running: Option<&Exit>) -> Result<Reply> {
        let mut args = super::query_args(query)?;
        let enabled = [
            super::boolean(args.remove("stdout"))?,
            super::boolean(args.remove("stderr"))?,
        ];
        ensure!(enabled.contains(&true), "select stdout or stderr");
        let follow = super::boolean(args.remove("follow"))?;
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
                if self.terminal.is_some() {
                    body.extend_from_slice(&data[start..offset]);
                } else {
                    frame(&mut body, stream, &data[start..offset]);
                }
            }
        }
        if let Some(exit) = running.filter(|_| follow) {
            // Snapshot and registration run in one turn of the same event
            // loop. Even a partial final line crosses this boundary once.
            return Ok(self.subscribe(exit, enabled, body, false, None));
        }
        Ok(Reply::Logs(body, self.truncated, self.terminal.is_some()))
    }

    fn subscribe(
        &mut self,
        exit: &Exit,
        enabled: [bool; 2],
        history: Vec<u8>,
        upgrade: bool,
        writer: Option<stdio::Writer>,
    ) -> Reply {
        let batch = Rc::new(RefCell::new(Some(Vec::new())));
        self.subscribers.retain(|s| s.batch.strong_count() > 0);
        self.subscribers.push(Subscriber {
            enabled,
            batch: Rc::downgrade(&batch),
            tty: self.terminal.is_some(),
        });
        Reply::Wait(Pending::Logs(Follower {
            exit: exit.clone(),
            batch,
            history,
            upgrade,
            writer,
            tty: self.terminal.is_some(),
            truncated: self.truncated,
        }))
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
        let Reply::Logs(data, false, false) = logs.reply("stdout=1&tail=2", None)? else {
            panic!("expected a complete log response")
        };
        assert_eq!(
            data,
            b"\x01\0\0\0\0\0\0\x02pa\x01\0\0\0\0\0\0\x07rtial\n\xff"
        );
        assert!(
            matches!(logs.reply("stderr=true&tail=1", None)?, Reply::Logs(b, false, false) if b == b"\x02\0\0\0\0\0\0\x04err\n")
        );
        assert!(
            matches!(logs.reply("stderr=true&tail=0", None)?, Reply::Logs(b, false, false) if b.is_empty())
        );
        for bad in [
            "",
            "stdout=0",
            "stdout=1&follow=bad",
            "stdout=1&tail=-1",
            "stdout=1&stdout=0",
            "stderr=yes",
        ] {
            assert!(logs.reply(bad, None).is_err(), "{bad}");
        }
        Ok(())
    }

    #[test]
    fn followers_bound_queues_and_release_disconnected_readers() -> Result<()> {
        let mut logs = Logs::default();
        let exit = Exit::default();
        let subscribe = |logs: &mut Logs, query| {
            let Reply::Wait(Pending::Logs(stream)) = logs.reply(query, Some(&exit)).unwrap() else {
                panic!("expected live stream")
            };
            stream
        };
        let mut slow = subscribe(&mut logs, "stdout=1&follow=1");
        let mut fresh = subscribe(&mut logs, "stderr=true&follow=true");
        slow.start(&mut vec![])?;
        fresh.start(&mut vec![])?;
        assert!(!fresh.ready());
        for _ in 0..100 {
            drop(subscribe(&mut logs, "stdout=1&follow=1"));
            assert_eq!(logs.subscribers.len(), 3);
        }
        logs.append(0, &vec![0; MAX_BYTES]);
        logs.append(0, &vec![0; 16384]);
        assert!(slow.ready());
        assert!(slow.advance(&mut vec![]).is_err());
        assert!(!fresh.ready());
        assert_eq!(logs.subscribers.len(), 1);
        logs.append(1, b"ok");
        assert!(fresh.ready());
        exit.set(Some(0));
        drop(logs);
        let mut bytes = Vec::new();
        assert!(!fresh.advance(&mut bytes)?);
        assert_eq!(bytes, b"a\r\n\x02\0\0\0\0\0\0\x02ok\r\n0\r\n\r\n");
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
