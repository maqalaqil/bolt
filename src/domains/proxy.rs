//! Moves one client connection between a browser and a container, on one
//! thread and with bounded buffers in both directions.
use super::{request::Requests, Backends, Missing};
use anyhow::{Context, Result};
use rustls::{ServerConnection, StreamOwned};
use std::{
    io::{self, Read, Write},
    net::{Shutdown, TcpStream},
    os::fd::AsRawFd,
    time::{Duration, Instant},
};

const BUFFER: usize = 64 * 1024;
const HEAD_TIME: Duration = Duration::from_secs(30);
const CONNECT_TIME: Duration = Duration::from_secs(10);
/// Poll results after which a read returns data, the end or an error.
const READY: libc::c_short = libc::POLLIN | libc::POLLHUP | libc::POLLERR;

pub(super) enum Client {
    Plain(TcpStream),
    Secure(Box<StreamOwned<ServerConnection, TcpStream>>),
}

impl Client {
    fn socket(&self) -> &TcpStream {
        match self {
            Self::Plain(socket) => socket,
            Self::Secure(stream) => &stream.sock,
        }
    }

    fn scheme(&self) -> &'static str {
        match self {
            Self::Plain(_) => "http",
            Self::Secure(_) => "https",
        }
    }

    /// Encrypted output that the socket has not taken yet.
    fn unsent(&self) -> bool {
        matches!(self, Self::Secure(stream) if stream.conn.wants_write())
    }

    fn close(&mut self) {
        if let Self::Secure(stream) = self {
            stream.conn.send_close_notify();
            let _ = stream.flush();
        }
        let _ = self.socket().shutdown(Shutdown::Write);
    }
}

impl Read for Client {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(socket) => socket.read(buf),
            Self::Secure(stream) => stream.read(buf),
        }
    }
}

impl Write for Client {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(socket) => socket.write(buf),
            Self::Secure(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(socket) => socket.flush(),
            Self::Secure(stream) => stream.flush(),
        }
    }
}

/// None means that the stream has nothing to offer or take right now.
fn attempt(result: io::Result<usize>) -> io::Result<Option<usize>> {
    match result {
        Ok(n) => Ok(Some(n)),
        Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock) => Ok(None),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(None),
        // Many TLS clients close without saying so.
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(Some(0)),
        Err(e) => Err(e),
    }
}

/// Bytes read from one side that wait for the other. The storage is zeroed
/// once, not before every read: a connection tries many reads that find
/// nothing.
pub(super) struct Buffer {
    data: Box<[u8]>,
    start: usize,
    end: usize,
}

impl Buffer {
    pub(super) fn new() -> Self {
        Self {
            data: vec![0; BUFFER].into_boxed_slice(),
            start: 0,
            end: 0,
        }
    }

    fn bytes(&self) -> &[u8] {
        &self.data[self.start..self.end]
    }

    fn len(&self) -> usize {
        self.end - self.start
    }

    fn is_empty(&self) -> bool {
        self.start == self.end
    }

    fn clear(&mut self) {
        (self.start, self.end) = (0, 0);
    }

    fn consume(&mut self, n: usize) {
        self.start += n;
        if self.start == self.end {
            self.clear();
        }
    }

    /// Read once into the free space after the waiting bytes.
    fn fill(&mut self, source: &mut impl Read) -> io::Result<Option<usize>> {
        if self.end == self.data.len() && self.start > 0 {
            self.data.copy_within(self.start..self.end, 0);
            (self.start, self.end) = (0, self.end - self.start);
        }
        let result = attempt(source.read(&mut self.data[self.end..]));
        if let Ok(Some(n)) = result {
            self.end += n;
        }
        result
    }

    fn drain(&mut self, target: &mut impl Write) -> io::Result<()> {
        while !self.is_empty() {
            match attempt(target.write(self.bytes()))? {
                Some(0) => return Err(io::ErrorKind::WriteZero.into()),
                Some(n) => self.consume(n),
                None => break,
            }
        }
        Ok(())
    }
}

