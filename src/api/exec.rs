//! Docker's exec instances are single-use. Every record pins a container ID,
//! never a caller-supplied PID. An attached stream follows one command only.
use super::{error, logs, pollfd, stdio, ChildWatch, Container, Exit, Http, Pending, Reply, State};
use crate::{exec::Options, runtime};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsRawFd, OwnedFd},
    os::unix::net::UnixStream,
    time::Instant,
};

const MAX_RECORDS: usize = 128;
const MAX_RUNNING: usize = 32;

/// Docker can report an unknown console size when output is redirected.
pub(super) fn console_size(size: Option<[u16; 2]>) -> Result<[u16; 2]> {
    match size {
        None | Some([0, 0]) => Ok([24, 80]),
        Some([0, _] | [_, 0]) => anyhow::bail!("invalid terminal dimensions"),
        Some(size) => Ok(size),
    }
}

pub(super) fn resize_size(query: &str) -> Result<[u16; 2]> {
    let args = super::query_args(query)?;
    ensure!(args.len() == 2, "expected h and w");
    let dimension = |key| -> Result<u16> {
        let value = args.get(key).context("expected h and w")?;
        ensure!(
            value.bytes().all(|c| c.is_ascii_digit()),
            "invalid dimension"
        );
        let n = value.parse::<u16>().context("invalid dimension")?;
        ensure!(n > 0, "invalid dimension");
        Ok(n)
    };
    Ok([dimension("h")?, dimension("w")?])
}

pub(super) fn terminal(size: [u16; 2]) -> Result<(File, [OwnedFd; 3])> {
    let (master, stdio) = crate::exec::terminal_pair(size)?;
    // SAFETY: the fresh master has a separate file description from the
    // slave. Keep the child blocking and the single API event loop nonblocking.
    if unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error()).context("setting terminal flags");
    }
    Ok((master, stdio))
}

/// docker-java (Testcontainers for Java) writes null for every unset field.
fn nullable<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "PascalCase")]
struct Create {
    #[serde(deserialize_with = "nullable")]
    cmd: Vec<String>,
    env: Option<Vec<String>>,
    #[serde(deserialize_with = "nullable")]
    working_dir: String,
    #[serde(deserialize_with = "nullable")]
    attach_stdout: bool,
    #[serde(deserialize_with = "nullable")]
    attach_stderr: bool,
    #[serde(deserialize_with = "nullable")]
    attach_stdin: bool,
    #[serde(deserialize_with = "nullable")]
    tty: bool,
    console_size: Option<[u16; 2]>,
    #[serde(deserialize_with = "nullable")]
    privileged: bool,
    #[serde(deserialize_with = "nullable")]
    user: String,
    // The Python SDK spells it detachKeys. Go's decoder ignores case.
    #[serde(alias = "detachKeys", deserialize_with = "nullable")]
    detach_keys: String,
    // Docker 28 serializes this obsolete boolean on create. As in the
    // Engine, only the subsequent start request selects attached vs detached.
    #[serde(rename = "Detach", deserialize_with = "nullable")]
    _legacy_detach: bool,
    // The Python SDK repeats the container from the path, docker-java too
    // in its own spelling. The path decides.
    #[serde(rename = "Container")]
    _container: serde::de::IgnoredAny,
    #[serde(rename = "containerId")]
    _container_id: serde::de::IgnoredAny,
}

impl Create {
    fn options(self) -> Result<Options> {
        ensure!(
            self.tty || self.console_size.is_none(),
            "ConsoleSize requires a TTY"
        );

        ensure!(
            !self.tty || self.attach_stdout,
            "a terminal requires AttachStdout for its merged output"
        );
        let options = Options {
            argv: self.cmd,
            env: self.env.unwrap_or_default(),
            cwd: (!self.working_dir.is_empty()).then_some(self.working_dir),
            user: (!self.user.is_empty()).then_some(self.user),
            privileged: self.privileged,
            interactive: self.attach_stdin,
            tty: self
                .tty
                .then(|| console_size(self.console_size))
                .transpose()?,
        };
        options.validate()?;
        Ok(options)
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "PascalCase")]
struct Start {
    #[serde(deserialize_with = "nullable")]
    detach: bool,
    #[serde(deserialize_with = "nullable")]
    tty: bool,
    console_size: Option<[u16; 2]>,
    // Dockerode sends its own connection options along, and Docker ignores
    // them: stdin keeps the hijacked connection open for input.
    #[serde(rename = "stdin")]
    _stdin: Option<bool>,
    #[serde(rename = "hijack")]
    _hijack: Option<bool>,
}

