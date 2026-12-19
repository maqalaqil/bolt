//! Send a container's stored output, and what follows as it is written.
use super::http::Chunks;
use crate::logfile;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{fs::MetadataExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Selection {
    pub(crate) base: PathBuf,
    pub(crate) streams: [bool; 2],
    pub(crate) follow: bool,
    pub(crate) timestamps: bool,
    /// Printed before every line, if the client asked for details.
    pub(crate) details: Option<String>,
    pub(crate) since: Option<SystemTime>,
    pub(crate) until: Option<SystemTime>,
    pub(crate) tail: Option<u64>,
    /// Docker marks each part with its stream, except for a terminal.
    pub(crate) raw: bool,
    /// Older output was deleted.
    pub(crate) truncated: bool,
}

impl Selection {
    fn accepts(&self, record: &logfile::Record) -> bool {
        self.streams[record.stream]
            && self.since.is_none_or(|at| record.at >= at)
            && self.until.is_none_or(|at| record.at <= at)
    }
}

/// A place between two bytes of the output.
#[derive(Debug, Default, PartialEq)]
struct Start {
    file: usize,
    offset: u64,
    skip: usize,
}

/// Find where the last lines begin. A final newline ends the last line and
/// does not start an empty one.
fn tail(files: &[File], select: &Selection, lines: u64) -> Result<Start> {
    let mut seen = 0;
    let mut last = true;
    for (index, file) in files.iter().enumerate().rev() {
        let mut end = file.metadata()?.len();
        if lines == 0 {
            return Ok(Start {
                file: index,
                offset: end,
                skip: 0,
            });
        }
        while let Some((record, start)) = logfile::previous(file, end)? {
            end = start;
            if !select.accepts(&record) {
                continue;
            }
            for (i, byte) in record.data.iter().enumerate().rev() {
                if *byte == b'\n' && !last {
                    seen += 1;
                    if seen == lines {
                        return Ok(Start {
                            file: index,
                            offset: start,
                            skip: i + 1,
                        });
                    }
                }
                last = false;
            }
        }
    }
    Ok(Start::default())
}

struct Printer<'a> {
    select: &'a Selection,
    /// Output of both streams can stop in the middle of a line.
    partial: [bool; 2],
    buffer: Vec<u8>,
}

impl Printer<'_> {
    fn print(&mut self, record: &logfile::Record, skip: usize, out: &mut impl Write) -> Result<()> {
        let data = &record.data[skip.min(record.data.len())..];
        if data.is_empty() || !self.select.accepts(record) {
            return Ok(());
        }
        let plain = !self.select.timestamps && self.select.details.is_none();
        self.buffer.clear();
        if !plain {
            for line in data.split_inclusive(|b| *b == b'\n') {
                if !self.partial[record.stream] {
                    if self.select.timestamps {
                        let text = crate::api::timestamp(Some(record.at));
                        write!(self.buffer, "{text} ")?;
                    }
                    if let Some(details) = &self.select.details {
                        write!(self.buffer, "{details} ")?;
                    }
                }
                self.buffer.extend_from_slice(line);
                self.partial[record.stream] = !line.ends_with(b"\n");
            }
        }
        let body = if plain { data } else { &self.buffer };
        if !self.select.raw {
            out.write_all(&[record.stream as u8 + 1, 0, 0, 0])?;
            out.write_all(&(body.len() as u32).to_be_bytes())?;
        }
        Ok(out.write_all(body)?)
    }
}

/// The server sends a byte after each write, and closes its end once the
/// container has exited and all of its output is in the file.
pub(super) fn send(
    select: &Selection,
    mut files: Vec<File>,
    (client, server): (&UnixStream, &UnixStream),
    out: &mut Chunks,
) -> Result<()> {
    let start = match select.tail {
        Some(lines) => tail(&files, select, lines)?,
        None => Start::default(),
    };
    let mut printer = Printer {
        select,
        partial: [false; 2],
        buffer: Vec::new(),
    };
    let Start {
        mut file,
        mut offset,
        mut skip,
    } = start;
    let mut finished = !select.follow;
    loop {
        while let Some(current) = files.get(file) {
            while let Some((record, after)) = logfile::next(current, offset)? {
                printer.print(&record, std::mem::take(&mut skip), out)?;
                offset = after;
            }
            if file + 1 == files.len() {
                break;
            }
            (file, offset, skip) = (file + 1, 0, 0);
        }
        if finished {
            return Ok(());
        }
        out.flush()?;
        match wait(client, server, select.until)? {
            Wait::More => {}
            Wait::End => finished = true,
            Wait::Gone => return Ok(()),
        }
        // Continue with the files that replaced the current one, if any.
        let newer = match files.get(file) {
            Some(current) => newer(&select.base, current)?,
            None => logfile::open_all(&select.base)?,
        };
        if !newer.is_empty() && files.is_empty() {
            (files, file, offset) = (newer, 0, 0);
        } else {
            files.extend(newer);
        }
    }
}

