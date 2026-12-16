//! The command line of the Open Container Initiative runtime specification,
//! for tools that call runc. It creates containers from a bundle: a root
//! filesystem and a config.json written by the caller.
//!
//! `create` leaves the container's first process waiting in finished
//! namespaces. `start` lets it run the program. Nothing stays resident.
mod config;
mod create;
mod init;
mod log;
mod mapping;
mod options;
mod rootfs;
mod state;
mod sys;

use anyhow::{bail, ensure, Context, Result};
use state::{Container, Status};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

/// The specification that the state and the configuration follow.
const SPEC: &str = "1.3.0";
/// Tools that expect a runtime can use a link with this name.
pub(crate) const PROGRAM: &str = "bolt-oci";

const HELP: &str = "bolt oci — run OCI bundles like runc
  bolt oci [global options] create [-b DIR] [--pid-file FILE] [--no-new-keyring] ID
  bolt oci [global options] start ID
  bolt oci [global options] state ID
  bolt oci [global options] kill [--all] ID [SIGNAL]
  bolt oci [global options] delete [--force] ID
  bolt oci [global options] run [-d] [-b DIR] [--pid-file FILE] [--no-new-keyring] [--keep] ID

Global options
  --root DIR           Directory for container state
  --log FILE           Append messages to FILE as well
  --log-format FORMAT  text (default) or json
  --version            Show the version and the supported specification

A link to bolt with the name bolt-oci accepts the same commands without oci.";

struct Args {
    rest: std::iter::Peekable<std::vec::IntoIter<OsString>>,
}

impl Args {
    /// The next option before the first operand, with its attached value.
    fn option(&mut self) -> Result<Option<(String, Option<String>)>> {
        let is_option = |arg: &OsString| arg.as_encoded_bytes().starts_with(b"-") && arg != "-";
        let Some(arg) = self.rest.next_if(is_option) else {
            return Ok(None);
        };
        let arg = text(arg)?;
        if arg == "--" {
            return Ok(None);
        }
        // Callers written in Go may use one dash or two for every option.
        let name = arg.trim_start_matches('-');
        Ok(Some(match name.split_once('=') {
            Some((name, value)) => (name.into(), Some(value.into())),
            None => (name.into(), None),
        }))
    }

    fn value(&mut self, name: &str, attached: Option<String>) -> Result<String> {
        match attached {
            Some(value) => Ok(value),
            None => text(
                self.rest
                    .next()
                    .with_context(|| format!("--{name} needs a value"))?,
            ),
        }
    }

    fn operand(&mut self, what: &str) -> Result<String> {
        text(
            self.rest
                .next()
                .with_context(|| format!("missing {what}"))?,
        )
    }

    fn end(&mut self) -> Result<()> {
        match self.rest.next() {
            Some(extra) => bail!("unexpected argument {extra:?}"),
            None => Ok(()),
        }
    }
}

fn text(arg: OsString) -> Result<String> {
    arg.into_string()
        .map_err(|arg| anyhow::anyhow!("argument {arg:?} is not UTF-8"))
}

/// A flag can have an explicit value, as in `--force=false`.
fn flag(name: &str, value: Option<String>) -> Result<bool> {
    value.map_or(Ok(true), |value| {
        value
            .parse()
            .ok()
            .with_context(|| format!("invalid value {value:?} for --{name}"))
    })
}

/// Runs a command and reports errors itself, because callers read them from
/// the log file and expect status 1.
pub(crate) fn execute(args: Vec<OsString>) -> Result<i32> {
    let mut args = Args {
        rest: args.into_iter().peekable(),
    };
    let mut log = log::Log::default();
    match command(&mut args, &mut log) {
        Ok(code) => Ok(code),
        Err(error) => {
            log.error(&format!("{error:#}"));
            Ok(1)
        }
    }
}

