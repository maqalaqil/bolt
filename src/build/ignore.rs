//! .dockerignore rules. Later rules win, `!` includes again, and a rule that
//! matches a directory also covers everything below it.
use anyhow::{ensure, Result};
use std::ffi::OsStr;

pub const MAX_FILE: u64 = 1 << 20;
const MAX_RULES: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    /// `**`: any characters, slashes included.
    Deep,
    /// `**/`: nothing, or whole leading directories.
    Directories,
    /// `*`: any characters in one name.
    Star,
    /// `?`: one character in a name.
    Any,
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
    Literal(char),
}

/// A pattern over a slash-separated path. Matching follows every state at
/// once, so no pattern can make it slow.
#[derive(Debug, Clone)]
pub struct Glob(Vec<Part>);

impl Glob {
    /// With `deep`, `**` crosses directories, as .dockerignore defines it.
    /// COPY sources treat it like `*`.
    pub fn new(text: &str, deep: bool) -> Result<Self> {
        let chars: Vec<char> = text.chars().collect();
        ensure!(chars.len() <= 4096, "pattern is too long");
        let mut parts = Vec::new();
        let mut at = 0;
        while let Some(&c) = chars.get(at) {
            at += 1;
            let part = match c {
                '*' if deep && chars.get(at) == Some(&'*') => {
                    at += 1;
                    if chars.get(at) == Some(&'/') {
                        at += 1;
                        Part::Directories
                    } else {
                        Part::Deep
                    }
                }
                '*' => Part::Star,
                '?' => Part::Any,
                '[' => class(&chars, &mut at, text)?,
                '\\' => {
                    let next = chars.get(at).copied();
                    ensure!(next.is_some(), "invalid pattern {text:?}");
                    at += 1;
                    Part::Literal(next.unwrap_or('\\'))
                }
                c => Part::Literal(c),
            };
            parts.push(part);
        }
        Ok(Self(parts))
    }

    pub fn matches(&self, path: &str) -> bool {
        let parts = &self.0;
        // `Directories` may only be left at its start or after a slash.
        let settle = |states: &mut [bool], boundary: &[bool]| {
            for at in 0..parts.len() {
                let skip = match parts[at] {
                    Part::Deep | Part::Star => true,
                    Part::Directories => boundary[at],
                    _ => false,
                };
                if states[at] && skip {
                    states[at + 1] = true;
                }
            }
        };
        let mut states = vec![false; parts.len() + 1];
        let mut entered = vec![true; parts.len() + 1];
        states[0] = true;
        settle(&mut states, &entered);
        for c in path.chars() {
            let mut next = vec![false; parts.len() + 1];
            let mut loops = vec![false; parts.len() + 1];
            for (at, part) in parts.iter().enumerate() {
                if !states[at] {
                    continue;
                }
                match part {
                    Part::Deep => next[at] = true,
                    Part::Directories => {
                        next[at] = true;
                        loops[at] = true;
                    }
                    Part::Star if c != '/' => next[at] = true,
                    Part::Any if c != '/' => next[at + 1] = true,
                    Part::Class { negated, ranges } if c != '/' => {
                        let found = ranges.iter().any(|(a, b)| (*a..=*b).contains(&c));
                        next[at + 1] |= found != *negated;
                    }
                    Part::Literal(l) if *l == c => next[at + 1] = true,
                    _ => {}
                }
            }
            for at in 0..parts.len() {
                // A state that was just reached starts its own directory.
                let reached = at > 0 && next[at] && !loops[at];
                entered[at] = reached || c == '/';
            }
            // Reaching and looping at once must still allow the empty match.
            settle_reached(parts, &states, &mut entered, c);
            settle(&mut next, &entered);
            states = next;
            if !states.contains(&true) {
                return false;
            }
        }
        states[parts.len()]
    }
}

