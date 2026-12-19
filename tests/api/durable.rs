//! Containers belong to the store, not to one server process. They stay until
//! they are removed, with their files, settings and last result.
use super::*;

impl Server {
    /// Start another server on the same store. Forced means that the old one
    /// gets no chance to write anything, as after a crash.
    pub(super) fn replace(&mut self, forced: bool, options: &[&str]) {
        if forced {
            self.process.kill().unwrap();
            self.process.wait().unwrap();
            let _ = fs::remove_file(self.base.join("api.sock"));
        } else {
            self.shutdown();
        }
        self.process = Self::spawn(&self.base, options);
        self.await_socket();
    }

    pub(super) fn finish(&self, job: &str) -> Value {
        self.call("POST", &format!("{job}/wait"), 200)["StatusCode"].clone()
    }

    /// Records reach the store shortly after the change that they describe.
    pub(super) fn records_settle(&self) {
        thread::sleep(Duration::from_millis(300));
    }

    pub(super) fn entries(&self, directory: &str) -> Vec<String> {
        if directory == "writable" {
            // Containers share a few folders there.
            let inner = |number: u32| {
                let shelf = format!("writable/{number}");
                let names = self.entries(&shelf).into_iter();
                names.map(move |name| format!("{number}/{name}"))
            };
            return (0..16).flat_map(inner).collect();
        }
        let Ok(found) = fs::read_dir(self.base.join(directory)) else {
            return Vec::new();
        };
        found
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name != "lock" && name != "writing")
            .collect()
    }

    pub(super) fn eventually_empty(&self, directory: &str) {
        let deadline = Instant::now() + TIMEOUT;
        while !self.entries(directory).is_empty() {
            assert!(
                Instant::now() < deadline,
                "{directory} still has {:?}",
                self.entries(directory)
            );
            thread::sleep(Duration::from_millis(5));
        }
    }
}

const COUNT: &str = r#"
    n=$(cat /data.txt 2>/dev/null || echo 0)
    n=$((n + 1))
    echo "$n" >/data.txt
    rm -rf /etc/replaced && mkdir /etc/replaced && echo "$n" >/etc/replaced/value
    exit "$n"
