//! Test actual Docker HTTP framing and the CLI's use of both streams. The
//! sender waits on an explicit signal, so no test relies on a sleep interval.
use super::{
    demux, docker, docker_command, finish_live, finish_log, log_probe, read_chunk, read_live,
    read_reply, Server, TIMEOUT,
};
use serde_json::json;
use std::{
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

fn payload(line: &[u8]) -> &[u8] {
    let (stamp, body) = line.split_at(31);
    for (expected, actual) in b"0000-00-00T00:00:00.000000000Z ".iter().zip(stamp) {
        if *expected == b'0' {
            assert!(actual.is_ascii_digit(), "{stamp:?}");
        } else {
            assert_eq!(expected, actual, "{stamp:?}");
        }
    }
    assert_ne!(&stamp[..4], b"0001");
    body
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn timestamps_survive_partial_lines_follow_and_snapshot_replay() {
    let mut server = Server::with_demo("log-stamps");
    let job = server.launch(&[
        "sh",
        "-ec",
        r#"
            printf 'old\npart'
            printf warn >&2
            while ! test -f /tmp/release; do sleep 0.01; done
            printf 'ial\n\000\377\n'
            printf 'ing\n' >&2
        "#,
    ]);
    let deadline = Instant::now() + TIMEOUT;
    let streams = "stdout=1&stderr=1";
    while server.logs(&job, streams, false) != [b"old\npart".to_vec(), b"warn".to_vec()] {
        assert!(Instant::now() < deadline, "missing initial output");
        thread::sleep(Duration::from_millis(5));
    }
    // An idle follower must finish at the deadline without waiting for
    // the next log line or the job to exit. Keep the sender gated.
    let cutoff = super::events::until(Duration::from_millis(40));
    let idle = server.follow(&job, &format!("stdout=1&tail=0&until={cutoff}"));
    assert_eq!(finish_log(idle), [Vec::<u8>::new(), Vec::new()]);
    let newer = server.follow(&job, &format!("{streams}&since={cutoff}"));
    let future = server.follow(&job, "stdout=1&stderr=1&since=4102444800");
    for query in ["since=2&until=1", "until=bad", "since=1&since=2"] {
        read_reply(
            server.request("GET", &format!("{job}/logs?stdout=1&{query}"), ""),
            400,
        );
    }
    let mut both = server.follow(&job, "stdout=1&stderr=1&tail=all&timestamps=true");
    let [mut out, mut err] = demux(&read_chunk(&mut both));
    let body = payload(&out);
    assert!(body.starts_with(b"old\n"));
    assert_eq!(payload(&body[4..]), b"part");
    assert_eq!(payload(&err), b"warn");
    let release = server.exec_create(&job, json!({"Cmd":["/bin/touch", "/tmp/release"]}));
    read_reply(
        server.request("POST", &format!("{release}/start"), r#"{"Detach":true}"#),
        200,
    );
    let [end, warning] = finish_log(both);
    assert_eq!(
        finish_log(newer),
        [b"ial\n\0\xff\n".to_vec(), b"ing\n".to_vec()]
    );
    assert_eq!(finish_log(future), [Vec::<u8>::new(), Vec::new()]);
    assert_eq!(
        server.logs(&job, &format!("{streams}&until={cutoff}"), false),
        [b"old\npart".to_vec(), b"warn".to_vec()]
    );
    assert!(end.starts_with(b"ial\n"));
    assert_eq!(payload(&end[4..]), b"\0\xff\n");
    assert_eq!(warning, b"ing\n");
    out.extend_from_slice(&end);
    err.extend_from_slice(&warning);
    assert_eq!(
        server.logs(&job, "stdout=1&stderr=1&timestamps=1", false),
        [out, err]
    );
    assert_eq!(
        server.logs(&job, "stdout=1&timestamps=1&tail=1", false)[0],
        &end[4..]
    );
    assert_eq!(
        server.logs(&job, "stdout=1&timestamps=0", false)[0],
        b"old\npartial\n\0\xff\n"
    );
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS, devpts and Linux user namespaces"]
fn docker_timestamps_with_follow_tail_and_terminal() {
    let mut server = Server::with_demo("docker-log-stamps");
    if docker_command(&server, &[]).is_none() {
        return;
    }
    let job = log_probe(&server);
    let id = job.strip_prefix("/containers/").unwrap();
    let mut follower = docker_command(
        &server,
        &[
            "logs",
            "--timestamps",
            "--follow",
            "--tail",
            "1",
            "--since",
            "5m",
            "--until",
            "2100-01-01T00:00:00Z",
            id,
        ],
    )
    .unwrap()
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    let mut ready = [0; 31 + b"ready\n".len()];
    read_live(&mut follower, &mut ready);
    assert_eq!(payload(&ready), b"ready\n");
    docker(&server, &["exec", "-d", id, "/bin/touch", "/tmp/release"]);
    let result = finish_live(follower);
    assert_eq!(payload(&result.stdout), b"final\0\xff");
    assert_eq!(payload(&result.stderr), b"warning\n");
    let terminal = server.create_body(&json!({
        "Image":"demo","Tty":true,"Cmd":["sh","-ec","echo first; echo second >&2"],
        "HostConfig":{"NetworkMode":"none"},
    }));
    server.call("POST", &format!("{terminal}/start"), 204);
    assert_eq!(
        server.call("POST", &format!("{terminal}/wait"), 200)["StatusCode"],
        0
    );
    let id = terminal.strip_prefix("/containers/").unwrap();
    let last = docker(&server, &["logs", "-t", "--tail", "1", id]);
    assert_eq!(payload(last.as_bytes()), b"second\r\n");
    assert_eq!(
        docker(&server, &["logs", "--since", "5m", "--tail", "1", id]),
        "second\r\n"
    );
    assert_eq!(
        docker(&server, &["logs", "--until", "2000-01-01T00:00:00Z", id]),
        ""
    );
    server.shutdown();
}
