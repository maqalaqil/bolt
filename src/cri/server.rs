//! The gRPC server on the CRI socket. One thread runs every connection;
//! store and engine work runs on blocking threads, so a pull or a stop never
//! holds up a status.
use super::{containers, engine::Engine, images, logs, pods, proto};
use crate::api::grpc::wire::{send, Incoming, Message};
use anyhow::{bail, Context, Result};
use bytes::Bytes;
use h2::{server::SendResponse, RecvStream};
use std::{
    fmt::Write as _,
    fs::{self, DirBuilder},
    io,
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
        net::UnixStream as StdStream,
    },
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

const OK: u32 = 0;
const UNKNOWN: u32 = 2;
const UNIMPLEMENTED: u32 = 12;

struct Server {
    base: PathBuf,
    sizes: images::Sizes,
    engine: Engine,
    logs: Arc<logs::Copies>,
}

/// Copy the output of containers that run already, after a restart.
fn resume(server: &Server) {
    let all = match server.engine.all("container") {
        Ok(all) => all,
        Err(e) => {
            eprintln!("bolt node: the engine is not reachable yet: {e:#}");
            return;
        }
    };
    for details in all {
        let path = super::engine::label(&details, super::engine::LOG);
        let running = details["State"]["Running"].as_bool() == Some(true);
        if let (Some(id), true, false) = (details["Id"].as_str(), running, path.is_empty()) {
            if let Err(e) = server.logs.follow(id, Path::new(path)) {
                eprintln!("bolt node: copying the output of {id}: {e:#}");
            }
        }
    }
}

type Failure = (u32, String);

fn failed(error: anyhow::Error) -> Failure {
    (UNKNOWN, format!("{error:#}"))
}

/// Only the owner may reach the runtime: whoever can connect controls every
/// pod. The folder must be the owner's and closed to others, as for the API
/// socket, and a socket of another user is never replaced.
fn private_folder(folder: &Path, meta: &fs::Metadata, uid: u32) -> Result<()> {
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        bail!(
            "{} must be a folder of your own that others cannot open (chmod 700)",
            folder.display()
        );
    }
    Ok(())
}

fn own_socket(socket: &Path, meta: &fs::Metadata, uid: u32) -> Result<()> {
    if meta.uid() != uid {
        bail!("{} belongs to another user", socket.display());
    }
    Ok(())
}

