//! Non-TTY exec uses private pipes supplied by the client. For TTY exec
//! the supervisor creates a new terminal and sends just its master back.
//! The supervisor never pumps application data or waits for a slow terminal.
pub(crate) mod terminal;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, IsTerminal, Read, Write},
    mem::size_of,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::net::UnixStream,
    },
    path::Path,
    time::{Duration, Instant},
};

const MAX_REQUEST: usize = 64 * 1024;
const USAGE: &str =
    "usage: bolt exec [-i] [-t] [-e NAME=VALUE] [-w /dir] [-u USER] [--privileged] NAME PROGRAM [args...]";
const COMPOSE_USAGE: &str =
    "usage: bolt compose exec [-T | -t] [-i] [-e NAME=VALUE] [-w /dir] [-u USER] [--privileged] SERVICE PROGRAM [args...]";

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Options {
    pub argv: Vec<String>,
    pub env: Vec<String>,
    pub cwd: Option<String>,
    // Older supervisors reject an unknown field instead of ignoring it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub privileged: bool,
    pub interactive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tty: Option<[u16; 2]>,
}

impl Options {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.argv.first().is_some_and(|s| !s.is_empty()),
            "exec requires a program"
        );
        ensure!(
            self.argv.len() <= 4096 && self.env.len() <= 4096,
            "too many exec arguments or variables"
        );
        if let Some([rows, columns]) = self.tty {
            ensure!(rows > 0 && columns > 0, "invalid terminal dimensions");
        }
        let values = self.argv.iter().chain(&self.env).chain(&self.cwd);
        let mut bytes = 0;
        for value in values {
            ensure!(!value.contains('\0'), "NUL in exec request");
            bytes += value.len();
            ensure!(bytes <= MAX_REQUEST, "exec request exceeds 64 KiB");
        }
        for pair in &self.env {
            ensure!(
                pair.split_once('=').is_some_and(|(key, _)| !key.is_empty()),
                "exec environment requires NAME=VALUE"
            );
        }
        if let Some(user) = &self.user {
            ensure!(!user.is_empty(), "expected an exec user");
            crate::config::User::parse(user)?;
        }
        if let Some(dir) = &self.cwd {
            ensure!(
                Path::new(dir).is_absolute(),
                "exec workdir must be absolute"
            );
        }
        Ok(())
    }
}

fn parse(args: Vec<OsString>, compose: bool) -> Result<(String, Options)> {
    let usage = if compose { COMPOSE_USAGE } else { USAGE };
    let mut args = args
        .into_iter()
        .map(|s| {
            s.into_string()
                .map_err(|_| anyhow::anyhow!("expected UTF-8 exec arguments"))
        })
        .collect::<Result<Vec<_>>>()?
        .into_iter();
    let mut options = Options::default();
    let mut no_tty = false;
    let name = loop {
        let arg = args.next().context(usage)?;
        match arg.as_str() {
            "-i" | "--interactive" => options.interactive = true,
            "-t" | "--tty" | "-it" | "-ti" => {
                options.interactive |= matches!(arg.as_str(), "-it" | "-ti");
                options.tty = Some(terminal::dimensions());
            }
            "-T" | "--no-TTY" if compose => no_tty = true,
            "-e" | "--env" => options.env.push(args.next().context("missing NAME=VALUE")?),
            "-w" | "--workdir" => options.cwd = Some(args.next().context("missing workdir")?),
            "-u" | "--user" => options.user = Some(args.next().context("missing exec user")?),
            "--privileged" => options.privileged = true,
            _ if arg.starts_with("--user=") => options.user = Some(arg[7..].into()),
            _ if arg.starts_with("--env=") => options.env.push(arg[6..].into()),
            _ if arg.starts_with("--workdir=") => options.cwd = Some(arg[10..].into()),
            "--" => break args.next().context(usage)?,
            _ if arg.starts_with('-') => bail!("unsupported exec option {arg:?}. {usage}"),
            _ => break arg,
        }
    };
    ensure!(
        !(no_tty && options.tty.is_some()),
        "cannot combine -t and -T"
    );
    crate::mounts::validate_name(&name).context("invalid exec target")?;
    options.argv = args.collect();
    options.validate()?;
    Ok((name, options))
}

pub(crate) fn pipe() -> io::Result<(File, File)> {
    let mut fds = [-1; 2];
    // SAFETY: pipe2 initializes both distinct descriptors on success.
    unsafe {
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])))
    }
}

