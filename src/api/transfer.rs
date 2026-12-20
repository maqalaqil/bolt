//! Image transfers last for minutes and need blocking network access. The API
//! process only recognizes such a request and passes its connection to a
//! child, which answers the client directly. Other clients never wait.
mod body;
mod local;
mod routes;
pub(crate) mod warm;
use super::{build, filters::decode_query_value, grpc, query_args, refusal};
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
        fd::{AsFd, AsRawFd, FromRawFd},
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

/// The method and path of a request whose header is complete.
fn start_line(input: &[u8]) -> Option<(String, String)> {
    let mut fields = [httparse::EMPTY_HEADER; 48];
    let mut request = httparse::Request::new(&mut fields);
    if !request.parse(input).ok()?.is_complete() {
        return None;
    }
    let (path, _) = request.path?.split_once('?').unwrap_or((request.path?, ""));
    let path = path.strip_prefix("/v1.44").unwrap_or(path);
    Some((request.method?.to_owned(), path.to_owned()))
}

/// What serves a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Found {
    /// An image request, which may need the containers and volumes of the server.
    Transfer { stateful: bool },
    /// A build, in a child of its own.
    Build(&'static str),
}

/// Children that currently own a client connection.
#[derive(Default)]
pub(super) struct Transfers {
    running: Vec<Child>,
    /// Started before the next request, which it then takes at once.
    warm: Option<warm::Warm>,
}

impl Transfers {
    /// Returns None if the buffered request is something else or incomplete.
    pub(super) fn find(input: &[u8]) -> Option<Found> {
        // Nearly every request stops here, without parsing it twice.
        let start = &input[..input.len().min(32)];
        let has = |text: &[u8]| start.windows(text.len()).any(|w| w == text);
        if imports(input) {
            let complete = input.windows(4).any(|w| w == b"\r\n\r\n");
            return complete.then_some(Found::Transfer { stateful: false });
        }
        let builds = [&b"/build"[..], b"/grpc", b"/session"];
        if start.starts_with(b"POST /") && builds.into_iter().any(has) {
            let (method, path) = start_line(input)?;
            if build::accepts(&method, &path) {
                return Some(Found::Build(build::COMMAND));
            }
            if grpc::accepts(&method, &path) {
                return Some(Found::Build(grpc::COMMAND));
            }
        }
        let possible =
            has(b"/images/") || has(b"/auth") || has(b"/distribution/") || has(b"/system/df");
        if !possible {
            return None;
        }
        let route = Head::parse(input)?.route()?;
        Some(Found::Transfer {
            stateful: route.needs_state(),
        })
    }

    /// The caller closes its copy of the connection afterwards.
    pub(super) fn start(
        &mut self,
        base: &Path,
        input: &[u8],
        stream: &UnixStream,
        command: &str,
        state: &Value,
    ) -> Result<()> {
        self.reap();
        ensure!(
            self.running.len() < MAX_TRANSFERS,
            "too many image transfers and builds"
        );
        let request = match command {
            COMMAND => memory(Some(state), input)?,
            _ => memory(None, input)?,
        };
        self.launch(base, command, request, stream)
    }

    /// Only image transfers have a process waiting. Builds start their own.
    fn launch(
        &mut self,
        base: &Path,
        command: &str,
        request: File,
        stream: &UnixStream,
    ) -> Result<()> {
        let warm = if command == COMMAND {
            self.warm.take()
        } else {
            None
        };
        let child = match warm.map(|warm| warm.hand(&request, stream)) {
            Some(Ok(child)) => child,
            _ => Command::new("/proc/self/exe")
                .arg(command)
                .env("BOLT_HOME", base)
                .process_group(0)
                .stdin(Stdio::from(request))
                .stdout(Stdio::from(stream.as_fd().try_clone_to_owned()?))
                .spawn()
                .context("starting an image transfer")?,
        };
        self.running.push(child);
        // The next request finds a process ready. Without one it starts its own.
        if self.warm.is_none() {
            self.warm = warm::Warm::spawn(base).ok();
        }
        Ok(())
    }

    pub(super) fn reap(&mut self) {
        self.running
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    }
}

impl super::State {
    pub(super) fn transfer(
        &mut self,
        base: &Path,
        input: &[u8],
        stream: &UnixStream,
        found: Found,
    ) -> Result<()> {
        let (command, stateful) = match found {
            Found::Transfer { stateful } => (COMMAND, stateful),
            Found::Build(command) => (command, false),
        };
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
        self.transfers.start(base, input, stream, command, &state)
    }
}

impl Drop for Transfers {
    fn drop(&mut self) {
        for child in &mut self.running {
            // SAFETY: the unreaped child owns this process group ID.
            unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
            let _ = child.wait();
        }
    }
}

