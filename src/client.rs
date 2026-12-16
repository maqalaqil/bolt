//! A small blocking HTTP/1.1 client for an engine's local Unix socket. It
//! reads bodies as a stream, so an image never has to fit in memory.
use crate::handover;
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::{
    fs::File,
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::{Path, PathBuf},
    time::Duration,
};

const MAX_HEAD: usize = 16 * 1024;
const MAX_JSON: u64 = 16 * 1024 * 1024;

enum Target {
    Socket(PathBuf),
    /// The server of this store, which starts when it is needed.
    Store(PathBuf),
}

/// An error status from the engine, with the message that came with it.
#[derive(Debug)]
pub(crate) struct Refusal {
    pub(crate) status: u16,
    message: String,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} (HTTP {})", self.message, self.status)
    }
}

impl std::error::Error for Refusal {}

/// The status of a refused request, to tell a missing object from a failure.
pub(crate) fn refused(error: &anyhow::Error) -> Option<u16> {
    error.downcast_ref::<Refusal>().map(|e| e.status)
}

pub(crate) struct Client {
    target: Target,
    timeout: Option<Duration>,
    // Absent before the first request and after a reply that ends the
    // connection or was not read to its end.
    stream: Option<BufReader<UnixStream>>,
    /// Open files that go with the next request.
    files: Vec<OwnedFd>,
}

impl Client {
    pub(crate) fn new(path: &Path, timeout: Option<Duration>) -> Self {
        Self {
            target: Target::Socket(path.to_owned()),
            timeout,
            stream: None,
            files: Vec::new(),
        }
    }

    /// A client without a deadline for the server of a store.
    pub(crate) fn of_store(base: &Path) -> Self {
        Self {
            target: Target::Store(base.to_owned()),
            timeout: None,
            stream: None,
            files: Vec::new(),
        }
    }

    fn connect(&mut self) -> Result<BufReader<UnixStream>> {
        if let Some(stream) = self.stream.take() {
            return Ok(stream);
        }
        let stream = match &self.target {
            Target::Socket(path) => UnixStream::connect(path)
                .with_context(|| format!("connecting to {}", path.display()))?,
            Target::Store(base) => crate::daemon::connect(base)?,
        };
        stream.set_read_timeout(self.timeout)?;
        stream.set_write_timeout(self.timeout)?;
        Ok(BufReader::new(stream))
    }

    /// Let the server of the store mount these host files for the next request.
    /// Open them with `mounts::bind_source`, the server compares the files.
    pub(crate) fn share(&mut self, sources: Vec<File>) -> Result<()> {
        self.files.clear();
        if !sources.is_empty() {
            self.files.push(handover::namespace()?.into());
            self.files.extend(sources.into_iter().map(OwnedFd::from));
        }
        Ok(())
    }

