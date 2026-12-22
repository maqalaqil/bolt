//! BuildKit's control API on Bolt's own engine, as far as `docker build`
//! uses it. Docker sends the Dockerfile's options, and the server asks for
//! the files over a second connection, the session.
//!
//! Like the classic endpoint, a child process owns each connection. HTTP/2
//! and its runtime only ever run in that child.
mod agent;
mod graph;
mod session;
pub(crate) mod wire;
use crate::{
    build::{
        self,
        classic::{self, Build, Options, Shared, Update},
        remote::{Files, Remote, Source},
        Named, Worker,
    },
    image::{name, store::Platform},
};
use agent::Agents;
use anyhow::{bail, ensure, Context, Result};
use bytes::Bytes;
use graph::Graph;
use h2::{server::SendResponse, RecvStream};
use serde_json::json;
use session::{Listing, Session};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap},
    fmt::Write as _,
    io::{self, Read, Seek, Write as _},
    os::{fd::AsFd, unix::net::UnixStream},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{io::AsyncReadExt, sync::Notify};
use wire::{entry, fields, send, Incoming, Message};

pub(super) const COMMAND: &str = "__grpc";
const MAX_HEADERS: usize = 64;
/// The client names extra build contexts.
const CONTEXTS: &str = "moby.buildkit.frontend.contexts";
const SUBREQUESTS: &str = "moby.buildkit.frontend.subrequests";
/// Docker's limit for a Dockerfile in a session is the same as Bolt's.
const MAX_TEXT: u64 = build::MAX_DOCKERFILE;
const MAX_LINE: usize = 64 * 1024;
/// Files that the client offers in its session.
const UPLOADS: &str = "http://buildkit-session";
/// References to contexts that the client looks into.
const OPENED: &str = "context-";

pub(super) fn accepts(method: &str, path: &str) -> bool {
    method == "POST" && matches!(path, "/grpc" | "/session")
}

const OK: u32 = 0;
const FAILED: u32 = 2;
const UNIMPLEMENTED: u32 = 12;

/// The child: standard input has the request, standard output is the client.
pub(crate) fn run(base: &Path) -> Result<i32> {
    crate::runtime::identity::inherit()?;
    let mut input = Vec::new();
    io::stdin().lock().read_to_end(&mut input)?;
    let mut stream = UnixStream::from(io::stdout().as_fd().try_clone_to_owned()?);
    stream.set_nonblocking(false)?;
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut request = httparse::Request::new(&mut headers);
    let complete = request.parse(&input)?;
    let header = |name: &str| {
        request
            .headers
            .iter()
            .find(|header| header.name.eq_ignore_ascii_case(name))
            .and_then(|header| std::str::from_utf8(header.value).ok())
    };
    let upgrade = header("upgrade").is_some_and(|kind| kind.eq_ignore_ascii_case("h2c"));
    if complete != httparse::Status::Complete(input.len()) || !upgrade {
        let body = json!({"message": "this endpoint needs an upgrade to h2c"}).to_string();
        write!(
            stream,
            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )?;
        return Ok(1);
    }
    let session = header("x-docker-expose-session-uuid").unwrap_or_default();
    let project = header("x-docker-expose-session-sharedkey").unwrap_or_default();
    let offered = (request.path == Some("/session")).then_some((session, project));
    match talk(base, stream, offered) {
        Err(error) if !has_left(&error) => Err(error),
        _ => Ok(0),
    }
}

/// Clients open connections that they may never use, and close them at will.
fn has_left(error: &anyhow::Error) -> bool {
    let cause = match error.downcast_ref::<h2::Error>() {
        Some(error) => error.get_io(),
        None => error.downcast_ref::<io::Error>(),
    };
    cause.is_some_and(|cause| {
        matches!(
            cause.kind(),
            io::ErrorKind::BrokenPipe
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::UnexpectedEof
        )
    })
}

fn talk(base: &Path, mut stream: UnixStream, offered: Option<(&str, &str)>) -> Result<()> {
    stream.write_all(
        b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: h2c\r\n\r\n",
    )?;
    if let Some((session, project)) = offered {
        return session::offer(base, session, project, &stream);
    }
    stream.set_nonblocking(true)?;
    // Builds are forked from here, so there must never be a second thread.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()?;
    tokio::task::LocalSet::new().block_on(&runtime, serve(base, stream))
}

async fn serve(base: &Path, stream: UnixStream) -> Result<()> {
    let server = Rc::new(Server {
        base: base.to_owned(),
        solves: RefCell::default(),
        opened: RefCell::default(),
    });
    let stream = tokio::net::UnixStream::from_std(stream)?;
    let mut connection = h2::server::Builder::new()
        .initial_window_size(1 << 20)
        .max_concurrent_streams(250)
        .handshake(stream)
        .await?;
    while let Some(next) = connection.accept().await {
        let Ok((request, respond)) = next else { break };
        tokio::task::spawn_local(server.clone().answer(request, respond));
    }
    Ok(())
}

/// One build as its client sees it.
#[derive(Default)]
struct Solve {
    request: RefCell<Option<Rc<Control>>>,
    updates: RefCell<Vec<Message>>,
    /// The client has accepted or rejected the result.
    returned: RefCell<Option<Option<(u32, String)>>>,
    image: RefCell<Option<String>>,
    finished: Cell<bool>,
    changed: Notify,
}

impl Solve {
    fn update(&self, message: Message) {
        self.updates.borrow_mut().push(message);
        self.changed.notify_waiters();
    }

    /// Wait until `ready` has an answer.
    async fn wait<T>(&self, ready: impl Fn() -> Option<T>) -> T {
        loop {
            let changed = self.changed.notified();
            if let Some(value) = ready() {
                return value;
            }
            changed.await;
        }
    }
}

struct Server {
    base: PathBuf,
    solves: RefCell<HashMap<String, Rc<Solve>>>,
    /// Contexts that the client looks into before it builds them. A build
    /// takes its own off the list, so that it has exactly what was checked.
    opened: RefCell<Vec<Option<Opened>>>,
}