pub(super) struct Record {
    pub(super) owner: String,
    sequence: u64,
    options: Options,
    output: [bool; 2],
    process: Option<runtime::Child>,
    retry: Option<runtime::Retry>,
    terminal: Option<File>,
    pidfd: Option<OwnedFd>,
    watch: ChildWatch,
    exit: Exit,
    /// The client's detach sequence, if it chose one.
    keys: Option<String>,
}

impl Drop for Record {
    fn drop(&mut self) {
        // An attached socket can outlive its owner's automatically removed
        // record. Publish a terminal status before discarding an active child.
        if self.process.is_some() && self.reap(true).is_err() {
            self.exit.set(Some(125));
        }
    }
}

impl Record {
    pub(super) fn watch(&mut self, fds: &mut Vec<libc::pollfd>, timeout: &mut i32) {
        if self.process.is_some() {
            self.watch = ChildWatch::register(fds, None, self.pidfd.as_ref(), timeout, 5);
        }
    }

    pub(super) fn pid(&self) -> Option<libc::pid_t> {
        self.process.as_ref().map(runtime::Child::pid)
    }

    pub(super) fn reap_ready(&mut self, fds: &[libc::pollfd]) -> Result<()> {
        if self.process.is_some() && self.watch.should_reap(fds) {
            self.reap(false)?;
        }
        Ok(())
    }

    pub(super) fn reap(&mut self, stop: bool) -> Result<()> {
        if let Some(child) = &mut self.process {
            let status = if stop {
                child.stop_within(runtime::reaper::PATIENCE)?
            } else {
                child.try_wait()?
            };
            if let Some(code) = status {
                self.exit.set(Some(code));
                self.pidfd = None;
                self.terminal = None;
                self.process = None;
            }
        }
        Ok(())
    }

    fn inspect(&self, id: &str) -> Reply {
        Http(
            200,
            json!({
                "ID": id,
                "ContainerID": self.owner,
                "Running": self.process.is_some(),
                "Pid": self.process.as_ref().map_or(0, runtime::Child::pid),
                "ExitCode": self.exit.get(),
                "OpenStdin": self.options.interactive, "OpenStdout": self.output[0], "OpenStderr": self.output[1],
                "ProcessConfig": {
                    "entrypoint": self.options.argv[0], "arguments": &self.options.argv[1..],
                    "privileged": false, "tty": self.options.tty.is_some(),
                    "user": self.options.user.as_deref().unwrap_or_default()
                }
            }),
        )
    }

    fn launch(
        &mut self,
        owner: &Container,
        id: &str,
        detach: bool,
        upgrade: bool,
        raw: bool,
    ) -> Result<Reply> {
        let mut pipes = [None, None];
        let (input, stdio, master) = if let Some(size) = self.options.tty {
            let (master, stdio) = terminal(size)?;
            let input = self
                .options
                .interactive
                .then(|| master.try_clone())
                .transpose()?;
            pipes[0] = Some(master.try_clone()?);
            (input, stdio, Some(master))
        } else {
            let (input, stdin) = if self.options.interactive {
                let (writer, reader) = logs::input_pipe()?;
                (Some(writer), reader)
            } else {
                (None, File::open("/dev/null")?.into())
            };
            let mut writer = |index: usize| -> io::Result<OwnedFd> {
                if !detach && self.output[index] {
                    let (reader, writer) = logs::output_pipe()?;
                    pipes[index] = Some(reader);
                    Ok(writer)
                } else {
                    Ok(File::options().write(true).open("/dev/null")?.into())
                }
            };
            let stdio = [stdin, writer(0)?, writer(1)?];
            (input, stdio, None)
        };
        let child = owner.child.as_ref().context("container is not running")?;
        let mut process = child.spawn_exec(&owner.job, &self.options, &stdio)?;
        self.pidfd = process.pidfd().ok();
        self.process = Some(process);
        self.terminal = master;
        if detach {
            // Docker answers a detached start without a body.
            return Ok(Http(200, Value::Null));
        }
        let keys = stdio::Keys::new(self.keys.as_deref(), self.options.tty.is_some())?;
        Ok(Reply::Exec(Attached {
            id: id.to_owned(),
            upgrade,
            tty: self.options.tty.is_some(),
            raw,
            exit: self.exit.clone(),
            input,
            pipes,
            next: 0,
            remaining: None,
            keys,
            detached: false,
        }))
    }
}

