//! A small blocking HTTP/1.1 client for registries: TLS, proxies, redirects,
//! streaming bodies and connection reuse. Pulls and pushes run in their own
//! short-lived process, so blocking reads never hold up a launcher.
use super::settings::Settings;
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::HashMap,
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpStream, ToSocketAddrs},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

const CONNECT: Duration = Duration::from_secs(10);
const IDLE: Duration = Duration::from_secs(60);
const MAX_HEAD: usize = 64 * 1024;
const MAX_REDIRECTS: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Origin {
    pub secure: bool,
    /// Without brackets for an IPv6 address.
    pub host: String,
    pub port: u16,
}

impl Origin {
    /// Parse HOST, HOST:PORT or [IPV6]:PORT.
    pub fn parse(secure: bool, authority: &str) -> Result<Self> {
        let invalid = || format!("invalid registry address {authority:?}");
        let (host, port) = match authority.strip_prefix('[') {
            Some(rest) => {
                let (host, port) = rest.split_once(']').with_context(invalid)?;
                (host, port.strip_prefix(':'))
            }
            None => match authority.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (authority, None),
            },
        };
        ensure!(
            !host.is_empty()
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._:".contains(&b)),
            invalid()
        );
        Ok(Self {
            secure,
            host: host.to_ascii_lowercase(),
            port: match port {
                Some(port) => port.parse().with_context(invalid)?,
                None if secure => 443,
                None => 80,
            },
        })
    }

    pub fn authority(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        match (self.secure, self.port) {
            (true, 443) | (false, 80) => host,
            (_, port) => format!("{host}:{port}"),
        }
    }

    pub fn url(&self, path: &str) -> Url {
        Url {
            origin: self.clone(),
            path: path.to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Url {
    pub origin: Origin,
    /// Path and query, always with a leading slash.
    pub path: String,
}

impl Url {
    pub fn parse(text: &str) -> Result<Self> {
        let (secure, rest) = if let Some(rest) = text.strip_prefix("https://") {
            (true, rest)
        } else if let Some(rest) = text.strip_prefix("http://") {
            (false, rest)
        } else {
            bail!("expected an http:// or https:// address, found {text:?}");
        };
        let rest = rest.split('#').next().unwrap_or_default();
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let (authority, path) = rest.split_at(end);
        ensure!(
            !authority.contains('@'),
            "credentials in an address are unsupported here"
        );
        ensure!(
            path.bytes().all(|b| (0x21..0x7f).contains(&b)),
            "invalid characters in the address"
        );
        Ok(Self {
            origin: Origin::parse(secure, authority)?,
            path: if path.starts_with('/') {
                path.to_owned()
            } else {
                format!("/{path}")
            },
        })
    }

    /// Resolve a Location header.
    pub fn join(&self, target: &str) -> Result<Self> {
        if target.starts_with("http://") || target.starts_with("https://") {
            return Self::parse(target);
        }
        let scheme = if self.origin.secure { "https" } else { "http" };
        if let Some(rest) = target.strip_prefix("//") {
            return Self::parse(&format!("{scheme}://{rest}"));
        }
        let base = format!("{scheme}://{}", self.origin.authority());
        if target.starts_with('/') {
            return Self::parse(&format!("{base}{target}"));
        }
        let path = self.path.split('?').next().unwrap_or("/");
        let directory = &path[..=path.rfind('/').unwrap_or(0)];
        Self::parse(&format!("{base}{directory}{target}"))
    }
}

impl std::fmt::Display for Url {
    // Signed download links carry secrets in their query.
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let scheme = if self.origin.secure { "https" } else { "http" };
        let path = self.path.split('?').next().unwrap_or_default();
        write!(f, "{scheme}://{}{path}", self.origin.authority())
    }
}

trait Stream: Read + Write + Send {}
impl<T: Read + Write + Send> Stream for T {}
type Connection = BufReader<Box<dyn Stream>>;

pub(crate) enum Body<'a> {
    None,
    Bytes(&'a [u8]),
    Stream(&'a mut dyn Read, u64),
}

pub(crate) struct Client {
    settings: Settings,
    idle: Mutex<HashMap<Origin, Vec<Connection>>>,
    verified: OnceLock<Arc<rustls::ClientConfig>>,
    unverified: OnceLock<Arc<rustls::ClientConfig>>,
}

impl Client {
    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            idle: Mutex::default(),
            verified: OnceLock::new(),
            unverified: OnceLock::new(),
        }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    fn tls(&self, origin: &Origin) -> Result<Arc<rustls::ClientConfig>> {
        if self.settings.insecure(origin) {
            return Ok(self.unverified.get_or_init(super::tls::unverified).clone());
        }
        // Registries with their own certificate files are rare. Build those
        // configurations as needed.
        if let Some(config) = super::tls::private(&self.settings, origin)? {
            return Ok(config);
        }
        if let Some(config) = self.verified.get() {
            return Ok(config.clone());
        }
        let config = super::tls::verified(&self.settings)?;
        Ok(self.verified.get_or_init(|| config).clone())
    }

    fn secure(
        &self,
        origin: &Origin,
        config: Arc<rustls::ClientConfig>,
        stream: Box<dyn Stream>,
    ) -> Result<Box<dyn Stream>> {
        let name = rustls::pki_types::ServerName::try_from(origin.host.clone())
            .with_context(|| format!("invalid server name {}", origin.host))?;
        let session = rustls::ClientConnection::new(config, name)?;
        let mut stream = rustls::StreamOwned::new(session, stream);
        while stream.conn.is_handshaking() {
            stream
                .conn
                .complete_io(&mut stream.sock)
                .with_context(|| format!("TLS connection to {}", origin.authority()))?;
        }
        Ok(Box::new(stream))
    }

    fn connect(&self, origin: &Origin) -> Result<Connection> {
        let proxy = self.settings.proxy(origin)?;
        let mut stream: Box<dyn Stream> = Box::new(match &proxy {
            Some(proxy) => dial(&proxy.origin)
                .with_context(|| format!("connecting to proxy {}", proxy.origin.authority()))?,
            None => dial(origin)?,
        });
        if let Some(proxy) = &proxy {
            if proxy.origin.secure {
                let config = super::tls::verified(&self.settings)?;
                stream = self.secure(&proxy.origin, config, stream)?;
            }
            if origin.secure {
                let target = format!("{}:{}", bracketed(&origin.host), origin.port);
                write!(
                    stream,
                    "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n{}\r\n",
                    proxy.header()
                )?;
                stream.flush()?;
                // The tunnel starts right after this head. Read it byte by
                // byte so that nothing of the TLS stream is consumed.
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    ensure!(head.len() < MAX_HEAD, "invalid reply from the proxy");
                    let mut byte = [0];
                    stream.read_exact(&mut byte).context("proxy closed")?;
                    head.push(byte[0]);
                }
                let status = Head::parse(&head)?.status;
                ensure!(
                    status == 200,
                    "proxy {} refused the connection to {target} (HTTP {status})",
                    proxy.origin.authority()
                );
            }
        }
        if origin.secure {
            stream = self.secure(origin, self.tls(origin)?, stream)?;
        }
        Ok(BufReader::with_capacity(64 * 1024, stream))
    }

    /// One exchange without following redirects.
    pub fn send(
        &self,
        method: &str,
        url: &Url,
        headers: &[(&str, &str)],
        mut body: Body,
    ) -> Result<Response<'_>> {
        let mut head = {
            // A plain HTTP request through a proxy names the full address.
            let proxy = if url.origin.secure {
                None
            } else {
                self.settings.proxy(&url.origin)?
            };
            let authority = url.origin.authority();
            let (prefix, extra) = match &proxy {
                Some(proxy) => (format!("http://{authority}"), proxy.header()),
                None => (String::new(), String::new()),
            };
            format!(
                "{method} {prefix}{} HTTP/1.1\r\nHost: {authority}\r\nUser-Agent: bolt/{}\r\n{extra}",
                url.path,
                env!("CARGO_PKG_VERSION")
            )
        };
        for (name, value) in headers {
            ensure!(
                value.bytes().all(|b| b >= 0x20 && b != 0x7f),
                "invalid {name} header"
            );
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        match &body {
            Body::None if matches!(method, "POST" | "PUT" | "PATCH") => {
                head.push_str("Content-Length: 0\r\n");
            }
            Body::None => {}
            Body::Bytes(data) => head.push_str(&format!("Content-Length: {}\r\n", data.len())),
            Body::Stream(_, size) => head.push_str(&format!("Content-Length: {size}\r\n")),
        }
        head.push_str("\r\n");
        loop {
            let reused = self
                .idle
                .lock()
                .unwrap()
                .get_mut(&url.origin)
                .and_then(Vec::pop);
            // A server can close an idle connection at any moment. A streamed
            // body cannot be repeated, so give it a new connection.
            let reused = reused.filter(|_| !matches!(body, Body::Stream(..)));
            let retry = reused.is_some();
            let mut connection = match reused {
                Some(connection) => connection,
                None => self.connect(&url.origin)?,
            };
            match exchange(&mut connection, &head, &mut body) {
                Ok(reply) => {
                    return Ok(Response::new(
                        self,
                        url.origin.clone(),
                        connection,
                        reply,
                        method,
                    ))
                }
                Err(_) if retry => continue,
                Err(e) => return Err(e).with_context(|| format!("{method} {url}")),
            }
        }
    }

    /// Follow redirects. Credentials stay with the first origin, and a
    /// verified connection is never replaced with an unencrypted one.
    pub fn get(&self, url: &Url, headers: &[(&str, &str)]) -> Result<Response<'_>> {
        let mut at = url.clone();
        for _ in 0..MAX_REDIRECTS {
            let same = at.origin == url.origin;
            let allowed: Vec<_> = headers
                .iter()
                .filter(|(name, _)| same || !name.eq_ignore_ascii_case("authorization"))
                .copied()
                .collect();
            let reply = self.send("GET", &at, &allowed, Body::None)?;
            if !matches!(reply.status, 301 | 302 | 303 | 307 | 308) {
                return Ok(reply);
            }
            let next = at.join(
                reply
                    .header("location")
                    .context("redirect without address")?,
            )?;
            ensure!(
                next.origin.secure || !at.origin.secure || self.settings.insecure(&next.origin),
                "refusing a redirect from HTTPS to {next}"
            );
            at = next;
        }
        bail!("too many redirects from {url}")
    }
}

