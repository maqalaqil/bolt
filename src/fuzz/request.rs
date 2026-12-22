use super::{damage, distort, reached, run, scalar, Random, TEXTS};
use crate::api;
use serde_json::{json, Value};
use std::fs;

/// Requests as the Docker CLI and Compose send them, and some that use more
/// options.
fn bodies() -> Vec<Value> {
    let cli: Value =
        serde_json::from_str(include_str!("../../tests/api/clients/docker-cli.json")).unwrap();
    let mut full = cli.clone();
    full["Image"] = json!("demo:1");
    full["Cmd"] = json!(["sleep", "60"]);
    for stream in ["AttachStdin", "AttachStdout", "AttachStderr", "Tty"] {
        full[stream] = json!(false);
    }
    let mut bodies: Vec<Value> = [
        include_str!("../../tests/api/clients/docker-cli-terminal.json"),
        include_str!("../../tests/api/clients/docker-compose.json"),
        include_str!("../../tests/api/clients/docker-go.json"),
        include_str!("../../tests/api/clients/docker-py.json"),
        include_str!("../../tests/api/clients/dockerode.json"),
        include_str!("../../tests/api/clients/testcontainers-node.json"),
    ]
    .iter()
    .map(|text| serde_json::from_str(text).unwrap())
    .collect();
    bodies.extend([
        full,
        json!({
            "Image": "demo", "Cmd": ["sh", "-c", "true"], "Entrypoint": ["/bin/sh"],
            "User": "1000:1000", "WorkingDir": "/work", "Env": ["A=1", "B=two"],
            "Hostname": "box", "Labels": {"a": "b", "com.docker.compose.project": "p"},
            "StopSignal": "SIGTERM", "StopTimeout": 3, "Tty": true, "OpenStdin": true,
            "ExposedPorts": {"80/tcp": {}},
            "HostConfig": {
                "NetworkMode": "bridge", "ReadonlyRootfs": true, "Memory": 67108864,
                "NanoCpus": 500000000, "PidsLimit": 64, "AutoRemove": true,
                "Binds": ["data:/data:ro", "/srv/a:/a"],
                "Mounts": [{"Type": "volume", "Source": "data", "Target": "/v", "ReadOnly": true}],
                "PortBindings": {"80/tcp": [{"HostIp": "127.0.0.1", "HostPort": "8080"}]},
                "GroupAdd": ["10"], "CapAdd": ["NET_ADMIN"], "CapDrop": ["ALL"],
                "SecurityOpt": ["no-new-privileges", "seccomp=unconfined"], "ConsoleSize": [24, 80]
            }
        }),
        json!({"SecurityOpt": [], "HostConfig": {"NetworkMode": "none", "SecurityOpt": [
            "seccomp={\"defaultAction\":\"SCMP_ACT_ALLOW\",\"syscalls\":[{\"names\":[\"mount\"],\
             \"action\":\"SCMP_ACT_ERRNO\",\"args\":[{\"index\":0,\"value\":1,\"op\":\"SCMP_CMP_EQ\"}]}]}"
        ]}, "Image": "demo"}),
        json!({"Name": "data", "Driver": "local", "DriverOpts": {}, "Labels": {"a": "b"}}),
        json!({"Cmd": ["true"], "AttachStdout": true, "Env": ["A=1"], "User": "1"}),
    ]);
    bodies
}

const PATHS: [&str; 32] = [
    "containers/create",
    "containers/json",
    "containers/prune",
    "containers/x/json",
    "containers/x/start",
    "containers/x/stop",
    "containers/x/wait",
    "containers/x/logs",
    "containers/x/exec",
    "containers/x/kill",
    "containers/x/attach",
    "containers/x/rename",
    "containers/x/top",
    "containers/x",
    "exec/x/start",
    "exec/x/json",
    "exec/x/resize",
    "images/json",
    "images/demo/json",
    "images/demo/tag",
    "images/demo",
    "images/prune",
    "volumes",
    "volumes/create",
    "volumes/data",
    "volumes/prune",
    "networks",
    "networks/x",
    "networks/prune",
    "events",
    "info",
    "version",
];
const QUERIES: [&str; 15] = [
    "name=web",
    "shared-size=1",
    "all=1",
    "filters=%7B%22label%22%3A%5B%22a%3Db%22%5D%7D",
    "t=5",
    "signal=KILL",
    "force=1&v=1",
    "since=1&until=2",
    "since=1.5&until=0",
    "stdout=1&follow=0&tail=10",
    "condition=not-running",
    "h=40&w=120",
    "repo=demo&tag=2",
    "limit=3",
    "stream=1&stdin=1",
];

/// Method, path with query, and body.
fn request(random: &mut Random, bodies: &[Value]) -> (String, String, Vec<u8>) {
    let method = random
        .pick(&["GET", "POST", "DELETE", "HEAD", "PUT"])
        .to_string();
    let mut path = format!("/v1.44/{}", random.pick(&PATHS));
    if random.chance(2) {
        path += &format!("?{}", random.pick(&QUERIES));
    }
    if random.chance(3) {
        let mut bytes = path.into_bytes();
        damage(random, &mut bytes);
        path = String::from_utf8_lossy(&bytes).into_owned();
    }
    let mut body = random.pick(bodies).clone();
    distort(random, &mut body);
    if let (true, Value::Object(fields)) = (random.chance(4), &mut body) {
        let value = scalar(random);
        fields.insert(random.pick(&TEXTS).to_string(), value);
    }
    let mut body = match method.as_str() {
        "POST" => body.to_string().into_bytes(),
        _ => Vec::new(),
    };
    if random.chance(8) {
        damage(random, &mut body);
    }
    (method, path, body)
}

#[test]
fn fuzz_api_operations_never_panic() {
    let bodies = bodies();
    let base = std::env::temp_dir().join(format!("bolt-fuzz-api-{}", std::process::id()));
    fs::create_dir(&base).unwrap();
    let mut accepted = 0;
    run(
        20_000,
        |random| request(random, &bodies),
        |(method, path, body)| {
            // These operations start other programs.
            let skipped = ["networks/create", "images/create", "build", "images/load"];
            if !skipped.iter().any(|part| path.contains(part)) {
                accepted += u64::from(api::fuzz_operation(&base, method, path, body));
            }
            api::fuzz_create(body);
        },
    );
    fs::remove_dir_all(&base).unwrap();
    reached(accepted, "operations accepted");
}

#[test]
fn fuzz_http_frames_never_panic() {
    let bodies = bodies();
    run(
        50_000,
        |random| {
            let (method, path, body) = request(random, &bodies);
            let mut frame = format!(
                "{method} {path} HTTP/1.1\r\nHost: bolt\r\nContent-Length: {}\r\nConnection: {}\r\n\r\n",
                body.len(),
                random.pick(&["close", "keep-alive", "Upgrade\r\nUpgrade: tcp"]),
            )
            .into_bytes();
            frame.extend(body);
            damage(random, &mut frame);
            frame
        },
        |frame| api::fuzz_frame(frame),
    );
}
