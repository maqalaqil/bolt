//! Many client connections over one ordered byte stream, such as the standard
//! input and output of a single `wsl.exe`. Both ends of the Windows endpoint
//! share this file: `bolt relay` in Linux and `bolt-engine.exe` on Windows.
//!
//! A frame is a stream number, a kind with a length, and the payload. Each
//! direction of a stream has a window, so one slow client delays no other.
use std::{
    collections::{HashMap, VecDeque},
    io::{self, Read, Write},
    sync::{Arc, Condvar, Mutex, MutexGuard},
};

/// Sent once by Linux when it is ready for frames.
pub const GREETING: &[u8] = b"bolt relay 1\n";

const CHUNK: usize = 32 * 1024;
const WINDOW: usize = 256 * 1024;

const OPEN: u8 = 1;
const DATA: u8 = 2;
/// The sender has no more data, but still reads.
const END: u8 = 3;
/// The sender has read this many bytes, as a big-endian number.
const CREDIT: u8 = 4;
const RESET: u8 = 5;

/// One client or server connection. Both directions are used at the same time.
pub trait Endpoint: Send + Sync + 'static {
    /// Zero bytes mean that the other side has finished writing.
    fn read(&self, buffer: &mut [u8]) -> io::Result<usize>;
    fn write_all(&self, bytes: &[u8]) -> io::Result<()>;
    fn finish_writing(&self);
    /// End both directions and wake a blocked reader.
    fn abort(&self);
}

#[derive(Default)]
struct State {
    incoming: VecDeque<Vec<u8>>,
    buffered: usize,
    ended: bool,
    reset: bool,
    credit: usize,
}

struct Stream {
    state: Mutex<State>,
    changed: Condvar,
}

impl Stream {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn reset(&self) {
        self.lock().reset = true;
        self.changed.notify_all();
    }
}

struct Frame {
    stream: u32,
    kind: u8,
    payload: Vec<u8>,
}

