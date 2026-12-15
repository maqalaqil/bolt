//! Service environments are explicit project inputs. Never consult the
//! invoking process or shell, and never print values from the file.
use super::literal;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Deserializer, Serialize};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Component, Path},
};

pub(super) const PROJECT_BYTES: usize = 1 << 20;
const SERVICE_BYTES: usize = 128 << 10;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Format {
    Raw,
}

fn required() -> bool {
    true
}

#[derive(Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum Entry {
    Path(String),
    Options {
        path: String,
        #[serde(default = "required")]
        required: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        format: Option<Format>,
    },
}

pub(super) fn entries<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Entry>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Files {
        Path(String),
        List(Vec<Entry>),
    }
    let files = Files::deserialize(d).map_err(|_| {
        serde::de::Error::custom(
            "env_file expects a path or a list of paths or objects with path, optional required (boolean) and optional format (raw)",
        )
    })?;
    Ok(match files {
        Files::Path(path) => vec![Entry::Path(path)],
        Files::List(items) => items,
    })
}

fn open(dir: &Path, name: &str) -> Result<File> {
    let path = Path::new(name);
    ensure!(
        !name.contains(['$', '\0'])
            && !name.ends_with('/')
            && !name.ends_with("/.")
            && path
                .components()
                .all(|p| matches!(p, Component::Normal(_) | Component::CurDir)),
        "expected a relative project path without parent traversal or interpolation"
    );
    let leaf = path.file_name().context("expected a filename")?;
    // Pin every directory separately. O_PATH lets us reject devices and
    // pipes before opening them for I/O. Reopen the checked inode by fd.
    let parent = Path::new("/").join(path.parent().context("missing parent")?);
    let folder = crate::mounts::walk(File::open(dir)?, &parent, false)?;
    let entry = File::options()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
        .open(Path::new(&format!("/proc/self/fd/{}", folder.as_raw_fd())).join(leaf))?;
    ensure!(
        entry.metadata()?.is_file(),
        "expected a regular file without symlinks"
    );
    Ok(File::open(format!("/proc/self/fd/{}", entry.as_raw_fd()))?)
}

pub(super) fn load(
    dir: &Path,
    files: &[Entry],
    budget: &mut usize,
) -> Result<BTreeMap<String, String>> {
    ensure!(files.len() <= 32, "at most 32 env_file entries per service");
    let mut env = BTreeMap::new();
    let mut remaining = SERVICE_BYTES.min(*budget);
    for source in files {
        let (path, required, raw) = match source {
            Entry::Path(path) => (path, true, false),
            Entry::Options {
                path,
                required,
                format,
            } => (path, *required, format.is_some()),
        };
        let file = match open(dir, path) {
            Ok(file) => file,
            Err(err)
                if !required
                    && err
                        .downcast_ref::<io::Error>()
                        .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            {
                continue
            }
            Err(err) => return Err(err.context(format!("opening env_file {path:?}"))),
        };
        let mut contents = String::new();
        file.take((remaining + 1) as u64)
            .read_to_string(&mut contents)
            .with_context(|| format!("reading env_file {path:?}"))?;
        ensure!(
            contents.len() <= remaining,
            "env_file exceeds the service or project byte limit"
        );
        remaining -= contents.len();
        *budget -= contents.len();
        for (index, line) in contents.lines().enumerate() {
            let line = line.trim_start();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (key, value) = pair(line, raw)
                .with_context(|| format!("env_file {path:?}, line {}", index + 1))?;
            env.insert(key.to_owned(), value);
            ensure!(env.len() <= 4096, "too many env_file variables");
        }
    }
    Ok(env)
}

fn pair(line: &str, raw: bool) -> Result<(&str, String)> {
    ensure!(!line.contains(['\0', '\r']), "invalid control character");
    let (key, text) = line
        .split_once('=')
        .context("expected explicit NAME=VALUE")?;
    let key = key.trim_end();
    ensure!(
        !key.is_empty()
            && !key.as_bytes()[0].is_ascii_digit()
            && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "invalid environment name"
    );
    if raw {
        return Ok((key, text.to_owned()));
    }
    let value = text.trim_start();
    if let Some(quote) = value.chars().next().filter(|c| matches!(c, '"' | '\'')) {
        let mut chars = value[1..].chars();
        let mut out = String::new();
        while let Some(c) = chars.next() {
            if c == quote {
                let tail = chars.as_str().trim_start();
                ensure!(
                    tail.is_empty() || tail.starts_with('#'),
                    "unexpected text after quoted value"
                );
                return Ok((key, if quote == '"' { literal(&out)? } else { out }));
            }
            if c == '\\' && quote == '"' {
                out.push(match chars.next() {
                    Some('n') => '\n',
                    Some('t') => '\t',
                    Some('r') => '\r',
                    Some(c @ ('\\' | '"')) => c,
                    _ => bail!("unsupported double-quoted escape"),
                });
            } else if c == '\\' && chars.as_str().starts_with('\'') {
                chars.next();
                out.push('\'');
            } else {
                out.push(c);
            }
        }
        bail!("unterminated quoted value")
    }
    let end = text
        .match_indices('#')
        .find(|(i, _)| text[..*i].ends_with([' ', '\t']))
        .map_or(text.len(), |(i, _)| i);
    Ok((key, literal(text[..end].trim())?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_explicit_values_without_host_expansion() {
        for (input, expected) in [
            ("K=", ""),
            ("K= # empty", ""),
            ("K = text=more#tag # comment", "text=more#tag"),
            ("K=abc\t# comment", "abc"),
            ("K=ca$$h", "ca$h"),
            ("K='$HOME # ok' # ignored", "$HOME # ok"),
            (r#"K='can\'t'"#, "can't"),
            (r#"K="a\n\"b\"\\c\t""#, "a\n\"b\"\\c\t"),
            ("K='🚀'", "🚀"),
        ] {
            assert_eq!(pair(input, false).unwrap(), ("K", expected.to_owned()));
        }
        let raw = r#"K= "$HOME" # retained"#;
        assert_eq!(pair(raw, true).unwrap().1, raw[2..]);
        for bad in [
            "A",
            "B=$HOME",
            "B=\"$TOKEN\"",
            "B=\0",
            "B='unfinished",
            "B=\"text\" junk",
            "B=\"\\q\"",
            "A B=1",
            "1A=x",
            "=x",
        ] {
            assert!(pair(bad, false).is_err(), "{bad:?}");
        }
    }
}
