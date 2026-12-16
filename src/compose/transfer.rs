//! Copy files between the host and a service's containers, as `docker cp`
//! does. An archive from a container is data of someone else: nothing in it
//! may reach outside the destination.
use super::{
    commands::Target,
    engine::{encode, status, Engine},
    state::Container,
};
use crate::cli::args::{Args, Opt};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value as Json;
use std::{
    fs::{self, File},
    io::{self, IsTerminal, Read, Write},
    path::{Component, Path, PathBuf},
};

const COPY: &str = "usage: bolt compose cp [-a] [-L] [--index N] SERVICE:SOURCE DESTINATION|-\n       bolt compose cp [-a] [-L] [--index N] SOURCE|- SERVICE:DESTINATION";
const EXPORT: &str = "usage: bolt compose export [-o FILE] [--index N] SERVICE";
const STAT: &str = "x-docker-container-path-stat";
/// File types in the engine's numbering.
const DIRECTORY: u64 = 1 << 31;
const SYMLINK: u64 = 1 << 27;

/// Split `SERVICE:PATH`. A path that starts with `.` or `/` is local.
fn remote(text: &str) -> Option<(&str, &str)> {
    let (service, path) = text.split_once(':')?;
    let local = service.is_empty() || service.starts_with('.') || service.contains('/');
    (!local).then_some((service, path))
}

/// `dir/.` and `dir/` name the directory's content.
fn content_only(path: &str) -> bool {
    path == "." || path.ends_with("/.")
}

struct Found {
    mode: u64,
    link: String,
}

impl Found {
    fn directory(&self) -> bool {
        self.mode & DIRECTORY != 0
    }
}

fn look(engine: &mut Engine, container: &Container, path: &str) -> Result<Option<Found>> {
    let target = archive(container, path);
    let header = match engine.head(&target, STAT) {
        Err(e) if status(&e) == Some(404) => return Ok(None),
        header => header?.context("the engine sent no file information")?,
    };
    let stat: Json = serde_json::from_slice(&decode(&header)?).context("invalid file details")?;
    Ok(Some(Found {
        mode: stat["mode"].as_u64().context("invalid file details")?,
        link: stat["linkTarget"].as_str().unwrap_or_default().to_owned(),
    }))
}

fn archive(container: &Container, path: &str) -> String {
    container.path(&format!("archive?path={}", encode(path)))
}

fn decode(text: &str) -> Result<Vec<u8>> {
    let (mut out, mut bits, mut count) = (Vec::new(), 0u32, 0);
    for byte in text.trim().trim_end_matches('=').bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => bail!("invalid base64 from the engine"),
        };
        bits = bits << 6 | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    Ok(out)
}

impl Target<'_> {
    pub fn copy(&self, args: Vec<String>) -> Result<i32> {
        let known = [
            Opt::flag("--archive", Some("-a")),
            Opt::flag("--follow-link", Some("-L")),
            Opt::flag("--all", None),
            Opt::value("--index", None),
        ];
        let args = Args::parse(args, COPY, &known)?;
        let [source, destination] = args.names(2, 2)? else {
            bail!(COPY);
        };
        let (index, follow) = (args.get("--index"), args.has("--follow-link"));
        let mut engine = Engine::new(self.base);
        match (remote(source), remote(destination)) {
            (Some((service, path)), None) => {
                let container = self.any_replica(&mut engine, service, index)?;
                fetch(&mut engine, &container, path, destination, follow)?;
            }
            (None, Some((service, path))) => {
                let containers = match index {
                    Some(_) => vec![self.any_replica(&mut engine, service, index)?],
                    None => self.containers(&mut engine, &[service.to_owned()])?,
                };
                ensure!(
                    !containers.is_empty(),
                    "service {service} has no containers"
                );
                ensure!(
                    source != "-" || containers.len() == 1,
                    "standard input can fill only one container. Choose one with --index"
                );
                for container in containers {
                    store(
                        &mut engine,
                        source,
                        &container,
                        path,
                        (follow, args.has("--archive")),
                    )?;
                }
            }
            _ => bail!("one side must be a local path and the other SERVICE:PATH. {COPY}"),
        }
        Ok(0)
    }

    /// Stopped containers have files too.
    pub fn any_replica(
        &self,
        engine: &mut Engine,
        service: &str,
        index: Option<&str>,
    ) -> Result<Container> {
        if index.is_some() {
            return self.replica(engine, service, index);
        }
        let mut found = self.containers(engine, &[service.to_owned()])?;
        ensure!(!found.is_empty(), "service {service} has no containers");
        let running = found.iter().position(Container::running).unwrap_or(0);
        Ok(found.swap_remove(running))
    }

    pub fn export(&self, args: Vec<String>) -> Result<i32> {
        let known = [
            Opt::value("--output", Some("-o")),
            Opt::value("--index", None),
        ];
        let args = Args::parse(args, EXPORT, &known)?;
        let [service] = args.names(1, 1)? else {
            bail!(EXPORT);
        };
        let mut engine = Engine::new(self.base);
        let container = self.any_replica(&mut engine, service, args.get("--index"))?;
        ensure!(
            args.get("--output").is_some() || !io::stdout().is_terminal(),
            "refusing to write an archive to a terminal. Use -o FILE"
        );
        let mut body = engine.stream(&container.path("export"))?;
        match args.get("--output") {
            Some(path) => {
                let mut file = File::create(path).with_context(|| format!("creating {path}"))?;
                io::copy(&mut body, &mut file)?;
            }
            None => {
                io::copy(&mut body, &mut io::stdout().lock())?;
            }
        }
        Ok(0)
    }
}