type Opened = (Graph, Rc<Remote>);
type Failure = (u32, String);

fn failure(error: &anyhow::Error) -> Failure {
    (FAILED, format!("{error:#}"))
}

/// gRPC sends messages in a header, percent-encoded.
fn encoded(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        match byte {
            b' '..=b'~' if byte != b'%' => encoded.push(byte.into()),
            _ => write!(encoded, "%{byte:02X}").unwrap(),
        }
    }
    encoded
}

impl Server {
    async fn answer(
        self: Rc<Self>,
        request: http::Request<RecvStream>,
        mut respond: SendResponse<Bytes>,
    ) {
        let (head, body) = request.into_parts();
        let build = head
            .headers
            .get("buildkit-controlapi-buildid")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        // A client that has gone away needs no answer.
        let _ = async {
            let response = http::Response::builder()
                .header("content-type", "application/grpc")
                .body(())?;
            let mut stream = respond.send_response(response, false)?;
            let path = head.uri.path();
            let input = Incoming::new(body).next().await;
            let (code, text) = match input {
                Ok(input) => {
                    let input = input.unwrap_or_default();
                    match self.method(path, &build, &input, &mut stream).await {
                        Ok(()) => (OK, String::new()),
                        Err(failure) => failure,
                    }
                }
                Err(error) => failure(&error),
            };
            let mut trailers = http::HeaderMap::new();
            trailers.insert("grpc-status", code.into());
            if !text.is_empty() {
                trailers.insert("grpc-message", encoded(&text).parse()?);
            }
            stream.send_trailers(trailers)?;
            anyhow::Ok(())
        }
        .await;
    }

    async fn method(
        &self,
        path: &str,
        build: &str,
        input: &[u8],
        stream: &mut h2::SendStream<Bytes>,
    ) -> Result<(), Failure> {
        let reply = match path {
            "/moby.buildkit.v1.Control/Status" => {
                return self.status(input, stream).await.map_err(|e| failure(&e));
            }
            "/moby.buildkit.v1.Control/ListWorkers" => Message::default().message(1, &worker()),
            "/moby.buildkit.v1.Control/Info" => {
                let version = Message::default()
                    .bytes(1, b"github.com/maqalaqil/bolt")
                    .bytes(2, env!("CARGO_PKG_VERSION").as_bytes());
                Message::default().message(1, &version)
            }
            // Bolt keeps no history of builds.
            "/moby.buildkit.v1.Control/ListenBuildHistory" => return Ok(()),
            "/moby.buildkit.v1.Control/Solve" => self.solve(input).await?,
            "/moby.buildkit.v1.frontend.LLBBridge/Ping" => capabilities(),
            "/moby.buildkit.v1.frontend.LLBBridge/Solve" => {
                match Frontend::graph(input).map_err(|e| failure(&e))? {
                    Some(graph) => self.open(build, graph).await.map_err(|e| failure(&e))?,
                    None => self.build(build, input).await?,
                }
            }
            "/moby.buildkit.v1.frontend.LLBBridge/StatFile" => {
                let (path, text) = self.read(input).map_err(|e| failure(&e))?;
                let stat = Message::default()
                    .bytes(1, path.as_bytes())
                    .number(2, 0o644)
                    .number(5, text.len() as u64);
                Message::default().message(1, &stat)
            }
            "/moby.buildkit.v1.frontend.LLBBridge/ReadFile" => {
                let (_, text) = self.read(input).map_err(|e| failure(&e))?;
                Message::default().bytes(1, text.as_bytes())
            }
            "/moby.buildkit.v1.frontend.LLBBridge/Return" => {
                self.finish(build, input).map_err(|e| failure(&e))?;
                Message::default()
            }
            // Timings of the client. They stay on this machine, unused.
            "/opentelemetry.proto.collector.trace.v1.TraceService/Export" => Message::default(),
            _ => return Err((UNIMPLEMENTED, format!("Bolt does not support {path}"))),
        };
        send(stream, &reply).await.map_err(|e| failure(&e))
    }

    /// Status and the build arrive in any order.
    fn entry(&self, id: &str) -> Rc<Solve> {
        self.solves
            .borrow_mut()
            .entry(id.to_owned())
            .or_default()
            .clone()
    }

    async fn status(&self, input: &[u8], stream: &mut h2::SendStream<Bytes>) -> Result<()> {
        let mut id = String::new();
        fields(input, |number, value| {
            if number == 1 {
                id = value.text()?;
            }
            Ok(())
        })?;
        let solve = self.entry(&id);
        let mut sent = 0;
        loop {
            let next = solve
                .wait(|| match solve.updates.borrow().get(sent) {
                    Some(update) => Some(Some(update.clone())),
                    None => solve.finished.get().then_some(None),
                })
                .await;
            let Some(update) = next else { return Ok(()) };
            sent += 1;
            send(stream, &update).await?;
        }
    }

    /// The outer call. It lasts until the client returns the result.
    async fn solve(&self, input: &[u8]) -> Result<Message, Failure> {
        let control = Control::parse(input).map_err(|e| failure(&e))?;
        let solve = self.entry(&control.id);
        let refused = control.check().err();
        *solve.request.borrow_mut() = Some(Rc::new(control));
        solve.changed.notify_waiters();
        let outcome = match refused {
            Some(error) => Some(failure(&error)),
            None => solve.wait(|| solve.returned.borrow().clone()).await,
        };
        solve.finished.set(true);
        solve.changed.notify_waiters();
        if let Some(failure) = outcome {
            return Err(failure);
        }
        let image = solve.image.borrow().clone();
        Ok(match image {
            None => Message::default(),
            Some(id) => {
                let digest = format!("sha256:{id}");
                Message::default()
                    .entry(1, "containerimage.config.digest", digest.as_bytes())
                    .entry(1, "containerimage.digest", digest.as_bytes())
            }
        })
    }

