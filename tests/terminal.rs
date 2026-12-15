//! Live CLI pseudoterminals, with a second real PTY standing in for the user.
use std::{
    env,
    fs::{self, File},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{fs::DirBuilderExt, process::CommandExt},
    },
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(10);

struct Client(Child);
impl Client {
    fn wait(&mut self) -> Option<ExitStatus> {
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if let Some(status) = self.0.try_wait().unwrap() {
                return Some(status);
            }
            thread::sleep(Duration::from_millis(10));
        }
        None
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

struct Store(PathBuf);

impl Store {
    fn new(case: &str) -> Self {
        let path = env::temp_dir().join(format!("bolt-terminal-{case}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let store = Self(path);
        store.call(
            &["import", "demo", &env::var("BOLT_TEST_ROOTFS").unwrap()],
            0,
        );
        store
    }

    fn cli(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bolt"));
        cmd.current_dir(&self.0)
            .env("BOLT_HOME", self.0.join("store"))
            .stdin(Stdio::null());
        cmd
    }

    fn call(&self, args: &[&str], code: i32) -> (Vec<u8>, Vec<u8>) {
        // File capture lets a large terminal write finish even before wait.
        let out = self.0.join("stdout");
        let err = self.0.join("stderr");
        let mut client = Client(
            self.cli()
                .args(args)
                .stdout(File::create(&out).unwrap())
                .stderr(File::create(&err).unwrap())
                .spawn()
                .unwrap(),
        );
        let status = client
            .wait()
            .unwrap_or_else(|| panic!("timed out: {args:?}"));
        let stderr = fs::read(err).unwrap();
        assert_eq!(
            status.code(),
            Some(code),
            "{args:?}: {}",
            String::from_utf8_lossy(&stderr)
        );
        (fs::read(out).unwrap(), stderr)
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let args = if self.0.join("compose.yaml").is_file() {
            ["compose", "down"]
        } else {
            ["stop", "app"]
        };
        if let Ok(child) = self
            .cli()
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            let _ = Client(child).wait();
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
#[ignore = "requires Linux devpts, rootless namespaces and BOLT_TEST_ROOTFS"]
fn output_only_tty_merges_full_streams_and_preserves_exit_code() {
    let s = Store::new("output");
    s.call(&["run", "-d", "--name", "app", "demo", "sleep", "60"], 0);
    let script = r#"
        test -t 0 && test -t 1 && test -t 2 || exit 70
        test "$(stty size)" = "24 80" || exit 71
        printf out
        head -c 524288 /dev/zero
        printf err >&2
        head -c 524288 /dev/zero >&2
        printf done
        exit 23
    "#;
    let (bytes, err) = s.call(&["exec", "-t", "app", "sh", "-ec", script], 23);
    assert!(err.is_empty(), "terminal output leaked into stderr");
    let mut rest = bytes.as_slice();
    for marker in [b"out", b"err"] {
        rest = rest
            .strip_prefix(marker)
            .expect("missing or reordered stream");
        let (data, tail) = rest.split_at(524288);
        assert!(data.iter().all(|&b| b == 0));
        rest = tail;
    }
    assert_eq!(rest, b"done");
    // Interactive mode requires a terminal on stdin. Rejection must leave
    // the service running, and exec output must stay out of its logs.
    s.call(&["exec", "-it", "app", "true"], 125);
    s.call(&["exec", "app", "true"], 0);
    assert!(s.call(&["logs", "app"], 0).0.is_empty());
}

fn size(rows: u16, cols: u16) -> libc::winsize {
    libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

fn pty() -> (File, File) {
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: openpty initializes two owned descriptors on success. Both
    // original descriptors must be closed at exec, leaving only stdio.
    unsafe {
        assert_eq!(
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                &size(37, 101)
            ),
            0,
            "{}",
            io::Error::last_os_error()
        );
        let pair = (File::from_raw_fd(master), File::from_raw_fd(slave));
        for fd in [master, slave] {
            assert_eq!(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC), 0);
        }
        assert_eq!(libc::fcntl(master, libc::F_SETFL, libc::O_NONBLOCK), 0);
        pair
    }
}

fn attributes(slave: &File) -> libc::termios {
    // SAFETY: tcgetattr initializes the terminal settings for this open PTY.
    unsafe {
        let mut settings = std::mem::zeroed();
        assert_eq!(libc::tcgetattr(slave.as_raw_fd(), &mut settings), 0);
        settings
    }
}

fn read_until(master: &mut File, marker: &str) -> String {
    let deadline = Instant::now() + TIMEOUT;
    let mut output = String::new();
    let mut buf = [0; 1024];
    while !output.contains(marker) {
        assert!(
            Instant::now() < deadline && output.len() < 16384,
            "waiting for {marker:?}: {output:?}"
        );
        match master.read(&mut buf) {
            Ok(0) => panic!("terminal closed: {output:?}"),
            Ok(n) => output.push_str(&String::from_utf8_lossy(&buf[..n])),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10))
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
            Err(e) => panic!("{e}: {output:?}"),
        }
    }
    output
}

#[test]
#[ignore = "requires Linux devpts, rootless namespaces and BOLT_TEST_ROOTFS"]
fn compose_interactive_tty_forwards_input_and_resizes_then_restores_the_caller() {
    let s = Store::new("interactive");
    fs::write(
        s.0.join("compose.yaml"),
        "services: {app: {image: demo, command: [sleep, '60']}}\n",
    )
    .unwrap();
    s.call(&["compose", "up", "-d"], 0);
    let (mut master, slave) = pty();
    let before = attributes(&slave);
    let script = r#"
        stty -echo
        echo "ready $(stty size)"
        IFS= read -r value
        printf 'received <%s>\n' "$value"
        for i in $(seq 1 80); do
            if test "$(stty size)" = "42 113"; then echo resized; exit 37; fi
            sleep .05
        done
        exit 72
    "#;
    let mut cmd = s.cli();
    cmd.args(["compose", "exec", "-it", "app", "sh", "-ec", script])
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(slave.try_clone().unwrap());
    // SAFETY: only async-signal-safe syscalls in the fresh child. Make the
    // outer PTY its controlling terminal so the kernel delivers SIGWINCH.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut client = Client(cmd.spawn().unwrap());
    read_until(&mut master, "ready 37 101");
    assert_eq!(attributes(&slave).c_lflag & (libc::ICANON | libc::ECHO), 0);
    // SAFETY: TIOCSWINSZ reads this live winsize on the test PTY.
    assert_eq!(
        unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ as _, &size(42, 113)) },
        0
    );
    master.write_all(b"two words\r").unwrap();
    let output = read_until(&mut master, "resized");
    assert!(output.contains("received <two words>"), "{output:?}");
    assert_eq!(
        client.wait().expect("terminal client hung").code(),
        Some(37)
    );
    let after = attributes(&slave);
    assert_eq!(after.c_iflag, before.c_iflag);
    assert_eq!(after.c_oflag, before.c_oflag);
    assert_eq!(after.c_lflag, before.c_lflag);
    assert_eq!(after.c_cflag, before.c_cflag);
    assert_eq!(after.c_cc, before.c_cc);

