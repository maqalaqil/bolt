//! A small blocking HTTP/1.1 client for an engine's local Unix socket. It
//! reads bodies as a stream, so an image never has to fit in memory.
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::Duration,
};

const MAX_HEAD: usize = 16 * 1024;
const MAX_JSON: u64 = 16 * 1024 * 1024;
const UPLOAD_CHUNK: usize = 256 * 1024;

pub(crate) struct Client {
    path: PathBuf,
    timeout: Option<Duration>,
    // Absent before the first request and after a reply that ends the
    // connection or was not read to its end.
    stream: Option<BufReader<UnixStream>>,
}

impl Client {
    pub(crate) fn new(path: &Path, timeout: Option<Duration>) -> Self {
        Self {
            path: path.to_owned(),
            timeout,
            stream: None,
        }
    }

    fn connect(&mut self) -> Result<BufReader<UnixStream>> {
        if let Some(stream) = self.stream.take() {
            return Ok(stream);
        }
        let stream = UnixStream::connect(&self.path)
            .with_context(|| format!("connecting to {}", self.path.display()))?;
        stream.set_read_timeout(self.timeout)?;
        stream.set_write_timeout(self.timeout)?;
        Ok(BufReader::new(stream))
    }

    /// Keep a verified socket for the next request. A fresh connection
    /// might reach a different server if the socket path was replaced.
    pub(crate) fn require_connection(&self, timeout: Duration) -> Result<()> {
        let stream = self
            .stream
            .as_ref()
            .context("server closed the verified connection")?;
        stream.get_ref().set_read_timeout(Some(timeout))?;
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
        ensure!(
            target.starts_with('/') && target.bytes().all(|b| b.is_ascii_graphic()),
            "invalid request target"
        );
        let mut stream = self.connect()?;
        let mut head = format!("{method} {target} HTTP/1.1\r\nHost: localhost\r\n");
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
        stream.get_mut().write_all(&message)?;
        let (status, framing, reusable, logs) = read_head(&mut stream, method)?;
        Ok(Reply {
            client: self,
            stream: Some(stream),
            status,
            framing,
            reusable,
            logs,
        })
    }

    /// Send a body of unknown length from a reader, in chunks. A server may
    /// refuse before it has read everything; its answer still counts. If the
    /// reader fails, the body ends without its last chunk, so the server sees
    /// an incomplete upload. Used by `bolt import` on a Mac (macos/import).
    #[allow(dead_code)]
    pub(crate) fn send_stream(
        &mut self,
        target: &str,
        kind: &str,
        body: &mut dyn Read,
    ) -> Result<Reply<'_>> {
        ensure!(
            target.starts_with('/') && target.bytes().all(|b| b.is_ascii_graphic()),
            "invalid request target"
        );
        let mut stream = self.connect()?;
        let head = format!(
            "POST {target} HTTP/1.1\r\nHost: localhost\r\nContent-Type: {kind}\r\n\
             Transfer-Encoding: chunked\r\n\r\n"
        );
        let mut source_failed = None;
        let sent = (|| -> io::Result<()> {
            let socket = stream.get_mut();
            socket.write_all(head.as_bytes())?;
            let mut buf = vec![0; UPLOAD_CHUNK];
            loop {
                let n = match body.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        source_failed = Some(e);
                        return socket.shutdown(std::net::Shutdown::Write);
                    }
                };
                socket.write_all(format!("{n:x}\r\n").as_bytes())?;
                socket.write_all(&buf[..n])?;
                socket.write_all(b"\r\n")?;
            }
            socket.write_all(b"0\r\n\r\n")
        })();
        // A truncated upload cannot succeed. Drop this connection without
        // waiting for a peer that may still expect the terminating chunk.
        if let Some(e) = source_failed {
            return Err(e).context("reading what to send");
        }
        let answer = read_head(&mut stream, "POST");
        let (status, framing, reusable, logs) = match (sent, answer) {
            (_, Ok(head)) if head.0 >= 400 => head,
            (Err(e), _) => return Err(e).context("sending the request body"),
            (Ok(()), answer) => answer?,
        };
        Ok(Reply {
            client: self,
            stream: Some(stream),
            status,
            framing,
            reusable,
            logs,
        })
    }

    /// Send a request that turns the connection into a byte stream in both
    /// directions. Returns the bytes that arrived with the reply, too.
    pub(crate) fn upgrade(
        &mut self,
        target: &str,
        body: Option<&Value>,
    ) -> Result<(UnixStream, Vec<u8>)> {
        let mut stream = self.connect()?;
        let body = body.map(Value::to_string).unwrap_or_default();
        let head = format!(
            "POST {target} HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.get_mut().write_all(head.as_bytes())?;
        let (status, framing, reusable, logs) = read_head(&mut stream, "POST")?;
        if status != 101 {
            let reply = Reply {
                client: self,
                stream: Some(stream),
                status,
                framing,
                reusable,
                logs,
            };
            reply.success()?;
            bail!("the engine did not open a stream (HTTP {status})");
        }
        let early = stream.buffer().to_vec();
        let stream = stream.into_inner();
        stream.set_read_timeout(None)?;
        stream.set_write_timeout(None)?;
        Ok((stream, early))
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

/// The payload format comes from the server. A raw terminal can output
/// bytes that look exactly like Docker stream frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LogHeaders {
    pub raw: bool,
    pub truncated: bool,
}

pub(crate) struct Reply<'a> {
    client: &'a mut Client,
    stream: Option<BufReader<UnixStream>>,
    status: u16,
    framing: Framing,
    reusable: bool,
    pub(crate) logs: Option<LogHeaders>,
}

