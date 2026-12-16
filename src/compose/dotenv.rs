//! Parse .env and env_file documents as Docker Compose does. Report a file
//! and line for each error but never a value.
use super::template::{expand, Lookup, Missing};
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

pub(super) const PROJECT_BYTES: usize = 1 << 20;
pub(super) const FILE_BYTES: usize = 128 << 10;
const MAX_VARIABLES: usize = 4096;

pub(super) type Variables = BTreeMap<String, String>;

pub(super) fn valid_name(name: &str) -> bool {
    let valid = |b: u8| b.is_ascii_alphanumeric() || b"_.-[]".contains(&b);
    !name.is_empty() && name.bytes().all(valid)
}

/// Read one file into `env`. Return false if an optional file is missing.
/// A nonblocking open cannot hang on a pipe before its type is checked.
pub(super) fn load(
    path: &Path,
    required: bool,
    raw: bool,
    env: &mut Variables,
    remaining: &mut usize,
    lookup: Lookup,
    missing: &Missing,
) -> Result<bool> {
    let file = match File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if !required && e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e).with_context(|| format!("opening {}", path.display())),
    };
    ensure!(
        file.metadata()?.is_file(),
        "{} is not a regular file",
        path.display()
    );
    let mut text = String::new();
    file.take(*remaining as u64 + 1)
        .read_to_string(&mut text)
        .with_context(|| format!("reading {}", path.display()))?;
    ensure!(
        text.len() <= *remaining,
        "{} exceeds the environment file size limit",
        path.display()
    );
    *remaining -= text.len();
    if raw {
        parse_raw(&text, env, lookup)
    } else {
        parse(&text, env, lookup, missing)
    }
    .with_context(|| format!("reading {}", path.display()))?;
    ensure!(
        env.len() <= MAX_VARIABLES,
        "too many environment file variables"
    );
    Ok(true)
}

fn parse_raw(text: &str, env: &mut Variables, lookup: Lookup) -> Result<()> {
    for (index, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let line = line.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, value) = match line.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (line, lookup(line)),
        };
        ensure!(
            !name.is_empty() && !name.contains(char::is_whitespace) && !line.contains('\0'),
            "line {}: invalid variable name",
            index + 1
        );
        if let Some(value) = value {
            env.insert(name.to_owned(), value);
        }
    }
    Ok(())
}

fn parse(text: &str, env: &mut Variables, lookup: Lookup, missing: &Missing) -> Result<()> {
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let mut rest = text.as_str();
    // Count each newline once. Files can have very many short lines.
    let (mut line, mut counted) = (1, 0);
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            return Ok(());
        }
        let position = text.len() - rest.len();
        line += text[counted..position].matches('\n').count();
        counted = position;
        if rest.starts_with('#') {
            rest = rest.find('\n').map_or("", |end| &rest[end..]);
            continue;
        }
        rest = statement(rest, env, lookup, missing).with_context(|| format!("line {line}"))?;
    }
}

/// Parse one assignment or inherited name and return the remaining text.
fn statement<'a>(
    text: &'a str,
    env: &mut Variables,
    lookup: Lookup,
    missing: &Missing,
) -> Result<&'a str> {
    let text = text
        .strip_prefix("export")
        .filter(|rest| rest.starts_with([' ', '\t']))
        .map_or(text, str::trim_start);
    let end = text.find(['=', ':', '\n']).unwrap_or(text.len());
    let name = text[..end].trim();
    ensure!(!name.is_empty(), "a variable name cannot be empty");
    ensure!(valid_name(name), "invalid environment variable name");
    if text[end..].is_empty() || text[end..].starts_with('\n') {
        // A bare name passes through a variable that is already set.
        if let Some(value) = lookup(name) {
            env.insert(name.to_owned(), value);
        }
        return Ok(&text[end..]);
    }
    let after = &text[end + 1..];
    let value = after.trim_start_matches([' ', '\t']);
    // Earlier assignments are visible, but the caller's environment wins.
    let (value, rest) = {
        let known = |key: &str| lookup(key).or_else(|| env.get(key).cloned());
        match value.chars().next() {
            Some('\'') => single(&value[1..])?,
            Some('"') => {
                let (template, rest) = double(&value[1..])?;
                (expand(&template, &known, missing)?, rest)
            }
            _ => {
                let (line, rest) = after.split_at(after.find('\n').unwrap_or(after.len()));
                let end = line
                    .match_indices('#')
                    .find(|(i, _)| line[..*i].ends_with([' ', '\t']))
                    .map_or(line.len(), |(i, _)| i);
                (expand(line[..end].trim(), &known, missing)?, rest)
            }
        }
    };
    ensure!(!value.contains('\0'), "NUL in an environment value");
    env.insert(name.to_owned(), value);
    Ok(rest)
}

