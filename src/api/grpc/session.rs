//! The client's side of a build. Docker opens a second connection on which
//! the roles are swapped: the server asks for files, secrets and credentials.
mod export;
use super::wire::{fields, send, Incoming, Message};
use crate::{
    build::{beneath, classic::Record},
    exec,
    registry::Credentials,
};
use anyhow::{bail, ensure, Context, Result};
use bytes::Bytes;
use h2::client::{ResponseFuture, SendRequest};
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, DirBuilder, File},
    io::{self, Read, Seek, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::DirBuilderExt,
            net::{UnixListener, UnixStream},
        },
    },
    path::Path,
    time::{Duration, Instant},
};
use tokio::io::AsyncWriteExt;

/// The client's name for the main context.
pub const MAIN: &str = "context";
const MAX_FILES: usize = 1 << 20;
/// Files are asked for ahead of time, up to these limits.
const MAX_AHEAD: usize = 256;
const MAX_AHEAD_BYTES: u64 = 8 << 20;
const MAX_KEY: u64 = 4096;
const WAIT: Duration = Duration::from_secs(20);

fn valid(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn directory(base: &Path) -> Result<File> {
    private(&base.join("build").join("sessions"))
}

pub(super) fn private(path: &Path) -> Result<File> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    Ok(File::open(path)?)
}

// A store's path can be longer than a socket's path may be.
pub(super) fn socket(directory: &File, id: impl AsRef<Path>) -> std::path::PathBuf {
    Path::new(&beneath::proc_path(directory)).join(id)
}

/// A file that disappears with its last user.
pub fn scratch(base: &Path, kind: &str) -> Result<File> {
    let directory = base.join("build").join("sessions");
    private(&directory)?;
    let name = directory.join(format!("{kind}-{}", std::process::id()));
    let file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&name)?;
    fs::remove_file(name)?;
    Ok(file)
}

/// Keep a session until a build takes its connection, or the client leaves.
pub fn offer(base: &Path, id: &str, project: &str, client: &UnixStream) -> Result<()> {
    ensure!(valid(id), "invalid session ID");
    let directory = directory(base)?;
    let path = socket(&directory, id);
    let listener = UnixListener::bind(&path).context("this session exists already")?;
    let mut fds = [
        (listener.as_raw_fd(), libc::POLLIN),
        (client.as_raw_fd(), libc::POLLRDHUP),
    ]
    .map(|(fd, events)| libc::pollfd {
        fd,
        events,
        revents: 0,
    });
    // SAFETY: the list and its descriptors stay live during the call.
    while unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
        let error = io::Error::last_os_error();
        ensure!(error.kind() == io::ErrorKind::Interrupted, error);
    }
    let given = if fds[0].revents != 0 {
        let (mut taker, _) = listener.accept()?;
        exec::send_fds_raw(&taker, [client.as_raw_fd()])
            .and_then(|()| Ok(taker.write_all(project.as_bytes())?))
    } else {
        Ok(())
    };
    fs::remove_file(path)?;
    given
}

#[derive(Clone)]
pub struct Session {
    requests: SendRequest<Bytes>,
    /// The client's name for the directory that it builds.
    project: String,
}

impl Session {
    /// The session can arrive a moment after the build that uses it.
    pub async fn open(base: &Path, id: &str) -> Result<Self> {
        ensure!(valid(id), "invalid session ID");
        let directory = directory(base)?;
        let path = socket(&directory, id);
        let deadline = Instant::now() + WAIT;
        let holder = loop {
            match UnixStream::connect(&path) {
                Ok(holder) => break holder,
                Err(_) if Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                Err(error) => return Err(error).context("the client opened no session"),
            }
        };
        let [client] = exec::receive_fds(&holder)?;
        let mut project = String::new();
        holder.take(MAX_KEY).read_to_string(&mut project)?;
        let client = UnixStream::from(client);
        client.set_nonblocking(true)?;
        let (requests, connection) = h2::client::Builder::new()
            .initial_window_size(8 << 20)
            .initial_connection_window_size(32 << 20)
            .max_frame_size(1 << 20)
            .handshake(tokio::net::UnixStream::from_std(client)?)
            .await
            .context("opening the client's session")?;
        // It ends with the client, and calls in progress report that.
        tokio::task::spawn_local(connection);
        Ok(Self { requests, project })
    }

