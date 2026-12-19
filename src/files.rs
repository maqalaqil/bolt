//! Copy files in and out of containers, list their changes and export them.
//! Each request gets its own short-lived process, which takes over the
//! client's connection. The API server never waits for a disk or a client.
mod changes;
pub(crate) mod http;
pub(crate) mod logs;
mod pack;
mod tree;
mod unpack;

use crate::{
    exec, logfile,
    mounts::{self, Mount},
    runtime,
};
use anyhow::{ensure, Context, Result};
use http::{Client, Framing};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, ErrorKind, Read, Write},
    os::{fd::AsFd, unix::fs::MetadataExt, unix::net::UnixStream},
    path::{Path, PathBuf},
};
use tree::{Place, Tree};

pub(crate) const COMMAND: &str = "__files";
/// Reports to the server.
pub(crate) const CREATED: &[u8] = b"C";
pub(crate) const DONE: &[u8] = b"D";
const STAT: &str = "X-Docker-Container-Path-Stat";
const ARCHIVE: &str = "Content-Type: application/x-tar\r\n";

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub(crate) enum Operation {
    Stat,
    Read,
    Write,
    Changes,
    Export,
    Logs,
}

/// Where the container's own files are.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum Root {
    /// The server sends the mount that it keeps for the next start.
    Sent,
    /// Only a running process still has them.
    Process(libc::pid_t),
    /// On disk, and not mounted by anyone.
    Directory(String),
    /// The same, but this helper has to create it.
    Missing(String),
    /// The container never changed anything.
    Image,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Request {
    pub(crate) operation: Operation,
    pub(crate) store: PathBuf,
    pub(crate) image: String,
    pub(crate) container: String,
    pub(crate) root: Root,
    /// The writable layer on disk, in the form that OverlayFS stores it.
    pub(crate) layer: Option<String>,
    pub(crate) process: Option<libc::pid_t>,
    /// The container has never run, so its volumes can still be empty.
    pub(crate) fresh: bool,
    pub(crate) read_only: bool,
    pub(crate) mounts: Vec<Mount>,
    pub(crate) path: String,
    pub(crate) keep_kinds: bool,
    /// Give copied files to this user of the container.
    pub(crate) user: Option<String>,
    pub(crate) framing: Framing,
    /// The client waits for permission to send its body.
    pub(crate) expect: bool,
    pub(crate) logs: Option<logs::Selection>,
}

/// An answer for the client, unlike a failure of the helper itself.
#[derive(Debug)]
struct Refusal(u16, String);

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}

impl std::error::Error for Refusal {}

/// Private entry point. Standard input is the client's connection, standard
/// output the server's. The server sends the root, the request and the part
/// of the body that it already read.
pub(crate) fn run() -> Result<i32> {
    let client = Client::new(io::stdin().as_fd().try_clone_to_owned()?.into())?;
    let server = UnixStream::from(io::stdout().as_fd().try_clone_to_owned()?);
    let result = receive(&server).and_then(|(request, root, received)| {
        std::env::set_current_dir(&request.store)?;
        let mut view = View::open(&request, root)?;
        if matches!(request.root, Root::Missing(_)) {
            (&server).write_all(CREATED)?;
        }
        let result = serve(&client, &server, &request, &mut view, received);
        // The next start has to find the files unmounted and complete.
        view.close()?;
        result
    });
    // Sent before the response, so that the client can start the container.
    let _ = (&server).write_all(DONE);
    let sent = match result {
        Ok(Some(reply)) => {
            reply.map_or_else(|| client.empty(""), |body| client.reply(200, Some(body)))
        }
        Ok(None) => Ok(()),
        Err(error) => match error.downcast_ref::<Refusal>() {
            Some(Refusal(code, message)) => client.fail(*code, message),
            None => client.fail(500, &format!("{error:#}")),
        },
    };
    client.close();
    // A client that left early is no failure of this process.
    drop(sent);
    Ok(0)
}

fn receive(server: &UnixStream) -> Result<(Request, Option<File>, Vec<u8>)> {
    let [root] = exec::receive_fds::<1>(server)?;
    let mut input = server;
    let mut size = [0; 4];
    input.read_exact(&mut size)?;
    let mut text = vec![0; u32::from_le_bytes(size) as usize];
    input.read_exact(&mut text)?;
    let request: Request = serde_json::from_slice(&text).context("invalid request")?;
    let mut received = Vec::new();
    // The server keeps writing here while it has more output for a client.
    if request.operation == Operation::Write {
        input.read_to_end(&mut received)?;
    }
    let root = (request.root == Root::Sent).then(|| root.into());
    Ok((request, root, received))
}

struct View {
    tree: Option<Tree>,
    mounted: bool,
    /// The writable layer of a mount for a copy into the container.
    written: Option<String>,
}