    fn finish(&self, build: &str, input: &[u8]) -> Result<()> {
        let mut outcome = None;
        fields(input, |number, value| {
            if number == 2 {
                let (mut code, mut text) = (FAILED, String::new());
                fields(value.bytes()?, |number, value| {
                    match number {
                        1 => code = value.number()? as u32,
                        2 => text = value.text()?,
                        _ => {}
                    }
                    Ok(())
                })?;
                outcome = Some((code, text));
            }
            Ok(())
        })?;
        let solve = self.entry(build);
        *solve.returned.borrow_mut() = Some(outcome);
        solve.changed.notify_waiters();
        Ok(())
    }

    /// Fetch a context that the client wants to look into.
    async fn open(&self, build: &str, graph: Graph) -> Result<Message> {
        let solve = self.entry(build);
        let control = solve.wait(|| solve.request.borrow().clone()).await;
        let session = match graph.source.over_ssh() {
            true => Some(Session::open(&self.base, &control.session).await?),
            false => None,
        };
        let remote = self
            .download(
                session.as_ref(),
                &graph.source,
                &Files::Undecided,
                graph.keep_git,
            )
            .await?;
        let mut opened = self.opened.borrow_mut();
        opened.push(Some((graph, Rc::new(remote))));
        let reference = format!("{OPENED}{}", opened.len() - 1);
        let reference = Message::default().bytes(1, reference.as_bytes());
        let result = Message::default().message(3, &reference);
        Ok(Message::default().message(3, &result))
    }

    /// One file of such a context, with its path.
    fn read(&self, input: &[u8]) -> Result<(String, String)> {
        let (mut reference, mut path) = (String::new(), String::new());
        fields(input, |number, value| {
            match number {
                1 => reference = value.text()?,
                2 => path = value.text()?,
                _ => bail!("Bolt only reads whole files of a build context"),
            }
            Ok(())
        })?;
        let remote = reference
            .strip_prefix(OPENED)
            .and_then(|index| index.parse::<usize>().ok())
            .and_then(|index| self.opened.borrow().get(index)?.clone())
            .context("Bolt only reads files of a build context before its build")?
            .1;
        let text = remote.file(&path)?;
        // Clients look for these words.
        let text = text.with_context(|| format!("{path}: no such file or directory"))?;
        Ok((path, text))
    }

    async fn build(&self, build: &str, input: &[u8]) -> Result<Message, Failure> {
        let solve = self.entry(build);
        let control = solve.wait(|| solve.request.borrow().clone()).await;
        let mut progress = Progress::new(&solve);
        let built = async {
            let frontend = Frontend::parse(input)?;
            let mut options = frontend.options()?;
            let query = frontend.query();
            ensure!(
                query.is_none() || options.remote.is_none(),
                "Buildx metadata needs a local Dockerfile context"
            );
            let exported = match control.output()? {
                Output::Image(tags) => {
                    options.tags = tags;
                    None
                }
                Output::Files { archive } => {
                    options.output = Some(session::scratch(&self.base, "export")?);
                    Some(archive)
                }
            };
            let session = Session::open(&self.base, &control.session).await?;
            progress.start("[internal] load build definition");
            let remote = self.fetch(&session, &options, frontend.separate()).await?;
            let file = &options.dockerfile;
            let (text, ignore) = match &remote {
                Some(remote) if !frontend.separate() => (remote.text()?, None),
                _ => {
                    let text = session.file("dockerfile", file, MAX_TEXT).await?;
                    let text =
                        text.with_context(|| format!("cannot locate the Dockerfile {file:?}"))?;
                    if let Some(query) = query {
                        // A metadata-only solve has no reference or exported image.
                        let result = query.metadata(&text, &options)?;
                        return Ok((None, Some(result)));
                    }
                    let own = format!("{file}.dockerignore");
                    let mut ignore = session.file("dockerfile", &own, MAX_TEXT).await?;
                    if ignore.is_none() && remote.is_none() {
                        let usual = session.file("context", ".dockerignore", MAX_TEXT).await?;
                        ignore = Some(usual.unwrap_or_default());
                    }
                    (text, ignore)
                }
            };
            let wants = classic::wants(&text, &options)?;
            let answers = session.answers(&wants.secrets, &wants.registries).await?;
            options.secrets = answers.secrets;
            options.credentials = answers.credentials;
            let agents = Agents::open(&self.base, &session, &wants.agents).await?;
            options.ssh = agents.sockets.clone();
            let excluded = classic::patterns(ignore.as_deref().unwrap_or_default())?;
            if remote.is_none() || frontend.separate() {
                options.files = Some((text, ignore));
            }
            let context = match &remote {
                Some(remote) => Main::Remote(remote),
                None => Main::Local(&excluded),
            };
            let id = self.run(&session, &options, context, &mut progress).await?;
            let (Some(archive), Some(mut files)) = (exported, options.output) else {
                return Ok((Some(id), None));
            };
            progress.start("exporting to client");
            files.rewind()?;
            match archive {
                true => session.export_archive(&files).await?,
                false => session.export_files(&files).await?,
            }
            Ok((None, None))
        }
        .await;
        match built {
            Ok((id, metadata)) => {
                progress.close(None);
                *solve.image.borrow_mut() = id;
                if let Some(result) = metadata {
                    return Ok(Message::default().message(3, &result));
                }
                // The client passes this reference back, and nothing else.
                let reference = Message::default().bytes(1, b"bolt");
                let result = Message::default().message(3, &reference);
                Ok(Message::default().message(3, &result))
            }
            Err(error) => {
                let failure = failure(&error);
                progress.close(Some(&failure.1));
                Err(failure)
            }
        }
    }

