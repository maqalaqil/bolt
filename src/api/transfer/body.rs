//! Image archives in requests and answers. They have no size limit, so they
//! are never kept in memory.
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
};

const BUFFER: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Framing {
    Length(u64),
    Chunked,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// The body of a request whose first bytes have been read already.
pub(super) struct Body<R> {
    input: BufReader<R>,
    framing: Framing,
    /// Bytes left in this chunk.
    left: u64,
    first: bool,
    done: bool,
}

impl<R: Read> Body<R> {
    pub fn new(input: R, framing: Framing) -> Self {
        Self {
            input: BufReader::with_capacity(BUFFER, input),
            framing,
            left: match framing {
                Framing::Length(length) => length,
                Framing::Chunked => 0,
            },
            first: true,
            done: framing == Framing::Length(0),
        }
    }

    fn line(&mut self) -> io::Result<String> {
        let mut line = String::new();
        (&mut self.input).take(1024).read_line(&mut line)?;
        match line.strip_suffix("\r\n") {
            Some(line) => Ok(line.to_owned()),
            None => Err(invalid("invalid chunked request")),
        }
    }

    fn next_chunk(&mut self) -> io::Result<()> {
        if !std::mem::take(&mut self.first) && !self.line()?.is_empty() {
            return Err(invalid("invalid chunked request"));
        }
        let line = self.line()?;
        let digits = line.split(';').next().unwrap_or_default().trim();
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid("invalid chunk size"));
        }
        self.left = u64::from_str_radix(digits, 16).map_err(|_| invalid("invalid chunk size"))?;
        if self.left == 0 {
            // Trailers end with an empty line.
            while !self.line()?.is_empty() {}
            self.done = true;
        }
        Ok(())
    }
}

impl<R: Read> Read for Body<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 && !self.done {
            self.next_chunk()?;
        }
        if self.done || buffer.is_empty() {
            return Ok(0);
        }
        let limit = usize::try_from(self.left).unwrap_or(usize::MAX);
        let limit = limit.min(buffer.len());
        let count = self.input.read(&mut buffer[..limit])?;
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= count as u64;
        self.done = self.left == 0 && self.framing != Framing::Chunked;
        Ok(count)
    }
}

/// A chunked answer. Without `finish` the client sees that it is incomplete.
pub(super) struct Chunks<'a> {
    stream: &'a UnixStream,
    buffer: Vec<u8>,
}

impl<'a> Chunks<'a> {
    pub fn start(mut stream: &'a UnixStream, kind: &str) -> io::Result<Self> {
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
        )?;
        Ok(Self {
            stream,
            buffer: Vec::with_capacity(BUFFER),
        })
    }

    fn send(&mut self, data: &[u8]) -> io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        write!(self.stream, "{:x}\r\n", data.len())?;
        self.stream.write_all(data)?;
        self.stream.write_all(b"\r\n")
    }

    pub fn finish(mut self) -> io::Result<()> {
        self.flush()?;
        self.stream.write_all(b"0\r\n\r\n")
    }
}

impl crate::image::save::Sink for Chunks<'_> {
    /// One chunk per layer, which the kernel sends from the file.
    fn file(&mut self, file: &mut std::fs::File, size: u64) -> io::Result<()> {
        self.flush()?;
        if size == 0 {
            return Ok(());
        }
        write!(self.stream, "{size:x}\r\n")?;
        let copied = io::copy(&mut file.take(size), &mut self.stream)?;
        crate::image::save::whole(copied, size)?;
        self.stream.write_all(b"\r\n")
    }
}

impl Write for Chunks<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.buffer.len() + data.len() > BUFFER {
            self.flush()?;
        }
        if data.len() >= BUFFER {
            self.send(data)?;
        } else {
            self.buffer.extend_from_slice(data);
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let buffer = std::mem::take(&mut self.buffer);
        let result = self.send(&buffer);
        self.buffer = buffer;
        self.buffer.clear();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(input: &[u8], framing: Framing) -> io::Result<Vec<u8>> {
        let mut output = Vec::new();
        Body::new(input, framing).read_to_end(&mut output)?;
        Ok(output)
    }

    #[test]
    fn bodies_end_where_the_request_says() {
        assert_eq!(read(b"abcdef", Framing::Length(4)).unwrap(), b"abcd");
        assert_eq!(read(b"next", Framing::Length(0)).unwrap(), b"");
        assert!(read(b"abc", Framing::Length(4)).is_err());
        let chunks = b"3\r\nabc\r\nA;x=y\r\n0123456789\r\n0\r\nTrailer: 1\r\n\r\nnext";
        assert_eq!(read(chunks, Framing::Chunked).unwrap(), b"abc0123456789");
        for bad in [
            &b"3\r\nabc\r\n"[..],
            b"3\r\nabcd\r\n0\r\n\r\n",
            b"\r\n",
            b"-1\r\n",
            b"+1\r\na\r\n0\r\n\r\n",
            b"fffffffffffffffff\r\n",
            b"",
        ] {
            assert!(read(bad, Framing::Chunked).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn answers_arrive_whole_and_show_when_they_are_not() {
        let (server, client) = UnixStream::pair().unwrap();
        let reader = std::thread::spawn(move || {
            let mut text = Vec::new();
            BufReader::new(client).read_to_end(&mut text).unwrap();
            let start = text.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
            read(&text[start..], Framing::Chunked).unwrap()
        });
        let mut chunks = Chunks::start(&server, "application/x-tar").unwrap();
        let data: Vec<u8> = (0..BUFFER * 3 + 7).map(|n| n as u8).collect();
        chunks.write_all(&data[..10]).unwrap();
        chunks.write_all(&data[10..BUFFER * 2]).unwrap();
        // A file goes as one chunk of its own, between buffered writes.
        let path = std::env::temp_dir().join(format!("bolt-chunks-{}", std::process::id()));
        std::fs::write(&path, &data[BUFFER * 2..BUFFER * 2 + 3000]).unwrap();
        let mut file = std::fs::File::open(&path).unwrap();
        crate::image::save::Sink::file(&mut chunks, &mut file, 2500).unwrap();
        std::fs::remove_file(&path).unwrap();
        for part in data[BUFFER * 2 + 2500..].chunks(1000) {
            chunks.write_all(part).unwrap();
        }
        chunks.finish().unwrap();
        drop(server);
        assert_eq!(reader.join().unwrap(), data);
    }
}
