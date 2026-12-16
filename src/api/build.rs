//! Docker's classic build endpoint. Like an image transfer, a build lasts for
//! minutes, so a child owns the client's connection: it receives the context,
//! runs Bolt's own engine and reports the output in Docker's JSON stream.
use super::{filters::decode_query_value, query_args_with_limit};
use crate::{
    build::{
        self,
        classic::{Build, Options},
        remote::Files,
    },
    image::name,
    registry::{base64, Credentials},
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{self, BufReader, Cursor, Read, Write},
    os::{fd::AsFd, unix::net::UnixStream},
    path::Path,
    time::Duration,
};

pub(super) const COMMAND: &str = "__build";
const MAX_HEADERS: usize = 48;
const MAX_OPTIONS: usize = 64;
const MAX_LINE: usize = 1024;
const MAX_TEXT: usize = 64 * 1024;

pub(super) fn accepts(method: &str, path: &str) -> bool {
    method == "POST" && path == "/build"
}

enum Length {
    Fixed(u64),
    Chunked,
}

struct Head {
    query: String,
    registries: Option<String>,
    length: Length,
    waits: bool,
    size: usize,
}

impl Head {
    fn parse(input: &[u8]) -> Result<Self> {
        let mut fields = [httparse::EMPTY_HEADER; MAX_HEADERS];
        let mut request = httparse::Request::new(&mut fields);
        let httparse::Status::Complete(size) = request.parse(input)? else {
            bail!("incomplete request");
        };
        let url = request.path.unwrap_or_default();
        let header = |name: &str| {
            request
                .headers
                .iter()
                .find(|h| h.name.eq_ignore_ascii_case(name))
                .map(|h| std::str::from_utf8(h.value).context("invalid request header"))
                .transpose()
        };
        let chunked = header("transfer-encoding")?;
        let length = match (header("content-length")?, chunked) {
            (None, Some(kind)) if kind.eq_ignore_ascii_case("chunked") => Length::Chunked,
            (Some(text), None) => Length::Fixed(text.parse().context("invalid content length")?),
            (None, None) => Length::Fixed(0),
            _ => bail!("unsupported transfer encoding"),
        };
        Ok(Self {
            query: url.split_once('?').map_or("", |(_, query)| query).into(),
            registries: header("x-registry-config")?.map(str::to_owned),
            waits: header("expect")?.is_some_and(|v| v.eq_ignore_ascii_case("100-continue")),
            length,
            size,
        })
    }
}

/// The request body without its chunk framing.
struct Body<R> {
    input: BufReader<R>,
    chunked: bool,
    left: u64,
    done: bool,
}

impl<R: Read> Body<R> {
    fn new(input: R, length: &Length) -> Self {
        let (chunked, left) = match length {
            Length::Chunked => (true, 0),
            Length::Fixed(size) => (false, *size),
        };
        Self {
            input: BufReader::with_capacity(128 * 1024, input),
            chunked,
            left,
            done: !chunked && left == 0,
        }
    }

    fn line(&mut self) -> io::Result<String> {
        let mut line = Vec::new();
        loop {
            let mut byte = [0];
            self.input.read_exact(&mut byte)?;
            if byte[0] == b'\n' {
                break;
            }
            line.push(byte[0]);
            if line.len() > MAX_LINE {
                return Err(io::Error::other("invalid chunk in the request"));
            }
        }
        String::from_utf8(line)
            .map(|line| line.trim_end_matches('\r').to_owned())
            .map_err(|_| io::Error::other("invalid chunk in the request"))
    }
}

impl<R: Read> Read for Body<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.done || buffer.is_empty() {
            return Ok(0);
        }
        if self.left == 0 {
            let line = self.line()?;
            let size = line.split(';').next().unwrap_or_default().trim();
            self.left = u64::from_str_radix(size, 16)
                .map_err(|_| io::Error::other("invalid chunk size in the request"))?;
            if self.left == 0 {
                // Trailers end with an empty line.
                while !self.line()?.is_empty() {}
                self.done = true;
                return Ok(0);
            }
        }
        let wanted = buffer
            .len()
            .min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let count = self.input.read(&mut buffer[..wanted])?;
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= count as u64;
        if self.left == 0 {
            if !self.chunked {
                self.done = true;
            } else if !self.line()?.is_empty() {
                return Err(io::Error::other("invalid chunk in the request"));
            }
        }
        Ok(count)
    }
}