fn command(args: &mut Args, log: &mut log::Log) -> Result<i32> {
    let mut root = None;
    while let Some((name, value)) = args.option()? {
        match name.as_str() {
            "root" => root = Some(PathBuf::from(args.value(&name, value)?)),
            "log" => log.path = Some(args.value(&name, value)?.into()),
            "log-format" => log.format(&args.value(&name, value)?)?,
            "debug" => drop(flag(&name, value)?),
            // Bolt finds out by itself what its account may do.
            "rootless" => drop(args.value(&name, value)?),
            "systemd-cgroup" => ensure!(
                !flag(&name, value)?,
                "--systemd-cgroup is not supported, select the cgroupfs driver or none"
            ),
            "version" | "v" => {
                println!(
                    "{PROGRAM} version {}\nspec: {SPEC}",
                    env!("CARGO_PKG_VERSION")
                );
                return Ok(0);
            }
            "help" | "h" => {
                println!("{HELP}");
                return Ok(0);
            }
            _ => bail!("unsupported global option --{name}"),
        }
    }
    let command = args.operand("command, try --help")?;
    if command == "help" {
        println!("{HELP}");
        return Ok(0);
    }
    let root = root.map_or_else(state::default_root, Ok)?;
    match command.as_str() {
        "create" => launch(args, &root, log, false),
        "run" => launch(args, &root, log, true),
        "start" => {
            let mut container = operand(args, &root)?;
            container.start().map(|()| 0)
        }
        "state" => {
            let container = operand(args, &root)?;
            println!("{}", container.describe()?);
            Ok(0)
        }
        "kill" => kill(args, &root),
        "delete" => delete(args, &root),
        _ => bail!("unsupported command {command:?}, try --help"),
    }
}

/// The container named by the only argument of a command without options.
fn operand(args: &mut Args, root: &Path) -> Result<Container> {
    if let Some((name, _)) = args.option()? {
        bail!("unsupported option --{name}");
    }
    let id = args.operand("container ID")?;
    args.end()?;
    Container::open(root, &id)
}

fn launch(args: &mut Args, root: &Path, log: &log::Log, run: bool) -> Result<i32> {
    let mut options = create::Options::default();
    let (mut detach, mut keep) = (!run, false);
    while let Some((name, value)) = args.option()? {
        match name.as_str() {
            "bundle" | "b" => options.bundle = args.value(&name, value)?.into(),
            "pid-file" => options.pid_file = Some(args.value(&name, value)?.into()),
            "no-new-keyring" => options.keep_keyring = flag(&name, value)?,
            "detach" | "d" if run => detach = flag(&name, value)?,
            "keep" if run => keep = flag(&name, value)?,
            // The caller of run is always the parent of the container.
            "no-subreaper" if run => drop(flag(&name, value)?),
            _ => bail!("unsupported option --{name}"),
        }
    }
    let id = args.operand("container ID")?;
    args.end()?;
    if detach {
        let mut container = create::create(root, &id, &options, log)?;
        if run {
            container.start().inspect_err(|_| container.discard())?;
        }
        return Ok(0);
    }
    create::foreground(root, &id, &options, log, keep)
}

fn kill(args: &mut Args, root: &Path) -> Result<i32> {
    let mut all = false;
    while let Some((name, value)) = args.option()? {
        match name.as_str() {
            "all" | "a" => all = flag(&name, value)?,
            _ => bail!("unsupported option --{name}"),
        }
    }
    let id = args.operand("container ID")?;
    let signal = match args.rest.next() {
        Some(name) => sys::signal(&text(name)?)?,
        None => libc::SIGTERM,
    };
    args.end()?;
    Container::open(root, &id)?.kill(signal, all)?;
    Ok(0)
}

fn delete(args: &mut Args, root: &Path) -> Result<i32> {
    let mut force = false;
    while let Some((name, value)) = args.option()? {
        match name.as_str() {
            "force" | "f" => force = flag(&name, value)?,
            _ => bail!("unsupported option --{name}"),
        }
    }
    let id = args.operand("container ID")?;
    args.end()?;
    let container = match Container::open(root, &id) {
        Err(error) if force && state::missing(&error) => return Ok(0),
        result => result?,
    };
    let status = container.status()?;
    ensure!(
        force || status != Status::Running,
        "container {id:?} is still running, stop it first or use --force"
    );
    container.delete()?;
    Ok(0)
}
