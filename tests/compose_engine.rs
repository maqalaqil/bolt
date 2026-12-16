//! `bolt compose` against a recording engine. Request bodies were compared
//! with those of Docker Compose 5.8.1 for the same file.
#![recursion_limit = "256"]
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    process::{Command, Output, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
};

#[derive(Default)]
struct State {
    requests: Vec<(String, Value)>,
    containers: Vec<Value>,
    networks: Vec<Value>,
    volumes: Vec<Value>,
    /// Requests that contain this text fail.
    refuse: Option<&'static str>,
    /// When the image was last pulled.
    pulled: Option<String>,
}

struct Engine {
    dir: PathBuf,
    state: Arc<Mutex<State>>,
}

fn reply(state: &mut State, method: &str, target: &str, body: &Value) -> (u16, Value) {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let path = path.strip_prefix("/v1.44/").expect("a versioned path");
    let parts: Vec<&str> = path.split('/').collect();
    if state.refuse.is_some_and(|text| target.contains(text)) {
        return (500, json!({"message": "refused by the test"}));
    }
    match (method, &parts[..]) {
        ("GET", ["containers", "json"]) => (200, state.containers.clone().into()),
        ("GET", ["networks"]) => (200, state.networks.clone().into()),
        ("GET", ["volumes"]) => (200, json!({ "Volumes": state.volumes })),
        ("GET", ["images", ..]) => (
            200,
            json!({"Id": "sha256:abc", "Metadata": {"LastTagTime": state.pulled}}),
        ),
        ("POST", ["images", ..]) => (200, json!({"status": "done"})),
        ("POST", ["commit"]) => (201, json!({"Id": "sha256:new"})),
        ("POST", ["networks", "create"]) => {
            state.networks.push(body.clone());
            (201, json!({"Id": body["Name"]}))
        }
        ("POST", ["volumes", "create"]) => {
            state.volumes.push(body.clone());
            (201, body.clone())
        }
        ("POST", ["containers", "create"]) => {
            let name = query.strip_prefix("name=").unwrap().to_owned();
            let networks = body["NetworkingConfig"]["EndpointsConfig"].clone();
            state.containers.push(json!({
                "Id": format!("id-{name}"), "Names": [format!("/{name}")], "State": "created",
                "Status": "Created", "Image": body["Image"], "Labels": body["Labels"],
                "NetworkSettings": {"Networks": networks}, "Ports": [], "Command": "x",
            }));
            (201, json!({"Id": format!("id-{name}"), "Warnings": []}))
        }
        (_, ["containers", id, rest @ ..]) => {
            let Some(at) = state.containers.iter().position(|c| c["Id"] == *id) else {
                return (404, json!({"message": "no such container"}));
            };
            match (method, rest) {
                ("DELETE", []) => {
                    state.containers.remove(at);
                }
                ("POST", ["start" | "restart"]) => state.containers[at]["State"] = "running".into(),
                ("POST", ["stop"]) => state.containers[at]["State"] = "exited".into(),
                ("POST", ["rename"]) => {
                    let name = query.strip_prefix("name=").unwrap();
                    state.containers[at]["Names"] = json!([format!("/{name}")]);
                }
                ("GET", ["stats"]) => {
                    return (
                        200,
                        json!({
                            "cpu_stats": {"cpu_usage": {"total_usage": 300}, "system_cpu_usage": 2000, "online_cpus": 2},
                            "precpu_stats": {"cpu_usage": {"total_usage": 100}, "system_cpu_usage": 1000},
                            "memory_stats": {"usage": 3_145_728, "limit": 10_485_760, "stats": {"inactive_file": 1_048_576}},
                            "networks": {"eth0": {"rx_bytes": 1500, "tx_bytes": 20}},
                            "pids_stats": {"current": 3},
                        }),
                    );
                }
                ("GET", ["export"]) => return (200, json!("archive")),
                ("POST", ["exec"]) => return (201, json!({"Id": "e"})),
                ("GET", ["json"]) => {
                    let running = state.containers[at]["State"] == "running";
                    let health = json!({"Status": "healthy"});
                    return (
                        200,
                        json!({"State": {"Running": running, "Health": health}}),
                    );
                }
                _ => (),
            }
            (204, Value::Null)
        }
        ("DELETE", ["networks", name]) => {
            state.networks.retain(|n| n["Name"] != *name);
            (204, Value::Null)
        }
        ("DELETE", ["volumes", name]) => {
            state.volumes.retain(|n| n["Name"] != *name);
            (204, Value::Null)
        }
        _ => (
            500,
            json!({"message": format!("unexpected {method} {target}")}),
        ),
    }
}