    s.call(
        &["compose", "exec", "-t", "app", "sh", "-ec", "test -t 0"],
        0,
    );
    let (out, err) = s.call(
        &[
            "compose",
            "exec",
            "-T",
            "app",
            "sh",
            "-ec",
            "test ! -t 0; echo one; echo two >&2",
        ],
        0,
    );
    assert_eq!(out, b"one\n");
    assert_eq!(err, b"two\n");
    s.call(&["compose", "down"], 0);
}

#[test]
#[ignore = "requires Linux devpts, rootless namespaces and BOLT_TEST_ROOTFS"]
fn interrupted_interactive_exec_restores_input_and_releases_the_session() {
    let s = Store::new("signal");
    s.call(&["run", "-d", "--name", "app", "demo", "sleep", "60"], 0);
    let (mut master, slave) = pty();
    let before = attributes(&slave);
    let mut client = Client(
        s.cli()
            .args([
                "exec",
                "-it",
                "app",
                "sh",
                "-ec",
                "echo ready; exec sleep 60",
            ])
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave.try_clone().unwrap())
            .spawn()
            .unwrap(),
    );
    read_until(&mut master, "ready");
    assert_eq!(attributes(&slave).c_lflag & (libc::ICANON | libc::ECHO), 0);
    // SAFETY: the test retains its unreaped child until wait below.
    assert_eq!(
        unsafe { libc::kill(client.0.id() as i32, libc::SIGTERM) },
        0
    );
    assert_eq!(
        client.wait().expect("terminal client hung").code(),
        Some(128 + libc::SIGTERM)
    );
    let after = attributes(&slave);
    assert_eq!(after.c_iflag, before.c_iflag);
    assert_eq!(after.c_oflag, before.c_oflag);
    assert_eq!(after.c_lflag, before.c_lflag);
    assert_eq!(after.c_cc, before.c_cc);
    s.call(&["exec", "app", "true"], 0);
}
