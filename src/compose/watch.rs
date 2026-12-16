//! `compose watch`: copy changed files into containers or rebuild services.
//! The kernel only says that something changed. Comparing two listings says
//! what, so lost or merged events cannot leave a container out of date.
use super::{
    commands::{say, Target},
    engine::{encode, Engine},
    launch::Launch,
    patterns::Patterns,
    state::{self, Container},
    up,
};
use crate::cli::args::{Args, Opt};
use anyhow::{ensure, Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs::{self, File},
    io::{self, Read},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
    time::Duration,
};
use yaml_serde::Value;

/// Editors save in several steps. Wait for this long without any change.
const SETTLED: Duration = Duration::from_millis(100);
/// Files that editors create while they save.
const EDITORS: &[&str] = &[
    "**/.git",
    "**/*~",
    "**/.*.swp",
    "**/.*.swx",
    "**/.#*",
    "**/#*#",
    "**/4913",
    "**/.goutputstream-*",
    "**/*___jb_tmp___",
    "**/*___jb_old___",
];

/// One entry of `develop.watch`.
struct Rule<'a> {
    service: &'a str,
    action: &'a str,
    path: PathBuf,
    target: Option<&'a str>,
    /// Patterns relative to `path`, and those of the build context.
    ignore: Patterns,
    include: Patterns,
    build: Option<(PathBuf, Patterns)>,
    exec: Option<&'a Value>,
    initial: bool,
}

/// What identifies one version of a file.
type Stamp = (i64, i64, i64, u64, u64, u32);
type Listing = BTreeMap<PathBuf, Stamp>;

impl<'a> Rule<'a> {
    fn new(service: &'a str, rule: &'a Value, build: Option<&(PathBuf, Patterns)>) -> Result<Self> {
        let text = |key: &str| rule.get(key).and_then(Value::as_str);
        let patterns = |key: &str| {
            let list = rule.get(key).and_then(Value::as_sequence);
            Patterns::new(list.into_iter().flatten().filter_map(Value::as_str))
        };
        let action = text("action").context("missing action")?;
        let target = text("target");
        ensure!(
            !action.contains("sync") || target.is_some_and(|target| target.starts_with('/')),
            "service {service}: {action} needs an absolute target"
        );
        ensure!(
            action != "sync+exec" || rule.get("exec").is_some(),
            "service {service}: sync+exec needs exec"
        );
        let path = PathBuf::from(text("path").context("missing path")?);
        let path = path
            .canonicalize()
            .with_context(|| format!("service {service}: watching {}", path.display()))?;
        Ok(Self {
            service,
            action,
            path,
            target,
            ignore: patterns("ignore"),
            include: patterns("include"),
            build: build.cloned(),
            exec: rule.get("exec"),
            initial: rule.get("initial_sync").and_then(Value::as_bool) == Some(true),
        })
    }

    fn ignores(&self, path: &Path, every: bool) -> bool {
        let test = |patterns: &Patterns, path: &Path| {
            if every {
                patterns.final_for(path)
            } else {
                patterns.matches(path)
            }
        };
        let own = path.strip_prefix(&self.path).unwrap_or(path);
        let context = self.build.as_ref().is_some_and(|(context, patterns)| {
            path.strip_prefix(context)
                .is_ok_and(|path| test(patterns, path))
        });
        context || test(&self.ignore, own) || test(&Patterns::new(EDITORS.iter().copied()), own)
    }

    /// List the watched files. Links are not followed.
    fn list(&self, notify: &mut Notify) -> Result<Listing> {
        let mut out = Listing::new();
        let mut open = vec![self.path.clone()];
        while let Some(path) = open.pop() {
            let found = match fs::symlink_metadata(&path) {
                Ok(found) => found,
                // Files come and go while they are listed.
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e).with_context(|| format!("watching {}", path.display())),
            };
            if found.is_dir() {
                // Watch first. Later changes then cause another listing.
                notify.add(&path)?;
                match fs::read_dir(&path) {
                    Ok(entries) => {
                        for entry in entries {
                            let path = entry?.path();
                            if !self.ignores(&path, true) {
                                open.push(path);
                            }
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                    Err(e) => {
                        return Err(e).with_context(|| format!("watching {}", path.display()))
                    }
                }
                continue;
            }
            if path == self.path {
                // A replaced file keeps only its name in the directory.
                notify.add(path.parent().context("cannot watch /")?)?;
            }
            let own = path.strip_prefix(&self.path).unwrap_or(&path);
            let wanted = self.include.is_empty() || path == self.path || self.include.matches(own);
            if wanted && (path == self.path || !self.ignores(&path, false)) {
                let stamp = (
                    found.mtime(),
                    found.mtime_nsec(),
                    found.ctime_nsec(),
                    found.size(),
                    found.ino(),
                    found.mode(),
                );
                out.insert(path, stamp);
            }
        }
        Ok(out)
    }

    /// Where a host file belongs in the container.
    fn inside(&self, path: &Path) -> Option<PathBuf> {
        let target = Path::new(self.target?);
        let own = path.strip_prefix(&self.path).ok()?;
        Some(if own.as_os_str().is_empty() {
            target.into()
        } else {
            target.join(own)
        })
    }
}

/// Changes of one service since the last round.
#[derive(Default)]
struct Work<'a> {
    rebuild: bool,
    restart: bool,
    /// Container paths with their host file, or none if that is gone.
    files: BTreeMap<PathBuf, Option<PathBuf>>,
    commands: Vec<&'a Value>,
}

