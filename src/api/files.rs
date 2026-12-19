//! Hand requests for a container's files to helper processes. The server
//! only selects the files and passes on the client's connection.
use super::{boolean, error, filters, query_args, Container, Reply, State};
use crate::{
    exec,
    files::{self, http::Framing, Operation, Root},
    runtime::layer::{Creation, Layer},
};
use anyhow::{ensure, Context, Result};
use std::{
    fs::File,
    io::{self, Read, Write},
    net::Shutdown,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const MAX_HELPERS: usize = 32;
/// They mostly sleep, so that a large project can be followed.
const MAX_LOG_HELPERS: usize = 96;
const REAP: i32 = 50;
/// For killed helpers when the server stops.
const LAST_WAIT: Duration = Duration::from_secs(1);
const LAST_LINES: Duration = Duration::from_millis(500);

/// The rest of a request that only a helper can answer.
pub(super) struct Body<'a> {
    pub(super) received: &'a [u8],
    pub(super) framing: Framing,
    pub(super) expect: bool,
}

impl Default for Body<'_> {
    fn default() -> Self {
        Self {
            received: &[],
            framing: Framing::Length(0),
            expect: false,
        }
    }
}

struct Helper {
    container: String,
    process: Child,
    server: UnixStream,
    /// It has mounted the writable layer, so that nobody else may.
    mounted: bool,
    /// Files that it creates for a container without any.
    creation: Option<Creation>,
    logs: bool,
}

/// Who answers a request for logs.
pub(super) enum Logs {
    Server,
    Helper,
    Refused(Reply),
}

/// The helpers, and the containers whose new files one of them created since
/// the last look.
#[derive(Default)]
pub(super) struct Helpers(Vec<Helper>, Vec<String>);

impl Helpers {
    fn count(&self, logs: bool) -> usize {
        self.0.iter().filter(|helper| helper.logs == logs).count()
    }

    /// Whether a helper still prepares the files for the next start.
    pub(super) fn busy(&mut self, container: &str) -> bool {
        self.0
            .iter_mut()
            .filter(|helper| helper.container == container)
            .any(|helper| helper.busy(&mut self.1))
    }

    /// End every request before the files disappear. A client must never take
    /// a half-deleted tree for a complete archive, and a killed helper cannot
    /// write the end of its response any more. A slow disk can delay its exit.
    /// The deletion waits for a writable mount outside this server.
    pub(super) fn cancel(&mut self, container: &str) {
        for helper in &mut self.0 {
            if helper.container == container && !helper.logs {
                // It may have just finished. The next tick collects it.
                let _ = helper.process.kill();
            }
        }
    }

    /// Read the reports of helpers whose clients already have an answer.
    pub(super) fn settle(&mut self) {
        for helper in &mut self.0 {
            helper.busy(&mut self.1);
        }
    }

    pub(super) fn tick(&mut self, timeout: &mut i32) {
        self.0.retain_mut(|helper| {
            let running = matches!(helper.process.try_wait(), Ok(None));
            // Its last report can still be unread.
            helper.busy(&mut self.1);
            running
        });
        if !self.0.is_empty() {
            *timeout = (*timeout).min(REAP);
        }
    }
}

impl Helpers {
    /// The containers whose record has to name their new files now.
    pub(super) fn created(&mut self) -> Vec<String> {
        std::mem::take(&mut self.1)
    }
}