impl State {
    pub(super) fn create_exec(&mut self, requested: &str, body: &[u8]) -> Result<Reply> {
        ensure!(
            body.trim_ascii_start().starts_with(b"{"),
            "expected an exec configuration object"
        );
        let create: Create = serde_json::from_slice(body)?;
        let output = [create.attach_stdout, create.attach_stderr];
        let keys = (!create.detach_keys.is_empty()).then(|| create.detach_keys.clone());
        ensure!(
            keys.is_none() || create.attach_stdin,
            "DetachKeys requires AttachStdin"
        );
        // Refuse a sequence that cannot be read before the command exists.
        stdio::Keys::new(keys.as_deref(), create.tty)?;
        let options = create.options()?;
        let owner = self.expand_id(requested, true);
        let Some(container) = self.jobs.get_mut(owner.as_ref()) else {
            return Ok(error(404, "unknown or ambiguous container"));
        };
        if container.paused {
            return Ok(error(409, "container is paused, unpause it before exec"));
        }
        if let Some(pending) = container.starting()? {
            return Ok(Reply::Wait(pending));
        }
        if !container.can_exec()? {
            return Ok(error(409, "container is not running"));
        }
        if self.execs.len() >= MAX_RECORDS {
            // A forgotten create or inspect must not permanently occupy a slot.
            // Never evict a running command or a stream waiting to finish.
            let now = Instant::now();
            let oldest = self
                .execs
                .iter()
                .filter(|(_, record)| {
                    record.process.is_none()
                        && std::rc::Rc::strong_count(&record.exit) == 1
                        && !record.retry.is_some_and(|r| r.active(now))
                })
                .min_by_key(|(_, record)| record.sequence)
                .map(|(id, _)| id.clone());
            let Some(oldest) = oldest else {
                return Ok(error(503, "too many active exec requests"));
            };
            self.execs.remove(&oldest);
        }
        let id = self.new_id(std::time::SystemTime::now());
        self.execs.insert(
            id.clone(),
            Record {
                owner: owner.into_owned(),
                sequence: self.next,
                options,
                output,
                process: None,
                retry: None,
                terminal: None,
                pidfd: None,
                watch: ChildWatch::default(),
                exit: Exit::default(),
                keys,
            },
        );
        Ok(Http(201, json!({"Id": id})))
    }