    /// Send one request. `target` must already be escaped.
    pub(crate) fn send(
        &mut self,
        method: &str,
        target: &str,
        body: Option<&Value>,
    ) -> Result<Reply<'_>> {
        let body = body.map(Value::to_string);
        let body = body.as_ref().map(|s| ("application/json", s.as_bytes()));
        self.send_bytes(method, target, body)
    }

    /// Send a body with its content type, for example an image archive.
    pub(crate) fn send_bytes(
        &mut self,
        method: &str,
        target: &str,
        body: Option<(&str, &[u8])>,
    ) -> Result<Reply<'_>> {
        self.request(method, target, "", body)
    }

    fn request(
        &mut self,
        method: &str,
        target: &str,
        headers: &str,
        body: Option<(&str, &[u8])>,
    ) -> Result<Reply<'_>> {
        ensure!(
            target.starts_with('/') && target.bytes().all(|b| b.is_ascii_graphic()),
            "invalid request target"
        );
        let mut stream = self.connect()?;
        let mut head = format!("{method} {target} HTTP/1.1\r\nHost: localhost\r\n{headers}");
        if let Some((kind, _)) = body {
            head.push_str(&format!("Content-Type: {kind}\r\n"));
        }
        let data = body.map_or(&[][..], |(_, data)| data);
        if body.is_some() || method == "POST" {
            head.push_str(&format!("Content-Length: {}\r\n", data.len()));
        }
        head.push_str("\r\n");
        let mut message = head.into_bytes();
        message.extend_from_slice(data);
        let files = std::mem::take(&mut self.files);
        let sent = match files.is_empty() {
            true => 0,
            false => handover::send(stream.get_ref(), &message, &files)?,
        };
        stream.get_mut().write_all(&message[sent..])?;
        let (status, framing, reusable, head) = read_head(&mut stream, method)?;
        Ok(Reply {
            client: self,
            stream: Some(stream),
            status,
            framing,
            reusable,
            head,
        })
    }

    /// One header of the reply to a HEAD request.
    pub(crate) fn head(&mut self, target: &str, header: &'static str) -> Result<Option<String>> {
        // The reply has no body, so an error has no message of its own.
        let mut reply = self.request("HEAD", target, "", None)?;
        let found = std::mem::take(&mut reply.head);
        if !(200..400).contains(&reply.status) {
            let message = format!("the engine refused to look at {target}");
            let status = reply.status;
            bail!(Refusal { status, message });
        }
        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut parsed = httparse::Response::new(&mut headers);
        parsed.parse(&found)?;
        let value = parsed
            .headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(header));
        Ok(value.map(|h| String::from_utf8_lossy(h.value).into_owned()))
    }

    /// Send a body of unknown length while `write` produces it.
    pub(crate) fn upload(
        &mut self,
        target: &str,
        kind: &str,
        write: &mut dyn FnMut(&mut dyn Write) -> Result<()>,
    ) -> Result<()> {
        ensure!(
            target.starts_with('/') && target.bytes().all(|b| b.is_ascii_graphic()),
            "invalid request target"
        );
        let mut stream = self.connect()?;
        let head = format!(
            "PUT {target} HTTP/1.1\r\nHost: localhost\r\nContent-Type: {kind}\r\nTransfer-Encoding: chunked\r\n\r\n"
        );
        stream.get_mut().write_all(head.as_bytes())?;
        let mut chunks = BufWriter::with_capacity(64 * 1024, Chunks(stream.get_mut()));
        let sent = write(&mut chunks).and_then(|()| Ok(chunks.flush()?));
        // Without this, dropping the buffer would write again after an error.
        let (_, _) = chunks.into_parts();
        let sent = sent.and_then(|()| Ok(stream.get_mut().write_all(b"0\r\n\r\n")?));
        if let Err(error) = sent {
            // A server that refuses early closes its side. Its reply says why.
            let broken = error.downcast_ref::<io::Error>().is_some_and(|e| {
                matches!(
                    e.kind(),
                    io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
                )
            });
            if !broken {
                return Err(error);
            }
        }
        let (status, framing, reusable, head) = read_head(&mut stream, "PUT")?;
        let mut reply = Reply {
            client: self,
            stream: Some(stream),
            status,
            framing,
            reusable,
            head,
        }
        .success()?;
        io::copy(&mut reply, &mut io::sink())?;
        Ok(())
    }

    /// Turn a request into a raw connection in both directions, for attach and
    /// exec. Bytes that arrived with the reply are in the buffer.
    pub(crate) fn upgrade(
        &mut self,
        target: &str,
        body: Option<&Value>,
    ) -> Result<BufReader<UnixStream>> {
        let body = body.map(Value::to_string);
        let body = body.as_ref().map(|s| ("application/json", s.as_bytes()));
        let headers = "Connection: Upgrade\r\nUpgrade: tcp\r\n";
        let mut reply = self.request("POST", target, headers, body)?.success()?;
        let stream = reply.stream.take().expect("stream until drop");
        stream.get_ref().set_read_timeout(None)?;
        stream.get_ref().set_write_timeout(None)?;
        Ok(stream)
    }

    /// Send a request and read its JSON reply. An empty reply is null.
    pub(crate) fn json(
        &mut self,
        method: &str,
        target: &str,
        body: Option<&Value>,
    ) -> Result<Value> {
        let mut reply = self.send(method, target, body)?.success()?;
        let mut text = Vec::new();
        reply.by_ref().take(MAX_JSON).read_to_end(&mut text)?;
        ensure!((text.len() as u64) < MAX_JSON, "reply is too large");
        if text.iter().all(u8::is_ascii_whitespace) {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&text).context("invalid JSON in the reply")
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Framing {
    Length(u64),
    /// Bytes left in the current chunk.
    Chunk(u64),
    /// The next bytes are the size line of a chunk.
    Size,
    Close,
    Done,
}

pub(crate) struct Reply<'a> {
    client: &'a mut Client,
    stream: Option<BufReader<UnixStream>>,
    status: u16,
    framing: Framing,
    reusable: bool,
    head: Vec<u8>,
}

