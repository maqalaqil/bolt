//! Container output: the engine's frames, prefixed lines and tables.
use super::{
    engine::{encode, Engine},
    state::{self, Container},
};
use anyhow::{anyhow, bail, Result};
use std::{
    io::{self, IsTerminal, Read, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
};

const MAX_FRAME: usize = 16 << 20;
/// Docker's order of colors.
const COLORS: [&str; 12] = [
    "36", "33", "32", "35", "34", "36;1", "33;1", "32;1", "35;1", "34;1", "31;1", "31",
];

/// Split a container's stream into standard output and standard error. A
/// terminal has only one stream and no frames.
pub(super) fn frames(
    mut input: impl Read,
    tty: bool,
    mut sink: impl FnMut(u8, &[u8]) -> io::Result<()>,
) -> Result<()> {
    let mut data = vec![0; 32 << 10];
    if tty {
        loop {
            match input.read(&mut data)? {
                0 => return Ok(()),
                count => sink(1, &data[..count])?,
            }
        }
    }
    loop {
        let mut head = [0; 8];
        match input.read(&mut head[..1])? {
            0 => return Ok(()),
            _ => input.read_exact(&mut head[1..])?,
        }
        let size = u32::from_be_bytes([head[4], head[5], head[6], head[7]]) as usize;
        if head[0] > 3 || head[1..4] != [0; 3] || size > MAX_FRAME {
            bail!("unexpected output format from the engine");
        }
        let mut left = size;
        while left > 0 {
            let part = left.min(data.len());
            input.read_exact(&mut data[..part])?;
            sink(head[0], &data[..part])?;
            left -= part;
        }
    }
}

/// Writes whole lines, so that the output of several containers never mixes
/// within a line.
struct Lines {
    prefix: String,
    partial: [Vec<u8>; 4],
}

impl Lines {
    fn write(&mut self, stream: u8, data: &[u8]) -> io::Result<()> {
        let partial = &mut self.partial[usize::from(stream & 3)];
        let Some(end) = data.iter().rposition(|byte| *byte == b'\n') else {
            partial.extend_from_slice(data);
            // Never hold an endless line in memory.
            if partial.len() > MAX_FRAME {
                let line = std::mem::take(partial);
                return self.print(&line);
            }
            return Ok(());
        };
        partial.extend_from_slice(&data[..=end]);
        let complete = std::mem::replace(partial, data[end + 1..].to_vec());
        self.print(&complete)
    }

    fn print(&self, text: &[u8]) -> io::Result<()> {
        let mut out = Vec::with_capacity(text.len() + 64);
        for line in text.split_inclusive(|byte| *byte == b'\n') {
            out.extend_from_slice(self.prefix.as_bytes());
            out.extend_from_slice(line);
        }
        if !out.ends_with(b"\n") {
            out.push(b'\n');
        }
        let mut stdout = io::stdout().lock();
        stdout.write_all(&out)?;
        stdout.flush()
    }

    fn finish(&mut self) -> io::Result<()> {
        for partial in std::mem::take(&mut self.partial) {
            if !partial.is_empty() {
                self.print(&partial)?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Wanted {
    pub follow: bool,
    pub timestamps: bool,
    pub tail: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub plain: bool,
    pub bare: bool,
}

pub(super) fn colored(wanted: &Wanted) -> bool {
    !wanted.plain && std::env::var_os("NO_COLOR").is_none() && io::stdout().is_terminal()
}

/// Print the output of several containers at once. Each gets its own
/// connection. `stop` ends containers' streams between two restarts.
pub(super) fn show(
    base: &Path,
    project: &str,
    containers: &[Container],
    wanted: &Wanted,
    stop: &AtomicBool,
) -> Result<()> {
    let short = |name: &str| {
        let own = name.strip_prefix(project).and_then(|n| n.strip_prefix('-'));
        own.unwrap_or(name).to_owned()
    };
    let width = containers.iter().map(|c| short(&c.name).chars().count());
    let width = width.max().unwrap_or(0);
    let color = colored(wanted);
    thread::scope(|scope| {
        let threads: Vec<_> = containers
            .iter()
            .enumerate()
            .map(|(index, container)| {
                let name = format!("{:<width$}  | ", short(&container.name));
                let prefix = match (wanted.bare, color) {
                    (true, _) => String::new(),
                    (_, true) => {
                        format!("\x1b[{}m{name}\x1b[0m", COLORS[index % COLORS.len()])
                    }
                    _ => name,
                };
                scope.spawn(move || follow(base, &container.id, prefix, wanted, stop))
            })
            .collect();
        let mut result = Ok(());
        for thread in threads {
            let done = thread
                .join()
                .unwrap_or_else(|_| Err(anyhow!("a log reader failed")));
            result = result.and(done);
        }
        result
    })
}

fn follow(base: &Path, id: &str, prefix: String, wanted: &Wanted, stop: &AtomicBool) -> Result<()> {
    let mut engine = Engine::new(base);
    let mut lines = Lines {
        prefix,
        partial: Default::default(),
    };
    let mut wanted = wanted.clone();
    let info = state::inspect(&mut engine, id)?;
    let tty = info["Config"]["Tty"] == true;
    loop {
        let reply = engine.stream(&path(id, &wanted))?;
        let result = frames(reply, tty, |stream, data| lines.write(stream, data));
        lines.finish()?;
        if let Err(e) = result {
            // Output ends early when the engine or the reader goes away.
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            return Err(e);
        }
        if !wanted.follow || stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let info = match state::inspect(&mut engine, id) {
            Ok(info) => info,
            Err(e) if super::engine::status(&e) == Some(404) => return Ok(()),
            Err(e) => return Err(e),
        };
        let now = &info["State"];
        if now["Running"] != true && now["Restarting"] != true {
            return Ok(());
        }
        // The container restarted. Go on where its last run ended.
        wanted.tail = None;
        wanted.since = now["FinishedAt"]
            .as_str()
            .map(super::times::instant)
            .transpose()?;
        thread::sleep(super::up::POLL);
    }
}

fn path(id: &str, wanted: &Wanted) -> String {
    let mut path = format!("/containers/{}/logs?stdout=1&stderr=1", encode(id));
    for (flag, on) in [("follow", wanted.follow), ("timestamps", wanted.timestamps)] {
        if on {
            path.push_str(&format!("&{flag}=1"));
        }
    }
    for (name, value) in [
        ("tail", &wanted.tail),
        ("since", &wanted.since),
        ("until", &wanted.until),
    ] {
        if let Some(value) = value {
            path.push_str(&format!("&{name}={}", encode(value)));
        }
    }
    path
}

/// Columns in Docker's layout.
pub(super) fn table(head: &[&str], rows: &[Vec<String>]) {
    let mut widths: Vec<usize> = head.iter().map(|text| text.len()).collect();
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let head: Vec<String> = head.iter().map(|text| (*text).to_owned()).collect();
    for row in std::iter::once(&head).chain(rows) {
        let cells = row.iter().zip(&widths).map(|(cell, width)| {
            let space = width - cell.chars().count();
            format!("{cell}{}", " ".repeat(space + 3))
        });
        println!("{}", cells.collect::<String>().trim_end());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(input: &[u8], tty: bool) -> Result<Vec<(u8, Vec<u8>)>> {
        let mut out = Vec::new();
        frames(input, tty, |stream, data| {
            out.push((stream, data.to_vec()));
            Ok(())
        })?;
        Ok(out)
    }

    #[test]
    fn output_streams_stay_apart_and_damaged_frames_fail() {
        let input = b"\x01\0\0\0\0\0\0\x02ab\x02\0\0\0\0\0\0\x01c\x01\0\0\0\0\0\0\0";
        let parts = read(input, false).unwrap();
        assert_eq!(parts, [(1, b"ab".to_vec()), (2, b"c".to_vec())]);
        assert_eq!(read(b"raw", true).unwrap(), [(1, b"raw".to_vec())]);
        for bad in [
            &b"\x01\0\0\0\0\0\0\x05ab"[..],
            b"\x01\0\0",
            b"plain text output",
            b"\x01\0\0\0\xff\xff\xff\xff",
        ] {
            assert!(read(bad, false).is_err(), "{bad:?}");
        }
    }
}
