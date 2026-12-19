//! Container output in the kubelet's log files. The kubelet reads, rotates
//! and serves these files itself (`kubectl logs`); each line is
//! `<RFC 3339 time> <stdout|stderr> <F|P> <text>`.
use crate::client::Client;
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
};

const STREAMS: [&str; 2] = ["stdout", "stderr"];

/// The copies that run, one thread each, by container ID.
pub(super) struct Copies {
    engine: PathBuf,
    running: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

/// Turn the engine's timestamped output into CRI log lines. A line keeps
/// its time from the engine; text without a final newline waits for more.
#[derive(Default)]
struct Lines {
    pending: [Vec<u8>; 2],
}

impl Lines {
    fn push(&mut self, stream: usize, data: &[u8], out: &mut Vec<u8>) {
        let pending = &mut self.pending[stream];
        pending.extend_from_slice(data);
        while let Some(end) = pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = pending.drain(..=end).collect();
            format(stream, &line[..line.len() - 1], b'F', out);
        }
    }

    /// Text that never got its newline, when the output ends.
    fn finish(&mut self, out: &mut Vec<u8>) {
        for (stream, pending) in self.pending.iter_mut().enumerate() {
            let rest = std::mem::take(pending);
            if !rest.is_empty() {
                format(stream, &rest, b'P', out);
            }
        }
    }
}

fn format(stream: usize, line: &[u8], tag: u8, out: &mut Vec<u8>) {
    let (time, text) = match line.iter().position(|&b| b == b' ') {
        Some(space) => (&line[..space], &line[space + 1..]),
        None => (line, &b""[..]),
    };
    out.extend_from_slice(time);
    out.push(b' ');
    out.extend_from_slice(STREAMS[stream].as_bytes());
    out.push(b' ');
    out.push(tag);
    out.push(b' ');
    out.extend_from_slice(text);
    out.push(b'\n');
}

/// The time of the last complete line in a log file, to resume after it.
fn last_time(path: &Path) -> Option<String> {
    let text = fs::read(path).ok()?;
    let start = text.len().saturating_sub(64 * 1024);
    let line = text[start..]
        .split(|&b| b == b'\n')
        .rev()
        .find(|line| !line.is_empty())?;
    let time = line.split(|&b| b == b' ').next()?;
    let nanos = super::engine::nanos(std::str::from_utf8(time).ok()?);
    (nanos > 0).then(|| format!("{}.{:09}", nanos / 1_000_000_000, nanos % 1_000_000_000 + 1))
}

fn open(path: &Path) -> Result<File> {
    if let Some(parent) = path.parent() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(parent)?;
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o640)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))
}

impl Copies {
    pub(super) fn new(engine: &Path) -> Arc<Self> {
        Arc::new(Self {
            engine: engine.to_owned(),
            running: Mutex::default(),
        })
    }

    /// Copy a container's output to `path` until it ends. A copy that runs
    /// already is kept; one that ended starts again after its last line.
    pub(super) fn follow(self: &Arc<Self>, id: &str, path: &Path) -> Result<()> {
        let reopen = {
            let mut running = self.running.lock().unwrap();
            if running.contains_key(id) {
                return Ok(());
            }
            let flag = Arc::new(AtomicBool::new(false));
            running.insert(id.to_owned(), flag.clone());
            flag
        };
        let file = match open(path) {
            Ok(file) => file,
            Err(e) => {
                self.running.lock().unwrap().remove(id);
                return Err(e);
            }
        };
        let since = last_time(path);
        let (copies, id, path) = (self.clone(), id.to_owned(), path.to_owned());
        thread::Builder::new()
            .name("cri-log".into())
            .spawn(move || {
                if let Err(e) = copies.copy(&id, &path, file, since, &reopen) {
                    eprintln!("bolt node: copying the output of {id}: {e:#}");
                }
                copies.running.lock().unwrap().remove(&id);
            })?;
        Ok(())
    }

