//! Decompress, hash and consume a layer at the same time, each on its own
//! thread. Buffers travel in a circle, so memory use stays small and fixed.
use super::digest::Hasher;
use anyhow::{anyhow, Context, Result};
use std::{
    io::{self, BufRead, BufReader, Read},
    sync::mpsc::{sync_channel, Receiver, SyncSender},
    thread,
};

const BUFFER: usize = 256 * 1024;
const BUFFERS: usize = 8;

/// Recognize the compression from its first bytes. Archives and registries
/// do not always label it correctly.
pub(crate) fn decompress<'a>(input: impl Read + Send + 'a) -> Result<Box<dyn Read + Send + 'a>> {
    let mut input = BufReader::with_capacity(BUFFER, input);
    Ok(match suffix(input.fill_buf()?) {
        "+gzip" => Box::new(flate2::bufread::MultiGzDecoder::new(input)),
        "+zstd" => Box::new(Zstd { input, frame: None }),
        _ => Box::new(input),
    })
}

/// What OCI media types append for the compression of data that starts so.
pub(crate) fn suffix(head: &[u8]) -> &'static str {
    if head.starts_with(&[0x1f, 0x8b]) {
        "+gzip"
    } else if head.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        "+zstd"
    } else {
        ""
    }
}

/// All frames of a zstd stream. Chunked layers have many, and skippable ones.
struct Zstd<R: Read> {
    input: BufReader<R>,
    frame: Option<Box<ruzstd::decoding::FrameDecoder>>,
}

impl<R: Read> Read for Zstd<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        use ruzstd::decoding::{errors, BlockDecodingStrategy, FrameDecoder};
        let invalid = |e: errors::FrameDecoderError| io::Error::new(io::ErrorKind::InvalidData, e);
        loop {
            if let Some(frame) = &mut self.frame {
                if !frame.is_finished() && frame.can_collect() < buffer.len() {
                    let strategy = BlockDecodingStrategy::UptoBytes(buffer.len());
                    frame
                        .decode_blocks(&mut self.input, strategy)
                        .map_err(invalid)?;
                }
                let count = frame.read(buffer)?;
                if count > 0 || buffer.is_empty() {
                    return Ok(count);
                }
                if !frame.is_finished() {
                    // Everything so far is still needed as the window.
                    continue;
                }
            }
            if self.input.fill_buf()?.is_empty() {
                return Ok(0);
            }
            let mut frame = self
                .frame
                .take()
                .unwrap_or_else(|| Box::new(FrameDecoder::new()));
            match frame.reset(&mut self.input) {
                Ok(()) => self.frame = Some(frame),
                Err(errors::FrameDecoderError::ReadFrameHeaderError(
                    errors::ReadFrameHeaderError::SkipFrame { length, .. },
                )) => {
                    let length = u64::from(length);
                    if io::copy(&mut (&mut self.input).take(length), &mut io::sink())? < length {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                }
                Err(e) => return Err(invalid(e)),
            }
        }
    }
}

type Chunk = io::Result<Vec<u8>>;

struct Chunks {
    chunks: Receiver<Chunk>,
    empty: SyncSender<Vec<u8>>,
    current: Vec<u8>,
    at: usize,
}

impl Read for Chunks {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.at == self.current.len() {
            let Ok(next) = self.chunks.recv() else {
                return Ok(0);
            };
            let used = std::mem::replace(&mut self.current, next?);
            self.at = 0;
            // The producer may have finished already.
            let _ = self.empty.try_send(used);
        }
        let rest = &self.current[self.at..];
        let count = rest.len().min(buffer.len());
        buffer[..count].copy_from_slice(&rest[..count]);
        self.at += count;
        Ok(count)
    }
}

fn produce(mut input: impl Read, empty: &Receiver<Vec<u8>>, filled: &SyncSender<Chunk>) {
    loop {
        // Closed channels mean that the consumer failed and said why.
        let Ok(mut buffer) = empty.recv() else {
            return;
        };
        buffer.resize(BUFFER, 0);
        let mut size = 0;
        let mut failure = None;
        while size < BUFFER {
            match input.read(&mut buffer[size..]) {
                Ok(0) => break,
                Ok(count) => size += count,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            }
        }
        buffer.truncate(size);
        if size > 0 && filled.send(Ok(buffer)).is_err() {
            return;
        }
        if let Some(e) = failure {
            let _ = filled.send(Err(e));
            return;
        }
        if size < BUFFER {
            return;
        }
    }
}

