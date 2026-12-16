//! Retain a bounded tail in the daemon, independent of API reader speed.
//! Only the daemon's pipe ends are nonblocking. Applications keep normal
//! blocking stdio and never have to wait for a client to request their logs.
use super::{exec, pollfd, runtime, stdio, Exit, Pending, Reply};
use crate::{files::logs::Selection, logfile::Writer};
use anyhow::{ensure, Context, Result};
use std::{
    cell::RefCell,
    collections::VecDeque,
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    os::unix::net::UnixStream,
    path::Path,
    rc::{Rc, Weak},
    time::{Instant, SystemTime},
};

const MAX_BYTES: usize = 256 * 1024;
// Alternating one-byte writes must also have a bounded metadata cost.
const MAX_SPANS: usize = 1024;
/// What an exited container keeps in memory if the disk has it as well.
const MAX_RESTING: usize = 16 * 1024;
const MAX_BATCH: usize = MAX_BYTES + 8 * MAX_SPANS;
const PREFIX: usize = b"2000-01-01T00:00:00.000000000Z ".len();

// Keep one observation per pipe read, not per byte or newline. These
// records describe a suffix of the raw history, independently of the
// coalesced stream spans used for plain logs.
struct Observation {
    stream: usize,
    len: usize,
    at: SystemTime,
}

#[derive(Copy, Clone)]
struct Window {
    since: Option<SystemTime>,
    until: Option<SystemTime>,
}

impl Window {
    fn parse(since: Option<&str>, until: Option<&str>) -> Result<Self> {
        let parse = |text| {
            SystemTime::UNIX_EPOCH
                .checked_add(super::events::timestamp(text)?)
                .context("log timestamp out of range")
        };
        let since = since.map(parse).transpose()?;
        let until = until.map(parse).transpose()?;
        if let (Some(start), Some(end)) = (since, until) {
            ensure!(start <= end, "since cannot be later than until");
        }
        Ok(Self { since, until })
    }

    fn active(self) -> bool {
        self.since.is_some() || self.until.is_some()
    }

    fn accepts(self, at: SystemTime) -> bool {
        self.since.is_none_or(|t| at >= t) && self.until.is_none_or(|t| at <= t)
    }
}

struct Lines {
    window: Window,
    timestamps: bool,
    // A partial stdout line and a partial stderr line may coexist. A
    // subscriber owns this state across the snapshot/live handoff.
    partial: [bool; 2],
}

#[derive(Default)]
struct Snapshot {
    data: Vec<u8>,
    truncated: bool,
    lines: Option<Lines>,
}

impl Lines {
    fn snapshot(
        &mut self,
        data: &[u8],
        reads: &VecDeque<Observation>,
        enabled: [bool; 2],
        tty: bool,
    ) -> Result<(Vec<u8>, usize)> {
        // Count prefixes backwards, once for the last byte of each stream
        // and once for every preceding newline. A partial line split across
        // multiple reads still needs just one prefix.
        let mut seen = [false; 2];
        let mut selected = Vec::new();
        let mut end = data.len();
        let mut budget = MAX_BATCH;
        for read in reads.iter().rev() {
            if end == 0 {
                break;
            }
            let start = end.saturating_sub(read.len);
            if enabled[read.stream] && self.window.accepts(read.at) {
                let mut cost = if tty { 0 } else { 8 };
                let mut left = end;
                while left > start {
                    cost += 1;
                    if self.timestamps && (!seen[read.stream] || data[left - 1] == b'\n') {
                        cost += PREFIX;
                    }
                    if cost > budget {
                        break;
                    }
                    seen[read.stream] = true;
                    left -= 1;
                }
                if left < end {
                    selected.push((read, &data[left..end]));
                }
                if left > start {
                    end = left;
                    break;
                }
                budget -= cost;
            }
            end = start;
        }
        let mut body = Vec::new();
        for (read, part) in selected.into_iter().rev() {
            ensure!(
                self.write(&mut body, tty, read, part),
                "log timestamp overflow"
            );
        }
        Ok((body, end))
    }

