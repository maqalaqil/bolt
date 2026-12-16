//! `bolt cp`, `bolt diff` and `bolt export`.
use super::{
    args::{Args, Opt},
    container, escape, Server,
};
use crate::{
    client::Reply,
    files::{pack_host, unpack_host},
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
};

const TAR: &str = "application/x-tar";
// Go's numbering of file types, which the API uses.
const DIRECTORY: u64 = 1 << 31;

/// One side of a copy: `NAME:PATH`, or a local path.
fn split(text: &str) -> (Option<&str>, &str) {
    match text.split_once(':') {
        Some((name, path)) if !name.is_empty() && !text.starts_with(['/', '.']) => {
            (Some(name), path)
        }
        _ => (None, text),
    }
}

pub(super) fn copy(server: &mut Server, args: Vec<String>) -> Result<i32> {
    let usage = "usage: bolt cp [-a] [-L] CONTAINER:PATH LOCAL_PATH|- | \
                 bolt cp [-a] [-L] LOCAL_PATH|- CONTAINER:PATH";
    let options = [
        Opt::flag("--archive", Some("-a")),
        Opt::flag("--follow-link", Some("-L")),
    ];
    let args = Args::parse(args, usage, &options)?;
    let [from, to] = args.names(2, 2)? else {
        bail!(usage);
    };
    let follow = args.has("--follow-link");
    let keep_owner = args.has("--archive");
    match (split(from), split(to)) {
        ((Some(name), path), (None, local)) => {
            ensure!(
                !keep_owner,
                "-a keeps users only for copies into a container. Files outside belong to you"
            );
            download(server, name, path, local, follow)?;
        }
        ((None, local), (Some(name), path)) => {
            upload(server, local, name, path, follow, keep_owner)?
        }
        _ => bail!("exactly one side must be CONTAINER:PATH"),
    }
    Ok(0)
}

fn archive(name: &str, path: &str) -> Result<String> {
    ensure!(!path.is_empty(), "name a path in the container");
    let path = match path.starts_with('/') {
        true => path.to_owned(),
        false => format!("/{path}"),
    };
    Ok(format!(
        "/v1.44/{}/archive?path={}",
        container(name)?,
        escape(&path)
    ))
}

/// What the server says about a file, or nothing if it does not exist.
fn describe(server: &mut Server, name: &str, path: &str) -> Result<Option<Value>> {
    let reply = server.client.send("HEAD", &archive(name, path)?, None)?;
    if reply.status() == 404 {
        drop(reply);
        // A missing container is an error, a missing file can be created.
        server.call("GET", &format!("{}/json", container(name)?), None)?;
        return Ok(None);
    }
    let status = reply.status();
    ensure!(status == 200, "cannot open {path} (HTTP {status})");
    facts(&reply).map(Some)
}

fn facts(reply: &Reply<'_>) -> Result<Value> {
    let text = reply.described().context("the file has no description")?;
    Ok(serde_json::from_slice(&decode(text)?)?)
}

fn is_dir(facts: &Value) -> bool {
    facts["mode"].as_u64().unwrap_or(0) & DIRECTORY != 0
}

fn decode(text: &str) -> Result<Vec<u8>> {
    let (mut bits, mut count, mut out) = (0u32, 0, Vec::new());
    for byte in text.trim_end_matches('=').bytes() {
        let digit = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => bail!("invalid file description"),
        };
        bits = bits << 6 | u32::from(digit);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    Ok(out)
}

/// Follow a link of the container to what it names.
fn resolve(server: &mut Server, name: &str, path: &str) -> Result<(String, Option<Value>)> {
    let Some(facts) = describe(server, name, path)? else {
        return Ok((path.to_owned(), None));
    };
    match facts["linkTarget"].as_str() {
        Some(target) if !target.is_empty() => {
            let target = target.to_owned();
            let facts = describe(server, name, &target)?;
            Ok((target, facts))
        }
        _ => Ok((path.to_owned(), Some(facts))),
    }
}

/// Where to unpack, and the name to use there instead of the archived one.
#[derive(Debug, PartialEq)]
struct Place {
    directory: PathBuf,
    rename: Option<OsString>,
}

/// Docker's rules: copy into an existing directory, or to a new name in one.
fn place(path: &str, existing: Option<bool>, source_is_dir: bool) -> Result<Place> {
    if existing == Some(true) {
        return Ok(Place {
            directory: path.into(),
            rename: None,
        });
    }
    ensure!(
        existing.is_none() || !source_is_dir,
        "cannot copy a directory over the file {path}"
    );
    ensure!(
        source_is_dir || !path.ends_with('/'),
        "the directory {path} does not exist"
    );
    let path = Path::new(path);
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.into(),
        _ => PathBuf::from("."),
    };
    let name = path.file_name().context("the destination has no name")?;
    Ok(Place {
        directory,
        rename: Some(name.into()),
    })
}

fn download(server: &mut Server, name: &str, path: &str, to: &str, follow: bool) -> Result<()> {
    let path = match follow {
        true => resolve(server, name, path)?.0,
        false => path.to_owned(),
    };
    let to_stdout = to == "-";
    ensure!(
        !to_stdout || !io::stdout().is_terminal(),
        "refusing to write an archive to a terminal. Redirect the output"
    );
    let reply = server.client.send("GET", &archive(name, &path)?, None)?;
    let mut reply = reply.success()?;
    if to_stdout {
        let mut out = io::stdout().lock();
        io::copy(&mut reply, &mut out)?;
        return Ok(out.flush()?);
    }
    let existing = match fs::metadata(to) {
        Ok(meta) => Some(meta.is_dir()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("opening {to}")),
    };
    let place = place(to, existing, is_dir(&facts(&reply)?))?;
    unpack_host(reply, &place.directory, place.rename)
}