fn bracketed(host: &str) -> String {
    if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    }
}

fn dial(origin: &Origin) -> Result<TcpStream> {
    let name = origin.authority();
    let mut failure = None;
    // Keep the original registry authority for Host and TLS, but never
    // resolve a localhost alias externally or send credentials off machine.
    let host = if super::settings::localhost_alias(&origin.host) {
        "127.0.0.1"
    } else {
        origin.host.as_str()
    };
    for address in (host, origin.port)
        .to_socket_addrs()
        .with_context(|| format!("looking up {name}"))?
    {
        match TcpStream::connect_timeout(&address, CONNECT) {
            Ok(stream) => {
                stream.set_nodelay(true)?;
                stream.set_read_timeout(Some(IDLE))?;
                stream.set_write_timeout(Some(IDLE))?;
                return Ok(stream);
            }
            Err(e) => failure = Some(e),
        }
    }
    match failure {
        Some(e) => Err(e).with_context(|| format!("connecting to {name}")),
        None => bail!("no address for {name}"),
    }
}

struct Head {
    status: u16,
    headers: Vec<(String, String)>,
}

impl Head {
    fn parse(bytes: &[u8]) -> Result<Self> {
        let mut fields = [httparse::EMPTY_HEADER; 128];
        let mut reply = httparse::Response::new(&mut fields);
        ensure!(
            reply.parse(bytes)?.is_complete(),
            "incomplete HTTP response"
        );
        Ok(Self {
            status: reply.code.context("missing HTTP status")?,
            headers: reply
                .headers
                .iter()
                .map(|h| {
                    (
                        h.name.to_ascii_lowercase(),
                        String::from_utf8_lossy(h.value).into_owned(),
                    )
                })
                .collect(),
        })
    }