    fn write(&mut self, out: &mut Vec<u8>, tty: bool, read: &Observation, data: &[u8]) -> bool {
        if !self.window.accepts(read.at) {
            return true;
        }
        let header = out.len();
        if !tty {
            if header + 8 > MAX_BATCH {
                return false;
            }
            frame(out, read.stream, &[]);
        }
        let mut stamp = None;
        for line in data.split_inclusive(|&b| b == b'\n') {
            if self.timestamps && !self.partial[read.stream] {
                let text = stamp.get_or_insert_with(|| super::monitor::timestamp(Some(read.at)));
                if out.len() + text.len() + 1 > MAX_BATCH {
                    return false;
                }
                out.extend_from_slice(text.as_bytes());
                out.push(b' ');
            }
            if out.len() + line.len() > MAX_BATCH {
                return false;
            }
            out.extend_from_slice(line);
            self.partial[read.stream] = !line.ends_with(b"\n");
        }
        if !tty {
            let size = (out.len() - header - 8) as u32;
            out[header + 4..header + 8].copy_from_slice(&size.to_be_bytes());
        }
        true
    }
}

// The history snapshot and each subsequent batch are separately bounded.
// A slow socket may hold one batch in Client::output and one in this queue.
// No producer ever waits for a subscriber. None signals an overrun.
type Batch = RefCell<Option<Vec<u8>>>;

struct Subscriber {
    enabled: [bool; 2],
    batch: Weak<Batch>,
    lines: Option<Lines>,
    tty: bool,
    /// The container waits for this reader instead of losing output.
    attached: bool,
}

impl Subscriber {
    fn behind(&self) -> bool {
        self.attached
            && self.batch.upgrade().is_some_and(|batch| {
                let batch = batch.borrow();
                batch.as_ref().is_some_and(|b| b.len() >= MAX_BATCH / 2)
            })
    }

