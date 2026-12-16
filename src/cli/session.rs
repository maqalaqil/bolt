//! Connects the user's terminal or pipes to a container's streams over one
//! upgraded connection, on one thread.
use crate::exec::terminal::{self, dimensions, endpoint, event, transient, Raw, Signals};
use anyhow::{bail, ensure, Context, Result};
use std::{
    fs::File,
    io::{self, IsTerminal, Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
};

const BUFFER: usize = 32 * 1024;

pub(super) struct Session {
    pub(super) stream: UnixStream,
    /// Output that arrived together with the reply.
    pub(super) early: Vec<u8>,
    pub(super) tty: bool,
    pub(super) input: bool,
    pub(super) detach: Vec<u8>,
    /// Pass signals to the caller instead of ending the session.
    pub(super) proxy: bool,
}

pub(super) enum Event {
    Resize([u16; 2]),
    Signal(i32),
}

#[derive(Debug, PartialEq)]
pub(super) enum Ending {
    /// The container closed its side.
    Closed,
    Detached,
    /// A signal ended the session, not the container.
    Signal(i32),
}

/// Finds the detach keys in typed input. Keys that only start the sequence
/// are held back until the next one decides.
struct Keys {
    sequence: Vec<u8>,
    matched: usize,
}

impl Keys {
    /// Append what the container should see. True means detach.
    fn pass(&mut self, typed: &[u8], out: &mut Vec<u8>) -> bool {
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
            self.matched = usize::from(self.sequence.len() > 1 && self.sequence[0] == key);
            if self.matched == 0 {
                out.push(key);
            }
        }
        false
    }
}

/// Docker's notation: single characters or ctrl-KEY, separated by commas.
pub(super) fn detach_keys(text: &str) -> Result<Vec<u8>> {
    text.split(',')
        .map(|key| match (key.as_bytes(), key.strip_prefix("ctrl-")) {
            ([key], _) if key.is_ascii() => Ok(*key),
            (_, Some(key)) if key.len() == 1 => match key.as_bytes()[0] {
                letter @ b'a'..=b'z' => Ok(letter - b'a' + 1),
                b'@' => Ok(0),
                symbol @ b'['..=b'_' => Ok(symbol - b'@'),
                _ => bail!("unsupported detach key ctrl-{key}"),
            },
            _ => bail!("invalid detach key {key:?}. Use one character or ctrl-a to ctrl-z"),
        })
        .collect()
}

/// Splits Docker's frames into standard output and standard error.
#[derive(Default)]
struct Frames {
    header: Vec<u8>,
    left: usize,
    error: bool,
}

impl Frames {
    fn pass(&mut self, mut data: &[u8], out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
        while !data.is_empty() {
            if self.left == 0 {
                let (head, rest) = data.split_at(data.len().min(8 - self.header.len()));
                self.header.extend_from_slice(head);
                data = rest;
                if let Ok(head) = <[u8; 8]>::try_from(self.header.as_slice()) {
                    ensure!(head[0] <= 2, "unexpected data in the container's output");
                    self.error = head[0] == 2;
                    let size = u32::from_be_bytes([head[4], head[5], head[6], head[7]]);
                    self.left = size as usize;
                    self.header.clear();
                }
                continue;
            }
            let (body, rest) = data.split_at(data.len().min(self.left));
            if self.error {
                err.write_all(body)?;
                err.flush()?;
            } else {
                out.write_all(body)?;
                out.flush()?;
            }
            self.left -= body.len();
            data = rest;
        }
        Ok(())
    }
}

pub(super) fn check_terminal() -> Result<()> {
    ensure!(
        io::stdin().is_terminal(),
        "the container has a terminal, so standard input must be one too. Use --no-stdin to only watch"
    );
    Ok(terminal::check_foreground()?)
}