pub(super) fn parse(args: Vec<String>) -> Result<Args> {
    let usage = "usage: bolt compose watch [--no-up] [--quiet] [SERVICE...]";
    Args::parse(
        args,
        usage,
        &[Opt::flag("--no-up", None), Opt::flag("--quiet", None)],
    )
}

impl Launch<'_> {
    pub fn watch(&self, args: Vec<String>) -> Result<i32> {
        let args = parse(args)?;
        let names = args.names(0, usize::MAX)?;
        let rules = self.rules(&self.selection(names, true)?)?;
        ensure!(
            !rules.is_empty(),
            "none of the selected services has a develop.watch section"
        );
        let mut notify = Notify::new()?;
        // Changes during the first start must not get lost.
        let mut listings = Vec::new();
        for rule in &rules {
            listings.push(rule.list(&mut notify)?);
        }
        if !args.has("--no-up") {
            let mut up = vec!["--detach".to_owned(), "--build".into()];
            up.extend(names.iter().cloned());
            self.up(up, false)?;
        }
        let mut initial: BTreeMap<&str, Work> = BTreeMap::new();
        for (rule, listing) in rules.iter().zip(&listings).filter(|(rule, _)| rule.initial) {
            let work = initial.entry(rule.service).or_default();
            for path in listing.keys() {
                work.files
                    .extend(rule.inside(path).map(|inside| (inside, Some(path.clone()))));
            }
        }
        self.apply(initial);
        eprintln!("Watch enabled");
        loop {
            notify.wait()?;
            let mut work: BTreeMap<&str, Work> = BTreeMap::new();
            for (rule, old) in rules.iter().zip(&mut listings) {
                let new = rule.list(&mut notify)?;
                let changed = new
                    .iter()
                    .filter(|(path, stamp)| old.get(*path) != Some(*stamp));
                let gone = old.keys().filter(|path| !new.contains_key(*path));
                let changes: Vec<(&PathBuf, bool)> = changed
                    .map(|(path, _)| (path, true))
                    .chain(gone.map(|path| (path, false)))
                    .collect();
                if !changes.is_empty() {
                    let work = work.entry(rule.service).or_default();
                    match rule.action {
                        "rebuild" => work.rebuild = true,
                        action => {
                            work.restart |= action.contains("restart");
                            for (path, exists) in changes {
                                work.files.extend(
                                    rule.inside(path)
                                        .filter(|_| action != "restart")
                                        .map(|inside| (inside, exists.then(|| path.clone()))),
                                );
                            }
                            work.commands
                                .extend(rule.exec.filter(|_| action == "sync+exec"));
                        }
                    }
                }
                *old = new;
            }
            self.apply(work);
        }
    }

    fn rules<'b>(&'b self, services: &BTreeSet<&'b str>) -> Result<Vec<Rule<'b>>> {
        let all = self.loaded.root.get("services");
        let mut rules = Vec::new();
        for service in services {
            let definition = all.and_then(|all| all.get(*service));
            let Some(definition) = definition else {
                continue;
            };
            let context = definition
                .get("build")
                .and_then(|build| build.get("context")?.as_str())
                .map(|context| -> Result<_> {
                    let context = Path::new(context).canonicalize().context("build context")?;
                    let patterns = Patterns::read(&context.join(".dockerignore"))?;
                    Ok((context, patterns))
                })
                .transpose()?;
            let found = definition.get("develop").and_then(|v| v.get("watch"));
            for rule in found.and_then(Value::as_sequence).into_iter().flatten() {
                let rule = Rule::new(service, rule, context.as_ref())?;
                ensure!(
                    rule.action != "rebuild" || context.is_some(),
                    "service {service}: rebuild needs a build section"
                );
                rules.push(rule);
            }
        }
        Ok(rules)
    }

    /// A failed build or copy must not end the command. The next change gets
    /// another chance.
    fn apply(&self, work: BTreeMap<&str, Work>) {
        for (service, work) in work {
            if let Err(e) = self.refresh(service, &work) {
                eprintln!("bolt: {service}: {e:#}");
            }
        }
    }

    fn refresh(&self, service: &str, work: &Work) -> Result<()> {
        if work.rebuild {
            eprintln!("Rebuilding service {service} after changes were detected");
            let up = ["--detach", "--build", "--no-deps", service];
            self.up(up.iter().map(|arg| (*arg).to_owned()).collect(), false)?;
            return Ok(());
        }
        let target: &Target = self.target;
        let mut engine = Engine::new(self.base);
        let mut containers = target.containers(&mut engine, &[service.to_owned()])?;
        containers.retain(Container::running);
        if !work.files.is_empty() {
            let (archive, gone) = pack(&work.files)?;
            for container in &containers {
                if let Some(archive) = &archive {
                    let path = format!("/containers/{}/archive?path=/", encode(&container.id));
                    engine.put(&path, archive)?;
                }
                if !gone.is_empty() {
                    let mut words = vec!["rm", "-rf", "--"];
                    words.extend(gone.iter().map(String::as_str));
                    up::run_command(&mut engine, &container.id, &words)?;
                }
            }
            eprintln!("Synced {} files to {service}", work.files.len());
        }
        for container in &containers {
            for command in &work.commands {
                up::run_hook(&mut engine, &container.id, command)?;
            }
            if work.restart {
                state::stop(&mut engine, &container.id, None)?;
                engine.call("POST", &container.path("start"), None)?;
                say(container, "Restarted");
            }
        }
        Ok(())
    }
}

