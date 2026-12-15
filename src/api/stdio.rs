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
            ensure!(size.is_none_or(|s| s == [0, 0]), "ConsoleSize requires Tty");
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
    pub(super) fn reserve(&self) -> Result<Writer> {
        let mut state = self.0.borrow_mut();
        ensure!(
            !state.closed && !state.occupied,
            "stdin closed or already attached"
        );
        state.occupied = true;
        Ok(Writer {
            state: self.0.clone(),
            accepted: false,
            escaped: false,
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
    escaped: bool,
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

    // Docker's default terminal detach sequence is Ctrl-P Ctrl-Q. Preserve
    // every other byte, including a literal Ctrl-P split across two reads.
    fn filter_terminal(&mut self, pending: &mut Vec<u8>, bytes: &[u8]) {
        for &byte in bytes {
            if self.escaped {
                self.escaped = false;
                if byte == 0x11 {
                    self.detach = true;
                    return;
                }
                pending.push(0x10);
            }
            if byte == 0x10 {
                self.escaped = true;
            } else {
                pending.push(byte);
            }
        }
    }

    pub(super) fn forward(
        &mut self,
        socket: &mut UnixStream,
        pending: &mut Vec<u8>,
        events: i16,
    ) -> io::Result<Progress> {
        let terminal = self.state.borrow().terminal;
        if !self.accepted {
            self.accepted = true;
            // The final HTTP read can contain raw bytes after the upgrade.
            if terminal && !pending.is_empty() {
                let buffered = std::mem::take(pending);
                self.filter_terminal(pending, &buffered);
            }
        }
        if !self.wants_input() {
            return Ok(Progress::Active);
        }
        if pending.is_empty() && events & libc::POLLIN != 0 && !self.detach {
            let mut buf = [0; 16384];
            match socket.read(&mut buf) {
                // EOF disambiguates a final Ctrl-P. Deliver it even if the
                // PTY is temporarily full, then consume EOF on the next read.
                Ok(0) if self.escaped => {
                    self.escaped = false;
                    pending.push(0x10);
                }
                Ok(0) => return Ok(Progress::EndInput),
                Ok(n) if terminal => self.filter_terminal(pending, &buf[..n]),
                Ok(n) => pending.extend_from_slice(&buf[..n]),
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
        let mut writer = input.reserve()?;
        let mut bytes = vec![];
        writer.filter_terminal(&mut bytes, b"test\x10");
        writer.filter_terminal(&mut bytes, b"ok\x10");
        writer.filter_terminal(&mut bytes, b"\x11ignored");
        assert_eq!(bytes, b"test\x10ok");
        assert!(writer.detach);
        Ok(())
    }
}