impl Helper {
    fn busy(&mut self, created: &mut Vec<String>) -> bool {
        while self.mounted {
            let mut report = [0];
            match self.server.read(&mut report) {
                Ok(1) if report == files::CREATED => {
                    if let Some(creation) = self.creation.take() {
                        creation.confirm();
                        created.push(self.container.clone());
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                // Either its last report or the end of the process.
                _ => self.mounted = false,
            }
        }
        self.mounted
    }
}

impl Drop for Helpers {
    fn drop(&mut self) {
        // Let those that read logs send the last lines. Their clients may not
        // read them, so do not wait for long.
        let end = Instant::now() + LAST_LINES;
        while self.count(true) > 0 && Instant::now() < end {
            self.tick(&mut 0);
            std::thread::sleep(Duration::from_millis(1));
        }
        for helper in &mut self.0 {
            let _ = helper.process.kill();
        }
        // The kernel can hold one for longer. It is not worth the wait.
        let deadline = Instant::now() + LAST_WAIT;
        while !self.0.is_empty() && Instant::now() < deadline {
            self.0
                .retain_mut(|helper| matches!(helper.process.try_wait(), Ok(None)));
            thread::sleep(Duration::from_millis(1));
        }
    }
}

/// Find the requests that go to a helper, by method and path.
pub(super) fn route<'a>(method: &str, route: &'a str) -> Option<(&'a str, Operation)> {
    let (id, action) = route.strip_prefix("/containers/")?.split_once('/')?;
    let operation = match (method, action) {
        ("HEAD", "archive") => Operation::Stat,
        ("GET", "archive") => Operation::Read,
        ("PUT", "archive") => Operation::Write,
        ("GET", "changes") => Operation::Changes,
        ("GET", "export") => Operation::Export,
        ("GET", "logs") => Operation::Logs,
        _ => return None,
    };
    Some((id, operation))
}

struct Files {
    root: Root,
    sent: Option<File>,
    creation: Option<Creation>,
}

impl Container {
    /// Select the files, and choose a layer if a write needs the first one.
    fn files(&mut self, base: &Path, operation: Operation) -> Result<Files> {
        let existing = |root, sent| Files {
            root,
            sent,
            creation: None,
        };
        if let Some(layer) = &self.job.restart_layer {
            if layer.reusable() {
                let root = layer.root()?.context("missing container root")?;
                return Ok(existing(Root::Sent, Some(root)));
            }
        }
        let running =
            self.child.is_some() && self.exit.get().is_none() && self.reap(false)?.is_none();
        if running {
            ensure!(self.ready, "container could not start");
            let child = self.child.as_ref().context("container is not running")?;
            return Ok(existing(Root::Process(child.pid()), None));
        }
        if let Some(name) = self.job.restart_layer.as_ref().and_then(Layer::relative) {
            return Ok(existing(Root::Directory(name), None));
        }
        if operation != Operation::Write || self.job.read_only {
            return Ok(existing(Root::Image, None));
        }
        ensure!(
            self.job.scratch_mb.is_none(),
            "start this container before copying files into it, because they are kept in memory"
        );
        let layer = self.job.restart_layer.get_or_insert_with(Default::default);
        let creation = layer.prepare(base);
        let name = creation.relative().context("missing writable layer")?;
        self.changed();
        Ok(Files {
            root: Root::Missing(name),
            sent: None,
            creation: Some(creation),
        })
    }
}

impl State {
    /// Give a request to a helper. The caller has to drop the connection
    /// then. An answer means that no helper was started.
    pub(super) fn serve_files(
        &mut self,
        base: &Path,
        client: &UnixStream,
        (requested, operation): (&str, Operation),
        query: &str,
        body: Body,
    ) -> Result<Option<Reply>> {
        let mut args = query_args(query)?;
        let path = match (operation, args.remove("path")) {
            (Operation::Changes | Operation::Export, None) => String::new(),
            (Operation::Changes | Operation::Export, Some(_)) => {
                anyhow::bail!("unsupported path option")
            }
            (_, path) => filters::decode_query_value(path.unwrap_or_default())?,
        };
        let mut keep_kinds = false;
        let mut keep_user = true;
        if operation == Operation::Write {
            keep_kinds = boolean(args.remove("noOverwriteDirNonDir"))?;
            keep_user = !boolean(args.remove("copyUIDGID"))?;
        }
        ensure!(args.is_empty(), "unsupported query option");
        let copying = !matches!(operation, Operation::Changes | Operation::Export);
        ensure!(
            !copying || !path.is_empty(),
            "bad parameter: path cannot be empty"
        );
        let id = self.expand_id(requested, true).into_owned();
        if self.files.count(false) >= MAX_HELPERS {
            return Ok(Some(error(503, "too many concurrent file requests")));
        }
        let busy = self.files.busy(&id);
        let Some(container) = self.jobs.get_mut(&id) else {
            return Ok(Some(error(404, &format!("No such container: {requested}"))));
        };
        if let Some(pending) = container.starting()? {
            return Ok(Some(Reply::Wait(pending)));
        }
        if copying && container.options.mounts.is_some() {
            // Copies reach into shared directories, which the owner can have
            // withdrawn in the meantime.
            if let Err(denied) = self.shares.authorize(base, &mut container.job.mounts) {
                return Ok(Some(error(403, &format!("{denied:#}"))));
            }
        }
        let Files {
            root,
            sent,
            creation,
        } = container.files(base, operation)?;
        let mounted =
            operation == Operation::Write && matches!(root, Root::Directory(_) | Root::Missing(_));
        if mounted && busy {
            return Ok(Some(error(
                409,
                "another copy into this container is not finished",
            )));
        }
        let job = &container.job;
        let running = container.child.is_some() && container.exit.get().is_none();
        let image = container.image.file_name().and_then(|name| name.to_str());
        let request = files::Request {
            operation,
            store: base.to_owned(),
            image: image.context("invalid image path")?.to_owned(),
            container: id.clone(),
            root,
            layer: job.restart_layer.as_ref().and_then(Layer::relative),
            process: container
                .child
                .as_ref()
                .filter(|_| running)
                .map(|child| child.pid()),
            read_only: job.read_only,
            mounts: job.mounts.clone(),
            fresh: container.started.is_none(),
            path,
            keep_kinds,
            user: (!keep_user && !job.user.is_root()).then(|| job.user.as_str().to_owned()),
            framing: body.framing,
            expect: body.expect,
            logs: None,
        };
        let helper = start(id, client, &request, sent, Some(body.received))?;
        self.files.0.push(Helper {
            mounted,
            creation,
            ..helper
        });
        Ok(None)
    }
}

impl State {
    /// Let a helper send output that this server no longer has in memory.
    pub(super) fn serve_stored_logs(
        &mut self,
        base: &Path,
        client: &UnixStream,
        requested: &str,
        query: &str,
    ) -> Result<Logs> {
        let id = self.expand_id(requested, true).into_owned();
        let Some(container) = self.jobs.get_mut(&id) else {
            return Ok(Logs::Server);
        };
        let running = container.child.is_some() && container.exit.get().is_none();
        let details = || {
            let options = &container.options;
            options
                .log
                .details(options.labels.map(), &container.job.env)
        };
        let Some(select) = container.logs.stored(query, running, details)? else {
            return Ok(Logs::Server);
        };
        if self.files.count(true) >= MAX_LOG_HELPERS {
            return Ok(Logs::Refused(error(503, "too many log readers")));
        }
        let follow = select.follow;
        let request = files::Request {
            operation: Operation::Logs,
            store: base.to_owned(),
            image: String::new(),
            container: id.clone(),
            root: Root::Image,
            layer: None,
            process: None,
            fresh: false,
            read_only: true,
            mounts: Vec::new(),
            path: String::new(),
            keep_kinds: false,
            user: None,
            framing: Framing::Length(0),
            expect: false,
            logs: Some(select),
        };
        let helper = start(id, client, &request, None, None)?;
        if follow {
            container.logs.follow(helper.server.try_clone()?);
        }
        self.files.0.push(Helper {
            logs: true,
            ..helper
        });
        Ok(Logs::Helper)
    }
}

fn start(
    container: String,
    client: &UnixStream,
    request: &files::Request,
    root: Option<File>,
    received: Option<&[u8]>,
) -> Result<Helper> {
    let (mut server, peer) = UnixStream::pair()?;
    let process = Command::new("/proc/self/exe")
        .arg(files::COMMAND)
        .env_clear()
        .stdin(Stdio::from(OwnedFd::from(client.try_clone()?)))
        .stdout(Stdio::from(OwnedFd::from(peer)))
        .spawn()
        .context("starting the file helper")?;
    let mut helper = Helper {
        container,
        process,
        server: server.try_clone()?,
        mounted: false,
        creation: None,
        logs: false,
    };
    // A new socket has room for far more than one request header, so that
    // none of this waits for the helper.
    let root = match root {
        Some(root) => root,
        None => File::open("/dev/null")?,
    };
    let sent = exec::send_fds_raw(&server, [root.as_raw_fd()]).and_then(|()| {
        let text = serde_json::to_vec(request)?;
        let mut message = (text.len() as u32).to_le_bytes().to_vec();
        message.extend_from_slice(&text);
        message.extend_from_slice(received.unwrap_or_default());
        server.write_all(&message)?;
        if received.is_some() {
            server.shutdown(Shutdown::Write)?;
        }
        Ok(server.set_nonblocking(true)?)
    });
    if let Err(error) = sent {
        let _ = helper.process.kill();
        let _ = helper.process.wait();
        return Err(error.context("starting the file helper"));
    }
    Ok(helper)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_file_requests_leave_the_server() {
        for (method, path, expected) in [
            (
                "PUT",
                "/containers/a/archive",
                Some(("a", Operation::Write)),
            ),
            (
                "HEAD",
                "/containers/a/archive",
                Some(("a", Operation::Stat)),
            ),
            (
                "GET",
                "/containers/a/export",
                Some(("a", Operation::Export)),
            ),
            ("POST", "/containers/a/archive", None),
            ("GET", "/containers/a/archive/x", None),
            ("GET", "/containers/archive", None),
            ("GET", "/images/a/export", None),
        ] {
            assert_eq!(route(method, path), expected, "{method} {path}");
        }
    }
}