    fn read(connection: &mut Connection) -> Result<Self> {
        let mut head = Vec::new();
        loop {
            let count = connection
                .by_ref()
                .take((MAX_HEAD - head.len()) as u64 + 1)
                .read_until(b'\n', &mut head)?;
            ensure!(count > 0, "server closed the connection");
            ensure!(head.len() <= MAX_HEAD, "HTTP response header is too large");
            if head.ends_with(b"\n\r\n") || head.ends_with(b"\n\n") {
                return Self::parse(&head);
            }
        }
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

fn exchange(connection: &mut Connection, head: &str, body: &mut Body) -> Result<Head> {
    let stream = connection.get_mut();
    let sent = (|| -> io::Result<()> {
        stream.write_all(head.as_bytes())?;
        match body {
            Body::None => {}
            Body::Bytes(data) => stream.write_all(data)?,
            Body::Stream(source, size) => {
                let mut buffer = vec![0; 256 * 1024];
                let mut left = *size;
                while left > 0 {
                    let want = buffer
                        .len()
                        .min(usize::try_from(left).unwrap_or(usize::MAX));
                    let count = source.read(&mut buffer[..want])?;
                    if count == 0 {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                    stream.write_all(&buffer[..count])?;
                    left -= count as u64;
                }
            }
        }
        stream.flush()
    })();
    // A server may refuse a large upload early. Its reply explains more than
    // the broken pipe does.
    loop {
        match Head::read(connection) {
            Ok(reply) if (100..200).contains(&reply.status) => continue,
            Ok(reply) => return Ok(reply),
            Err(e) => {
                sent?;
                return Err(e);
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Framing {
    Length(u64),
    /// Bytes left in the current chunk. None before its size line.
    Chunked(Option<u64>),
    Close,
    Done,
}

pub(crate) struct Response<'a> {
    pub status: u16,
    head: Head,
    framing: Framing,
    reusable: bool,
    client: &'a Client,
    origin: Origin,
    connection: Option<Connection>,
}

impl<'a> Response<'a> {
    fn new(
        client: &'a Client,
        origin: Origin,
        connection: Connection,
        head: Head,
        method: &str,
    ) -> Self {
        let chunked = head
            .get("transfer-encoding")
            .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
        let framing = if method == "HEAD" || matches!(head.status, 204 | 304) {
            Framing::Done
        } else if chunked {
            Framing::Chunked(None)
        } else {
            match head.get("content-length").map(str::parse) {
                Some(Ok(0)) => Framing::Done,
                Some(Ok(size)) => Framing::Length(size),
                _ => Framing::Close,
            }
        };
        let reusable = framing != Framing::Close
            && !head
                .get("connection")
                .is_some_and(|v| v.eq_ignore_ascii_case("close"));
        let mut reply = Self {
            status: head.status,
            head,
            framing,
            reusable,
            client,
            origin,
            connection: Some(connection),
        };
        reply.release();
        reply
    }

    pub fn origin(&self) -> &Origin {
        &self.origin
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.head.get(name)
    }

    /// Every value of a header that may appear more than once.
    pub fn headers<'b>(&'b self, name: &'b str) -> impl Iterator<Item = &'b str> {
        self.head
            .headers
            .iter()
            .filter(move |(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// The whole body, which must fit in the given limit.
    pub fn body(&mut self, limit: usize) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        self.by_ref()
            .take(limit as u64 + 1)
            .read_to_end(&mut data)?;
        ensure!(data.len() <= limit, "HTTP response is too large");
        Ok(data)
    }

    fn release(&mut self) {
        if self.framing == Framing::Done {
            if let Some(connection) = self.connection.take().filter(|_| self.reusable) {
                let mut idle = self.client.idle.lock().unwrap();
                idle.entry(self.origin.clone())
                    .or_default()
                    .push(connection);
            }
        }
    }

    fn chunk(&mut self) -> io::Result<u64> {
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid HTTP chunk");
        let connection = self.connection.as_mut().ok_or_else(invalid)?;
        let mut line = Vec::new();
        connection
            .by_ref()
            .take(1024)
            .read_until(b'\n', &mut line)?;
        let text = std::str::from_utf8(&line).map_err(|_| invalid())?;
        let size = text.split(';').next().unwrap_or_default().trim();
        u64::from_str_radix(size, 16).map_err(|_| invalid())
    }

    fn chunk_end(&mut self) -> io::Result<()> {
        let mut end = [0; 2];
        if let Some(connection) = &mut self.connection {
            connection.read_exact(&mut end)?;
        }
        if &end != b"\r\n" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid HTTP chunk",
            ));
        }
        Ok(())
    }
}

impl Read for Response<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.framing == Framing::Chunked(None) {
            let size = self.chunk()?;
            if size > 0 {
                self.framing = Framing::Chunked(Some(size));
            } else {
                // Trailers carry nothing that a registry client needs.
                let connection = self.connection.as_mut().unwrap();
                let mut line = Vec::new();
                while line != b"\r\n" && line != b"\n" {
                    line.clear();
                    if connection
                        .by_ref()
                        .take(8192)
                        .read_until(b'\n', &mut line)?
                        == 0
                    {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                }
                self.framing = Framing::Done;
            }
        }
        let limit = match self.framing {
            Framing::Done => {
                self.release();
                return Ok(0);
            }
            Framing::Length(left) | Framing::Chunked(Some(left)) => left,
            _ => u64::MAX,
        };
        let want = buffer
            .len()
            .min(usize::try_from(limit).unwrap_or(usize::MAX));
        let connection = self.connection.as_mut().unwrap();
        let count = connection.read(&mut buffer[..want])?;
        if count == 0 && self.framing != Framing::Close {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "server closed the connection early",
            ));
        }
        let left = limit - count as u64;
        match &mut self.framing {
            Framing::Length(size) if left > 0 => *size = left,
            Framing::Length(_) => {
                self.framing = Framing::Done;
                self.release();
            }
            Framing::Chunked(size) if left > 0 => *size = Some(left),
            Framing::Chunked(_) => {
                self.chunk_end()?;
                self.framing = Framing::Chunked(None);
            }
            _ if count == 0 => self.framing = Framing::Done,
            _ => {}
        }
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpListener, thread};

    fn serve(replies: Vec<&'static str>) -> (Origin, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let worker = thread::spawn(move || {
            let mut seen = Vec::new();
            let mut stream = BufReader::new(listener.accept().unwrap().0);
            for reply in replies {
                let mut head = String::new();
                while !head.ends_with("\r\n\r\n") {
                    assert!(stream.read_line(&mut head).unwrap() > 0);
                }
                let size = head
                    .lines()
                    .find_map(|l| l.strip_prefix("Content-Length: "))
                    .map_or(0, |n| n.parse().unwrap());
                let mut body = vec![0; size];
                stream.read_exact(&mut body).unwrap();
                seen.push(head + std::str::from_utf8(&body).unwrap());
                stream.get_mut().write_all(reply.as_bytes()).unwrap();
            }
            seen
        });
        (
            Origin::parse(false, &format!("127.0.0.1:{port}")).unwrap(),
            worker,
        )
    }