/// Put all files that still exist into one archive, owned by root as in
/// Docker. Return the container paths to delete as well.
fn pack(files: &BTreeMap<PathBuf, Option<PathBuf>>) -> Result<(Option<Vec<u8>>, Vec<String>)> {
    let mut archive = tar::Builder::new(Vec::new());
    // Docker cannot unpack the entries that tar uses for files with holes.
    archive.sparse(false);
    let (mut any, mut gone) = (false, Vec::new());
    for (inside, source) in files {
        let name = inside.strip_prefix("/").unwrap_or(inside);
        let found = match source {
            Some(source) => match fs::symlink_metadata(source) {
                Ok(found) => Some((source, found)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(e).with_context(|| format!("reading {}", source.display())),
            },
            None => None,
        };
        let Some((source, found)) = found else {
            gone.push(
                inside
                    .to_str()
                    .context("file names must be UTF-8")?
                    .to_owned(),
            );
            continue;
        };
        let mut header = tar::Header::new_gnu();
        header.set_metadata(&found);
        header.set_uid(0);
        header.set_gid(0);
        if found.is_symlink() {
            header.set_size(0);
            archive.append_link(&mut header, name, fs::read_link(source)?)?;
        } else if found.is_file() {
            let file = File::options()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(source);
            let mut content = Vec::new();
            match file {
                // The size may have changed since the listing.
                Ok(mut file) => file.read_to_end(&mut content)?,
                Err(e) => return Err(e).with_context(|| format!("reading {}", source.display())),
            };
            header.set_size(content.len() as u64);
            archive.append_data(&mut header, name, &content[..])?;
        } else {
            continue;
        }
        any = true;
    }
    let archive = archive.into_inner()?;
    Ok((any.then_some(archive), gone))
}

struct Notify {
    file: File,
    known: BTreeSet<PathBuf>,
}

impl Notify {
    fn new() -> Result<Self> {
        // SAFETY: the call returns a new descriptor or an error.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::last_os_error()).context("watching files");
        }
        // SAFETY: nothing else owns the descriptor.
        let file = unsafe { File::from_raw_fd(fd) };
        Ok(Self {
            file,
            known: BTreeSet::new(),
        })
    }

    /// Watch a directory. Doing it again after it was replaced is harmless.
    fn add(&mut self, dir: &Path) -> Result<()> {
        let path = CString::new(dir.as_os_str().as_bytes())?;
        let events = libc::IN_CLOSE_WRITE
            | libc::IN_CREATE
            | libc::IN_DELETE
            | libc::IN_MOVED_FROM
            | libc::IN_MOVED_TO
            | libc::IN_ATTRIB
            | libc::IN_MODIFY
            | libc::IN_ONLYDIR;
        // SAFETY: the path is a valid C string for the whole call.
        if unsafe { libc::inotify_add_watch(self.file.as_raw_fd(), path.as_ptr(), events) } >= 0 {
            self.known.insert(dir.into());
            return Ok(());
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            // The directory is gone again.
            Some(libc::ENOENT | libc::ENOTDIR) => Ok(()),
            Some(libc::ENOSPC) => Err(error).with_context(|| {
                format!(
                    "more than {} folders to watch. Raise fs.inotify.max_user_watches or ignore some of them",
                    self.known.len()
                )
            }),
            _ => Err(error).with_context(|| format!("watching {}", dir.display())),
        }
    }

    /// Sleep until something changed and the changes have settled.
    fn wait(&mut self) -> Result<()> {
        self.poll(-1)?;
        let mut buffer = [0; 16 * 1024];
        loop {
            while matches!(self.file.read(&mut buffer), Ok(read) if read > 0) {}
            if !self.poll(SETTLED.as_millis() as libc::c_int)? {
                return Ok(());
            }
        }
    }

    fn poll(&self, milliseconds: libc::c_int) -> Result<bool> {
        let mut fd = libc::pollfd {
            fd: self.file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            // SAFETY: one valid entry.
            match unsafe { libc::poll(&mut fd, 1, milliseconds) } {
                0 => return Ok(false),
                found if found > 0 => return Ok(true),
                _ => {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        return Err(error).context("watching files");
                    }
                }
            }
        }
    }
}
