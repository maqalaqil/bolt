//! Mirrors, proxies and private certificates, set through the commands and
//! used by real pulls from loopback servers. No namespaces, no internet.
use rustls::{
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer},
    ServerConfig, ServerConnection, StreamOwned,
};
use std::{
    fs,
    io::{self, BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
    thread,
};

#[path = "common/registry.rs"]
mod registry;
use registry::{tar, Registry, Store};

fn openssl(directory: &Path, args: &[&str]) {
    let out = Command::new("openssl")
        .current_dir(directory)
        .args(args)
        .output()
        .expect("openssl makes the certificates of this test");
    assert!(out.status.success(), "{args:?}: {out:?}");
}

/// A private authority in `ca.crt` and a server certificate from it.
fn certificates(directory: &Path, host: &str) -> ServerConfig {
    let key = ["-newkey", "rsa:2048", "-nodes", "-days", "2"];
    let request = |rest: &[&str]| openssl(directory, &[&["req"], &key[..3], rest].concat());
    request(&[
        "-x509",
        "-days",
        "2",
        "-subj",
        "/CN=Test CA",
        "-keyout",
        "ca.key",
        "-out",
        "ca.crt",
    ]);
    request(&[
        "-subj",
        "/CN=server",
        "-keyout",
        "server.key",
        "-out",
        "server.csr",
    ]);
    let names = format!("subjectAltName=DNS:{host}\nbasicConstraints=CA:FALSE\n");
    fs::write(directory.join("names"), names).unwrap();
    openssl(
        directory,
        &[
            "x509",
            "-req",
            "-in",
            "server.csr",
            "-CA",
            "ca.crt",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-days",
            "2",
            "-extfile",
            "names",
            "-out",
            "server.crt",
        ],
    );
    let chain = CertificateDer::pem_file_iter(directory.join("server.crt"))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let key = PrivateKeyDer::from_pem_file(directory.join("server.key")).unwrap();
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .unwrap()
}

fn listen(handle: impl Fn(TcpStream) + Send + Sync + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let handle = Arc::new(handle);
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let handle = handle.clone();
            thread::spawn(move || handle(stream));
        }
    });
    address
}

/// A proxy that tunnels everything to one server and keeps the requests.
fn proxy(server: String) -> (String, Arc<Mutex<Vec<String>>>) {
    let heads = Arc::new(Mutex::new(Vec::new()));
    let seen = heads.clone();
    let address = listen(move |stream| {
        let mut client = BufReader::new(stream.try_clone().unwrap());
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            if client.read_line(&mut head).unwrap_or(0) == 0 {
                return;
            }
        }
        seen.lock().unwrap().push(head);
        let mut back = stream;
        let mut server = TcpStream::connect(&server).unwrap();
        let mut replies = server.try_clone().unwrap();
        let _ = back.write_all(b"HTTP/1.1 200 Connected\r\n\r\n");
        thread::spawn(move || io::copy(&mut replies, &mut back));
        let _ = io::copy(&mut client, &mut server);
        let _ = server.shutdown(std::net::Shutdown::Both);
    });
    (address, heads)
}

#[test]
fn mirrors_serve_docker_hub_images() {
    let (store, mirror) = (Store::new(), Registry::new());
    let id = mirror.image("library/app", "v1", &[tar(&[("bin/app", b"one")])]);
    let address = format!("http://{}", mirror.host);
    store.ok(&["registry", "add", "mirror", &address]);
    assert_eq!(
        store.ok(&["registry", "ls"]),
        format!("mirror       {address}\n")
    );
    assert_eq!(store.ok(&["pull", "app:v1"]), format!("app:v1 {id}\n"));
    assert!(mirror.log()[0].contains("/v2/library/app/manifests/v1"));
    store.ok(&["registry", "rm", "mirror", &address]);
    assert_eq!(store.ok(&["registry"]), "");
    store.fails(&["registry", "rm", "mirror", &address]);
    store.fails(&["registry", "add", "mirror", "not a url"]);
    store.fails(&["registry", "add", "unknown", "x"]);
}

#[test]
fn company_certificates_and_proxies_reach_a_private_registry() {
    let (store, content) = (Store::new(), Registry::new());
    let config = Arc::new(certificates(&store.0, "registry.test"));
    let id = content.image("team/app", "v1", &[tar(&[("bin/app", b"one")])]);
    let served = content.clone();
    let server = listen(move |stream| {
        let connection = ServerConnection::new(config.clone()).unwrap();
        served.serve(StreamOwned::new(connection, stream));
    });
    let (address, heads) = proxy(server);
    let name = "registry.test/team/app:v1";
    store.ok(&["proxy", "set", &format!("http://me:secret@{address}")]);
    let status = store.ok(&["proxy", "status"]);
    assert!(
        status.contains(&format!("http://me:***@{address}")),
        "{status}"
    );
    let file = store.0.join("home/.config/bolt/daemon.json");
    let mode = fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    // The authority is unknown, so nothing is sent to the registry.
    let error = store.fails(&["pull", name]);
    assert!(error.contains("certificate"), "{error}");
    assert!(content.log().is_empty());

    let authority = store.0.join("ca.crt");
    let authority = authority.to_str().unwrap();
    store.ok(&["registry", "add", "certificate", authority]);
    assert_eq!(store.ok(&["pull", name]), format!("{name} {id}\n"));
    let seen = heads.lock().unwrap().clone();
    assert!(seen
        .iter()
        .all(|head| head.starts_with("CONNECT registry.test:443 ")));
    assert!(seen[0].contains("Proxy-Authorization: Basic bWU6c2VjcmV0\r\n"));

    // Without the authority, only an insecure registry skips the check.
    let listed = store.ok(&["registry", "ls"]);
    let listed = listed.split_whitespace().last().unwrap();
    store.ok(&["registry", "rm", "certificate", listed]);
    store.fails(&["pull", name]);
    store.ok(&["registry", "add", "insecure", "registry.test"]);
    store.ok(&["pull", name]);
    store.fails(&["registry", "add", "certificate", file.to_str().unwrap()]);
}

#[test]
fn proxy_settings_come_from_one_place() {
    let store = Store::new();
    let status = |store: &Store| {
        let mut command = store.command(&["proxy", "status"]);
        let out = command.env("https_proxy", "http://env.lan").output();
        String::from_utf8(out.unwrap().stdout).unwrap()
    };
    assert!(status(&store).contains("env.lan"));
    store.ok(&["proxy", "off"]);
    assert_eq!(status(&store), "no proxy (daemon.json)\n");
    store.ok(&["proxy", "system"]);
    assert!(status(&store).contains("env.lan"));
    store.fails(&["proxy", "import"]);
    let docker = store.0.join("home/.docker");
    fs::create_dir(&docker).unwrap();
    fs::write(
        docker.join("config.json"),
        r#"{"proxies":{"default":{"httpsProxy":"http://docker.lan:3128"}}}"#,
    )
    .unwrap();
    store.ok(&["proxy", "import"]);
    assert!(status(&store).contains("docker.lan:3128"));
    store.fails(&["proxy", "set", "socks5://x"]);
}
