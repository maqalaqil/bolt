//! The client forwards bytes over private pipes. Only the control connection
//! carries the request, its three pipe ends, and the command's exit status.
//! The supervisor never pumps application data or waits for a slow terminal.
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    mem::size_of,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::net::UnixStream,
    },
    path::Path,
    time::{Duration, Instant},
};

const MAX_REQUEST: usize = 64 * 1024;
const USAGE: &str = "usage: bolt exec [-i] [-e NAME=VALUE] [-w /dir] NAME PROGRAM [args...]";
const COMPOSE_USAGE: &str =
    "usage: bolt compose exec [-T] [-i] [-e NAME=VALUE] [-w /dir] SERVICE PROGRAM [args...]";

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Options {
    pub argv: Vec<String>,
    pub env: Vec<String>,
    pub cwd: Option<String>,
    pub interactive: bool,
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
    let name = loop {
        let arg = args.next().context(usage)?;
        match arg.as_str() {
            "-i" | "--interactive" => options.interactive = true,
            "-T" | "--no-TTY" if compose => {}
            "-e" | "--env" => options.env.push(args.next().context("missing NAME=VALUE")?),
            "-w" | "--workdir" => options.cwd = Some(args.next().context("missing workdir")?),
            _ if arg.starts_with("--env=") => options.env.push(arg[6..].into()),
            _ if arg.starts_with("--workdir=") => options.cwd = Some(arg[10..].into()),
            "--" => break args.next().context(usage)?,
            _ if arg.starts_with('-') => bail!("unsupported exec option {arg:?}. {usage}"),
            _ => break arg,
        }
    };
    crate::mounts::validate_name(&name).context("invalid exec target")?;
    options.argv = args.collect();
    options.validate()?;
    Ok((name, options))
}

fn pipe() -> io::Result<(File, File)> {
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

fn send_stdio(client: &UnixStream, stdio: [File; 3]) -> Result<()> {
    let fds = stdio.each_ref().map(AsRawFd::as_raw_fd);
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
        msg.msg_controllen = SPACE as _;
        msg.msg_iov = &mut data;
        msg.msg_iovlen = 1;
        let header = libc::CMSG_FIRSTHDR(&msg);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(RIGHTS_BYTES) as _;
        std::ptr::copy_nonoverlapping(
            fds.as_ptr().cast(),
            libc::CMSG_DATA(header),
            RIGHTS_BYTES as usize,
        );
        if libc::sendmsg(client.as_raw_fd(), &msg, libc::MSG_NOSIGNAL) != 1 {
            return Err(io::Error::last_os_error()).context("sending exec pipes");
        }
    }
    Ok(())
}

fn receive_stdio(client: &UnixStream) -> Result<[OwnedFd; 3]> {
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
            return Err(io::Error::last_os_error()).context("receiving exec pipes");
        }
        let header = libc::CMSG_FIRSTHDR(&msg);
        ensure!(
            !header.is_null()
                && (*header).cmsg_level == libc::SOL_SOCKET
                && (*header).cmsg_type == libc::SCM_RIGHTS,
            "missing exec pipes"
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
                && len == libc::CMSG_LEN(RIGHTS_BYTES) as usize,
            "expected exactly three exec pipes"
        );
    }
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
    fds.try_into()
        .map_err(|_| anyhow::anyhow!("invalid exec descriptor count"))
}

pub fn receive(client: &mut UnixStream) -> Result<(Options, [OwnedFd; 3])> {
    let deadline = Instant::now() + Duration::from_millis(250);
    let mut stdio = receive_stdio(client)?;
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
    if !options.interactive {
        stdio[0] = File::open("/dev/null")?.into();
    }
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
    let body = serde_json::to_vec(&options)?;
    ensure!(body.len() <= MAX_REQUEST, "exec request exceeds 64 KiB");
    let key = project.map_or_else(|| format!("run-{name}"), str::to_owned);
    let (stdin, mut input) = pipe()?;
    let (out, stdout) = pipe()?;
    let (err, stderr) = pipe()?;
    let mut client = crate::supervisor::connect(base, &key)?;
    let timeout = Some(Duration::from_secs(10));
    client.set_read_timeout(timeout)?;
    client.set_write_timeout(timeout)?;
    writeln!(client, "exec {name}")?;
    let mut response = [0];
    client
        .read_exact(&mut response)
        .context("exec refused by supervisor")?;
    if response[0] != 0 {
        let mut message = String::new();
        client.take(4096).read_to_string(&mut message)?;
        bail!("exec refused: {message}");
    }
    send_stdio(&client, [stdin, stdout, stderr])?;
    client.write_all(&(body.len() as u32).to_be_bytes())?;
    client.write_all(&body)?;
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
            &["-t", "svc", "echo"],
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
        send_stdio(&client, [stdin, stdout, stderr])?;
        client.write_all(&(body.len() as u32).to_be_bytes())?;
        client.write_all(&body)?;
        let (request, fds) = receive(&mut server)?;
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
    fn invalid_control_message_never_becomes_stdio() -> Result<()> {
        let (mut client, mut server) = UnixStream::pair()?;
        client.write_all(b"E")?;
        assert!(receive_stdio(&server).is_err());
        let (rx, tx) = pipe()?;
        send_stdio(&client, [File::open("/dev/null")?, rx, tx])?;
        assert!(receive_stdio(&server).is_err());
        let (stdin, _) = pipe()?;
        let (_, stdout) = pipe()?;
        let (_, stderr) = pipe()?;
        send_stdio(&client, [stdin, stdout, stderr])?;
        client.write_all(&u32::MAX.to_be_bytes())?;
        assert!(receive(&mut server).is_err());
        Ok(())
    }
}