/// Docker clients may compress the context.
fn unpacked<'a>(mut body: impl Read + 'a) -> Result<Box<dyn Read + 'a>> {
    let mut start = Vec::new();
    (&mut body).take(6).read_to_end(&mut start)?;
    let kind = start.clone();
    let body = Cursor::new(start).chain(body);
    Ok(match kind.as_slice() {
        [0x1f, 0x8b, ..] => Box::new(flate2::read::MultiGzDecoder::new(body)),
        [b'B', b'Z', b'h', ..]
        | [0xfd, b'7', b'z', b'X', b'Z', 0]
        | [0x28, 0xb5, 0x2f, 0xfd, ..] => {
            bail!("the build context must be a plain or gzip-compressed tar archive")
        }
        _ => Box::new(body),
    })
}

fn strings(text: &str, what: &str) -> Result<Vec<(String, Option<String>)>> {
    if text.is_empty() || text == "null" {
        return Ok(Vec::new());
    }
    let map: serde_json::Map<String, Value> =
        serde_json::from_str(text).with_context(|| format!("invalid {what}"))?;
    map.into_iter()
        .map(|(name, value)| match value {
            Value::String(value) => Ok((name, Some(value))),
            Value::Null => Ok((name, None)),
            _ => bail!("invalid {what}: {name} is not a text"),
        })
        .collect()
}

struct Request {
    options: Options,
    quiet: bool,
    /// What the engine does not use, for the output.
    notes: Vec<String>,
}

impl Request {
    fn parse(head: &Head) -> Result<Self> {
        // Only tags and host names can appear more than once.
        let (mut tags, mut hosts, mut rest) = (Vec::new(), Vec::new(), Vec::new());
        for pair in head.query.split('&').filter(|pair| !pair.is_empty()) {
            match pair.split_once('=') {
                Some(("t", tag)) => tags.push(tag),
                Some(("extrahosts", host)) => hosts.push(host),
                _ => rest.push(pair),
            }
        }
        let mut options = Options {
            dockerfile: "Dockerfile".into(),
            ..Options::default()
        };
        for tag in tags {
            let tag = decode_query_value(tag)?;
            if tag.is_empty() {
                continue;
            }
            name::validate_new(&tag)?;
            options.tags.push(tag);
        }
        for host in hosts {
            let host = decode_query_value(host)?;
            if !matches!(host.as_str(), "" | "null" | "[]") {
                let host = build::host(&host).context("build option extrahosts")?;
                options.hosts.push(host);
            }
        }
        let mut request = Self {
            options,
            quiet: false,
            notes: Vec::new(),
        };
        for (name, value) in query_args_with_limit(&rest.join("&"), MAX_OPTIONS)? {
            request
                .option(name, &decode_query_value(value)?)
                .with_context(|| format!("build option {name}"))?;
        }
        if let Some(text) = &head.registries {
            request.options.credentials = registries(text)?;
        }
        Ok(request)
    }