/// Frames what is written to it for a body of unknown length.
struct Chunks<'a>(&'a mut UnixStream);

impl Write for Chunks<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        // An empty chunk would end the body.
        if !data.is_empty() {
            self.0
                .write_all(format!("{:x}\r\n", data.len()).as_bytes())?;
            self.0.write_all(data)?;
            self.0.write_all(b"\r\n")?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl Reply<'_> {
    /// Turn an error status into the message that the engine sent with it.
    pub(crate) fn success(mut self) -> Result<Self> {
        if (200..400).contains(&self.status) || self.status == 101 {
            return Ok(self);
        }
        let mut text = Vec::new();
        self.by_ref().take(64 * 1024).read_to_end(&mut text)?;
        let message = serde_json::from_slice::<Value>(&text)
            .ok()
            .and_then(|v| v["message"].as_str().map(str::to_owned))
            .unwrap_or_else(|| String::from_utf8_lossy(&text).trim().to_owned());
        bail!(Refusal {
            status: self.status,
            message,
        })
    }

    fn step(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let stream = self.stream.as_mut().expect("stream until drop");
        loop {
            match self.framing {
                Framing::Done => return Ok(0),
                Framing::Close => {
                    let n = stream.read(buf)?;
                    if n == 0 {
                        self.framing = Framing::Done;
                    }
                    return Ok(n);
                }
                Framing::Length(0) => self.framing = Framing::Done,
                Framing::Chunk(0) => {
                    ensure_crlf(stream)?;
                    self.framing = Framing::Size;
                }
                Framing::Size => {
                    let size = chunk_size(stream)?;
                    if size == 0 {
                        // Bolt, Docker and Kiri send no trailers.
                        ensure_crlf(stream)?;
                        self.framing = Framing::Done;
                    } else {
                        self.framing = Framing::Chunk(size);
                    }
                }
                Framing::Length(ref mut left) | Framing::Chunk(ref mut left) => {
                    let want = usize::try_from(*left).unwrap_or(usize::MAX).min(buf.len());
                    let n = stream.read(&mut buf[..want])?;
                    if n == 0 {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                    *left -= n as u64;
                    return Ok(n);
                }
            }
        }
    }
}

impl Read for Reply<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.step(buf)
    }
}

impl Drop for Reply<'_> {
    fn drop(&mut self) {
        let finished = matches!(self.framing, Framing::Done | Framing::Length(0));
        if self.reusable && finished && self.stream.is_some() {
            self.client.stream = self.stream.take();
        }
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn line(stream: &mut impl BufRead, limit: usize) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    stream.take(limit as u64).read_until(b'\n', &mut line)?;
    if !line.ends_with(b"\n") {
        return Err(invalid("incomplete line in the reply"));
    }
    Ok(line)
}

