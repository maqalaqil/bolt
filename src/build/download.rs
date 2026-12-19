//! What ADD reads from an address: a file, or the files of a Git commit. Each address has one directory with
//! the last version, and the server is asked once per build if it is current.
use super::{
    cache::Key,
    git,
    hashes::Hashes,
    state::is_repository,
    tree::{Filter, Item, Tree},
};
use crate::{
    image::digest::Hasher,
    registry::{
        http::{Client, Response, Url},
        settings::Settings,
    },
};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, DirBuilder, File},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const MAX_RECORD: u64 = 64 * 1024;

/// What the last answer said.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Record {
    /// Of the content, or the commit.
    digest: String,
    etag: Option<String>,
    modified: Option<String>,
    /// The build that asked last.
    build: String,
    /// This start of the machine, for content that has no digest.
    boot: String,
}

pub struct Download {
    directory: PathBuf,
    address: String,
    kind: Kind,
}

enum Kind {
    File { name: String },
    Repository { address: git::Address, keep: bool },
}

impl Download {
    pub fn new(base: &Path, address: &str, keep_git: bool) -> Result<Self> {
        let kind = if is_repository(address) {
            Kind::Repository {
                address: git::Address::parse(address)?,
                keep: keep_git,
            }
        } else {
            let url = Url::parse(address)?;
            Kind::File {
                name: file_name(&url.path),
            }
        };
        let key = Key::new("download").part(address);
        let key = key.part([u8::from(keep_git)]).finish();
        let directory = base.join("build/downloads").join(&key[..32]);
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory.join("data"))
            .context("creating the directory for downloads")?;
        Ok(Self {
            directory,
            address: address.to_owned(),
            kind,
        })
    }

    fn lock(&self, kind: i32) -> Result<File> {
        let file = File::open(&self.directory)?;
        // SAFETY: a live descriptor.
        super::beneath::check(unsafe { libc::flock(file.as_raw_fd(), kind) })
            .context("locking a download")?;
        Ok(file)
    }

    fn data(&self) -> PathBuf {
        self.directory.join("data")
    }

    fn record(&self) -> Option<Record> {
        let mut text = Vec::new();
        File::open(self.directory.join("record"))
            .ok()?
            .take(MAX_RECORD)
            .read_to_end(&mut text)
            .ok()?;
        serde_json::from_slice(&text).ok()
    }

    /// A crash can leave a record without its content.
    fn intact(&self, record: &Record) -> bool {
        let Kind::File { name } = &self.kind else {
            return boot().is_ok_and(|boot| boot == record.boot);
        };
        File::open(self.data().join(name))
            .and_then(|file| digest(file, &mut io::sink()))
            .is_ok_and(|digest| digest == record.digest)
    }

    /// Make sure that the file is current for this build.
    pub fn refresh(&self, checksum: Option<&str>, build: &str) -> Result<()> {
        let _lock = self.lock(libc::LOCK_EX)?;
        let mut known = self
            .record()
            .filter(|record| record.build == build || self.intact(record));
        let matches = |record: &Record| checksum.is_none_or(|it| record.digest.starts_with(it));
        if let Some(record) = &known {
            // With a digest there is nothing to ask.
            if matches(record) && (record.build == build || checksum.is_some()) {
                return Ok(());
            }
            if !matches(record) {
                known = None;
            }
        }
        let record = match &self.kind {
            Kind::File { name } => self.ask(name, known, checksum)?,
            Kind::Repository { address, keep } => {
                self.check_out(address, *keep, known, checksum)
                    .with_context(|| format!("fetching {}", self.address))?
            }
        };
        self.write(&Record {
            build: build.to_owned(),
            boot: boot()?,
            ..record
        })
    }

    fn check_out(
        &self,
        address: &git::Address,
        keep: bool,
        known: Option<Record>,
        checksum: Option<&str>,
    ) -> Result<Record> {
        let commit = address.resolve()?;
        if let Some(record) = known.filter(|record| record.digest == commit) {
            return Ok(record);
        }
        if let Some(wanted) = checksum {
            ensure!(
                commit.starts_with(wanted),
                "expected commit {wanted}, found {commit}"
            );
        }
        let staged = self.directory.join("new");
        clear(&staged)?;
        address.fetch(&commit, &staged, keep)?;
        self.forget()?;
        clear(&self.data())?;
        fs::rename(staged, self.data())?;
        Ok(Record {
            digest: commit,
            ..Record::default()
        })
    }

    fn ask(&self, name: &str, known: Option<Record>, checksum: Option<&str>) -> Result<Record> {
        let url = Url::parse(&self.address)?;
        let client = Client::new(Settings::load()?.only_verified());
        let mut headers = Vec::new();
        if let Some(record) = &known {
            if let Some(etag) = &record.etag {
                headers.push(("If-None-Match", etag.as_str()));
            }
            if let Some(modified) = &record.modified {
                headers.push(("If-Modified-Since", modified.as_str()));
            }
        }
        let mut reply = client
            .get(&url, &headers)
            .with_context(|| format!("downloading {url}"))?;
        match (reply.status, &known) {
            (304, Some(_)) => Ok(known.unwrap_or_default()),
            (200, _) => self
                .receive(name, &mut reply, checksum)
                .with_context(|| format!("downloading {url}")),
            (status, _) => bail!("downloading {url}: invalid response status {status}"),
        }
    }

    // Until the new record exists, nothing may trust the content.
    fn forget(&self) -> io::Result<()> {
        match fs::remove_file(self.directory.join("record")) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    fn receive(&self, name: &str, reply: &mut Response, checksum: Option<&str>) -> Result<Record> {
        let staged = self.directory.join("new");
        let mut file = File::create(&staged)?;
        let digest = digest(&mut *reply, &mut file)?;
        if let Some(wanted) = checksum {
            if wanted != digest {
                fs::remove_file(&staged)?;
                bail!("digest mismatch sha256:{digest}: sha256:{wanted}");
            }
        }
        let modified = reply.header("last-modified").map(str::to_owned);
        let seconds = modified.as_deref().and_then(timestamp).unwrap_or(0);
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds))?;
        self.forget()?;
        fs::rename(staged, self.data().join(name))?;
        Ok(Record {
            digest,
            etag: reply.header("etag").map(str::to_owned),
            modified,
            ..Record::default()
        })
    }

    fn write(&self, record: &Record) -> Result<()> {
        let staged = self.directory.join("record.new");
        fs::write(&staged, serde_json::to_vec(record)?)?;
        fs::rename(staged, self.directory.join("record")).context("recording a download")
    }

    /// The files as the source of a copy. They stay as they are while the
    /// returned lock exists.
    pub fn select(&self, filter: &Filter) -> Result<(File, Tree, Vec<Item>)> {
        let lock = self.lock(libc::LOCK_SH)?;
        let tree = Tree::stage(File::open(self.data())?);
        let literal = |name: &str| -> String {
            let special = |c| matches!(c, '*' | '?' | '[' | '\\');
            name.chars()
                .flat_map(|c| special(c).then_some('\\').into_iter().chain([c]))
                .collect()
        };
        let mut hashes = Hashes::none();
        let items = match &self.kind {
            Kind::File { name } => {
                tree.select(&[literal(name)], &Filter::default(), &mut hashes)?
            }
            Kind::Repository { address, .. } => {
                let items = tree.select(&[literal(&address.directory)], filter, &mut hashes)?;
                ensure!(
                    items.iter().all(|item| item.directory),
                    "{:?} is not a directory of {}",
                    address.directory,
                    self.address
                );
                items
            }
        };
        Ok((lock, tree, items))
    }
}