    pub(super) async fn call(
        &self,
        path: &str,
        options: &[(&str, &str)],
    ) -> Result<(h2::SendStream<Bytes>, ResponseFuture)> {
        let mut request = http::Request::post(format!("http://localhost{path}"))
            .header("content-type", "application/grpc")
            .header("te", "trailers");
        for (name, value) in options {
            request = request.header(*name, *value);
        }
        let mut requests = self.requests.clone().ready().await?;
        let (response, sender) = requests.send_request(request.body(())?, false)?;
        Ok((sender, response))
    }

    /// `None` if the client does not have what was asked for.
    pub(super) async fn ask(&self, path: &str, message: &Message) -> Result<Option<Bytes>> {
        let (mut sender, response) = self.call(path, &[]).await?;
        send(&mut sender, message).await?;
        sender.send_data(Bytes::new(), true)?;
        let (head, body) = response.await?.into_parts();
        let mut body = Incoming::new(body);
        let reply = body.next().await?;
        let trailers = body.trailers().await?.unwrap_or(head.headers);
        match status(&trailers) {
            (0, _) => Ok(Some(reply.unwrap_or_default())),
            // Not found, and not implemented.
            (5 | 12, _) => Ok(None),
            (_, text) => bail!("{text}"),
        }
    }

    pub async fn secret(&self, id: &str) -> Result<Option<Vec<u8>>> {
        let request = Message::default().bytes(1, id.as_bytes());
        let path = "/moby.buildkit.secrets.v1.Secrets/GetSecret";
        let Some(reply) = self.ask(path, &request).await? else {
            return Ok(None);
        };
        let mut secret = Vec::new();
        fields(&reply, |number, value| {
            if number == 1 {
                secret = value.bytes()?.to_vec();
            }
            Ok(())
        })?;
        Ok(Some(secret))
    }

    pub async fn credentials(&self, registry: &str) -> Result<Option<Credentials>> {
        let host = match registry {
            "docker.io" => "registry-1.docker.io",
            host => host,
        };
        let request = Message::default().bytes(1, host.as_bytes());
        let path = "/moby.filesync.v1.Auth/Credentials";
        let Some(reply) = self.ask(path, &request).await? else {
            return Ok(None);
        };
        let (mut user, mut password) = (String::new(), String::new());
        fields(&reply, |number, value| {
            match number {
                1 => user = value.text()?,
                2 => password = value.text()?,
                _ => {}
            }
            Ok(())
        })?;
        Ok(match (user.is_empty(), password.is_empty()) {
            (_, true) => None,
            (true, false) => Some(Credentials::Identity(password)),
            (false, false) => Some(Credentials::Password { user, password }),
        })
    }

    /// One small file, if the client has it.
    pub async fn file(&self, place: &str, name: &str, limit: u64) -> Result<Option<String>> {
        let options = [("dir-name", place), ("followpaths", name)];
        let mut transfer = Transfer::start(self, &options).await?;
        let files = transfer.list().await?;
        let found = files
            .iter()
            .position(|file| file.path == name && file.kind() == Kind::File);
        let Some(at) = found else {
            transfer.finish().await?;
            return Ok(None);
        };
        ensure!(files[at].size <= limit, "{name} is too large");
        transfer.request(at).await?;
        let mut text = Vec::new();
        while let Some((id, data)) = transfer.data().await? {
            ensure!(id == at, "unexpected file from the client");
            if data.is_empty() {
                break;
            }
            text.extend_from_slice(&data);
            ensure!(text.len() as u64 <= limit, "{name} is too large");
        }
        transfer.finish().await?;
        Ok(Some(
            String::from_utf8(text).with_context(|| format!("{name} is not UTF-8 text"))?,
        ))
    }

    /// Receive a file that the client offers under this path.
    pub async fn upload(&self, base: &Path, path: &str) -> Result<File> {
        let file = scratch(base, "upload")?;
        let options = [("urlpath", path), ("urlhost", "buildkit-session")];
        let (mut sender, response) = self.call("/moby.upload.v1.Upload/Pull", &options).await?;
        sender.send_data(Bytes::new(), true)?;
        let (head, body) = response.await?.into_parts();
        let mut body = Incoming::new(body);
        while let Some(message) = body.next().await? {
            fields(&message, |number, value| {
                if number == 1 {
                    (&file).write_all(value.bytes()?)?;
                }
                Ok(())
            })?;
        }
        let trailers = body.trailers().await?.unwrap_or(head.headers);
        let (code, text) = status(&trailers);
        ensure!(code == 0, "{text}");
        (&file).rewind()?;
        Ok(file)
    }

