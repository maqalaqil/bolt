//! The settings of one stage while its instructions run: environment, build
//! arguments, image config and history. Nothing here touches a filesystem.
use super::{
    dockerfile::{Health, Instruction, Kind, Words},
    expand::{self, Env},
    ignore::clean,
    mount::Mount,
    plan::Unsupported,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};

const PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const MAX_PORTS: u32 = 65535;

/// These reach RUN without an ARG and never count as a change.
const PROXIES: [&str; 10] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "FTP_PROXY",
    "ftp_proxy",
    "NO_PROXY",
    "no_proxy",
    "ALL_PROXY",
    "all_proxy",
];

/// What an instruction needs from the filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Only settings changed.
    None,
    Run(Run),
    /// Create this directory if it is missing.
    Workdir(String),
    Copy(Copy),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub args: Vec<String>,
    pub env: Env,
    pub user: String,
    pub cwd: String,
    /// Proxy settings are visible to the command but not to the cache.
    pub hidden: Vec<(String, String)>,
    pub mounts: Vec<Mount>,
    /// `--network=none`.
    pub offline: bool,
    /// Path and text of a script that names its own interpreter.
    pub script: Option<(String, String)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Copy {
    pub add: bool,
    pub from: Option<String>,
    pub sources: Vec<String>,
    /// Absolute, with a trailing slash if the Dockerfile asks for a directory.
    pub target: String,
    pub chown: Option<String>,
    pub chmod: Option<String>,
    /// Build the layer without looking at the stage's own files.
    pub link: bool,
    /// Name and content of inline files.
    pub inline: Vec<(String, String)>,
    /// Keep the directories that lead to each source.
    pub parents: bool,
    /// Patterns for what is left out.
    pub exclude: Vec<String>,
    /// What the only source, an address, must have: a SHA-256 digest, or the
    /// commit of a Git repository.
    pub checksum: Option<String>,
    /// Copy the `.git` directory of a repository too.
    pub keep_git: bool,
    /// Whether ADD unpacks archives. By default only those of the context.
    pub unpack: Option<bool>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct State {
    pub config: Map<String, Value>,
    pub author: Option<String>,
    env: Env,
    args: Vec<String>,
    values: Env,
    command_set: bool,
    escape: char,
}

pub struct Step {
    pub action: Action,
    /// The `created_by` text of the image history. Empty for no entry.
    pub history: String,
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect()
}

impl State {
    /// Start from the config object of a base image, or from nothing.
    pub fn new(config: Option<&Value>, escape: char) -> Self {
        let mut config = config
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_else(|| {
                let mut fresh = Map::new();
                fresh.insert("WorkingDir".into(), json!("/"));
                fresh
            });
        let mut env = Env::default();
        for pair in strings(config.get("Env").unwrap_or(&Value::Null)) {
            if let Some((name, value)) = pair.split_once('=') {
                env.set(name, value);
            }
        }
        if env.get("PATH").is_none() {
            env.set("PATH", PATH);
        }
        // The triggers of a base image run once, in this stage.
        config.remove("OnBuild");
        let mut state = Self {
            config,
            author: None,
            values: env.clone(),
            env,
            args: Vec::new(),
            command_set: false,
            escape,
        };
        state.save_env();
        state
    }

    /// A stage that starts from another stage keeps its settings but not its
    /// build arguments.
    pub fn inherit(&self) -> Self {
        let mut next = self.clone();
        next.config.remove("OnBuild");
        next.args.clear();
        next.values = next.env.clone();
        next.command_set = false;
        next
    }

    fn text(&self, key: &str) -> &str {
        self.config
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    pub fn cwd(&self) -> &str {
        match self.text("WorkingDir") {
            "" => "/",
            path => path,
        }
    }

    pub fn user(&self) -> &str {
        self.text("User")
    }

    fn save_env(&mut self) {
        let list: Vec<String> = self.env.0.iter().map(|(k, v)| format!("{k}={v}")).collect();
        self.config.insert("Env".into(), json!(list));
    }

    fn shell(&self) -> Vec<String> {
        let shell = strings(self.config.get("Shell").unwrap_or(&Value::Null));
        if shell.is_empty() {
            vec!["/bin/sh".into(), "-c".into()]
        } else {
            shell
        }
    }

    fn command(&self, words: &Words) -> Vec<String> {
        match words {
            Words::Exec(args) => args.clone(),
            Words::Shell(text) => {
                let mut args = self.shell();
                args.push(text.clone());
                args
            }
        }
    }

    /// Inspect an ARG after applying its declaration. Never list implicit
    /// proxy settings or unrelated environment variables in an outline.
    pub(super) fn argument(&self, name: &str) -> Option<&str> {
        self.args
            .iter()
            .any(|arg| arg == name)
            .then(|| self.values.get(name))
            .flatten()
    }

    fn word(&self, text: &str) -> Result<String> {
        expand::word(text, &self.values, self.escape)
    }

    fn absolute(&self, path: &str) -> String {
        if path.starts_with('/') {
            format!("/{}", clean(path))
        } else {
            format!("/{}", clean(&format!("{}/{path}", self.cwd())))
        }
    }

    /// Apply one instruction. `given` are the build arguments of the user and
    /// `globals` the values from above the first FROM.
    pub fn apply(&mut self, step: &Instruction, given: &Env, globals: &Env) -> Result<Step> {
        self.dispatch(step, given, globals)
            .map_err(|error| match error.downcast::<Unsupported>() {
                Ok(reason) => Unsupported(format!("line {}: {reason}", step.line)).into(),
                Err(error) => error.context(format!("Dockerfile line {}", step.line)),
            })
    }

    fn dispatch(&mut self, step: &Instruction, given: &Env, globals: &Env) -> Result<Step> {
        let mut action = Action::None;
        if !matches!(step.kind, Kind::Run(_) | Kind::Copy { .. }) {
            step.allow(&[])?;
        }
        let history = match &step.kind {
            Kind::From { .. } => bail!("unexpected FROM"),
            Kind::Env(pairs) => {
                // Every value sees the environment from before this line.
                let pairs = self.pairs(pairs)?;
                for (name, value) in &pairs {
                    self.env.set(name, value);
                    self.values.set(name, value);
                }
                self.save_env();
                format!("ENV {}", joined(&pairs))
            }
            Kind::Label(pairs) => {
                let pairs = self.pairs(pairs)?;
                let labels = self.object("Labels");
                for (name, value) in &pairs {
                    labels.insert(name.clone(), json!(value));
                }
                format!("LABEL {}", joined(&pairs))
            }
            Kind::Arg(args) => {
                let mut shown = Vec::new();
                for (name, default) in args {
                    let value = match (given.get(name), default) {
                        (Some(value), _) => Some(value.to_owned()),
                        (None, Some(text)) => Some(self.word(text)?),
                        (None, None) => globals.get(name).map(str::to_owned),
                    };
                    if !self.args.contains(name) {
                        self.args.push(name.clone());
                    }
                    match value {
                        Some(value) => {
                            self.values.set(name, &value);
                            shown.push(format!("{name}={value}"));
                        }
                        None => shown.push(name.clone()),
                    }
                }
                format!("ARG {}", shown.join(" "))
            }
            Kind::Workdir(path) => {
                let path = self.word(path)?;
                ensure!(!path.is_empty(), "WORKDIR is empty");
                let path = self.absolute(&path);
                self.config.insert("WorkingDir".into(), json!(path));
                // The root always exists, and Docker adds no layer for it.
                if path != "/" {
                    action = Action::Workdir(path.clone());
                }
                format!("WORKDIR {path}")
            }
            Kind::User(user) => {
                let user = self.word(user)?;
                ensure!(!user.is_empty(), "USER is empty");
                self.config.insert("User".into(), json!(user));
                format!("USER {user}")
            }
            Kind::Cmd(words) => {
                let args = self.command(words);
                self.config.insert("Cmd".into(), json!(args));
                // Windows needs this flag. Docker sets it everywhere, so images match.
                self.config.insert("ArgsEscaped".into(), json!(true));
                self.command_set = true;
                format!("CMD {}", quoted(&args))
            }
            Kind::Entrypoint(words) => {
                let args = self.command(words);
                self.config.insert("Entrypoint".into(), json!(args));
                // An inherited command belongs to the inherited entrypoint.
                if !self.command_set {
                    self.config.remove("Cmd");
                }
                format!("ENTRYPOINT {}", quoted(&args))
            }
            Kind::Expose(ports) => {
                let mut list = Vec::new();
                for port in ports {
                    for word in self.word(port)?.split_whitespace() {
                        list.extend(expose(word)?);
                    }
                }
                list.sort_unstable();
                let ports = self.object("ExposedPorts");
                for port in &list {
                    ports.insert(port.clone(), json!({}));
                }
                format!("EXPOSE {}", list.join(" "))
            }
            Kind::Volume(paths) => {
                let mut list = Vec::new();
                for path in paths {
                    let path = self.word(path)?;
                    ensure!(!path.is_empty(), "VOLUME has an empty path");
                    list.push(path);
                }
                let volumes = self.object("Volumes");
                for path in &list {
                    volumes.insert(path.clone(), json!({}));
                }
                format!("VOLUME [{}]", list.join(" "))
            }
            Kind::Shell(words) => {
                self.config.insert("Shell".into(), json!(words));
                format!("SHELL [{}]", words.join(" "))
            }
            Kind::StopSignal(signal) => {
                let signal = self.word(signal)?;
                crate::api::signal_number(&signal)?;
                self.config.insert("StopSignal".into(), json!(signal));
                format!("STOPSIGNAL {signal}")
            }
            Kind::Maintainer(name) => {
                self.author = Some(name.clone());
                format!("MAINTAINER {name}")
            }
            Kind::Healthcheck(check) => self.health(check)?,
            Kind::Onbuild(trigger) => {
                let list = self
                    .config
                    .entry("OnBuild")
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                    .context("invalid OnBuild in the base image")?;
                list.push(json!(trigger));
                // Docker records it in the settings only.
                String::new()
            }
            Kind::Run(words) => {
                step.allow(&["mount", "network", "security", "device"])?;
                if step.flag("device")?.is_some() {
                    return Err(Unsupported("RUN --device".into()).into());
                }
                ensure!(
                    matches!(step.flag("security")?, None | Some("sandbox")),
                    "RUN --security=insecure is not allowed"
                );
                let run = self.run(words, step, given)?;
                let mut shown = String::from("RUN ");
                if !self.args.is_empty() {
                    let args: Vec<String> = self
                        .args
                        .iter()
                        .map(|name| format!("{name}={}", self.values.get(name).unwrap_or("")))
                        .collect();
                    shown.push_str(&format!("|{} {} ", args.len(), args.join(" ")));
                }
                shown.push_str(&run.args.join(" "));
                action = Action::Run(run);
                shown + " # buildkit"
            }
            Kind::Copy {
                add,
                sources,
                target,
            } => {
                let (copy, shown) = self.copy(step, *add, sources, target)?;
                action = Action::Copy(copy);
                shown
            }
        };
        Ok(Step { action, history })
    }

    fn run(&self, words: &Words, step: &Instruction, given: &Env) -> Result<Run> {
        let mut own = None;
        let args = match (words, step.heredocs.as_slice()) {
            (_, []) => self.command(words),
            (Words::Shell(text), [first, ..]) => {
                let only = text.trim_start().starts_with("<<")
                    && text.split_whitespace().count() == 1
                    && step.heredocs.len() == 1;
                let script = if only {
                    let script = first.text();
                    if script.starts_with("#!") {
                        // The kernel starts the interpreter that it names.
                        let path = format!("/dev/pipes/{}", first.name);
                        own = Some((path.clone(), script));
                        path
                    } else {
                        script
                    }
                } else {
                    // The shell reads the complete heredoc itself.
                    let mut full = text.clone();
                    for heredoc in &step.heredocs {
                        full.push_str(&format!("\n{}{}", heredoc.content, heredoc.name));
                    }
                    full
                };
                self.command(&Words::Shell(script))
            }
            (Words::Exec(_), _) => bail!("a heredoc needs the shell form of RUN"),
        };
        ensure!(
            args.first().is_some_and(|program| !program.is_empty()),
            "RUN has no program"
        );
        let hidden = given
            .0
            .iter()
            .filter(|(name, _)| PROXIES.contains(&name.as_str()) && !self.args.contains(name))
            .cloned()
            .collect();
        let offline = match step.flag("network")? {
            None | Some("default") => false,
            Some("none") => true,
            Some("host") => bail!("RUN --network=host is not allowed"),
            Some(other) => bail!("invalid --network value {other:?}"),
        };
        let texts = step
            .flags
            .iter()
            .filter(|(flag, _)| flag == "mount")
            .map(|(_, value)| value.as_deref().unwrap_or_default());
        let mounts = Mount::list(texts, &|text| self.word(text), &|path| self.absolute(path))?;
        Ok(Run {
            args,
            env: self.values.clone(),
            user: self.user().to_owned(),
            cwd: self.cwd().to_owned(),
            hidden,
            mounts,
            offline,
            script: own,
        })
    }

    fn copy(
        &self,
        step: &Instruction,
        add: bool,
        sources: &[String],
        target: &str,
    ) -> Result<(Copy, String)> {
        let keyword = if add { "ADD" } else { "COPY" };
        step.allow(&[
            "from",
            "chown",
            "chmod",
            "link",
            "parents",
            "exclude",
            "checksum",
            "keep-git-dir",
            "unpack",
        ])?;
        let given = |flag: &str| step.flags.iter().any(|(name, _)| name == flag);
        for flag in ["checksum", "unpack", "keep-git-dir"] {
            ensure!(add || !given(flag), "COPY has no --{flag} flag");
        }
        let keep_git = step.switch("keep-git-dir")?;
        let parents = step.switch("parents")?;
        let unpack = given("unpack").then(|| step.switch("unpack")).transpose()?;
        let mut exclude = Vec::new();
        for (name, value) in &step.flags {
            if name == "exclude" {
                let value = value.as_deref().context("--exclude needs a pattern")?;
                exclude.push(self.word(value)?);
            }
        }
        let from = step.flag("from")?.map(str::to_owned);
        ensure!(!add || from.is_none(), "ADD has no --from flag");
        if let Some(from) = &from {
            ensure!(
                !from.is_empty() && !from.contains('$'),
                "--from needs a plain stage or image name"
            );
        }
        let flag = |name: &str| -> Result<Option<String>> {
            let value = step.flag(name)?.map(|text| self.word(text)).transpose()?;
            Ok(value.filter(|value| !value.is_empty()))
        };
        let chown = flag("chown")?;
        let chmod = flag("chmod")?;
        let checksum = flag("checksum")?;
        let link = step.switch("link")?;
        let mut shown = keyword.to_owned();
        if parents {
            shown.push_str(" --parents");
        }
        for (name, value) in [("chown", &chown), ("chmod", &chmod)] {
            if let Some(value) = value {
                shown.push_str(&format!(" --{name}={value}"));
            }
        }
        let mut plain = Vec::new();
        let mut inline = Vec::new();
        for source in sources {
            if let Some(doc) = step
                .heredocs
                .iter()
                .find(|doc| source.starts_with("<<") && source.ends_with_name(&doc.name))
            {
                let text = doc.text();
                let text = if doc.expand {
                    expand::document(&text, &self.values, self.escape)?
                } else {
                    text
                };
                inline.push((doc.name.clone(), text));
                shown.push_str(&format!(" <<{}", doc.name));
                continue;
            }
            let source = self.word(source)?;
            ensure!(!source.is_empty(), "{keyword} has an empty source");
            shown.push_str(&format!(" {source}"));
            plain.push(source);
        }
        ensure!(
            checksum.is_none() || (plain.len() == 1 && inline.is_empty() && is_remote(&plain[0])),
            "--checksum needs exactly one source, an HTTP or Git address"
        );
        let checksum = match checksum {
            Some(text) if !is_repository(&plain[0]) => Some(sha256(&text)?),
            Some(text) => {
                ensure!(is_commit(&text), "invalid commit in --checksum");
                Some(text)
            }
            None => None,
        };
        let raw = self.word(target)?;
        ensure!(!raw.is_empty(), "{keyword} has an empty destination");
        ensure!(
            plain.len() + inline.len() == 1 || raw.ends_with('/') || raw == "." || raw == "..",
            "with several sources the destination must be a directory and end with /"
        );
        shown.push_str(&format!(" {raw} # buildkit"));
        let directory = raw.ends_with('/') || raw == "." || raw.ends_with("/.");
        let mut target = self.absolute(&raw);
        if directory && !target.ends_with('/') {
            target.push('/');
        }
        Ok((
            Copy {
                add,
                from,
                sources: plain,
                target,
                chown,
                chmod,
                link,
                inline,
                parents,
                exclude,
                checksum,
                keep_git,
                unpack,
            },
            shown,
        ))
    }

    fn pairs(&self, pairs: &[(String, String)]) -> Result<Vec<(String, String)>> {
        pairs
            .iter()
            .map(|(name, value)| Ok((self.word(name)?, self.word(value)?)))
            .collect()
    }

    fn object(&mut self, key: &str) -> &mut Map<String, Value> {
        let slot = self.config.entry(key).or_insert_with(|| json!({}));
        if !slot.is_object() {
            *slot = json!({});
        }
        slot.as_object_mut().expect("just made an object")
    }

    fn health(&mut self, check: &Health) -> Result<String> {
        let mut test = Map::new();
        let mut shown = [0i64; 5];
        let words = match check {
            Health::None => vec!["NONE".to_owned()],
            Health::Check { command, options } => {
                let keys = [
                    ("interval", "Interval"),
                    ("timeout", "Timeout"),
                    ("start-period", "StartPeriod"),
                    ("start-interval", "StartInterval"),
                    ("retries", "Retries"),
                ];
                for (name, value) in options {
                    let at = keys
                        .iter()
                        .position(|(key, _)| key == name)
                        .context("unknown health option")?;
                    let number = if name == "retries" {
                        value
                            .parse()
                            .ok()
                            .filter(|n: &i64| (0..=i64::from(i32::MAX)).contains(n))
                    } else {
                        duration(value).filter(|n| *n == 0 || *n >= 1_000_000)
                    };
                    let number =
                        number.with_context(|| format!("invalid --{name} value {value:?}"))?;
                    if number > 0 {
                        test.insert(keys[at].1.into(), json!(number));
                    }
                    shown[at] = number;
                }
                match command {
                    Words::Shell(text) => vec!["CMD-SHELL".to_owned(), text.clone()],
                    Words::Exec(args) => [&["CMD".to_owned()], args.as_slice()].concat(),
                }
            }
        };
        let text = format!(
            "HEALTHCHECK {{Test:[{}] Interval:{} Timeout:{} StartPeriod:{} StartInterval:{} Retries:{}}}",
            words.join(" "),
            show_duration(shown[0]),
            show_duration(shown[1]),
            show_duration(shown[2]),
            show_duration(shown[3]),
            shown[4]
        );
        test.insert("Test".into(), json!(words));
        self.config
            .insert("Healthcheck".into(), Value::Object(test));
        Ok(text)
    }
}

trait EndsWithName {
    fn ends_with_name(&self, name: &str) -> bool;
}

impl EndsWithName for String {
    fn ends_with_name(&self, name: &str) -> bool {
        let bare = self.trim_start_matches("<<").trim_start_matches('-');
        bare.trim_matches(['\'', '"']) == name
    }
}

/// An address that ADD downloads.
pub fn is_remote(source: &str) -> bool {
    is_web(source) || is_repository(source)
}

fn is_web(source: &str) -> bool {
    source.starts_with("http://") || source.starts_with("https://")
}

/// Addresses that Docker gives to Git.
pub fn is_repository(source: &str) -> bool {
    if is_web(source) {
        let path = source.split(['#', '?']).next().unwrap_or(source);
        return path.ends_with(".git");
    }
    ["git://", "ssh://", "git@"]
        .iter()
        .any(|prefix| source.starts_with(prefix))
}

/// A whole commit ID, or the start of one.
pub fn is_commit(text: &str) -> bool {
    (7..=64).contains(&text.len()) && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn sha256(text: &str) -> Result<String> {
    let digest = match text.split_once(':') {
        Some(("sha256", digest)) => digest,
        Some((kind, _)) if !kind.is_empty() => {
            return Err(Unsupported(format!("a {kind} checksum")).into())
        }
        _ => bail!("expected --checksum=sha256:DIGEST"),
    };
    ensure!(
        digest.len() == 64
            && digest
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
        "invalid digest in --checksum"
    );
    Ok(digest.to_owned())
}

fn joined(pairs: &[(String, String)]) -> String {
    let pairs: Vec<String> = pairs.iter().map(|(k, v)| format!("{k}={v}")).collect();
    pairs.join(" ")
}

fn quoted(args: &[String]) -> String {
    let args: Vec<String> = args.iter().map(|arg| format!("{arg:?}")).collect();
    format!("[{}]", args.join(" "))
}

fn expose(text: &str) -> Result<Vec<String>> {
    let (ports, protocol) = text.split_once('/').unwrap_or((text, "tcp"));
    let protocol = protocol.to_ascii_lowercase();
    ensure!(
        matches!(protocol.as_str(), "tcp" | "udp" | "sctp"),
        "invalid protocol in EXPOSE {text}"
    );
    let number = |text: &str| -> Result<u32> {
        text.parse()
            .ok()
            .filter(|port| (1..=MAX_PORTS).contains(port))
            .with_context(|| format!("invalid port in EXPOSE {text}"))
    };
    let (first, last) = match ports.split_once('-') {
        Some((first, last)) => (number(first)?, number(last)?),
        None => (number(ports)?, number(ports)?),
    };
    ensure!(first <= last, "invalid port range in EXPOSE {text}");
    Ok((first..=last)
        .map(|port| format!("{port}/{protocol}"))
        .collect())
}

/// Nanoseconds from Go's duration syntax, such as `1m30s` or `1.5h`.
fn duration(text: &str) -> Option<i64> {
    if text == "0" {
        return Some(0);
    }
    let mut total = 0f64;
    let mut rest = text;
    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        let end = rest.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        let value: f64 = rest[..end].parse().ok()?;
        rest = &rest[end..];
        let end = rest
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .unwrap_or(rest.len());
        total += value
            * match &rest[..end] {
                "ns" => 1.0,
                "us" | "µs" => 1e3,
                "ms" => 1e6,
                "s" => 1e9,
                "m" => 60e9,
                "h" => 3600e9,
                _ => return None,
            };
        rest = &rest[end..];
    }
    (total < i64::MAX as f64).then_some(total.round() as i64)
}

fn show_duration(nanoseconds: i64) -> String {
    if nanoseconds == 0 {
        return "0s".into();
    }
    if nanoseconds < 1_000_000_000 {
        return format!("{}ms", nanoseconds as f64 / 1e6);
    }
    let seconds = nanoseconds / 1_000_000_000;
    let part = (nanoseconds % 1_000_000_000) as f64 / 1e9;
    let (hours, minutes) = (seconds / 3600, seconds / 60 % 60);
    let mut text = String::new();
    if hours > 0 {
        text.push_str(&format!("{hours}h"));
    }
    if hours > 0 || minutes > 0 {
        text.push_str(&format!("{minutes}m"));
    }
    text + &format!("{}s", (seconds % 60) as f64 + part)
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;