fn drain(buffer: &mut Vec<u8>, target: &mut impl Write) -> io::Result<()> {
    while !buffer.is_empty() {
        match attempt(target.write(buffer))? {
            Some(0) => return Err(io::ErrorKind::WriteZero.into()),
            Some(n) => drop(buffer.drain(..n)),
            None => break,
        }
    }
    Ok(())
}

fn wait(fds: &mut [libc::pollfd], deadline: Option<Instant>) -> Result<bool> {
    let timeout = deadline.map_or(-1, |at| {
        let left = at.saturating_duration_since(Instant::now());
        left.as_millis().min(i32::MAX as u128) as i32
    });
    // SAFETY: the pointer and length describe one writable array.
    let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
    if n < 0 {
        let error = io::Error::last_os_error();
        return match error.kind() {
            io::ErrorKind::Interrupted => Ok(true),
            _ => Err(error.into()),
        };
    }
    Ok(n > 0 || deadline.is_none_or(|at| Instant::now() < at))
}

fn watch(socket: &TcpStream, read: bool, write: bool) -> libc::pollfd {
    let events = if read { libc::POLLIN } else { 0 } | if write { libc::POLLOUT } else { 0 };
    libc::pollfd {
        // A negative descriptor is ignored, also when the peer hung up.
        fd: if events == 0 { -1 } else { socket.as_raw_fd() },
        events,
        revents: 0,
    }
}

/// Read until the first request names its host. The head for the container is
/// then in `out`.
fn first(
    client: &mut Client,
    requests: &mut Requests,
    input: &mut Buffer,
    out: &mut Vec<u8>,
) -> Result<bool> {
    let deadline = Instant::now() + HEAD_TIME;
    while requests.host().is_none() {
        // A client that sends a byte now and then must not stay forever.
        if Instant::now() >= deadline {
            return Ok(false);
        }
        match input.fill(client)? {
            Some(0) => return Ok(false),
            Some(_) => {
                requests.pass(input.bytes(), out)?;
                input.clear();
            }
            None => {
                let unsent = client.unsent();
                if !wait(&mut [watch(client.socket(), true, unsent)], Some(deadline))? {
                    return Ok(false);
                }
                if unsent {
                    attempt(client.flush().map(|()| 0))?;
                }
            }
        }
    }
    Ok(true)
}

fn connect(backends: &dyn Backends, name: &str) -> Result<TcpStream> {
    let socket = backends.open(name)?;
    let deadline = Instant::now() + CONNECT_TIME;
    let mut fds = [watch(&socket, false, true)];
    while fds[0].revents == 0 {
        anyhow::ensure!(
            wait(&mut fds, Some(deadline))?,
            "the container did not answer in time"
        );
    }
    if let Some(error) = socket.take_error()? {
        return Err(error).context("connecting to the container");
    }
    Ok(socket)
}

/// Serve one connection. A thread passes the same two buffers to each of its
/// connections, so they are zeroed once per thread, not per connection.
pub(super) fn serve(
    mut client: Client,
    backends: &dyn Backends,
    [input, downstream]: &mut [Buffer; 2],
) -> Result<()> {
    input.clear();
    downstream.clear();
    client.socket().set_nodelay(true)?;
    // A plain request has mostly arrived with the connection. A blocking read
    // takes it in one call instead of a failed read, a poll and a read.
    match client {
        Client::Plain(ref socket) => socket.set_read_timeout(Some(HEAD_TIME))?,
        Client::Secure(_) => client.socket().set_nonblocking(true)?,
    }
    let mut requests = Requests::new(client.scheme());
    let mut upstream = Vec::new();
    let head = first(&mut client, &mut requests, input, &mut upstream);
    client.socket().set_nonblocking(true)?;
    match head {
        Ok(true) => {}
        Ok(false) => return Ok(()),
        Err(e) => return refuse(&mut client, 400, &format!("{e:#}")),
    }
    let host = requests.host().unwrap_or_default().to_owned();
    // Another site may point its own name at this address. Serve only names
    // that a browser keeps apart from it.
    let Some(name) = super::container_name(&host) else {
        return refuse(
            &mut client,
            421,
            &format!("use a name below {}", super::ZONE),
        );
    };
    match connect(backends, name) {
        Ok(socket) => relay(client, socket, requests, [input, downstream], upstream),
        Err(e) if e.is::<Missing>() => refuse(&mut client, 404, &format!("{e:#}")),
        Err(e) => refuse(&mut client, 502, &format!("{name}: {e:#}")),
    }
}

