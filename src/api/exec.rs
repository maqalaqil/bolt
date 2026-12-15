//! Docker's exec instances are single-use. Every record pins a container ID,
//! never a caller-supplied PID. An attached stream follows one command only.
use super::{error, logs, pollfd, ChildWatch, Container, Exit, Http, Reply, State};
use crate::{exec::Options, runtime};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::json;
use std::{
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsRawFd, OwnedFd},
    os::unix::net::UnixStream,
};

const MAX_RECORDS: usize = 128;
const MAX_RUNNING: usize = 32;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "PascalCase")]
struct Create {
    cmd: Vec<String>,
    env: Option<Vec<String>>,
    working_dir: String,
    attach_stdout: bool,
    attach_stderr: bool,
    attach_stdin: bool,
    tty: bool,
    privileged: bool,
    user: String,
    detach_keys: String,
    // Docker 28 serializes this obsolete boolean on create. As in the
    // Engine, only the subsequent start request selects attached vs detached.
    #[serde(rename = "Detach")]
    _legacy_detach: bool,
}

impl Create {
    fn options(self) -> Result<Options> {
        ensure!(!self.tty, "exec does not support a TTY");
        ensure!(
            !self.privileged && self.user.is_empty(),
            "exec cannot change user or privileges"
        );
        ensure!(
            self.detach_keys.is_empty(),
            "exec detach keys are unsupported"
        );
        let options = Options {
            argv: self.cmd,
            env: self.env.unwrap_or_default(),
            cwd: (!self.working_dir.is_empty()).then_some(self.working_dir),
            interactive: self.attach_stdin,
            tty: None,
        };
        options.validate()?;
        Ok(options)
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "PascalCase")]
struct Start {
    detach: bool,
    tty: bool,
}

pub(super) struct Record {
    pub(super) owner: String,
    sequence: u64,
    options: Options,
    output: [bool; 2],
    process: Option<runtime::Child>,
    pidfd: Option<OwnedFd>,
    watch: ChildWatch,
    exit: Exit,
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

    pub(super) fn reap_ready(&mut self, fds: &[libc::pollfd]) -> Result<()> {
        if self.process.is_some() && self.watch.should_reap(fds) {
            self.reap(false)?;
        }
        Ok(())
    }

    pub(super) fn reap(&mut self, stop: bool) -> Result<()> {
        if let Some(child) = &mut self.process {
            let status = if stop {
                Some(child.stop()?)
            } else {
                child.try_wait()?
            };
            if let Some(code) = status {
                self.exit.set(Some(code));
                self.pidfd = None;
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
                    "privileged": false, "tty": false, "user": ""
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
    ) -> Result<Reply> {
        let mut pipes = [None, None];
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
        let child = owner.child.as_ref().context("container is not running")?;
        let mut process = child.spawn_exec(&owner.job, &self.options, stdio)?;
        self.pidfd = process.pidfd().ok();
        self.process = Some(process);
        if detach {
            return Ok(Http(200, json!({})));
        }
        Ok(Reply::Exec(Attached {
            id: id.to_owned(),
            upgrade,
            exit: self.exit.clone(),
            input,
            pipes,
            next: 0,
            remaining: None,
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
        let options = create.options()?;
        let owner = self.expand_id(requested, true);
        let Some(container) = self.jobs.get_mut(owner.as_ref()) else {
            return Ok(error(404, "unknown or ambiguous container"));
        };
        if !container.can_exec()? {
            return Ok(error(409, "container is not running or still starting"));
        }
        if self.execs.len() >= MAX_RECORDS {
            // A forgotten create or inspect must not permanently occupy a slot.
            // Never evict a running command or a stream waiting to finish.
            let oldest = self
                .execs
                .iter()
                .filter(|(_, record)| {
                    record.process.is_none() && std::rc::Rc::strong_count(&record.exit) == 1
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
                pidfd: None,
                watch: ChildWatch::default(),
                exit: Exit::default(),
            },
        );
        Ok(Http(201, json!({"Id": id})))
    }

    pub(super) fn exec_request(
        &mut self,
        method: &str,
        tail: &str,
        body: &[u8],
        upgrade: bool,
    ) -> Result<Reply> {
        let (id, action) = tail.split_once('/').context("expected exec operation")?;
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
        ensure!(!start.tty, "exec does not support a TTY");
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
        if !owner.can_exec()? {
            return Ok(error(409, "container is not running"));
        }
        if running >= MAX_RUNNING {
            return Ok(error(503, "too many running exec commands"));
        }
        Ok(record
            .launch(owner, id, start.detach, upgrade)
            .unwrap_or_else(|e| {
                eprintln!("bolt: launching exec {id}: {e:#}");
                error(500, "could not launch exec, check daemon logs")
            }))
    }
}

// Linux can wait for all non-init processes to be reaped while tearing
// down a PID namespace. Reap our own exec children before waiting on PID 1.
pub(super) fn stop_for(
    records: &mut std::collections::HashMap<String, Record>,
    owner: &str,
) -> Result<()> {
    for record in records.values_mut().filter(|r| r.owner == owner) {
        record.reap(true)?;
    }
    Ok(())
}

// The client owns only its pipe ends. Backpressure on one client stops
// reads from its own exec pipes without stalling other jobs or log streams.
#[derive(Debug)]
pub(super) struct Attached {
    pub(super) id: String,
    pub(super) upgrade: bool,
    exit: Exit,
    input: Option<File>,
    pipes: [Option<File>; 2],
    next: usize,
    remaining: Option<[usize; 2]>,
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
    ) -> io::Result<()> {
        if self.exit.get().is_some() {
            self.input = None;
        }
        let Some(stdin) = &mut self.input else {
            return Ok(());
        };
        if pending.is_empty() && events & libc::POLLIN != 0 {
            let mut buf = [0; 16 * 1024];
            match stream.read(&mut buf) {
                Ok(0) => {
                    // A write-half close means EOF only on the command's
                    // private stdin. Keep sending stdout and stderr.
                    self.input = None;
                    return Ok(());
                }
                Ok(n) => pending.extend_from_slice(&buf[..n]),
                Err(e) if super::retry(&e) => return Ok(()),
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
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => self.input = None,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Queue one Docker frame per event-loop turn. After the command exits,
    /// drain only the bytes already in each pipe. A background grandchild
    /// keeping stdout open must not postpone the exec client's exit status.
    pub(super) fn frame(&mut self, output: &mut Vec<u8>) -> io::Result<bool> {
        if self.remaining.is_none() && self.exit.get().is_some() {
            let mut remaining = [0; 2];
            for (i, pipe) in self.pipes.iter().enumerate() {
                if let Some(pipe) = pipe {
                    let mut bytes = 0i32;
                    // SAFETY: pipe is open and bytes is writable for one int.
                    if unsafe { libc::ioctl(pipe.as_raw_fd(), libc::FIONREAD as _, &mut bytes) } < 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                    remaining[i] = bytes.max(0) as usize;
                }
            }
            self.remaining = Some(remaining);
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
                    output.extend_from_slice(&[i as u8 + 1, 0, 0, 0]);
                    output.extend_from_slice(&(n as u32).to_be_bytes());
                    output.extend_from_slice(&buf[..n]);
                    return Ok(true);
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
            ("Tty", json!(true)),
            ("User", json!("nobody")),
            ("Privileged", json!(true)),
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
