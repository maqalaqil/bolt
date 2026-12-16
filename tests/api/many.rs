//! More containers than the server had descriptors for when it started.
use super::*;
use std::os::unix::process::CommandExt;

const FILES: u64 = 256;
const RUNNING: usize = 120;
const EXITED: usize = 180;

fn limited(base: &std::path::Path) -> Child {
    let mut command = Command::new(env!("CARGO_BIN_EXE_bolt"));
    command
        .env("BOLT_HOME", base)
        .env_remove("BOLT_CGROUP_PARENT")
        .args(["serve", "--socket"])
        .arg(base.join("api.sock"))
        .stdin(Stdio::null());
    // SAFETY: both calls are async-signal-safe and use only the stack.
    unsafe {
        command.pre_exec(|| {
            let mut limit: libc::rlimit = std::mem::zeroed();
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            limit.rlim_cur = FILES as _;
            if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn().unwrap()
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn hundreds_of_containers_run_and_stay_in_one_server() {
    let mut server = Server::with_demo("many");
    server.shutdown();
    server.process = limited(&server.base);
    server.await_socket();
    let running = (0..RUNNING)
        .map(|_| server.launch(&["/bin/sleep", "300"]))
        .collect::<Vec<_>>();
    for job in &running {
        let state = server.call("GET", &format!("{job}/json"), 200)["State"].clone();
        assert_eq!(state["Running"], true);
    }
    let held = fs::read_dir(format!("/proc/{}/fd", server.process.id()));
    let held = held.unwrap().count() as u64;
    assert!(held > FILES, "only {held} descriptors are in use");

    // Containers and exec sessions get the limit that the server started with.
    let job = server.launch(&["sh", "-c", "ulimit -n; exec sleep 300"]);
    let expected = format!("{FILES}\n").into_bytes();
    let deadline = Instant::now() + TIMEOUT;
    while server.logs(&job, "stdout=1", false)[0] != expected {
        assert!(Instant::now() < deadline, "unexpected limit in a container");
        thread::sleep(Duration::from_millis(5));
    }
    let check = format!("test $(ulimit -n) = {FILES}");
    let exec = server.exec_create(&job, json!({"Cmd":["sh","-c",check]}));
    let start = server.request("POST", &format!("{exec}/start"), r#"{"Detach":true}"#);
    read_reply(start, 200);
    loop {
        let state = server.call("GET", &format!("{exec}/json"), 200);
        if state["Running"] == false {
            assert_eq!(state["ExitCode"], 0);
            break;
        }
        assert!(Instant::now() < deadline, "the exec session did not end");
        thread::sleep(Duration::from_millis(5));
    }

    for _ in 0..EXITED {
        let job = server.launch(&["/bin/true"]);
        server.call("POST", &format!("{job}/wait"), 200);
    }
    let all = server.call("GET", "/containers/json?all=1", 200);
    assert_eq!(all.as_array().unwrap().len(), RUNNING + 1 + EXITED);
    server.shutdown();

    // The next server finds all of them.
    server.process = limited(&server.base);
    server.await_socket();
    let all = server.call("GET", "/containers/json?all=1", 200);
    assert_eq!(all.as_array().unwrap().len(), RUNNING + 1 + EXITED);
    server.shutdown();
}
