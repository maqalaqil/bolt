//! Requests to the engine that owns this store.
use crate::{
    client::{refused, Client, Reply},
    mounts,
};
use anyhow::{Context, Result};
use serde_json::{json, Value as Json};
use std::{
    ffi::CString,
    fs::{self, File},
    io::{self, BufReader, Write},
    os::{
        fd::FromRawFd,
        unix::{ffi::OsStrExt, net::UnixStream},
    },
    path::Path,
};

const VERSION: &str = "/v1.44";

pub(super) struct Engine(Client);

impl Engine {
    pub fn new(base: &Path) -> Self {
        // A container may take any time to stop or exit.
        Self(Client::of_store(base))
    }

    pub fn call(&mut self, method: &str, path: &str, body: Option<&Json>) -> Result<Json> {
        self.0.json(method, &format!("{VERSION}{path}"), body)
    }

    /// Create a container. Its host folders go along as open files: the
    /// server mounts only what the user of this command can open.
    pub fn create(&mut self, base: &Path, path: &str, body: &mut Json) -> Result<Json> {
        self.0.share(open_sources(base, body)?)?;
        self.call("POST", path, Some(body))
    }

    /// A reply that may never end, such as logs or events.
    pub fn stream(&mut self, path: &str) -> Result<Reply<'_>> {
        self.request("GET", path)
    }

    /// A reply that reports progress line by line.
    pub fn request(&mut self, method: &str, path: &str) -> Result<Reply<'_>> {
        self.0
            .send(method, &format!("{VERSION}{path}"), None)?
            .success()
    }

    /// A raw connection to a process, for attach and exec.
    pub fn upgrade(&mut self, path: &str, body: Option<&Json>) -> Result<BufReader<UnixStream>> {
        self.0.upgrade(&format!("{VERSION}{path}"), body)
    }

    /// One header of a HEAD reply.
    pub fn head(&mut self, path: &str, header: &'static str) -> Result<Option<String>> {
        self.0.head(&format!("{VERSION}{path}"), header)
    }

    /// Send an archive while `write` produces it.
    pub fn upload(
        &mut self,
        path: &str,
        write: &mut dyn FnMut(&mut dyn Write) -> Result<()>,
    ) -> Result<()> {
        let target = format!("{VERSION}{path}");
        self.0.upload(&target, "application/x-tar", write)
    }

    pub fn put(&mut self, path: &str, archive: &[u8]) -> Result<()> {
        let body = Some(("application/x-tar", archive));
        let target = format!("{VERSION}{path}");
        self.0.send_bytes("PUT", &target, body)?.success()?;
        Ok(())
    }
}

pub(super) fn status(error: &anyhow::Error) -> Option<u16> {
    refused(error)
}

/// Open the source of every host mount, and name each by its real path as the
/// engine follows no links. Docker creates missing folders of short mounts,
/// and so does this, as the user who runs the command.
fn open_sources(base: &Path, body: &mut Json) -> Result<Vec<File>> {
    let mut files = Vec::new();
    let mut open = |source: &str, create: bool| -> Result<String> {
        if create && !Path::new(source).try_exists()? {
            fs::create_dir_all(source).with_context(|| format!("creating bind source {source}"))?;
        }
        let real = Path::new(source)
            .canonicalize()
            .with_context(|| format!("bind source {source}"))?;
        files.push(match real.is_dir() {
            true => mounts::bind_source(&real, base)?,
            // A handle to a file or a socket. The server decides about it.
            false => handle(&real)?,
        });
        let real = real.to_str().context("bind sources must be UTF-8")?;
        Ok(real.to_owned())
    };
    // Indexing would add an empty field to the request.
    fn list<'a>(host: &'a mut Json, key: &str) -> impl Iterator<Item = &'a mut Json> {
        let found = host.get_mut(key).and_then(Json::as_array_mut);
        found.into_iter().flatten()
    }
    let host = &mut body["HostConfig"];
    for mount in list(host, "Mounts") {
        if mount["Type"] == "bind" {
            let source = mount["Source"].as_str().unwrap_or_default();
            let create = mount["BindOptions"]["CreateMountpoint"] == true;
            let source = open(source, create)?;
            mount["Source"] = source.into();
            // The directory exists now, so the server need not create it.
            if let Some(options) = mount["BindOptions"].as_object_mut() {
                options.remove("CreateMountpoint");
            }
        }
    }
    for bind in list(host, "Binds") {
        let text = bind.as_str().unwrap_or_default();
        if let Some((source, rest)) = text.split_once(':').filter(|_| text.starts_with('/')) {
            *bind = format!("{}:{rest}", open(source, true)?).into();
        }
    }
    Ok(files)
}

/// Name a file without opening it, so a pipe cannot block and a file that
/// this account cannot read still gets its error from the mount.
fn handle(path: &Path) -> Result<File> {
    let name = CString::new(path.as_os_str().as_bytes())?;
    let flags = libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: a live string that ends with a zero byte.
    let fd = unsafe { libc::open(name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error())
            .with_context(|| format!("bind source {}", path.display()));
    }
    // SAFETY: open returned a new descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Encode text for a query string or a path segment.
pub(super) fn encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// The `filters` query value that selects objects by label.
pub(super) fn label_filter(labels: &[String]) -> String {
    encode(&json!({ "label": labels }).to_string())
}
