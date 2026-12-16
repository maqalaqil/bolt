//! The pattern language of `.dockerignore` files, which `develop.watch` uses.
use anyhow::{Context, Result};
use std::path::Path;

#[derive(Clone, Default)]
pub(super) struct Patterns(Vec<(Vec<String>, bool)>);

impl Patterns {
    pub fn new<'a>(patterns: impl IntoIterator<Item = &'a str>) -> Self {
        Self(patterns.into_iter().filter_map(pattern).collect())
    }

    /// Read a `.dockerignore` file if it exists.
    pub fn read(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => Ok(Self::new(
                text.lines().filter(|line| !line.starts_with('#')),
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The last pattern that matches the path or one of its parents decides.
    pub fn matches(&self, path: &Path) -> bool {
        let Some(path) = path.to_str() else {
            return false;
        };
        let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        let hit = |pattern: &[String]| (1..=parts.len()).any(|end| walk(pattern, &parts[..end]));
        let last = self.0.iter().rev().find(|(pattern, _)| hit(pattern));
        last.is_some_and(|(_, ignored)| *ignored)
    }

    /// Whether nothing below an ignored directory can be wanted again.
    pub fn final_for(&self, dir: &Path) -> bool {
        self.matches(dir) && self.0.iter().all(|(_, ignored)| *ignored)
    }
}

fn pattern(line: &str) -> Option<(Vec<String>, bool)> {
    let line = line.trim();
    let (line, ignored) = match line.strip_prefix('!') {
        Some(rest) => (rest.trim(), false),
        None => (line, true),
    };
    let mut parts = Vec::new();
    for part in line.split('/') {
        match part {
            "" | "." => (),
            ".." => {
                parts.pop();
            }
            part => parts.push(part.to_owned()),
        }
    }
    (!parts.is_empty()).then_some((parts, ignored))
}

fn walk(pattern: &[String], path: &[&str]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((first, rest)) if first == "**" => {
            (rest.is_empty() && !path.is_empty())
                || (0..=path.len()).any(|skip| !rest.is_empty() && walk(rest, &path[skip..]))
        }
        Some((first, rest)) => path.split_first().is_some_and(|(name, tail)| {
            let first: Vec<char> = first.chars().collect();
            let name: Vec<char> = name.chars().collect();
            segment(&first, &name) && walk(rest, tail)
        }),
    }
}

/// One path component with `*`, `?`, `[a-z]` and backslash escapes.
fn segment(pattern: &[char], text: &[char]) -> bool {
    match pattern {
        [] => text.is_empty(),
        ['*', rest @ ..] => (0..=text.len()).any(|skip| segment(rest, &text[skip..])),
        ['?', rest @ ..] => !text.is_empty() && segment(rest, &text[1..]),
        ['[', rest @ ..] => {
            let (Some(c), Some(end)) = (text.first(), rest.iter().position(|c| *c == ']')) else {
                return false;
            };
            let (negated, set) = match &rest[..end] {
                ['^', set @ ..] => (true, set),
                set => (false, set),
            };
            class(set, *c) != negated && segment(&rest[end + 1..], &text[1..])
        }
        ['\\', c, rest @ ..] | [c, rest @ ..] => {
            text.first() == Some(c) && segment(rest, &text[1..])
        }
    }
}

fn class(set: &[char], c: char) -> bool {
    match set {
        [] => false,
        [low, '-', high, rest @ ..] => (*low..=*high).contains(&c) || class(rest, c),
        [first, rest @ ..] => *first == c || class(rest, c),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_follow_dockerignore_rules() {
        for (patterns, path, expected) in [
            (&["node_modules"][..], "node_modules/a/b.js", true),
            (&["node_modules"], "web/node_modules", false),
            (&["**/node_modules/"], "web/node_modules/a", true),
            (&["**/node_modules"], "node_modules", true),
            (&["*.md"], "README.md", true),
            (&["*.md"], "docs/README.md", false),
            (&["/docs/**"], "docs/a/b", true),
            (&["/docs/**"], "docs", false),
            (&["docs/**/x"], "docs/x", true),
            (&["./a/../b"], "b/c", true),
            (&["*", "!src"], "src/main.rs", false),
            (&["*", "!src", "src/tmp"], "src/tmp/x", true),
            (&["a?c", "[0-9]x", "[^a]y"], "abc", true),
            (&["a?c", "[0-9]x", "[^a]y"], "7x", true),
            (&["a?c", "[0-9]x", "[^a]y"], "ay", false),
            (&["\\*"], "a", false),
            (&["\\*"], "*", true),
            (&["", " # "], "a", false),
        ] {
            let found = Patterns::new(patterns.iter().copied()).matches(Path::new(path));
            assert_eq!(found, expected, "{patterns:?} {path}");
        }
        let nested = Patterns::new(["*", "!src/keep"]);
        assert!(!nested.final_for(Path::new("src")));
        assert!(Patterns::new(["src"]).final_for(Path::new("src")));
    }
}