// A `Directories` part entered by its predecessor on this character can match
// nothing, even while an earlier entry is still consuming a directory name.
fn settle_reached(parts: &[Part], states: &[bool], entered: &mut [bool], c: char) {
    for at in 1..parts.len() {
        if parts[at] != Part::Directories || !states[at - 1] {
            continue;
        }
        entered[at] |= match &parts[at - 1] {
            Part::Literal(l) => *l == c,
            Part::Deep => true,
            Part::Star | Part::Any => c != '/',
            Part::Class { negated, ranges } => {
                c != '/' && ranges.iter().any(|(a, b)| (*a..=*b).contains(&c)) != *negated
            }
            Part::Directories => c == '/',
        };
    }
}

fn class(chars: &[char], at: &mut usize, text: &str) -> Result<Part> {
    let take = |at: &mut usize| -> Result<char> {
        let mut c = chars.get(*at).copied();
        *at += 1;
        if c == Some('\\') {
            c = chars.get(*at).copied();
            *at += 1;
        }
        c.ok_or_else(|| anyhow::anyhow!("invalid pattern {text:?}"))
    };
    let negated = chars.get(*at) == Some(&'^');
    if negated {
        *at += 1;
    }
    let mut ranges = Vec::new();
    while ranges.is_empty() || chars.get(*at) != Some(&']') {
        let start = take(at)?;
        let mut end = start;
        if chars.get(*at) == Some(&'-') && chars.get(*at + 1) != Some(&']') {
            *at += 1;
            end = take(at)?;
        }
        ranges.push((start, end));
    }
    *at += 1;
    Ok(Part::Class { negated, ranges })
}

#[derive(Debug, Clone)]
struct Rule {
    include: bool,
    glob: Glob,
    /// Leading directories without special characters.
    prefix: Vec<String>,
    exact: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Ignore(Vec<Rule>);

/// Which rules matched a directory. Its entries start from this.
#[derive(Debug, Clone, Default)]
pub struct Parent(Vec<bool>);

impl Ignore {
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        Self::rules(text.lines().filter(|line| !line.starts_with('#')))
    }

    /// The patterns of `--exclude`. A leading slash is not special there, so
    /// such a pattern never matches anything.
    pub fn patterns(patterns: &[String]) -> Result<Self> {
        let text = |pattern: &&str| !pattern.trim_start_matches('!').trim().starts_with('/');
        Self::rules(patterns.iter().map(|p| p.trim()).filter(text))
    }

    fn rules<'a>(lines: impl Iterator<Item = &'a str>) -> Result<Self> {
        let mut rules = Vec::new();
        for line in lines {
            let line = line.trim();
            let (include, pattern) = match line.strip_prefix('!') {
                Some(rest) => (true, rest.trim()),
                None => (false, line),
            };
            if line.is_empty() {
                continue;
            }
            ensure!(!pattern.is_empty(), "illegal exclusion pattern \"!\"");
            let pattern = clean(pattern);
            // `.` would exclude the context itself, which Docker ignores.
            if pattern.is_empty() {
                continue;
            }
            let special = |part: &&str| part.contains(['*', '?', '[', '\\']);
            let names: Vec<&str> = pattern.split('/').collect();
            let count = names.iter().position(special).unwrap_or(names.len());
            rules.push(Rule {
                include,
                exact: count == names.len(),
                prefix: names[..count].iter().map(|s| s.to_string()).collect(),
                glob: Glob::new(&pattern, true)?,
            });
            ensure!(rules.len() <= MAX_RULES, "too many rules to ignore files");
        }
        Ok(Self(rules))
    }

    /// Return whether `path` is excluded, and the state for its entries.
    pub fn check(&self, path: impl AsRef<OsStr>, parent: &Parent) -> (bool, Parent) {
        if self.0.is_empty() {
            return (false, Parent::default());
        }
        let path = &*path.as_ref().to_string_lossy();
        let mut excluded = false;
        let mut matched = Vec::with_capacity(self.0.len());
        for (at, rule) in self.0.iter().enumerate() {
            let hit = parent.0.get(at).copied().unwrap_or(false)
                || if rule.exact {
                    path.split('/').eq(rule.prefix.iter().map(String::as_str))
                } else {
                    rule.glob.matches(path)
                };
            if hit {
                excluded = !rule.include;
            }
            matched.push(hit);
        }
        (excluded, Parent(matched))
    }

    /// The same for a path whose directories were not checked yet.
    pub fn check_all(&self, path: &str) -> (bool, Parent) {
        let mut result = (false, Parent::default());
        if self.0.is_empty() || path.is_empty() {
            return result;
        }
        for (end, _) in path.match_indices('/').chain([(path.len(), "")]) {
            result = self.check(&path[..end], &result.1);
        }
        result
    }

    /// Whether an excluded directory can still contain included entries.
    pub fn may_include_below(&self, directory: &str) -> bool {
        let names: Vec<&str> = directory.split('/').collect();
        self.0.iter().filter(|rule| rule.include).any(|rule| {
            rule.prefix.iter().zip(&names).all(|(a, b)| a == b)
                && (!rule.exact || rule.prefix.len() > names.len())
        })
    }
}