fn ensure_crlf(stream: &mut impl BufRead) -> io::Result<()> {
    if line(stream, 2)? != b"\r\n" {
        return Err(invalid("invalid chunk in the reply"));
    }
    Ok(())
}

fn chunk_size(stream: &mut impl BufRead) -> io::Result<u64> {
    let line = line(stream, 1024)?;
    match httparse::parse_chunk_size(&line) {
        Ok(httparse::Status::Complete((_, size))) => Ok(size),
        _ => Err(invalid("invalid chunk size in the reply")),
    }
}

type Head = (u16, Framing, bool, Vec<u8>);

fn read_head(stream: &mut impl BufRead, method: &str) -> Result<Head> {
    let mut head = Vec::new();
    loop {
        let line = line(stream, MAX_HEAD).context("the engine closed the connection")?;
        head.extend_from_slice(&line);
        ensure!(head.len() <= MAX_HEAD, "reply headers are too large");
        if line == b"\r\n" {
            break;
        }
    }
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut reply = httparse::Response::new(&mut headers);
    ensure!(reply.parse(&head)?.is_complete(), "incomplete reply");
    let status = reply.code.context("missing status")?;
    let find = |name: &str| {
        reply
            .headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .and_then(|h| std::str::from_utf8(h.value).ok())
    };
    let framing = if method == "HEAD" || matches!(status, 101 | 204 | 304) {
        Framing::Done
    } else if find("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        Framing::Size
    } else if let Some(length) = find("content-length") {
        Framing::Length(length.trim().parse().context("invalid Content-Length")?)
    } else {
        Framing::Close
    };
    let reusable = framing != Framing::Close
        && !find("connection").is_some_and(|v| v.eq_ignore_ascii_case("close"));
    Ok((status, framing, reusable, head))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::net::UnixListener, thread};

    /// Serve the given raw replies, one per request, on one connection each.
    fn serve(name: &str, connections: Vec<Vec<&'static str>>) -> (PathBuf, thread::JoinHandle<()>) {
        let path = std::env::temp_dir().join(format!("bolt-client-{name}-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            for replies in connections {
                let mut stream = BufReader::new(listener.accept().unwrap().0);
                for reply in replies {
                    while line(&mut stream, MAX_HEAD).unwrap() != b"\r\n" {}
                    stream.get_mut().write_all(reply.as_bytes()).unwrap();
                }
            }
        });
        (path, server)
    }

    #[test]
    fn reuses_a_connection_until_the_engine_closes_it() {
        let length = "HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\n{\"a\":1}";
        let chunked = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"b\"\r\n3\r\n:2}\r\n0\r\n\r\n";
        let close = "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n";
        let (path, server) = serve("reuse", vec![vec![length, chunked, close], vec![length]]);
        let mut client = Client::new(&path, Some(Duration::from_secs(5)));
        assert_eq!(client.json("GET", "/x", None).unwrap()["a"], 1);
        assert_eq!(client.json("GET", "/x", None).unwrap()["b"], 2);
        assert!(client.json("GET", "/x", None).unwrap().is_null());
        assert_eq!(client.json("GET", "/x", None).unwrap()["a"], 1);
        server.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn reports_engine_errors_and_rejects_cut_off_replies() {
        let missing = "HTTP/1.1 404 Not Found\r\nContent-Length: 21\r\nConnection: close\r\n\r\n{\"message\":\"no such\"}";
        let short = "HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\n{}";
        let cut = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{}";
        let (path, server) = serve("errors", vec![vec![missing], vec![short], vec![cut]]);
        let mut client = Client::new(&path, Some(Duration::from_secs(5)));
        let error = client.json("GET", "/x", None).unwrap_err().to_string();
        assert_eq!(error, "no such (HTTP 404)");
        assert!(client.json("GET", "/x", None).is_err());
        assert!(client.json("GET", "/x", None).is_err());
        assert!(client.json("GET", "/x y", None).is_err());
        server.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }
}
