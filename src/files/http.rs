//! The helper answers one request on the connection that it received.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(30);
const BUFFER: usize = 128 << 10;

/// How the client marks the end of its request body.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum Framing {
    Length(u64),
    Chunked,
}

pub(super) struct Client(UnixStream);

impl Client {
    pub(super) fn new(stream: UnixStream) -> Result<Self> {
        // The API server uses the same open connection without blocking. It
        // has already given it up.
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        Ok(Self(stream))
    }

    pub(super) fn body(&self, received: Vec<u8>, framing: Framing) -> Result<Body> {
        let input = io::Cursor::new(received).chain(self.0.try_clone()?);
        let left = match framing {
            Framing::Length(size) => size,
            Framing::Chunked => 0,
        };
        Ok(Body {
            input: BufReader::with_capacity(BUFFER, Box::new(input)),
            chunked: framing == Framing::Chunked,
            started: false,
            left,
        })
    }

    pub(super) fn reply(&self, code: u16, body: Option<serde_json::Value>) -> io::Result<()> {
        let reason = match code {
            200 => "OK",
            400 => "Bad Request",
            404 => "Not Found",
            _ => "Internal Server Error",
        };
        let body = body.map(|body| body.to_string()).unwrap_or_default();
        write!(
            &self.0,
            "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    pub(super) fn fail(&self, code: u16, message: &str) -> io::Result<()> {
        self.reply(code, Some(json!({"message":message})))
    }

    pub(super) fn empty(&self, headers: &str) -> io::Result<()> {
        write!(
            &self.0,
            "HTTP/1.1 200 OK\r\n{headers}Content-Length: 0\r\nConnection: close\r\n\r\n"
        )
    }

    pub(super) fn proceed(&self) -> io::Result<()> {
        (&self.0).write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
    }

    /// The client sees an incomplete response unless the result is finished.
    pub(super) fn stream(&self, headers: &str) -> Result<Chunks> {
        write!(
            &self.0,
            "HTTP/1.1 200 OK\r\n{headers}Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
        )?;
        Ok(BufWriter::with_capacity(
            BUFFER,
            Frames(self.0.try_clone()?),
        ))
    }

    pub(super) fn connection(&self) -> &UnixStream {
        &self.0
    }

    /// Closing a connection with unread input would discard the response.
    pub(super) fn close(mut self) {
        let _ = self.0.shutdown(Shutdown::Write);
        let _ = self.0.set_read_timeout(Some(Duration::from_secs(1)));
        let end = Instant::now() + TIMEOUT;
        let mut ignored = vec![0; BUFFER];
        while Instant::now() < end {
            match self.0.read(&mut ignored) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
    }
}

pub(super) type Chunks = BufWriter<Frames>;

pub(super) struct Frames(UnixStream);

impl Write for Frames {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if !data.is_empty() {
            write!(self.0, "{:x}\r\n", data.len())?;
            self.0.write_all(data)?;
            self.0.write_all(b"\r\n")?;
        }
        Ok(data.len())
    }

    // Every write already reached the socket.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn finish(chunks: Chunks) -> Result<()> {
    let mut frames = chunks.into_inner().map_err(|e| e.into_error())?;
    Ok(frames.0.write_all(b"0\r\n\r\n")?)
}

pub(super) struct Body {
    input: BufReader<Box<dyn Read>>,
    chunked: bool,
    started: bool,
    left: u64,
}

impl Body {
    fn line(&mut self) -> Result<String> {
        let mut line = String::new();
        (&mut self.input).take(4096).read_line(&mut line)?;
        Ok(line
            .strip_suffix("\r\n")
            .context("invalid chunk")?
            .to_owned())
    }

    fn next_chunk(&mut self) -> Result<()> {
        if self.started {
            ensure!(self.line()?.is_empty(), "invalid chunk");
        }
        self.started = true;
        let line = self.line()?;
        let size = line.split(';').next().unwrap_or_default().trim();
        ensure!(
            !size.is_empty() && size.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid chunk size"
        );
        self.left = u64::from_str_radix(size, 16)?;
        if self.left == 0 {
            self.chunked = false;
            // Trailers carry nothing of interest.
            while !self.line()?.is_empty() {}
        }
        Ok(())
    }
}

impl Read for Body {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 && self.chunked && !buffer.is_empty() {
            self.next_chunk().map_err(io::Error::other)?;
        }
        let size = buffer
            .len()
            .min(usize::try_from(self.left).unwrap_or(usize::MAX));
        if size == 0 {
            return Ok(0);
        }
        let count = self.input.read(&mut buffer[..size])?;
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= count as u64;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(framing: Framing, received: &[u8], sent: &[u8]) -> io::Result<Vec<u8>> {
        let (mut peer, stream) = UnixStream::pair()?;
        peer.write_all(sent)?;
        peer.shutdown(Shutdown::Write)?;
        let client = Client::new(stream).unwrap();
        let mut body = client.body(received.to_vec(), framing).unwrap();
        let mut data = Vec::new();
        body.read_to_end(&mut data).map(|_| data)
    }

    #[test]
    fn bodies_end_where_their_framing_says() -> io::Result<()> {
        assert_eq!(read(Framing::Length(5), b"he", b"llo, next")?, b"hello");
        assert_eq!(
            read(
                Framing::Chunked,
                b"5\r\nhel",
                b"lo\r\nA;x=y\r\n 123456789\r\n0\r\nT: v\r\n\r\nnext"
            )?,
            b"hello 123456789"
        );
        assert_eq!(read(Framing::Chunked, b"0\r\n\r\n", b"")?, b"");
        for (framing, data) in [
            (Framing::Length(9), &b"short"[..]),
            (Framing::Chunked, b"5\r\nhel"),
            (Framing::Chunked, b"5\r\nhello"),
            (Framing::Chunked, b"-5\r\nhello\r\n0\r\n\r\n"),
            (Framing::Chunked, b"5\r\nhello0\r\n\r\n"),
        ] {
            assert!(read(framing, b"", data).is_err(), "{data:?}");
        }
        Ok(())
    }
}