fn newer(base: &Path, current: &File) -> Result<Vec<File>> {
    let id = |file: &File| file.metadata().map(|m| (m.dev(), m.ino()));
    let own = id(current)?;
    if std::fs::metadata(base).is_ok_and(|m| (m.dev(), m.ino()) == own) {
        return Ok(Vec::new());
    }
    let mut files = logfile::open_all(base)?;
    let position = files.iter().position(|f| id(f).ok() == Some(own));
    // Without it, the log was rotated so often that some output is gone.
    Ok(files.split_off(position.map_or(0, |index| index + 1)))
}

enum Wait {
    /// The container can still write.
    More,
    /// Whatever is in the files now is everything.
    End,
    /// Nobody reads the output any more.
    Gone,
}

fn wait(client: &UnixStream, mut server: &UnixStream, until: Option<SystemTime>) -> Result<Wait> {
    let timeout = match until {
        Some(until) => match until.duration_since(SystemTime::now()) {
            Ok(left) if !left.is_zero() => {
                i32::try_from(left.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX)
            }
            _ => return Ok(Wait::End),
        },
        None => -1,
    };
    let event = |stream: &UnixStream, events| libc::pollfd {
        fd: stream.as_raw_fd(),
        events,
        revents: 0,
    };
    // Hanging up is always reported. A client may close only its own half.
    let mut fds = [event(server, libc::POLLIN), event(client, 0)];
    // SAFETY: both descriptors and the array stay live through the call.
    if unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) } < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error.into());
        }
        return Ok(Wait::More);
    }
    if fds[1].revents != 0 {
        return Ok(Wait::Gone);
    }
    if fds[0].revents == 0 {
        return Ok(Wait::More);
    }
    match server.read(&mut [0; 64]) {
        Ok(count) if count > 0 => Ok(Wait::More),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(Wait::More),
        // The server closed its end, or was killed and its containers, too.
        _ => Ok(Wait::End),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    #[test]
    fn the_last_lines_are_counted_across_files_and_streams() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("bolt-tail-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let base = dir.join("log");
        let limits = logfile::Limits { size: 1, files: 9 };
        let mut writer = logfile::Writer::new(base.clone(), limits);
        for (stream, text) in [(0, "a\nb"), (1, "err\n"), (0, "c\nd\n"), (0, "e")] {
            writer.append(stream, UNIX_EPOCH, text.as_bytes());
            writer.flush();
        }
        let files = logfile::open_all(&base)?;
        assert_eq!(files.len(), 4);
        let mut select = Selection {
            base,
            streams: [true, false],
            follow: false,
            timestamps: false,
            details: None,
            since: None,
            until: None,
            tail: None,
            raw: true,
            truncated: false,
        };
        let text = |select: &Selection, lines| -> Result<String> {
            let mut start = tail(&files, select, lines)?;
            let mut out = Vec::new();
            let mut printer = Printer {
                select,
                partial: [false; 2],
                buffer: Vec::new(),
            };
            while let Some(file) = files.get(start.file) {
                while let Some((record, after)) = logfile::next(file, start.offset)? {
                    printer.print(&record, std::mem::take(&mut start.skip), &mut out)?;
                    start.offset = after;
                }
                start = Start {
                    file: start.file + 1,
                    ..Start::default()
                };
            }
            Ok(String::from_utf8(out)?)
        };
        for (lines, expected) in [
            (0, ""),
            (1, "e"),
            (2, "d\ne"),
            (3, "bc\nd\ne"),
            (9, "a\nbc\nd\ne"),
        ] {
            assert_eq!(text(&select, lines)?, expected, "{lines}");
        }
        select.details = Some("k=v".into());
        assert_eq!(text(&select, 3)?, "k=v bc\nk=v d\nk=v e");
        select.streams = [true, true];
        select.details = None;
        assert_eq!(text(&select, 3)?, "c\nd\ne");
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