    /// Ask what is in a directory of the client.
    pub async fn list(&self, place: &str, excluded: &[String]) -> Result<Listing> {
        let mut options = vec![("dir-name", place)];
        options.extend(excluded.iter().map(|p| ("exclude-patterns", p.as_str())));
        let mut transfer = Transfer::start(self, &options).await?;
        let files = transfer.list().await?;
        Ok(Listing {
            transfer,
            files,
            place: place.to_owned(),
        })
    }
}

/// The files of the context, before any of them is sent.
pub struct Listing {
    transfer: Transfer,
    files: Vec<Stat>,
    place: String,
}

impl Listing {
    /// What identifies the same directory in the next build.
    pub fn project(&self, session: &Session) -> String {
        let place = match self.place.as_str() {
            MAIN => String::new(),
            place => format!("extra {place} "),
        };
        if !session.project.is_empty() {
            return format!("{place}key {}", session.project);
        }
        let top = self.files.iter().filter(|file| !file.path.contains('/'));
        top.fold(format!("{place}names"), |text, file| {
            text + "/" + &file.path
        })
    }

    pub fn records(&self) -> Vec<Record> {
        let record = |file: &Stat| Record {
            path: file.path.clone(),
            mode: file.mode,
            size: file.size,
            mtime: file.mtime,
            plain: file.kind() == Kind::File,
        };
        self.files.iter().map(record).collect()
    }

    /// Write the context to `output` as a tar archive, without the files that
    /// are marked as known.
    pub async fn send(self, known: &[bool], output: &mut tokio::net::UnixStream) -> Result<u64> {
        let Self {
            mut transfer,
            files,
            place: _,
        } = self;
        let wanted: Vec<usize> = (0..files.len())
            .filter(|at| !known[*at] && files[*at].kind() == Kind::File && files[*at].size > 0)
            .collect();
        let mut arrived: BTreeMap<usize, Early> = BTreeMap::new();
        let (mut next, mut ahead, mut bytes) = (0, 0, 0);
        let mut total = 0;
        for (at, file) in files.iter().enumerate().filter(|(at, _)| !known[*at]) {
            output.write_all(&file.header()?).await?;
            if file.kind() != Kind::File || file.size == 0 {
                continue;
            }
            while next < wanted.len()
                && (wanted[next] <= at || (ahead < MAX_AHEAD && bytes < MAX_AHEAD_BYTES))
            {
                transfer.request(wanted[next]).await?;
                bytes += files[wanted[next]].size;
                ahead += 1;
                next += 1;
            }
            let mut left = file.size;
            let mut write = async |data: &[u8], left: &mut u64| -> Result<()> {
                *left = left
                    .checked_sub(data.len() as u64)
                    .with_context(|| changed(&file.path))?;
                Ok(output.write_all(data).await?)
            };
            let early = arrived.remove(&at).unwrap_or_default();
            write(&early.data, &mut left).await?;
            let mut done = early.done;
            while !done {
                let (id, data) = transfer.data().await?.context("the client stopped early")?;
                if id == at {
                    done = data.is_empty();
                    write(&data, &mut left).await?;
                } else {
                    ensure!(
                        id > at && files.get(id).is_some(),
                        "unexpected file from the client"
                    );
                    let early = arrived.entry(id).or_default();
                    early.done |= data.is_empty();
                    early.data.extend_from_slice(&data);
                    ensure!(
                        early.data.len() as u64 <= files[id].size,
                        changed(&files[id].path)
                    );
                }
            }
            ensure!(left == 0, changed(&file.path));
            let padding = file.size.next_multiple_of(512) - file.size;
            output.write_all(&[0; 512][..padding as usize]).await?;
            ahead -= 1;
            bytes -= file.size;
            total += file.size;
        }
        output.write_all(&[0; 1024]).await?;
        output.flush().await?;
        transfer.finish().await?;
        Ok(total)
    }
}

fn changed(path: &str) -> String {
    format!("{path} changed while it was sent")
}

#[derive(Default)]
struct Early {
    data: Vec<u8>,
    done: bool,
}

/// The gRPC status and its message.
fn status(trailers: &http::HeaderMap) -> (u32, String) {
    let text = |name: &str| {
        trailers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
    };
    let code = text("grpc-status").parse().unwrap_or(2);
    (
        code,
        format!("the client answered: {}", text("grpc-message")),
    )
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    File,
    Directory,
    Symlink,
    HardLink,
    Other,
}