// An aligned ancillary buffer for one SCM_RIGHTS message on Linux. Padding
// can fit a fourth FD, so own every received FD before checking the count.
const RIGHTS_BYTES: u32 = size_of::<[RawFd; 3]>() as u32;
// SAFETY: CMSG_SPACE is a size calculation on our fixed payload.
const SPACE: usize = unsafe { libc::CMSG_SPACE(RIGHTS_BYTES) as usize };
#[repr(align(8))]
struct Control([u8; SPACE]);

fn send_fds<const N: usize>(client: &UnixStream, stdio: [File; N]) -> Result<()> {
    send_fds_raw(client, stdio.each_ref().map(AsRawFd::as_raw_fd))
}

/// Send one byte and the descriptors together, without taking ownership.
/// A successful send is the commit point for a standby worker.
pub(crate) fn send_fds_raw<const N: usize>(client: &UnixStream, fds: [RawFd; N]) -> Result<()> {
    ensure!((1..=3).contains(&N), "invalid exec descriptor count");
    let bytes = size_of::<[RawFd; N]>() as u32;
    let mut marker = b'E';
    let mut control = Control([0; SPACE]);
    let mut data = libc::iovec {
        iov_base: std::ptr::addr_of_mut!(marker).cast(),
        iov_len: 1,
    };
    // SAFETY: the aligned control buffer fits the header and three raw FDs.
    // All buffers and source files stay live through the single-byte send.
    unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_control = control.0.as_mut_ptr().cast();
        msg.msg_controllen = libc::CMSG_SPACE(bytes) as _;
        msg.msg_iov = &mut data;
        msg.msg_iovlen = 1;
        let header = libc::CMSG_FIRSTHDR(&msg);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(bytes) as _;
        std::ptr::copy_nonoverlapping(fds.as_ptr().cast(), libc::CMSG_DATA(header), bytes as usize);
        if libc::sendmsg(client.as_raw_fd(), &msg, libc::MSG_NOSIGNAL) != 1 {
            return Err(io::Error::last_os_error()).context("sending exec descriptors");
        }
    }
    Ok(())
}

pub(crate) fn receive_fds<const N: usize>(client: &UnixStream) -> Result<[OwnedFd; N]> {
    let bytes = size_of::<[RawFd; N]>() as u32;
    let mut marker = 0u8;
    let mut control = Control([0; SPACE]);
    let mut data = libc::iovec {
        iov_base: std::ptr::addr_of_mut!(marker).cast(),
        iov_len: 1,
    };
    // SAFETY: recvmsg writes one byte and kernel-constructed control data.
    // This buffer cannot fit two populated headers. Linux closes undisclosed
    // descriptors on truncation. Adopt every delivered descriptor exactly once.
    let mut fds = Vec::new();
    unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_control = control.0.as_mut_ptr().cast();
        msg.msg_controllen = SPACE as _;
        msg.msg_iov = &mut data;
        msg.msg_iovlen = 1;
        let n = libc::recvmsg(client.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC);
        if n < 0 {
            return Err(io::Error::last_os_error()).context("receiving exec descriptors");
        }
        let header = libc::CMSG_FIRSTHDR(&msg);
        ensure!(
            !header.is_null()
                && (*header).cmsg_level == libc::SOL_SOCKET
                && (*header).cmsg_type == libc::SCM_RIGHTS,
            "missing exec descriptors"
        );
        // cmsg_len is a u32 under musl and usize under glibc.
        #[allow(clippy::unnecessary_cast)]
        let len = (*header).cmsg_len as usize;
        let offset = libc::CMSG_LEN(0) as usize;
        ensure!(
            (offset..=SPACE).contains(&len),
            "invalid exec descriptor header"
        );
        let raw = libc::CMSG_DATA(header).cast::<RawFd>();
        for i in 0..(len - offset) / size_of::<RawFd>() {
            fds.push(OwnedFd::from_raw_fd(raw.add(i).read_unaligned()));
        }
        ensure!(
            n == 1
                && marker == b'E'
                && msg.msg_flags & (libc::MSG_CTRUNC | libc::MSG_TRUNC) == 0
                && len == libc::CMSG_LEN(bytes) as usize,
            "unexpected exec descriptor count"
        );
    }
    fds.try_into()
        .map_err(|_| anyhow::anyhow!("invalid exec descriptor count"))
}