impl View {
    fn open(request: &Request, sent: Option<File>) -> Result<Self> {
        let image = Path::new("images").join(&request.image);
        let stored = request.operation == Operation::Changes && request.layer.is_some();
        if stored || request.operation == Operation::Logs {
            return Ok(Self {
                tree: None,
                mounted: false,
                written: None,
            });
        }
        let mut mounted = false;
        let mut written = None;
        let process = |pid| PathBuf::from(format!("/proc/{pid}/root"));
        let root = match (&request.root, sent) {
            (Root::Sent, sent) => sent.context("missing container root")?,
            (Root::Process(pid), _) => {
                runtime::join_files(*pid)?;
                File::open(process(*pid)).context("the container has just stopped")?
            }
            (Root::Directory(layer) | Root::Missing(layer), _) => {
                let write = request.operation == Operation::Write;
                let input = io::stdin();
                let patience = write.then(|| (request.container.as_str(), input.as_fd()));
                let create = matches!(request.root, Root::Missing(_));
                runtime::mount_files(&request.image, layer, create, patience)?;
                mounted = true;
                written = write.then(|| layer.clone());
                File::open("launch")?
            }
            (Root::Image, _) => File::open(&image)?,
        };
        let mut tree = Tree::new(root, request.read_only)?;
        // An exported archive and the list of changes exclude other mounts.
        let complete = matches!(
            request.operation,
            Operation::Stat | Operation::Read | Operation::Write
        );
        if let (true, Some(pid)) = (complete, request.process) {
            // Files that Bolt generates for each start. Not every process
            // allows a look at them, and they matter to few copies.
            if let Ok(live) = File::open(process(pid)).and_then(|root| Tree::new(root, true)) {
                for name in ["/etc/hosts", "/etc/hostname", "/etc/resolv.conf"] {
                    let file = live.find(Path::new(name), false).ok().and_then(|p| p.file);
                    if let Some(file) = file.filter(|f| f.metadata().is_ok_and(|m| m.is_file())) {
                        tree.mount(Path::new(name), file.try_clone()?, true)?;
                    }
                }
            }
        }
        if complete {
            let store = Path::new(".").canonicalize()?;
            if request.fresh {
                mounts::fill_volumes(&store, &File::open(&image)?, &request.mounts)?;
            }
            // As in the container, an outer mount never hides an inner one.
            let mut ordered: Vec<&Mount> = request.mounts.iter().collect();
            ordered.sort_by_key(|mount| mount.target().components().count());
            for mount in ordered {
                let source = mount
                    .open(&store)
                    .with_context(|| format!("opening the mount at {:?}", mount.target()))?;
                // As in Docker, files in memory are not part of copies.
                if let Some(source) = source {
                    let target = tree.target(mount.target())?;
                    tree.mount(&target, source, mount.read_only())?;
                }
            }
        }
        Ok(Self {
            tree: Some(tree),
            mounted,
            written,
        })
    }

    fn tree(&self) -> Result<&Tree> {
        self.tree.as_ref().context("missing container root")
    }

    fn close(mut self) -> Result<()> {
        self.tree = None;
        if self.mounted {
            runtime::unmount_files(self.written.as_deref())?;
        }
        Ok(())
    }
}

/// Return a JSON response, or nothing if the response was already streamed.
/// The inner option is an empty success.
type Answer = Option<Option<serde_json::Value>>;