    /// Receive the contexts and build them in a process of its own.
    async fn run(
        &self,
        session: &Session,
        options: &Options,
        context: Main<'_>,
        progress: &mut Progress<'_>,
    ) -> Result<String> {
        progress.start("[internal] load build context");
        let (mut senders, mut parts) = (Vec::new(), Vec::new());
        let (main, remote) = match context {
            Main::Remote(remote) => (None, Some(remote)),
            Main::Local(excluded) => {
                let (sender, part) = self.part(session, session::MAIN, excluded).await?;
                senders.push(sender);
                (Some(part), None)
            }
        };
        let mut fetched = Vec::new();
        for (index, address) in &options.wanted {
            let source = Source::address(address)?;
            let keep = options.keeps_git();
            let context = self
                .download(Some(session), &source, &Files::Any, keep)
                .await?;
            fetched.push((*index, context));
        }
        for (index, (_, source)) in options.contexts.iter().enumerate() {
            let Named::Directory(place) = source else {
                continue;
            };
            if let Some((_, context)) = fetched.iter().find(|(at, _)| *at == index) {
                parts.push(Extra::Remote(context));
                continue;
            }
            let place = place.to_str().context("invalid name of a context")?;
            let rules = session.file(place, ".dockerignore", MAX_TEXT).await?;
            let excluded = classic::patterns(&rules.unwrap_or_default())?;
            let (sender, part) = self.part(session, place, &excluded).await?;
            senders.push(sender);
            parts.push(Extra::Local(part));
        }
        let (output, writer) = UnixStream::pair()?;
        // Dropping the worker stops the build, so nothing happens on these.
        let (_open, watched) = UnixStream::pair()?;
        let mut worker = vec![Worker::start(0, || {
            let mut build = match (main, remote) {
                (None, Some(remote)) => Build::fetched(&self.base, options, remote)?,
                (Some(main), _) => match main.shared {
                    Some(shared) => {
                        Build::update(&self.base, options, shared, &main.update, &main.files)?
                    }
                    None => Build::receive(&self.base, options, &main.files, false)?,
                },
                (None, None) => bail!("missing build context"),
            };
            for part in parts {
                match part {
                    Extra::Local(part) => build.add(part.shared, &part.update, &part.files)?,
                    Extra::Remote(context) => build.add_fetched(context)?,
                }
            }
            build.run(&watched, |bytes| (&writer).write_all(bytes).is_ok())
        })?];
        drop((watched, writer));
        let mut output = nonblocking(output)?;
        let mut open = Vec::new();
        let mut sent = Ok(());
        // The build receives them one after the other, too.
        for (listing, skip, files) in senders {
            let mut files = nonblocking(files)?;
            sent = listing.send(&skip, &mut files).await.map(drop);
            open.push(files);
            if sent.is_err() {
                break;
            }
        }
        if let Err(error) = sent {
            // The build's own error says more than a closed socket.
            let mut byte = [0];
            let ended = tokio::time::timeout(Duration::from_millis(100), output.read(&mut byte));
            if matches!(ended.await, Ok(Ok(0))) {
                build::wait_any::<String>(&mut worker)?;
            }
            return Err(error);
        }
        let mut buffer = [0; 16384];
        loop {
            match output.read(&mut buffer).await? {
                0 => break,
                count => progress.output(&buffer[..count]),
            }
        }
        // Its output is closed, so the result is there or moments away.
        let built = build::wait_any(&mut worker)?.1;
        drop(open);
        Ok(built)
    }

    /// Get the main context from its address, if it has one. Everything else
    /// waits for that.
    async fn fetch(
        &self,
        session: &Session,
        options: &Options,
        separate: bool,
    ) -> Result<Option<Remote>> {
        let Some(address) = &options.remote else {
            return Ok(None);
        };
        let files = match separate {
            true => Files::Any,
            false => Files::named(&options.dockerfile),
        };
        // What the client reads from its standard input has an address too.
        match address
            .strip_prefix(UPLOADS)
            .filter(|path| path.starts_with('/'))
        {
            Some(path) => {
                let archive = session.upload(&self.base, path).await?;
                Remote::stored(&self.base, archive, &files).map(Some)
            }
            None => {
                let wanted = Graph {
                    source: Source::address(address)?,
                    keep_git: options.keeps_git(),
                };
                if let Some(remote) = self.taken(&wanted) {
                    remote.choose(&files)?;
                    return Ok(Some(remote));
                }
                self.download(Some(session), &wanted.source, &files, wanted.keep_git)
                    .await
                    .map(Some)
            }
        }
    }

    /// The same context, if the client has opened it already.
    fn taken(&self, wanted: &Graph) -> Option<Remote> {
        let mut opened = self.opened.borrow_mut();
        let found = opened
            .iter_mut()
            .find(|entry| entry.as_ref().is_some_and(|(graph, _)| graph == wanted))?;
        Rc::into_inner(found.take()?.1)
    }

    /// The client can cancel this like any other part of the build.
    async fn download(
        &self,
        session: Option<&Session>,
        source: &Source,
        files: &Files,
        keep_git: bool,
    ) -> Result<Remote> {
        let lent = match session.filter(|_| source.over_ssh()) {
            Some(session) => {
                let wanted = [classic::GIT_AGENT.to_owned()];
                Some(Agents::open(&self.base, session, &wanted).await?)
            }
            None => None,
        };
        let sockets = lent.as_ref().and_then(|agents| agents.sockets.first());
        let agent = sockets.map(|(_, path)| path.as_path());
        let (remote, worker) = Remote::start(&self.base, source, files, keep_git, agent)?;
        while !worker.ended() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        build::wait_any::<()>(&mut vec![worker])?;
        Ok(remote)
    }

    /// One directory of the client: what this process sends, and what the
    /// build gets.
    async fn part(
        &self,
        session: &Session,
        place: &str,
        excluded: &[String],
    ) -> Result<(Sender, Part)> {
        let listing = session.list(place, excluded).await?;
        // Files that an earlier build sent are still there.
        let shared = Shared::open(&self.base, &listing.project(session))?;
        let update = Update::new(shared.as_ref(), listing.records());
        let skip = update.same.clone();
        let (sender, files) = UnixStream::pair()?;
        let part = Part {
            shared,
            update,
            files,
        };
        Ok(((listing, skip, sender), part))
    }
}