fn serve(stream: UnixStream, state: Arc<Mutex<State>>) -> std::io::Result<()> {
    let mut input = BufReader::new(stream);
    loop {
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let mut words = line.split_whitespace().map(str::to_owned);
        let (method, target) = (words.next().unwrap(), words.next().unwrap());
        let (mut length, mut chunked) = (0, false);
        loop {
            let mut header = String::new();
            input.read_line(&mut header)?;
            if header == "\r\n" {
                break;
            }
            let header = header.to_ascii_lowercase();
            if let Some(value) = header.strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
            chunked |= header.starts_with("transfer-encoding: chunked");
        }
        let mut body = vec![0; length];
        input.read_exact(&mut body)?;
        while chunked {
            let mut size = String::new();
            input.read_line(&mut size)?;
            let size = usize::from_str_radix(size.trim(), 16).unwrap();
            let mut chunk = vec![0; size + 2];
            input.read_exact(&mut chunk)?;
            body.extend_from_slice(&chunk[..size]);
            chunked = size > 0;
        }
        if method == "HEAD" {
            let mut state = state.lock().unwrap();
            state
                .requests
                .push((format!("{method} {target}"), Value::Null));
            // {"mode":2147484141,"linkTarget":""}: a directory.
            let head = match target.contains("path=%2Fdir") || target.contains("path=/dir") {
                true => "200 OK\r\nX-Docker-Container-Path-Stat: eyJtb2RlIjoyMTQ3NDg0MTQxLCJsaW5rVGFyZ2V0IjoiIn0=",
                false => "404 Not Found",
            };
            let head = format!("HTTP/1.1 {head}\r\nContent-Length: 0\r\n\r\n");
            input.get_mut().write_all(head.as_bytes())?;
            continue;
        }
        // Archives are easier to search as text.
        let body = serde_json::from_slice(&body).unwrap_or_else(|_| match &body[..] {
            [] => Value::Null,
            archive => String::from_utf8_lossy(archive).into(),
        });
        let (status, answer) = {
            let mut state = state.lock().unwrap();
            let answer = reply(&mut state, &method, &target, &body);
            state.requests.push((format!("{method} {target}"), body));
            answer
        };
        let answer = match answer {
            Value::Null => String::new(),
            answer => answer.to_string(),
        };
        let length = match status {
            204 => String::new(),
            _ => format!("Content-Length: {}\r\n", answer.len()),
        };
        let head = format!("HTTP/1.1 {status} X\r\n{length}\r\n{answer}");
        input.get_mut().write_all(head.as_bytes())?;
    }
}