fn serve(
    client: &Client,
    server: &UnixStream,
    request: &Request,
    view: &mut View,
    received: Vec<u8>,
) -> Result<Answer> {
    match request.operation {
        Operation::Changes => {
            let image = File::open(Path::new("images").join(&request.image))?;
            let found = match &request.layer {
                Some(layer) => {
                    let upper = File::open(Path::new(layer).join("upper"))?;
                    changes::changes(&image, &upper, true)?
                }
                None if request.root == Root::Image => Vec::new(),
                None => changes::changes(&image, &view.tree()?.root(), false)?,
            };
            Ok(Some(Some(serde_json::to_value(found)?)))
        }
        Operation::Logs => {
            let select = request.logs.as_ref().context("missing log selection")?;
            let kind = if select.raw { "raw" } else { "multiplexed" };
            // The container can be removed as soon as the client has an answer.
            let files = logfile::open_all(&select.base)?;
            let mut out = client.stream(&format!(
                "Content-Type: application/vnd.docker.{kind}-stream\r\nX-Bolt-Logs-Truncated: {}\r\n",
                select.truncated
            ))?;
            out.flush()?;
            logs::send(select, files, (client.connection(), server), &mut out)?;
            http::finish(out)?;
            Ok(None)
        }
        Operation::Export => {
            let tree = view.tree()?;
            let out = client.stream("Content-Type: application/octet-stream\r\n")?;
            let mut packer = pack::Packer::new(out);
            packer.content(tree, &tree.root(), Path::new("/"), Path::new(""))?;
            http::finish(packer.finish()?)?;
            Ok(None)
        }
        Operation::Stat | Operation::Read => {
            let tree = view.tree()?;
            let (place, name) = locate(tree, request)?;
            let file = place.file.as_ref().context("missing file")?;
            let header = format!("{STAT}: {}\r\n", describe(tree, &place, file, &name)?);
            if request.operation == Operation::Stat {
                client.empty(&header)?;
                return Ok(None);
            }
            let out = client.stream(&format!("{ARCHIVE}{header}"))?;
            let mut packer = pack::Packer::new(out);
            packer.add(tree, file, &place.path, Path::new(&name))?;
            http::finish(packer.finish()?)?;
            Ok(None)
        }
        Operation::Write => {
            let tree = view.tree()?;
            let place = find(tree, request, true)?;
            let file = place.file.as_ref().context("missing file")?;
            if !file.metadata()?.is_dir() {
                return refuse(400, "extraction point is not a directory");
            }
            if tree.read_only(&place.path) {
                let what = if request.read_only && !tree.in_mount(&place.path) {
                    "container rootfs"
                } else {
                    "mounted volume"
                };
                return refuse(400, &format!("{what} is marked read-only"));
            }
            let owner = match &request.user {
                Some(user) => Some(account(tree, user)?),
                None => None,
            };
            let options = unpack::Options {
                keep_kinds: request.keep_kinds,
                owner,
            };
            if request.expect {
                client.proceed()?;
            }
            let body = client.body(received, request.framing)?;
            unpack::unpack(body, tree, &place.path, &options)?;
            Ok(Some(None))
        }
    }
}

fn refuse<T>(code: u16, message: &str) -> Result<T> {
    Err(Refusal(code, message.to_owned()).into())
}

fn find(tree: &Tree, request: &Request, follow: bool) -> Result<Place> {
    let missing = || {
        let Request {
            path, container, ..
        } = request;
        refuse(
            404,
            &format!("Could not find the file {path} in container {container}"),
        )
    };
    match tree.find(Path::new(&request.path), follow) {
        Ok(place) if place.file.is_none() => missing(),
        Ok(place) => Ok(place),
        Err(e) if e.kind() == ErrorKind::NotFound => missing(),
        Err(e) => Err(e).with_context(|| format!("opening {}", request.path)),
    }
}

/// The requested file and the name that it gets in the archive.
fn locate(tree: &Tree, request: &Request) -> Result<(Place, OsString)> {
    let place = find(tree, request, false)?;
    let path = request.path.as_str();
    let name = if path == "." || path.ends_with("/.") {
        ".".into()
    } else {
        // The requested name, even if it is a link to the directory.
        Path::new(path)
            .file_name()
            .map_or_else(|| "/".into(), OsString::from)
    };
    Ok((place, name))
}

fn account(tree: &Tree, user: &str) -> Result<(u32, u32)> {
    let read = |path: &str| -> Result<Vec<u8>> {
        let mut data = Vec::new();
        let place = match tree.find(Path::new(path), true) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(data),
            result => result?,
        };
        if let Some(file) = place.file {
            ensure!(file.metadata()?.is_file(), "{path} is not a regular file");
            File::open(tree::handle(&file))?
                .take(4 << 20)
                .read_to_end(&mut data)?;
        }
        Ok(data)
    };
    runtime::account_ids(user, &read("/etc/passwd")?, &read("/etc/group")?)
}

/// Docker's clients decide by these facts how to unpack the archive.
fn describe(tree: &Tree, place: &Place, file: &File, name: &OsString) -> Result<String> {
    let meta = file.metadata()?;
    let target = if meta.is_symlink() {
        // A broken link still leads to a name.
        match tree.find(&place.path, true) {
            Ok(target) => target.path,
            Err(_) => place
                .path
                .parent()
                .unwrap_or(Path::new("/"))
                .join(tree::read_link(file)?),
        }
    } else {
        PathBuf::new()
    };
    let facts = serde_json::json!({
        "name": name.to_string_lossy(),
        "size": meta.size(),
        "mode": pack::go_mode(&meta),
        "mtime": crate::api::timestamp(meta.modified().ok()),
        "linkTarget": target.to_string_lossy(),
    });
    Ok(base64(facts.to_string().as_bytes()))
}

fn base64(data: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::with_capacity(data.len().div_ceil(3) * 4);
    for part in data.chunks(3) {
        let bits = part
            .iter()
            .enumerate()
            .fold(0u32, |bits, (i, b)| bits | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            text.push(if i <= part.len() {
                DIGITS[(bits >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::base64;

    #[test]
    fn base64_is_padded() {
        for (data, text) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("\u{ff}\u{3ff}", "w7/Pvw=="),
        ] {
            assert_eq!(base64(data.as_bytes()), text);
        }
    }
}