fn invalid(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

fn read_frame(source: &mut impl Read) -> io::Result<Option<Frame>> {
    let mut head = [0u8; 8];
    match source.read_exact(&mut head) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let stream = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
    let size = u32::from_be_bytes([0, head[5], head[6], head[7]]) as usize;
    if size > CHUNK {
        return Err(invalid("oversized relay frame"));
    }
    let mut payload = vec![0; size];
    source.read_exact(&mut payload)?;
    Ok(Some(Frame {
        stream,
        kind: head[4],
        payload,
    }))
}

pub struct Link {
    output: Mutex<Box<dyn Write + Send>>,
    streams: Mutex<HashMap<u32, Arc<Stream>>>,
    limit: usize,
}

impl Link {
    pub fn new(output: impl Write + Send + 'static, limit: usize) -> Arc<Self> {
        Arc::new(Self {
            output: Mutex::new(Box::new(output)),
            streams: Mutex::default(),
            limit,
        })
    }

    fn streams(&self) -> MutexGuard<'_, HashMap<u32, Arc<Stream>>> {
        self.streams.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub fn active(&self) -> usize {
        self.streams().len()
    }

    /// End WSL's input even while active clients hold references to the link.
    /// Retry between frames rather than blocking shutdown on a writer.
    #[cfg(any(windows, test))]
    pub fn close_guest_input(&self) -> bool {
        if let Ok(mut output) = self.output.try_lock() {
            *output = Box::new(io::sink());
            return true;
        }
        false
    }

    fn send(&self, stream: u32, kind: u8, payload: &[u8]) -> io::Result<()> {
        let size = u32::try_from(payload.len()).map_err(|_| invalid("oversized relay frame"))?;
        let mut frame = Vec::with_capacity(8 + payload.len());
        frame.extend(stream.to_be_bytes());
        frame.extend(size.to_be_bytes());
        frame[4] = kind;
        frame.extend(payload);
        let mut output = self.output.lock().unwrap_or_else(|e| e.into_inner());
        output.write_all(&frame)?;
        output.flush()
    }

    fn add(&self, number: u32) -> io::Result<Arc<Stream>> {
        let mut streams = self.streams();
        if streams.len() >= self.limit || streams.contains_key(&number) {
            return Err(invalid("too many relay streams"));
        }
        let stream = Arc::new(Stream {
            state: Mutex::new(State {
                credit: WINDOW,
                ..State::default()
            }),
            changed: Condvar::new(),
        });
        streams.insert(number, stream.clone());
        Ok(stream)
    }

    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    /// Announce a new client and carry it until both directions have ended.
    pub fn open(self: &Arc<Self>, number: u32, endpoint: Arc<dyn Endpoint>) -> io::Result<()> {
        let stream = self.add(number)?;
        let result = self.send(number, OPEN, &[]);
        if result.is_ok() {
            self.carry(number, &stream, &endpoint);
        }
        self.streams().remove(&number);
        result
    }

    fn carry(self: &Arc<Self>, number: u32, stream: &Arc<Stream>, endpoint: &Arc<dyn Endpoint>) {
        let reader = {
            let (link, stream, endpoint) = (self.clone(), stream.clone(), endpoint.clone());
            std::thread::spawn(move || {
                if link.collect(number, &stream, &*endpoint).is_err() {
                    link.fail(number, &stream, &*endpoint);
                }
            })
        };
        if self.deliver(number, stream, &**endpoint).is_err() {
            self.fail(number, stream, &**endpoint);
        }
        let _ = reader.join();
    }

    fn fail(&self, number: u32, stream: &Stream, endpoint: &dyn Endpoint) {
        let first = !std::mem::replace(&mut stream.lock().reset, true);
        stream.changed.notify_all();
        endpoint.abort();
        if first {
            let _ = self.send(number, RESET, &[]);
        }
    }

    /// From the local connection to the other side.
    fn collect(&self, number: u32, stream: &Stream, endpoint: &dyn Endpoint) -> io::Result<()> {
        let mut buffer = vec![0u8; CHUNK];
        loop {
            let size = endpoint.read(&mut buffer)?;
            if size == 0 {
                return self.send(number, END, &[]);
            }
            let mut state = stream.lock();
            while state.credit < size && !state.reset {
                state = stream
                    .changed
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner());
            }
            if state.reset {
                return Err(io::ErrorKind::ConnectionReset.into());
            }
            state.credit -= size;
            drop(state);
            self.send(number, DATA, &buffer[..size])?;
        }
    }

    /// From the other side to the local connection.
    fn deliver(&self, number: u32, stream: &Stream, endpoint: &dyn Endpoint) -> io::Result<()> {
        loop {
            let mut state = stream.lock();
            while state.incoming.is_empty() && !state.ended && !state.reset {
                state = stream
                    .changed
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner());
            }
            if state.reset {
                return Err(io::ErrorKind::ConnectionReset.into());
            }
            let Some(bytes) = state.incoming.pop_front() else {
                endpoint.finish_writing();
                return Ok(());
            };
            state.buffered -= bytes.len();
            drop(state);
            endpoint.write_all(&bytes)?;
            self.send(number, CREDIT, &(bytes.len() as u32).to_be_bytes())?;
        }
    }

    fn accept(&self, frame: Frame) -> io::Result<()> {
        // A stream that has just ended here can still receive late frames.
        let Some(stream) = self.streams().get(&frame.stream).cloned() else {
            return Ok(());
        };
        let mut state = stream.lock();
        match frame.kind {
            DATA => {
                state.buffered += frame.payload.len();
                if state.buffered > WINDOW || state.ended {
                    return Err(invalid("relay peer ignored the window"));
                }
                state.incoming.push_back(frame.payload);
            }
            END => state.ended = true,
            RESET => state.reset = true,
            CREDIT => {
                let count: [u8; 4] = frame
                    .payload
                    .try_into()
                    .map_err(|_| invalid("invalid relay credit"))?;
                state.credit += u32::from_be_bytes(count) as usize;
                if state.credit > WINDOW {
                    return Err(invalid("invalid relay credit"));
                }
            }
            _ => return Err(invalid("unknown relay frame")),
        }
        drop(state);
        stream.changed.notify_all();
        Ok(())
    }

    /// Read frames until the other side closes the link. `connect` makes the
    /// local connection for a client that the other side has announced.
    pub fn run<F>(self: &Arc<Self>, mut source: impl Read, connect: F) -> io::Result<()>
    where
        F: Fn() -> io::Result<Arc<dyn Endpoint>> + Send + Sync + 'static,
    {
        let connect = Arc::new(connect);
        let result = loop {
            match read_frame(&mut source) {
                Ok(None) => break Ok(()),
                Err(error) => break Err(error),
                Ok(Some(frame)) if frame.kind == OPEN => {
                    let Ok(stream) = self.add(frame.stream) else {
                        self.send(frame.stream, RESET, &[])?;
                        continue;
                    };
                    let (link, connect) = (self.clone(), connect.clone());
                    std::thread::spawn(move || {
                        match connect() {
                            Ok(endpoint) => link.carry(frame.stream, &stream, &endpoint),
                            Err(_) => {
                                let _ = link.send(frame.stream, RESET, &[]);
                            }
                        }
                        link.streams().remove(&frame.stream);
                    });
                }
                Ok(Some(frame)) => {
                    if let Err(error) = self.accept(frame) {
                        break Err(error);
                    }
                }
            }
        };
        for stream in self.streams().values() {
            stream.reset();
        }
        result
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{net::Shutdown, os::unix::net::UnixStream, time::Duration};

    pub struct Socket(pub UnixStream);

    impl Endpoint for Socket {
        fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
            (&self.0).read(buffer)
        }
        fn write_all(&self, bytes: &[u8]) -> io::Result<()> {
            (&self.0).write_all(bytes)
        }
        fn finish_writing(&self) {
            let _ = self.0.shutdown(Shutdown::Write);
        }
        fn abort(&self) {
            let _ = self.0.shutdown(Shutdown::Both);
        }
    }

    #[test]
    fn closing_guest_input_releases_the_writer_with_clients_attached() {
        let (near, mut far) = UnixStream::pair().unwrap();
        far.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let link = Link::new(near, 1);
        let client = link.clone();
        let writing = client.output.lock().unwrap();
        assert!(!link.close_guest_input());
        drop(writing);
        assert!(link.close_guest_input());
        assert_eq!(far.read(&mut [0]).unwrap(), 0);
    }

    /// A linked pair. The far end answers each client with `serve`.
    fn linked(serve: fn(UnixStream)) -> Arc<Link> {
        let (near, far) = UnixStream::pair().unwrap();
        let client = Link::new(near.try_clone().unwrap(), 64);
        let server = Link::new(far.try_clone().unwrap(), 64);
        std::thread::spawn(move || {
            server.run(far, move || {
                let (local, remote) = UnixStream::pair()?;
                std::thread::spawn(move || serve(remote));
                Ok(Arc::new(Socket(local)) as Arc<dyn Endpoint>)
            })
        });
        let reader = client.clone();
        std::thread::spawn(move || reader.run(near, || Err(io::ErrorKind::Unsupported.into())));
        client
    }

    fn connect(link: &Arc<Link>, number: u32) -> UnixStream {
        let (user, local) = UnixStream::pair().unwrap();
        user.set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        let link = link.clone();
        std::thread::spawn(move || link.open(number, Arc::new(Socket(local))));
        user
    }

    /// Reads everything first, as a container does with its standard input.
    fn echo_after_end(mut client: UnixStream) {
        let mut all = Vec::new();
        client.read_to_end(&mut all).unwrap();
        client.write_all(&all).unwrap();
    }

    #[test]
    fn a_finished_input_still_returns_all_output() {
        let link = linked(echo_after_end);
        let users: Vec<_> = (0..8u32)
            .map(|number| {
                let mut user = connect(&link, number);
                std::thread::spawn(move || {
                    let sent: Vec<u8> =
                        (0..2_000_000u32).map(|i| (i * 31 + number) as u8).collect();
                    user.write_all(&sent).unwrap();
                    user.shutdown(Shutdown::Write).unwrap();
                    let mut received = Vec::new();
                    user.read_to_end(&mut received).unwrap();
                    assert!(received == sent);
                })
            })
            .collect();
        for user in users {
            user.join().unwrap();
        }
    }

    #[test]
    fn a_client_that_does_not_read_delays_nobody() {
        // This server writes without end.
        let link = linked(|mut client| {
            let block = [7u8; 4096];
            while client.write_all(&block).is_ok() {}
        });
        let stuck = connect(&link, 1);
        std::thread::sleep(Duration::from_millis(200));
        let mut user = connect(&link, 2);
        let mut block = vec![0u8; 1 << 20];
        user.read_exact(&mut block).unwrap();
        // A client that leaves ends its stream on both sides.
        drop((stuck, user));
        for _ in 0..200 {
            if link.active() == 0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("{} streams were left", link.active());
    }

    #[test]
    fn broken_frames_end_the_link() {
        for bytes in [
            &[0, 0, 0, 1, DATA, 0xff, 0xff, 0xff][..],
            &[0, 0, 0, 1, DATA, 0, 0, 9, 1],
        ] {
            let link = Link::new(io::sink(), 1);
            let run = link.run(bytes, || Err(io::ErrorKind::Unsupported.into()));
            assert!(run.is_err());
        }
    }
}
