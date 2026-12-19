//! A Docker client can attach before start, send input while draining output,
//! and half-close its socket without losing the last output from the job.
use super::{exec, pollfd, retry};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{
    cell::RefCell,
    fs::File,
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::net::UnixStream},
    rc::Rc,
};

/// Docker's default detach sequence on a terminal: Ctrl-P Ctrl-Q.
const DEFAULT_KEYS: [u8; 2] = [0x10, 0x11];

/// Finds a detach sequence in a client's input. Bytes that only begin the
/// sequence wait for the next byte, so nothing is lost or reordered.
#[derive(Debug, Default)]
pub(super) struct Keys {
    sequence: Vec<u8>,
    matched: usize,
}

impl Keys {
    /// The sequence that a client asked for, or Docker's default on a
    /// terminal. Without a terminal, input passes unchanged unless asked.
    pub(super) fn new(requested: Option<&str>, terminal: bool) -> Result<Self> {
        let sequence = match requested.filter(|text| !text.is_empty()) {
            Some(text) => crate::cli::detach_keys(text)?,
            None if terminal => DEFAULT_KEYS.to_vec(),
            None => Vec::new(),
        };
        Ok(Self {
            sequence,
            matched: 0,
        })
    }

    /// Append what the process should see. True means detach.
    pub(super) fn pass(&mut self, typed: &[u8], out: &mut Vec<u8>) -> bool {
        if self.sequence.is_empty() {
            out.extend_from_slice(typed);
            return false;
        }
        for &key in typed {
            if self.sequence.get(self.matched) == Some(&key) {
                self.matched += 1;
                if self.matched == self.sequence.len() {
                    return true;
                }
                continue;
            }
            out.extend_from_slice(&self.sequence[..self.matched]);
            // The key that broke the sequence can start it again.
            self.matched = usize::from(self.sequence[0] == key);
            if self.matched == 0 {
                out.push(key);
            }
        }
        false
    }