#[derive(Default, Debug)]
struct Stat {
    path: String,
    /// Go's file mode, whose type bits are not those of Linux.
    mode: u64,
    size: u64,
    /// In nanoseconds.
    mtime: i64,
    link: String,
}

impl Stat {
    fn parse(input: &[u8]) -> Result<Self> {
        let mut stat = Self::default();
        fields(input, |number, value| {
            match number {
                1 => stat.path = value.text()?,
                2 => stat.mode = value.number()?,
                5 => stat.size = value.number()?,
                6 => stat.mtime = value.number()? as i64,
                7 => stat.link = value.text()?,
                _ => {}
            }
            Ok(())
        })?;
        Ok(stat)
    }

    fn kind(&self) -> Kind {
        const TYPES: u64 = 1 << 31 | 1 << 27 | 1 << 26 | 1 << 25 | 1 << 24 | 1 << 21 | 1 << 19;
        match self.mode & TYPES {
            0 if !self.link.is_empty() => Kind::HardLink,
            0 => Kind::File,
            t if t == 1 << 31 => Kind::Directory,
            t if t == 1 << 27 => Kind::Symlink,
            _ => Kind::Other,
        }
    }

    fn header(&self) -> Result<Vec<u8>> {
        let kind = match self.kind() {
            Kind::File => tar::EntryType::Regular,
            Kind::Directory => tar::EntryType::Directory,
            Kind::Symlink => tar::EntryType::Symlink,
            Kind::HardLink => tar::EntryType::Link,
            // Docker leaves out sockets too.
            Kind::Other => return Ok(Vec::new()),
        };
        let mut mode = (self.mode & 0o777) as u32;
        for (go, linux) in [(23, 0o4000), (22, 0o2000), (20, 0o1000)] {
            if self.mode & 1 << go != 0 {
                mode |= linux;
            }
        }
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_mode(mode);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(self.mtime.div_euclid(1_000_000_000).max(0) as u64);
        header.set_size(0);
        // The builder adds entries for long names. Only the header is
        // wanted, so the real size replaces the empty one afterwards.
        let mut archive = tar::Builder::new(Vec::new());
        match kind {
            tar::EntryType::Symlink | tar::EntryType::Link => {
                archive.append_link(&mut header, &self.path, &self.link)?;
            }
            _ => archive.append_data(&mut header, &self.path, io::empty())?,
        }
        let mut bytes = std::mem::take(archive.get_mut());
        if kind == tar::EntryType::Regular {
            let start = bytes.len() - 512;
            let mut last = tar::Header::new_gnu();
            last.as_mut_bytes().copy_from_slice(&bytes[start..]);
            last.set_size(self.size);
            last.set_cksum();
            bytes[start..].copy_from_slice(last.as_bytes());
        }
        Ok(bytes)
    }
}

const STAT: u64 = 0;
const REQUEST: u64 = 1;
const DATA: u64 = 2;
const FINISH: u64 = 3;
const ERROR: u64 = 4;

#[derive(Default)]
struct Packet {
    kind: u64,
    stat: Option<Stat>,
    id: usize,
    data: Vec<u8>,
}

impl Packet {
    fn parse(input: &[u8]) -> Result<Self> {
        let mut packet = Self::default();
        fields(input, |number, value| {
            match number {
                1 => packet.kind = value.number()?,
                2 => packet.stat = Some(Stat::parse(value.bytes()?)?),
                3 => packet.id = usize::try_from(value.number()?)?,
                4 => packet.data = value.bytes()?.to_vec(),
                _ => {}
            }
            Ok(())
        })?;
        Ok(packet)
    }
}

/// One directory transfer. The client lists everything first, and then sends
/// the files that are asked for.
struct Transfer {
    sender: h2::SendStream<Bytes>,
    packets: Incoming,
}

impl Transfer {
    async fn start(session: &Session, options: &[(&str, &str)]) -> Result<Self> {
        let path = "/moby.filesync.v1.FileSync/DiffCopy";
        let (sender, response) = session.call(path, options).await?;
        Self::answered(sender, response).await
    }

    /// Clients answer together with their first message. One that waits for a
    /// message itself has to get that before.
    async fn answered(sender: h2::SendStream<Bytes>, response: ResponseFuture) -> Result<Self> {
        let response = response.await?;
        let (code, text) = status(response.headers());
        ensure!(
            !response.headers().contains_key("grpc-status") || code == 0,
            "{text}"
        );
        Ok(Self {
            sender,
            packets: Incoming::new(response.into_body()),
        })
    }