pub(super) fn run(session: Session, mut tell: impl FnMut(Event) -> Result<()>) -> Result<Ending> {
    let Session {
        stream,
        early,
        tty,
        input,
        detach,
        proxy,
    } = session;
    stream.set_nonblocking(true)?;
    let mut signals = Signals::block()?;
    let mut stdin: Option<File> = match input {
        true => Some(endpoint(io::stdin(), true)?),
        false => None,
    };
    let raw_mode = tty && input;
    let mut raw = raw_mode.then(Raw::enable).transpose()?;
    if tty {
        tell(Event::Resize(dimensions()))?;
    }
    let mut keys = Keys {
        sequence: detach,
        matched: 0,
    };
    let mut frames = Frames::default();
    let (mut out, mut err) = (io::stdout(), io::stderr());
    let mut show = |data: &[u8]| -> Result<()> {
        if tty {
            out.write_all(data)?;
            return Ok(out.flush()?);
        }
        frames.pass(data, &mut out, &mut err)
    };
    show(&early)?;
    let mut pending = Vec::new();
    let mut buffer = vec![0; BUFFER];
    loop {
        let read = if pending.is_empty() { libc::POLLIN } else { 0 };
        let write = if pending.is_empty() { 0 } else { libc::POLLOUT };
        let mut fds = [
            event(&signals, libc::POLLIN),
            event(&stream, libc::POLLIN | write),
            event(&stream, 0),
        ];
        if let Some(stdin) = &stdin {
            fds[2] = event(stdin, read);
        }
        // SAFETY: each descriptor and the full array remain live through poll.
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, -1) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error.into());
        }
        if fds[0].revents != 0 {
            match signals.read()? {
                libc::SIGWINCH if tty => tell(Event::Resize(dimensions()))?,
                libc::SIGWINCH | libc::SIGTTOU => {}
                libc::SIGTSTP => {
                    drop(raw.take());
                    // SAFETY: suspend this command only, with its terminal restored.
                    unsafe { libc::raise(libc::SIGSTOP) };
                    raw = raw_mode.then(Raw::enable).transpose()?;
                    if tty {
                        tell(Event::Resize(dimensions()))?;
                    }
                }
                signal if raw_mode || !proxy => return Ok(Ending::Signal(signal)),
                signal => tell(Event::Signal(signal))?,
            }
        }
        if fds[2].revents != 0 {
            let file = stdin.as_mut().context("standard input")?;
            match file.read(&mut buffer) {
                Ok(0) => stdin = None,
                Ok(n) if tty => {
                    if keys.pass(&buffer[..n], &mut pending) {
                        return Ok(Ending::Detached);
                    }
                }
                Ok(n) => pending.extend_from_slice(&buffer[..n]),
                Err(e) if transient(&e) => {}
                Err(e) => return Err(e).context("reading standard input"),
            }
            if stdin.is_none() && pending.is_empty() {
                let _ = stream.shutdown(Shutdown::Write);
            }
        }
        if fds[1].revents & libc::POLLOUT != 0 {
            match (&stream).write(&pending) {
                Ok(n) => drop(pending.drain(..n)),
                Err(e) if transient(&e) => {}
                // The program no longer reads. Its output still counts.
                Err(_) => {
                    pending.clear();
                    stdin = None;
                }
            }
            if stdin.is_none() && pending.is_empty() {
                let _ = stream.shutdown(Shutdown::Write);
            }
        }
        if fds[1].revents & !libc::POLLOUT != 0 {
            match (&stream).read(&mut buffer) {
                Ok(0) => return Ok(Ending::Closed),
                Ok(n) => show(&buffer[..n])?,
                Err(e) if transient(&e) => {}
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => return Ok(Ending::Closed),
                Err(e) => return Err(e).context("reading the container's output"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detach_keys_are_found_across_reads_and_never_lost() {
        let sequence = detach_keys("ctrl-p,ctrl-q").unwrap();
        assert_eq!(sequence, [16, 17]);
        let mut keys = Keys {
            sequence,
            matched: 0,
        };
        let mut out = Vec::new();
        assert!(!keys.pass(b"a\x10", &mut out));
        assert_eq!(out, b"a");
        assert!(!keys.pass(b"b\x10\x10", &mut out));
        assert_eq!(out, b"a\x10b\x10");
        assert!(keys.pass(b"\x11later", &mut out));
        assert_eq!(out, b"a\x10b\x10");
        assert_eq!(detach_keys("a,ctrl-[,ctrl-@").unwrap(), [b'a', 27, 0]);
        for bad in ["", "ctrl-", "ctrl-1", "ab", "ctrl-p,"] {
            assert!(detach_keys(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn frames_survive_any_split() {
        let data = b"\x01\0\0\0\0\0\0\x03out\x02\0\0\0\0\0\0\x03err\x01\0\0\0\0\0\0\0\x01\0\0\0\0\0\0\x01!";
        for size in 1..data.len() {
            let mut frames = Frames::default();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            for part in data.chunks(size) {
                frames.pass(part, &mut out, &mut err).unwrap();
            }
            assert_eq!(
                (out.as_slice(), err.as_slice()),
                (&b"out!"[..], &b"err"[..])
            );
        }
        let mut frames = Frames::default();
        let result = frames.pass(b"plain text", &mut io::sink(), &mut io::sink());
        assert!(result.is_err());
    }
}