fn single(text: &str) -> Result<(String, &str)> {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => return Ok((out, chars.as_str())),
            '\\' if chars.as_str().starts_with('\'') => {
                chars.next();
                out.push('\'');
            }
            _ => out.push(c),
        }
    }
    bail!("unterminated quoted value")
}

/// Decode escapes into a template, where an escaped dollar stays literal.
fn double(text: &str) -> Result<(String, &str)> {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Ok((out, chars.as_str())),
            '\\' => match chars.next().context("unterminated quoted value")? {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                c @ ('"' | '\\') => out.push(c),
                '$' => out.push_str("$$"),
                other => out.extend(['\\', other]),
            },
            _ => out.push(c),
        }
    }
    bail!("unterminated quoted value")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(name: &str) -> Option<String> {
        (name == "X").then(|| "v".into())
    }

    fn read(text: &str, raw: bool) -> Result<Vec<(String, String)>> {
        let mut env = Variables::new();
        if raw {
            parse_raw(text, &mut env, &get)?;
        } else {
            parse(text, &mut env, &get, &Missing::default())?;
        }
        Ok(env.into_iter().collect())
    }

    // Recorded from Docker Compose 5.8.1, except for `K= # empty`. Docker
    // keeps that comment as the value. Bolt has always treated it as empty.
    #[test]
    fn assignments_match_docker_compose() {
        for (text, expected) in [
            ("K=", ""),
            ("K= # empty", ""),
            ("K=#c", "#c"),
            ("K = text=more#tag # comment", "text=more#tag"),
            ("K=abc\t# comment", "abc"),
            ("K: a", "a"),
            ("export K=a", "a"),
            ("\u{feff}  K=a\r", "a"),
            ("K==a", "=a"),
            ("K=a\nK=b", "b"),
            ("K=a\\nb", "a\\nb"),
            ("K=a\"b\"", "a\"b\""),
            ("K=$X", "v"),
            ("K=${N:-d}", "d"),
            ("K=${N}", ""),
            ("K=ca$$h", "ca$h"),
            ("K='$HOME # ok' # ignored", "$HOME # ok"),
            (r#"K='can\'t'"#, "can't"),
            (r"K='a\nb'", r"a\nb"),
            ("K='a\nb'", "a\nb"),
            ("K=\"a\nb\"", "a\nb"),
            (r#"K="a\n\"b\"\\c\t\$X \q$X""#, "a\n\"b\"\\c\t$X \\qv"),
            ("K='🚀'", "🚀"),
        ] {
            assert_eq!(read(text, false).unwrap(), [("K".into(), expected.into())]);
        }
        let pairs = |text, raw| {
            let values = read(text, raw).unwrap();
            let shown: Vec<_> = values.iter().map(|(k, v)| format!("{k}={v}")).collect();
            shown.join(",")
        };
        // The caller's X wins over the file, also inside later values.
        assert_eq!(pairs("X=1\nK=$X$L\nL=2\nM=$L", false), "K=v,L=2,M=2,X=1");
        assert_eq!(pairs("#c\n\nABSENT\nX\nA.b-c[0]=1\n1K=2", false), {
            "1K=2,A.b-c[0]=1,X=v"
        });
        assert_eq!(pairs("K= \"$X\" # c \n#c\nX\nABSENT", true), {
            "K= \"$X\" # c ,X=v"
        });
        for bad in [
            "B='unfinished",
            "B=\"text\" \"junk\"",
            "B=${X",
            "B=\"\\",
            "A B=1",
            "=x",
            "B=\0",
        ] {
            assert!(read(bad, false).is_err(), "{bad:?}");
        }
        for bad in ["export K=1", "=x", "K L"] {
            assert!(read(bad, true).is_err(), "{bad:?}");
        }
    }
}