/// Where the main context comes from.
enum Main<'a> {
    /// The client, without the files that these patterns exclude.
    Local(&'a [String]),
    Remote(&'a Remote),
}

enum Extra<'a> {
    Local(Part),
    Remote(&'a Remote),
}

/// A directory, which of its files are known, and where the others go.
type Sender = (Listing, Vec<bool>, UnixStream);

struct Part {
    shared: Option<Shared>,
    update: Update,
    files: UnixStream,
}

fn nonblocking(stream: UnixStream) -> Result<tokio::net::UnixStream> {
    stream.set_nonblocking(true)?;
    Ok(tokio::net::UnixStream::from_std(stream)?)
}

fn worker() -> Message {
    let native = Platform::native();
    let platform = Message::default()
        .bytes(1, native.architecture.as_bytes())
        .bytes(2, b"linux");
    Message::default()
        .bytes(1, b"bolt")
        .entry(2, "org.mobyproject.buildkit.worker.executor", b"bolt")
        .message(3, &platform)
}

/// Clients leave out what is not listed, or report it themselves.
fn capabilities() -> Message {
    let list = |message: Message, field: u64, names: &[&str]| {
        names.iter().fold(message, |message, name| {
            let capability = Message::default().bytes(1, name.as_bytes()).number(2, 1);
            message.message(field, &capability)
        })
    };
    let message = list(
        Message::default(),
        1,
        &[
            "solve.base",
            "solve.inlinereturn",
            "return",
            "returnmap",
            "proto.refarray",
            "reference.output",
            "gateway.solve.metadata",
            "statfile",
            "readfile",
        ],
    );
    let message = list(
        message,
        2,
        &[
            "constraints",
            "platform",
            "meta.description",
            "source.local",
            // Only as a build context.
            "source.http",
            "source.git",
            "source.git.fullurl",
            "source.git.keepgitdir",
            "source.git.knownsshhosts",
            "source.git.mountsshsock",
            "file.base",
        ],
    );
    message.message(3, &worker())
}

/// The outer request: where files come from and where the image goes.
#[derive(Default)]
struct Control {
    id: String,
    session: String,
    exporters: Vec<(String, BTreeMap<String, String>)>,
    unsupported: Option<&'static str>,
}

impl Control {
    fn parse(input: &[u8]) -> Result<Self> {
        let mut control = Self::default();
        let mut old = (String::new(), BTreeMap::new());
        fields(input, |number, value| {
            match number {
                1 => control.id = value.text()?,
                2 => control.unsupported = Some("a build graph from the client"),
                3 => old.0 = value.text()?,
                4 => entry(value.bytes()?, &mut old.1)?,
                5 => control.session = value.text()?,
                6 if !value.bytes()?.is_empty() => {
                    control.unsupported = Some("a build without the client's frontend");
                }
                8 => fields(value.bytes()?, |number, _| {
                    // Reading another cache is only an offer. Writing one is
                    // something that the user expects to find.
                    if matches!(number, 1 | 4) {
                        control.unsupported = Some("--cache-to");
                    }
                    Ok(())
                })?,
                9 => control.unsupported = Some("--allow"),
                10 => control.unsupported = Some("sources from a build graph"),
                // Building without the checks would look like passing them.
                12 | 15 => control.unsupported = Some("source policies"),
                13 => {
                    let mut exporter = (String::new(), BTreeMap::new());
                    fields(value.bytes()?, |number, value| {
                        match number {
                            1 => exporter.0 = value.text()?,
                            2 => entry(value.bytes()?, &mut exporter.1)?,
                            _ => {}
                        }
                        Ok(())
                    })?;
                    control.exporters.push(exporter);
                }
                // The frontend's options, which arrive with the inner call,
                // what history shows, and how the client takes an export.
                7 | 11 | 14 | 16 => {}
                _ => control.unsupported = Some("an option of this client"),
            }
            Ok(())
        })?;
        if control.exporters.is_empty() && !old.0.is_empty() {
            control.exporters.push(old);
        }
        ensure!(!control.id.is_empty(), "a build needs a reference");
        Ok(control)
    }

    fn check(&self) -> Result<()> {
        if let Some(what) = self.unsupported {
            bail!("Bolt's build engine does not support {what}");
        }
        self.output().map(drop)
    }

    fn output(&self) -> Result<Output> {
        if let [(kind @ ("local" | "tar"), options)] = self
            .exporters
            .iter()
            .map(|(kind, options)| (kind.as_str(), options))
            .collect::<Vec<_>>()[..]
        {
            if let Some(option) = options.keys().next() {
                bail!("Bolt's build engine does not support the output option {option}");
            }
            return Ok(Output::Files {
                archive: kind == "tar",
            });
        }
        let mut tags = Vec::new();
        for (kind, options) in &self.exporters {
            ensure!(
                kind == "moby",
                "Bolt's build engine does not support --output type={kind}"
            );
            for (option, value) in options {
                match option.as_str() {
                    "name" => {
                        for tag in value.split(',').filter(|tag| !tag.is_empty()) {
                            name::validate_new(tag)?;
                            tags.push(tag.to_owned());
                        }
                    }
                    "prefer-image-digest" => {}
                    "push" if value == "false" => {}
                    _ => bail!("Bolt's build engine does not support the output option {option}"),
                }
            }
        }
        Ok(Output::Image(tags))
    }
}

#[derive(Debug, PartialEq)]
enum Output {
    /// The local store, under these names.
    Image(Vec<String>),
    /// The client gets the files of the last stage, one by one or as a tar
    /// archive, and the store gets no image.
    Files { archive: bool },
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum Query {
    Targets,
    Outline,
}

impl Query {
    /// BuildKit gateway Result.metadata, without a filesystem reference.
    fn metadata(self, text: &str, options: &Options) -> Result<Message> {
        let (json, table) = match self {
            Self::Targets => classic::targets(text)?,
            Self::Outline => classic::outline(text, options)?,
        };
        Ok(Message::default()
            .entry(10, "version", b"1.0.0")
            .entry(10, "result.json", json.as_bytes())
            .entry(10, "result.txt", table.as_bytes()))
    }
}

/// The inner request: the options of `docker build`.
struct Frontend(BTreeMap<String, String>);

impl Frontend {
    /// Set if there is no frontend, only a graph from the client.
    fn graph(input: &[u8]) -> Result<Option<Graph>> {
        let (mut graph, mut frontend) = (None, false);
        fields(input, |number, value| {
            match number {
                1 => graph = Some(value.bytes()?.to_vec()),
                2 => frontend = !value.bytes()?.is_empty(),
                _ => {}
            }
            Ok(())
        })?;
        match graph {
            Some(graph) if !frontend => Graph::parse(&graph).map(Some),
            _ => Ok(None),
        }
    }

    fn parse(input: &[u8]) -> Result<Self> {
        let mut options = BTreeMap::new();
        let mut frontend = String::new();
        fields(input, |number, value| {
            match number {
                1 | 13 => bail!("Bolt's build engine does not run build graphs"),
                2 => frontend = value.text()?,
                3 => entry(value.bytes()?, &mut options)?,
                15 => bail!("Bolt's build engine does not support source policies"),
                _ => {}
            }
            Ok(())
        })?;
        ensure!(
            frontend == "dockerfile.v0",
            "Bolt's build engine does not support the frontend {frontend:?}"
        );
        Ok(Self(options))
    }

    fn query(&self) -> Option<Query> {
        match self.0.get("requestid")?.as_str() {
            "frontend.targets" => Some(Query::Targets),
            "frontend.outline" => Some(Query::Outline),
            _ => None,
        }
    }

    /// The Dockerfile comes from the client, and the context does not.
    fn separate(&self) -> bool {
        self.0
            .get("dockerfilekey")
            .is_some_and(|key| key == "dockerfile")
    }

    fn options(&self) -> Result<Options> {
        let mut options = Options {
            dockerfile: "Dockerfile".into(),
            ..Options::default()
        };
        for (name, value) in &self.0 {
            match name.as_str() {
                "filename" => options.dockerfile = value.clone(),
                "target" => options.target = Some(value.clone()),
                "context" => options.remote = Some(value.clone()),
                "dockerfilekey" if value == "dockerfile" => {}
                // Buildx sends either --no-cache or a comma-separated list
                // of aliases from --no-cache-filter in this same attribute.
                "no-cache" if value.is_empty() => options.no_cache = true,
                "no-cache" => {
                    options
                        .no_cache_filter
                        .add(value)
                        .context("--no-cache-filter")?;
                }
                "image-resolve-mode" => match value.as_str() {
                    "local" | "default" | "" => {}
                    "pull" => options.pull = true,
                    _ => bail!("unknown image resolve mode {value:?}"),
                },
                "platform" => options.platform = Some(build::platform(value)?),
                "force-network-mode" => match value.as_str() {
                    "none" => options.offline = true,
                    "" | "default" | "sandbox" => {}
                    _ => bail!("Bolt's build engine does not support --network {value}"),
                },
                "add-hosts" => options.hosts = build::hosts(value)?,
                "requestid" if self.query().is_some() => {}
                // What this build asks of the frontend.
                "frontend.caps" => {
                    for wanted in value.split(',') {
                        let capability = wanted.strip_suffix("+forward").unwrap_or(wanted);
                        ensure!(
                            capability == CONTEXTS
                                || (capability == SUBREQUESTS && self.query().is_some()),
                            "Bolt's build engine does not support {wanted}"
                        );
                    }
                }
                // Names a directory for the cache. Bolt looks at its files.
                _ if name.starts_with("sharedkey:localdir:") => {}
                // Buildx automatically describes Git checkouts. These are
                // provenance hints, never local paths for Bolt to open.
                "vcs:source" | "vcs:revision" => {}
                _ if name
                    .strip_prefix("vcs:localdir:")
                    .is_some_and(|key| !key.is_empty()) => {}
                _ if name.starts_with("context:") => {
                    let name = &name["context:".len()..];
                    let source = match value.strip_prefix("local:") {
                        Some(place) => Named::Directory(place.into()),
                        None if matches!(
                            Source::parse(value),
                            Some(Source::File(_) | Source::Repository(_))
                        ) =>
                        {
                            options.wanted.push((options.contexts.len(), value.clone()));
                            Named::Directory(PathBuf::new())
                        }
                        None => build::context(name, value)?
                            .with_context(|| format!("invalid build context {name}={value}"))?,
                    };
                    options.contexts.push((name.into(), source));
                }
                // A hint about the cache. The local one is always used.
                "cache-imports" | "cache-from" => {}
                // The image store has no place for attestations.
                _ if name.starts_with("attest:") => {}
                _ => {
                    if let Some(argument) = name.strip_prefix("build-arg:") {
                        options.args.push((argument.into(), value.clone()));
                    } else if let Some(label) = name.strip_prefix("label:") {
                        options.labels.push((label.into(), value.clone()));
                    } else {
                        bail!("Bolt's build engine does not support the option {name}={value}");
                    }
                }
            }
        }
        Ok(options)
    }
}

/// Turns the engine's output into the steps that Docker shows.
struct Progress<'a> {
    solve: &'a Solve,
    count: u32,
    step: Option<Step>,
    partial: Vec<u8>,
}

struct Step {
    digest: String,
    name: String,
    started: Message,
}

fn now() -> Message {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Message::default()
        .number(1, now.as_secs())
        .number(2, now.subsec_nanos().into())
}

/// `[stage 2/5] RUN make`, and not a line that a command has printed.
fn title(line: &str) -> Option<(&str, bool)> {
    let (text, cached) = match line.strip_prefix("CACHED ") {
        Some(text) => (text, true),
        None => (line, false),
    };
    let (label, _) = text.strip_prefix('[')?.split_once("] ")?;
    let (_, position) = label.rsplit_once(' ')?;
    let (at, count) = position.split_once('/')?;
    let number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    (number(at) && number(count)).then_some((text, cached))
}

impl<'a> Progress<'a> {
    fn new(solve: &'a Solve) -> Self {
        Self {
            solve,
            count: 0,
            step: None,
            partial: Vec::new(),
        }
    }

    fn vertex(&self, step: &Step, cached: bool, done: bool, error: &str) {
        let mut vertex = Message::default()
            .bytes(1, step.digest.as_bytes())
            .bytes(3, step.name.as_bytes())
            .number(4, cached.into())
            .message(5, &step.started);
        if done {
            vertex = vertex.message(6, &now());
        }
        let vertex = vertex.bytes(7, error.as_bytes());
        self.solve.update(Message::default().message(1, &vertex));
    }

    fn finish(&mut self, error: &str) {
        if let Some(step) = self.step.take() {
            self.vertex(&step, false, true, error);
        }
    }

    fn start(&mut self, name: &str) {
        self.finish("");
        let step = self.step(name);
        self.vertex(&step, false, false, "");
        self.step = Some(step);
    }

    fn step(&mut self, name: &str) -> Step {
        self.count += 1;
        Step {
            digest: format!("sha256:{:064x}", self.count),
            name: name.to_owned(),
            started: now(),
        }
    }

    fn output(&mut self, bytes: &[u8]) {
        self.partial.extend_from_slice(bytes);
        let end = match self.partial.iter().rposition(|byte| *byte == b'\n') {
            Some(end) => end + 1,
            None if self.partial.len() > MAX_LINE => self.partial.len(),
            None => return,
        };
        let lines: Vec<u8> = self.partial.drain(..end).collect();
        for line in lines.split_inclusive(|byte| *byte == b'\n') {
            let text = String::from_utf8_lossy(line);
            match title(text.trim_end()) {
                Some((name, true)) => {
                    self.finish("");
                    let step = self.step(name);
                    self.vertex(&step, true, true, "");
                }
                Some((name, false)) => self.start(name),
                None => self.log(line),
            }
        }
    }

    fn log(&mut self, line: &[u8]) {
        if self.step.is_none() {
            self.start("[internal] build");
        }
        let Some(step) = &self.step else { return };
        let log = Message::default()
            .bytes(1, step.digest.as_bytes())
            .message(2, &now())
            .number(3, 2)
            .bytes(4, line);
        self.solve.update(Message::default().message(3, &log));
    }

    fn close(&mut self, error: Option<&str>) {
        let rest = std::mem::take(&mut self.partial);
        if !rest.is_empty() {
            self.log(&rest);
        }
        self.finish(error.unwrap_or_default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(message: &Message) -> Vec<u8> {
        message.framed()[5..].to_vec()
    }

    #[test]
    fn clients_that_leave_are_no_error() {
        let base = Path::new("/nowhere");
        for unused in [true, false] {
            let (stream, client) = UnixStream::pair().unwrap();
            if unused {
                // The client reads the answer, and then never says anything.
                client.shutdown(std::net::Shutdown::Write).unwrap();
            } else {
                drop(client);
            }
            let error = talk(base, stream, None).unwrap_err();
            assert!(has_left(&error), "{error:#}");
        }
        let (stream, _client) = UnixStream::pair().unwrap();
        let error = talk(base, stream, Some(("../x", ""))).unwrap_err();
        assert!(!has_left(&error), "{error:#}");
    }

    #[test]
    fn docker_options_reach_the_engine_without_provenance_hints() {
        let parse = |options: &[(&str, &str)]| {
            let message = options.iter().fold(
                Message::default().bytes(2, b"dockerfile.v0"),
                |message, (name, value)| message.entry(3, name, value.as_bytes()),
            );
            Frontend::parse(&request(&message))?.options()
        };
        let options = parse(&[
            ("filename", "x.Dockerfile"),
            ("vcs:source", "https://example.com/repo.git"),
            ("vcs:revision", "abc-dirty"),
            ("vcs:localdir:context", "."),
            ("vcs:localdir:dockerfile", "subdir"),
            ("vcs:localdir:docs", "../../unused"),
            ("build-arg:V", "7"),
            ("label:a", "b"),
            ("image-resolve-mode", "pull"),
            ("no-cache", ""),
            ("attest:provenance", "mode=min,inline-only=true"),
            ("force-network-mode", "none"),
            ("add-hosts", "a=1.2.3.4,b=::1"),
            ("context:docs", "local:docs"),
            ("sharedkey:localdir:docs", "docs:1b6c3f30"),
            ("frontend.caps", "moby.buildkit.frontend.contexts+forward"),
            ("context:alpine", "docker-image://alpine:3.22"),
            ("context:other", "https://example.com/x.git"),
            ("context", "https://example.com/c.tar"),
            ("dockerfilekey", "dockerfile"),
        ])
        .unwrap();
        assert_eq!(options.dockerfile, "x.Dockerfile");
        assert_eq!(options.args, [("V".into(), "7".into())]);
        assert_eq!(options.labels, [("a".into(), "b".into())]);
        assert_eq!(options.hosts.len(), 2);
        assert_eq!(options.contexts.len(), 3);
        let other = (2, "https://example.com/x.git".to_owned());
        assert_eq!(options.wanted, [other]);
        let address = "https://example.com/c.tar";
        assert_eq!(options.remote.as_deref(), Some(address));
        assert!(options.pull && options.no_cache && options.offline);
        for bad in [
            ("vcs:localdir:", "."),
            ("vcs:unknown", "x"),
            ("context:other", "oci-layout://x"),
            ("no-cache", "test,,release"),
            ("no-cache", "--pull"),
            ("force-network-mode", "host"),
            ("add-hosts", "a=host-gateway"),
            ("requestid", "frontend.lint"),
            ("frontend.caps", "moby.buildkit.frontend.subrequests"),
            ("platform", "windows/amd64"),
        ] {
            assert!(parse(&[bad]).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn buildx_targets_returns_metadata_without_a_build_reference() {
        let frontend = |id: &str| {
            let message = Message::default()
                .bytes(2, b"dockerfile.v0")
                .entry(
                    3,
                    "frontend.caps",
                    b"moby.buildkit.frontend.subrequests+forward",
                )
                .entry(3, "requestid", id.as_bytes());
            Frontend::parse(&request(&message)).unwrap()
        };
        let listing = frontend("frontend.targets");
        assert_eq!(listing.query(), Some(Query::Targets));
        assert!(listing.options().is_ok());
        let outline = frontend("frontend.outline");
        assert_eq!(outline.query(), Some(Query::Outline));
        let options = outline.options().unwrap();
        let response = Query::Outline
            .metadata("FROM scratch AS test\nARG FORMAT=json\n", &options)
            .unwrap();
        let mut reply = BTreeMap::new();
        fields(&request(&response), |number, value| {
            assert_eq!(number, 10);
            entry(value.bytes()?, &mut reply)
        })
        .unwrap();
        assert_eq!(reply["version"], "1.0.0");
        assert!(reply["result.txt"].contains("BUILD ARG"));
        let result: serde_json::Value = serde_json::from_str(&reply["result.json"]).unwrap();
        assert_eq!(result["name"], "test");
        assert_eq!(result["args"][0]["value"], "json");
        for name in ["frontend.lint", "frontend.outline.extra", "unrecognized"] {
            assert!(frontend(name).options().is_err());
        }
        let file = "# compile Build the tools\nFROM --platform=$BUILDPLATFORM demo AS compile\n\
                    RUN <<EOF\nFROM ignored AS fake\nEOF\n\
                    # package discarded\n\nFROM scratch AS package\n";
        let target_metadata = |text: &str| Query::Targets.metadata(text, &options);
        let message = target_metadata(file).unwrap();
        let mut metadata = BTreeMap::new();
        fields(&request(&message), |number, value| {
            assert_eq!(number, 10);
            entry(value.bytes()?, &mut metadata)
        })
        .unwrap();
        assert_eq!(metadata["version"], "1.0.0");
        assert!(metadata["result.txt"].contains("package (default)"));
        let result: serde_json::Value = serde_json::from_str(&metadata["result.json"]).unwrap();
        assert_eq!(result["sources"], json!([]));
        let targets = result["targets"].as_array().unwrap();
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0]["name"], "compile");
        assert_eq!(targets[0]["description"], "Build the tools");
        assert_eq!(targets[0]["platform"], "$BUILDPLATFORM");
        assert_eq!(targets[0]["default"], false);
        assert_eq!(targets[1]["base"], "scratch");
        assert_eq!(targets[1]["description"], "");
        assert_eq!(targets[1]["default"], true);
        assert!(classic::targets("FROM scratch\n")
            .unwrap()
            .1
            .contains("(default)"));
        assert!(target_metadata("# syntax=example.com/custom\nFROM scratch\n").is_err());
        assert!(target_metadata("ARG X\n").is_err());
    }

    #[test]
    fn buildx_cache_filters_apply_to_named_stages_only() {
        let parse = |value: Option<&str>| {
            let mut message = Message::default().bytes(2, b"dockerfile.v0");
            if let Some(value) = value {
                message = message.entry(3, "no-cache", value.as_bytes());
            }
            Frontend::parse(&request(&message))
                .unwrap()
                .options()
                .unwrap()
        };
        let filtered = parse(Some("Test,pack-age,test"));
        assert!(filtered.skip_cache(Some("test")));
        assert!(filtered.skip_cache(Some("pack-age")));
        assert!(!filtered.skip_cache(Some("testing")));
        assert!(!filtered.skip_cache(None));
        for name in [None, Some("test")] {
            assert!(!parse(None).skip_cache(name));
            assert!(parse(Some("")).skip_cache(name));
        }
    }

    #[test]
    fn images_stay_here_and_files_go_to_the_client() {
        let exporter = |kind: &str, options: &[(&str, &str)]| {
            let exporter = options.iter().fold(
                Message::default().bytes(1, kind.as_bytes()),
                |message, (name, value)| message.entry(2, name, value.as_bytes()),
            );
            let message = Message::default()
                .bytes(1, b"id")
                .bytes(5, b"session")
                .message(13, &exporter);
            Control::parse(&request(&message)).unwrap().output()
        };
        assert_eq!(
            exporter("moby", &[("name", "a:1,b")]).unwrap(),
            Output::Image(vec!["a:1".into(), "b".into()])
        );
        assert!(exporter("moby", &[("name", "Not A Name")]).is_err());
        assert!(exporter("moby", &[("push", "true")]).is_err());
        for (kind, archive) in [("tar", true), ("local", false)] {
            assert_eq!(exporter(kind, &[]).unwrap(), Output::Files { archive });
            assert!(exporter(kind, &[("mode", "delete")]).is_err());
        }
        assert!(exporter("oci", &[]).is_err());
        // Source policies, the proxy network, and what future clients add.
        for (field, refused) in [(11, false), (14, false), (15, true), (17, true), (99, true)] {
            let message = Message::default().bytes(1, b"id").number(field, 1);
            let checked = Control::parse(&request(&message)).unwrap().check();
            assert_eq!(checked.is_err(), refused, "field {field}");
        }
    }

    #[test]
    fn steps_and_their_output_are_told_apart() {
        let cached = title("CACHED [stage-0 1/2] COPY a b");
        assert_eq!(cached, Some(("[stage-0 1/2] COPY a b", true)));
        assert_eq!(title("[a 2/2] RUN x"), Some(("[a 2/2] RUN x", false)));
        for line in ["hello", "[1/2] x", "[a b/c] x", "[a 1/2]x", "CACHED x"] {
            assert_eq!(title(line), None, "{line}");
        }
        assert_eq!(encoded("a%\n\u{e9}"), "a%25%0A%C3%A9");
    }
}
