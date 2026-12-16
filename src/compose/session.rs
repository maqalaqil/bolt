//! Interactive connections to processes in a project's containers.
use super::{
    commands::Target,
    engine::{encode, Engine},
    output,
    state::Container,
};
use crate::cli::args::{Args, Opt};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value as Json};
use std::{
    io::{self, BufReader, IsTerminal, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

/// Restores the terminal when the session ends for any reason.
struct Raw(libc::termios);

impl Raw {
    fn enable() -> io::Result<Self> {
        // SAFETY: tcgetattr initializes `saved` on success. cfmakeraw changes
        // only a copy.
        unsafe {
            let mut saved = std::mem::zeroed();
            if libc::tcgetattr(0, &mut saved) < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut raw = saved;
            libc::cfmakeraw(&mut raw);
            if libc::tcsetattr(0, libc::TCSANOW, &raw) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(saved))
        }
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        // SAFETY: these settings came from tcgetattr.
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &self.0) };
    }
}

fn dimensions() -> Option<(u16, u16)> {
    // SAFETY: TIOCGWINSZ writes one winsize on success.
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    let found = unsafe { libc::ioctl(1, libc::TIOCGWINSZ as _, &mut size) } == 0;
    (found && size.ws_row > 0 && size.ws_col > 0).then_some((size.ws_row, size.ws_col))
}

pub(super) struct Session<'a> {
    pub base: &'a Path,
    /// `/exec/ID` or `/containers/ID`.
    pub object: String,
    pub tty: bool,
    pub stdin: bool,
}