"#;

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn containers_survive_a_server_restart_until_removal() {
    for forced in [false, true] {
        let mut server = Server::with_demo(if forced { "durable-kill" } else { "durable" });
        let body = json!({
            "Image":"demo", "Cmd":["sh","-c",COUNT], "Env":["COLOR=blue"],
            "Labels":{"team":"web"}, "Hostname":"counter", "StopSignal":"INT",
            "HostConfig":{"NetworkMode":"none"}
        });
        let create = server.request(
            "POST",
            "/v1.44/containers/create?name=counter",
            &body.to_string(),
        );
        let id = read_reply(create, 201)["Id"].as_str().unwrap().to_owned();
        let job = format!("/containers/{id}");
        let idle = server.create(&["sh", "-c", COUNT], json!({"NetworkMode":"none"}));
        server.call("POST", &format!("{job}/start"), 204);
        assert_eq!(server.finish(&job), 1);
        server.records_settle();
        let before = server.call("GET", &format!("{job}/json"), 200);
        let listed = server.call("GET", "/containers/json?all=1", 200);

        server.replace(forced, &[]);
        let after = server.call("GET", "/containers/counter/json", 200);
        assert_eq!(before, after);
        let mut again = server.call("GET", "/containers/json?all=1", 200);
        for (row, old) in again
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .zip(listed.as_array().unwrap())
        {
            row["Status"] = old["Status"].clone();
        }
        assert_eq!(listed, again);
        // The tag may name another image by now.
        fs::remove_file(server.base.join("tags/demo")).unwrap();
        for expected in [2, 3] {
            server.call("POST", &format!("{job}/start"), 204);
            assert_eq!(server.finish(&job), expected);
            server.records_settle();
            server.replace(forced, &[]);
        }
        // Its files stay, too, although it never ran on the first server.
        for expected in [1, 2] {
            server.call("POST", &format!("{idle}/start"), 204);
            assert_eq!(server.finish(&idle), expected);
            server.records_settle();
            server.replace(forced, &[]);
        }

        for path in [&job, &idle] {
            server.call("DELETE", path, 204);
        }
        server.eventually_empty("containers");
        server.eventually_empty("writable");
        server.replace(forced, &[]);
        server.call("GET", &format!("{job}/json"), 404);
        server.shutdown();
    }
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn containers_keep_their_unnamed_volumes_across_server_restarts() {
    for forced in [false, true] {
        let mut server = Server::with_demo(if forced { "volumes-kill" } else { "volumes" });
        // The named volume starts with files of the image. They must not come
        // back once the container has deleted them.
        let script = "echo x >>/data/log; filled=0
            test -z \"$(ls /etc/apk)\" || filled=1; rm -rf /etc/apk/*
            exit $(($(wc -l </data/log) * 10 + filled))";
        let body = json!({
            "Image":"demo", "Cmd":["sh","-c",script], "Volumes":{"/data":{}},
            "HostConfig":{"NetworkMode":"none", "Binds":["named:/etc/apk"]}
        });
        let create = server.request("POST", "/v1.44/containers/create", &body.to_string());
        let id = read_reply(create, 201)["Id"].as_str().unwrap().to_owned();
        let job = format!("/containers/{id}");
        let mounts = server.call("GET", &format!("{job}/json"), 200)["Mounts"].clone();
        assert_eq!(server.entries("volumes").len(), 2);
        let follower = server.create(
            &["sh", "-c", "exit $(wc -l </data/log)"],
            json!({"NetworkMode":"none", "VolumesFrom":[id]}),
        );
        server.records_settle();
        for expected in [11, 20, 30] {
            server.call("POST", &format!("{job}/start"), 204);
            assert_eq!(server.finish(&job), expected);
            server.records_settle();
            server.replace(forced, &[]);
            let found = server.call("GET", &format!("{job}/json"), 200)["Mounts"].clone();
            assert_eq!(found, mounts);
        }
        server.call("POST", &format!("{follower}/start"), 204);
        assert_eq!(server.finish(&follower), 3);
        server.call("DELETE", &follower, 204);
        server.call("DELETE", &format!("{job}?v=1"), 204);
        let deadline = Instant::now() + TIMEOUT;
        while server.entries("volumes") != ["named"] {
            assert!(Instant::now() < deadline, "{:?}", server.entries("volumes"));
            thread::sleep(Duration::from_millis(5));
        }
        server.shutdown();
    }
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn running_containers_stop_with_the_server_and_keep_their_files() {
    let mut server = Server::with_demo("durable-running");
    let script = "echo kept >>/kept; test $(wc -l </kept) = 1 || exit 7; sleep 60";
    let job = server.launch(&["sh", "-c", script]);
    let deadline = Instant::now() + TIMEOUT;
    let ready = json!({"Cmd":["test","-s","/kept"],"AttachStdout":true});
    loop {
        let exec = server.exec_create(&job, ready.clone());
        read_reply(
            server.request("POST", &format!("{exec}/start"), r#"{"Detach":true}"#),
            200,
        );
        thread::sleep(Duration::from_millis(50));
        if server.call("GET", &format!("{exec}/json"), 200)["ExitCode"] == 0 {
            break;
        }
        assert!(Instant::now() < deadline, "the container never wrote");
    }
    server.records_settle();
    server.replace(true, &[]);
    let state = &server.call("GET", &format!("{job}/json"), 200)["State"];
    assert_eq!(state["Status"], "exited");
    assert_eq!(state["ExitCode"], 255);
    assert_ne!(state["FinishedAt"], "0001-01-01T00:00:00Z");
    server.call("POST", &format!("{job}/start"), 204);
    assert_eq!(server.finish(&job), 7);
    server.shutdown();
}

/// Keep the mount of a running container, as the helper of a stopped server
/// does for as long as the disk is busy.
pub(super) fn hold_files(server: &Server, job: &str) -> fs::File {
    let pid = server.call("GET", &format!("{job}/json"), 200)["State"]["Pid"].clone();
    fs::File::open(format!("/proc/{pid}/root")).unwrap()
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn only_the_same_container_waits_for_the_mount_of_an_earlier_server() {
    let script = "echo run >>/runs; n=$(wc -l </runs); [ $n = 1 ] || exit $n; exec sleep 60";
    for forced in [false, true] {
        let mut server = Server::with_demo(if forced {
            "durable-held-kill"
        } else {
            "durable-held"
        });
        let jobs = [(); 4].map(|()| server.launch(&["sh", "-c", script]));
        let layers = server.base.join("writable");
        let runs = |name: &String| fs::read_to_string(layers.join(name).join("upper/runs"));
        let deadline = Instant::now() + TIMEOUT;
        let mut names = Vec::new();
        while names.len() < jobs.len() {
            assert!(Instant::now() < deadline, "the containers never wrote");
            thread::sleep(Duration::from_millis(5));
            names = server.entries("writable");
            names.retain(|name| runs(name).is_ok_and(|text| text == "run\n"));
        }
        let held = jobs.each_ref().map(|job| hold_files(&server, job));
        server.records_settle();
        if forced {
            server.process.kill().unwrap();
            server.process.wait().unwrap();
            fs::remove_file(server.base.join("api.sock")).unwrap();
        } else {
            server.shutdown();
        }
        let messages = server.base.join("messages");
        server.process = Server::command(&server.base, &[])
            .stderr(fs::File::create(&messages).unwrap())
            .spawn()
            .unwrap();
        server.await_socket();

        let [waiting, removed, stopped, killed] = &jobs;
        server.call("POST", &format!("{waiting}/start"), 204);
        // Every way to give up works at once.
        let started = Instant::now();
        server.call("POST", &format!("{killed}/start"), 204);
        server.call("POST", &format!("{killed}/kill"), 204);
        assert_eq!(server.finish(killed), 137);
        server.call("DELETE", removed, 204);
        server.call("POST", &format!("{stopped}/start"), 204);
        server.call("POST", &format!("{stopped}/stop"), 204);
        assert_eq!(server.finish(stopped), 137);
        server.call("POST", &format!("{stopped}/start"), 204);
        server.call("DELETE", &format!("{stopped}?force=1"), 204);
        assert!(started.elapsed() < Duration::from_secs(2));
        let other = server.launch(&["true"]);
        assert_eq!(server.finish(&other), 0);
        // A long wait is explained once, for this container only.
        let deadline = Instant::now() + TIMEOUT;
        let explained = || fs::read_to_string(&messages).unwrap();
        while !explained().contains("waits for its files") {
            assert!(Instant::now() < deadline, "{}", explained());
            thread::sleep(Duration::from_millis(20));
        }
        thread::sleep(Duration::from_millis(600));
        assert_eq!(explained().matches("waits for its files").count(), 1);
        assert!(explained().contains(waiting.rsplit('/').next().unwrap()));
        // A server that stops does not wait for it either.
        let started = Instant::now();
        // SAFETY: the server is a child of this test.
        unsafe { libc::kill(server.process.id() as _, libc::SIGTERM) };
        assert!(server.process.wait().unwrap().success());
        assert!(started.elapsed() < Duration::from_secs(5));
        server.process = Server::command(&server.base, &[]).spawn().unwrap();
        server.await_socket();
        server.call("POST", &format!("{waiting}/start"), 204);
        // Nobody used, changed or deleted any of the files until now.
        for name in &names {
            assert_eq!(runs(name).unwrap(), "run\n");
        }
        drop(held);
        assert_eq!(server.finish(waiting), 2);
        for job in [waiting, killed, &other] {
            server.call("DELETE", job, 204);
        }
        server.eventually_empty("containers");
        server.eventually_empty("writable");
        server.shutdown();
    }
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn disposable_and_removed_containers_leave_nothing_behind() {
    let mut server = Server::with_demo("durable-disposable");
    let job = server.create(
        &["sh", "-c", "echo data >/file; sleep 60"],
        json!({"NetworkMode":"none","AutoRemove":true}),
    );
    server.call("POST", &format!("{job}/start"), 204);
    server.records_settle();
    assert_eq!(server.entries("containers"), Vec::<String>::new());
    assert_eq!(server.entries("writable"), Vec::<String>::new());
    let full = server.launch(&[
        "sh",
        "-c",
        "mkdir -p /many; for i in 1 2 3 4 5 6 7 8 9; do mkdir /many/$i; echo $i >/many/$i/f; done; chmod 0 /many/3",
    ]);
    assert_eq!(server.finish(&full), 0);
    server.call("DELETE", &full, 204);
    server.eventually_empty("containers");
    server.eventually_empty("writable");
    server.replace(true, &[]);
    server.call("GET", &format!("{job}/json"), 404);
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn a_restart_restores_networks_volumes_ports_and_bind_checks() {
    let mut server = Server::with_demo("durable-resources");
    let shared = env::temp_dir().join(format!("bolt-durable-share-{}", std::process::id()));
    fs::create_dir_all(&shared).unwrap();
    let grant = ["--allow-bind", shared.to_str().unwrap()];
    server.replace(false, &grant);
    let network = r#"{"Name":"backend","Internal":true,"Labels":{"a":"b"}}"#;
    let created = read_reply(server.request("POST", "/networks/create", network), 201);
    let bound = server.create(
        &[
            "sh",
            "-c",
            "echo bind >>/shared/out; echo volume >>/cache/out",
        ],
        json!({"NetworkMode":"backend","Binds":[
            format!("{}:/shared", shared.display()), "data:/cache"]}),
    );
    server.records_settle();
    server.replace(true, &[]);
    let restored = server.call("GET", "/networks/backend", 200);
    assert_eq!(restored["Id"], created["Id"]);
    assert_eq!(restored["Labels"]["a"], "b");
    let inspected = server.call("GET", &format!("{bound}/json"), 200);
    assert_eq!(inspected["HostConfig"]["NetworkMode"], "backend");
    assert_eq!(inspected["Mounts"].as_array().unwrap().len(), 2);
    // This server was started without access to the directory.
    server.call("POST", &format!("{bound}/start"), 409);
    assert!(!shared.join("out").exists());
    // The container still protects its volume.
    server.call("DELETE", "/volumes/data", 409);
    server.replace(false, &grant);
    server.call("POST", &format!("{bound}/start"), 204);
    assert_eq!(server.finish(&bound), 0);
    assert_eq!(fs::read_to_string(shared.join("out")).unwrap(), "bind\n");
    assert_eq!(
        fs::read_to_string(server.base.join("volumes/data/out")).unwrap(),
        "volume\n"
    );
    server.call("DELETE", &bound, 204);
    server.call("DELETE", "/networks/backend", 204);
    server.replace(false, &grant);
    server.call("GET", "/networks/backend", 404);
    server.shutdown();
    fs::remove_dir_all(shared).unwrap();
}

#[test]
fn one_server_owns_the_containers_of_a_store() {
    let mut server = Server::start("durable-owner");
    let output = Command::new(env!("CARGO_BIN_EXE_bolt"))
        .env("BOLT_HOME", &server.base)
        .args(["serve", "--socket"])
        .arg(server.base.join("other.sock"))
        .output()
        .unwrap();
    assert!(!output.status.success());
    let message = String::from_utf8(output.stderr).unwrap();
    assert!(message.contains("another server"), "{message}");
    server.call("GET", "/version", 200);
    server.shutdown();
}

/// A file in place of a directory fails like a full or read-only disk, also
/// for a server with every privilege.
struct Obstacle([PathBuf; 2]);

impl Obstacle {
    fn new(server: &Server, name: &str) -> Self {
        let paths = [name, "away"].map(|name| server.base.join(name));
        fs::rename(&paths[0], &paths[1]).unwrap();
        fs::write(&paths[0], "").unwrap();
        Self(paths)
    }
}

impl Drop for Obstacle {
    fn drop(&mut self) {
        fs::remove_file(&self.0[0]).unwrap();
        fs::rename(&self.0[1], &self.0[0]).unwrap();
    }
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn a_name_that_cannot_be_saved_is_refused_and_a_container_is_saved_later() {
    let mut server = Server::with_demo("durable-full");
    let body = json!({"Image":"demo","Cmd":["true"],"HostConfig":{"NetworkMode":"none"}});
    let create = |server: &Server, name: &str| {
        let path = format!("/containers/create?name={name}");
        let reply = server.request("POST", &path, &body.to_string());
        let id = read_reply(reply, 201)["Id"].as_str().unwrap().to_owned();
        format!("/containers/{id}")
    };
    let name = |server: &Server, job: &str| {
        server.call("GET", &format!("{job}/json"), 200)["Name"].clone()
    };
    let job = create(&server, "before");
    server.records_settle();
    let full = Obstacle::new(&server, "containers");
    let refused = server.call("POST", &format!("{job}/rename?name=after"), 500);
    let message = refused["message"].as_str().unwrap();
    assert!(message.contains("could not save"), "{message}");
    assert_eq!(name(&server, &job), "/before");
    // Its client already has the answer when the record is due.
    let late = create(&server, "late");
    server.records_settle();
    drop(full);

    server.call("POST", &format!("{job}/rename?name=after"), 204);
    let id = late.rsplit('/').next().unwrap();
    let deadline = Instant::now() + 3 * TIMEOUT;
    while !server
        .entries("containers")
        .iter()
        .any(|f| f.starts_with(id))
    {
        assert!(Instant::now() < deadline, "the record was never saved");
        thread::sleep(Duration::from_millis(50));
    }
    // A change is in the store as soon as its client knows.
    server.call("POST", &format!("{job}/rename?name=again"), 204);
    server.replace(true, &[]);
    assert_eq!(name(&server, &job), "/again");
    assert_eq!(name(&server, &late), "/late");
    server.shutdown();
}

#[test]
#[ignore = "requires Linux user namespaces and bridge support"]
fn a_network_that_cannot_be_saved_is_refused() {
    let mut server = Server::start("durable-full-network");
    let network = r#"{"Name":"backend","Internal":true}"#;
    let create = |server: &Server, status| {
        read_reply(server.request("POST", "/networks/create", network), status)
    };
    // The listener binds before the daemon restores its network records.
    // Wait for a real response before obstructing the storage directory so
    // we exercise a failed write, not a failed startup.
    server.call("GET", "/networks/backend", 404);
    let full = Obstacle::new(&server, "networks");
    create(&server, 500);
    server.call("GET", "/networks/backend", 404);
    drop(full);
    create(&server, 201);
    let full = Obstacle::new(&server, "networks");
    server.call("DELETE", "/networks/backend", 500);
    server.call("GET", "/networks/backend", 200);
    drop(full);
    server.replace(true, &[]);
    server.call("GET", "/networks/backend", 200);
    server.call("DELETE", "/networks/backend", 204);
    server.replace(true, &[]);
    server.call("GET", "/networks/backend", 404);
    server.shutdown();
}

/// The launcher can still be creating the files of a container, or a prepared
/// worker its own, while the server already gives them up.
#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn no_files_stay_behind_when_a_launch_is_cut_short() {
    let mut server = Server::with_demo("durable-cut");
    for _ in 0..50 {
        let job = server.launch(&["sleep", "60"]);
        server.call("DELETE", &format!("{job}?force=1"), 204);
    }
    server.eventually_empty("writable");
    server.launch(&["sleep", "60"]);
    server.shutdown();
    server.process = Server::spawn(&server.base, &[]);
    server.await_socket();
    let jobs = server.call("GET", "/containers/json?all=1", 200);
    assert_eq!(jobs.as_array().unwrap().len(), 1);
    let job = format!("/containers/{}", jobs[0]["Id"].as_str().unwrap());
    server.call("DELETE", &job, 204);
    server.eventually_empty("writable");
    server.shutdown();
}

#[test]
fn an_unreadable_record_is_reported_and_kept() {
    let mut server = Server::start("durable-damaged");
    server.shutdown();
    let record = server
        .base
        .join("containers")
        .join(format!("{}.1.json", "a".repeat(64)));
    let layer = server.base.join("writable/1/1-1/upper");
    fs::create_dir_all(&layer).unwrap();
    fs::write(&record, "{").unwrap();
    server.process = Server::spawn(&server.base, &[]);
    server.await_socket();
    assert_eq!(server.call("GET", "/containers/json?all=1", 200), json!([]));
    assert!(record.exists() && layer.exists());
    server.shutdown();
}

/// The disk can lose the last changes when the power fails.
#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn an_older_record_replaces_a_damaged_one() {
    let mut server = Server::with_demo("durable-older");
    let job = server.create(&["sh", "-c", COUNT], json!({"NetworkMode":"none"}));
    let id = job.rsplit('/').next().unwrap();
    let records = |server: &Server| {
        let mut names = server.entries("containers");
        names.sort();
        names
    };
    let only = |server: &Server, number: u32| {
        let deadline = Instant::now() + TIMEOUT;
        while records(server) != [format!("{id}.{number}.json")] {
            assert!(Instant::now() < deadline, "{:?}", records(server));
            thread::sleep(Duration::from_millis(5));
        }
    };
    only(&server, 1);
    server.call("POST", &format!("{job}/start"), 204);
    assert_eq!(server.finish(&job), 1);
    server.records_settle();
    let numbers = records(&server);
    let newest = numbers.iter().map(|name| name.split('.').nth(1).unwrap());
    let newest: u32 = newest.map(|n| n.parse().unwrap()).max().unwrap();
    only(&server, newest);
    server.shutdown();
    let directory = server.base.join("containers");
    fs::write(directory.join(format!("{id}.{}.json", newest + 1)), "").unwrap();
    // Its files are unknown to every intact record. Nobody may delete them.
    let unknown = server.base.join("writable/1/1-1/upper");
    fs::create_dir_all(&unknown).unwrap();
    server.process = Server::spawn(&server.base, &[]);
    server.await_socket();
    let state = server.call("GET", &format!("{job}/json"), 200);
    assert_eq!(state["State"]["ExitCode"], 1);
    // The server writes a new record before it deletes the others.
    only(&server, newest + 2);
    assert!(unknown.exists());
    server.replace(false, &[]);
    server.call("POST", &format!("{job}/start"), 204);
    assert_eq!(server.finish(&job), 2);
    server.call("DELETE", &job, 204);
    server.eventually_empty("containers");
    server.eventually_empty("writable");
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS, Linux user namespaces and Docker CLI"]
fn docker_client_finds_its_containers_again() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let mut server = Server::with_demo("durable-cli");
    docker(
        &server,
        &[
            "run",
            "--name",
            "web",
            "--network",
            "none",
            "demo",
            "sh",
            "-c",
            "n=$(cat /n 2>/dev/null || echo 0); echo $((n + 1)) | tee /n",
        ],
    );
    server.replace(false, &[]);
    assert_eq!(docker(&server, &["start", "web"]), "web\n");
    assert_eq!(docker(&server, &["wait", "web"]), "0\n");
    assert_eq!(docker(&server, &["logs", "web"]), "1\n2\n");
    assert_eq!(
        docker(&server, &["ps", "-a", "--format", "{{.Names}}"]),
        "web\n"
    );
    docker(&server, &["rm", "web"]);
    assert_eq!(docker(&server, &["ps", "-aq"]), "");
    server.shutdown();
}

/// Helpers of a killed server keep its lock until they end. The next server
/// waits for them instead of refusing the store.
#[test]
#[ignore = "requires Linux"]
fn a_new_server_waits_for_the_helpers_of_a_killed_one() {
    let mut server = Server::start("durable-left-over");
    server.shutdown();
    // A shell takes the lock, leaves it to a child that ends a little later,
    // and dies.
    let status = Command::new("sh")
        .args([
            "-c",
            "exec 9>\"$1\"; flock -x 9; sleep 1.5 & kill -9 $$",
            "sh",
        ])
        .arg(server.base.join("containers/lock"))
        .status()
        .unwrap();
    assert!(!status.success());
    let started = Instant::now();
    server.process = Server::spawn(&server.base, &[]);
    server.await_socket();
    assert!(
        started.elapsed() > Duration::from_millis(500),
        "the server did not wait"
    );
    server.shutdown();
}