    fn option(&mut self, name: &str, value: &str) -> Result<()> {
        let switch = || match value {
            "" | "0" | "false" | "False" => Ok(false),
            "1" | "true" | "True" => Ok(true),
            _ => bail!("expected 0 or 1 instead of {value:?}"),
        };
        let options = &mut self.options;
        match name {
            "dockerfile" if !value.is_empty() => options.dockerfile = value.into(),
            "dockerfile" => {}
            "remote" if !value.is_empty() => options.remote = Some(value.into()),
            "q" => self.quiet = switch()?,
            "nocache" => options.no_cache = switch()?,
            "pull" => options.pull = switch()?,
            // There are no intermediate containers to keep or remove.
            "rm" | "forcerm" => drop(switch()?),
            "target" if !value.is_empty() => options.target = Some(value.into()),
            "buildargs" => {
                // Without a value the argument keeps its default.
                options.args = strings(value, "build arguments")?
                    .into_iter()
                    .filter_map(|(name, value)| Some((name, value?)))
                    .collect();
            }
            "labels" => {
                options.labels = strings(value, "labels")?
                    .into_iter()
                    .map(|(name, value)| (name, value.unwrap_or_default()))
                    .collect();
            }
            "networkmode" => match value {
                "" | "default" | "bridge" => {}
                "none" => options.offline = true,
                _ => bail!("only the default network and none are supported"),
            },
            "platform" if !value.is_empty() => {
                options.platform = Some(crate::build::platform(value)?);
            }
            "version" => ensure!(
                matches!(value, "" | "1"),
                "this server has no BuildKit session, set DOCKER_BUILDKIT=0"
            ),
            "cachefrom" => {
                if !matches!(value, "" | "[]" | "null") {
                    self.notes
                        .push("cache sources are not used, only the local cache".into());
                }
            }
            // Clients send every field. Only a real value is a request.
            _ => ensure!(
                matches!(value, "" | "0" | "[]" | "null" | "{}" | "false"),
                "this option is not supported"
            ),
        }
        Ok(())
    }
}

// Docker's X-Registry-Config header: credentials by registry.
fn registries(text: &str) -> Result<HashMap<String, Credentials>> {
    let invalid = "invalid X-Registry-Config header";
    let bytes = base64::decode(text).context(invalid)?;
    if bytes.is_empty() {
        return Ok(HashMap::new());
    }
    let map: serde_json::Map<String, Value> = serde_json::from_slice(&bytes).context(invalid)?;
    let mut found = HashMap::new();
    for (registry, value) in &map {
        if let Some(credentials) = Credentials::from_json(value)? {
            let host = registry
                .trim_start_matches("https://")
                .trim_start_matches("http://")
                .split('/')
                .next()
                .unwrap_or_default();
            let host = match host {
                "index.docker.io" | "registry-1.docker.io" => "docker.io",
                host => host,
            };
            found.insert(host.to_owned(), credentials);
        }
    }
    Ok(found)
}

struct Reply {
    stream: UnixStream,
    quiet: bool,
    /// The start of a line whose end has not arrived yet.
    partial: Vec<u8>,
}

