//! Local names: http://NAME.bolt.localhost reaches a container without a
//! published port. Browsers resolve every name below localhost to this
//! machine, so nothing in the system has to change. The router is a separate
//! process that only runs when the user starts it.
mod certificate;
mod command;
mod containers;
mod proxy;
mod request;
mod routes;
mod settings;
use anyhow::{Context, Result};
use certificate::{Authority, ZONE};
pub(crate) use command::execute;
use proxy::Client;
use rustls::{
    crypto::{
        ring::{
            self,
            kx_group::{SECP256R1, X25519},
        },
        CryptoProvider,
    },
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
    ServerConfig, ServerConnection, StreamOwned,
};
use std::{
    collections::HashMap,
    fmt,
    net::{TcpListener, TcpStream},
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const MAX_CONNECTIONS: usize = 512;
/// Threads that wait for connections beyond the one that is always there.
const SPARE_THREADS: usize = 4;
const MAX_CERTIFICATES: usize = 256;
// Certificates last 90 days. Replace them long before that in a router that
// keeps running.
const RENEW: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Opens a connection to the web port of a container by name. The connection
/// may still be in progress.
trait Backends: Send + Sync {
    fn open(&self, name: &str) -> Result<TcpStream>;
}

/// No running container has this name.
#[derive(Debug)]
struct Missing(String);

impl fmt::Display for Missing {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "no running container is named {}", self.0)
    }
}

impl std::error::Error for Missing {}

/// The part before .bolt.localhost, if the rest is a valid DNS name.
fn container_name(host: &str) -> Option<&str> {
    let name = host.strip_suffix(ZONE)?.strip_suffix('.')?;
    let label = |label: &str| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
    };
    (host.len() <= 253 && name.split('.').all(label)).then_some(name)
}

fn below_zone(host: &str) -> bool {
    container_name(host).is_some()
}

type Issued = HashMap<String, (Instant, Arc<CertifiedKey>)>;

/// Issues a certificate when a client first asks for a name.
struct Certificates {
    authority: Authority,
    provider: CryptoProvider,
    issued: Mutex<Issued>,
}

impl fmt::Debug for Certificates {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Certificates")
    }
}

impl Certificates {
    fn issue(&self, host: &str) -> Result<Arc<CertifiedKey>> {
        let server = self.authority.server(host)?;
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(server.key));
        let key = self.provider.key_provider.load_private_key(key)?;
        let chain = vec![CertificateDer::from(server.certificate)];
        Ok(Arc::new(CertifiedKey::new(chain, key)))
    }

    fn find(&self, host: &str) -> Option<Arc<CertifiedKey>> {
        let host = host.to_ascii_lowercase();
        if !below_zone(&host) {
            return None;
        }
        let mut issued = self.issued.lock().ok()?;
        if let Some((at, key)) = issued.get(&host) {
            if at.elapsed() < RENEW {
                return Some(key.clone());
            }
        }
        // Any local program can ask for names without end.
        if issued.len() >= MAX_CERTIFICATES {
            issued.clear();
        }
        let key = self.issue(&host).ok()?;
        issued.insert(host, (Instant::now(), key.clone()));
        Some(key)
    }
}

impl ResolvesServerCert for Certificates {
    fn resolve(&self, hello: ClientHello) -> Option<Arc<CertifiedKey>> {
        self.find(hello.server_name()?)
    }
}

/// Clients send their X25519 key in the first message. The library always
/// picks P-384 when both sides know it, whatever the order here, and that
/// costs every connection another round trip and a slower key.
#[allow(deprecated)]
fn provider() -> CryptoProvider {
    CryptoProvider {
        kx_groups: vec![X25519, SECP256R1],
        ..ring::default_provider()
    }
}

fn secure(authority: Authority) -> Result<Arc<ServerConfig>> {
    let provider = provider();
    let certificates = Certificates {
        authority,
        provider: provider.clone(),
        issued: Mutex::default(),
    };
    let mut config = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(certificates));
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

#[derive(Clone)]
struct Router {
    backends: Arc<dyn Backends>,
    tls: Option<Arc<ServerConfig>>,
    connections: Arc<AtomicUsize>,
}

struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Router {
    /// `authority` is the directory of this account's certificate authority.
    /// Without one the router speaks plain HTTP only.
    fn new(backends: Arc<dyn Backends>, authority: Option<&Path>) -> Result<Self> {
        let tls = authority
            .map(|dir| secure(Authority::open(dir)?))
            .transpose()
            .context("preparing certificates")?;
        Ok(Self {
            backends,
            tls,
            connections: Arc::default(),
        })
    }

    /// Serve one listener until it fails. Threads wait in `accept` themselves,
    /// so a new connection is not handed from one thread to another: that cost
    /// a thread wake-up per request. Another thread starts when the last
    /// waiting one takes a connection.
    fn listen(&self, listener: &TcpListener, tls: bool) -> Result<()> {
        self.accept(listener, tls, &Arc::default(), true)
    }

    fn accept(
        &self,
        listener: &TcpListener,
        tls: bool,
        waiting: &Arc<AtomicUsize>,
        first: bool,
    ) -> Result<()> {
        let mut buffers = [proxy::Buffer::new(), proxy::Buffer::new()];
        loop {
            waiting.fetch_add(1, Ordering::Relaxed);
            let accepted = listener.accept();
            let others = waiting.fetch_sub(1, Ordering::Relaxed) - 1;
            let socket = match accepted {
                Ok((socket, _)) => socket,
                Err(e) => {
                    // Out of descriptors, or a client that left again.
                    eprintln!("bolt domains: accepting a connection: {e}");
                    thread::sleep(Duration::from_millis(100));
                    continue;
                }
            };
            if others == 0 {
                self.another(listener, tls, waiting);
            }
            let slot = Slot(self.connections.clone());
            if self.connections.fetch_add(1, Ordering::Relaxed) >= MAX_CONNECTIONS {
                continue; // dropping the socket and the slot ends it
            }
            let client = match &self.tls {
                Some(config) if tls => {
                    let connection = ServerConnection::new(config.clone())?;
                    Client::Secure(Box::new(StreamOwned::new(connection, socket)))
                }
                _ => Client::Plain(socket),
            };
            // A client that leaves early is normal. There is no one to tell.
            let _ = proxy::serve(client, &*self.backends, &mut buffers);
            drop(slot);
            if !first && waiting.load(Ordering::Relaxed) >= SPARE_THREADS {
                return Ok(());
            }
        }
    }

    fn another(&self, listener: &TcpListener, tls: bool, waiting: &Arc<AtomicUsize>) {
        let started = listener.try_clone().and_then(|listener| {
            let (router, waiting) = (self.clone(), waiting.clone());
            thread::Builder::new()
                .stack_size(512 * 1024)
                .spawn(move || router.accept(&listener, tls, &waiting, false))
        });
        if let Err(e) = started {
            eprintln!("bolt domains: starting a thread: {e}");
        }
    }
}

#[cfg(test)]
mod tests;