    pub(super) fn exec_request(
        &mut self,
        method: &str,
        tail: &str,
        query: &str,
        body: &[u8],
        upgrade: bool,
    ) -> Result<Reply> {
        let (id, action) = tail.split_once('/').context("expected exec operation")?;
        if method == "POST" && action == "resize" {
            ensure!(body.is_empty(), "unexpected exec resize body");
            let size = resize_size(query)?;
            let Some(record) = self.execs.get_mut(id) else {
                return Ok(error(404, "unknown exec"));
            };
            record.reap(false)?;
            let Some(master) = &record.terminal else {
                return Ok(error(409, "no running exec terminal"));
            };
            crate::exec::resize_terminal(master, size)?;
            return Ok(Http(200, json!({})));
        }
        ensure!(query.is_empty(), "unsupported exec query");
        if method == "GET" && action == "json" {
            ensure!(body.is_empty(), "unexpected exec inspect body");
            return Ok(self
                .execs
                .get(id)
                .map_or_else(|| error(404, "unknown exec"), |r| r.inspect(id)));
        }
        if method != "POST" || action != "start" {
            return Ok(error(404, "unsupported exec operation"));
        }
        ensure!(
            body.trim_ascii_start().starts_with(b"{"),
            "expected an exec start object"
        );
        let start: Start = serde_json::from_slice(body)?;
        ensure!(
            !start.detach || !start.tty,
            "detached exec cannot use a TTY"
        );
        ensure!(
            start.tty || start.console_size.is_none(),
            "ConsoleSize requires a TTY"
        );
        ensure!(!start.detach || !upgrade, "cannot upgrade a detached exec");
        let running = self.execs.values().filter(|r| r.process.is_some()).count();
        let Some(record) = self.execs.get_mut(id) else {
            return Ok(error(404, "unknown exec"));
        };
        ensure!(
            !record.options.interactive || upgrade,
            "exec stdin requires a non-detached HTTP Upgrade"
        );
        if record.process.is_some() || record.exit.get().is_some() {
            return Ok(error(409, "exec already started"));
        }
        let Some(owner) = self.jobs.get_mut(&record.owner) else {
            return Ok(error(404, "unknown container"));
        };
        if owner.paused {
            return Ok(error(409, "container is paused, unpause it before exec"));
        }
        if let Some(pending) = owner.starting()? {
            return Ok(Reply::Wait(pending));
        }
        if !owner.can_exec()? {
            return Ok(error(409, "container is not running"));
        }
        if running >= MAX_RUNNING {
            return Ok(error(503, "too many running exec commands"));
        }
        if let Some(when) = owner.adoption.as_mut().and_then(|a| a.admit()) {
            return Ok(Reply::Wait(super::Pending::Later(when)));
        }
        if let (Some(size), Some(_)) = (start.console_size, record.options.tty) {
            record.options.tty = Some(console_size(Some(size))?);
        }
        let e = match record.launch(owner, id, start.detach, upgrade, start.tty) {
            Ok(reply) => return Ok(reply),
            Err(e) => e,
        };
        // Only this request waits. The server handles it again later, with a
        // new lookup of the exec and its container.
        record.retry = runtime::Retry::after(&e, record.retry, Instant::now());
        if let Some(retry) = record.retry {
            return Ok(Reply::Wait(Pending::Later(retry.next)));
        }
        eprintln!("bolt: launching exec {id}: {e:#}");
        Ok(error(500, "could not launch exec, check daemon logs"))
    }
}

// Linux can wait for all non-init processes to be reaped while tearing
// down a PID namespace. Reap our own exec children before waiting on PID 1,
// or leave them to the event loop if they do not end at once.
pub(super) fn stop_for(
    records: &mut std::collections::HashMap<String, Record>,
    owner: &str,
) -> Result<()> {
    for record in records.values_mut().filter(|r| r.owner == owner) {
        record.reap(true)?;
    }
    Ok(())
}

// Backpressure stops reads from this client's pipes or PTY without
// stalling other jobs or log streams.
#[derive(Debug)]
pub(super) struct Attached {
    pub(super) id: String,
    pub(super) upgrade: bool,
    pub(super) tty: bool,
    /// The start request chose the framing, the create request the
    /// terminal, as in Docker: output without frames, or Docker's frames.
    pub(super) raw: bool,
    exit: Exit,
    input: Option<File>,
    pipes: [Option<File>; 2],
    next: usize,
    remaining: Option<[usize; 2]>,
    keys: stdio::Keys,
    /// The client typed its detach keys: the command goes on without it.
    pub(super) detached: bool,
}

impl Attached {
    pub(super) fn wants_input(&self) -> bool {
        self.input.is_some() && self.exit.get().is_none()
    }

    pub(super) fn watch(
        &self,
        fds: &mut Vec<libc::pollfd>,
        timeout: &mut i32,
        input_pending: bool,
        output_pending: bool,
    ) {
        if let Some(input) = self.input.as_ref().filter(|_| input_pending) {
            fds.push(pollfd(input.as_raw_fd(), libc::POLLOUT));
        }
        if output_pending {
            return;
        }
        if self.exit.get().is_some() {
            *timeout = 0;
        }
        for pipe in self.pipes.iter().flatten() {
            fds.push(pollfd(pipe.as_raw_fd(), libc::POLLIN));
        }
    }