impl Reply {
    fn refuse(mut self, status: &str, error: &anyhow::Error) {
        let body = json!({"message": format!("{error:#}")}).to_string();
        let _ = write!(
            self.stream,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }

    fn start(&mut self) -> io::Result<()> {
        self.stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n")
    }

    fn send(&mut self, message: &Value) -> bool {
        let line = format!("{message}\r\n");
        let chunk = format!("{:x}\r\n{line}\r\n", line.len());
        self.stream.write_all(chunk.as_bytes()).is_ok()
    }

    fn line(&mut self, text: &str) -> bool {
        self.send(&json!({"stream": text}))
    }

    /// Pass output on without splitting a character.
    fn output(&mut self, bytes: &[u8]) -> bool {
        if self.quiet {
            return true;
        }
        self.partial.extend_from_slice(bytes);
        let end = match self.partial.iter().rposition(|byte| *byte == b'\n') {
            Some(end) => end + 1,
            None if self.partial.len() > MAX_TEXT => self.partial.len(),
            None => return true,
        };
        let text: Vec<u8> = self.partial.drain(..end).collect();
        self.line(&String::from_utf8_lossy(&text))
    }

    fn finish(mut self, result: Result<String>, tags: &[String]) {
        if !self.partial.is_empty() {
            let text = std::mem::take(&mut self.partial);
            self.line(&String::from_utf8_lossy(&text));
        }
        match result {
            Ok(id) if self.quiet => {
                self.line(&format!("sha256:{id}\n"));
            }
            Ok(id) => {
                self.send(&json!({"aux": {"ID": format!("sha256:{id}")}}));
                self.line(&format!("Successfully built {}\n", &id[..12]));
                for tag in tags {
                    self.line(&format!("Successfully tagged {tag}\n"));
                }
            }
            Err(error) => {
                let message = format!("{error:#}");
                self.send(&json!({"errorDetail": {"message": message}, "error": message}));
            }
        }
        let _ = self.stream.write_all(b"0\r\n\r\n");
    }
}

/// The child: standard input has the request so far, and standard output is
/// the client.
pub(crate) fn run(base: &Path) -> Result<i32> {
    crate::runtime::identity::inherit()?;
    let mut input = Vec::new();
    io::stdin().lock().read_to_end(&mut input)?;
    let stream = UnixStream::from(io::stdout().as_fd().try_clone_to_owned()?);
    // The API process has already dropped its copy of this shared flag.
    stream.set_nonblocking(false)?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    stream.set_read_timeout(Some(Duration::from_secs(300)))?;
    let mut reply = Reply {
        stream: stream.try_clone()?,
        quiet: false,
        partial: Vec::new(),
    };
    let parsed = Head::parse(&input).and_then(|head| Ok((Request::parse(&head)?, head)));
    let (request, head) = match parsed {
        Ok(parsed) => parsed,
        Err(error) => {
            reply.refuse("400 Bad Request", &error);
            return Ok(1);
        }
    };
    if head.waits {
        reply.stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
    }
    let body = Cursor::new(input.split_off(head.size)).chain(&stream);
    let mut body = Body::new(body, &head.length);
    let options = &request.options;
    let mut fetched = None;
    // A tar archive can end before the body does. Some clients only read the
    // answer once everything is sent, so the rest is read too.
    let received = match &options.remote {
        Some(address) => options
            .fetch(base, address, &Files::named(&options.dockerfile))
            .and_then(|(remote, worker)| {
                worker.attended::<()>(&stream)?;
                Build::fetched(base, options, fetched.insert(remote))
            }),
        None => {
            unpacked(&mut body).and_then(|context| Build::receive(base, options, context, true))
        }
    };
    let build = match received {
        Ok(build) => build,
        Err(error) => {
            reply.refuse("400 Bad Request", &error);
            return Ok(1);
        }
    };
    reply.quiet = request.quiet;
    reply.start()?;
    for note in &request.notes {
        reply.output(format!("bolt: {note}\n").as_bytes());
    }
    let result = build.run(&stream, |bytes| reply.output(bytes));
    let failed = result.is_err();
    // The context is gone before the client knows that the build is over.
    drop((build, fetched));
    reply.finish(result, &request.options.tags);
    Ok(i32::from(failed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(query: &str, extra: &str) -> Result<Head> {
        Head::parse(
            format!("POST /v1.44/build?{query} HTTP/1.1\r\nHost: x\r\n{extra}\r\n").as_bytes(),
        )
    }

    #[test]
    fn docker_queries_are_understood_and_nothing_is_ignored() {
        let parse = |query: &str| Request::parse(&head(query, "").unwrap());
        let request = parse(
            "buildargs=%7B%22A%22%3A%221%22%2C%22B%22%3Anull%7D&cachefrom=%5B%5D&cgroupparent=&cpuperiod=0\
             &cpuquota=0&cpusetcpus=&cpusetmems=&cpushares=0&dockerfile=sub%2FDockerfile&labels=%7B%22l%22%3A%22v%22%7D\
             &memory=0&memswap=0&networkmode=default&rm=1&shmsize=0&t=a%3A1&t=b&target=x&ulimits=null&version=1",
        )
        .unwrap();
        assert_eq!(request.options.tags, ["a:1", "b"]);
        assert_eq!(request.options.args, [("A".into(), "1".into())]);
        assert_eq!(request.options.labels, [("l".into(), "v".into())]);
        assert_eq!(request.options.dockerfile, "sub/Dockerfile");
        assert_eq!(request.options.target.as_deref(), Some("x"));
        assert!(parse("networkmode=none&q=1").unwrap().options.offline);
        let request = parse("extrahosts=a%3A1.2.3.4&extrahosts=b%3A%3A%3A1").unwrap();
        assert_eq!(request.options.hosts.len(), 2);
        let request = parse("platform=linux%2Friscv64").unwrap();
        assert_eq!(request.options.platform.unwrap().architecture, "riscv64");
        let request = parse("remote=https%3A%2F%2Fx%2Fr.git").unwrap();
        assert_eq!(request.options.remote.as_deref(), Some("https://x/r.git"));
        for bad in [
            "version=2",
            "memory=1000",
            "squash=1",
            "networkmode=host",
            "platform=windows%2Famd64",
            "extrahosts=a%3Ahost-gateway",
            "buildargs=%5B1%5D",
            "buildargs=%7B%22A%22%3A1%7D",
            "nocache=maybe",
            "t=not%20a%20name",
            "unknown=1",
            "q=1&q=0",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn credentials_are_found_by_registry() {
        // {"https://index.docker.io/v1/":{"username":"u","password":"p"},"reg.lan:5000":{}}
        let text = "eyJodHRwczovL2luZGV4LmRvY2tlci5pby92MS8iOnsidXNlcm5hbWUiOiJ1IiwicGFzc3dvcmQiOiJwIn0sInJlZy5sYW46NTAwMCI6e319";
        let found = registries(text).unwrap();
        assert_eq!(found.keys().collect::<Vec<_>>(), ["docker.io"]);
        assert!(registries("!").is_err());
    }

    #[test]
    fn bodies_lose_their_framing() {
        let read = |bytes: &[u8], length: Length| {
            let mut text = String::new();
            Body::new(bytes, &length)
                .read_to_string(&mut text)
                .map(|_| text)
        };
        let chunks = b"3\r\nabc\r\nA;x=y\r\n0123456789\r\n0\r\nT: 1\r\n\r\nrest";
        assert_eq!(read(chunks, Length::Chunked).unwrap(), "abc0123456789");
        assert_eq!(read(b"hello", Length::Fixed(4)).unwrap(), "hell");
        assert_eq!(read(b"", Length::Fixed(0)).unwrap(), "");
        for bad in [
            &b"3\r\nab"[..],
            b"zz\r\n",
            b"3\r\nabcd\r\n0\r\n\r\n",
            b"3\r\nabc\r\n",
        ] {
            assert!(read(bad, Length::Chunked).is_err());
        }
        assert!(read(b"hell", Length::Fixed(5)).is_err());
        for (extra, works) in [
            ("Transfer-Encoding: chunked\r\n", true),
            ("Content-Length: 5\r\n", true),
            ("Content-Length: 5\r\nTransfer-Encoding: chunked\r\n", false),
            ("Content-Length: -5\r\n", false),
            ("Transfer-Encoding: gzip\r\n", false),
        ] {
            assert_eq!(head("", extra).is_ok(), works, "{extra}");
        }
    }

    #[test]
    fn output_arrives_in_whole_lines() {
        let (server, mut client) = UnixStream::pair().unwrap();
        let mut reply = Reply {
            stream: server,
            quiet: false,
            partial: Vec::new(),
        };
        reply.start().unwrap();
        assert!(reply.output("caf\u{e9}".as_bytes().split_at(4).0));
        assert!(reply.output(&"caf\u{e9}".as_bytes()[4..]));
        assert!(reply.output(b"\nnext"));
        reply.finish(Ok("ab".repeat(32)), &["x:1".into()]);
        let mut text = String::new();
        client.read_to_string(&mut text).unwrap();
        assert!(text.contains("{\"stream\":\"caf\u{e9}\\n\"}"), "{text}");
        assert!(text.contains("{\"stream\":\"next\"}"));
        assert!(text.contains("Successfully built abababababab\\n"));
        assert!(text.contains("Successfully tagged x:1\\n") && text.ends_with("0\r\n\r\n"));
    }
}