fn fetch(
    engine: &mut Engine,
    container: &Container,
    path: &str,
    destination: &str,
    follow: bool,
) -> Result<()> {
    let mut path = path.to_owned();
    let missing = || format!("{} has no file {path}", container.name);
    let found = look(engine, container, &path)?.with_context(missing)?;
    if follow && found.mode & SYMLINK != 0 {
        path = found.link;
    }
    let mut body = engine.stream(&archive(container, &path))?;
    if destination == "-" {
        ensure!(
            !io::stdout().is_terminal(),
            "refusing to write an archive to a terminal"
        );
        io::copy(&mut body, &mut io::stdout().lock())?;
        return Ok(());
    }
    // Asked for `dir/.`, the engine sends names that start with `./`.
    let name = Path::new(&path)
        .file_name()
        .filter(|_| !content_only(&path));
    extract(
        body,
        name.map(Path::new),
        name.is_none(),
        Path::new(destination),
    )
    .with_context(|| format!("copying to {destination}"))
}

/// Unpack an archive whose entries all start with the name of the source.
fn extract(input: impl Read, name: Option<&Path>, content: bool, destination: &Path) -> Result<()> {
    let mut archive = tar::Archive::new(input);
    let mut top: Option<PathBuf> = None;
    // Nothing can be below a link, or it would end up in the link's target.
    let mut tree = true;
    // Directories get their mode last. A read-only one would stop the rest.
    let mut modes = Vec::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        let inside = inner(&entry.path()?, name)?;
        let top = match &top {
            Some(top) => top.clone(),
            None => {
                let directory = kind.is_dir() || !inside.as_os_str().is_empty();
                let place = place(destination, name, directory, content)?;
                top.insert(place).clone()
            }
        };
        if inside.as_os_str().is_empty() {
            tree = kind.is_dir();
        }
        ensure!(
            tree || inside.as_os_str().is_empty(),
            "{} is not a directory",
            top.display()
        );
        let path = below(&top, &inside)?;
        if kind.is_dir() {
            if !path.is_dir() {
                fs::create_dir(&path).with_context(|| format!("creating {}", path.display()))?;
            }
            modes.push((path, entry.header().mode()? & 0o777));
        } else if kind.is_hard_link() {
            let target = entry.link_name()?.context("a hard link without a target")?;
            let target = below(&top, &inner(&target, name)?)?;
            ensure!(
                fs::symlink_metadata(&target)?.is_file(),
                "invalid hard link {}",
                inside.display()
            );
            if fs::symlink_metadata(&path).is_ok() {
                fs::remove_file(&path)?;
            }
            fs::hard_link(target, path)?;
        } else if kind.is_file() || kind.is_symlink() {
            ensure!(
                !fs::symlink_metadata(&path).is_ok_and(|old| old.is_dir()),
                "cannot replace the directory {} with a file",
                path.display()
            );
            if kind.is_symlink() && fs::symlink_metadata(&path).is_ok() {
                fs::remove_file(&path)?;
            }
            entry
                .unpack(&path)
                .with_context(|| format!("writing {}", path.display()))?;
        } else {
            eprintln!(
                "bolt: warning: skipped the special file {}",
                inside.display()
            );
        }
    }
    ensure!(top.is_some(), "the engine sent an empty archive");
    for (path, mode) in modes.into_iter().rev() {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

/// The path of an entry below the source.
fn inner(path: &Path, name: Option<&Path>) -> Result<PathBuf> {
    let mut parts = Vec::new();
    for part in path.components() {
        match part {
            Component::Normal(part) => parts.push(part),
            Component::CurDir | Component::RootDir => (),
            _ => bail!("invalid path {} in the archive", path.display()),
        }
    }
    if let Some(name) = name.filter(|_| !parts.is_empty()) {
        ensure!(
            parts[0] == name.as_os_str(),
            "unexpected path {} in the archive",
            path.display()
        );
        parts.remove(0);
    }
    Ok(parts.into_iter().collect())
}

/// Where the source itself ends up, by Docker's rules.
fn place(
    destination: &Path,
    name: Option<&Path>,
    directory: bool,
    content: bool,
) -> Result<PathBuf> {
    let found = fs::metadata(destination);
    if found.as_ref().is_ok_and(fs::Metadata::is_dir) {
        return Ok(match name.filter(|_| !(directory && content)) {
            Some(name) => destination.join(name),
            None => destination.into(),
        });
    }
    ensure!(
        !(directory && found.is_ok()),
        "cannot copy a directory over a file"
    );
    let text = destination.as_os_str().as_encoded_bytes();
    ensure!(
        directory || !text.ends_with(b"/"),
        "the directory {} does not exist",
        destination.display()
    );
    let parent = destination.parent().unwrap_or(Path::new(""));
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    ensure!(
        parent.is_dir(),
        "the directory {} does not exist",
        parent.display()
    );
    // A trailing slash would make the name of a link mean its target.
    Ok(destination.components().collect())
}

/// Join without following a link that the archive, or the host, has there.
fn below(top: &Path, inside: &Path) -> Result<PathBuf> {
    let mut path = top.to_owned();
    for part in inside.components() {
        ensure!(
            path.is_dir() && (path == top || !path.is_symlink()),
            "{} is not a directory",
            path.display()
        );
        path.push(part);
    }
    Ok(path)
}

fn store(
    engine: &mut Engine,
    source: &str,
    container: &Container,
    path: &str,
    (follow, archive_mode): (bool, bool),
) -> Result<()> {
    let mut path = path.to_owned();
    let mut found = look(engine, container, &path)?;
    if let Some(link) = found.as_ref().filter(|f| f.mode & SYMLINK != 0) {
        path = link.link.clone();
        found = look(engine, container, &path)?;
    }
    let directory = found.as_ref().is_some_and(Found::directory);
    let keep = if archive_mode { "&copyUIDGID=true" } else { "" };
    let send =
        |engine: &mut Engine, to: &str, write: &mut dyn FnMut(&mut dyn Write) -> Result<()>| {
            let target = archive(container, to);
            engine.upload(&format!("{target}&noOverwriteDirNonDir=true{keep}"), write)
        };
    if source == "-" {
        ensure!(directory, "{path} is not a directory in {}", container.name);
        return send(engine, &path, &mut |out| {
            io::copy(&mut io::stdin().lock(), out)?;
            Ok(())
        });
    }
    let local = Path::new(source);
    let info = if follow || source.ends_with('/') {
        fs::metadata(local)
    } else {
        fs::symlink_metadata(local)
    };
    let info = info.with_context(|| format!("reading {source}"))?;
    let (to, name) = if directory {
        let name = if info.is_dir() && content_only(source) {
            PathBuf::from(".")
        } else {
            let whole = fs::canonicalize(
                local
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(Path::new(".")),
            )?;
            match local.file_name() {
                Some(name) => PathBuf::from(name),
                // `.` and `..` have a name only as an absolute path.
                None => whole
                    .join(local)
                    .canonicalize()?
                    .file_name()
                    .map_or(".".into(), PathBuf::from),
            }
        };
        (path.clone(), name)
    } else {
        ensure!(
            !(info.is_dir() && found.is_some()),
            "cannot copy a directory over a file"
        );
        ensure!(
            info.is_dir() || !path.ends_with('/'),
            "{path} does not exist in {}",
            container.name
        );
        let whole = Path::new("/").join(&path);
        let name = whole.file_name().context("invalid destination")?;
        let parent = whole.parent().unwrap_or(Path::new("/"));
        let parent = parent.to_str().context("paths must be UTF-8")?;
        (parent.to_owned(), PathBuf::from(name))
    };
    send(engine, &to, &mut |out| {
        let mut builder = tar::Builder::new(out);
        // Docker cannot unpack the entries that tar uses for files with holes.
        builder.sparse(false);
        builder.follow_symlinks(false);
        if info.is_dir() {
            builder.append_dir_all(&name, local)?;
        } else if info.is_symlink() {
            builder.append_path_with_name(local, &name)?;
        } else {
            ensure!(info.is_file(), "{source} is a special file");
            builder.append_file(&name, &mut File::open(local)?)?;
        }
        builder.finish()?;
        Ok(())
    })
    .with_context(|| format!("copying to {}", container.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("bolt-cp-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Entries are (path, type, link or content). Paths stay as written.
    fn pack(entries: &[(&str, tar::EntryType, &str)]) -> Vec<u8> {
        let mut out = tar::Builder::new(Vec::new());
        for (path, kind, text) in entries {
            let mut header = tar::Header::new_gnu();
            header.as_gnu_mut().unwrap().name[..path.len()].copy_from_slice(path.as_bytes());
            header.set_entry_type(*kind);
            header.set_mode(if kind.is_dir() { 0o755 } else { 0o4644 });
            let content = if kind.is_file() { text } else { "" };
            if !kind.is_file() && !kind.is_dir() {
                header.as_gnu_mut().unwrap().linkname[..text.len()]
                    .copy_from_slice(text.as_bytes());
            }
            header.set_size(content.len() as u64);
            header.set_cksum();
            out.append(&header, content.as_bytes()).unwrap();
        }
        out.into_inner().unwrap()
    }

    const FILE: tar::EntryType = tar::EntryType::Regular;
    const DIR: tar::EntryType = tar::EntryType::Directory;
    const LINK: tar::EntryType = tar::EntryType::Symlink;
    const HARD: tar::EntryType = tar::EntryType::Link;

    #[test]
    fn the_content_of_a_directory_has_names_without_it() {
        let dir = Dir::new("content");
        let tree = pack(&[("./", DIR, ""), ("./d/", DIR, ""), ("./d/a", FILE, "x")]);
        for place in [dir.0.clone(), dir.0.join("new")] {
            extract(&tree[..], None, true, &place).unwrap();
            assert_eq!(fs::read(place.join("d/a")).unwrap(), b"x");
        }
    }

    #[test]
    fn copies_land_where_docker_puts_them() {
        let dir = Dir::new("place");
        let tree = pack(&[
            ("src", DIR, ""),
            ("src/a", FILE, "x"),
            ("src/b", HARD, "src/a"),
        ]);
        let name = Some(Path::new("src"));
        fs::create_dir(dir.0.join("old")).unwrap();
        for (to, content, expected) in [
            ("new", false, "new/a"),
            ("old", false, "old/src/b"),
            ("old", true, "old/b"),
        ] {
            extract(&tree[..], name, content, &dir.0.join(to)).unwrap();
            assert_eq!(fs::read(dir.0.join(expected)).unwrap(), b"x", "{expected}");
        }
        let file = pack(&[("f", FILE, "y")]);
        let name = Some(Path::new("f"));
        for (to, expected) in [("g", "g"), ("old", "old/f"), ("g", "g")] {
            extract(&file[..], name, false, &dir.0.join(to)).unwrap();
            assert_eq!(fs::read(dir.0.join(expected)).unwrap(), b"y", "{expected}");
        }
        for to in ["gone/", "gone/f"] {
            assert!(extract(&file[..], name, false, &dir.0.join(to)).is_err());
        }
        assert!(extract(&tree[..], Some(Path::new("src")), false, &dir.0.join("g")).is_err());
    }

    #[test]
    fn an_archive_cannot_write_outside_its_destination() {
        let name = Some(Path::new("s"));
        for (at, entries) in [
            vec![("s", DIR, ""), ("s/../../out", FILE, "x")],
            vec![("../out", FILE, "x")],
            vec![("s", LINK, ".."), ("s/out", FILE, "x")],
            vec![("other/out", FILE, "x")],
            vec![("s", DIR, ""), ("s/l", LINK, ".."), ("s/l/out", FILE, "x")],
            vec![("s", DIR, ""), ("s/h", HARD, "../secret")],
            vec![
                ("s", DIR, ""),
                ("s/l", LINK, "../secret"),
                ("s/h", HARD, "s/l"),
            ],
        ]
        .iter()
        .enumerate()
        {
            let dir = Dir::new(&format!("escape-{at}"));
            fs::write(dir.0.join("secret"), "keep").unwrap();
            fs::create_dir(dir.0.join("to")).unwrap();
            let result = extract(&pack(entries)[..], name, false, &dir.0.join("to/new"));
            assert!(result.is_err(), "{entries:?}");
            assert!(!dir.0.join("out").exists() && !dir.0.join("to/out").exists());
        }
        // Writing over a link replaces the link and not its target.
        let dir = Dir::new("replace");
        fs::write(dir.0.join("secret"), "keep").unwrap();
        let entries = [
            ("s", DIR, ""),
            ("s/l", LINK, "../secret"),
            ("s/l", FILE, "x"),
        ];
        extract(&pack(&entries)[..], name, false, &dir.0.join("new")).unwrap();
        assert_eq!(fs::read(dir.0.join("secret")).unwrap(), b"keep");
    }

    #[test]
    fn names_of_services_and_local_paths_differ() {
        assert_eq!(remote("web:/etc/x"), Some(("web", "/etc/x")));
        for local in ["./a:b", "/a:b", "plain", "a/b:c", ":x"] {
            assert_eq!(remote(local), None, "{local}");
        }
        assert_eq!(decode("eyJhIjoxfQ==").unwrap(), b"{\"a\":1}");
        assert!(decode("a b").is_err());
    }
}