fn receive_stdio(client: &UnixStream) -> Result<[OwnedFd; 3]> {
    let fds = receive_fds::<3>(client)?;
    for (i, fd) in fds.iter().enumerate() {
        let raw = fd.as_raw_fd();
        let path = std::fs::read_link(format!("/proc/self/fd/{raw}"))?;
        // SAFETY: these queries only inspect a live, owned file descriptor.
        let flags = unsafe { libc::fcntl(raw, libc::F_GETFL) };
        let direction = if i == 0 {
            libc::O_RDONLY
        } else {
            libc::O_WRONLY
        };
        ensure!(
            raw >= 3
                && path.as_os_str().as_encoded_bytes().starts_with(b"pipe:[")
                && flags >= 0
                && flags & (libc::O_ACCMODE | libc::O_PATH | libc::O_NONBLOCK) == direction,
            "exec requires private stdin, stdout and stderr pipes"
        );
    }
    Ok(fds)
}

// The supervisor and API daemon allocate their own terminals. Never accept
// a caller-provided controlling terminal or pass a host file through as one.
pub(crate) fn terminal_pair([rows, cols]: [u16; 2]) -> Result<(File, [OwnedFd; 3])> {
    let mut master = -1;
    let mut slave = -1;
    let size = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: both output slots are valid and no pathname buffer is requested.
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            &size,
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error()).context("allocating private exec terminal");
    }
    // SAFETY: openpty returned two fresh descriptors. This process is single
    // threaded. Set CLOEXEC before any future fork or executable launch.
    let (master, slave) = unsafe { (File::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    for fd in [master.as_raw_fd(), slave.as_raw_fd()] {
        ensure!(fd >= 3, "expected open standard descriptors");
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error()).context("setting terminal flags");
        }
    }
    Ok((master, [slave.try_clone()?, slave.try_clone()?, slave]))
}

pub(crate) fn resize_terminal(master: &File, [ws_row, ws_col]: [u16; 2]) -> io::Result<()> {
    let size = libc::winsize {
        ws_row,
        ws_col,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: the private master and initialized size live through ioctl.
    if unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ as _, &size) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn receive(client: &mut UnixStream, tty: bool) -> Result<(Options, [OwnedFd; 3])> {
    let deadline = Instant::now() + Duration::from_millis(250);
    let pipes = if tty {
        None
    } else {
        Some(receive_stdio(client)?)
    };
    // Bound the complete request even if a client writes one byte at a time.
    let mut read = |mut buf: &mut [u8]| -> Result<()> {
        while !buf.is_empty() {
            client.set_read_timeout(Some(
                deadline
                    .checked_duration_since(Instant::now())
                    .context("exec request timeout")?,
            ))?;
            let n = client.read(buf)?;
            ensure!(n > 0, "incomplete exec request");
            buf = &mut buf[n..];
        }
        Ok(())
    };
    let mut length = [0; 4];
    read(&mut length)?;
    let len = u32::from_be_bytes(length) as usize;
    ensure!(
        (1..=MAX_REQUEST).contains(&len),
        "invalid exec request size"
    );
    let mut body = vec![0u8; len];
    read(&mut body)?;
    let options: Options = serde_json::from_slice(&body)?;
    options.validate()?;
    let stdio = match (pipes, options.tty) {
        (Some(mut stdio), None) => {
            if !options.interactive {
                stdio[0] = File::open("/dev/null")?.into();
            }
            stdio
        }
        (None, Some(size)) => {
            let (master, stdio) = terminal_pair(size)?;
            send_fds(client, [master])?;
            stdio
        }
        _ => bail!("exec terminal request does not match transport"),
    };
    Ok((options, stdio))
}

// Once the command exits, descendants might still hold the pipes open.
// Deliver the bytes already queued at exit without waiting for EOF.
fn relay(mut client: UnixStream, mut output: [File; 2]) -> Result<i32> {
    let mut events = [
        client.as_raw_fd(),
        output[0].as_raw_fd(),
        output[1].as_raw_fd(),
    ]
    .map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    let mut buf = [0; 16 * 1024];
    loop {
        // SAFETY: events has precisely the number of entries supplied.
        if unsafe { libc::poll(events.as_mut_ptr(), events.len() as _, -1) } < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e.into());
        }
        let mut status = [0];
        let done = events[0].revents != 0;
        if done {
            client
                .read_exact(&mut status)
                .context("exec supervisor disconnected")?;
        }
        for (i, file) in output.iter_mut().enumerate() {
            let event = &mut events[i + 1];
            if event.fd < 0 || (!done && event.revents == 0) {
                continue;
            }
            let mut stdout = io::stdout();
            let mut stderr = io::stderr();
            let dest: &mut dyn Write = if i == 0 { &mut stdout } else { &mut stderr };
            if done {
                let mut queued = 0i32;
                // SAFETY: FIONREAD writes a single signed int for this pipe.
                if unsafe { libc::ioctl(event.fd, libc::FIONREAD as _, &mut queued) } < 0 {
                    return Err(io::Error::last_os_error().into());
                }
                io::copy(&mut file.take(queued as u64), dest)?;
            } else {
                let n = file.read(&mut buf)?;
                if n == 0 {
                    event.fd = -1;
                    continue;
                }
                dest.write_all(&buf[..n])?;
            }
            dest.flush()?;
        }
        if done {
            if status[0] == 125 {
                let mut message = String::new();
                client.take(4096).read_to_string(&mut message)?;
                if !message.is_empty() {
                    bail!("{message}");
                }
            }
            return Ok(i32::from(status[0]));
        }
    }
}