fn boot() -> Result<String> {
    Ok(fs::read_to_string("/proc/sys/kernel/random/boot_id")?)
}

fn clear(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Distinguishes this build from all others on this machine.
pub fn build_id() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_nanos());
    format!("{}-{now}", std::process::id())
}

fn digest(mut from: impl Read, to: &mut impl Write) -> io::Result<String> {
    let mut hash = Hasher::new();
    let mut buffer = vec![0; 128 * 1024];
    loop {
        let count = from.read(&mut buffer)?;
        if count == 0 {
            return Ok(hash.finish());
        }
        hash.update(&buffer[..count]);
        to.write_all(&buffer[..count])?;
    }
}

// The last name of the path, as Docker takes it.
fn file_name(path: &str) -> String {
    let path = path.split('?').next().unwrap_or_default();
    let mut bytes = Vec::with_capacity(path.len());
    let mut rest = path.as_bytes();
    while let Some((&first, after)) = rest.split_first() {
        let code = (first == b'%' && after.len() >= 2)
            .then(|| std::str::from_utf8(&after[..2]).ok())
            .flatten()
            .and_then(|digits| u8::from_str_radix(digits, 16).ok());
        bytes.push(code.unwrap_or(first));
        rest = if code.is_some() { &after[2..] } else { after };
    }
    let text = String::from_utf8_lossy(&bytes);
    let name = text.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    if matches!(name, "" | "." | "..") || name.contains('\0') || name.len() > 255 {
        "__unnamed__".to_owned()
    } else {
        name.to_owned()
    }
}

