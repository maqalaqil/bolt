//! Read a Dockerfile into instructions. Lines, continuations, quotes, flags
//! and heredocs follow the rules of Docker's current Dockerfile frontend.
//! Variables stay unexpanded here, because their values depend on the stage.
use super::expand::is_name;
use anyhow::{bail, ensure, Context, Result};

/// A Dockerfile is untrusted text. These limits are far above real projects.
pub const MAX_FILE: u64 = 4 << 20;
const MAX_INSTRUCTIONS: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heredoc {
    pub name: String,
    /// False when the delimiter was quoted, so `$NAME` stays as written.
    pub expand: bool,
    pub chomp: bool,
    /// Exactly as written. A shell that reads the heredoc strips tabs itself.
    pub content: String,
}

impl Heredoc {
    /// The text a file or script gets.
    pub fn text(&self) -> String {
        if !self.chomp {
            return self.content.clone();
        }
        self.content
            .split_inclusive('\n')
            .map(|line| line.trim_start_matches('\t'))
            .collect()
    }
}

/// The words of CMD, ENTRYPOINT and RUN, in either of their two forms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Words {
    Shell(String),
    Exec(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Health {
    None,
    Check {
        command: Words,
        /// Options as written: interval, timeout, start-period and so on.
        options: Vec<(String, String)>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    From {
        image: String,
        name: Option<String>,
    },
    Run(Words),
    Copy {
        /// ADD also unpacks archives and downloads addresses.
        add: bool,
        sources: Vec<String>,
        target: String,
    },
    Env(Vec<(String, String)>),
    Label(Vec<(String, String)>),
    Arg(Vec<(String, Option<String>)>),
    Workdir(String),
    User(String),
    Cmd(Words),
    Entrypoint(Words),
    Expose(Vec<String>),
    Volume(Vec<String>),
    Shell(Vec<String>),
    StopSignal(String),
    Maintainer(String),
    Healthcheck(Health),
    Onbuild(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instruction {
    pub line: usize,
    /// The instruction on one line, for progress and messages.
    pub text: String,
    pub flags: Vec<(String, Option<String>)>,
    pub heredocs: Vec<Heredoc>,
    pub kind: Kind,
}

impl Instruction {
    /// Reject a misspelled or unsupported flag instead of ignoring it.
    pub fn allow(&self, known: &[&str]) -> Result<()> {
        for (flag, _) in &self.flags {
            ensure!(
                known.contains(&flag.as_str()),
                "line {}: unknown flag --{flag}",
                self.line
            );
        }
        Ok(())
    }

    /// The last value wins for flags that can be given once.
    pub fn flag(&self, name: &str) -> Result<Option<&str>> {
        match self.flags.iter().rev().find(|(flag, _)| flag == name) {
            Some((_, Some(value))) => Ok(Some(value)),
            Some((_, None)) => bail!("line {}: --{name} needs a value", self.line),
            None => Ok(None),
        }
    }

    pub fn switch(&self, name: &str) -> Result<bool> {
        match self.flags.iter().rev().find(|(flag, _)| flag == name) {
            Some((_, None)) => Ok(true),
            Some((_, Some(value))) => match value.as_str() {
                "true" => Ok(true),
                "false" => Ok(false),
                _ => bail!("line {}: --{name} must be true or false", self.line),
            },
            None => Ok(false),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Dockerfile {
    /// The frontend image named by `# syntax=`, if any.
    pub syntax: Option<String>,
    pub escape: char,
    pub instructions: Vec<Instruction>,
}

fn blank(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\x0b' | '\x0c')
}

/// Lines with their terminators, so heredocs keep their exact bytes.
struct Lines<'a> {
    rest: &'a str,
    number: usize,
}

impl<'a> Iterator for Lines<'a> {
    type Item = &'a str;
    fn next(&mut self) -> Option<&'a str> {
        if self.rest.is_empty() {
            return None;
        }
        let end = self.rest.find('\n').map_or(self.rest.len(), |n| n + 1);
        let (line, rest) = self.rest.split_at(end);
        self.rest = rest;
        self.number += 1;
        Some(line)
    }
}

fn chop(line: &str) -> &str {
    line.trim_end_matches(['\r', '\n'])
}

fn is_comment(line: &str) -> bool {
    line.trim_start_matches(blank).starts_with('#')
}

/// Return the line without its continuation character, and whether it ended.
fn continuation(line: &str, escape: char) -> (&str, bool) {
    let bare = line.trim_end_matches([' ', '\t']);
    match bare.strip_suffix(escape) {
        Some(start) if !start.ends_with(escape) => (start, false),
        _ => (line, true),
    }
}

impl Dockerfile {
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut file = Self {
            syntax: None,
            escape: '\\',
            instructions: Vec::new(),
        };
        file.directives(text)?;
        let mut lines = Lines {
            rest: text,
            number: 0,
        };
        while let Some(raw) = lines.next() {
            if is_comment(raw) {
                continue;
            }
            let first = chop(raw).trim_start_matches(blank);
            let start = lines.number;
            let (part, mut ended) = continuation(first, file.escape);
            if ended && part.is_empty() {
                continue;
            }
            let mut line = part.to_owned();
            while !ended {
                let Some(raw) = lines.next() else { break };
                // Comments and empty lines inside an instruction vanish.
                if is_comment(raw) || raw.trim().is_empty() {
                    continue;
                }
                let part;
                (part, ended) = continuation(chop(raw), file.escape);
                line.push_str(part);
            }
            let mut instruction = parse_instruction(&line, start, file.escape)
                .with_context(|| format!("Dockerfile line {start}"))?;
            for heredoc in &mut instruction.heredocs {
                read_heredoc(&mut lines, heredoc)
                    .with_context(|| format!("Dockerfile line {start}"))?;
            }
            file.instructions.push(instruction);
            ensure!(
                file.instructions.len() <= MAX_INSTRUCTIONS,
                "the Dockerfile has more than {MAX_INSTRUCTIONS} instructions"
            );
        }
        ensure!(!file.instructions.is_empty(), "the Dockerfile is empty");
        Ok(file)
    }

    // Directives are only valid above every other line, comments included.
    fn directives(&mut self, text: &str) -> Result<()> {
        let mut seen = Vec::new();
        for line in text.lines() {
            let Some(comment) = line.trim_start_matches(blank).strip_prefix('#') else {
                break;
            };
            let Some((key, value)) = comment.split_once('=') else {
                break;
            };
            let key = key.trim().to_ascii_lowercase();
            if !["syntax", "escape", "check"].contains(&key.as_str()) {
                break;
            }
            ensure!(!seen.contains(&key), "duplicate # {key}= directive");
            let value = value.trim();
            match key.as_str() {
                "syntax" => self.syntax = Some(value.to_owned()),
                "escape" => {
                    self.escape = match value {
                        "\\" => '\\',
                        "`" => '`',
                        _ => bail!("invalid escape character {value:?}, use \\ or `"),
                    }
                }
                _ => {}
            }
            seen.push(key);
        }
        Ok(())
    }
}

fn read_heredoc(lines: &mut Lines<'_>, heredoc: &mut Heredoc) -> Result<()> {
    for line in lines {
        let text = if heredoc.chomp {
            line.trim_start_matches('\t')
        } else {
            line
        };
        if chop(text) == heredoc.name {
            return Ok(());
        }
        heredoc.content.push_str(line);
    }
    bail!("unterminated heredoc, missing {:?}", heredoc.name)
}

pub fn parse_instruction(line: &str, number: usize, escape: char) -> Result<Instruction> {
    let line = line.trim();
    let (keyword, rest) = line.split_once(blank).unwrap_or((line, ""));
    let keyword = keyword.to_ascii_uppercase();
    let (flags, rest) = split_flags(rest.trim_start_matches(blank), escape)?;
    let rest = rest.trim();
    let heredocs = if matches!(keyword.as_str(), "RUN" | "COPY" | "ADD") {
        heredocs(rest, escape)
    } else {
        Vec::new()
    };
    let needed = |what: &str| -> Result<String> {
        ensure!(!rest.is_empty(), "{keyword} needs {what}");
        Ok(rest.to_owned())
    };
    let list = |what: &str| -> Result<Vec<String>> {
        let words = json_list(rest).unwrap_or_else(|| fields(rest));
        ensure!(!words.is_empty(), "{keyword} needs {what}");
        Ok(words)
    };
    let kind = match keyword.as_str() {
        "FROM" => {
            let words = fields(rest);
            match words.as_slice() {
                [image] => Kind::From {
                    image: image.clone(),
                    name: None,
                },
                [image, keyword, name] if keyword.eq_ignore_ascii_case("as") => {
                    let name = name.to_ascii_lowercase();
                    ensure!(
                        name.starts_with(|c: char| c.is_ascii_lowercase())
                            && name.bytes().all(|b| b.is_ascii_lowercase()
                                || b.is_ascii_digit()
                                || b"-_.".contains(&b)),
                        "invalid stage name {name:?}"
                    );
                    Kind::From {
                        image: image.clone(),
                        name: Some(name),
                    }
                }
                _ => bail!("expected FROM IMAGE [AS NAME]"),
            }
        }
        "RUN" => Kind::Run(words(&needed("a command")?)),
        "COPY" | "ADD" => {
            let mut sources = list("a source and a destination")?;
            let target = sources.pop().unwrap_or_default();
            ensure!(
                !sources.is_empty() && !target.is_empty(),
                "{keyword} needs a source and a destination"
            );
            Kind::Copy {
                add: keyword == "ADD",
                sources,
                target,
            }
        }
        "ENV" => Kind::Env(pairs(&needed("NAME=VALUE")?, escape, "ENV")?),
        "LABEL" => Kind::Label(pairs(&needed("NAME=VALUE")?, escape, "LABEL")?),
        "ARG" => {
            let mut args = Vec::new();
            for word in split_words(&needed("a name")?, escape) {
                let (name, value) = match word.split_once('=') {
                    Some((name, value)) => (name, Some(value.to_owned())),
                    None => (word.as_str(), None),
                };
                ensure!(is_name(name), "invalid ARG name {name:?}");
                args.push((name.to_owned(), value));
            }
            Kind::Arg(args)
        }
        "WORKDIR" => Kind::Workdir(needed("a path")?),
        "USER" => Kind::User(needed("a user")?),
        // An empty CMD or ENTRYPOINT clears an inherited one.
        "CMD" => Kind::Cmd(optional_words(rest)),
        "ENTRYPOINT" => Kind::Entrypoint(optional_words(rest)),
        "EXPOSE" => {
            needed("a port")?;
            Kind::Expose(fields(rest))
        }
        "VOLUME" => Kind::Volume(list("a path")?),
        "SHELL" => Kind::Shell(
            json_list(rest)
                .filter(|words| !words.is_empty())
                .context("SHELL needs a JSON array, such as [\"/bin/bash\", \"-c\"]")?,
        ),
        "STOPSIGNAL" => Kind::StopSignal(needed("a signal")?),
        "MAINTAINER" => Kind::Maintainer(needed("a name")?),
        "HEALTHCHECK" => Kind::Healthcheck(health(rest, &flags)?),
        "ONBUILD" => {
            let trigger = needed("an instruction")?;
            let inner = trigger.split(blank).next().unwrap_or_default();
            ensure!(
                !["ONBUILD", "FROM", "MAINTAINER"]
                    .iter()
                    .any(|word| inner.eq_ignore_ascii_case(word)),
                "ONBUILD cannot contain {}",
                inner.to_ascii_uppercase()
            );
            // Check the trigger now. It runs in a later build.
            parse_instruction(&trigger, number, escape)?;
            Kind::Onbuild(trigger)
        }
        _ => bail!("unknown instruction {keyword}"),
    };
    Ok(Instruction {
        line: number,
        text: line.to_owned(),
        flags: if matches!(kind, Kind::Healthcheck(_)) {
            Vec::new()
        } else {
            flags
        },
        heredocs,
        kind,
    })
}

fn fields(text: &str) -> Vec<String> {
    text.split(blank)
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

// Anything that is not a complete array of strings is a shell command, such
// as `[ -f /file ] && echo yes`.
fn json_list(text: &str) -> Option<Vec<String>> {
    text.starts_with('[')
        .then(|| serde_json::from_str(text).ok())
        .flatten()
}

fn words(text: &str) -> Words {
    json_list(text).map_or_else(|| Words::Shell(text.to_owned()), Words::Exec)
}

fn optional_words(text: &str) -> Words {
    if text.is_empty() {
        Words::Exec(Vec::new())
    } else {
        words(text)
    }
}

fn health(text: &str, flags: &[(String, Option<String>)]) -> Result<Health> {
    let (kind, command) = text.split_once(blank).unwrap_or((text, ""));
    match kind.to_ascii_uppercase().as_str() {
        "NONE" => {
            ensure!(
                command.trim().is_empty() && flags.is_empty(),
                "HEALTHCHECK NONE takes no arguments"
            );
            Ok(Health::None)
        }
        "CMD" => {
            let command = command.trim();
            ensure!(!command.is_empty(), "HEALTHCHECK CMD needs a command");
            let mut options = Vec::new();
            for (flag, value) in flags {
                ensure!(
                    [
                        "interval",
                        "timeout",
                        "start-period",
                        "start-interval",
                        "retries"
                    ]
                    .contains(&flag.as_str()),
                    "unknown flag --{flag}"
                );
                let value = value
                    .clone()
                    .with_context(|| format!("--{flag} needs a value"))?;
                options.push((flag.clone(), value));
            }
            Ok(Health::Check {
                command: words(command),
                options,
            })
        }
        _ => bail!("expected HEALTHCHECK CMD or HEALTHCHECK NONE"),
    }
}

type Flags = Vec<(String, Option<String>)>;

// Flags end at the first word without two dashes. Quotes group characters
// and an escape keeps the next one, as in the remainder of the line.
fn split_flags(text: &str, escape: char) -> Result<(Flags, &str)> {
    let mut flags = Vec::new();
    let mut rest = text;
    while rest.starts_with("--") {
        let mut word = String::new();
        let mut quote = None;
        let mut chars = rest.char_indices();
        let mut end = rest.len();
        while let Some((at, c)) = chars.next() {
            match quote {
                None if blank(c) => {
                    end = at;
                    break;
                }
                None if c == '\'' || c == '"' => quote = Some(c),
                Some(q) if c == q => quote = None,
                _ if c == escape => {
                    if let Some((_, next)) = chars.next() {
                        word.push(next);
                    }
                }
                _ => word.push(c),
            }
        }
        rest = rest[end..].trim_start_matches(blank);
        if word == "--" {
            break;
        }
        let (name, value) = match word[2..].split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (&word[2..], None),
        };
        ensure!(!name.is_empty(), "invalid flag {word:?}");
        flags.push((name.to_ascii_lowercase(), value));
        ensure!(flags.len() <= 256, "too many flags");
    }
    Ok((flags, rest))
}

/// Split at blanks outside quotes. Quotes and escapes stay in the words.
pub fn split_words(text: &str, escape: char) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if quote.is_none() && blank(c) {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            continue;
        }
        if c == escape && quote != Some('\'') {
            // A lone escape at the very end has nothing to protect.
            if let Some(next) = chars.next() {
                word.push(c);
                word.push(next);
            }
            continue;
        }
        match quote {
            None if c == '\'' || c == '"' => quote = Some(c),
            Some(q) if c == q => quote = None,
            _ => {}
        }
        word.push(c);
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

fn pairs(text: &str, escape: char, keyword: &str) -> Result<Vec<(String, String)>> {
    let words = split_words(text, escape);
    let first = words.first().context("missing name")?;
    if !first.contains('=') {
        // The old form takes the rest of the line as one value.
        let (name, value) = text
            .split_once(blank)
            .with_context(|| format!("{keyword} needs NAME=VALUE"))?;
        return Ok(vec![(
            name.to_owned(),
            value.trim_start_matches(blank).to_owned(),
        )]);
    }
    words
        .iter()
        .map(|word| {
            let (name, value) = word
                .split_once('=')
                .with_context(|| format!("expected NAME=VALUE instead of {word:?}"))?;
            ensure!(!name.is_empty(), "{keyword} names cannot be blank");
            Ok((name.to_owned(), value.to_owned()))
        })
        .collect()
}

// A heredoc starts at `<<NAME`, `<<-NAME` or `<<"NAME"`, optionally after a
// file descriptor number. `<<<` is a here-string, which the shell handles.
fn heredocs(text: &str, escape: char) -> Vec<Heredoc> {
    if !text.contains("<<") || text.starts_with('[') {
        return Vec::new();
    }
    split_words(text, escape)
        .iter()
        .filter_map(|word| {
            let word = word.trim_start_matches(|c: char| c.is_ascii_digit());
            let rest = word.strip_prefix("<<")?;
            let (chomp, rest) = match rest.strip_prefix('-') {
                Some(rest) => (true, rest),
                None => (false, rest),
            };
            if rest.is_empty() || rest.starts_with('<') {
                return None;
            }
            let name: String = rest.chars().filter(|c| !matches!(c, '\'' | '"')).collect();
            let plain = !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b));
            plain.then(|| Heredoc {
                expand: name.len() == rest.len(),
                name,
                chomp,
                content: String::new(),
            })
        })
        .collect()
}

#[cfg(test)]
#[path = "dockerfile_tests.rs"]
mod tests;