fn upload(
    server: &mut Server,
    from: &str,
    name: &str,
    path: &str,
    follow: bool,
    keep_owner: bool,
) -> Result<()> {
    let (path, existing) = resolve(server, name, path)?;
    let existing = existing.as_ref().map(is_dir);
    let mut query = "&noOverwriteDirNonDir=true".to_owned();
    if keep_owner {
        query.push_str("&copyUIDGID=true");
    }
    if from == "-" {
        ensure!(
            existing == Some(true),
            "an archive needs an existing directory, not {path}"
        );
        let target = archive(name, &path)? + &query;
        let reply = server.client.send_stream("PUT", &target, TAR, |out| {
            io::copy(&mut io::stdin().lock(), out)?;
            Ok(())
        })?;
        reply.success()?;
        return Ok(());
    }
    let content_only = from == "." || from.ends_with("/.");
    let source = match follow || content_only || Path::new(from).file_name().is_none() {
        true => fs::canonicalize(from).with_context(|| format!("opening {from}"))?,
        false => PathBuf::from(from),
    };
    let meta = fs::symlink_metadata(&source).with_context(|| format!("opening {from}"))?;
    ensure!(
        !from.ends_with('/') || fs::metadata(&source)?.is_dir(),
        "{from} is not a directory"
    );
    let place = place(&path, existing, meta.is_dir())?;
    let name_there: Option<&OsStr> = match &place.rename {
        Some(name) => Some(name),
        // Into an existing directory: either only the content, or the source
        // under the name that the user gave.
        None if content_only => None,
        None => Some(
            match follow {
                true => Path::new(from).file_name().or(source.file_name()),
                false => source.file_name(),
            }
            .context("the source has no name")?,
        ),
    };
    let directory = place.directory.to_str().context("names must be UTF-8")?;
    let target = archive(name, directory)? + &query;
    // Docker's documentation promises files of the container's root user.
    let owner = (!keep_owner).then_some((0, 0));
    let reply = server.client.send_stream("PUT", &target, TAR, |out| {
        pack_host(out, &source, name_there, owner)
    })?;
    reply.success()?;
    Ok(())
}

pub(super) fn diff(server: &mut Server, args: Vec<String>) -> Result<i32> {
    let args = Args::parse(args, "usage: bolt diff CONTAINER", &[])?;
    let name = &args.names(1, 1)?[0];
    let list = server.call("GET", &format!("{}/changes", container(name)?), None)?;
    let mut out = io::stdout().lock();
    for change in list.as_array().into_iter().flatten() {
        let kind = match change["Kind"].as_u64() {
            Some(0) => 'C',
            Some(1) => 'A',
            Some(2) => 'D',
            _ => bail!("unexpected kind of change"),
        };
        let path = change["Path"].as_str().context("change without a path")?;
        writeln!(out, "{kind} {path}")?;
    }
    Ok(0)
}

pub(super) fn export(server: &mut Server, args: Vec<String>) -> Result<i32> {
    let usage = "usage: bolt export [-o FILE] CONTAINER";
    let args = Args::parse(args, usage, &[Opt::value("--output", Some("-o"))])?;
    let name = &args.names(1, 1)?[0];
    let output = args.get("--output");
    ensure!(
        output.is_some() || !io::stdout().is_terminal(),
        "refusing to write an archive to a terminal. Use -o FILE"
    );
    let target = format!("/v1.44/{}/export", container(name)?);
    let mut reply = server.client.send("GET", &target, None)?.success()?;
    let Some(path) = output else {
        let mut out = io::stdout().lock();
        io::copy(&mut reply, &mut out)?;
        out.flush()?;
        return Ok(0);
    };
    let mut file = File::create(path).with_context(|| format!("creating {path}"))?;
    if let Err(error) = io::copy(&mut reply, &mut file) {
        // Half an archive must not pass for a whole one.
        let _ = fs::remove_file(path);
        return Err(error).with_context(|| format!("writing {path}"));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sides_are_told_apart_like_in_docker() {
        assert_eq!(split("web:/etc"), (Some("web"), "/etc"));
        assert_eq!(split("./a:b"), (None, "./a:b"));
        assert_eq!(split("/a:b"), (None, "/a:b"));
        assert_eq!(split("file"), (None, "file"));
        assert_eq!(split("-"), (None, "-"));
    }

    #[test]
    fn destinations_follow_dockers_rules() {
        let at = |directory: &str, rename: Option<&str>| Place {
            directory: directory.into(),
            rename: rename.map(Into::into),
        };
        assert_eq!(place("/srv", Some(true), false).unwrap(), at("/srv", None));
        assert_eq!(place("/srv/a", None, true).unwrap(), at("/srv", Some("a")));
        assert_eq!(place("a", Some(false), false).unwrap(), at(".", Some("a")));
        assert_eq!(place("/srv/a/", None, true).unwrap(), at("/srv", Some("a")));
        assert!(place("/srv/a", Some(false), true).is_err());
        assert!(place("/srv/a/", None, false).is_err());
    }

    #[test]
    fn descriptions_decode() {
        for (text, data) in [
            ("", ""),
            ("Zg==", "f"),
            ("Zm8=", "fo"),
            ("Zm9vYg==", "foob"),
        ] {
            assert_eq!(decode(text).unwrap(), data.as_bytes());
        }
        assert!(decode("a*").is_err());
    }
}
