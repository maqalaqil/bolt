//! Bolt's own upload routes for `bolt import` on a Mac. The program on the Mac
//! reads the other engine there and sends each image and volume through the
//! API socket, so the Linux engine never sees the socket of the other engine.
//! Like a pull, the API process hands the connection to a child (transfer.rs),
//! which reads the upload and answers. Uploads are treated as hostile: a
//! container that mounts the API socket can send them too.
//!
//! - `POST /bolt/import/space` answers `{"Free": BYTES, "Total": BYTES}` for the store.
//! - `POST /bolt/import/image?name=NAME[&replace=1]` takes what `docker save` writes.
//! - `POST /bolt/import/volume?name=NAME` takes a tar archive of the files of a new volume.
use super::{filters::decode_query_value, query_args, refusal};
use crate::{image, migrate};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    ffi::CString,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{ffi::OsStrExt, net::UnixStream},
    path::Path,
    time::Duration,
};

pub(super) const PREFIX: &str = "/bolt/import/";
/// A source engine can prepare an image for minutes before it sends a byte.
const READ_TIME: Duration = Duration::from_secs(15 * 60);

/// An answer with a status that is not 500.
#[derive(Debug)]
struct Status(u16, String);

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}

impl std::error::Error for Status {}

fn status(code: u16, message: impl Into<String>) -> anyhow::Error {
    Status(code, message.into()).into()
}

enum Framing {
    Length(u64),
    /// Bytes left in the current chunk; None before its size line.
    Chunked(Option<u64>),
    Done,
}

/// The body of the request, Content-Length or chunked.
struct Body<R> {
    input: R,
    framing: Framing,
}

impl<R: BufRead> Body<R> {
    fn line(&mut self) -> io::Result<String> {
        let mut line = Vec::new();
        (&mut self.input).take(1024).read_until(b'\n', &mut line)?;
        if !line.ends_with(b"\n") {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "bad chunk line"));
        }
        String::from_utf8(line).map_err(|_| io::ErrorKind::InvalidData.into())
    }
}

impl<R: BufRead> Read for Body<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.framing {
                Framing::Done => return Ok(0),
                Framing::Length(0) => self.framing = Framing::Done,
                Framing::Length(left) => {
                    let want = buf.len().min(left.min(usize::MAX as u64) as usize);
                    let n = self.input.read(&mut buf[..want])?;
                    if n == 0 {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                    self.framing = Framing::Length(left - n as u64);
                    return Ok(n);
                }
                Framing::Chunked(None) => {
                    let line = self.line()?;
                    let size = line.split(';').next().unwrap_or("").trim();
                    let size = u64::from_str_radix(size, 16).map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidData, "bad chunk size")
                    })?;
                    if size == 0 {
                        // Trailer fields end with an empty line.
                        while self.line()?.trim() != "" {}
                        self.framing = Framing::Done;
                    } else {
                        self.framing = Framing::Chunked(Some(size));
                    }
                }
                Framing::Chunked(Some(0)) => {
                    if self.line()?.trim() != "" {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad chunk end"));
                    }
                    self.framing = Framing::Chunked(None);
                }
                Framing::Chunked(Some(left)) => {
                    let want = buf.len().min(left.min(usize::MAX as u64) as usize);
                    let n = self.input.read(&mut buf[..want])?;
                    if n == 0 {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                    self.framing = Framing::Chunked(Some(left - n as u64));
                    return Ok(n);
                }
            }
        }
    }
}

struct Request {
    path: String,
    query: String,
    framing: Framing,
    /// Where the body starts in the bytes the API process had read.
    start: usize,
}

fn parse(input: &[u8]) -> Result<Request> {
    let mut fields = [httparse::EMPTY_HEADER; 64];
    let mut request = httparse::Request::new(&mut fields);
    let httparse::Status::Complete(start) = request.parse(input)? else {
        bail!("incomplete request head");
    };
    let url = request.path.context("no path")?;
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let header = |name: &str| {
        request
            .headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .and_then(|h| std::str::from_utf8(h.value).ok())
    };
    let framing = if header("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked"))
    {
        Framing::Chunked(None)
    } else {
        match header("content-length") {
            Some(length) => Framing::Length(length.trim().parse().context("bad Content-Length")?),
            None => Framing::Done,
        }
    };
    Ok(Request {
        path: path.strip_prefix("/v1.44").unwrap_or(path).to_owned(),
        query: query.to_owned(),
        framing,
        start,
    })
}

/// The name and the replace flag; other keys are refused.
fn options(query: &str) -> Result<(String, bool)> {
    let args = query_args(query).map_err(|e| status(400, format!("{e:#}")))?;
    if let Some(key) = args.keys().find(|key| !matches!(**key, "name" | "replace")) {
        return Err(status(400, format!("unknown query parameter {key:?}")));
    }
    let value = |key| args.get(key).map(|v| decode_query_value(v)).transpose();
    let name = value("name")?.filter(|n| !n.is_empty());
    let name = name.ok_or_else(|| status(400, "name is required"))?;
    let replace = value("replace")?.is_some_and(|v| v == "1" || v == "true");
    Ok((name, replace))
}