/// `Mon, 02 Jan 2006 15:04:05 GMT`, the only form that servers may send.
fn timestamp(text: &str) -> Option<u64> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let [_, day, month, year, time, "GMT"] = words[..] else {
        return None;
    };
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|name| *name == month)? as i64
        + 1;
    let (day, year): (i64, i64) = (day.parse().ok()?, year.parse().ok()?);
    let mut clock = time.split(':').map(|part| part.parse::<i64>().ok());
    let seconds = clock.next()?? * 3600 + clock.next()?? * 60 + clock.next()??;
    if !(1..=31).contains(&day) || !(1970..10_000).contains(&year) || seconds < 0 {
        return None;
    }
    // Count from March, so that the leap day is the last one of a year.
    let (year, month) = if month <= 2 {
        (year - 1, month + 9)
    } else {
        (year, month - 3)
    };
    let days = year * 365 + year / 4 - year / 100 + year / 400 + (month * 153 + 2) / 5 + day - 1;
    u64::try_from((days - 719_468) * 86_400 + seconds).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::digest;

    #[test]
    fn names_and_times_are_read_like_docker() {
        for (path, name) in [
            ("/a/b.tgz?x=/y", "b.tgz"),
            ("/a/", "a"),
            ("/", "__unnamed__"),
            ("/a%20b", "a b"),
            ("/x/%2e%2e", "__unnamed__"),
            ("/x%2Fy", "y"),
            ("/100%", "100%"),
        ] {
            assert_eq!(file_name(path), name, "{path}");
        }
        for (text, seconds) in [
            ("Thu, 01 Jan 1970 00:00:00 GMT", Some(0)),
            ("Mon, 01 Jan 2001 00:00:00 GMT", Some(978_307_200)),
            ("Thu, 29 Feb 2024 23:59:59 GMT", Some(1_709_251_199)),
            ("Fri, 01 Mar 2024 00:00:00 GMT", Some(1_709_251_200)),
            ("yesterday", None),
            ("Mon, 01 Foo 2001 00:00:00 GMT", None),
        ] {
            assert_eq!(timestamp(text), seconds, "{text}");
        }
    }

    // Answers each request once, and returns what it was asked.
    fn serve(replies: Vec<String>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/f.txt", listener.local_addr().unwrap());
        let thread = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for reply in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut head = Vec::new();
                let mut byte = [0];
                while !head.ends_with(b"\r\n\r\n") {
                    stream.read_exact(&mut byte).unwrap();
                    head.push(byte[0]);
                }
                requests.push(String::from_utf8(head).unwrap());
                stream.write_all(reply.as_bytes()).unwrap();
            }
            requests
        });
        (address, thread)
    }

    #[test]
    fn a_build_asks_once_and_unchanged_files_are_kept() -> Result<()> {
        let base = std::env::temp_dir().join(format!("bolt-download-{}", std::process::id()));
        let full = |body: &str| {
            format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nETag: \"1\"\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
        };
        let (address, server) = serve(vec![
            full("one"),
            "HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n".into(),
            full("two"),
            full("two"),
            "HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n".into(),
        ]);
        let download = Download::new(&base, &address, false)?;
        let content = || fs::read_to_string(download.data().join("f.txt")).unwrap();
        download.refresh(None, "a")?;
        download.refresh(None, "a")?;
        download.refresh(None, "b")?;
        assert_eq!(content(), "one");
        // A known digest needs no server, another one does.
        let one = digest::of(b"one");
        download.refresh(Some(&one), "c")?;
        let error = download.refresh(Some(&"0".repeat(64)), "c");
        assert!(format!("{:#}", error.unwrap_err()).contains("digest mismatch"));
        assert_eq!(content(), "one");
        // Damaged content is not offered to the server as known.
        fs::write(download.data().join("f.txt"), "bad")?;
        download.refresh(None, "d")?;
        assert_eq!(content(), "two");
        assert!(download.refresh(None, "e").is_err());
        let requests = server.join().unwrap();
        assert!(requests[1].contains("If-None-Match: \"1\""));
        assert!(!requests[3].contains("If-None-Match"));
        let (_lock, _tree, items) = download.select(&Filter::default())?;
        let entry = &items[0].entries[0];
        assert_eq!((entry.mode, entry.mtime), (0o600, (0, 0)));
        Ok(fs::remove_dir_all(base)?)
    }
}