impl Engine {
    fn new(compose: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("bolt-engine-{}-{number}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        fs::create_dir_all(dir.join("store/run")).unwrap();
        let dir = dir.canonicalize().unwrap();
        let private = fs::Permissions::from_mode(0o700);
        fs::set_permissions(dir.join("store/run"), private).unwrap();
        fs::write(dir.join("compose.yaml"), compose).unwrap();
        fs::write(dir.join("s.txt"), "secret").unwrap();
        let listener = UnixListener::bind(dir.join("store/run/bolt.sock")).unwrap();
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let state = shared.clone();
                thread::spawn(move || serve(stream, state));
            }
        });
        Self { dir, state }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_bolt"))
            .env_clear()
            .env("BOLT_HOME", self.dir.join("store"))
            .env("BOLT_COMPOSE_ENGINE", "1")
            .env("SEC", "top")
            .current_dir(&self.dir)
            .stdin(Stdio::null())
            .args(["compose", "-p", "p"])
            .args(args)
            .output()
            .unwrap()
    }

    /// Run in another directory, where only the file names the project.
    fn elsewhere(&self, dir: &str, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_bolt"))
            .env_clear()
            .env("BOLT_HOME", self.dir.join("store"))
            .env("BOLT_COMPOSE_ENGINE", "1")
            .current_dir(self.dir.join(dir))
            .stdin(Stdio::null())
            .arg("compose")
            .args(args)
            .output()
            .unwrap()
    }

    /// Run a command and return the requests it made.
    fn requests(&self, args: &[&str]) -> Vec<(String, Value)> {
        self.state.lock().unwrap().requests.clear();
        let out = self.run(args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        std::mem::take(&mut self.state.lock().unwrap().requests)
    }

    fn created(&self, args: &[&str], name: &str) -> Value {
        let wanted = format!("POST /v1.44/containers/create?name={name}");
        let found = self.requests(args).into_iter().find(|(r, _)| *r == wanted);
        let text = found.expect("the container was created").1.to_string();
        serde_json::from_str(&text.replace(self.dir.to_str().unwrap(), "/ROOT")).unwrap()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn posts(requests: &[(String, Value)]) -> Vec<&str> {
    let changes = requests.iter().map(|(request, _)| request.as_str());
    changes.filter(|r| !r.starts_with("GET")).collect()
}

#[test]
fn every_setting_reaches_the_engine_like_docker_compose_sends_it() {
    let engine = Engine::new(
        r#"
services:
  a:
    image: i
    annotations: {an: "1"}
    blkio_config: {weight: 300}
    cap_add: [NET_ADMIN]
    cap_drop: [MKNOD]
    cgroup: private
    command: [sleep, "9"]
    cpu_shares: 512
    cpus: 0.5
    cpuset: "0"
    device_cgroup_rules: ["c 1:3 mr"]
    devices: ["/dev/null:/dev/x"]
    dns: 1.1.1.1
    dns_opt: ["ndots:2"]
    dns_search: example.com
    domainname: dom.test
    entrypoint: [env]
    environment: {A: "1", B: }
    extra_hosts: ["h:1.2.3.4"]
    group_add: ["12"]
    healthcheck: {test: [CMD, "true"], interval: 5s, timeout: 2s, retries: 3, start_period: 1s}
    hostname: hh
    init: true
    ipc: shareable
    labels: {l: "1"}
    logging: {driver: json-file, options: {max-size: 1m}}
    mem_limit: 64m
    mem_reservation: 32m
    memswap_limit: 128m
    networks: {n1: {aliases: [al], ipv4_address: 172.29.77.5}, n2: {}}
    oom_score_adj: 10
    pids_limit: 50
    ports: ["127.0.0.1:26001:80", "26002:81/udp", "82", "26003-26004:90-91"]
    read_only: true
    restart: on-failure:3
    security_opt: ["no-new-privileges:true"]
    shm_size: 10m
    stdin_open: true
    stop_grace_period: 7s
    stop_signal: SIGINT
    sysctls: {net.core.somaxconn: 1024}
    tmpfs: ["/t:size=1m"]
    tty: true
    ulimits: {nofile: 5000, nproc: {soft: 10, hard: 20}}
    user: "1:2"
    volumes: ["vol:/data", "./b:/b:ro", /anon, {type: tmpfs, target: /tm, tmpfs: {size: 1m, mode: 0700}}, "vol:/nc:nocopy"]
    working_dir: /tmp
    secrets: [s]
volumes: {vol: {labels: {x: y}}}
networks:
  n1: {ipam: {config: [{subnet: 172.29.77.0/24}]}, labels: {q: r}}
  n2: {internal: true}
secrets: {s: {file: ./s.txt}}
"#,
    );
    let mut body = engine.created(&["up", "-d"], "p-a-1");
    let labels = body["Labels"].take();
    for (name, value) in [
        ("l", "1"),
        ("com.docker.compose.project", "p"),
        ("com.docker.compose.service", "a"),
        ("com.docker.compose.container-number", "1"),
        ("com.docker.compose.oneoff", "False"),
        ("com.docker.compose.image", "sha256:abc"),
        ("com.docker.compose.project.working_dir", "/ROOT"),
        (
            "com.docker.compose.project.config_files",
            "/ROOT/compose.yaml",
        ),
    ] {
        assert_eq!(labels[name], value, "{name}");
    }
    assert_eq!(
        body,
        json!({
            "Labels": null,
            "Hostname": "hh", "Domainname": "dom.test", "User": "1:2", "Tty": true, "OpenStdin": true,
            "Env": ["A=1", "B"], "Cmd": ["sleep", "9"], "Entrypoint": ["env"], "Image": "i",
            "WorkingDir": "/tmp", "StopSignal": "SIGINT", "StopTimeout": 7,
            "Healthcheck": {"Test": ["CMD", "true"], "Interval": 5000000000u64, "Timeout": 2000000000,
                "StartPeriod": 1000000000, "Retries": 3},
            "ExposedPorts": {"80/tcp": {}, "81/udp": {}, "82/tcp": {}, "90/tcp": {}, "91/tcp": {}},
            "HostConfig": {
                "Mounts": [
                    {"Type": "volume", "Source": "p_vol", "Target": "/data", "VolumeOptions": {}},
                    {"Type": "bind", "Source": "/ROOT/b", "Target": "/b", "ReadOnly": true,
                        "BindOptions": {}},
                    {"Type": "volume", "Target": "/anon", "VolumeOptions": {}},
                    {"Type": "tmpfs", "Target": "/tm", "TmpfsOptions": {"SizeBytes": 1048576, "Mode": 448}},
                    {"Type": "volume", "Source": "p_vol", "Target": "/nc", "VolumeOptions": {"NoCopy": true}},
                    {"Type": "bind", "Source": "/ROOT/s.txt", "Target": "/run/secrets/s", "ReadOnly": true,
                        "BindOptions": {}},
                ],
                "LogConfig": {"Type": "json-file", "Config": {"max-size": "1m"}},
                "NetworkMode": "p_n1",
                "PortBindings": {
                    "80/tcp": [{"HostIp": "127.0.0.1", "HostPort": "26001"}],
                    "81/udp": [{"HostIp": "", "HostPort": "26002"}],
                    "82/tcp": [{"HostIp": "", "HostPort": ""}],
                    "90/tcp": [{"HostIp": "", "HostPort": "26003"}],
                    "91/tcp": [{"HostIp": "", "HostPort": "26004"}],
                },
                "RestartPolicy": {"Name": "on-failure", "MaximumRetryCount": 3},
                "Annotations": {"an": "1"}, "CapAdd": ["NET_ADMIN"], "CapDrop": ["MKNOD"],
                "CgroupnsMode": "private", "Dns": ["1.1.1.1"], "DnsOptions": ["ndots:2"],
                "DnsSearch": ["example.com"], "ExtraHosts": ["h:1.2.3.4"], "GroupAdd": ["12"],
                "IpcMode": "shareable", "OomScoreAdj": 10, "ReadonlyRootfs": true,
                "SecurityOpt": ["no-new-privileges:true"], "Tmpfs": {"/t": "size=1m"},
                "ShmSize": 10485760, "Sysctls": {"net.core.somaxconn": "1024"}, "CpuShares": 512,
                "Memory": 67108864, "NanoCpus": 500000000, "BlkioWeight": 300, "CpusetCpus": "0",
                "Devices": [{"PathOnHost": "/dev/null", "PathInContainer": "/dev/x", "CgroupPermissions": "rwm"}],
                "DeviceCgroupRules": ["c 1:3 mr"], "MemoryReservation": 33554432,
                "MemorySwap": 134217728, "PidsLimit": 50, "Init": true,
                "Ulimits": [{"Name": "nofile", "Soft": 5000, "Hard": 5000}, {"Name": "nproc", "Soft": 10, "Hard": 20}],
            },
            "NetworkingConfig": {"EndpointsConfig": {
                "p_n1": {"IPAMConfig": {"IPv4Address": "172.29.77.5"}, "Aliases": ["p-a-1", "a", "al"]},
                "p_n2": {"Aliases": ["p-a-1", "a"]},
            }},
        })
    );
    let state = engine.state.lock().unwrap();
    assert_eq!(
        state.networks[0]["IPAM"]["Config"][0]["Subnet"],
        "172.29.77.0/24"
    );
    assert_eq!(state.networks[1]["Internal"], true);
    assert_eq!(
        state.volumes[0]["Labels"]["com.docker.compose.volume"],
        "vol"
    );
}

#[test]
fn up_changes_only_what_differs_and_down_removes_it() {
    let yaml = |x: u32| {
        format!(
            "services:\n  a: {{image: i, environment: {{X: {x}}}}}\n  b: {{image: i, scale: 2, depends_on: [a]}}\nvolumes: {{unused: }}\n"
        )
    };
    let engine = Engine::new(&yaml(1));
    let first = engine.requests(&["up", "-d"]);
    let place = |text: &str| posts(&first).iter().position(|r| r.contains(text)).unwrap();
    assert!(place("id-p-a-1/start") < place("create?name=p-b-1"));
    assert!(posts(&first).iter().any(|r| r.contains("id-p-b-2/start")));
    assert!(
        engine.state.lock().unwrap().volumes.is_empty(),
        "unused volume"
    );
    // Nothing differs, so nothing changes.
    assert!(posts(&engine.requests(&["up", "-d"])).is_empty());

    fs::write(engine.dir.join("compose.yaml"), yaml(2)).unwrap();
    let requests = engine.requests(&["up", "-d", "--scale", "b=1"]);
    let mut changes = posts(&requests);
    changes.sort_unstable();
    assert_eq!(
        changes,
        [
            "DELETE /v1.44/containers/id-p-a-1?force=1",
            "DELETE /v1.44/containers/id-p-b-2?force=1&v=1",
            "POST /v1.44/containers/create?name=id-p-a-1_p-a-1",
            "POST /v1.44/containers/id-id-p-a-1_p-a-1/rename?name=p-a-1",
            "POST /v1.44/containers/id-id-p-a-1_p-a-1/start",
            "POST /v1.44/containers/id-p-a-1/stop",
            "POST /v1.44/containers/id-p-b-2/stop",
        ]
    );
    // The name alone is enough to stop a project.
    fs::write(engine.dir.join("compose.yaml"), "broken: [").unwrap();
    let requests = engine.requests(&["down", "-t", "3"]);
    let place = |text: &str| {
        posts(&requests)
            .iter()
            .position(|r| r.contains(text))
            .unwrap()
    };
    assert!(place("id-p-b-1/stop?t=3") < place("id-id-p-a-1_p-a-1/stop?t=3"));
    let state = engine.state.lock().unwrap();
    assert!(state.containers.is_empty() && state.networks.is_empty());
}

#[test]
fn volumes_and_networks_are_shared_with_docker_compose() {
    const DOCKERS: &str = "com.docker.compose.config-hash";
    let yaml = |internal: bool| {
        format!("services:\n  a: {{image: i, volumes: ['data:/d']}}\nvolumes: {{data: }}\nnetworks: {{default: {{internal: {internal}}}}}\n")
    };
    let engine = Engine::new(&yaml(true));
    engine.requests(&["up", "-d"]);
    {
        // Docker Compose asks whether to delete a volume with another hash.
        let mut state = engine.state.lock().unwrap();
        assert_eq!((state.volumes.len(), state.networks.len()), (1, 1));
        let State {
            volumes, networks, ..
        } = &mut *state;
        for object in volumes.iter_mut().chain(networks) {
            assert!(object["Labels"][DOCKERS].is_null(), "{object}");
            assert!(object["Labels"]["com.docker.compose.project"] == "p");
        }
    }
    // Bolt still notices its own changes.
    fs::write(engine.dir.join("compose.yaml"), yaml(false)).unwrap();
    let requests = engine.requests(&["up", "-d"]);
    assert!(posts(&requests).contains(&"DELETE /v1.44/networks/p_default"));

    // Objects that Docker Compose made stay as they are.
    {
        let mut state = engine.state.lock().unwrap();
        let State {
            volumes, networks, ..
        } = &mut *state;
        for object in volumes.iter_mut().chain(networks) {
            object["Labels"] = json!({"com.docker.compose.project": "p", DOCKERS: "other"});
        }
    }
    let out = engine.run(&["up", "-d"]);
    assert!(out.status.success(), "{out:?}");
    assert!(!String::from_utf8_lossy(&out.stderr).contains("warning"));
    let state = engine.state.lock().unwrap();
    for object in state.volumes.iter().chain(&state.networks) {
        assert_eq!(object["Labels"][DOCKERS], "other");
    }
}

#[test]
fn another_directory_needs_an_explicit_name_to_control_a_project() {
    let yaml = "name: p\nservices: {a: {image: i}}\n";
    let engine = Engine::new(yaml);
    engine.requests(&["up", "-d"]);
    fs::create_dir(engine.dir.join("copy")).unwrap();
    fs::write(engine.dir.join("copy/compose.yaml"), yaml).unwrap();
    for args in [&["ps"][..], &["stop"], &["down"], &["up", "-d"]] {
        engine.state.lock().unwrap().requests.clear();
        let out = engine.elsewhere("copy", args);
        let error = String::from_utf8(out.stderr).unwrap();
        assert!(!out.status.success(), "{args:?}");
        assert!(error.contains(engine.dir.to_str().unwrap()), "{error}");
        let requests = engine.state.lock().unwrap().requests.clone();
        assert!(posts(&requests).is_empty(), "{args:?}: {requests:?}");
    }
    let out = engine.elsewhere("copy", &["-p", "p", "down"]);
    assert!(out.status.success(), "{out:?}");
    assert!(engine.state.lock().unwrap().containers.is_empty());
}

#[test]
fn volumes_of_an_earlier_version_stay_in_use() {
    use sha2::{Digest, Sha256};
    let engine = Engine::new("services: {a: {image: i, volumes: ['d:/d']}}\nvolumes: {d: }\n");
    let file = engine.dir.join("compose.yaml");
    let hash = format!("{:x}", Sha256::digest(file.to_str().unwrap().as_bytes()));
    let old = format!("compose-{}_d", &hash[..20]);
    fs::create_dir_all(engine.dir.join("store/volumes").join(&old)).unwrap();
    // Another name means another project, with its own data.
    let body = engine.created(&["up", "-d"], "p-a-1");
    assert!(body.to_string().contains("p_d") && !body.to_string().contains(&old));
    engine.requests(&["down"]);
    let usual = engine.dir.file_name().unwrap().to_str().unwrap().to_owned();
    let out = engine.elsewhere(".", &["up", "-d"]);
    assert!(out.status.success(), "{out:?}");
    let requests = engine.state.lock().unwrap().requests.clone();
    let wanted = format!("POST /v1.44/containers/create?name={usual}-a-1");
    let body = &requests.iter().find(|(r, _)| *r == wanted).unwrap().1;
    assert!(body.to_string().contains(&old), "{body}");
}

#[test]
fn watch_syncs_deletes_and_restarts() {
    let engine = Engine::new(
        "services:\n  a:\n    image: i\n    develop:\n      watch:\n        - {path: src, action: sync, target: /app, ignore: [skip/]}\n        - {path: conf, action: sync+restart, target: /etc/conf}\n",
    );
    let path = |name: &str| engine.dir.join(name);
    fs::create_dir_all(path("src/skip")).unwrap();
    fs::write(path("src/old"), "x").unwrap();
    fs::write(path("conf"), "one").unwrap();

    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut child = Child(
        Command::new(env!("CARGO_BIN_EXE_bolt"))
            .env_clear()
            .env("BOLT_HOME", path("store"))
            .env("BOLT_COMPOSE_ENGINE", "1")
            .current_dir(&engine.dir)
            .args(["compose", "-p", "p", "watch"])
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut log = BufReader::new(child.0.stderr.take().unwrap());
    let mut line = String::new();
    while !line.starts_with("Watch enabled") {
        line.clear();
        assert!(log.read_line(&mut line).unwrap() > 0, "watch ended");
    }
    // Keep reading, so that the command never blocks on a full pipe.
    thread::spawn(move || std::io::copy(&mut log, &mut std::io::sink()));
    let wait = |what: &str, found: &dyn Fn(&str, &Value) -> bool| {
        for _ in 0..500 {
            let state = engine.state.lock().unwrap();
            if state.requests.iter().any(|(r, body)| found(r, body)) {
                return;
            }
            drop(state);
            thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("{what}: {:?}", engine.state.lock().unwrap().requests);
    };
    let archive = "PUT /v1.44/containers/id-p-a-1/archive?path=/";
    let holds = |r: &str, body: &Value, text: &str| {
        r == archive && body.as_str().is_some_and(|body| body.contains(text))
    };

    // Files in new folders count, ignored ones do not.
    fs::write(path("src/skip/no"), "ignored").unwrap();
    fs::create_dir_all(path("src/new/deep")).unwrap();
    fs::write(path("src/new/deep/file"), "content").unwrap();
    wait("new file", &|r, body| {
        holds(r, body, "app/new/deep/file") && holds(r, body, "content")
    });
    fs::write(path("src/new/deep/more"), "second").unwrap();
    wait("second file", &|r, body| holds(r, body, "second"));
    fs::remove_file(path("src/old")).unwrap();
    wait("deletion", &|r, body| {
        r.ends_with("/exec") && body["Cmd"] == json!(["rm", "-rf", "--", "/app/old"])
    });
    // Editors replace a file instead of writing to it.
    fs::write(path("conf.tmp"), "two").unwrap();
    fs::rename(path("conf.tmp"), path("conf")).unwrap();
    wait("replaced file", &|r, body| {
        holds(r, body, "etc/conf") && holds(r, body, "two")
    });
    wait("restart", &|r, _| {
        r.starts_with("POST /v1.44/containers/id-p-a-1/stop")
    });
    let state = engine.state.lock().unwrap();
    assert!(!state
        .requests
        .iter()
        .any(|(r, body)| holds(r, body, "ignored")));
}

#[test]
fn settings_that_would_be_lost_stop_the_project() {
    for (setting, reason) in [
        ("pre_stop: [{command: x}]", "pre_stop"),
        ("use_api_socket: true", "use_api_socket"),
        ("deploy: {replicas: 2}, container_name: c", "container_name"),
        ("secrets: [gone]", "gone"),
    ] {
        let engine = Engine::new(&format!("services: {{a: {{image: i, {setting}}}}}\n"));
        let out = engine.run(&["up", "-d"]);
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{setting}");
        assert!(error.contains(reason), "{setting}: {error}");
        assert!(engine.state.lock().unwrap().containers.is_empty());
    }
}

#[test]
fn a_failed_replacement_leaves_the_old_container_alone() {
    let engine = Engine::new("services: {a: {image: i}}\n");
    engine.requests(&["up", "-d"]);
    fs::write(
        engine.dir.join("compose.yaml"),
        "services: {a: {image: i, user: '1'}}\n",
    )
    .unwrap();
    engine.state.lock().unwrap().refuse = Some("containers/create");
    assert!(!engine.run(&["up", "-d"]).status.success());
    let state = engine.state.lock().unwrap();
    assert_eq!(state.containers.len(), 1);
    assert_eq!(state.containers[0]["State"], "running");
    assert!(!state.requests.iter().any(|(r, _)| r.contains("/stop")));
}

#[test]
fn an_interrupted_replacement_gets_its_name_back() {
    let engine = Engine::new("services: {a: {image: i}}\n");
    engine.requests(&["up", "-d"]);
    engine.state.lock().unwrap().containers[0]["Names"] = json!(["/0123456789ab_p-a-1"]);
    let requests = engine.requests(&["up", "-d"]);
    assert_eq!(
        posts(&requests),
        ["POST /v1.44/containers/id-p-a-1/rename?name=p-a-1"]
    );
}

#[test]
fn dependents_restart_only_where_the_file_says_so() {
    let yaml = |user: u32| {
        format!(
            "services:\n  a: {{image: i, user: '{user}'}}\n  b: {{image: i, depends_on: {{a: {{condition: service_started, restart: true}}}}}}\n  c: {{image: i, depends_on: [a]}}\n"
        )
    };
    let engine = Engine::new(&yaml(1));
    engine.requests(&["up", "-d"]);
    fs::write(engine.dir.join("compose.yaml"), yaml(2)).unwrap();
    let requests = engine.requests(&["up", "-d"]);
    let posts = posts(&requests);
    let place = |text: &str| posts.iter().position(|r| r.ends_with(text));
    let new = place("id-id-p-a-1_p-a-1/start").unwrap();
    assert!(new < place("id-p-b-1/stop").unwrap());
    assert!(place("id-p-b-1/stop") < place("id-p-b-1/start"));
    assert_eq!(place("id-p-c-1/stop"), None);
}

#[test]
fn timed_pull_policies_follow_the_age_of_the_image() {
    for (policy, pulled, expected) in [
        ("daily", Some("2020-01-01T00:00:00Z"), true),
        ("every_12h", None, true),
        ("weekly", Some("2999-01-01T00:00:00Z"), false),
        ("missing", Some("2020-01-01T00:00:00Z"), false),
    ] {
        let engine = Engine::new(&format!(
            "services: {{a: {{image: i, pull_policy: {policy}}}}}\n"
        ));
        engine.state.lock().unwrap().pulled = pulled.map(str::to_owned);
        let requests = engine.requests(&["up", "-d"]);
        let found = posts(&requests).iter().any(|r| r.contains("fromImage=i"));
        assert_eq!(found, expected, "{policy}");
    }
}

#[test]
fn files_go_into_every_replica() {
    let engine = Engine::new("services: {a: {image: i, scale: 2}}\n");
    engine.requests(&["up", "-d"]);
    let requests = engine.requests(&["cp", "s.txt", "a:/dir"]);
    for container in ["id-p-a-1", "id-p-a-2"] {
        let sent = requests.iter().any(|(request, body)| {
            let text = body.as_str().unwrap_or_default();
            request.starts_with(&format!("PUT /v1.44/containers/{container}/archive"))
                && text.contains("s.txt")
                && text.contains("secret")
        });
        assert!(sent, "{container}: {requests:?}");
    }
    // A name that does not exist becomes the file's name.
    let requests = engine.requests(&["cp", "--index", "2", "s.txt", "a:/new"]);
    let puts: Vec<_> = requests
        .iter()
        .filter(|(r, _)| r.starts_with("PUT"))
        .collect();
    assert_eq!(puts.len(), 1);
    assert!(puts[0].1.as_str().unwrap().starts_with("new\0"));
    // Docker cannot unpack the special entries for files with holes.
    let holes = fs::File::create(engine.dir.join("holes")).unwrap();
    holes.set_len(1 << 20).unwrap();
    let requests = engine.requests(&["cp", "--index", "1", "holes", "a:/new"]);
    let (_, body) = requests.iter().find(|(r, _)| r.starts_with("PUT")).unwrap();
    let body = body.as_str().unwrap().as_bytes();
    assert!(body.len() > 1 << 20 && body[156] == b'0', "{}", body[156]);
    for bad in [&["cp", "a:/x", "a:/y"][..], &["cp", "s.txt", "t"]] {
        assert!(!engine.run(bad).status.success(), "{bad:?}");
    }
}

#[test]
fn stats_commit_export_and_push_use_the_engine() {
    let engine = Engine::new(
        "services: {a: {image: 'r.test:5000/i:2', build: .}, b: {image: other}, c: {build: .}}\n",
    );
    engine.requests(&["up", "-d", "--no-build"]);
    let out = engine.run(&["stats", "--no-stream", "--format", "json", "a"]);
    let row: Value = serde_json::from_slice(&out.stdout).unwrap();
    for (field, text) in [
        ("Name", "p-a-1"),
        ("CPUPerc", "40.00%"),
        ("MemUsage", "2MiB / 10MiB"),
        ("MemPerc", "20.00%"),
        ("NetIO", "1.5kB / 20B"),
        ("PIDs", "3"),
    ] {
        assert_eq!(row[field], text, "{field}");
    }
    let requests = engine.requests(&["commit", "-m", "note", "--pause=false", "a", "x:1"]);
    let made = posts(&requests)[0].to_owned();
    for part in [
        "container=id-p-a-1",
        "pause=false",
        "repo=x",
        "tag=1",
        "comment=note",
    ] {
        assert!(made.contains(part), "{made}");
    }
    let out = engine.run(&["export", "a"]);
    assert_eq!(out.stdout, b"\"archive\"");
    // Only images that this project builds and names.
    let requests = engine.requests(&["push"]);
    let posts = posts(&requests);
    assert!(
        posts.len() == 1 && posts[0].ends_with("push?tag=2"),
        "{posts:?}"
    );
}

#[test]
fn every_command_explains_itself_without_a_file() {
    let engine = Engine::new("services: {a: {image: i}}\n");
    let empty = engine.dir.join("empty");
    fs::create_dir(&empty).unwrap();
    for command in [
        "attach", "build", "commit", "cp", "create", "down", "events", "exec", "export", "images",
        "kill", "logs", "ls", "pause", "port", "ps", "pull", "push", "restart", "rm", "run",
        "scale", "start", "stats", "stop", "top", "unpause", "up", "version", "volumes", "wait",
        "watch",
    ] {
        let out = engine.elsewhere("empty", &[command, "--help"]);
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(0), "{command}: {out:?}");
        assert!(
            text.starts_with("usage: bolt compose "),
            "{command}: {out:?}"
        );
    }
}

#[test]
fn kept_variables_go_with_the_volumes() {
    let engine = Engine::new("services: {a: {image: i, environment: {V: \"${V:-none}\"}}}\n");
    let kept = || String::from_utf8(engine.run(&["env"]).stdout).unwrap();
    engine.requests(&["env", "set", "V=kept"]);
    let body = engine.created(&["up", "-d"], "p-a-1");
    assert_eq!(body["Env"], json!(["V=kept"]));
    engine.requests(&["down"]);
    assert_eq!(kept(), "V\n");
    engine.requests(&["down", "-v"]);
    assert_eq!(kept(), "");
}
