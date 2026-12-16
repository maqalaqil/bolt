//! Deleting a large volume must not stop the event loop. Worker processes
//! delete the files, and a prune is answered once their size is known.
use super::{Http, Reply};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    io::Read,
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, Command, Stdio},
    rc::Rc,
};

/// The final answer to a request that another process completes.
pub(super) type Report = Rc<RefCell<Option<(u16, Value)>>>;

#[derive(Default)]
pub(super) struct Purges(Vec<Purge>);

struct Purge {
    child: Child,
    names: Vec<String>,
    report: Report,
}

impl Purges {
    /// Delete what a server or command that was killed left behind.
    pub(super) fn recover(&mut self, base: &Path) {
        if !crate::mounts::trash::is_empty(base) {
            if let Err(error) = self.start(base, &[], Vec::new()) {
                eprintln!("bolt: cleaning up removed volumes: {error:#}");
            }
        }
    }

    /// The files are out of the way already. If this fails, the next server
    /// start deletes them.
    pub(super) fn discard(&mut self, base: &Path, item: String) {
        if let Err(error) = self.start(base, &[item], Vec::new()) {
            eprintln!("bolt: deleting the files of a volume: {error:#}");
        }
    }

    /// Answer a prune that removed `names`, some of which left files.
    pub(super) fn report(&mut self, base: &Path, names: Vec<String>, items: &[String]) -> Reply {
        if items.is_empty() {
            let (code, body) = reply(&names, Some(0));
            return Http(code, body);
        }
        match self.start(base, items, names.clone()) {
            Ok(report) => Reply::Wait(super::Pending::Report(report)),
            Err(error) => {
                eprintln!("bolt: deleting the files of pruned volumes: {error:#}");
                let (code, body) = reply(&names, None);
                Http(code, body)
            }
        }
    }

    fn start(&mut self, base: &Path, items: &[String], names: Vec<String>) -> Result<Report> {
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
        self.0.push(Purge {
            child,
            names,
            report: report.clone(),
        });
        Ok(report)
    }

    pub(super) fn active(&self) -> bool {
        !self.0.is_empty()
    }

    pub(super) fn poll(&mut self) {
        self.0.retain_mut(|purge| {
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
    }
}

fn reply(names: &[String], size: Option<u64>) -> (u16, Value) {
    match size {
        Some(size) => (200, json!({"VolumesDeleted":names,"SpaceReclaimed":size})),
        None => (
            500,
            json!({"message":"volumes were removed, but not all of their files could be deleted"}),
        ),
    }
}