    async fn packet(&mut self) -> Result<Option<Packet>> {
        let Some(bytes) = self.packets.next().await? else {
            let trailers = self.packets.trailers().await?.unwrap_or_default();
            let (code, text) = status(&trailers);
            ensure!(code == 0, "{text}");
            return Ok(None);
        };
        let packet = Packet::parse(&bytes)?;
        ensure!(
            packet.kind != ERROR,
            "reading files: {}",
            String::from_utf8_lossy(&packet.data)
        );
        Ok(Some(packet))
    }

    async fn list(&mut self) -> Result<Vec<Stat>> {
        let mut files = Vec::new();
        loop {
            let packet = self.packet().await?.context("the client stopped early")?;
            ensure!(packet.kind == STAT, "unexpected message from the client");
            let Some(stat) = packet.stat else {
                return Ok(files);
            };
            files.push(stat);
            ensure!(files.len() <= MAX_FILES, "too many files in the context");
        }
    }

    async fn request(&mut self, id: usize) -> Result<()> {
        let message = Message::default().number(1, REQUEST).number(3, id as u64);
        send(&mut self.sender, &message).await
    }

    /// A part of a requested file. An empty part is its end.
    async fn data(&mut self) -> Result<Option<(usize, Vec<u8>)>> {
        let Some(packet) = self.packet().await? else {
            return Ok(None);
        };
        ensure!(packet.kind == DATA, "unexpected message from the client");
        Ok(Some((packet.id, packet.data)))
    }

    async fn finish(mut self) -> Result<()> {
        send(&mut self.sender, &Message::default().number(1, FINISH)).await?;
        while let Some(packet) = self.packet().await? {
            if packet.kind == FINISH {
                break;
            }
        }
        // The server may close first.
        let _ = self.sender.send_data(Bytes::new(), true);
        Ok(())
    }
}

/// What the Dockerfile wants from the client before the build starts.
pub struct Answers {
    pub secrets: Vec<(String, Vec<u8>)>,
    pub credentials: HashMap<String, Credentials>,
}

impl Session {
    pub async fn answers(&self, secrets: &[String], registries: &[String]) -> Result<Answers> {
        let mut answers = Answers {
            secrets: Vec::new(),
            credentials: HashMap::new(),
        };
        for id in secrets {
            if let Some(value) = self.secret(id).await? {
                answers.secrets.push((id.clone(), value));
            }
        }
        for registry in registries {
            if let Some(value) = self.credentials(registry).await? {
                answers.credentials.insert(registry.clone(), value);
            }
        }
        Ok(answers)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn file_lists_become_archives() -> Result<()> {
        let stat = |path: &str, mode: u64, size: u64, link: &str| Stat {
            path: path.into(),
            mode,
            size,
            mtime: 1_700_000_000_123_456_789,
            link: link.into(),
        };
        let long = format!("dir/{}", "n".repeat(200));
        let mut archive = Vec::new();
        archive.extend(stat("dir", 1 << 31 | 0o755, 4096, "").header()?);
        archive.extend(stat(&long, 1 << 23 | 0o755, 3, "").header()?);
        archive.extend(b"abc");
        archive.extend([0; 509]);
        archive.extend(stat("link", 1 << 27 | 0o777, 0, &long).header()?);
        archive.extend(stat("same", 0o644, 3, &long).header()?);
        archive.extend(stat("socket", 1 << 24 | 0o644, 0, "").header()?);
        archive.extend([0; 1024]);
        let mut seen = Vec::new();
        for entry in tar::Archive::new(&archive[..]).entries()? {
            let mut entry = entry?;
            let mut text = String::new();
            entry.read_to_string(&mut text)?;
            let link = entry.link_name()?.map(|link| link.display().to_string());
            let path = entry.path()?.display().to_string();
            seen.push((path, entry.header().mode()?, text, link));
        }
        let long = || long.clone();
        assert_eq!(
            seen,
            [
                ("dir".into(), 0o755, String::new(), None),
                (long(), 0o4755, "abc".into(), None),
                ("link".into(), 0o777, String::new(), Some(long())),
                ("same".into(), 0o644, String::new(), Some(long())),
            ]
        );
        Ok(())
    }
}