    fn push(&mut self, read: &Observation, data: &[u8]) -> bool {
        let stream = read.stream;
        let Some(batch) = self.batch.upgrade() else {
            return false; // the reader disconnected
        };
        if self.enabled[stream] {
            let mut pending = batch.borrow_mut();
            let Some(bytes) = pending.as_mut() else {
                return false;
            };
            if let Some(lines) = &mut self.lines {
                if lines.write(bytes, self.tty, read, data) {
                    return true;
                }
                *pending = None;
                return false;
            }
            if !self.attached && bytes.len() + 8 + data.len() > MAX_BATCH {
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
    until: Option<SystemTime>,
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

    pub(super) fn attached(&self) -> bool {
        self.upgrade
    }

    fn ready(&self) -> bool {
        self.exit.get().is_some() || self.batch.borrow().as_ref().is_none_or(|b| !b.is_empty())
    }

    pub(super) fn wake(&self, timeout: &mut i32) {
        if self.ready() {
            *timeout = 0;
        } else if let Some(until) = self.until {
            let left = until.duration_since(SystemTime::now()).unwrap_or_default();
            let ms = left.as_nanos().div_ceil(1_000_000);
            *timeout = (*timeout).min(ms.min(i32::MAX as u128) as i32);
        }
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
            // Upgraded attach streams carry Docker frames directly.
            if let Some(bytes) = pending.as_mut() {
                output.append(bytes);
            }
            return Ok(self.exit.get().is_none());
        }
        let bytes = pending.as_mut().ok_or_else(|| {
            // Abort without the terminal HTTP chunk so clients can detect
            // missing bytes rather than silently accepting incomplete logs.
            io::Error::other("log follower fell behind")
        })?;
        chunk(output, bytes)?;
        bytes.clear();
        if self.exit.get().is_some() || self.until.is_some_and(|t| SystemTime::now() >= t) {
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

/// Docker's clients use "all" or a negative number for all lines.
fn tail(value: Option<&str>) -> Result<Option<u64>> {
    match value {
        None | Some("all") => Ok(None),
        Some(text) => Ok(u64::try_from(text.parse::<i64>()?).ok()),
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
    observations: VecDeque<Observation>,
    bytes: VecDeque<u8>,
    pub(crate) truncated: bool,
    /// All output, including what no longer fits into memory.
    disk: Option<Writer>,
    /// An earlier server wrote output that this one never had in memory.
    older: bool,
    /// Helpers that send new output from the disk as soon as it is there.
    helpers: Vec<UnixStream>,
}

impl Logs {
    pub(super) fn store(&mut self, writer: Writer) {
        self.older = writer.stored();
        self.disk = Some(writer);
    }

    /// Select what a helper should send, if memory is not enough.
    pub(super) fn stored(
        &mut self,
        query: &str,
        running: bool,
        details: impl FnOnce() -> String,
    ) -> Result<Option<Selection>> {
        let mut args = super::query_args_with_limit(query, 8)?;
        let detailed = super::boolean(args.remove("details"))?;
        let Some(disk) = &mut self.disk else {
            return Ok(None);
        };
        let follow = super::boolean(args.remove("follow"))? && running;
        let timestamps = super::boolean(args.remove("timestamps"))?;
        let window = Window::parse(args.remove("since"), args.remove("until"))?;
        // Times are in memory for the latest reads only, and prefixes can
        // need more room than there is. A follower on disk never misses
        // output, however slowly it reads.
        let timed = (timestamps || window.active())
            && (self.observations.len() == MAX_SPANS || self.bytes.len() > MAX_BYTES / 8);
        if !(detailed || follow || timed || self.truncated || self.older) {
            return Ok(None);
        }
        let streams = [
            super::boolean(args.remove("stdout"))?,
            super::boolean(args.remove("stderr"))?,
        ];
        ensure!(streams.contains(&true), "select stdout or stderr");
        let selection = Selection {
            base: disk.base().to_owned(),
            streams,
            follow,
            timestamps,
            details: detailed.then(details),
            since: window.since,
            until: window.until,
            tail: tail(args.remove("tail"))?,
            raw: self.terminal.is_some(),
            truncated: false,
        };
        ensure!(args.is_empty(), "unsupported logs query");
        disk.flush();
        if follow {
            disk.create()?;
        }
        let truncated = disk.lost();
        Ok(Some(Selection {
            truncated,
            ..selection
        }))
    }

    /// Whether output is missing from everything that is kept.
    pub(super) fn lost(&self) -> bool {
        self.disk.as_ref().map_or(self.truncated, Writer::lost)
    }

    pub(super) fn follow(&mut self, helper: UnixStream) {
        self.helpers.push(helper);
    }

    /// Write collected output, at once if a client waits for it.
    pub(super) fn save(&mut self, now: Instant, timeout: &mut i32) {
        let Some(disk) = &mut self.disk else { return };
        let Some(due) = disk.due() else { return };
        if due > now && self.helpers.is_empty() {
            let wait = (due - now).as_nanos().div_ceil(1_000_000) as i32;
            *timeout = (*timeout).min(wait);
            return;
        }
        disk.flush();
        self.helpers.retain_mut(|helper| match helper.write(b"W") {
            Ok(_) => true,
            // It has not read the last signal yet, which is enough.
            Err(e) => e.kind() == io::ErrorKind::WouldBlock,
        });
    }

    /// No more output follows from this attempt.
    pub(super) fn finish(&mut self) {
        if self.helpers.is_empty() {
            return;
        }
        if let Some(disk) = &mut self.disk {
            disk.flush();
        }
        for helper in self.helpers.drain(..) {
            let _ = helper.shutdown(std::net::Shutdown::Write);
        }
    }

    /// Release the memory of an attempt that is over, once the disk has all
    /// of its output. Short output stays, so that reading it needs no helper.
    pub(super) fn shed(&mut self) {
        let saved = self
            .disk
            .as_ref()
            .is_some_and(|d| d.due().is_none() && !d.lost());
        if saved && self.bytes.len() > MAX_RESTING {
            self.bytes = VecDeque::new();
            self.spans = VecDeque::new();
            self.observations = VecDeque::new();
            self.older = true;
        }
    }

    /// Keep everything for the next server.
    pub(super) fn close(&mut self) {
        self.finish();
        if let Some(disk) = &mut self.disk {
            disk.flush();
        }
    }

    /// The container was removed.
    pub(super) fn remove(&mut self) {
        self.finish();
        if let Some(disk) = self.disk.take().filter(Writer::stored) {
            crate::logfile::remove(disk.base());
        }
    }

    pub(super) fn new(config: stdio::Config) -> Self {
        Self {
            terminal: config.terminal,
            input: config.open.then(|| stdio::Input::new(config)),
            ..Self::default()
        }
    }

    // Followers own their last queued bytes and their attempt's exit signal.
    // A writer from a previous attempt must never reach the new process.
    // Preserve bounded history, observations and the latest terminal size.
    pub(super) fn reset_attempt(&mut self, config: stdio::Config) {
        self.readers = [None, None];
        self.subscribers.clear();
        self.finish();
        if let Some(input) = self.input.take() {
            input.finish();
        }
        self.input = config.open.then(|| stdio::Input::new(config));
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
        // As in Docker, a full pipe makes the container wait until every
        // attached client has caught up. Log readers never hold it up.
        let behind = self.subscribers.iter().any(Subscriber::behind);
        for reader in self.readers.iter_mut().flatten() {
            if behind {
                reader.slot = usize::MAX;
                continue;
            }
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
        let read = Observation {
            stream,
            len: data.len(),
            at: SystemTime::now(),
        };
        self.subscribers.retain_mut(|s| s.push(&read, data));
        if let Some(disk) = &mut self.disk {
            disk.append(stream, read.at, data);
        }
        if self.observations.len() == MAX_SPANS {
            self.observations.pop_front();
        }
        self.observations.push_back(read);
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
        Ok(self.subscribe(exit, enabled, None, writer))
    }

    pub(super) fn reply(&mut self, query: &str, running: Option<&Exit>) -> Result<Reply> {
        let mut args = super::query_args_with_limit(query, 8)?;
        ensure!(
            !super::boolean(args.remove("details"))?,
            "details need stored logs"
        );
        let enabled = [
            super::boolean(args.remove("stdout"))?,
            super::boolean(args.remove("stderr"))?,
        ];
        ensure!(enabled.contains(&true), "select stdout or stderr");
        let follow = super::boolean(args.remove("follow"))?;
        let timestamps = super::boolean(args.remove("timestamps"))?;
        let window = Window::parse(args.remove("since"), args.remove("until"))?;
        let mut lines = (timestamps || window.active()).then_some(Lines {
            window,
            timestamps,
            partial: [false; 2],
        });
        let tail = tail(args.remove("tail"))?.map(|n| usize::try_from(n).unwrap_or(usize::MAX));
        ensure!(args.is_empty(), "unsupported logs query");
        let data = self.bytes.make_contiguous();
        let skip = if tail == Some(0) {
            data.len()
        } else if let Some(lines) = tail {
            // Count backwards in the selected byte stream only. A terminal
            // newline ends the last line, without introducing an empty one.
            let mut end = data.len();
            let mut seen = 0;
            let mut last = true;
            let mut scan = |len, selected| {
                let range = end.saturating_sub(len)..end;
                end = range.start;
                if selected {
                    for i in range.rev() {
                        if !last && data[i] == b'\n' {
                            seen += 1;
                        }
                        if seen == lines {
                            return Some(i + 1);
                        }
                        last = false;
                    }
                }
                None
            };
            if window.active() {
                // Count eligible lines before applying the tail. Missing
                // read times cannot be inferred from coalesced spans.
                self.observations
                    .iter()
                    .rev()
                    .find_map(|r| scan(r.len, enabled[r.stream] && window.accepts(r.at)))
            } else {
                self.spans
                    .iter()
                    .rev()
                    .find_map(|&(stream, len)| scan(len, enabled[stream]))
            }
            .unwrap_or(0)
        } else {
            0
        };
        let tty = self.terminal.is_some();
        let mut offset = 0;
        let mut spans = self.spans.iter().filter_map(|&(stream, len)| {
            let start = offset.max(skip);
            offset += len;
            (enabled[stream] && offset > start).then_some((stream, start..offset))
        });
        let (body, limited) = if let Some(lines) = &mut lines {
            let (body, omitted) =
                lines.snapshot(&data[skip..], &self.observations, enabled, tty)?;
            // Older observations may belong entirely to an unselected stream.
            let limited =
                omitted > 0 && spans.next().is_some_and(|(_, r)| r.start < skip + omitted);
            (body, limited)
        } else {
            let mut body = Vec::new();
            for (stream, range) in spans {
                if tty {
                    body.extend_from_slice(&data[range]);
                } else {
                    frame(&mut body, stream, &data[range]);
                }
            }
            (body, false)
        };
        let truncated = limited || self.truncated;
        if let Some(exit) = running.filter(|_| follow) {
            // Snapshot and registration run in one turn of the same event
            // loop. Even a partial final line crosses this boundary once.
            let snapshot = Snapshot {
                data: body,
                truncated,
                lines,
            };
            return Ok(self.subscribe(exit, enabled, Some(snapshot), None));
        }
        Ok(Reply::Logs(body, truncated, tty))
    }

    fn subscribe(
        &mut self,
        exit: &Exit,
        enabled: [bool; 2],
        snapshot: Option<Snapshot>,
        writer: Option<stdio::Writer>,
    ) -> Reply {
        let upgrade = snapshot.is_none();
        let Snapshot {
            data: history,
            truncated,
            lines,
        } = snapshot.unwrap_or_default();
        let batch = Rc::new(RefCell::new(Some(Vec::new())));
        let until = lines.as_ref().and_then(|v| v.window.until);
        self.subscribers.retain(|s| s.batch.strong_count() > 0);
        self.subscribers.push(Subscriber {
            enabled,
            batch: Rc::downgrade(&batch),
            lines,
            tty: self.terminal.is_some(),
            attached: upgrade,
        });
        Reply::Wait(Pending::Logs(Follower {
            exit: exit.clone(),
            until,
            batch,
            history,
            upgrade,
            writer,
            tty: self.terminal.is_some(),
            truncated,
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
        // Docker's clients send -1 for all lines.
        assert!(
            matches!(logs.reply("stderr=true&tail=-1", None)?, Reply::Logs(b, false, false) if b == b"\x02\0\0\0\0\0\0\x04err\n")
        );
        for bad in [
            "",
            "stdout=0",
            "stdout=1&follow=bad",
            "stdout=1&tail=x",
            "stdout=1&stdout=0",
            "stderr=yes",
        ] {
            assert!(logs.reply(bad, None).is_err(), "{bad}");
        }
        Ok(())
    }

    #[test]
    fn time_windows_filter_reads_before_tail_and_keep_nanosecond_edges() -> Result<()> {
        let mut logs = Logs::default();
        for (stream, ns, text) in [
            (0, 1, "old\n"),
            (1, 2, "err\n"),
            (0, 3, "middle\nfinal\n"),
            (0, 4, "new\n"),
        ] {
            logs.append(stream, text.as_bytes());
            logs.observations.back_mut().unwrap().at =
                SystemTime::UNIX_EPOCH + std::time::Duration::new(1, ns);
        }
        let query = "stdout=1&stderr=1&since=1%2E000000002&until=1.000000003";
        assert!(matches!(logs.reply(query, None)?,
            Reply::Logs(b, false, false) if b == b"\x02\0\0\0\0\0\0\x04err\n\x01\0\0\0\0\0\0\x0dmiddle\nfinal\n"));
        assert!(
            matches!(logs.reply(&format!("{query}&tail=1&timestamps=1"), None)?,
            Reply::Logs(b, false, false) if &b[8..] == b"1970-01-01T00:00:01.000000003Z final\n")
        );
        assert!(
            matches!(logs.reply("stderr=1&since=1.000000002&until=1.000000002", None)?,
            Reply::Logs(b, false, false) if &b[8..] == b"err\n")
        );
        assert!(matches!(logs.reply("stdout=1&until=0", None)?,
            Reply::Logs(b, false, false) if b.is_empty()));
        for bad in [
            "since=2&until=1",
            "since=1&since=0",
            "until=-1",
            "since=invalid",
            "until=9223372036.854775808",
            "until=1.1234567890",
        ] {
            assert!(
                logs.reply(&format!("stdout=1&{bad}"), None).is_err(),
                "{bad}"
            );
        }
        Ok(())
    }

    #[test]
    fn past_deadline_wakes_idle_follower_and_excludes_later_bytes() -> Result<()> {
        let mut logs = Logs::default();
        let exit = Exit::default();
        let Reply::Wait(Pending::Logs(stream)) =
            logs.reply("stdout=1&follow=1&until=1", Some(&exit))?
        else {
            panic!("expected a follower")
        };
        logs.append(0, b"too late\n");
        assert!(!stream.ready());
        let mut timeout = 500;
        stream.wake(&mut timeout);
        assert_eq!(timeout, 0);
        let mut end = vec![];
        assert!(!stream.advance(&mut end)?);
        assert_eq!(end, b"0\r\n\r\n");
        assert_eq!(exit.get(), None);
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
    fn timestamps_use_the_first_read_of_each_line_and_keep_plain_logs_intact() -> Result<()> {
        let mut logs = Logs::new(stdio::Config {
            terminal: Some([24, 80]),
            ..Default::default()
        });
        logs.append(0, b"partial");
        logs.observations.back_mut().unwrap().at = SystemTime::UNIX_EPOCH;
        logs.append(0, b" line\r\n\nnext\0\xff");
        logs.observations.back_mut().unwrap().at =
            SystemTime::UNIX_EPOCH + std::time::Duration::new(1, 23);
        let first = "1970-01-01T00:00:00.000000000Z ";
        let second = "1970-01-01T00:00:01.000000023Z ";
        let mut expected = format!("{first}partial line\r\n{second}\n{second}next").into_bytes();
        expected.extend_from_slice(b"\0\xff");
        let Reply::Logs(stamped, false, true) = logs.reply("stdout=1&timestamps=1", None)? else {
            panic!("expected raw terminal response")
        };
        assert_eq!(stamped, expected);
        assert_eq!(
            logs.raw().collect::<Vec<_>>(),
            b"partial line\r\n\nnext\0\xff"
        );
        assert!(matches!(logs.reply("stdout=1&timestamps=1&tail=0", None)?,
            Reply::Logs(b, false, true) if b.is_empty()));
        Ok(())
    }

    #[test]
    fn timestamp_limits_only_charge_selected_output_and_actual_prefixes() -> Result<()> {
        let mut logs = Logs::default();
        logs.append(1, b"older stderr\n");
        for _ in 0..MAX_SPANS {
            logs.append(0, b"x");
        }
        assert!(matches!(
            logs.reply("stdout=1&timestamps=1", None)?,
            Reply::Logs(b, false, false) if b.len() == MAX_SPANS * 9 + PREFIX
        ));
        assert!(matches!(
            logs.reply("stderr=1&timestamps=1", None)?,
            Reply::Logs(b, true, false) if b.is_empty()
        ));
        assert!(matches!(
            logs.reply("stderr=1&since=0", None)?,
            Reply::Logs(b, true, false) if b.is_empty()
        ));
        assert!(matches!(
            logs.reply("stderr=1&since=0&tail=0", None)?,
            Reply::Logs(b, false, false) if b.is_empty()
        ));

        let mut logs = Logs::default();
        for _ in 0..512 {
            logs.append(0, &[b'x'; MAX_BYTES / 512]);
        }
        assert!(matches!(
            logs.reply("stdout=1&timestamps=1", None)?,
            Reply::Logs(b, false, false) if b.len() == MAX_BYTES + 512 * 8 + PREFIX
        ));
        Ok(())
    }

    #[test]
    fn timestamp_history_and_live_overruns_are_independently_bounded() -> Result<()> {
        let mut logs = Logs::default();
        logs.append(0, &vec![b'\n'; MAX_BYTES]);
        let exit = Exit::default();
        let Reply::Wait(Pending::Logs(mut follower)) =
            logs.reply("stdout=1&timestamps=1&follow=1", Some(&exit))?
        else {
            panic!("expected a follower")
        };
        assert!(follower.truncated);
        assert!(follower.history.len() <= MAX_BATCH);
        assert!(follower.history.ends_with(b"Z \n"));
        let size = u32::from_be_bytes(follower.history[4..8].try_into()?) as usize;
        assert_eq!(size + 8, follower.history.len());
        follower.start(&mut Vec::new())?;
        assert!(matches!(
            logs.reply("stdout=1&timestamps=1&tail=2", None)?,
            Reply::Logs(b, false, false) if b.len() == 8 + 2 * (PREFIX + 1)
        ));
        assert!(matches!(
            logs.reply("stdout=1", None)?,
            Reply::Logs(b, false, false) if b.len() == 8 + MAX_BYTES
        ));
        logs.append(0, &vec![b'\n'; 16 * 1024]);
        assert!(logs.subscribers.is_empty());
        assert!(follower.advance(&mut Vec::new()).is_err());

        let mut logs = Logs::default();
        for _ in 0..=MAX_SPANS {
            logs.append(0, b"x\n");
        }
        assert_eq!(logs.observations.len(), MAX_SPANS);
        assert!(!logs.truncated);
        assert!(matches!(
            logs.reply("stdout=1&timestamps=true", None)?,
            Reply::Logs(_, true, false)
        ));
        assert!(matches!(
            logs.reply("stdout=1&timestamps=true&tail=1", None)?,
            Reply::Logs(_, false, false)
        ));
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