    /// ReopenContainerLog: the kubelet rotated the file; write a new one.
    pub(super) fn reopen(&self, id: &str) -> Result<()> {
        let running = self.running.lock().unwrap();
        let flag = running
            .get(id)
            .with_context(|| format!("container {id} is not running"))?;
        flag.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn copy(
        &self,
        id: &str,
        path: &Path,
        mut file: File,
        since: Option<String>,
        reopen: &AtomicBool,
    ) -> Result<()> {
        let mut client = Client::new(&self.engine, None);
        let tty = client.json("GET", &format!("/v1.44/containers/{id}/json"), None)?["Config"]
            ["Tty"]
            .as_bool()
            .unwrap_or(false);
        let since = since.map(|s| format!("&since={s}")).unwrap_or_default();
        let target =
            format!("/v1.44/containers/{id}/logs?follow=1&stdout=1&stderr=1&timestamps=1{since}");
        let mut reply = client.send("GET", &target, None)?.success()?;
        let mut lines = Lines::default();
        let mut frames = Frames::new(tty);
        let mut buffer = vec![0; 32 * 1024];
        loop {
            let read = reply.read(&mut buffer)?;
            let mut out = Vec::new();
            if read == 0 {
                lines.finish(&mut out);
            }
            for (stream, data) in frames.push(&buffer[..read]) {
                lines.push(stream, &data, &mut out);
            }
            if reopen.swap(false, Ordering::Relaxed) {
                file = open(path)?;
            }
            file.write_all(&out)?;
            if read == 0 {
                return Ok(());
            }
        }
    }
}

/// Docker's multiplexed output: an 8-byte header per frame, unless the
/// container has a terminal, whose output is one plain stream.
struct Frames {
    tty: bool,
    pending: Vec<u8>,
}

impl Frames {
    fn new(tty: bool) -> Self {
        Self {
            tty,
            pending: Vec::new(),
        }
    }

    fn push(&mut self, data: &[u8]) -> Vec<(usize, Vec<u8>)> {
        if self.tty {
            return vec![(0, data.to_vec())];
        }
        self.pending.extend_from_slice(data);
        let mut out = Vec::new();
        while self.pending.len() >= 8 {
            let p = &self.pending;
            let size = u32::from_be_bytes([p[4], p[5], p[6], p[7]]) as usize;
            if p.len() < 8 + size {
                break;
            }
            let stream = usize::from(p[0] == 2);
            out.push((stream, p[8..8 + size].to_vec()));
            self.pending.drain(..8 + size);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_becomes_cri_log_lines() {
        let mut frames = Frames::new(false);
        let mut first = vec![1, 0, 0, 0, 0, 0, 0, 29];
        first.extend_from_slice(b"2026-12-18T10:00:00.1Z hello\n");
        let mut second = vec![2, 0, 0, 0, 0, 0, 0, 26];
        second.extend_from_slice(b"2026-12-18T10:00:01Z oops\n");
        // A frame split across reads waits for its end.
        let (head, tail) = second.split_at(5);
        let mut lines = Lines::default();
        let mut out = Vec::new();
        for (stream, part) in frames.push(&[&first[..], head].concat()) {
            lines.push(stream, &part, &mut out);
        }
        assert_eq!(out, b"2026-12-18T10:00:00.1Z stdout F hello\n");
        out.clear();
        for (stream, part) in frames.push(tail) {
            lines.push(stream, &part, &mut out);
        }
        assert_eq!(out, b"2026-12-18T10:00:01Z stderr F oops\n");

        out.clear();
        let mut tty = Frames::new(true);
        for (stream, part) in tty.push(b"2026-12-18T10:00:02Z no newline") {
            lines.push(stream, &part, &mut out);
        }
        assert!(out.is_empty());
        lines.finish(&mut out);
        assert_eq!(out, b"2026-12-18T10:00:02Z stdout P no newline\n");
    }

    #[test]
    fn copies_resume_after_the_last_line() {
        let dir = std::env::temp_dir().join(format!("bolt-cri-log-{}", std::process::id()));
        let path = dir.join("web/0.log");
        let mut file = open(&path).unwrap();
        file.write_all(b"1970-01-01T00:00:02.5Z stdout F a\n")
            .unwrap();
        assert_eq!(last_time(&path).unwrap(), "2.500000001");
        assert_eq!(last_time(&dir.join("none")), None);
        fs::remove_dir_all(&dir).unwrap();
    }
}
