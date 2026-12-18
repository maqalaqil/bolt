use super::*;
use rustls::{pki_types::ServerName, ClientConfig, ClientConnection, HandshakeKind, RootCertStore};
use std::{
    io::{Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr},
    path::PathBuf,
};

/// Every name leads to one local test server, except "gone" and "broken".
struct Fixed(SocketAddr);

impl Backends for Fixed {
    fn open(&self, name: &str) -> Result<TcpStream> {
        match name {
            "gone" => Err(Missing(name.into()).into()),
            "broken" => anyhow::bail!("no web port"),
            _ => Ok(TcpStream::connect(self.0)?),
        }
    }
}

/// Run `serve` for each connection and return the server's address.
fn server(serve: fn(TcpStream)) -> SocketAddr {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for socket in listener.incoming() {
            thread::spawn(move || serve(socket.unwrap()));
        }
    });
    address
}

fn router(backend: SocketAddr, authority: Option<&Path>) -> SocketAddr {
    let router = Router::new(Arc::new(Fixed(backend)), authority).unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let tls = authority.is_some();
    thread::spawn(move || router.listen(&listener, tls));
    address
}

fn connect(address: SocketAddr) -> TcpStream {
    let socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    socket
}

fn ask(address: SocketAddr, request: &str) -> String {
    let mut socket = connect(address);
    socket.write_all(request.as_bytes()).unwrap();
    let mut reply = String::new();
    socket.read_to_string(&mut reply).unwrap();
    reply
}

/// Reply with everything the client sent, after it has finished sending.
fn echo(mut socket: TcpStream) {
    let mut request = Vec::new();
    socket.read_to_end(&mut request).unwrap();
    let head = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n";
    socket.write_all(head.as_bytes()).unwrap();
    socket.write_all(&request).unwrap();
}

/// Copy each byte back as it arrives.
fn mirror(mut socket: TcpStream) {
    let mut buffer = [0; 4096];
    while let Ok(n @ 1..) = socket.read(&mut buffer) {
        socket.write_all(&buffer[..n]).unwrap();
    }
}

#[test]
fn only_names_below_the_zone_lead_to_containers() {
    assert_eq!(container_name("web.bolt.localhost"), Some("web"));
    assert_eq!(container_name("db.shop.bolt.localhost"), Some("db.shop"));
    assert_eq!(container_name("my_app-1.bolt.localhost"), Some("my_app-1"));
    for bad in [
        "bolt.localhost",
        ".bolt.localhost",
        "webbolt.localhost",
        "web.bolt.localhost.example.com",
        "a..bolt.localhost",
        "-a.bolt.localhost",
        "a/b.bolt.localhost",
        "127.0.0.1",
    ] {
        assert_eq!(container_name(bad), None, "{bad}");
    }
}

#[test]
fn requests_reach_the_container_and_errors_are_explained() {
    let address = router(server(echo), None);
    let mut socket = connect(address);
    let request = "GET /x HTTP/1.1\r\nHost: web.bolt.localhost:8080\r\n\r\n";
    socket.write_all(request.as_bytes()).unwrap();
    socket.shutdown(Shutdown::Write).unwrap();
    let mut reply = String::new();
    socket.read_to_string(&mut reply).unwrap();
    assert!(reply.contains("GET /x HTTP/1.1\r\nHost: web.bolt.localhost:8080\r\n"));
    assert!(reply.contains("X-Forwarded-Proto: http\r\n"), "{reply}");

    for (host, status, text) in [
        ("gone.bolt.localhost", 404, "no running container"),
        ("broken.bolt.localhost", 502, "no web port"),
        ("attacker.example", 421, "below bolt.localhost"),
        ("", 400, "Host"),
    ] {
        let reply = ask(address, &format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n"));
        assert!(
            reply.starts_with(&format!("HTTP/1.1 {status} ")),
            "{host}: {reply}"
        );
        assert!(reply.contains(text), "{host}: {reply}");
    }
}

/// Neither side waits for the other to finish, and nothing is lost when both
/// send more than every buffer on the way can hold.
#[test]
fn upgraded_streams_carry_large_data_both_ways() {
    let address = router(server(mirror), None);
    let mut socket = connect(address);
    let head = "GET / HTTP/1.1\r\nHost: web.bolt.localhost\r\nUpgrade: test\r\n\r\n";
    socket.write_all(head.as_bytes()).unwrap();
    let mut seen = Vec::new();
    while !seen.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        socket.read_exact(&mut byte).unwrap();
        seen.push(byte[0]);
    }
    let data: Vec<u8> = (0..=250u8).cycle().take(8 * 1024 * 1024).collect();
    let mut sender = socket.try_clone().unwrap();
    let mut received = Vec::new();
    thread::scope(|scope| {
        scope.spawn(|| {
            sender.write_all(&data).unwrap();
            sender.shutdown(Shutdown::Write).unwrap();
        });
        socket.read_to_end(&mut received).unwrap();
    });
    assert!(received == data, "received {} bytes", received.len());
}

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
#[allow(deprecated)]
fn https_uses_a_certificate_for_the_requested_name() {
    let parent = Dir(std::env::temp_dir().join(format!("bolt-https-{}", std::process::id())));
    let dir = parent.0.join("authority");
    let address = router(server(echo), Some(&dir));
    let mut roots = RootCertStore::empty();
    let root = Authority::open(&dir).unwrap().certificate;
    roots.add(CertificateDer::from(root)).unwrap();
    // Like browsers and OpenSSL: offers every curve, sends a key for the first.
    let client = CryptoProvider {
        kx_groups: vec![X25519, ring::kx_group::SECP384R1, SECP256R1],
        ..ring::default_provider()
    };
    let config = ClientConfig::builder_with_provider(Arc::new(client))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let config = Arc::new(config);
    let open = |host: &str| {
        let name = ServerName::try_from(host.to_owned()).unwrap();
        let connection = ClientConnection::new(config.clone(), name).unwrap();
        StreamOwned::new(connection, connect(address))
    };

    let mut stream = open("web.bolt.localhost");
    let body = "b".repeat(300_000);
    let request = format!(
        "POST / HTTP/1.1\r\nHost: web.bolt.localhost\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).unwrap();
    stream.conn.send_close_notify();
    stream.flush().unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert!(reply.contains("X-Forwarded-Proto: https\r\n"));
    assert!(reply.ends_with(&body));
    // The key of the first message was accepted, without another round trip.
    assert_eq!(stream.conn.handshake_kind(), Some(HandshakeKind::Full));

    let error = open("example.com").write_all(b"x").unwrap_err();
    assert!(error.to_string().contains("AccessDenied"), "{error}");
}
