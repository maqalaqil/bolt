//! Files of a build that leave the store. The engine writes one tar archive
//! of the last stage, and this puts it where the caller wants it.
use super::{
    beneath::{c_path, check},
    worker::{self, Worker},
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::OsString,
    fs::{self, DirBuilder, File, Metadata},
    io::{self, IsTerminal, Read},
    net::Shutdown,
    os::{
        fd::{AsFd, OwnedFd},
        unix::{fs::DirBuilderExt, net::UnixStream},
    },
    path::{Component, Path, PathBuf},
};

#[derive(Debug, PartialEq, Eq)]
pub enum Output {
    Directory(PathBuf),
    /// A tar archive, on standard output without a path.
    Archive(Option<PathBuf>),
}

impl Output {
    /// Docker's spelling: `DIR`, `-` or `type=local|tar,dest=PATH`. `None` is
    /// the local image store, where images go anyway.
    pub fn parse(text: &str) -> Result<Option<Self>> {
        if text == "-" {
            return Ok(Some(Self::Archive(None)));
        }
        if !text.contains(',') && !text.starts_with("type=") {
            return Ok(Some(Self::Directory(text.into())));
        }
        let (mut kind, mut place) = ("", None);
        for part in text.split(',') {
            match part.split_once('=') {
                Some(("type", value)) => kind = value,
                Some(("dest", value)) if !value.is_empty() => place = Some(value),
                _ => bail!("unsupported part {part:?} of --output"),
            }
        }
        Ok(Some(match (kind, place) {
            ("local", Some(place)) => Self::Directory(place.into()),
            ("local", None) => bail!("--output type=local needs dest=DIR"),
            ("tar", None | Some("-")) => Self::Archive(None),
            ("tar", Some(place)) => Self::Archive(Some(place.into())),
            ("docker" | "image", None) => return Ok(None),
            _ => bail!("unsupported --output {text:?}, use type=local or type=tar"),
        }))
    }

    /// Let `build` write the archive, and store what it contains.
    pub fn receive(&self, build: impl FnOnce(&File) -> Result<()>) -> Result<()> {
        match self {
            Self::Directory(place) => unpacked(place, build),
            Self::Archive(None) => {
                let output = io::stdout();
                ensure!(
                    !output.is_terminal(),
                    "refusing to write an archive to a terminal, use --output type=tar,dest=FILE"
                );
                build(&File::from(output.as_fd().try_clone_to_owned()?))
            }
            Self::Archive(Some(place)) => archived(place, build),
        }
    }
}

/// A failed build must not leave half an archive or damage an older one.
fn archived(place: &Path, build: impl FnOnce(&File) -> Result<()>) -> Result<()> {
    let cannot = || format!("writing {place:?}");
    // Devices and pipes stay what they are.
    if fs::metadata(place).is_ok_and(|meta| !meta.is_file() && !meta.is_dir()) {
        let file = File::options().write(true).open(place);
        return build(&file.with_context(cannot)?);
    }
    // The file behind a link is replaced, not the link.
    let place = fs::canonicalize(place).unwrap_or_else(|_| place.to_owned());
    ensure!(!place.is_dir(), "{place:?} is a directory");
    let mut name = OsString::from(".");
    name.push(place.file_name().with_context(cannot)?);
    name.push(format!(".{}", std::process::id()));
    let partial = place.with_file_name(name);
    let file = File::create_new(&partial).with_context(cannot)?;
    let stored = build(&file).and_then(|()| fs::rename(&partial, &place).with_context(cannot));
    if stored.is_err() {
        let _ = fs::remove_file(&partial);
    }
    stored
}