/// The supervisor reports one status byte, and a message if it could not
/// start the command.
fn finish_terminal(client: UnixStream, master: File, interactive: bool) -> Result<i32> {
    let code = terminal::relay(&client, master, interactive, None, || {
        let mut byte = [0];
        (&client)
            .read_exact(&mut byte)
            .context("exec supervisor disconnected")?;
        Ok(byte[0].into())
    })?;
    if code == 125 {
        let mut message = String::new();
        client.set_read_timeout(Some(Duration::from_secs(1)))?;
        client.take(4096).read_to_string(&mut message)?;
        if !message.is_empty() {
            bail!("{message}");
        }
    }
    Ok(code)
}

pub fn execute(base: &Path, project: Option<&str>, args: Vec<OsString>) -> Result<i32> {
    if matches!(args.as_slice(), [arg] if arg == "--help" || arg == "-h") {
        println!(
            "{}",
            if project.is_some() {
                COMPOSE_USAGE
            } else {
                USAGE
            }
        );
        return Ok(0);
    }
    let (name, options) = parse(args, project.is_some())?;
    let action = if options.tty.is_some() {
        ensure!(
            !options.interactive || io::stdin().is_terminal(),
            "interactive TTY exec requires a terminal on stdin. Use -i for piped input"
        );
        if options.interactive {
            terminal::check_foreground()?;
        }
        "exec-tty"
    } else {
        "exec"
    };
    let body = serde_json::to_vec(&options)?;
    ensure!(body.len() <= MAX_REQUEST, "exec request exceeds 64 KiB");
    let key = project.map_or_else(|| format!("run-{name}"), str::to_owned);
    let mut client = crate::supervisor::connect(base, &key)?;
    let timeout = Some(Duration::from_secs(10));
    client.set_read_timeout(timeout)?;
    client.set_write_timeout(timeout)?;
    writeln!(client, "{action} {name}")?;
    let mut response = [0];
    client
        .read_exact(&mut response)
        .context("exec refused by supervisor")?;
    if response[0] != 0 {
        let mut message = String::new();
        client.take(4096).read_to_string(&mut message)?;
        bail!("exec refused: {message}");
    }
    let request = |client: &mut UnixStream| -> Result<()> {
        client.write_all(&(body.len() as u32).to_be_bytes())?;
        client.write_all(&body)?;
        Ok(())
    };
    if options.tty.is_some() {
        request(&mut client)?;
        let [master] = receive_fds::<1>(&client)
            .context("cannot allocate terminal. Check host devpts and supervisor version")?;
        client.set_read_timeout(None)?;
        return finish_terminal(client, File::from(master), options.interactive);
    }
    let (stdin, mut input) = pipe()?;
    let (out, stdout) = pipe()?;
    let (err, stderr) = pipe()?;
    send_fds(&client, [stdin, stdout, stderr])?;
    request(&mut client)?;
    client.set_read_timeout(None)?;
    if options.interactive {
        // Only the CLI has a feeder thread. The client exits on command
        // completion even if its terminal is still blocked waiting for input.
        std::thread::Builder::new()
            .name("bolt-stdin".into())
            .spawn(move || {
                let _ = io::copy(&mut io::stdin().lock(), &mut input);
            })?;
    } else {
        drop(input);
    }
    relay(client, [out, err])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(args: &[&str], compose: bool) -> Result<Options> {
        Ok(parse(args.iter().map(OsString::from).collect(), compose)?.1)
    }

    #[test]
    fn arguments_are_literal_after_the_service() -> Result<()> {
        let opts = options(
            &[
                "-T",
                "-i",
                "-e",
                "A=",
                "--env=B=x=y",
                "--workdir=/",
                "--",
                "svc",
                "echo",
                "--env",
                "$HOME",
                "",
            ],
            true,
        )?;
        assert!(opts.interactive);
        assert_eq!(opts.argv, ["echo", "--env", "$HOME", ""]);
        assert_eq!(opts.env, ["A=", "B=x=y"]);
        assert_eq!(opts.cwd.as_deref(), Some("/"));
        for args in [
            &["-T", "svc", "echo"][..],
            &["--privileged=maybe", "svc", "echo"],
            &["-e", "HOME", "svc", "echo"],
            &["--env==bad", "svc", "echo"],
            &["-w", ".", "svc", "echo"],
            &["../svc", "echo"],
            &["svc"],
            &["svc", ""],
            &["svc", "echo", "\0"],
        ] {
            assert!(options(args, false).is_err(), "{args:?}");
        }
        assert!(options(&["--privileged", "svc", "echo"], true)?.privileged);
        for flag in ["-it", "-ti"] {
            let opts = options(&[flag, "app", "sh"], false)?;
            assert!(opts.interactive && opts.tty.is_some());
        }
        assert!(options(&["-t", "-T", "app", "sh"], true).is_err());
        assert!(options(&["-T", "-it", "app", "sh"], true).is_err());
        assert!(options(&["svc", &"x".repeat(MAX_REQUEST + 1)], false).is_err());
        Ok(())
    }

    #[test]
    fn transfers_only_private_close_on_exec_pipes() -> Result<()> {
        let (mut client, mut server) = UnixStream::pair()?;
        let (stdin, mut input) = pipe()?;
        let (mut out, stdout) = pipe()?;
        let (mut err, stderr) = pipe()?;
        let body = serde_json::to_vec(&options(&["-i", "svc", "cat"], false)?)?;
        send_fds(&client, [stdin, stdout, stderr])?;
        client.write_all(&(body.len() as u32).to_be_bytes())?;
        client.write_all(&body)?;
        let (request, fds) = receive(&mut server, false)?;
        assert_eq!(request.argv, ["cat"]);
        for fd in &fds {
            // SAFETY: check the flags of a live, owned descriptor.
            assert_eq!(
                unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) },
                libc::FD_CLOEXEC
            );
        }
        let [mut stdin, mut stdout, mut stderr] = fds.map(File::from);
        input.write_all(b"abc")?;
        let mut buf = [0; 3];
        stdin.read_exact(&mut buf)?;
        stdout.write_all(&buf)?;
        stderr.write_all(b"err")?;
        out.read_exact(&mut buf)?;
        assert_eq!(&buf, b"abc");
        err.read_exact(&mut buf)?;
        assert_eq!(&buf, b"err");
        Ok(())
    }

    #[test]
    fn reject_malformed_terminal_requests_before_changing_descriptors() -> Result<()> {
        let mut opts = options(&["-t", "app", "sh"], false)?;
        opts.tty = Some([0, 80]);
        assert!(opts.validate().is_err());
        let (mut client, mut server) = UnixStream::pair()?;
        let body = serde_json::to_vec(&options(&["app", "sh"], false)?)?;
        client.write_all(&(body.len() as u32).to_be_bytes())?;
        client.write_all(&body)?;
        assert!(receive(&mut server, true).is_err());

        let (input, _writer) = pipe()?;
        let copy = input.try_clone()?;
        assert!(finish_terminal(client, input, false).is_err());
        // SAFETY: a live duplicate observes any changes to the file status flags.
        assert_eq!(
            unsafe { libc::fcntl(copy.as_raw_fd(), libc::F_GETFL) } & libc::O_NONBLOCK,
            0
        );
        Ok(())
    }

    #[test]
    fn invalid_control_message_never_becomes_stdio() -> Result<()> {
        let (mut client, mut server) = UnixStream::pair()?;
        client.write_all(b"E")?;
        assert!(receive_stdio(&server).is_err());
        let (rx, tx) = pipe()?;
        send_fds(&client, [File::open("/dev/null")?, rx, tx])?;
        assert!(receive_stdio(&server).is_err());
        let (stdin, _) = pipe()?;
        let (_, stdout) = pipe()?;
        let (_, stderr) = pipe()?;
        send_fds(&client, [stdin, stdout, stderr])?;
        client.write_all(&u32::MAX.to_be_bytes())?;
        assert!(receive(&mut server, false).is_err());
        Ok(())
    }
}