/// The state in one line, then the request so far. Registry credentials must not touch a disk or the
/// process list.
/// Image transfers read the state of the server first, builds only the request.
fn memory(state: Option<&Value>, input: &[u8]) -> Result<File> {
    // SAFETY: a terminated name, and the new descriptor gets a single owner.
    let mut file = unsafe {
        let fd = libc::memfd_create(c"bolt-request".as_ptr(), libc::MFD_CLOEXEC);
        if fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        File::from_raw_fd(fd)
    };
    if let Some(state) = state {
        writeln!(file, "{state}")?;
    }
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

/// Docker's stream of JSON progress messages. Pulls defer their response
/// until the registry has verified, extracted and published the image.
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
    /// Answer with one document. The error is for the log.
    fn document(&self, result: Result<Value>) -> Result<()> {
        match result {
            Ok(value) => {
                respond(&mut self.0.lock().unwrap().stream, "200 OK", &value);
                Ok(())
            }
            Err(e) => self.finish(Err(e)),
        }
    }

    /// End the stream of messages, or answer with the error.
    fn finish(&self, result: Result<()>) -> Result<()> {
        let mut output = self.0.lock().unwrap();
        match &result {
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
                respond(&mut output.stream, status, &body);
                return result;
            }
        }
        let _ = output.stream.write_all(b"0\r\n\r\n");
        result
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

    /// The client should see this now, not together with the result.
    fn waiting(&self, reason: &str) {
        self.0.lock().unwrap().start();
        self.message(reason);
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
        let output = self.0.lock().unwrap();
        // A pull that waits writes nothing, so look for a closed connection.
        let mut poll = libc::pollfd {
            fd: output.stream.as_raw_fd(),
            events: 0,
            revents: 0,
        };
        // SAFETY: one initialized entry with a live descriptor.
        output.broken
            || unsafe { libc::poll(&mut poll, 1, 0) } > 0
                && poll.revents & (libc::POLLHUP | libc::POLLERR) != 0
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
        // Dockerode leaves an empty authconfig in the query when it has no
        // credentials; they travel in X-Registry-Auth.
        ensure!(
            text("authconfig")?.is_none_or(|auth| auth.is_empty()),
            "credentials belong in the X-Registry-Auth header"
        );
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

/// Committing the HTTP headers before unpacking would turn late errors
/// into HTTP 200. Keep one final message per layer (bounded by MAX_LAYERS)
/// and discard byte updates. Push and build responses still stream live.
struct PullReply<'a> {
    reply: &'a Reply,
}

impl pull::Progress for PullReply<'_> {
    fn message(&self, text: &str) {
        self.reply.message(text);
    }

    fn layer(&self, id: &str, state: &str) {
        if state == "Pull complete" {
            self.reply.0.lock().unwrap().held.push(json!({
                "status": state, "progressDetail": {}, "id": id,
            }));
        }
    }

    fn bytes(&self, _: &str, _: &str, _: u64, _: u64) {}

    fn cancelled(&self) -> bool {
        self.reply.cancelled()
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
        &PullReply { reply },
    )?;
    reply.message(&format!("Digest: {}", pulled.digest));
    reply.message(&if pulled.changed {
        format!("Status: Downloaded newer image for {name}")
    } else {
        format!("Status: Image is up to date for {name}")
    });
    Ok(())
}

/// Uploads for `bolt import` (see import.rs). Their bodies have no limit.
fn imports(input: &[u8]) -> bool {
    let path = input.strip_prefix(b"POST ").unwrap_or_default();
    let path = path.strip_prefix(b"/v1.44").unwrap_or(path);
    path.starts_with(super::import::PREFIX.as_bytes())
}

/// The child: standard input has the request, standard output is the client.
/// A process started ahead of its request waits for it first.
pub(crate) fn run_warm(base: &Path) -> Result<i32> {
    if !warm::receive()? {
        return Ok(0);
    }
    run(base)
}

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
    // The daemon already validated the filters and took a snapshot of
    // the image list or inspect result. No client request is parsed twice.
    if input.is_empty() && (state.is_array() || state.is_object()) {
        let reply = Reply::new(stream);
        return Ok(i32::from(
            reply
                .document(super::images::measure_missing(base, state))
                .is_err(),
        ));
    }
    if imports(input) {
        return super::import::run(base, input, stream);
    }
    let head = Head::parse(input).context("invalid transfer request")?;
    let reply = Reply::new(stream.try_clone()?);
    let result = match head.route().context("invalid transfer request")? {
        Route::Create => reply.finish(create(base, &head, &reply)),
        Route::Push(name) => reply.finish(routes::push(base, &head, &name, &reply)),
        Route::Local(route) => local::run(base, &head, &route, &state, &reply, &stream),
        Route::Auth => reply.document(routes::auth(&head.body)),
        Route::Search => reply.document(routes::search(&head)),
        Route::Distribution(name) => reply.document(routes::distribution(&head, &name, &reply)),
    };
    if let Err(e) = &result {
        eprintln!("bolt: registry request: {e:#}");
        // docker import sends a whole archive. The client may be gone.
        let _ = refusal::close(&reply.0.lock().unwrap().stream);
    }
    Ok(i32::from(result.is_err()))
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
        // Dockerode, as Testcontainers for Node.js calls it without credentials.
        let request = parse("authconfig=&platform=&fromImage=alpine&tag=3").unwrap();
        assert_eq!(request.remote.local(), "alpine:3");
        for bad in [
            "fromImage=alpine&tag=3&authconfig=e30%3D",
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
            let _ = reply.finish(Err(error));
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