    /// Keep at most one chunk between the socket and stdin. Even if a
    /// full pipe blocks the next write, the other direction can still drain.
    pub(super) fn forward_input(
        &mut self,
        stream: &mut UnixStream,
        pending: &mut Vec<u8>,
        events: i16,
    ) -> io::Result<bool> {
        if self.exit.get().is_some() {
            self.input = None;
        }
        let Some(stdin) = &mut self.input else {
            return Ok(true);
        };
        if pending.is_empty() && events & libc::POLLIN != 0 {
            let mut buf = [0; 16 * 1024];
            match stream.read(&mut buf) {
                // The held-back beginning of a sequence is input after all.
                Ok(0) if self.keys.flush(pending) => {}
                Ok(0) => {
                    // Closing a pipe sends EOF. PTYs share both directions
                    // and handle EOF through the terminal line discipline.
                    self.input = None;
                    return Ok(true);
                }
                // Detaching closes the connection, not the command. Its
                // terminal stays with the record. Output to pipes ends.
                Ok(n) => {
                    if self.keys.pass(&buf[..n], pending) {
                        self.detached = true;
                        return Ok(false);
                    }
                }
                Err(e) if super::retry(&e) => return Ok(true),
                Err(e) => return Err(e),
            }
        }
        if !pending.is_empty() {
            match stdin.write(pending) {
                Ok(0) => self.input = None,
                Ok(n) => {
                    pending.drain(..n);
                }
                Err(e) if super::retry(&e) => {}
                Err(e)
                    if e.kind() == io::ErrorKind::BrokenPipe
                        || (self.tty && e.raw_os_error() == Some(libc::EIO)) =>
                {
                    self.input = None
                }
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    }

    /// Queue one Docker frame or raw terminal chunk per event-loop turn.
    /// Limit the drain after exit so a background grandchild holding stdout
    /// open cannot indefinitely postpone the exec client's exit status.
    pub(super) fn frame(&mut self, output: &mut Vec<u8>) -> io::Result<bool> {
        if self.remaining.is_none() && self.exit.get().is_some() {
            if self.tty {
                // FIONREAD on a PTY can omit queued line-discipline data.
                // Drain until EAGAIN or hangup, but bound a busy descendant.
                self.remaining = Some([1024 * 1024, 0]);
            } else {
                let mut remaining = [0; 2];
                for (i, pipe) in self.pipes.iter().enumerate() {
                    if let Some(pipe) = pipe {
                        let mut bytes = 0i32;
                        // SAFETY: pipe is open and bytes is writable for one int.
                        if unsafe { libc::ioctl(pipe.as_raw_fd(), libc::FIONREAD as _, &mut bytes) }
                            < 0
                        {
                            return Err(io::Error::last_os_error());
                        }
                        remaining[i] = bytes.max(0) as usize;
                    }
                }
                self.remaining = Some(remaining);
            }
        }
        let mut buf = [0; 16 * 1024];
        for offset in 0..2 {
            let i = (self.next + offset) % 2;
            let Some(pipe) = self.pipes[i].as_mut() else {
                continue;
            };
            let n = self.remaining.map_or(buf.len(), |n| n[i].min(buf.len()));
            match pipe.read(&mut buf[..n]) {
                Ok(0) => self.pipes[i] = None,
                Ok(n) => {
                    if let Some(remaining) = &mut self.remaining {
                        remaining[i] -= n;
                    }
                    self.next = 1 - i;
                    if !self.raw {
                        output.extend_from_slice(&[i as u8 + 1, 0, 0, 0]);
                        output.extend_from_slice(&(n as u32).to_be_bytes());
                    }
                    output.extend_from_slice(&buf[..n]);
                    return Ok(true);
                }
                // A Linux PTY master returns EIO after the last slave closes.
                Err(e)
                    if self.tty
                        && (e.raw_os_error() == Some(libc::EIO)
                            || (self.remaining.is_some()
                                && e.kind() == io::ErrorKind::WouldBlock)) =>
                {
                    self.pipes[i] = None;
                    self.input = None;
                }
                Err(e) if super::retry(&e) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(self.remaining.is_none() || self.pipes.iter().any(Option::is_some))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_unsupported_exec_settings_before_resolving_an_owner() {
        let mut state = State::default();
        for (key, value) in [
            ("Cmd", json!([])),
            ("Cmd", json!([""])),
            ("Cmd", json!("echo")),
            ("Cmd", json!(["echo", "a\0b"])),
            ("Env", json!(["HOST_ENV"])),
            ("WorkingDir", json!("relative")),
            ("Tty", json!(1)),
            ("Tty", json!(true)), // no terminal output selected
            ("ConsoleSize", json!([24, 80])),
            ("User", json!("a:b:c")),
            ("Privileged", json!(1)),
            ("AttachStdin", json!(1)),
            ("Detach", json!("true")),
            ("DetachKeys", json!("ctrl-x")),
            ("Unknown", json!(false)),
        ] {
            let mut body = json!({"Cmd":["/bin/true"]});
            body[key] = value;
            assert!(
                state
                    .create_exec("unknown", body.to_string().as_bytes())
                    .is_err(),
                "{body}"
            );
        }
        assert!(state.create_exec("unknown", br#"[["/bin/true"]]"#).is_err());
        assert!(state.execs.is_empty());
    }

    #[test]
    fn dockerode_connection_options_in_exec_start_are_ignored() {
        // Testcontainers for Node.js: exec.start({stdin, Detach, Tty}).
        let start: Start =
            serde_json::from_str(r#"{"stdin":true,"hijack":true,"Detach":false,"Tty":false}"#)
                .unwrap();
        assert!(!start.detach && !start.tty);
        for bad in [r#"{"stdin":1}"#, r#"{"Stdin":true}"#, r#"{"Other":true}"#] {
            assert!(serde_json::from_str::<Start>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn terminal_dimensions_are_bounded_and_unambiguous() {
        assert_eq!(console_size(None).unwrap(), [24, 80]);
        assert_eq!(console_size(Some([0, 0])).unwrap(), [24, 80]);
        assert!(console_size(Some([0, 80])).is_err());
        assert_eq!(resize_size("w=120&h=40").unwrap(), [40, 120]);
        for query in [
            "",
            "h=1",
            "x=42&w=80",
            "h=1&w=2&h=3",
            "h=1&w=2&x=3",
            "h=0&w=80",
            "h=24&w=-1",
            "h=24&w=+2",
            "h=24&w=65536",
        ] {
            assert!(resize_size(query).is_err(), "{query}");
        }
    }

    #[test]
    fn docker_28_create_accepts_legacy_detach_booleans() {
        for detached in [true, false] {
            let body = json!({"Cmd":["/bin/true"],"Detach":detached});
            let options = serde_json::from_value::<Create>(body)
                .unwrap()
                .options()
                .unwrap();
            assert_eq!(options.argv, ["/bin/true"]);
            assert!(!options.interactive);
        }
    }

    #[test]
    fn docker_java_exec_requests_with_nulls_are_accepted() {
        // Testcontainers for Java 2.0.5 checks a port with this exec.
        let body = json!({"containerId":"abc","AttachStdin":null,"AttachStdout":true,
            "AttachStderr":true,"Tty":null,"Privileged":null,"User":null,"Cmd":["/bin/sh","-c","true"],
            "Env":null,"WorkingDir":null,"DetachKeys":null});
        let options = serde_json::from_value::<Create>(body)
            .unwrap()
            .options()
            .unwrap();
        assert_eq!(options.argv, ["/bin/sh", "-c", "true"]);
        assert!(!options.interactive && options.tty.is_none() && options.user.is_none());
        let start: Start = serde_json::from_str(r#"{"Detach":false,"Tty":null}"#).unwrap();
        assert!(!start.detach && !start.tty);
    }

    #[test]
    fn upgrade_requires_an_unambiguous_exec_start_or_container_attach() {
        let parse = |method: &str, path: &str, fields: &str| {
            let input = format!("{method} {path} HTTP/1.1\r\n{fields}\r\n\r\n");
            super::super::parse(input.as_bytes()).map(|r| r.unwrap().upgrade)
        };
        let good = "Connection: Upgrade\r\nUpgrade: tcp";
        assert!(parse("POST", "/v1.44/exec/id/start", good).unwrap());
        assert!(parse("POST", "/containers/id/attach?stream=1&stdout=1", good).unwrap());
        assert!(parse("GET", "/containers/id/attach", good).is_err());
        assert!(parse("POST", "/containers/id/extra/attach", good).is_err());
        assert!(parse("GET", "/exec/id/start", good).is_err());
        assert!(parse("POST", "/containers/id/start", good).is_err());
        for headers in [
            "Connection: Upgrade",
            "Upgrade: tcp",
            "Connection: Upgrade\r\nUpgrade: h2c",
            "Connection: Upgrade, close\r\nUpgrade: tcp",
            "Connection: Upgrade\r\nUpgrade: tcp\r\nUpgrade: tcp",
        ] {
            assert!(parse("POST", "/exec/id/start", headers).is_err());
        }
    }
}
