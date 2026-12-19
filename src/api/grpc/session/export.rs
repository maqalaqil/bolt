//! Give the files of a build to the client, which stores them as its user.
//! The roles are those of a context upload, the other way around.
use super::{send, status, Message, Packet, Session, Stat, Transfer, DATA, FINISH, REQUEST, STAT};
use anyhow::{bail, ensure, Context, Result};
use bytes::Bytes;
use std::{
    fs::File,
    io::{self, Read},
    os::unix::fs::FileExt,
};

const SEND: &str = "/moby.filesync.v1.FileSend/DiffCopy";
/// The client's number for the only output of a build.
const FIRST: &[(&str, &str)] = &[("buildkit-attachable-exporter-id", "0")];
/// Clients accept messages of up to 4 MiB.
const PART: usize = 1 << 20;

/// Go's file mode for an entry, or `None` for a device.
fn mode(entry: &tar::Header) -> Result<Option<u64>> {
    let linux = u64::from(entry.mode()?);
    let mut mode = linux & 0o777;
    for (bit, go) in [(0o4000, 23), (0o2000, 22), (0o1000, 20)] {
        if linux & bit != 0 {
            mode |= 1 << go;
        }
    }
    Ok(match entry.entry_type() {
        tar::EntryType::Regular | tar::EntryType::Link => Some(mode),
        tar::EntryType::Directory => Some(mode | 1 << 31),
        tar::EntryType::Symlink => Some(mode | 1 << 27),
        tar::EntryType::Fifo => Some(mode | 1 << 25),
        _ => None,
    })
}

/// What is in the archive, and where the content of each file starts.
fn contents(archive: &File) -> Result<Vec<(Stat, u64)>> {
    let mut files = Vec::new();
    let mut archive = tar::Archive::new(io::BufReader::new(archive));
    for entry in archive.entries_with_seek()? {
        let entry = entry?;
        // Only root can create devices, and the client is not.
        let Some(mode) = mode(entry.header())? else {
            continue;
        };
        let text = |bytes: &[u8]| {
            String::from_utf8(bytes.to_vec()).context("the client only takes UTF-8 file names")
        };
        let (path, link) = (entry.path_bytes(), entry.link_name_bytes());
        let stat = Stat {
            path: text(path.strip_suffix(b"/").unwrap_or(&path))?,
            mode,
            size: entry.size(),
            mtime: i64::try_from(entry.header().mtime()?)?.saturating_mul(1_000_000_000),
            link: text(&link.unwrap_or_default())?,
        };
        files.push((stat, entry.raw_file_position()));
    }
    Ok(files)
}

impl Stat {
    fn message(&self) -> Message {
        Message::default()
            .bytes(1, self.path.as_bytes())
            .number(2, self.mode)
            .number(5, self.size)
            .number(6, self.mtime as u64)
            .bytes(7, self.link.as_bytes())
    }
}

/// The names of all files, and the mark for the end of the list.
async fn list(sender: &mut h2::SendStream<Bytes>, files: &[(Stat, u64)]) -> Result<()> {
    let packet = Message::default().number(1, STAT);
    for (stat, _) in files {
        send(sender, &packet.clone().message(2, &stat.message())).await?;
    }
    send(sender, &packet).await
}

impl Session {
    /// Offer every file of the archive, and send those that are asked for.
    pub async fn export_files(&self, archive: &File) -> Result<()> {
        let files = contents(archive)?;
        let (mut sender, response) = self.call(SEND, FIRST).await?;
        let listed = list(&mut sender, &files).await;
        // If the client has given up, its answer says why.
        let mut transfer = Transfer::answered(sender, response).await?;
        listed?;
        let mut buffer = vec![0; PART];
        while let Some(Packet { kind, id, .. }) = transfer.packet().await? {
            match kind {
                REQUEST => {
                    let (stat, start) = files.get(id).context("unknown file")?;
                    transfer
                        .content(archive, id, *start, stat.size, &mut buffer)
                        .await?;
                }
                FINISH => {
                    let packet = Message::default().number(1, FINISH);
                    send(&mut transfer.sender, &packet).await?;
                    transfer.sender.send_data(Bytes::new(), true)?;
                    // The answer says whether everything is stored.
                    while transfer.packet().await?.is_some() {}
                    return Ok(());
                }
                _ => bail!("unexpected message from the client"),
            }
        }
        bail!("the client stopped early")
    }

    /// Send the archive itself.
    pub async fn export_archive(&self, mut archive: &File) -> Result<()> {
        let (mut sender, response) = self.call(SEND, FIRST).await?;
        let mut buffer = vec![0; PART];
        loop {
            let count = archive.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            let part = Message::default().bytes(1, &buffer[..count]);
            // If the client has given up, its answer says why.
            if send(&mut sender, &part).await.is_err() {
                break;
            }
        }
        let _ = sender.send_data(Bytes::new(), true);
        let (head, body) = response.await?.into_parts();
        let mut body = super::Incoming::new(body);
        while body.next().await?.is_some() {}
        let trailers = body.trailers().await?.unwrap_or(head.headers);
        let (code, text) = status(&trailers);
        ensure!(code == 0, "{text}");
        Ok(())
    }
}

impl Transfer {
    async fn content(
        &mut self,
        archive: &File,
        id: usize,
        start: u64,
        size: u64,
        buffer: &mut [u8],
    ) -> Result<()> {
        let mut at = 0;
        while at < size {
            let length = (size - at).min(buffer.len() as u64) as usize;
            let part = &mut buffer[..length];
            archive.read_exact_at(part, start + at)?;
            let packet = Message::default()
                .number(1, DATA)
                .number(3, id as u64)
                .bytes(4, part);
            send(&mut self.sender, &packet).await?;
            at += length as u64;
        }
        let end = Message::default().number(1, DATA).number(3, id as u64);
        send(&mut self.sender, &end).await
    }
}