    #[test]
    fn registry_alias_dials_loopback_and_preserves_the_host() -> Result<()> {
        let (listener, server) = serve(vec!["HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"]);
        let name = format!("registry.dev.localhost:{}", listener.port);
        let origin = Origin::parse(false, &name)?;
        let client = Client::new(Settings::default());
        assert_eq!(client.get(&origin.url("/v2/"), &[])?.status, 200);
        let seen = server.join().unwrap();
        assert!(seen[0].lines().any(|line| line == format!("Host: {name}")));
        Ok(())
    }

    #[test]
    fn one_connection_carries_every_framing() -> Result<()> {
        let (origin, server) = serve(vec![
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nabcd\r\n3;x=y\r\nefg\r\n0\r\nTrailer: 1\r\n\r\n",
            "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 201 Created\r\nLocation: next?a=b\r\nContent-Length: 0\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nend",
        ]);
        let client = Client::new(Settings::default());
        let mut reply = client.get(&origin.url("/v2/"), &[("Accept", "x")])?;
        assert_eq!(reply.body(7)?, b"abcdefg");
        drop(reply);
        let reply = client.send("PUT", &origin.url("/up/load"), &[], Body::Bytes(b"data"))?;
        assert_eq!(reply.status, 201);
        let next = origin
            .url("/up/load")
            .join(reply.header("location").unwrap())?;
        assert_eq!(next.path, "/up/next?a=b");
        let mut reply = client.send("PUT", &next, &[], Body::Bytes(b"last"))?;
        assert!(reply.body(2).is_err());
        let seen = server.join().unwrap();
        assert!(seen[0].starts_with("GET /v2/ HTTP/1.1\r\nHost: 127.0.0.1:"));
        assert!(seen[1].ends_with("\r\n\r\ndata"));
        assert!(seen[2].starts_with("PUT /up/next?a=b "));
        Ok(())
    }

