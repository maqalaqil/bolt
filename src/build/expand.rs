//! Variables, quotes and escapes in Dockerfile arguments.
use anyhow::{bail, ensure, Context, Result};
use std::{iter::Peekable, str::Chars};

/// Build values can expand to each other. Bound what one argument can grow to.
const MAX_EXPANDED: usize = 1 << 20;
const MAX_DEPTH: usize = 32;

pub fn is_name(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Later entries replace earlier ones but keep the earlier position.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Env(pub Vec<(String, String)>);

impl Env {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn set(&mut self, name: &str, value: &str) {
        match self.0.iter_mut().find(|(key, _)| key == name) {
            Some((_, old)) => value.clone_into(old),
            None => self.0.push((name.to_owned(), value.to_owned())),
        }
    }
}

struct Expander<'a> {
    chars: Peekable<Chars<'a>>,
    env: &'a Env,
    escape: char,
    depth: usize,
    references: Option<&'a mut Vec<String>>,
}

/// Expand one argument into exactly one word.
pub fn word(text: &str, env: &Env, escape: char) -> Result<String> {
    tracking(text, env, escape, None)
}

/// Outline requests need the variable names as well as the value. Use the
/// real quote, escape and parameter-expansion rules rather than scanning '$'.
pub(super) fn tracking(
    text: &str,
    env: &Env,
    escape: char,
    references: Option<&mut Vec<String>>,
) -> Result<String> {
    // Most arguments contain nothing to expand.
    if !text.contains(['$', '\'', '"', escape]) {
        return Ok(text.to_owned());
    }
    let mut expander = Expander {
        chars: text.chars().peekable(),
        env,
        escape,
        depth: 0,
        references,
    };
    expander
        .until(None, false)
        .with_context(|| format!("expanding {text:?}"))
}

/// Expand a heredoc. Quotes are ordinary characters there.
pub fn document(text: &str, env: &Env, escape: char) -> Result<String> {
    let mut expander = Expander {
        chars: text.chars().peekable(),
        env,
        escape,
        depth: 0,
        references: None,
    };
    let mut out = String::new();
    while let Some(c) = expander.chars.next() {
        match c {
            '$' => out.push_str(&expander.variable()?),
            c if c == escape => match expander.chars.next() {
                Some(next) if next == '$' || next == escape => out.push(next),
                Some(next) => out.extend([c, next]),
                None => out.push(c),
            },
            c => out.push(c),
        }
        ensure!(out.len() <= MAX_EXPANDED, "expanded heredoc is too long");
    }
    Ok(out)
}