/// Run `consume` on the decompressed stream. Returns its result together with
/// the digest of everything it read, which must be the whole stream.
pub(crate) fn digested<T>(
    input: impl Read + Send,
    consume: impl FnOnce(&mut dyn Read) -> Result<T>,
) -> Result<(T, String)> {
    let (empty, reuse) = sync_channel(BUFFERS);
    let (filled, unhashed) = sync_channel::<Chunk>(BUFFERS);
    let (hashed, chunks) = sync_channel(BUFFERS);
    for _ in 0..BUFFERS {
        empty.send(Vec::new()).expect("both ends are open");
    }
    thread::scope(|scope| {
        scope.spawn(move || match decompress(input) {
            Ok(input) => produce(input, &reuse, &filled),
            Err(e) => drop(filled.send(Err(io::Error::other(e)))),
        });
        let digest = scope.spawn(move || {
            let mut hasher = Hasher::new();
            for chunk in unhashed {
                if let Ok(data) = &chunk {
                    hasher.update(data);
                }
                if hashed.send(chunk).is_err() {
                    break;
                }
            }
            hasher.finish()
        });
        let mut reader = Chunks {
            chunks,
            empty,
            current: Vec::new(),
            at: 0,
        };
        let result = consume(&mut reader).and_then(|result| {
            io::copy(&mut reader, &mut io::sink())?;
            Ok(result)
        });
        // Unblock both threads before waiting for them.
        drop(reader);
        let digest = digest.join().map_err(|_| anyhow!("hashing failed"));
        Ok((result?, digest.context("reading layer")?))
    })
}

/// Wait until the kernel has let go of threads that were already joined.
/// A process with more than one cannot enter a user namespace, and Compose
/// starts services right after it extracted a build.
pub(crate) fn settle() -> Result<()> {
    for _ in 0..1000 {
        if std::fs::read_dir("/proc/self/task")?.count() == 1 {
            return Ok(());
        }
        thread::sleep(std::time::Duration::from_millis(1));
    }
    Err(anyhow!("threads of the image extraction did not end"))
}

#[cfg(test)]
mod tests {
    use super::super::digest;
    use super::*;
    use std::io::Write;

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn every_compression_yields_the_same_stream_and_digest() -> Result<()> {
        let data: Vec<u8> = (0..700_000u32)
            .flat_map(|n| (n / 7).to_le_bytes())
            .collect();
        let (first, second) = data.split_at(1_234_567);
        let zstd = |part: &[u8]| {
            ruzstd::encoding::compress_to_vec(part, ruzstd::encoding::CompressionLevel::Fastest)
        };
        let skipped = [&[0x50, 0x2a, 0x4d, 0x18, 3, 0, 0, 0][..], b"abc"].concat();
        for input in [
            data.clone(),
            gzip(&data),
            [gzip(first), gzip(second)].concat(),
            [zstd(first), skipped, zstd(second)].concat(),
        ] {
            let (copy, digest) = digested(&input[..], |reader| {
                let mut copy = Vec::new();
                reader.read_to_end(&mut copy)?;
                Ok(copy)
            })?;
            assert!(copy == data);
            assert_eq!(digest, digest::of(&data));
            // A consumer may stop at the end of its data.
            let (_, digest) = digested(&input[..], |reader| Ok(reader.read_exact(&mut [0; 9])?))?;
            assert_eq!(digest, digest::of(&data));
        }
        Ok(())
    }

    #[test]
    fn damaged_input_and_failed_consumers_return_errors() {
        let data = vec![7; 5_000_000];
        let mut short = gzip(&data);
        short.truncate(short.len() - 9);
        let read = |reader: &mut dyn Read| Ok(io::copy(reader, &mut io::sink())?);
        assert!(digested(&short[..], read).is_err());
        let failed = digested(&data[..], |_| -> Result<()> { anyhow::bail!("stopped") });
        assert_eq!(failed.unwrap_err().to_string(), "stopped");
    }
}
