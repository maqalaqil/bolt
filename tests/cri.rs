//! `bolt node serve`, called the way a kubelet calls it: gRPC over HTTP/2 on
//! a Unix socket. BOLT_TEST_ROOTFS=/path/alpine.tgz cargo test --test cri -- --ignored
use bytes::{Buf, Bytes, BytesMut};
use std::{
    env, fs,
    os::unix::{fs::DirBuilderExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread::sleep,
    time::Duration,
};

struct Node {
    base: PathBuf,
    socket: PathBuf,
    server: Child,
}

impl Node {
    fn start() -> Self {
        let base = env::temp_dir().join(format!("bolt-cri-{}", std::process::id()));
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&base)
            .unwrap();
        let rootfs = env::var_os("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS");
        let out = bolt(&base)
            .args(["import", "test:alpine"])
            .arg(rootfs)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let socket = base.join("node/cri.sock");
        let mut server = bolt(&base)
            .args(["node", "serve", "--socket"])
            .arg(&socket)
            .stdin(Stdio::null())
            .stderr(fs::File::create(base.join("server.log")).unwrap())
            .spawn()
            .unwrap();
        for _ in 0..500 {
            if UnixStream::connect(&socket).is_ok() {
                return Self {
                    base,
                    socket,
                    server,
                };
            }
            sleep(Duration::from_millis(10));
        }
        let _ = server.kill();
        let _ = server.wait();
        panic!("the runtime did not start");
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        // SAFETY: the unreaped child owns this PID.
        unsafe { libc::kill(self.server.id() as i32, libc::SIGTERM) };
        let _ = self.server.wait();
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn bolt(base: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_bolt"));
    command.env("BOLT_HOME", base);
    command
}

/// A protobuf message from (field, bytes) pairs; only length-delimited fields.
fn message(fields: &[(u64, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (number, bytes) in fields {
        out.push((number << 3 | 2) as u8);
        assert!(bytes.len() < 128);
        out.push(bytes.len() as u8);
        out.extend_from_slice(bytes);
    }
    out
}

/// The fields of a message: number, and the bytes or the number as text.
fn fields(mut input: &[u8]) -> Vec<(u64, Vec<u8>)> {
    fn varint(input: &mut &[u8]) -> u64 {
        let mut n = 0;
        for shift in (0..64).step_by(7) {
            let byte = input[0];
            *input = &input[1..];
            n |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                break;
            }
        }
        n
    }
    let mut out = Vec::new();
    while !input.is_empty() {
        let tag = varint(&mut input);
        let value = match tag & 7 {
            0 => varint(&mut input).to_string().into_bytes(),
            2 => {
                let size = varint(&mut input) as usize;
                let (value, rest) = input.split_at(size);
                input = rest;
                value.to_vec()
            }
            kind => panic!("unexpected wire type {kind}"),
        };
        out.push((tag >> 3, value));
    }
    out
}

fn field(input: &[u8], number: u64) -> Vec<Vec<u8>> {
    fields(input)
        .into_iter()
        .filter(|(n, _)| *n == number)
        .map(|(_, v)| v)
        .collect()
}

/// One unary call: the gRPC status and the reply.
fn call(socket: &Path, method: &str, request: &[u8]) -> (String, Vec<u8>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let stream = tokio::net::UnixStream::connect(socket).await.unwrap();
        let (client, connection) = h2::client::handshake(stream).await.unwrap();
        tokio::spawn(connection);
        let mut client = client.ready().await.unwrap();
        let request_head = http::Request::post(format!("http://localhost{method}"))
            .header("content-type", "application/grpc")
            .header("te", "trailers")
            .body(())
            .unwrap();
        let (response, mut body) = client.send_request(request_head, false).unwrap();
        let mut frame = vec![0];
        frame.extend((request.len() as u32).to_be_bytes());
        frame.extend_from_slice(request);
        body.send_data(Bytes::from(frame), true).unwrap();
        let mut response = response.await.unwrap().into_body();
        let mut data = BytesMut::new();
        while let Some(chunk) = response.data().await {
            let chunk = chunk.unwrap();
            response
                .flow_control()
                .release_capacity(chunk.len())
                .unwrap();
            data.extend_from_slice(&chunk);
        }
        let trailers = response.trailers().await.unwrap().unwrap_or_default();
        let status = trailers["grpc-status"].to_str().unwrap().to_owned();
        let text = trailers
            .get("grpc-message")
            .map(|m| m.to_str().unwrap().to_owned())
            .unwrap_or_default();
        let status = if text.is_empty() {
            status
        } else {
            format!("{status} {text}")
        };
        let reply = if data.is_empty() {
            Vec::new()
        } else {
            data.advance(1);
            let size = data.get_u32() as usize;
            data[..size].to_vec()
        };
        (status, reply)
    })
}

#[test]
#[ignore = "set BOLT_TEST_ROOTFS"]
fn a_kubelet_sees_the_runtime_and_its_images() {
    let node = Node::start();
    let socket = &node.socket;

    let (status, reply) = call(socket, "/runtime.v1.RuntimeService/Version", b"");
    assert_eq!(status, "0");
    assert_eq!(field(&reply, 2), [b"bolt".to_vec()]);
    assert_eq!(field(&reply, 4), [b"v1".to_vec()]);

    let (status, reply) = call(socket, "/runtime.v1.RuntimeService/Status", b"");
    assert_eq!(status, "0");
    let conditions = &field(&reply, 1)[0];
    let first = &field(conditions, 1)[0];
    assert_eq!(field(first, 1), [b"RuntimeReady".to_vec()]);
    assert_eq!(field(first, 2), [b"1".to_vec()]);

    let (status, reply) = call(socket, "/runtime.v1.ImageService/ListImages", b"");
    assert_eq!(status, "0");
    let images = field(&reply, 1);
    assert_eq!(images.len(), 1, "{images:?}");
    let id = String::from_utf8(field(&images[0], 1).remove(0)).unwrap();
    assert!(id.starts_with("sha256:") && id.len() == 71, "{id}");
    assert_eq!(
        field(&images[0], 2),
        [b"docker.io/library/test:alpine".to_vec()]
    );
    let size: u64 = String::from_utf8(field(&images[0], 4).remove(0))
        .unwrap()
        .parse()
        .unwrap();
    assert!(size > 100_000, "{size}");

    // By name, by full name and by ID; a missing image is an empty answer.
    for reference in ["test:alpine", "docker.io/library/test:alpine", id.as_str()] {
        let spec = message(&[(1, reference.as_bytes())]);
        let (status, reply) = call(
            socket,
            "/runtime.v1.ImageService/ImageStatus",
            &message(&[(1, &spec)]),
        );
        assert_eq!(status, "0", "{reference}");
        assert_eq!(field(&field(&reply, 1)[0], 1), [id.as_bytes().to_vec()]);
    }
    let spec = message(&[(1, b"missing:1")]);
    let (status, reply) = call(
        socket,
        "/runtime.v1.ImageService/ImageStatus",
        &message(&[(1, &spec)]),
    );
    assert_eq!((status.as_str(), reply.len()), ("0", 0));

    // A filter that matches nothing.
    let filter = message(&[(1, &spec)]);
    let (_, reply) = call(
        socket,
        "/runtime.v1.ImageService/ListImages",
        &message(&[(1, &filter)]),
    );
    assert!(field(&reply, 1).is_empty());

    let (status, reply) = call(socket, "/runtime.v1.ImageService/ImageFsInfo", b"");
    assert_eq!(status, "0");
    let usage = &field(&reply, 1)[0];
    let mountpoint = &field(&field(usage, 2)[0], 1)[0];
    assert!(mountpoint.ends_with(b"/images"));

    let (status, _) = call(socket, "/runtime.v1.RuntimeService/RunPodSandbox", b"");
    assert!(status.starts_with("12 "), "{status}");

    // Credentials of a failed pull appear neither in the answer nor in the log.
    let spec = message(&[(1, b"127.0.0.1:9/none/image:1")]);
    let auth = message(&[(1, b"someone"), (2, b"pw-c4d8e1f2")]);
    let (status, _) = call(
        socket,
        "/runtime.v1.ImageService/PullImage",
        &message(&[(1, &spec), (2, &auth)]),
    );
    assert!(status.starts_with("2 "), "{status}");
    assert!(!status.contains("pw-c4d8e1f2"), "{status}");

    // A second runtime never takes over a socket in use.
    let out = bolt(&node.base)
        .args(["node", "serve", "--socket"])
        .arg(socket)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("in use"));
    let log = fs::read_to_string(node.base.join("server.log")).unwrap();
    assert!(!log.contains("pw-c4d8e1f2"), "{log}");
    assert!(log.contains("serving the container runtime"), "{log}");
}
