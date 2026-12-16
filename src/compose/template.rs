//! Compose variable substitution. Unset names become empty and are collected
//! for one warning each. Errors never repeat the text around a reference,
//! which can hold a secret.
use anyhow::{bail, ensure, Context, Result};
use std::{cell::RefCell, collections::BTreeSet};

// A short file can define variables that double in size at every step.
const MAX_VALUE: usize = 1 << 20;
const MAX_DEPTH: usize = 32;

pub(super) type Lookup<'a> = &'a dyn Fn(&str) -> Option<String>;

#[derive(Default)]
pub(super) struct Missing(RefCell<BTreeSet<String>>);

impl Missing {
    pub fn warn(&self) {
        for name in self.0.take() {
            eprintln!(
                "bolt: warning: the {name:?} variable is not set. Defaulting to a blank string"
            );
        }
    }
}

pub(super) fn expand(text: &str, lookup: Lookup, missing: &Missing) -> Result<String> {
    substitute(text, lookup, missing, MAX_DEPTH)
}

fn name_length(text: &str) -> usize {
    if text.starts_with(|c: char| c.is_ascii_digit()) {
        return 0;
    }
    text.bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count()
}

/// Find the brace that closes a reference whose body starts at `text`.
fn closing(text: &str) -> Option<usize> {
    let mut open = 1;
    for (index, byte) in text.bytes().enumerate() {
        match byte {
            b'{' => open += 1,
            b'}' => open -= 1,
            _ => (),
        }
        if open == 0 {
            return Some(index);
        }
    }
    None
}

fn substitute(text: &str, lookup: Lookup, missing: &Missing, depth: usize) -> Result<String> {
    ensure!(depth > 0, "variable defaults are nested too deeply");
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('$') {
        out.push_str(&rest[..start]);
        rest = &rest[start + 1..];
        if let Some(tail) = rest.strip_prefix('$') {
            out.push('$');
            rest = tail;
        } else if let Some(body) = rest.strip_prefix('{') {
            let end = closing(body).context("a ${ reference has no closing brace")?;
            out.push_str(&braced(&body[..end], lookup, missing, depth)?);
            rest = &body[end + 1..];
        } else {
            let end = name_length(rest);
            if end == 0 {
                // Docker keeps a dollar sign that starts no reference.
                out.push('$');
            } else {
                out.push_str(&value(&rest[..end], lookup, missing));
                rest = &rest[end..];
            }
        }
        ensure!(out.len() <= MAX_VALUE, "an expanded value exceeds 1 MiB");
    }
    out.push_str(rest);
    ensure!(out.len() <= MAX_VALUE, "an expanded value exceeds 1 MiB");
    Ok(out)
}

fn value(name: &str, lookup: Lookup, missing: &Missing) -> String {
    lookup(name).unwrap_or_else(|| {
        missing.0.borrow_mut().insert(name.to_owned());
        String::new()
    })
}

fn braced(body: &str, lookup: Lookup, missing: &Missing, depth: usize) -> Result<String> {
    let (name, operation) = body.split_at(name_length(body));
    ensure!(
        !name.is_empty(),
        "a ${{...}} reference needs a variable name. Use $$ for a literal dollar"
    );
    if operation.is_empty() {
        return Ok(value(name, lookup, missing));
    }
    let (operation, strict) = match operation.strip_prefix(':') {
        Some(rest) => (rest, true),
        None => (operation, false),
    };
    // A colon makes an empty variable count as unset.
    let set = lookup(name).filter(|v| !strict || !v.is_empty());
    let inner = |text| substitute(text, lookup, missing, depth - 1);
    if let Some(default) = operation.strip_prefix('-') {
        set.map_or_else(|| inner(default), Ok)
    } else if let Some(replacement) = operation.strip_prefix('+') {
        set.map_or_else(|| Ok(String::new()), |_| inner(replacement))
    } else if let Some(message) = operation.strip_prefix('?') {
        match set {
            Some(value) => Ok(value),
            None if message.is_empty() => bail!("required variable {name} is missing a value"),
            None => bail!(
                "required variable {name} is missing a value: {}",
                inner(message)?
            ),
        }
    } else {
        bail!("invalid reference to variable {name}. Use $$ for a literal dollar")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(name: &str) -> Option<String> {
        match name {
            "X" => Some("v".into()),
            "EMPTY" => Some(String::new()),
            _ => None,
        }
    }

    // Every expectation was recorded from Docker Compose 5.8.1.
    #[test]
    fn references_match_docker_compose() {
        let missing = Missing::default();
        for (text, expected) in [
            ("$X-${X}é", "v-vé"),
            ("$UNSET", ""),
            ("${UNSET:-d}${UNSET-d}", "dd"),
            ("${EMPTY:-d}|${EMPTY-d}", "d|"),
            ("${X:+y}${EMPTY:+n}${EMPTY+y}${UNSET+n}", "yy"),
            ("${EMPTY?message}", ""),
            ("${UNSET:-${X}z}", "vz"),
            ("${UNSET:-a}b}", "ab}"),
            ("${UNSET:-{}}", "{}"),
            ("${UNSET:-a:b?c}", "a:b?c"),
            ("${X:-a$$b}", "v"),
            ("$$X $$$X", "$X $v"),
            ("$ a$ $1 $(x)", "$ a$ $1 $(x)"),
        ] {
            assert_eq!(expand(text, &get, &missing).unwrap(), expected, "{text}");
        }
        assert_eq!(missing.0.take().into_iter().collect::<Vec<_>>(), ["UNSET"]);
        for bad in [
            "${}",
            "${1}",
            "${X",
            "${X!}",
            "${X:}",
            "${X.y}",
            "${X//a/b}",
        ] {
            assert!(expand(bad, &get, &missing).is_err(), "{bad}");
        }
        for (text, message) in [
            ("${UNSET:?a:-b}", "UNSET is missing a value: a:-b"),
            ("${EMPTY:?}", "EMPTY is missing a value"),
        ] {
            let error = expand(text, &get, &missing).unwrap_err().to_string();
            assert!(error.ends_with(message), "{error}");
        }
    }

    #[test]
    fn expansion_is_bounded_and_errors_hide_surrounding_text() {
        let missing = Missing::default();
        let large = |_: &str| Some("x".repeat(MAX_VALUE / 2 + 1));
        assert!(expand("$A", &large, &missing).is_ok());
        assert!(expand("$A$A", &large, &missing).is_err());
        let nested = format!("{}{}", "${U:-".repeat(40), "}".repeat(40));
        assert!(expand(&nested, &get, &missing).is_err());
        let error = expand("secret${X", &get, &missing).unwrap_err();
        assert!(!format!("{error:#}").contains("secret"));
    }
}
