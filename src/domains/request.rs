//! Follows the requests of one client connection on their way to a container.
//! Bodies pass unchanged. Each request head gains the forwarding headers that
//! web frameworks use to build links, and the client cannot supply its own.
use anyhow::{bail, ensure, Context, Result};

const MAX_HEAD: usize = 64 * 1024;
const MAX_HEADERS: usize = 128;

#[derive(Debug, PartialEq)]
enum State {
    Head,
    Length(u64),
    /// A chunk size line or a trailer line, up to its newline.
    Size,
    Trailer,
    /// Chunk data together with the line end behind it.
    Chunk(u64),
    /// After an upgrade the protocol is no longer HTTP.
    Raw,
}

pub(super) struct Requests {
    state: State,
    line: Vec<u8>,
    scheme: &'static str,
    host: Option<String>,
}

impl Requests {
    pub(super) fn new(scheme: &'static str) -> Self {
        Self {
            state: State::Head,
            line: Vec::new(),
            scheme,
            host: None,
        }
    }

    /// The host of the first request, without a port. Every later request on
    /// the connection must name the same one.
    pub(super) fn host(&self) -> Option<&str> {
        self.host.as_deref()
    }

    /// Add the bytes to forward for `input` to `out`.
    pub(super) fn pass(&mut self, mut input: &[u8], out: &mut Vec<u8>) -> Result<()> {
        while !input.is_empty() {
            input = match self.state {
                State::Raw => {
                    out.extend_from_slice(input);
                    &[]
                }
                State::Length(left) | State::Chunk(left) => {
                    let n = usize::try_from(left).unwrap_or(usize::MAX).min(input.len());
                    out.extend_from_slice(&input[..n]);
                    let left = left - n as u64;
                    self.state = match (&self.state, left) {
                        (State::Length(_), 0) => State::Head,
                        (State::Chunk(_), 0) => State::Size,
                        (State::Length(_), left) => State::Length(left),
                        (_, left) => State::Chunk(left),
                    };
                    &input[n..]
                }
                State::Head | State::Size | State::Trailer => self.line(input, out)?,
            };
        }
        Ok(())
    }

    fn line<'a>(&mut self, input: &'a [u8], out: &mut Vec<u8>) -> Result<&'a [u8]> {
        let end = input.iter().position(|&b| b == b'\n').map(|at| at + 1);
        let (part, rest) = input.split_at(end.unwrap_or(input.len()));
        let start = self.line.len();
        self.line.extend_from_slice(part);
        ensure!(self.line.len() <= MAX_HEAD, "the request head is too large");
        if end.is_none() {
            return Ok(rest);
        }
        match self.state {
            State::Head => {
                // Find the empty line, which may have arrived in parts.
                let head = &self.line;
                let complete = head.ends_with(b"\r\n\r\n") || head.ends_with(b"\n\n");
                if start == 0 && (part == b"\r\n" || part == b"\n") {
                    self.line.clear(); // allowed before a request
                } else if complete {
                    let head = std::mem::take(&mut self.line);
                    self.state = self.head(&head, out)?;
                }
            }
            State::Size => {
                let size = match httparse::parse_chunk_size(&self.line) {
                    Ok(httparse::Status::Complete((_, size))) => size,
                    _ => bail!("invalid chunk size"),
                };
                out.append(&mut self.line);
                self.state = match size {
                    0 => State::Trailer,
                    size => State::Chunk(size.checked_add(2).context("invalid chunk size")?),
                };
            }
            _ => {
                if self.line == b"\r\n" {
                    self.state = State::Head;
                }
                out.append(&mut self.line);
            }
        }
        Ok(rest)
    }

    fn head(&mut self, head: &[u8], out: &mut Vec<u8>) -> Result<State> {
        let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
        let mut request = httparse::Request::new(&mut headers);
        ensure!(
            request
                .parse(head)
                .context("invalid request")?
                .is_complete(),
            "incomplete request head"
        );
        let is = |header: &httparse::Header, name: &str| header.name.eq_ignore_ascii_case(name);
        let all = |name: &'static str| {
            let values = request.headers.iter().filter(move |h| is(h, name));
            values.map(|h| std::str::from_utf8(h.value).map(str::trim))
        };
        let one = |name: &'static str| -> Result<Option<&str>> {
            let mut values = all(name);
            let first = values.next().transpose()?;
            ensure!(values.next().is_none(), "duplicate {name} header");
            Ok(first)
        };
        let address = one("host")?.context("the request has no Host header")?;
        let host = host(address)?;
        ensure!(
            self.host.as_ref().is_none_or(|first| *first == host),
            "another host on the same connection"
        );
        let length = one("content-length")?;
        let encoding = one("transfer-encoding")?;
        // Two lengths would let two servers see different requests.
        ensure!(
            length.is_none() || encoding.is_none(),
            "ambiguous request length"
        );
        let next = match (length, encoding) {
            _ if one("upgrade")?.is_some() || request.method == Some("CONNECT") => State::Raw,
            (Some(length), _) => {
                ensure!(
                    !length.is_empty() && length.bytes().all(|b| b.is_ascii_digit()),
                    "invalid Content-Length"
                );
                match length.parse()? {
                    0 => State::Head,
                    length => State::Length(length),
                }
            }
            (_, Some(encoding)) => {
                ensure!(
                    encoding.eq_ignore_ascii_case("chunked"),
                    "unsupported transfer encoding"
                );
                State::Size
            }
            _ => State::Head,
        };
        ensure!(
            request.method != Some("CONNECT"),
            "this is not a forward proxy"
        );
        let version = request.version.context("no HTTP version")?;
        let method = request.method.context("no method")?;
        let path = request.path.context("no path")?;
        out.extend_from_slice(format!("{method} {path} HTTP/1.{version}\r\n").as_bytes());
        for header in request.headers.iter() {
            let forwarding = ["forwarded", "x-forwarded-for", "x-forwarded-host"]
                .iter()
                .chain(&["x-forwarded-proto", "x-forwarded-port", "x-real-ip"])
                .any(|name| is(header, name));
            if !forwarding {
                out.extend_from_slice(header.name.as_bytes());
                out.extend_from_slice(b": ");
                out.extend_from_slice(header.value);
                out.extend_from_slice(b"\r\n");
            }
        }
        let scheme = self.scheme;
        out.extend_from_slice(
            format!("X-Forwarded-Proto: {scheme}\r\nX-Forwarded-Host: {address}\r\n\r\n")
                .as_bytes(),
        );
        self.host = Some(host);
        Ok(next)
    }
}

