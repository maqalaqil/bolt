//! One server per store, started by whichever command needs it first.
#![cfg(target_os = "linux")]
use std::{
    env, fs,
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{symlink, PermissionsExt},
            net::{UnixListener, UnixStream},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(15);

struct Store(PathBuf);

impl Store {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("bolt-daemon-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn bolt(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bolt"));
        command.env("BOLT_HOME", &self.0).args(args);
        command.stdin(Stdio::null());
        command
    }

    fn socket(&self) -> PathBuf {
        self.0.join("run/bolt.sock")
    }

    /// Ask for the socket and return the process that serves it.
    fn server(&self) -> i32 {
        let output = self.bolt(&["socket"]).output().unwrap();
        assert_eq!(text(&output), format!("{}\n", self.socket().display()));
        peer(&self.socket())
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        if let Ok(stream) = UnixStream::connect(self.socket()) {
            let pid = credentials(&stream);
            signal(pid, libc::SIGTERM);
            await_exit(pid);
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn text(output: &Output) -> String {
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{error}");
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn credentials(stream: &UnixStream) -> i32 {
    // SAFETY: a live socket and an output value of the announced size.
    unsafe {
        let mut found: libc::ucred = std::mem::zeroed();
        let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let target = (&raw mut found).cast();
        let (level, name) = (libc::SOL_SOCKET, libc::SO_PEERCRED);
        let result = libc::getsockopt(stream.as_raw_fd(), level, name, target, &mut size);
        assert_eq!(result, 0);
        found.pid
    }
}

/// Make sure that the server answers, and return its process ID.
fn peer(socket: &Path) -> i32 {
    let mut stream = UnixStream::connect(socket).unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    stream
        .write_all(b"GET /_ping HTTP/1.1\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 200 OK"), "{reply}");
    credentials(&stream)
}

fn signal(pid: i32, signal: i32) {
    // SAFETY: plain integers. Only servers of these tests are signalled.
    assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
}

fn running(pid: i32) -> bool {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    !stat.is_empty() && !stat.contains(") Z ")
}

fn await_exit(pid: i32) {
    let deadline = Instant::now() + TIMEOUT;
    while running(pid) {
        assert!(Instant::now() < deadline, "the server did not stop");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "requires Linux user namespaces"]
fn commands_that_arrive_together_share_one_server() {
    let store = Store::new("together");
    let commands: Vec<Child> = (0..8)
        .map(|_| {
            let mut command = store.bolt(&["socket"]);
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
            command.spawn().unwrap()
        })
        .collect();
    for command in commands {
        text(&command.wait_with_output().unwrap());
    }
    let pid = store.server();
    assert_eq!(store.server(), pid);
    let mode = fs::metadata(store.socket()).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let log = fs::read_to_string(store.0.join("run/server.log")).unwrap();
    assert!(!log.contains("another server"), "{log}");
    // It has its own session and keeps no directory busy.
    // SAFETY: an integer argument.
    assert_eq!(unsafe { libc::getsid(pid) }, pid);
    assert_eq!(
        fs::read_link(format!("/proc/{pid}/cwd")).unwrap(),
        Path::new("/")
    );
}

#[test]
#[ignore = "requires Linux user namespaces"]
fn a_stopped_or_killed_server_is_replaced() {
    let store = Store::new("replaced");
    let first = store.server();
    signal(first, libc::SIGKILL);
    await_exit(first);
    assert!(store.socket().exists(), "a killed server leaves its socket");
    let second = store.server();
    assert_ne!(first, second);
    // Without waiting, so that the old server may still be stopping.
    signal(second, libc::SIGTERM);
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let output = store.bolt(&["socket"]).output().unwrap();
        text(&output);
        if !running(second) {
            break;
        }
        assert!(Instant::now() < deadline);
    }
    assert_ne!(store.server(), second);
}

#[test]
#[ignore = "requires Linux user namespaces"]
fn a_store_can_have_a_long_path() {
    let outer = Store::new("long");
    let base = outer.0.join("x".repeat(120));
    fs::create_dir(&base).unwrap();
    for _ in 0..2 {
        let mut command = outer.bolt(&["socket"]);
        text(&command.env("BOLT_HOME", &base).output().unwrap());
        let directory = fs::File::open(base.join("run")).unwrap();
        let short = format!("/proc/self/fd/{}/bolt.sock", directory.as_raw_fd());
        let pid = peer(Path::new(&short));
        signal(pid, libc::SIGKILL);
        await_exit(pid);
    }
}

#[test]
#[ignore = "requires Linux user namespaces"]
fn a_server_with_another_socket_is_found() {
    let store = Store::new("elsewhere");
    let other = store.0.join("other.sock");
    let mut server = store.bolt(&["serve", "--socket", other.to_str().unwrap()]);
    let mut server = server.spawn().unwrap();
    let pid = store.server();
    assert_eq!(pid, server.id() as i32);
    assert_eq!(fs::read_link(store.socket()).unwrap(), other);
    let second = store.bolt(&["serve"]).output().unwrap();
    assert!(!second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("another server already uses"));
    assert_eq!(peer(&other), pid, "the first server keeps its socket");
    signal(pid, libc::SIGTERM);
    assert!(server.wait().unwrap().success());
    assert!(fs::symlink_metadata(store.socket()).is_err() && !other.exists());
}

/// Start a server in the foreground and wait until it answers or ends.
fn serve(store: &Store, socket: &Path) -> Child {
    let mut command = store.bolt(&["serve", "--socket", socket.to_str().unwrap()]);
    command.stderr(Stdio::piped()).spawn().unwrap()
}

/// Wait until this server answers on the socket. Say why it ended otherwise.
fn answers(server: &mut Child, socket: &Path) -> Result<(), String> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if server.try_wait().unwrap().is_some() {
            let mut error = String::new();
            let stderr = server.stderr.as_mut().unwrap();
            stderr.read_to_string(&mut error).unwrap();
            return Err(error);
        }
        if UnixStream::connect(socket).is_ok_and(|s| credentials(&s) == server.id() as i32) {
            return Ok(());
        }
        assert!(
            Instant::now() < deadline,
            "the server neither runs nor ends"
        );
        thread::sleep(Duration::from_millis(2));
    }
}

