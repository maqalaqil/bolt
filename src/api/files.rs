//! Hand requests for a container's files to helper processes. The server
//! only selects the files and passes on the client's connection.
use super::{boolean, error, filters, query_args, Container, Reply, State};
use crate::{
    exec,
    files::{self, http::Framing, Mounted, Operation, Root},
    runtime::layer::Layer,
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
};

const MAX_HELPERS: usize = 32;
const REAP: i32 = 50;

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
}

#[derive(Default)]
pub(super) struct Helpers(Vec<Helper>);

impl Helpers {
    /// Whether a helper still prepares the files for the next start.
    pub(super) fn busy(&mut self, container: &str) -> bool {
        self.0
            .iter_mut()
            .filter(|helper| helper.container == container)
            .any(Helper::busy)
    }

    /// End every request before the files disappear. A client must never take
    /// a half-deleted tree for a complete archive, so a killed helper leaves
    /// its response without an end.
    pub(super) fn cancel(&mut self, container: &str) {
        for helper in &mut self.0 {
            if helper.container != container {
                continue;
            }
            // It may have just finished.
            let _ = helper.process.kill();
            // With a writable mount, its end takes as long as the disk. The
            // deletion waits for that mount instead, outside this server.
            if !helper.mounted {
                let _ = helper.process.wait();
            }
        }
    }

    pub(super) fn tick(&mut self, timeout: &mut i32) {
        self.0
            .retain_mut(|helper| matches!(helper.process.try_wait(), Ok(None)));
        if !self.0.is_empty() {
            *timeout = (*timeout).min(REAP);
        }
    }
}

impl Helper {
    fn busy(&mut self) -> bool {
        if self.mounted {
            let waiting = |e: io::Error| e.kind() == io::ErrorKind::WouldBlock;
            // Either its report or the end of the process.
            self.mounted = self.server.read(&mut [0]).is_err_and(waiting);
        }
        self.mounted
    }
}

impl Drop for Helpers {
    fn drop(&mut self) {
        for helper in &mut self.0 {
            let _ = helper.process.kill();
            let _ = helper.process.wait();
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
        _ => return None,
    };
    Some((id, operation))
}

impl Container {
    /// Select the files, and prepare a layer if none of them exist yet.
    fn files(&mut self, base: &Path, operation: Operation) -> Result<(Root, Option<File>)> {
        if let Some(layer) = &self.job.restart_layer {
            if layer.reusable() {
                let root = layer.root()?.context("missing container root")?;
                return Ok((Root::Sent, Some(root)));
            }
        }
        let running =
            self.child.is_some() && self.exit.get().is_none() && self.reap(false)?.is_none();
        if running {
            ensure!(self.ready, "container could not start");
            let child = self.child.as_ref().context("container is not running")?;
            return Ok((Root::Process(child.pid()), None));
        }
        if let Some(name) = self.job.restart_layer.as_ref().and_then(Layer::relative) {
            return Ok((Root::Directory(name), None));
        }
        if operation != Operation::Write || self.job.read_only {
            return Ok((Root::Image, None));
        }
        ensure!(
            self.job.scratch_mb.is_none(),
            "start this container before copying files into it, because they are kept in memory"
        );
        let layer = self.job.restart_layer.get_or_insert_with(Default::default);
        layer.prepare(base)?;
        let name = layer.relative().context("missing writable layer")?;
        self.changed();
        Ok((Root::Directory(name), None))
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
        if self.files.0.len() >= MAX_HELPERS {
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
        let (root, sent) = container.files(base, operation)?;
        let mounted = operation == Operation::Write && matches!(root, Root::Directory(_));
        if mounted && busy {
            return Ok(Some(error(
                409,
                "another copy into this container is not finished",
            )));
        }
        let job = &container.job;
        let running = container.child.is_some() && container.exit.get().is_none();
        let image = container.image.file_name().and_then(|name| name.to_str());
        let mounts = job.mounts.iter().map(|mount| Mounted {
            source: mount.source().to_owned(),
            target: mount.target().to_owned(),
            read_only: mount.read_only(),
            expected: mount.expected(),
        });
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
            mounts: mounts.collect(),
            path,
            keep_kinds,
            user: (!keep_user && !job.user.is_root()).then(|| job.user.as_str().to_owned()),
            framing: body.framing,
            expect: body.expect,
        };
        let helper = start(id, client, &request, sent, body.received)?;
        self.files.0.push(Helper { mounted, ..helper });
        Ok(None)
    }
}

fn start(
    container: String,
    client: &UnixStream,
    request: &files::Request,
    root: Option<File>,
    received: &[u8],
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
    };
    // A new socket has room for far more than one request header, so that
    // none of this waits for the helper.
    let root = match root {
        Some(root) => root,
        None => File::open("/dev/null")?,
    };
    let sent = exec::send_fds_raw(&server, [root.as_raw_fd()]).and_then(|()| {
        let mut message = serde_json::to_vec(request)?;
        message.push(b'\n');
        message.extend_from_slice(received);
        server.write_all(&message)?;
        server.shutdown(Shutdown::Write)?;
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