impl Expander<'_> {
    // Read to `stop`, which is consumed, or to the end. Patterns keep their
    // escapes so that `\*` still means a literal star.
    fn until(&mut self, stop: Option<char>, raw: bool) -> Result<String> {
        let mut out = String::new();
        while let Some(c) = self.chars.next() {
            ensure!(out.len() <= MAX_EXPANDED, "expanded value is too long");
            match c {
                _ if Some(c) == stop => return Ok(out),
                '\'' => loop {
                    match self.chars.next().context("unterminated single quote")? {
                        '\'' => break,
                        c => out.push(c),
                    }
                },
                '"' => self.double_quoted(&mut out)?,
                '$' => out.push_str(&self.variable()?),
                c if c == self.escape => {
                    if raw {
                        out.push('\\');
                    }
                    match self.chars.next() {
                        Some(next) => out.push(next),
                        None if raw => {}
                        None => out.push(c),
                    }
                }
                c => out.push(c),
            }
        }
        match stop {
            Some(stop) => bail!("missing {stop:?} after a variable"),
            None => Ok(out),
        }
    }

    fn double_quoted(&mut self, out: &mut String) -> Result<()> {
        loop {
            match self.chars.next().context("unterminated double quote")? {
                '"' => return Ok(()),
                '$' => out.push_str(&self.variable()?),
                c if c == self.escape => {
                    let next = self.chars.next().context("unterminated double quote")?;
                    if next != '"' && next != '$' && next != self.escape {
                        out.push(c);
                    }
                    out.push(next);
                }
                c => out.push(c),
            }
            ensure!(out.len() <= MAX_EXPANDED, "expanded value is too long");
        }
    }

    fn name(&mut self) -> String {
        let mut name = String::new();
        let digits = self.chars.peek().is_some_and(char::is_ascii_digit);
        while let Some(&c) = self.chars.peek() {
            let fits = if digits {
                c.is_ascii_digit()
            } else {
                c.is_ascii_alphanumeric() || c == '_'
            };
            if !fits {
                break;
            }
            name.push(c);
            self.chars.next();
        }
        if name.is_empty() {
            if let Some(&c) = self.chars.peek() {
                if "@*#?-$!".contains(c) {
                    name.push(c);
                    self.chars.next();
                }
            }
        }
        if let Some(references) = &mut self.references {
            references.push(name.clone());
        }
        name
    }

    // Called after the dollar sign.
    fn variable(&mut self) -> Result<String> {
        if self.chars.peek() != Some(&'{') {
            let name = self.name();
            if name.is_empty() {
                return Ok("$".into());
            }
            return Ok(self.env.get(&name).unwrap_or_default().to_owned());
        }
        self.chars.next();
        self.depth += 1;
        ensure!(self.depth <= MAX_DEPTH, "variables are nested too deeply");
        let value = self.braced();
        self.depth -= 1;
        value
    }

    fn braced(&mut self) -> Result<String> {
        let name = self.name();
        ensure!(!name.is_empty(), "missing variable name in ${{}}");
        let value = self.env.get(&name).map(str::to_owned);
        let mut modifier = self.chars.next().context("missing } after a variable")?;
        if modifier == '}' {
            return Ok(value.unwrap_or_default());
        }
        let mut present = value.is_some();
        if modifier == ':' {
            present = value.as_ref().is_some_and(|v| !v.is_empty());
            modifier = self.chars.next().context("missing } after a variable")?;
            ensure!(
                "+-?".contains(modifier),
                "unsupported modifier :{modifier} in ${{{name}}}"
            );
        }
        match modifier {
            '-' | '+' | '?' => {
                let word = self.until(Some('}'), false)?;
                match modifier {
                    '-' if present => Ok(value.unwrap_or_default()),
                    '-' => Ok(word),
                    '+' if present => Ok(word),
                    '+' => Ok(String::new()),
                    _ if present => Ok(value.unwrap_or_default()),
                    _ if word.is_empty() => bail!("{name} is not set"),
                    _ => bail!("{name}: {word}"),
                }
            }
            '#' | '%' => {
                let greedy = self.chars.peek() == Some(&modifier);
                if greedy {
                    self.chars.next();
                }
                let pattern = Pattern::new(&self.until(Some('}'), true)?);
                let value = value.unwrap_or_default();
                Ok(pattern.trim(&value, modifier == '#', greedy).to_owned())
            }
            '/' => {
                let all = self.chars.peek() == Some(&'/');
                if all {
                    self.chars.next();
                }
                let pattern = Pattern::new(&self.until(Some('/'), true)?);
                let replacement = self.until(Some('}'), false)?;
                pattern.replace(&value.unwrap_or_default(), &replacement, all)
            }
            _ => bail!("unsupported modifier {modifier} in ${{{name}}}"),
        }
    }
}

enum Glob {
    Any,
    One,
    Literal(char),
}

/// `*`, `?` and literal characters, as in a shell parameter expansion.
struct Pattern(Vec<Glob>);

impl Pattern {
    fn new(text: &str) -> Self {
        let mut chars = text.chars();
        let mut parts = Vec::new();
        while let Some(c) = chars.next() {
            parts.push(match c {
                '*' => Glob::Any,
                '?' => Glob::One,
                '\\' => Glob::Literal(chars.next().unwrap_or('\\')),
                c => Glob::Literal(c),
            });
        }
        Self(parts)
    }