/// The lower-case name in a Host header, without port and trailing dot.
fn host(address: &str) -> Result<String> {
    let (name, port) = address.split_once(':').unwrap_or((address, "80"));
    ensure!(
        !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()),
        "invalid Host header"
    );
    let name = name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase();
    ensure!(!name.is_empty(), "invalid Host header");
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADDED: &str = "X-Forwarded-Proto: https\r\nX-Forwarded-Host: web.bolt.localhost\r\n\r\n";

    fn pass(input: &[u8], step: usize) -> Result<(Requests, Vec<u8>)> {
        let mut requests = Requests::new("https");
        let mut out = Vec::new();
        for part in input.chunks(step) {
            requests.pass(part, &mut out)?;
        }
        Ok((requests, out))
    }

    #[test]
    fn every_request_is_followed_whatever_way_it_is_split() {
        let host = "Host: web.bolt.localhost\r\n";
        let input = format!(
            "POST /a HTTP/1.1\r\n{host}Content-Length: 5\r\nX-Forwarded-Proto: spoofed\r\n\r\nGET /\
             PUT /b HTTP/1.1\r\n{host}Transfer-Encoding: chunked\r\n\r\n\
             3;x=y\r\na\r\n\r\n0\r\nT: 1\r\n\r\n\
             \r\nGET /c HTTP/1.1\r\n{host}\r\n"
        );
        let expected = format!(
            "POST /a HTTP/1.1\r\n{host}Content-Length: 5\r\n{ADDED}GET /\
             PUT /b HTTP/1.1\r\n{host}Transfer-Encoding: chunked\r\n{ADDED}\
             3;x=y\r\na\r\n\r\n0\r\nT: 1\r\n\r\n\
             GET /c HTTP/1.1\r\n{host}{ADDED}"
        );
        for step in 1..=input.len() {
            let (requests, out) = pass(input.as_bytes(), step).unwrap();
            assert_eq!(String::from_utf8(out).unwrap(), expected, "step {step}");
            assert_eq!(requests.state, State::Head, "step {step}");
            assert!(requests.line.is_empty(), "step {step}");
            assert_eq!(requests.host(), Some("web.bolt.localhost"));
        }
    }

    #[test]
    fn upgraded_connections_pass_unchanged() {
        let head = "GET /ws HTTP/1.1\r\nHost: WEB.bolt.localhost.:8080\r\nUpgrade: websocket\r\n";
        let input = [head.as_bytes(), b"\r\n\x81\x00\r\n\r\nraw"].concat();
        let (requests, out) = pass(&input, 7).unwrap();
        assert_eq!(requests.host(), Some("web.bolt.localhost"));
        assert!(out.ends_with(b"\r\n\r\n\x81\x00\r\n\r\nraw"));
    }

    #[test]
    fn ambiguous_requests_are_refused() {
        let host = "Host: a.bolt.localhost\r\n";
        for headers in [
            String::new(),
            format!("{host}{host}"),
            format!("{host}Content-Length: 1\r\nContent-Length: 2\r\n"),
            format!("{host}Content-Length: 1\r\nTransfer-Encoding: chunked\r\n"),
            format!("{host}Content-Length: +1\r\n"),
            format!("{host}Transfer-Encoding: gzip, chunked\r\n"),
            "Host: a:b\r\n".into(),
        ] {
            let input = format!("POST / HTTP/1.1\r\n{headers}\r\n");
            assert!(pass(input.as_bytes(), 9).is_err(), "{headers}");
        }
        let moved = format!("GET / HTTP/1.1\r\n{host}\r\nGET / HTTP/1.1\r\nHost: b\r\n\r\n");
        assert!(pass(moved.as_bytes(), 9).is_err());
        assert!(pass(&vec![b'a'; MAX_HEAD + 1], 4096).is_err());
    }
}