    /// End of input: the held-back beginning of a sequence is plain input.
    /// True if there was any.
    pub(super) fn flush(&mut self, out: &mut Vec<u8>) -> bool {
        out.extend_from_slice(&self.sequence[..std::mem::take(&mut self.matched)]);
        !out.is_empty()
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Config {
    pub(super) attach: bool,
    pub(super) open: bool,
    pub(super) once: bool,
    pub(super) terminal: Option<[u16; 2]>,
}

impl Config {
    pub(super) fn parse(body: &Value) -> Result<Self> {
        let flag = |name: &str| -> Result<bool> {
            match body.get(name) {
                None => Ok(false),
                Some(value) => value
                    .as_bool()
                    .with_context(|| format!("{name} must be a boolean")),
            }
        };
        let attach = flag("AttachStdin")?;
        let open = flag("OpenStdin")?;
        let once = flag("StdinOnce")?;
        ensure!(open || !(attach || once), "stdin requires OpenStdin");
        let size = body["HostConfig"]
            .get("ConsoleSize")
            .map(|v| serde_json::from_value::<[u16; 2]>(v.clone()))
            .transpose()
            .context("ConsoleSize requires rows and columns")?;
        let terminal = if flag("Tty")? {
            Some(exec::console_size(size)?)
        } else {
            // The CLI always reports its own window. It matters only to a Tty.
            None
        };
        Ok(Self {
            attach,
            open,
            once,
            terminal,
        })
    }
}

#[derive(Debug)]
struct State {
    sink: Option<File>,
    occupied: bool,
    closed: bool,
    once: bool,
    terminal: bool,
}

#[derive(Debug)]
pub(super) struct Input(Rc<RefCell<State>>);

impl Input {
    pub(super) fn new(config: Config) -> Self {
        Self(Rc::new(RefCell::new(State {
            sink: None,
            occupied: false,
            closed: false,
            once: config.once,
            terminal: config.terminal.is_some(),
        })))
    }

    pub(super) fn start(&self, writer: File) {
        let mut state = self.0.borrow_mut();
        if !state.closed {
            state.sink = Some(writer);
        }
    }

    pub(super) fn finish(&self) {
        let mut state = self.0.borrow_mut();
        state.closed = true;
        state.sink = None;
    }

    /// Reserve a single writer. Additional output-only attachments can coexist.
    pub(super) fn reserve(&self, keys: Option<&str>) -> Result<Writer> {
        let mut state = self.0.borrow_mut();
        ensure!(
            !state.closed && !state.occupied,
            "stdin closed or already attached"
        );
        let keys = Keys::new(keys, state.terminal)?;
        state.occupied = true;
        Ok(Writer {
            state: self.0.clone(),
            accepted: false,
            keys,
            detach: false,
        })
    }
}

#[derive(Debug)]
pub(super) struct Writer {
    state: Rc<RefCell<State>>,
    // A reservation rejected because of the pending-client limit must not
    // close an otherwise usable StdinOnce endpoint.
    accepted: bool,
    keys: Keys,
    detach: bool,
}

impl Drop for Writer {
    fn drop(&mut self) {
        let mut state = self.state.borrow_mut();
        state.occupied = false;
        if self.accepted && state.once && !state.terminal {
            state.closed = true;
            state.sink = None;
        }
    }
}

pub(super) enum Progress {
    Active,
    EndInput,
    Detach,
}

impl Writer {
    pub(super) fn wants_input(&self) -> bool {
        self.state.borrow().sink.is_some()
    }

    pub(super) fn watch(&self, fds: &mut Vec<libc::pollfd>) {
        if let Some(sink) = &self.state.borrow().sink {
            fds.push(pollfd(sink.as_raw_fd(), libc::POLLOUT));
        }
    }

    fn filter(&mut self, pending: &mut Vec<u8>, bytes: &[u8]) {
        self.detach = self.keys.pass(bytes, pending);
    }

    pub(super) fn forward(
        &mut self,
        socket: &mut UnixStream,
        pending: &mut Vec<u8>,
        events: i16,
    ) -> io::Result<Progress> {
        if !self.accepted {
            self.accepted = true;
            // The final HTTP read can contain raw bytes after the upgrade.
            if !pending.is_empty() {
                let buffered = std::mem::take(pending);
                self.filter(pending, &buffered);
            }
        }
        if !self.wants_input() {
            return Ok(Progress::Active);
        }
        if pending.is_empty() && events & libc::POLLIN != 0 && !self.detach {
            let mut buf = [0; 16384];
            match socket.read(&mut buf) {
                // EOF disambiguates the beginning of a sequence. Deliver it
                // even if the PTY is full, then consume EOF on the next read.
                Ok(0) if self.keys.flush(pending) => {}
                Ok(0) => return Ok(Progress::EndInput),
                Ok(n) => self.filter(pending, &buf[..n]),
                Err(e) if retry(&e) => return Ok(Progress::Active),
                Err(e) => return Err(e),
            }
        }
        if !pending.is_empty() {
            let mut state = self.state.borrow_mut();
            let sink = state.sink.as_mut().expect("checked above");
            match sink.write(pending) {
                Ok(0) => return Ok(Progress::EndInput),
                Ok(n) => {
                    pending.drain(..n);
                }
                Err(e) if retry(&e) => {}
                Err(e) if matches!(e.raw_os_error(), Some(libc::EPIPE | libc::EIO)) => {
                    state.closed = true;
                    state.sink = None;
                    return Ok(Progress::EndInput);
                }
                Err(e) => return Err(e),
            }
        }
        if self.detach && pending.is_empty() {
            Ok(Progress::Detach)
        } else {
            Ok(Progress::Active)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_detach_can_split_across_reads() -> Result<()> {
        let input = Input::new(Config {
            open: true,
            terminal: Some([24, 80]),
            ..Config::default()
        });
        let mut writer = input.reserve(None)?;
        let mut bytes = vec![];
        writer.filter(&mut bytes, b"test\x10");
        writer.filter(&mut bytes, b"ok\x10");
        writer.filter(&mut bytes, b"\x11ignored");
        assert_eq!(bytes, b"test\x10ok");
        assert!(writer.detach);
        Ok(())
    }

    #[test]
    fn requested_keys_replace_the_default_and_work_without_a_terminal() -> Result<()> {
        let mut keys = Keys::new(Some("ctrl-x"), true)?;
        let mut out = vec![];
        assert!(!keys.pass(b"a\x10\x11b", &mut out));
        assert!(keys.pass(b"c\x18rest", &mut out));
        assert_eq!(out, b"a\x10\x11bc");
        let mut plain = Keys::new(None, false)?;
        let mut out = vec![];
        assert!(!plain.pass(b"\x10\x11", &mut out));
        assert_eq!(out, b"\x10\x11");
        let mut piped = Keys::new(Some("a,b"), false)?;
        let mut out = vec![];
        assert!(piped.pass(b"xaab", &mut out));
        assert_eq!(out, b"xa");
        let mut held = Keys::new(Some("ctrl-p,ctrl-q"), false)?;
        let mut out = vec![];
        assert!(!held.pass(b"z\x10", &mut out));
        assert!(held.flush(&mut out));
        assert_eq!(out, b"z\x10");
        assert!(Keys::new(Some("ctrl-1"), true).is_err());
        Ok(())
    }
}