impl Reply<'_> {
    // Used by `bolt import` on a Mac (macos/import).
    #[allow(dead_code)]
    pub(crate) fn status(&self) -> u16 {
        self.status
    }

    /// Turn an error status into the message that the engine sent with it.
    pub(crate) fn success(mut self) -> Result<Self> {
        if (200..400).contains(&self.status) {
            return Ok(self);
        }
        let mut text = Vec::new();
        self.by_ref().take(64 * 1024).read_to_end(&mut text)?;
        let message = serde_json::from_slice::<Value>(&text)
            .ok()
            .and_then(|v| v["message"].as_str().map(str::to_owned))
            .unwrap_or_else(|| String::from_utf8_lossy(&text).trim().to_owned());
        bail!("{message} (HTTP {})", self.status)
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
        if self.reusable && finished {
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

fn read_head(
    stream: &mut impl BufRead,
    method: &str,
) -> Result<(u16, Framing, bool, Option<LogHeaders>)> {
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
    let framing = if method == "HEAD" || status == 204 || status == 304 {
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
    let logs = match (find("content-type"), find("x-bolt-logs-truncated")) {
        (Some(kind), Some(value @ ("true" | "false"))) if framing != Framing::Close => match kind {
            "application/vnd.docker.raw-stream" | "application/vnd.docker.multiplexed-stream" => {
                Some(LogHeaders {
                    raw: kind.ends_with(".raw-stream"),
                    truncated: value == "true",
                })
            }
            _ => None,
        },
        _ => None,
    };
    Ok((status, framing, reusable, logs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::net::UnixListener, thread};

    #[test]
    fn log_headers_distinguish_terminal_and_multiplexed_snapshots() {
        for (kind, raw, framing) in [
            ("raw", true, "Content-Length: 2"),
            ("multiplexed", false, "Transfer-Encoding: chunked"),
        ] {
            let data = format!("HTTP/1.1 200 OK\r\nContent-Type: application/vnd.docker.{kind}-stream\r\nX-Bolt-Logs-Truncated: true\r\n{framing}\r\n\r\n");
            let (_, _, _, logs) = read_head(&mut data.as_bytes(), "GET").unwrap();
            assert_eq!(
                logs,
                Some(LogHeaders {
                    raw,
                    truncated: true
                })
            );
        }
        let mut bad =
            &b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 0\r\n\r\n"[..];
        assert_eq!(read_head(&mut bad, "GET").unwrap().3, None);
    }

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

    /// Reads one chunked upload and answers with how many bytes arrived.
    fn receiver(
        name: &str,
        aborted: Option<std::sync::mpsc::Receiver<()>>,
    ) -> (PathBuf, thread::JoinHandle<(Vec<u8>, bool)>) {
        let path = std::env::temp_dir().join(format!("bolt-upload-{name}-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let mut stream = BufReader::new(listener.accept().unwrap().0);
            while line(&mut stream, MAX_HEAD).unwrap() != b"\r\n" {}
            let mut body = Vec::new();
            let complete = loop {
                let Ok(size) = chunk_size(&mut stream) else {
                    break false;
                };
                if size == 0 {
                    break ensure_crlf(&mut stream).is_ok();
                }
                let start = body.len();
                body.resize(start + size as usize, 0);
                if stream.read_exact(&mut body[start..]).is_err()
                    || ensure_crlf(&mut stream).is_err()
                {
                    break false;
                }
            };
            if complete {
                let reply = format!("{{\"Bytes\":{}}}", body.len());
                write!(
                    stream.get_mut(),
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{reply}",
                    reply.len()
                )
                .unwrap();
            } else {
                // Simulate a peer that sends no reply for an incomplete body.
                // The caller must observe its read error before we close.
                aborted
                    .expect("unexpectedly incomplete upload")
                    .recv_timeout(Duration::from_secs(5))
                    .expect("client waited for an upload reply after a source error");
            }
            (body, complete)
        });
        (path, server)
    }

    #[test]
    fn uploads_stream_in_chunks_and_a_failing_source_ends_them_incomplete() {
        let data: Vec<u8> = (0..UPLOAD_CHUNK * 2 + 77).map(|i| i as u8).collect();
        let (path, server) = receiver("whole", None);
        let mut client = Client::new(&path, Some(Duration::from_secs(10)));
        let mut reply = client
            .send_stream("/up", "application/x-tar", &mut &data[..])
            .unwrap()
            .success()
            .unwrap();
        let mut text = String::new();
        reply.read_to_string(&mut text).unwrap();
        assert_eq!(text, format!("{{\"Bytes\":{}}}", data.len()));
        assert_eq!(server.join().unwrap(), (data, true));
        std::fs::remove_file(path).unwrap();

        struct Broken(usize);
        impl Read for Broken {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.0 == 0 {
                    return Err(io::Error::other("source went away"));
                }
                let n = self.0.min(buf.len());
                self.0 -= n;
                buf[..n].fill(1);
                Ok(n)
            }
        }
        let (failed, aborted) = std::sync::mpsc::channel();
        let (path, server) = receiver("broken", Some(aborted));
        let mut client = Client::new(&path, Some(Duration::from_secs(10)));
        let error = client
            .send_stream("/up", "application/x-tar", &mut Broken(1000))
            .err()
            .unwrap();
        assert!(
            format!("{error:#}").contains("source went away"),
            "{error:#}"
        );
        failed.send(()).unwrap();
        assert_eq!(server.join().unwrap(), (vec![1; 1000], false));
        std::fs::remove_file(path).unwrap();
    }
}