impl Session<'_> {
    /// Connect the process to this terminal until its output ends. `started`
    /// runs once the connection exists.
    pub fn relay(
        &self,
        stream: BufReader<UnixStream>,
        started: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let raw = if self.tty && self.stdin && io::stdin().is_terminal() {
            Some(Raw::enable().context("switching the terminal to raw mode")?)
        } else {
            None
        };
        if self.stdin {
            let mut input = stream.get_ref().try_clone()?;
            // This thread can stay blocked on the terminal. It ends with the
            // command.
            thread::Builder::new()
                .name("bolt-stdin".into())
                .spawn(move || {
                    let _ = io::copy(&mut io::stdin().lock(), &mut input);
                    let _ = input.shutdown(Shutdown::Write);
                })?;
        }
        started()?;
        let done = AtomicBool::new(false);
        let result = thread::scope(|scope| {
            if self.tty {
                scope.spawn(|| self.resize(&done));
            }
            let result = output::frames(stream, self.tty, |kind, data| {
                if kind == 2 {
                    io::stderr().write_all(data)
                } else {
                    let mut stdout = io::stdout().lock();
                    stdout.write_all(data)?;
                    stdout.flush()
                }
            });
            done.store(true, Ordering::Relaxed);
            result
        });
        drop(raw);
        result
    }

    /// Follow the size of this terminal.
    fn resize(&self, done: &AtomicBool) {
        let mut engine = Engine::new(self.base);
        let mut last = None;
        while !done.load(Ordering::Relaxed) {
            let size = dimensions();
            if let (Some((rows, columns)), true) = (size, size != last) {
                let path = format!("{}/resize?h={rows}&w={columns}", self.object);
                // The process may not have started yet, so try again.
                if engine.call("POST", &path, None).is_ok() {
                    last = size;
                }
            }
            for _ in 0..10 {
                if done.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

const EXEC: &str = "usage: bolt compose exec [-d] [-T] [-e NAME=VALUE]... [-u USER] [-w DIR] [--privileged] [--index N] SERVICE COMMAND [ARGS...]";

impl Target<'_> {
    pub fn exec(&self, args: Vec<String>) -> Result<i32> {
        let known = [
            Opt::flag("--detach", Some("-d")),
            Opt::flag("--no-tty", Some("-T")),
            Opt::flag("--no-TTY", None),
            Opt::flag("--interactive", Some("-i")),
            Opt::flag("--tty", Some("-t")),
            Opt::flag("--privileged", None),
            Opt::value("--env", Some("-e")),
            Opt::value("--user", Some("-u")),
            Opt::value("--workdir", Some("-w")),
            Opt::value("--index", None),
        ];
        let args = Args::leading(args, EXEC, &known)?;
        let [service, command @ ..] = args.names(2, usize::MAX)? else {
            bail!(EXEC);
        };
        // `--` may separate the service from its command.
        let command = match command {
            [first, rest @ ..] if first == "--" && !rest.is_empty() => rest,
            _ => command,
        };
        let detached = args.has("--detach");
        let without = args.has("--no-tty") || args.has("--no-TTY");
        let terminal = io::stdin().is_terminal() && io::stdout().is_terminal();
        let tty = !without && !detached && (terminal || args.has("--tty"));
        let mut engine = Engine::new(self.base);
        let container = self.replica(&mut engine, service, args.get("--index"))?;
        let env: Vec<String> = args
            .all("--env")
            .filter_map(|entry| match entry.split_once('=') {
                Some(_) => Some(entry.to_owned()),
                None => Some(format!("{entry}={}", std::env::var(entry).ok()?)),
            })
            .collect();
        let mut body = json!({
            "AttachStdin": !detached,
            "AttachStdout": !detached,
            "AttachStderr": !detached,
            "Tty": tty,
            "Cmd": command,
            "Env": env,
            "Privileged": args.has("--privileged"),
        });
        for (option, field) in [("--user", "User"), ("--workdir", "WorkingDir")] {
            if let Some(value) = args.get(option) {
                body[field] = value.into();
            }
        }
        let created = engine.call("POST", &container.path("exec"), Some(&body))?;
        let id = created["Id"]
            .as_str()
            .context("the engine returned no ID")?;
        let object = format!("/exec/{}", encode(id));
        let start = format!("{object}/start");
        let options = json!({"Detach": detached, "Tty": tty});
        if detached {
            engine.call("POST", &start, Some(&options))?;
            return Ok(0);
        }
        let stream = Engine::new(self.base).upgrade(&start, Some(&options))?;
        Session {
            base: self.base,
            object: object.clone(),
            tty,
            stdin: true,
        }
        .relay(stream, || Ok(()))?;
        exit_code(&engine.call("GET", &format!("{object}/json"), None)?["ExitCode"])
    }

    pub fn attach(&self, args: Vec<String>) -> Result<i32> {
        let usage = "usage: bolt compose attach [--no-stdin] [--index N] SERVICE";
        let known = [Opt::flag("--no-stdin", None), Opt::value("--index", None)];
        let args = Args::parse(args, usage, &known)?;
        let [service] = args.names(1, 1)? else {
            bail!(usage);
        };
        let mut engine = Engine::new(self.base);
        let container = self.replica(&mut engine, service, args.get("--index"))?;
        attach(
            self.base,
            &mut engine,
            &container,
            !args.has("--no-stdin"),
            false,
        )
    }
}

/// Connect to a container's main process. `start` starts it once the
/// connection exists, so that no output is lost.
pub(super) fn attach(
    base: &Path,
    engine: &mut Engine,
    container: &Container,
    stdin: bool,
    start: bool,
) -> Result<i32> {
    let info = super::state::inspect(engine, &container.id)?;
    let stdin = stdin && info["Config"]["OpenStdin"] == true;
    let input = if stdin { "&stdin=1" } else { "" };
    let path = container.path(&format!("attach?stream=1&stdout=1&stderr=1{input}"));
    let stream = Engine::new(base).upgrade(&path, None)?;
    let session = Session {
        base,
        object: format!("/containers/{}", encode(&container.id)),
        tty: info["Config"]["Tty"] == true,
        stdin,
    };
    session.relay(stream, || {
        if start {
            engine.call("POST", &container.path("start"), None)?;
        }
        Ok(())
    })?;
    let done = engine.call("POST", &container.path("wait"), None)?;
    exit_code(&done["StatusCode"])
}

fn exit_code(value: &Json) -> Result<i32> {
    let code = value.as_i64().context("the engine returned no exit code")?;
    Ok(i32::try_from(code).unwrap_or(1))
}