fn space(base: &Path) -> Result<Value> {
    let path = CString::new(base.as_os_str().as_bytes())?;
    // SAFETY: a terminated path and a buffer that the call fills.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    ensure!(
        unsafe { libc::statvfs(path.as_ptr(), &mut stat) } == 0,
        io::Error::last_os_error()
    );
    let unit = stat.f_frsize as u64;
    Ok(json!({"Free": stat.f_bavail as u64 * unit, "Total": stat.f_blocks as u64 * unit}))
}

fn handle(base: &Path, request: &Request, body: impl Read + Send) -> Result<Value> {
    let route = request.path.strip_prefix(PREFIX).unwrap_or_default();
    match route {
        "space" => space(base),
        "image" => {
            let (name, replace) = options(&request.query)?;
            let name = image::name::canonical(&name)
                .map_err(|e| status(400, format!("{e:#}")))?
                .into_owned();
            if !replace && image::resolve(base, &name).is_ok() {
                return Err(status(409, format!("Bolt already has an image {name}")));
            }
            let loaded = image::load::load(base, body, Some(&name))?;
            let id = loaded
                .first()
                .context("the archive has no image")?
                .id
                .clone();
            Ok(json!({"Name": name, "Id": format!("sha256:{id}")}))
        }
        "volume" => {
            let (name, replace) = options(&request.query)?;
            ensure!(!replace, status(400, "a volume is never replaced"));
            if base.join("volumes").join(&name).symlink_metadata().is_ok() {
                return Err(status(409, format!("Bolt already has a volume {name}")));
            }
            migrate::receive_volume(base, &name, body)?;
            Ok(json!({"Name": name}))
        }
        _ => Err(status(404, format!("no route {}", request.path))),
    }
}

fn answer(stream: &mut UnixStream, result: &Result<Value>) -> io::Result<()> {
    let (code, body) = match result {
        Ok(value) => (200, value.to_string()),
        Err(e) => {
            let code = e.downcast_ref::<Status>().map_or(500, |s| s.0);
            (code, json!({"message": format!("{e:#}")}).to_string())
        }
    };
    let reason = match code {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        409 => "Conflict",
        _ => "Internal Server Error",
    };
    write!(
        stream,
        "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}

/// The child: `input` is what the API process read, `stream` the client.
pub(super) fn run(base: &Path, input: &[u8], mut stream: UnixStream) -> Result<i32> {
    stream.set_read_timeout(Some(READ_TIME))?;
    let request = parse(input)?;
    let source = BufReader::with_capacity(
        256 * 1024,
        io::Cursor::new(input[request.start..].to_vec()).chain(stream.try_clone()?),
    );
    let mut body = Body {
        input: source,
        framing: match request.framing {
            Framing::Length(n) => Framing::Length(n),
            Framing::Chunked(n) => Framing::Chunked(n),
            Framing::Done => Framing::Done,
        },
    };
    let result = handle(base, &request, &mut body);
    // Read what the handler left, so that the client sees the answer and not
    // a reset. A failed upload is cut off after a while. A volume is read to
    // its end by the process that writes it, so this copy of the reader is
    // behind.
    let volume = request.path.ends_with("/volume");
    let complete = result.is_ok() && (volume || io::copy(&mut body, &mut io::sink()).is_ok());
    if let Err(e) = &result {
        eprintln!("bolt: import through the API: {e:#}");
    }
    answer(&mut stream, &result)?;
    if !complete {
        let _ = refusal::close(&stream);
    }
    Ok(i32::from(result.is_err()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(raw: &str) -> io::Result<Vec<u8>> {
        let request = parse(raw.as_bytes()).unwrap();
        let mut out = Vec::new();
        Body {
            input: BufReader::new(&raw.as_bytes()[request.start..]),
            framing: request.framing,
        }
        .read_to_end(&mut out)?;
        Ok(out)
    }

    #[test]
    fn bodies_end_where_their_framing_says() {
        let head = "POST /v1.44/bolt/import/volume?name=a HTTP/1.1\r\n";
        assert_eq!(
            body(&format!("{head}Content-Length: 3\r\n\r\nabcdef")).unwrap(),
            b"abc"
        );
        let chunked = format!("{head}Transfer-Encoding: chunked\r\n\r\n3;x=y\r\nabc\r\n2\r\nde\r\n0\r\nT: 1\r\n\r\nrest");
        assert_eq!(body(&chunked).unwrap(), b"abcde");
        assert_eq!(body(&format!("{head}\r\n")).unwrap(), b"");
        for bad in [
            format!("{head}Content-Length: 9\r\n\r\nabc"),
            format!("{head}Transfer-Encoding: chunked\r\n\r\nzz\r\nabc"),
            format!("{head}Transfer-Encoding: chunked\r\n\r\n3\r\nabcX\r\n0\r\n\r\n"),
            format!("{head}Transfer-Encoding: chunked\r\n\r\n3\r\nab"),
        ] {
            assert!(body(&bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            parse(head.as_bytes())
                .err()
                .map(|e| e.to_string())
                .as_deref(),
            Some("incomplete request head")
        );
    }

    #[test]
    fn queries_need_a_name_and_nothing_unknown() {
        assert_eq!(options("name=a%2Fb%3A1").unwrap(), ("a/b:1".into(), false));
        assert_eq!(options("name=x&replace=1").unwrap(), ("x".into(), true));
        for bad in ["", "name=", "name=a&other=1", "replace=1"] {
            let e = options(bad).unwrap_err();
            assert_eq!(e.downcast_ref::<Status>().map(|s| s.0), Some(400), "{bad}");
        }
    }
}