fn refuse(client: &mut Client, status: u16, message: &str) -> Result<()> {
    let reason = match status {
        400 => "Bad Request",
        404 => "Not Found",
        421 => "Misdirected Request",
        _ => "Bad Gateway",
    };
    let mut reply = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\n\
         X-Content-Type-Options: nosniff\r\nConnection: close\r\nContent-Length: {}\r\n\r\n\
         bolt: {message}\n",
        message.len() + 7
    )
    .into_bytes();
    let deadline = Instant::now() + CONNECT_TIME;
    drain(&mut reply, client)?;
    while !reply.is_empty() || client.unsent() {
        if !wait(&mut [watch(client.socket(), false, true)], Some(deadline))? {
            return Ok(());
        }
        drain(&mut reply, client)?;
        attempt(client.flush().map(|()| 0))?;
    }
    client.close();
    // Unread input would turn the close into a reset that can destroy the
    // reply before the client has read it.
    let mut rest = Buffer::new();
    while !matches!(rest.fill(client), Ok(Some(0)) | Err(_)) {
        rest.clear();
        if !wait(&mut [watch(client.socket(), true, false)], Some(deadline))? {
            break;
        }
    }
    Ok(())
}

fn relay(
    mut client: Client,
    mut container: TcpStream,
    mut requests: Requests,
    [input, downstream]: [&mut Buffer; 2],
    mut upstream: Vec<u8>,
) -> Result<()> {
    container.set_nonblocking(true)?;
    container.set_nodelay(true)?;
    let (mut sending, mut receiving) = (true, true);
    // Read a side again only after poll says it has something: a read that
    // finds nothing costs as much as a short one.
    let (mut client_ready, mut container_ready) = (true, true);
    while receiving || !downstream.is_empty() || client.unsent() {
        let mut moved = false;
        if sending && upstream.len() < BUFFER && client_ready {
            match input.fill(&mut client)? {
                Some(0) => sending = false,
                Some(_) => {
                    // A bad later request ends the connection. Its client can
                    // repeat it on a new one and then gets the reason.
                    if requests.pass(input.bytes(), &mut upstream).is_err() {
                        sending = false;
                    }
                    input.clear();
                    moved = true;
                }
                None => client_ready = false,
            }
        }
        let waiting = upstream.len();
        drain(&mut upstream, &mut container)?;
        moved |= upstream.len() != waiting;
        if !sending && upstream.is_empty() {
            // Repeated calls are harmless and fail once the peer is gone.
            let _ = container.shutdown(Shutdown::Write);
        }
        if receiving && downstream.len() < BUFFER && container_ready {
            match downstream.fill(&mut container)? {
                Some(0) => receiving = false,
                Some(_) => moved = true,
                None => container_ready = false,
            }
        }
        let waiting = downstream.len();
        downstream.drain(&mut client)?;
        attempt(client.flush().map(|()| 0))?;
        moved |= downstream.len() != waiting;
        if !moved && (receiving || !downstream.is_empty() || client.unsent()) {
            let output = !downstream.is_empty() || client.unsent();
            let mut fds = [
                watch(client.socket(), sending && upstream.len() < BUFFER, output),
                watch(
                    &container,
                    receiving && downstream.len() < BUFFER,
                    !upstream.is_empty(),
                ),
            ];
            wait(&mut fds, None)?;
            let has_input = |fd: &libc::pollfd| fd.revents & READY != 0;
            client_ready |= has_input(&fds[0]);
            container_ready |= has_input(&fds[1]);
        }
    }
    client.close();
    Ok(())
}
