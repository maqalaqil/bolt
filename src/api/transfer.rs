//! Image transfers last for minutes and need blocking network access. The API
//! process only recognizes such a request and passes its connection to a
//! child, which answers the client directly. Other clients never wait.
mod body;
mod local;
mod routes;
use super::{filters::decode_query_value, query_args};
use crate::{
    image::{find::Conflict, name::Remote, store::Platform},
    registry::{self, client, pull, Credentials},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    fs::File,
    io::{self, Read, Seek, Write},
    os::{
        fd::{AsFd, FromRawFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    path::Path,
    process::{Child, Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

use local::Local;
use routes::Route;

pub(super) const COMMAND: &str = "__transfer";
const MAX_TRANSFERS: usize = 16;
// Terminals show no more than this anyway.
const INTERVAL: Duration = Duration::from_millis(50);

/// The header of a buffered request.
struct Head {
    method: String,
    path: String,
    query: String,
    auth: Option<String>,
    /// All of it, or the beginning of an archive.
    body: Vec<u8>,
    length: u64,
    chunked: bool,
    /// The client wants to be asked for its body.
    waits: bool,
}

impl Head {
    /// None while any part of the request is missing, except an archive.
    fn parse(input: &[u8]) -> Option<Self> {
        let mut fields = [httparse::EMPTY_HEADER; 48];
        let mut request = httparse::Request::new(&mut fields);
        let httparse::Status::Complete(start) = request.parse(input).ok()? else {
            return None;
        };
        let url = request.path?;
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        let field = |name: &str| {
            let header = request
                .headers
                .iter()
                .find(|h| h.name.eq_ignore_ascii_case(name))?;
            std::str::from_utf8(header.value).ok()
        };
        let auth = field("x-registry-auth");
        let length = field("content-length").map_or(Some(0), |size| size.trim().parse().ok())?;
        let is = |name, value| field(name).is_some_and(|v| v.trim().eq_ignore_ascii_case(value));
        let head = Self {
            method: request.method?.to_owned(),
            path: path.strip_prefix("/v1.44").unwrap_or(path).to_owned(),
            query: query.to_owned(),
            auth: auth.map(str::to_owned),
            body: input[start..].to_vec(),
            length,
            chunked: is("transfer-encoding", "chunked"),
            waits: is("expect", "100-continue"),
        };
        if head.route().is_some_and(|route| route.streams()) {
            return Some(head);
        }
        let body = head.body.get(..usize::try_from(length).ok()?)?.to_vec();
        (!head.chunked).then_some(Self { body, ..head })
    }

    fn route(&self) -> Option<Route> {
        let route = Route::find(&self.method, &self.path)?;
        let imports = route == Route::Create
            && self
                .query
                .split('&')
                .any(|pair| pair.starts_with("fromSrc=") && pair.len() > 8);
        Some(if imports {
            Route::Local(Local::Import)
        } else {
            route
        })
    }
}

/// Children that currently own a client connection.
#[derive(Default)]
pub(super) struct Transfers(Vec<Child>);

impl Transfers {
    /// Returns None if the buffered request is something else or incomplete,
    /// and otherwise whether `start` needs the state of the server.
    pub(super) fn find(input: &[u8]) -> Option<bool> {
        // Nearly every request stops here, without parsing it twice.
        let start = &input[..input.len().min(32)];
        let has = |text: &[u8]| start.windows(text.len()).any(|w| w == text);
        let possible = has(b"/images/")
            || has(b"/auth")
            || has(b"/distribution/")
            || has(b"/system/df")
            || has(b"/build/prune");
        if !possible {
            return None;
        }
        Head::parse(input)?.route().map(|route| route.needs_state())
    }

    /// The caller closes its copy of the connection afterwards.
    pub(super) fn start(
        &mut self,
        base: &Path,
        input: &[u8],
        stream: &UnixStream,
        state: &Value,
    ) -> Result<()> {
        self.reap();
        ensure!(self.0.len() < MAX_TRANSFERS, "too many image transfers");
        let child = Command::new("/proc/self/exe")
            .arg(COMMAND)
            .env("BOLT_HOME", base)
            .process_group(0)
            .stdin(Stdio::from(memory(state, input)?))
            .stdout(Stdio::from(stream.as_fd().try_clone_to_owned()?))
            .spawn()
            .context("starting an image transfer")?;
        self.0.push(child);
        Ok(())
    }

    pub(super) fn reap(&mut self) {
        self.0
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    }
}

impl super::State {
    pub(super) fn transfer(
        &mut self,
        base: &Path,
        input: &[u8],
        stream: &UnixStream,
        stateful: bool,
    ) -> Result<()> {
        let state = if stateful {
            // Idle prepared containers are no reason to keep an image.
            self.standby.clear();
            let super::Http(200, containers) = self.list(base, "all=1")? else {
                anyhow::bail!("could not list containers");
            };
            let super::Http(200, volumes) = super::volumes::list(base, "")? else {
                anyhow::bail!("could not list volumes");
            };
            json!({"containers": containers, "volumes": volumes})
        } else {
            Value::Null
        };
        self.transfers.start(base, input, stream, &state)
    }
}

impl Drop for Transfers {
    fn drop(&mut self) {
        for child in &mut self.0 {
            // SAFETY: the unreaped child owns this process group ID.
            unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
            let _ = child.wait();
        }
    }
}

/// The state in one line, then the request so far. Registry credentials must not touch a disk or the
/// process list.
fn memory(state: &Value, input: &[u8]) -> Result<File> {
    // SAFETY: a terminated name, and the new descriptor gets a single owner.
    let mut file = unsafe {
        let fd = libc::memfd_create(c"bolt-request".as_ptr(), libc::MFD_CLOEXEC);
        if fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        File::from_raw_fd(fd)
    };
    writeln!(file, "{state}")?;
    file.write_all(input)?;
    file.rewind()?;
    Ok(file)
}

struct Output {
    stream: UnixStream,
    started: bool,
    broken: bool,
    held: Vec<Value>,
    last: Instant,
}

/// Docker's stream of JSON progress messages. A failure before the first
/// layer still gets a proper HTTP status.
struct Reply(Mutex<Output>);

impl Reply {
    fn new(stream: UnixStream) -> Self {
        Self(Mutex::new(Output {
            stream,
            started: false,
            broken: false,
            held: Vec::new(),
            last: Instant::now(),
        }))
    }

    fn value(&self, message: &Value) {
        let mut output = self.0.lock().unwrap();
        output.start();
        output.send(message);
    }

    /// A single JSON answer instead of a stream.
    fn document(&self, result: Result<Value>) {
        match result {
            Ok(value) => respond(&mut self.0.lock().unwrap().stream, "200 OK", &value),
            Err(e) => self.finish(Err(e)),
        }
    }

    fn finish(&self, result: Result<()>) {
        let mut output = self.0.lock().unwrap();
        match result {
            Ok(()) => output.start(),
            Err(e) if output.started => {
                let message = format!("{e:#}");
                output.send(&json!({"errorDetail": {"message": message}, "error": message}));
            }
            Err(e) => {
                let status = if e.is::<client::NotFound>() || e.is::<client::Denied>() {
                    "404 Not Found"
                } else if e.is::<Conflict>() {
                    "409 Conflict"
                } else if e.is::<Invalid>() {
                    "400 Bad Request"
                } else {
                    "500 Internal Server Error"
                };
                let body = json!({"message": format!("{e:#}")});
                return respond(&mut output.stream, status, &body);
            }
        }
        let _ = output.stream.write_all(b"0\r\n\r\n");
    }
}

fn respond(stream: &mut UnixStream, status: &str, body: &Value) {
    let body = body.to_string();
    // The client may be gone. Nobody else wants the answer.
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

impl Output {
    fn start(&mut self) {
        if std::mem::replace(&mut self.started, true) {
            return;
        }
        let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
        self.broken |= self.stream.write_all(head.as_bytes()).is_err();
        for message in std::mem::take(&mut self.held) {
            self.send(&message);
        }
    }

    fn send(&mut self, message: &Value) {
        let line = format!("{message}\r\n");
        let chunk = format!("{:x}\r\n{line}\r\n", line.len());
        self.broken |= self.stream.write_all(chunk.as_bytes()).is_err();
    }
}

impl pull::Progress for Reply {
    fn message(&self, text: &str) {
        let mut output = self.0.lock().unwrap();
        let message = json!({"status": text});
        if output.started {
            output.send(&message);
        } else {
            output.held.push(message);
        }
    }

    fn layer(&self, id: &str, state: &str) {
        let mut output = self.0.lock().unwrap();
        output.start();
        output.send(&json!({"status": state, "progressDetail": {}, "id": id}));
    }

    fn bytes(&self, id: &str, state: &str, done: u64, total: u64) {
        let mut output = self.0.lock().unwrap();
        if output.last.elapsed() < INTERVAL {
            return;
        }
        output.last = Instant::now();
        output.send(&json!({
            "status": state,
            "progressDetail": {"current": done, "total": total},
            "id": id,
        }));
    }

    fn cancelled(&self) -> bool {
        self.0.lock().unwrap().broken
    }
}

/// The request itself is wrong.
#[derive(Debug)]
struct Invalid(String);

impl std::fmt::Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Invalid {}

struct Create {
    remote: Remote,
    platform: Platform,
    credentials: Option<Credentials>,
}

impl Create {
    fn parse(head: &Head) -> Result<Self> {
        let mut args = query_args(&head.query)?;
        let mut text = |key| args.remove(key).map(decode_query_value).transpose();
        let name = text("fromImage")?.filter(|name| !name.is_empty());
        let name = name.context("only pulls are supported here, use bolt import for an archive")?;
        let tag = text("tag")?.filter(|tag| !tag.is_empty());
        let platform = text("platform")?.filter(|platform| !platform.is_empty());
        ensure!(args.is_empty(), "unsupported image pull option");
        let full = match &tag {
            Some(digest) if digest.contains(':') => format!("{name}@{digest}"),
            Some(tag) => format!("{name}:{tag}"),
            None => name,
        };
        let remote = Remote::parse(&full)?;
        ensure!(
            remote.tag.is_some() || remote.digest.is_some(),
            "pulling all tags of a repository is unsupported, choose a tag"
        );
        Ok(Self {
            remote,
            platform: platform.map_or_else(|| Ok(Platform::native()), |p| Platform::parse(&p))?,
            credentials: Credentials::from_header(head.auth.as_deref().unwrap_or_default())?,
        })
    }
}

fn create(base: &Path, head: &Head, reply: &Reply) -> Result<()> {
    use pull::Progress;
    let request = Create::parse(head).map_err(|e| Invalid(format!("{e:#}")))?;
    let name = request.remote.local();
    let pulled = registry::pull_remote(
        base,
        &request.remote,
        request.platform,
        request.credentials,
        reply,
    )?;
    reply.message(&format!("Digest: {}", pulled.digest));
    reply.message(&if pulled.changed {
        format!("Status: Downloaded newer image for {name}")
    } else {
        format!("Status: Image is up to date for {name}")
    });
    Ok(())
}

/// The child: standard input has the request, standard output is the client.
pub(crate) fn run(base: &Path) -> Result<i32> {
    let mut input = Vec::new();
    io::stdin().lock().read_to_end(&mut input)?;
    let end = input.iter().position(|byte| *byte == b'\n');
    let (state, input) = input.split_at(end.context("missing server state")? + 1);
    let state: Value = serde_json::from_slice(state)?;
    let stream = UnixStream::from(io::stdout().as_fd().try_clone_to_owned()?);
    // The API process has already dropped its copy of this shared flag.
    stream.set_nonblocking(false)?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let head = Head::parse(input).context("invalid transfer request")?;
    let reply = Reply::new(stream.try_clone()?);
    let log = |e: &anyhow::Error| eprintln!("bolt: registry request: {e:#}");
    match head.route().context("invalid transfer request")? {
        Route::Create => reply.finish(create(base, &head, &reply).inspect_err(log)),
        Route::Push(name) => {
            reply.finish(routes::push(base, &head, &name, &reply).inspect_err(log));
        }
        Route::Local(route) => local::run(base, &head, &route, &state, &reply, &stream),
        Route::Auth => reply.document(routes::auth(&head.body)),
        Route::Search => reply.document(routes::search(&head).inspect_err(log)),
        Route::Distribution(name) => {
            reply.document(routes::distribution(&head, &name).inspect_err(log));
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pull::Progress;

    fn head(url: &str, extra: &str) -> Head {
        Head::parse(format!("POST {url} HTTP/1.1\r\nHost: x\r\n{extra}\r\n").as_bytes()).unwrap()
    }

    #[test]
    fn pulls_accept_docker_queries_and_explain_the_rest() {
        let parse = |query: &str| {
            let head = head(&format!("/v1.44/images/create?{query}"), "");
            assert_eq!(head.route(), Some(Route::Create));
            Create::parse(&head)
        };
        let request = parse("fromImage=docker.io%2Flibrary%2Falpine&tag=3.22").unwrap();
        assert_eq!(request.remote.local(), "alpine:3.22");
        assert_eq!(request.platform, Platform::native());
        let digest = format!("sha256:{}", "a".repeat(64));
        let request = parse(&format!("fromImage=reg.lan:5000/a/b&tag={digest}")).unwrap();
        assert_eq!(request.remote.local(), format!("reg.lan:5000/a/b@{digest}"));
        let request = parse("fromImage=alpine:3&platform=linux%2Famd64").unwrap();
        assert_eq!(request.platform.architecture, "amd64");
        for bad in [
            "fromImage=alpine",
            "fromImage=alpine&tag=3&changes=x",
            "fromImage=alpine&tag=3&platform=windows/amd64",
            "fromImage=https://x&tag=3",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        let import = head("/v1.44/images/create?fromSrc=-&repo=x", "").route();
        assert_eq!(import, Some(Route::Local(local::Local::Import)));
        assert_eq!(head("/images/a/b/tag?repo=c", "").route(), None);
        // A login waits for its whole body.
        let login = b"POST /v1.44/auth HTTP/1.1\r\nContent-Length: 4\r\n\r\n{\"a\"";
        assert_eq!(Head::parse(login).unwrap().body, b"{\"a\"");
        assert!(Head::parse(&login[..login.len() - 1]).is_none());
    }

    #[test]
    fn early_failures_have_a_status_and_late_ones_a_message() {
        let run = |late: bool, error: anyhow::Error| {
            let (server, mut client) = UnixStream::pair().unwrap();
            let reply = Reply::new(server);
            reply.message("3: Pulling from library/x");
            if late {
                reply.layer("abc", "Pulling fs layer");
            }
            reply.finish(Err(error));
            drop(reply);
            let mut text = String::new();
            client.read_to_string(&mut text).unwrap();
            text
        };
        let text = run(false, client::NotFound("gone".into()).into());
        assert!(text.starts_with("HTTP/1.1 404 ") && text.ends_with("{\"message\":\"gone\"}"));
        assert!(run(false, anyhow::anyhow!("x")).starts_with("HTTP/1.1 500 "));
        let text = run(true, anyhow::anyhow!("broken pipe"));
        assert!(text.starts_with("HTTP/1.1 200 ") && text.ends_with("0\r\n\r\n"));
        assert!(text.contains("Pulling from library/x") && text.contains("\"errorDetail\""));
    }
}
