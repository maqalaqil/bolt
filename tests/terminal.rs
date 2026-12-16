//! Live CLI pseudoterminals, with a second real PTY standing in for the user.
#[path = "common/tty.rs"]
mod tty;
use std::{
    env,
    fs::{self, File},
    io::Write,
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    process::{Command, Stdio},
};
use tty::{attributes, pty, read_until, resize, Client};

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
    cmd.args(["compose", "exec", "-it", "app", "sh", "-ec", script]);
    let mut client = Client::interactive(&mut cmd, &slave);
    read_until(&mut master, "ready 37 101");
    assert_eq!(attributes(&slave).c_lflag & (libc::ICANON | libc::ECHO), 0);
    resize(&master, 42, 113);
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
    s.call(&["compose", "down", "-t", "1"], 0);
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

#[test]
#[ignore = "requires Linux devpts, rootless namespaces and BOLT_TEST_ROOTFS"]
fn a_foreground_job_gets_its_own_terminal() {
    let s = Store::new("foreground");
    let (mut master, slave) = pty();
    let before = attributes(&slave);
    let script = r#"
        test -t 0 && test -t 1 && test -t 2
        stty -echo
        echo "ready $(stty size </dev/tty) $TERM"
        trap 'echo interrupted' INT
        IFS= read -r value || true
        IFS= read -r value
        printf 'received <%s>\n' "$value"
        exit 37
    "#;
    let mut cmd = s.cli();
    cmd.args(["run", "-it", "demo", "sh", "-c", script]);
    let mut client = Client::interactive(&mut cmd, &slave);
    read_until(&mut master, "ready 37 101 xterm");
    assert_eq!(attributes(&slave).c_lflag & (libc::ICANON | libc::ECHO), 0);
    // Ctrl-C is for the job, and Bolt keeps running.
    master.write_all(b"\x03").unwrap();
    read_until(&mut master, "interrupted");
    master.write_all(b"two words\r").unwrap();
    read_until(&mut master, "received <two words>");
    let status = client.wait().expect("foreground job hung");
    assert_eq!(status.code(), Some(37));
    let after = attributes(&slave);
    assert_eq!(after.c_lflag, before.c_lflag);
    assert_eq!(after.c_oflag, before.c_oflag);

    // Ctrl-C also ends a program that does not handle it. A shell would not
    // do, because `sh -c` catches SIGINT until it executes another program.
    let mut cmd = s.cli();
    cmd.args(["run", "demo", "cat", "/etc/os-release", "-"]);
    let mut client = Client::interactive(&mut cmd, &slave);
    read_until(&mut master, "Alpine Linux");
    master.write_all(b"\x03").unwrap();
    let status = client.wait().expect("foreground job ignored Ctrl-C");
    assert_eq!(status.code(), Some(128 + libc::SIGINT));

    // Scripts notice that the terminal they ask for does not exist.
    let (_, error) = s.call(&["run", "-it", "demo", "true"], 125);
    assert!(String::from_utf8_lossy(&error).contains("-t needs a terminal"));
    s.call(&["run", "-i", "demo", "true"], 0);

    // A redirected stream stays separate from the terminal.
    let (out, err) = (s.0.join("own-out"), s.0.join("own-err"));
    let run = |script: &str, piped: bool| {
        let mut cmd = s.cli();
        cmd.args(["run", "demo", "sh", "-c", script]);
        // Client::interactive replaces all three streams, so redirect here.
        let redirect = if piped { &out } else { &err };
        let mut shell = Command::new("sh");
        shell
            .args([
                "-c",
                r#"f=$1; n=$2; shift 2; eval "exec \"\$@\" $n>\"\$f\"""#,
            ])
            .arg("sh")
            .arg(redirect)
            .arg(if piped { "1" } else { "2" })
            .arg(cmd.get_program())
            .args(cmd.get_args())
            .env("BOLT_HOME", s.0.join("store"));
        let mut client = Client::interactive(&mut shell, &slave);
        assert!(client.wait().expect("foreground job hung").success());
        fs::read_to_string(redirect).unwrap()
    };
    assert_eq!(run("echo plain", true), "plain\n");
    assert_eq!(run("test -t 1 && echo problem >&2", false), "problem\n");
}
