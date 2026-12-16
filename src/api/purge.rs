//! Deleting a large volume must not stop the event loop. Worker processes
//! delete the files, and a prune is answered once their size is known.
use super::{Http, Reply};
use crate::mounts::trash;
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    ffi::OsString,
    io::Read,
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, Command, Stdio},
    rc::Rc,
    time::{Duration, Instant},
};

const LONGEST_DELAY: Duration = Duration::from_secs(300);

/// The final answer to a request that another process completes.
pub(super) type Report = Rc<RefCell<Option<(u16, Value)>>>;

#[derive(Default)]
pub(super) struct Purges {
    running: Vec<Purge>,
    queued: Vec<String>,
    retry: Option<Instant>,
    attempts: u32,
}

struct Purge {
    child: Child,
    names: Vec<String>,
    report: Report,
}

impl Purges {
    /// Delete what a server or command that was killed left behind, or what
    /// a worker could not delete.
    pub(super) fn recover(&mut self, base: &Path) {
        self.retry = None;
        let mut args = trash::pending(base);
        if args.is_empty() {
            return;
        }
        args.insert(0, trash::RETRY.into());
        if let Err(error) = self.start(base, &args, Vec::new()) {
            eprintln!("bolt: cleaning up removed volumes: {error:#}");
            self.check(base);
        }
    }

    /// Look for files that remain once no worker is left, however it ended.
    fn check(&mut self, base: &Path) {
        if !self.running.is_empty() || self.retry.is_some() {
            return;
        }
        let count = trash::pending(base).len();
        if count == 0 {
            self.attempts = 0;
            return;
        }
        let delay = Duration::from_secs(1 << self.attempts).min(LONGEST_DELAY);
        self.attempts = (self.attempts + 1).min(16);
        self.retry = Some(Instant::now() + delay);
        eprintln!("bolt: files of {count} removed volumes remain, next attempt in {delay:?}");
    }

    /// The files are out of the way already. `start_queued` deletes them.
    pub(super) fn discard(&mut self, item: String) {
        self.queued.push(item);
    }

    /// Start one worker for all volumes of this turn, after its replies were
    /// written.
    pub(super) fn start_queued(&mut self, base: &Path) {
        if self.queued.is_empty() {
            return;
        }
        let items: Vec<_> = self.queued.drain(..).map(OsString::from).collect();
        if let Err(error) = self.start(base, &items, Vec::new()) {
            eprintln!("bolt: deleting the files of removed volumes: {error:#}");
            self.check(base);
        }
    }

    /// Answer a prune that removed `names`, some of which left files.
    pub(super) fn report(&mut self, base: &Path, names: Vec<String>, items: &[String]) -> Reply {
        if items.is_empty() {
            let (code, body) = reply(&names, Some(0));
            return Http(code, body);
        }
        let items: Vec<_> = items.iter().map(OsString::from).collect();
        match self.start(base, &items, names.clone()) {
            Ok(report) => Reply::Wait(super::Pending::Report(report)),
            Err(error) => {
                eprintln!("bolt: deleting the files of pruned volumes: {error:#}");
                self.check(base);
                let (code, body) = reply(&names, None);
                Http(code, body)
            }
        }
    }

    fn start(&mut self, base: &Path, items: &[OsString], names: Vec<String>) -> Result<Report> {
        // A group of its own lets the worker finish when the server stops.
        let child = Command::new("/proc/self/exe")
            .arg("__purge-volumes")
            .args(items)
            .env("BOLT_HOME", base)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .context("starting the volume worker")?;
        let report = Report::default();
        self.running.push(Purge {
            child,
            names,
            report: report.clone(),
        });
        Ok(report)
    }

    pub(super) fn active(&self) -> bool {
        !self.running.is_empty()
    }

    pub(super) fn poll(&mut self, base: &Path) {
        let before = self.running.len();
        self.running.retain_mut(|purge| {
            let status = match purge.child.try_wait() {
                Ok(None) => return true,
                result => result.ok().flatten(),
            };
            let mut text = String::new();
            // The number is shorter than any pipe, so the worker has exited
            // without waiting for this.
            let size = status
                .filter(|status| status.success())
                .and_then(|_| purge.child.stdout.take()?.read_to_string(&mut text).ok())
                .and_then(|_| text.trim().parse().ok());
            purge.report.replace(Some(reply(&purge.names, size)));
            false
        });
        if self.running.len() < before {
            self.check(base);
        }
        if self.retry.is_some_and(|at| at <= Instant::now()) && self.running.is_empty() {
            self.recover(base);
        }
    }
}

fn reply(names: &[String], size: Option<u64>) -> (u16, Value) {
    match size {
        Some(size) => (200, json!({"VolumesDeleted":names,"SpaceReclaimed":size})),
        None => (
            500,
            json!({"message":"volumes were removed, but some of their files still take up space, Bolt tries to delete them again"}),
        ),
    }
}