/// Refuse to take over a socket that another runtime still serves.
fn claim(socket: &Path) -> Result<tokio::net::UnixListener> {
    // SAFETY: geteuid has no arguments or failure mode.
    let uid = unsafe { libc::geteuid() };
    let folder = socket
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .context("the socket needs a folder")?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    private_folder(folder, &fs::symlink_metadata(folder)?, uid)?;
    match fs::symlink_metadata(socket) {
        Ok(meta) if meta.file_type().is_socket() => {
            own_socket(socket, &meta, uid)?;
            if StdStream::connect(socket).is_ok() {
                bail!("{} is in use by another server", socket.display());
            }
            fs::remove_file(socket)?;
        }
        Ok(_) => bail!("{} exists and is not a socket", socket.display()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let listener = std::os::unix::net::UnixListener::bind(socket)
        .with_context(|| format!("listening on {}", socket.display()))?;
    fs::set_permissions(socket, fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    Ok(tokio::net::UnixListener::from_std(listener)?)
}

pub(super) fn serve(base: &Path, socket: &Path, engine: &Path) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()?;
    let server = Arc::new(Server {
        base: base.to_owned(),
        sizes: images::Sizes::default(),
        engine: Engine::new(engine),
        logs: logs::Copies::new(engine),
    });
    tokio::task::LocalSet::new().block_on(&runtime, async {
        let listener = claim(socket)?;
        resume(&server);
        eprintln!(
            "bolt node: serving the container runtime on unix://{}",
            socket.display()
        );
        loop {
            let (stream, _) = listener.accept().await?;
            tokio::task::spawn_local(connection(server.clone(), stream));
        }
    })
}

async fn connection(server: Arc<Server>, stream: tokio::net::UnixStream) {
    let Ok(mut connection) = h2::server::Builder::new()
        .max_concurrent_streams(250)
        .handshake::<_, Bytes>(stream)
        .await
    else {
        return;
    };
    while let Some(Ok((request, respond))) = connection.accept().await {
        tokio::task::spawn_local(answer(server.clone(), request, respond));
    }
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

async fn answer(
    server: Arc<Server>,
    request: http::Request<RecvStream>,
    mut respond: SendResponse<Bytes>,
) {
    let (head, body) = request.into_parts();
    // A client that has gone away needs no answer.
    let _ = async {
        let response = http::Response::builder()
            .header("content-type", "application/grpc")
            .body(())?;
        let mut stream = respond.send_response(response, false)?;
        let (code, text) = match Incoming::new(body).next().await {
            Ok(input) => {
                let input = input.unwrap_or_default();
                match method(server, head.uri.path(), input).await {
                    Ok(reply) => {
                        send(&mut stream, &reply).await?;
                        (OK, String::new())
                    }
                    Err(failure) => failure,
                }
            }
            Err(error) => failed(error),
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

/// Run store work away from the thread that serves every connection.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T, Failure> {
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result.map_err(failed),
        Err(e) => Err((UNKNOWN, format!("internal error: {e}"))),
    }
}

async fn method(server: Arc<Server>, path: &str, input: Bytes) -> Result<Message, Failure> {
    let Some((service, name)) = path
        .strip_prefix("/runtime.v1.")
        .and_then(|rest| rest.split_once('/'))
    else {
        return Err((UNIMPLEMENTED, format!("unknown method {path}")));
    };
    let name = name.to_owned();
    match (service, name.as_str()) {
        ("RuntimeService", "Version") => Ok(proto::version()),
        ("RuntimeService", "Status") => {
            blocking(move || Ok(proto::status(server.engine.ping().is_ok()))).await
        }
        // Pods use the engine's network; there is nothing to configure.
        ("RuntimeService", "UpdateRuntimeConfig") => Ok(Message::default()),
        ("RuntimeService", call) if engine_call(call) => {
            let call = call.to_owned();
            blocking(move || runtime_call(&server, &call, &input)).await
        }
        ("ImageService", "ListImages") => {
            blocking(move || {
                let wanted = proto::list_filter(&input)?;
                let mut reply = Message::default();
                for image in images::list(&server.base, &server.sizes)? {
                    if wanted.is_empty() || matches(&image, &wanted) {
                        reply = reply.message(1, &image.message());
                    }
                }
                Ok(reply)
            })
            .await
        }
        ("ImageService", "ImageStatus") => {
            blocking(move || {
                let reference = proto::spec_in(&input, 1)?;
                // A missing image is an empty answer, not an error.
                Ok(
                    match images::find(&server.base, &reference, &server.sizes)? {
                        Some(image) => Message::default().message(1, &image.message()),
                        None => Message::default(),
                    },
                )
            })
            .await
        }
        ("ImageService", "PullImage") => {
            blocking(move || {
                let (reference, auth) = proto::pull_request(&input)?;
                let id = images::pull(&server.base, &reference, &auth)?;
                Ok(Message::default().bytes(1, id.as_bytes()))
            })
            .await
        }
        ("ImageService", "ImageFsInfo") => {
            blocking(move || {
                let store = server.base.join("images");
                let (used, inodes) = images::usage(&store);
                let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos() as u64;
                Ok(proto::filesystem(
                    &store.to_string_lossy(),
                    used,
                    inodes,
                    nanos,
                ))
            })
            .await
        }
        _ => Err((
            UNIMPLEMENTED,
            format!("{service}.{name} is not supported by Bolt yet"),
        )),
    }
}

fn engine_call(name: &str) -> bool {
    matches!(
        name,
        "RunPodSandbox"
            | "StopPodSandbox"
            | "RemovePodSandbox"
            | "PodSandboxStatus"
            | "ListPodSandbox"
            | "CreateContainer"
            | "StartContainer"
            | "StopContainer"
            | "RemoveContainer"
            | "ListContainers"
            | "ContainerStatus"
            | "ExecSync"
            | "ReopenContainerLog"
    )
}

/// Pods and containers, on Bolt's API server.
fn runtime_call(server: &Server, name: &str, input: &[u8]) -> Result<Message> {
    let engine = &server.engine;
    match name {
        "RunPodSandbox" => pods::run(&server.base, engine, input),
        "StopPodSandbox" => pods::stop(engine, input),
        "RemovePodSandbox" => pods::remove(engine, input),
        "PodSandboxStatus" => pods::status(engine, input),
        "ListPodSandbox" => pods::list(engine, input),
        "CreateContainer" => containers::create(&server.base, engine, input),
        "StartContainer" => containers::start(engine, &server.logs, input),
        "StopContainer" => containers::stop(engine, input),
        "RemoveContainer" => containers::remove(engine, input),
        "ListContainers" => containers::list(engine, input),
        "ContainerStatus" => containers::status(engine, input),
        "ExecSync" => containers::exec_sync(engine, input),
        "ReopenContainerLog" => {
            let id = super::fields::Fields::parse(input)?.text(1);
            server.logs.reopen(&id)?;
            Ok(Message::default())
        }
        _ => bail!("{name} is not supported by Bolt yet"),
    }
}

/// The ListImages filter: a name, a full name or the image ID.
fn matches(image: &proto::Image, wanted: &str) -> bool {
    image.id == wanted
        || image.id.strip_prefix("sha256:") == Some(wanted)
        || image.tags.iter().any(|tag| tag == wanted)
        || image.digests.iter().any(|digest| digest == wanted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_socket_is_never_taken_over() {
        let dir = std::env::temp_dir().join(format!("bolt-cri-claim-{}", std::process::id()));
        let socket = dir.join("run/cri.sock");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .unwrap();
        runtime.block_on(async {
            let first = claim(&socket).unwrap();
            let mode = fs::metadata(&socket).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
            assert!(claim(&socket).unwrap_err().to_string().contains("in use"));
            drop(first);
            // A socket that nobody serves any more is replaced.
            claim(&socket).unwrap();
        });
        fs::remove_file(&socket).unwrap();
        fs::write(&socket, b"").unwrap();
        assert!(runtime.block_on(async { claim(&socket) }).is_err());
        fs::remove_file(&socket).unwrap();

        // A folder that others can open is refused, and nothing is created.
        fs::set_permissions(dir.join("run"), fs::Permissions::from_mode(0o755)).unwrap();
        let error = runtime.block_on(async { claim(&socket) }).unwrap_err();
        assert!(error.to_string().contains("chmod 700"), "{error}");
        assert!(!socket.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn folders_and_sockets_of_others_are_refused() {
        // SAFETY: geteuid has no arguments or failure mode.
        let uid = unsafe { libc::geteuid() };
        let dir = std::env::temp_dir().join(format!("bolt-cri-owner-{}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let meta = fs::metadata(&dir).unwrap();
        private_folder(&dir, &meta, uid).unwrap();
        assert!(private_folder(&dir, &meta, uid + 1).is_err());
        own_socket(&dir, &meta, uid).unwrap();
        let error = own_socket(&dir, &meta, uid + 1).unwrap_err();
        assert!(error.to_string().contains("another user"), "{error}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn filters_accept_names_digests_and_ids() {
        let image = proto::Image {
            id: format!("sha256:{}", "b".repeat(64)),
            tags: vec!["docker.io/library/nginx:1.29".into()],
            digests: vec![],
            size: 1,
            uid: None,
            user: String::new(),
        };
        assert!(matches(&image, "docker.io/library/nginx:1.29"));
        assert!(matches(&image, &"b".repeat(64)));
        assert!(!matches(&image, "nginx:1.30"));
    }
}