    #[test]
    fn streamed_bodies_and_replies_until_close_work() -> Result<()> {
        let (origin, server) = serve(vec!["HTTP/1.0 200 OK\r\n\r\nuntil close"]);
        let client = Client::new(Settings::default());
        let mut body = &b"streamed"[..];
        let mut reply = client.send("PUT", &origin.url("/"), &[], Body::Stream(&mut body, 8))?;
        assert!(server.join().unwrap()[0].ends_with("\r\n\r\nstreamed"));
        assert_eq!(reply.body(100)?, b"until close");
        Ok(())
    }

    #[test]
    fn addresses_parse_and_hide_signed_queries() -> Result<()> {
        let url = Url::parse("https://cdn.example/blob?signature=secret")?;
        assert_eq!(url.to_string(), "https://cdn.example/blob");
        assert_eq!(url.origin.port, 443);
        assert_eq!(url.join("//other.example/x")?.origin.host, "other.example");
        assert_eq!(url.join("/v2/")?.to_string(), "https://cdn.example/v2/");
        assert_eq!(Url::parse("http://[::1]:5000")?.origin.host, "::1");
        assert_eq!(
            Url::parse("http://[::1]:5000")?.to_string(),
            "http://[::1]:5000/"
        );
        for bad in [
            "ftp://a/",
            "https:///x",
            "https://user:pw@host/",
            "https://host/a b",
            "https://host:99999/",
            "https://ho st/",
        ] {
            assert!(Url::parse(bad).is_err(), "{bad}");
        }
        Ok(())
    }
}