    // Byte lengths of every prefix that the whole pattern matches, shortest
    // first. Tracking all states at once avoids exponential backtracking.
    fn prefixes(&self, text: &str) -> Vec<usize> {
        let parts = &self.0;
        let settle = |states: &mut Vec<bool>| {
            for at in 0..parts.len() {
                if states[at] && matches!(parts[at], Glob::Any) {
                    states[at + 1] = true;
                }
            }
        };
        let mut states = vec![false; parts.len() + 1];
        states[0] = true;
        settle(&mut states);
        let mut found = Vec::new();
        if states[parts.len()] {
            found.push(0);
        }
        for (at, c) in text.char_indices() {
            let mut next = vec![false; parts.len() + 1];
            for (state, part) in parts.iter().enumerate() {
                if states[state] {
                    match part {
                        Glob::Any => next[state] = true,
                        Glob::One => next[state + 1] = true,
                        Glob::Literal(l) if *l == c => next[state + 1] = true,
                        Glob::Literal(_) => {}
                    }
                }
            }
            settle(&mut next);
            states = next;
            if states[parts.len()] {
                found.push(at + c.len_utf8());
            }
            if !states.contains(&true) {
                break;
            }
        }
        found
    }

    fn trim<'a>(&self, text: &'a str, front: bool, greedy: bool) -> &'a str {
        if front {
            let found = self.prefixes(text);
            let end = if greedy { found.last() } else { found.first() };
            return &text[end.copied().unwrap_or(0)..];
        }
        let mut starts: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
        starts.push(text.len());
        let matches = |start: &&usize| {
            self.prefixes(&text[**start..]).last() == Some(&(text.len() - **start))
        };
        let start = if greedy {
            starts.iter().find(matches)
        } else {
            starts.iter().rev().find(matches)
        };
        &text[..start.copied().unwrap_or(text.len())]
    }

    fn replace(&self, text: &str, with: &str, all: bool) -> Result<String> {
        let mut out = String::new();
        let mut rest = text;
        while !rest.is_empty() {
            let length = self.prefixes(rest).last().copied().unwrap_or(0);
            if length > 0 {
                out.push_str(with);
                rest = &rest[length..];
                if !all {
                    break;
                }
            } else {
                let next = rest.chars().next().map_or(0, char::len_utf8);
                out.push_str(&rest[..next]);
                rest = &rest[next..];
            }
            ensure!(out.len() <= MAX_EXPANDED, "expanded value is too long");
        }
        out.push_str(rest);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> Env {
        let mut env = Env::default();
        for (name, value) in [
            ("A", "one"),
            ("EMPTY", ""),
            ("FILE", "dir/app.tar.gz"),
            ("V", "v1.2.3"),
        ] {
            env.set(name, value);
        }
        env
    }

    #[test]
    fn expansion_matches_the_dockerfile_rules() {
        for (text, expected) in [
            ("plain", "plain"),
            ("$A-${A}", "one-one"),
            ("$Ab$", "$"),
            ("'$A' \"$A\" \\$A", "$A one $A"),
            (r#""a\"b\c\\""#, r#"a"b\c\"#),
            ("${EMPTY:-x}${EMPTY-y}${NONE-z}", "xz"),
            ("${A:+set}${EMPTY:+no}${EMPTY+yes}", "setyes"),
            ("${NONE:-${A:-no}/$A}", "one/one"),
            ("${FILE#*/}", "app.tar.gz"),
            ("${FILE%.*}", "dir/app.tar"),
            ("${FILE%%.*}", "dir/app"),
            ("${FILE##*.}", "gz"),
            ("${V#v}", "1.2.3"),
            ("${V/./-}", "v1-2.3"),
            ("${V//./-}", "v1-2-3"),
            ("${V//./}", "v123"),
            ("a\\ b", "a b"),
        ] {
            assert_eq!(word(text, &env(), '\\').unwrap(), expected, "{text}");
        }
        for text in ["${A", "${}", "'a", "\"a", "${NONE:?missing}", "${A:x}"] {
            assert!(word(text, &env(), '\\').is_err(), "{text}");
        }
        assert_eq!(word("C:\\$A`$A", &env(), '`').unwrap(), "C:\\one$A");
        assert_eq!(
            document("'$A' \\$A \"${V%.*}\"\n", &env(), '\\').unwrap(),
            "'one' $A \"v1.2\"\n"
        );
    }

    #[test]
    fn hostile_patterns_finish_quickly() {
        let mut env = Env::default();
        env.set("X", &"a".repeat(2000));
        let pattern = format!("${{X##{}b}}", "*a".repeat(200));
        assert_eq!(word(&pattern, &env, '\\').unwrap().len(), 2000);
        let nested = format!("{}x{}", "${N:-".repeat(100), "}".repeat(100));
        assert!(word(&nested, &env, '\\').is_err());
    }
}
