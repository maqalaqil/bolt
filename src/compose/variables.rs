//! Variables that Bolt keeps for a project. Every command on the project sees
//! them ahead of its environment files, until someone removes them.
use super::{
    dotenv::{self, Variables},
    load::{self, Options, Source},
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::json;
use std::{
    env,
    fs::{self, DirBuilder, File},
    io::{self, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

const USAGE: &str =
    "usage: bolt compose env [ls [--json] | set NAME[=VALUE]... | rm NAME... | rm --all]";

fn directory(base: &Path) -> PathBuf {
    base.join("compose-env")
}

/// The stored variables of a project. Most stores have none, and then this
/// costs one lookup of a missing directory. `name` finds the project's name.
pub(super) fn of_project(
    base: &Path,
    name: impl FnOnce() -> Result<String>,
) -> Result<Option<Variables>> {
    if !directory(base).try_exists()? {
        return Ok(None);
    }
    // `load` reports a name that cannot be found.
    let Ok(name) = name() else {
        return Ok(None);
    };
    Ok(Some(read(base, &name)?).filter(|found| !found.is_empty()))
}

fn read(base: &Path, project: &str) -> Result<Variables> {
    let path = directory(base).join(project);
    let text = match fs::read(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Variables::new()),
        Err(e) => return Err(e).with_context(|| format!("opening {}", path.display())),
    };
    // The error must not quote a value.
    serde_json::from_slice(&text)
        .ok()
        .with_context(|| format!("{} is damaged. Remove it to start again", path.display()))
}

/// Change the variables of a project. Two commands at once take turns.
fn change(base: &Path, project: &str, edit: impl FnOnce(&mut Variables)) -> Result<()> {
    let dir = directory(base);
    DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let lock = File::open(&dir)?;
    // SAFETY: the descriptor stays open until the end of this function.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error()).context("locking the project variables");
    }
    let mut variables = read(base, project)?;
    edit(&mut variables);
    let path = dir.join(project);
    if variables.is_empty() {
        return match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        };
    }
    let text = serde_json::to_vec(&variables)?;
    ensure!(
        text.len() <= dotenv::PROJECT_BYTES,
        "the variables of a project exceed 1 MiB"
    );
    // A project name never starts with a dot.
    let draft = dir.join(".new");
    let mut file = File::options()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&draft)?;
    file.write_all(&text)?;
    file.sync_all()?;
    fs::rename(&draft, &path).context("storing the project variables")
}

/// Forget the variables of a removed project.
pub(super) fn clear(base: &Path, project: &str) -> Result<()> {
    if directory(base).join(project).try_exists()? {
        change(base, project, Variables::clear)?;
    }
    Ok(())
}

/// A name alone takes the value from the environment of this command, which
/// keeps a secret out of the process list and the shell history.
fn assignment(text: &str) -> Result<(String, String)> {
    let (name, value) = match text.split_once('=') {
        Some((name, value)) => (name, Some(value.to_owned())),
        None => (text, None),
    };
    ensure!(dotenv::valid_name(name), "invalid variable name {name:?}");
    ensure!(
        !name.starts_with("COMPOSE_"),
        "{name} selects the project or its files, so a project cannot keep it. Set it in the environment or in .env"
    );
    let value = match value {
        Some(value) => value,
        None => env::var(name)
            .ok()
            .with_context(|| format!("{name} has no value in this environment"))?,
    };
    ensure!(!value.contains('\0'), "{name}: a value cannot contain NUL");
    Ok((name.to_owned(), value))
}

/// With `-p`, the project needs no file.
fn project(base: &Path, options: &Options) -> Result<String> {
    match Source::locate(base, options) {
        Ok(source) => source.name(options),
        Err(e) => match &options.name {
            Some(name) if options.files.is_empty() => {
                load::check_name(name)?;
                Ok(name.clone())
            }
            _ => Err(e),
        },
    }
}

pub(super) fn execute(base: &Path, options: &Options, args: &[String]) -> Result<i32> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let (action, rest) = words.split_first().unwrap_or((&"ls", &[]));
    match (*action, rest) {
        ("ls", []) => {
            for name in read(base, &project(base, options)?)?.keys() {
                println!("{name}");
            }
        }
        ("ls", ["--json"]) => {
            println!("{}", json!(read(base, &project(base, options)?)?));
        }
        ("set", [_, ..]) => {
            let added = rest
                .iter()
                .map(|text| assignment(text))
                .collect::<Result<Vec<_>>>()?;
            change(base, &project(base, options)?, |all| all.extend(added))?;
        }
        ("rm", ["--all"]) => change(base, &project(base, options)?, Variables::clear)?,
        ("rm", [_, ..]) if rest.iter().all(|name| !name.starts_with('-')) => {
            let project = project(base, options)?;
            let known = read(base, &project)?;
            if let Some(name) = rest.iter().find(|name| !known.contains_key(**name)) {
                bail!("project {project} keeps no variable {name:?}");
            }
            change(base, &project, |all| {
                all.retain(|name, _| !rest.contains(&name.as_str()));
            })?;
        }
        _ => bail!(USAGE),
    }
    Ok(0)
}
