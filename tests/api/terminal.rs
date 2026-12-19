//! Docker exec sessions use one raw, bidirectional stream per private terminal.
use super::{docker_command, read_reply, tty, Server};
use serde_json::json;
use std::{
    fs::{self, File},
    io::{Read, Write},
    process::Stdio,
    thread,
    time::Duration,
};

#[test]
#[ignore = "requires Linux devpts, rootless namespaces and BOLT_TEST_ROOTFS"]
fn tty_exec_is_raw_resizable_and_scoped_to_its_owner() {
    let mut server = Server::with_demo("exec-terminal");
    let owner = server.launch(&["sleep", "60"]);
    let id = server.exec_create(
        &owner,
        json!({
            "Cmd":["sh", "-ec", r#"
                test -t 0 && test -t 1 && test -t 2 || exit 70
                stty -echo
                echo "ready $(stty size)" > /dev/tty
                IFS= read -r message
                printf '%s %s' "$message" "$(stty size)" >&2
                exit 23
            "#],
            "AttachStdin":true, "AttachStdout":true, "AttachStderr":true,
            "Tty":true, "ConsoleSize":[33, 99]
        }),
    );
    let inspect = format!("{id}/json");
    let resize = format!("{id}/resize?h=49&w=133");
    let start = format!("{id}/start");
    assert_eq!(
        server.call("GET", &inspect, 200)["ProcessConfig"]["tty"],
        true
    );
    server.call("POST", &resize, 409);
    for bad in [
        r#"{"Tty":false}"#,
        r#"{"Tty":true,"ConsoleSize":[1,0]}"#,
        r#"{"Tty":true,"ConsoleSize":[99,65536]}"#,
        r#"{"Tty":true,"Detach":true}"#,
    ] {
        read_reply(server.request("POST", &start, bad), 400);
    }
    let mut stream = server.upgrade(&start, r#"{"Tty":true,"ConsoleSize":[42,111]}"#, 101);
    let mut ready = [0; b"ready 42 111\r\n".len()];
    stream.read_exact(&mut ready).unwrap();
    assert_eq!(&ready, b"ready 42 111\r\n");
    server.call("POST", &format!("{id}/resize?h=0&w=120"), 400);
    server.call("POST", &resize, 200);
    stream.write_all(b"two words\r").unwrap();
    let mut rest = String::new();
    stream.read_to_string(&mut rest).unwrap();
    assert_eq!(rest, "two words 49 133");
    assert_eq!(server.exec_wait(&id)["ExitCode"], 23);
    server.call("POST", &resize, 409);

    // A dropped connection must reap its foreground command, not the owner.
    let blocked = server.exec_create(
        &owner,
        json!({"Cmd":["sleep","60"],"AttachStdout":true,"Tty":true}),
    );
    drop(server.upgrade(&format!("{blocked}/start"), r#"{"Tty":true}"#, 101));
    assert!(server.exec_wait(&blocked)["ExitCode"].as_i64().unwrap() > 0);
    // The Python SDK starts with Tty false unless told otherwise. As in
    // Docker, the command keeps its terminal and the output gets frames.
    let framed = server.exec_create(
        &owner,
        json!({"Cmd":["echo","hi"],"AttachStdout":true,"Tty":true}),
    );
    let mut reply = Vec::new();
    server
        .request("POST", &format!("{framed}/start"), r#"{"Tty":false}"#)
        .read_to_end(&mut reply)
        .unwrap();
    let split = reply.windows(4).position(|s| s == b"\r\n\r\n").unwrap();
    let header = std::str::from_utf8(&reply[..split]).unwrap();
    assert!(header.starts_with("HTTP/1.1 200 "), "{header}");
    assert!(
        header.contains("application/vnd.docker.multiplexed-stream"),
        "{header}"
    );
    // The terminal can deliver the line ending in a separate read.
    let [stdout, stderr] = super::demux(&reply[split + 4..]);
    assert_eq!(stdout, b"hi\r\n");
    assert!(stderr.is_empty());
    assert_eq!(server.exec_wait(&framed)["ExitCode"], 0);
    assert_eq!(
        server.call("GET", &format!("{owner}/json"), 200)["State"]["Running"],
        true
    );
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, Linux devpts, rootless namespaces and BOLT_TEST_ROOTFS"]
fn docker_exec_tty_forwards_output_input_and_resize() {
    let mut server = Server::with_demo("exec-docker-tty");
    let Some(mut output) = docker_command(&server, &[]) else {
        return;
    };
    let owner = server.launch(&["sleep", "60"]);
    // Fence namespace entry before invoking the external client.
    server.exec_create(&owner, json!({"Cmd":["true"]}));
    let id = owner.rsplit('/').next().unwrap();
    let stdout = server.base.join("terminal.out");
    let stderr = server.base.join("terminal.err");
    output
        .args([
            "exec",
            "-t",
            id,
            "sh",
            "-ec",
            r#"
        test -t 0 && test -t 1 && test -t 2 || exit 70
        printf out
        head -c 1048576 /dev/zero
        printf end >&2
        exit 17
    "#,
        ])
        .stdin(Stdio::null())
        .stdout(File::create(&stdout).unwrap())
        .stderr(File::create(&stderr).unwrap());
    let mut client = tty::Client(output.spawn().unwrap());
    let code = client.wait().expect("output-only terminal stalled").code();
    let errors = fs::read_to_string(stderr).unwrap();
    assert_eq!(code, Some(17), "{errors}");
    assert!(errors.is_empty(), "{errors}");
    let data = fs::read(stdout).unwrap();
    assert_eq!(data.len(), 1_048_576 + 6);
    assert!(data.starts_with(b"out") && data.ends_with(b"end"));
    assert!(data[3..data.len() - 3].iter().all(|&b| b == 0));

    let script = r#"
        stty -echo
        for i in $(seq 1 80); do
            test "$(stty size)" = "37 101" && break
            sleep .05
        done
        echo "ready $(stty size)" > /dev/tty
        IFS= read -r value
        echo "input <$value>"
        for i in $(seq 1 80); do
            if test "$(stty size)" = "42 113"; then echo resized; exit 37; fi
            sleep .05
        done
        exit 72
    "#;
    let mut command = docker_command(&server, &["exec", "-it", id, "sh", "-ec", script]).unwrap();
    let (mut master, slave) = tty::pty();
    let before = tty::attributes(&slave);
    let mut client = tty::Client::interactive(&mut command, &slave);
    tty::read_until(&mut master, "ready 37 101");
    master.write_all(b"hello from docker\r").unwrap();
    let text = tty::read_until(&mut master, "input <hello from docker>");
    // The client sets the first size before it starts to watch for changes,
    // so it can miss one that follows at once.
    for _ in 0..20 {
        tty::resize(&master, 41, 113);
        tty::resize(&master, 42, 113);
        thread::sleep(Duration::from_millis(50));
    }
    let text = text + &tty::read_until(&mut master, "resized");
    assert!(text.contains("input <hello from docker>"), "{text:?}");
    assert_eq!(
        client.wait().expect("interactive terminal stalled").code(),
        Some(37)
    );
    assert_eq!(tty::attributes(&slave).c_lflag, before.c_lflag);
    server.shutdown();
}