fn end(mut server: Child) {
    signal(server.id() as i32, libc::SIGTERM);
    assert!(server.wait().unwrap().success());
}

#[test]
#[ignore = "requires Linux user namespaces"]
fn a_killed_server_never_blocks_its_socket() {
    let store = Store::new("killed");
    let other = store.0.join("other.sock");
    for _ in 0..3 {
        let mut server = serve(&store, &other);
        answers(&mut server, &other).unwrap();
        server.kill().unwrap();
        server.wait().unwrap();
        assert!(other.exists(), "a killed server leaves its socket");
    }
    // Its link at the default path does not stop the default server either.
    assert!(fs::symlink_metadata(store.socket()).unwrap().is_symlink());
    store.server();
    assert!(!fs::symlink_metadata(store.socket()).unwrap().is_symlink());
}

#[test]
#[ignore = "requires Linux user namespaces"]
fn one_of_several_servers_gets_an_old_socket() {
    let shared = Store::new("race");
    let socket = shared.0.join("shared.sock");
    let stores: Vec<Store> = (0..4).map(|i| Store::new(&format!("race-{i}"))).collect();
    for round in 0..10 {
        let mut servers: Vec<Child> = stores.iter().map(|store| serve(store, &socket)).collect();
        let results: Vec<_> = servers.iter_mut().map(|s| answers(s, &socket)).collect();
        let winners = results.iter().filter(|result| result.is_ok()).count();
        assert_eq!(winners, 1, "round {round}: {results:?}");
        for error in results.iter().filter_map(|result| result.as_ref().err()) {
            assert!(error.contains("another server already listens"), "{error}");
        }
        let index = results.iter().position(Result::is_ok).unwrap();
        assert_eq!(peer(&socket), servers[index].id() as i32);
        servers[index].kill().unwrap();
        servers[index].wait().unwrap();
        assert!(socket.exists(), "the next round needs an old socket");
    }
}

#[test]
#[ignore = "requires Linux user namespaces"]
fn only_abandoned_sockets_are_replaced() {
    let (store, second) = (Store::new("kept"), Store::new("kept-second"));
    let socket = store.0.join("live.sock");
    let mut server = serve(&store, &socket);
    answers(&mut server, &socket).unwrap();
    let error = answers(&mut serve(&second, &socket), &socket).unwrap_err();
    assert!(error.contains("another server already listens"), "{error}");
    assert_eq!(peer(&socket), server.id() as i32);
    // A link to an abandoned socket, and a file, belong to somebody else.
    let abandoned = store.0.join("abandoned.sock");
    drop(UnixListener::bind(&abandoned).unwrap());
    let (link, file) = (store.0.join("link.sock"), store.0.join("file.sock"));
    symlink(&abandoned, &link).unwrap();
    fs::write(&file, "data").unwrap();
    for path in [&link, &file] {
        let error = answers(&mut serve(&second, path), path).unwrap_err();
        assert!(error.contains("path must be unused"), "{error}");
    }
    assert_eq!(fs::read_link(&link).unwrap(), abandoned);
    assert_eq!(fs::read_to_string(&file).unwrap(), "data");
    let mut replacing = serve(&second, &abandoned);
    answers(&mut replacing, &abandoned).unwrap();
    end(replacing);
    assert!(!abandoned.exists());
    end(server);
}

#[test]
#[ignore = "requires Linux user namespaces"]
fn the_caller_gets_its_files_and_errors_back() {
    let store = Store::new("caller");
    let (mut reader, writer) = UnixStream::pair().unwrap();
    let mut command = store.bolt(&["socket"]);
    let fd = writer.as_raw_fd();
    // SAFETY: async-signal-safe, and the descriptor is open until the end.
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    text(&command.output().unwrap());
    drop(writer);
    reader.set_read_timeout(Some(TIMEOUT)).unwrap();
    let end = reader.read(&mut [0]);
    assert_eq!(end.unwrap(), 0, "the server keeps files of its caller");

    let broken = Store::new("broken");
    fs::write(broken.0.join("containers"), "").unwrap();
    let output = broken.bolt(&["socket"]).output().unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && error.contains("container records"),
        "{error}"
    );
    fs::set_permissions(broken.0.join("run"), fs::Permissions::from_mode(0o777)).unwrap();
    let output = broken.bolt(&["socket"]).output().unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("write access"), "{error}");
}

#[test]
#[ignore = "requires Linux user namespaces"]
fn container_commands_start_the_server() {
    let store = Store::new("commands");
    let output = store.bolt(&["rm", "missing"]).output().unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.code() == Some(1) && error.contains("404"),
        "{error}"
    );
    let first = peer(&store.socket());
    let output = store.bolt(&["container", "prune", "-f"]).output().unwrap();
    text(&output);
    assert_eq!(peer(&store.socket()), first);
}
