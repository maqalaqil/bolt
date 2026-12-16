//! A failed API relay must stop only the job for which it held listeners.
use super::{
    ports::{publish, wait_for_response},
    Server,
};
use std::{
    env, fs,
    net::TcpStream,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};

// Invoke only after one published job has answered and before starting any
// others. Its PID 1 and relay are the only two direct daemon children.
fn relay_handle(server: &Server, payload: u32) -> OwnedFd {
    let parent = server.process.id();
    let children = || {
        fs::read_to_string(format!("/proc/{parent}/task/{parent}/children"))
            .expect("Linux procfs child enumeration")
            .split_whitespace()
            .filter(|pid| !super::server_helper(pid))
            .map(|word| word.parse::<u32>().unwrap())
            .collect::<Vec<_>>()
    };
    let before = children();
    assert_eq!(before.len(), 2, "unexpected daemon children {before:?}");
    assert!(payload > 1 && before.contains(&payload));
    let relay = *before.iter().find(|&&pid| pid != payload).unwrap();
    // SAFETY: open a new pidfd, then recheck direct ownership while pinned.
    // A recycling PID can never redirect the later signal to another process.
    let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, relay, 0u32) } as i32;
    assert!(raw >= 0, "{}", std::io::Error::last_os_error());
    let handle = unsafe { OwnedFd::from_raw_fd(raw) };
    assert!(children().contains(&relay));
    handle
}

#[test]
#[ignore = "requires Linux rootless networking, Docker CLI, pidfds and BOLT_TEST_ROOTFS"]
fn unexpected_relay_exit_is_scoped_to_one_published_container() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let mut server = Server::with_demo("relay-exit");
    let first = publish(&server, "first", "127.0.0.1::8080");
    let inspect = server.call("GET", "/containers/first/json", 200);
    let payload = inspect["State"]["Pid"]
        .as_u64()
        .unwrap()
        .try_into()
        .unwrap();
    let helper = relay_handle(&server, payload);
    let second = publish(&server, "second", "127.0.0.1::8080");
    // SAFETY: this is the pinned handle of our own test's first relay.
    let result = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            helper.as_raw_fd(),
            libc::SIGKILL,
            std::ptr::null::<libc::siginfo_t>(),
            0u32,
        )
    };
    assert_eq!(result, 0, "{}", std::io::Error::last_os_error());
    assert_eq!(
        server.call("POST", "/containers/first/wait", 200)["StatusCode"],
        137
    );
    assert!(TcpStream::connect(first).is_err());
    wait_for_response(second, "second");
    assert_eq!(
        server.call("GET", "/containers/second/json", 200)["State"]["Running"],
        true
    );
    let again = publish(&server, "again", &format!("{first}:8080"));
    assert_eq!(first, again);
    server.shutdown();
}