/// Resolve `.`, `..` and repeated slashes without looking at any file. The
/// result is relative and cannot leave the root.
pub fn clean(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn excluded(rules: &str, path: &str) -> bool {
        let ignore = Ignore::parse(rules).unwrap();
        let mut parent = Parent::default();
        let mut result = false;
        let mut at = String::new();
        for name in path.split('/') {
            if !at.is_empty() {
                at.push('/');
            }
            at.push_str(name);
            (result, parent) = ignore.check(&at, &parent);
        }
        result
    }

    #[test]
    fn rules_match_like_docker() {
        for (rules, path, expected) in [
            ("node_modules", "node_modules/a/b", true),
            ("node_modules", "x/node_modules", false),
            ("**/node_modules", "node_modules", true),
            ("**/node_modules", "a/b/node_modules/c", true),
            ("**/node_modules", "a/xnode_modules", false),
            ("/a/./b/", "a/b", true),
            ("*.log", "x.log", true),
            ("*.log", "d/x.log", false),
            ("**/*.log", "d/e/x.log", true),
            ("**/*.log", "x.log", true),
            ("a/**", "a/b/c", true),
            ("a/**", "a", false),
            ("a/**/z", "a/z", true),
            ("a/**/z", "a/b/c/z", true),
            ("a/**/z", "a/bz", false),
            ("a?c", "abc", true),
            ("a?c", "a/c", false),
            ("[a-c]x", "bx", true),
            ("[^a-c]x", "bx", false),
            ("*\n!keep", "keep/x", false),
            ("*\n!keep", "other", true),
            ("*\n!a/b", "a/b/c", false),
            ("*\n!a/b", "a/c", true),
            ("!x\nx", "x", true),
            ("# x\n\n x ", "x", true),
            ("\\#x", "#x", true),
            (".", "x", false),
        ] {
            assert_eq!(excluded(rules, path), expected, "{rules:?} {path}");
        }
        assert!(Ignore::parse("!").is_err());
        assert!(Ignore::parse("[a").is_err());
    }

    #[test]
    fn excluded_directories_are_skipped_when_possible() {
        let ignore = Ignore::parse("*\n!src/app\n!docs/*.md").unwrap();
        assert!(ignore.may_include_below("src"));
        assert!(ignore.may_include_below("docs"));
        assert!(ignore.may_include_below("docs/a"));
        assert!(!ignore.may_include_below("node_modules"));
        assert!(!ignore.may_include_below("src/other"));
    }

    #[test]
    fn hostile_patterns_finish_quickly() {
        let glob = Glob::new(&"**/*a".repeat(400), true).unwrap();
        assert!(!glob.matches(&"a/".repeat(1000)));
    }

    #[test]
    fn paths_stay_inside_the_root() {
        assert_eq!(clean("/a//b/../c/./"), "a/c");
        assert_eq!(clean("../../x"), "x");
        assert_eq!(clean("."), "");
    }
}