/// Unpack while the build writes, in a process of its own.
fn unpacked(place: &Path, build: impl FnOnce(&File) -> Result<()>) -> Result<()> {
    let (input, output) = UnixStream::pair()?;
    let worker = Worker::start(0, move || {
        // The build must not see this end close before the reason is known.
        std::mem::forget(input.try_clone()?);
        unpack(input, place).with_context(|| format!("writing the files to {place:?}"))
    })?;
    let built = build(&File::from(OwnedFd::from(output.try_clone()?)));
    // Other processes may still hold this end, so closing is not enough.
    output.shutdown(Shutdown::Write)?;
    if built.is_err() && !worker.ended() {
        return built;
    }
    worker::wait_any::<()>(&mut vec![worker])?;
    built
}

/// Write the files as the calling user, over those that are there already.
fn unpack(input: impl Read, place: &Path) -> Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(place)?;
    let root = fs::canonicalize(place)?;
    // SAFETY: umask has no failure mode, and this process only unpacks.
    unsafe { libc::umask(0) };
    let mut archive = tar::Archive::new(io::BufReader::with_capacity(1 << 18, input));
    archive.set_preserve_permissions(true);
    archive.set_preserve_mtime(true);
    let mut directories = Vec::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        // Without the slash after a directory, which would follow a link.
        let name: PathBuf = entry.path()?.components().collect();
        if name.components().all(|part| part == Component::CurDir) {
            continue;
        }
        let target = root.join(&name);
        let parent = target.parent().context("a file without a name")?;
        // An earlier build may have left a link where this one has a directory.
        ensure!(
            fs::canonicalize(parent).is_ok_and(|parent| parent.starts_with(&root)),
            "{name:?} is outside of the directory"
        );
        let there = fs::symlink_metadata(&target).ok();
        match entry.header().entry_type() {
            tar::EntryType::Directory => {
                if !there.as_ref().is_some_and(Metadata::is_dir) {
                    if there.is_some() {
                        fs::remove_file(&target)?;
                    }
                    DirBuilder::new().mode(0o700).create(&target)?;
                }
                // Their own modes and times come last.
                directories.push(entry);
                continue;
            }
            tar::EntryType::Link if there.is_some() => fs::remove_file(&target)?,
            tar::EntryType::Fifo => {
                if there.is_some() {
                    fs::remove_file(&target)?;
                }
                let path = c_path(&target)?;
                let mode = libc::S_IFIFO | (entry.header().mode()? & 0o7777) as libc::mode_t;
                // SAFETY: a live, NUL-terminated path and plain integers.
                check(unsafe { libc::mknod(path.as_ptr(), mode, 0) })?;
                continue;
            }
            tar::EntryType::Char | tar::EntryType::Block => {
                eprintln!("bolt: leaving out the device file {name:?}");
                continue;
            }
            _ => {}
        }
        ensure!(entry.unpack_in(&root)?, "{name:?} is not a valid name");
    }
    for mut entry in directories.into_iter().rev() {
        entry.unpack_in(&root)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Write,
        os::unix::fs::{symlink, MetadataExt, PermissionsExt},
    };

    #[test]
    fn destinations_are_spelled_as_in_docker() {
        let parse = |text: &str| Output::parse(text).unwrap();
        let directory = |path: &str| Some(Output::Directory(path.into()));
        let archive = |path: &str| Some(Output::Archive(Some(path.into())));
        assert_eq!(parse("out"), directory("out"));
        assert_eq!(parse("a=b"), directory("a=b"));
        assert_eq!(parse("type=local,dest=out"), directory("out"));
        assert_eq!(parse("type=tar,dest=o.tar"), archive("o.tar"));
        for text in ["-", "type=tar", "dest=-,type=tar"] {
            assert_eq!(parse(text), Some(Output::Archive(None)), "{text}");
        }
        assert_eq!(parse("type=docker"), None);
        for bad in [
            "type=local",
            "type=oci,dest=x",
            "type=docker,dest=x",
            "type=tar,dest=x,mode=delete",
            "dest=x,y",
        ] {
            assert!(Output::parse(bad).is_err(), "{bad}");
        }
    }

    fn archive(files: &[(&str, tar::EntryType, u32, &str)]) -> Vec<u8> {
        let mut archive = tar::Builder::new(Vec::new());
        for (name, kind, mode, content) in files {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(*kind);
            header.set_mode(*mode);
            header.set_mtime(1_000_000_000);
            header.set_size(0);
            if matches!(kind, tar::EntryType::Link | tar::EntryType::Symlink) {
                archive.append_link(&mut header, name, content).unwrap();
            } else {
                header.set_size(content.len() as u64);
                archive
                    .append_data(&mut header, name, content.as_bytes())
                    .unwrap();
            }
        }
        archive.into_inner().unwrap()
    }

    #[test]
    fn files_replace_older_ones_and_links_are_not_followed() {
        use tar::EntryType::{Directory, Fifo, Link, Regular, Symlink};
        let top = std::env::temp_dir().join(format!("bolt-output-{}", std::process::id()));
        let (out, safe) = (top.join("new/out"), top.join("safe"));
        fs::create_dir_all(&safe).unwrap();
        fs::set_permissions(&safe, fs::Permissions::from_mode(0o700)).unwrap();
        let files = archive(&[
            ("./", Directory, 0o700, ""),
            ("d/", Directory, 0o555, ""),
            ("d/f", Regular, 0o4711, "text"),
            ("d/g", Link, 0, "d/f"),
            ("l", Symlink, 0o777, "/nowhere"),
            ("p", Fifo, 0o640, ""),
        ]);
        let write = |mut file: &File| Ok(file.write_all(&files)?);
        unpacked(&out, write).unwrap();
        let meta = |name: &str| fs::symlink_metadata(out.join(name)).unwrap();
        assert_eq!(meta("d").mode() & 0o7777, 0o555);
        assert_eq!(meta("d").mtime(), 1_000_000_000);
        assert_eq!(meta("d/f").mode() & 0o7777, 0o4711);
        assert_eq!(meta("d/f").ino(), meta("d/g").ino());
        assert!(meta("l").is_symlink());
        assert_eq!(meta("p").mode(), libc::S_IFIFO | 0o640);

        // Once more, with a link out of the directory in the place of one.
        fs::set_permissions(out.join("d"), fs::Permissions::from_mode(0o755)).unwrap();
        unpacked(&out, write).unwrap();
        fs::set_permissions(out.join("d"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_dir_all(out.join("d")).unwrap();
        symlink(&safe, out.join("d")).unwrap();
        unpacked(&out, write).unwrap();
        assert!(meta("d").is_dir());
        assert_eq!(fs::read_dir(&safe).unwrap().count(), 0);
        let mode = fs::metadata(&safe).unwrap().mode();
        assert_eq!(mode & 0o7777, 0o700);

        // Without the entry of the directory, the link stays and is refused.
        symlink(&safe, out.join("e")).unwrap();
        let outside = archive(&[("e/f", Regular, 0o644, "x")]);
        let error = unpacked(&out, |mut file| Ok(file.write_all(&outside)?)).unwrap_err();
        assert!(format!("{error:#}").contains("outside"), "{error:#}");
        assert_eq!(fs::read_dir(&safe).unwrap().count(), 0);

        fs::set_permissions(out.join("d"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn a_failed_build_keeps_the_old_archive() {
        let top = std::env::temp_dir().join(format!("bolt-archive-{}", std::process::id()));
        fs::create_dir_all(&top).unwrap();
        let place = top.join("a.tar");
        archived(&place, |mut file| Ok(file.write_all(b"one")?)).unwrap();
        let failed = archived(&place, |mut file| {
            file.write_all(b"two")?;
            bail!("no")
        });
        assert!(failed.is_err());
        assert_eq!(fs::read(&place).unwrap(), b"one");
        assert_eq!(fs::read_dir(&top).unwrap().count(), 1);
        archived(Path::new("/dev/null"), |mut file| Ok(file.write_all(b"x")?)).unwrap();
        fs::remove_dir_all(top).unwrap();
    }
}
