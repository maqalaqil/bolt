//! Exercise Docker mount requests against the real daemon and rootless runtime.
use super::{docker, read_reply, tty, Server};
use serde_json::{json, Value};
use std::{
    env, fs,
    os::unix::fs::{symlink, DirBuilderExt, PermissionsExt},
    path::PathBuf,
    process::{Command, Stdio},
};

// Bind sources must be outside both BOLT_HOME and its socket directory.
struct Project(PathBuf);

impl Project {
    fn new(case: &str) -> Self {
        let root = env::temp_dir().join(format!("bolt-bind-{case}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        for name in ["work", "work-other"] {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(root.join(name))
                .unwrap();
        }
        Self(root)
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_owned()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn reject(server: &Server, mut host: Value) {
    host["NetworkMode"] = json!("none");
    let body = json!({"Image":"demo","Cmd":["true"],"HostConfig":host});
    read_reply(
        server.request("POST", "/containers/create", &body.to_string()),
        400,
    );
}

#[test]
fn daemon_rejects_unsafe_or_ambiguous_shares_before_serving() {
    let project = Project::new("grants");
    let socket = project.path("work-other/api.sock");
    let store = project.path("store");
    let work = project.path("work");
    let nested = project.path("work/source");
    let link = project.path("alias");
    let socket_parent = project.path("work-other");
    let file = project.path("work/file");
    // Spelling a path differently does not get around the store check.
    let climbing = project.path("work/../store");
    fs::create_dir(&nested).unwrap();
    fs::write(&file, "").unwrap();
    symlink(&work, &link).unwrap();
    for options in [
        vec!["--api-socket-alias", "/tmp/docker.sock"],
        vec![
            "--allow-api-socket",
            "--api-socket-alias",
            "proxy/docker.sock",
        ],
        vec![
            "--allow-api-socket",
            "--api-socket-alias",
            "/tmp/other.sock",
        ],
        vec![
            "--allow-api-socket",
            "--api-socket-alias",
            "/tmp/../docker.sock",
        ],
        vec![
            "--allow-api-socket",
            "--api-socket-alias",
            "/a/docker.sock",
            "--api-socket-alias",
            "/b/docker.sock",
            "--api-socket-alias",
            "/c/docker.sock",
        ],
        vec!["--allow-bind", "relative"],
        vec!["--allow-bind", &link],
        vec!["--allow-bind", &work, "--allow-bind-ro", &nested],
        vec!["--allow-bind-ro", &nested, "--allow-bind", &work],
        vec!["--allow-bind", &store],
        vec!["--allow-bind-ro", &socket_parent],
        vec!["--allow-bind-ro", &file],
        vec!["--allow-bind", &climbing],
    ] {
        let mut client = tty::Client(
            Command::new(env!("CARGO_BIN_EXE_bolt"))
                .env("BOLT_HOME", &store)
                .args(["serve", "--socket", &socket])
                .args(&options)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let status = client
            .wait()
            .unwrap_or_else(|| panic!("daemon accepted {options:?}"));
        assert_eq!(status.code(), Some(125), "{options:?}");
        assert!(!std::path::Path::new(&socket).exists());
    }
}

#[test]
fn proxy_aliases_require_a_private_listener_directory() {
    let project = Project::new("proxy-private");
    let socket = project.path("work-other/api.sock");
    fs::set_permissions(
        project.path("work-other"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let mut client = tty::Client(
        Command::new(env!("CARGO_BIN_EXE_bolt"))
            .env("BOLT_HOME", project.path("store"))
            .args([
                "serve",
                "--socket",
                &socket,
                "--allow-api-socket",
                "--api-socket-alias",
                "/tmp/docker.sock",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let status = client.wait().expect("daemon accepted a public directory");
    assert_eq!(status.code(), Some(125));
    let mut error = String::new();
    std::io::Read::read_to_string(client.0.stderr.as_mut().unwrap(), &mut error).unwrap();
    assert!(error.contains("private 0700 socket directory"), "{error}");
    assert!(!std::path::Path::new(&socket).exists());
}

#[test]
fn unsafe_and_unsupported_mounts_fail_before_lookup_or_creation() {
    let project = Project::new("options");
    let work = project.path("work");
    let mut server = Server::start("bind-closed");
    reject(&server, json!({"Binds":[format!("{work}:/data:ro")]}));
    reject(
        &server,
        json!({"Mounts":[{"Type":"bind","Source":work,"Target":"/data","ReadOnly":true}]}),
    );
    for host in [
        json!({"Binds":["/proc/data"]}),
        json!({"Binds":["cache:/data:odd"]}),
        json!({"Binds":["cache:/data:ro,rw"]}),
        json!({"Binds":["cache:/proc/private"]}),
        json!({"Binds":["cache:/data","another:/data/"]}),
        json!({"Binds":["cache:/data/../proc/private"]}),
        json!({"Binds":["cache:/data"],"Mounts":[{"Type":"volume","Source":"other","Target":"/data"}]}),
        json!({"Mounts":[{"Type":"tmpfs","Target":"/proc/data"}]}),
        json!({"Mounts":[{"Type":"tmpfs","Source":"x","Target":"/data"}]}),
        json!({"Mounts":[{"Type":"tmpfs","Target":"/data","TmpfsOptions":{"Options":[["exec"]]}}]}),
        json!({"Mounts":[{"Type":"tmpfs","Target":"/data","TmpfsOptions":{"Mode":4096}}]}),
        json!({"Tmpfs":["/data"]}),
        json!({"Tmpfs":{"/data":"size=big"}}),
        json!({"Tmpfs":{"/data":"dev"}}),
        json!({"Tmpfs":{"/data":""},"Binds":["cache:/data"]}),
        json!({"Mounts":[{"Type":"bind","Target":"/data"}]}),
        json!({"Mounts":[{"Type":"volume","Source":"/tmp","Target":"/data"}]}),
        json!({"Mounts":[{"Type":"volume","Source":"cache","Target":"/data","ReadOnly":"false"}]}),
        json!({"Mounts":[{"Type":"volume","Source":"cache","Target":"/data","VolumeOptions":{"DriverConfig":{"Name":"remote"}}}]}),
    ] {
        reject(&server, host);
    }
    for volumes in [
        json!(["/data"]),
        json!({"data":{}}),
        json!({"/dev/x":{}}),
        json!({"/data":1}),
    ] {
        let body = json!({"Image":"demo","Cmd":["true"],"Volumes":volumes,"HostConfig":{"NetworkMode":"none"}});
        read_reply(
            server.request("POST", "/containers/create", &body.to_string()),
            400,
        );
    }
    assert!(!server.base.join("volumes/cache").exists());
    server.shutdown();

    let mut server = Server::start_options("bind-policy", &["--allow-bind-ro", &work]);
    fs::write(project.0.join("work/file"), "hello").unwrap();
    symlink(project.0.join("work-other"), project.0.join("work/link")).unwrap();
    reject(&server, json!({"Binds":[format!("{work}:/data:rw")]}));
    reject(
        &server,
        json!({"Mounts":[{"Type":"bind","Source":work,"Target":"/data"}]}),
    );
    for name in [
        "work-other",
        "work/../work-other",
        "work/missing",
        "work/file/below",
        "work/link",
    ] {
        let source = project.path(name);
        reject(&server, json!({"Binds":[format!("{source}:/data:ro")]}));
        reject(
            &server,
            json!({"Mounts":[{"Type":"bind","Source":source,"Target":"/data","ReadOnly":true}]}),
        );
    }
    reject(
        &server,
        json!({"Mounts":[{"Type":"bind","Source":work,"Target":"/data","ReadOnly":true,"BindOptions":{"Propagation":"rshared"}}]}),
    );
    assert!(!project.0.join("work/missing").exists());
    assert_eq!(server.call("GET", "/containers/json?all=1", 200), json!([]));
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS, Linux user namespaces and mount_setattr"]
fn bind_sources_are_rechecked_at_start_and_writes_reach_only_shared_paths() {
    let project = Project::new("swap");
    let work = project.path("work");
    let input = project.path("work/input");
    fs::create_dir(&input).unwrap();
    let mut server = Server::with_demo_options("bind-check", &["--allow-bind", &work]);
    let job = server.create(
        &["sh", "-ec", "touch /dst/unexpected"],
        json!({
            "NetworkMode":"none", "Binds":[format!("{input}:/dst")]
        }),
    );
    fs::rename(&input, project.0.join("work/saved")).unwrap();
    symlink(project.0.join("work-other"), &input).unwrap();
    server.call("POST", &format!("{job}/start"), 204);
    assert_eq!(
        server.call("POST", &format!("{job}/wait"), 200)["StatusCode"],
        125
    );
    for name in ["work-other/unexpected", "work/saved/unexpected"] {
        assert!(!project.0.join(name).exists());
    }

    let job = server.create(
        &["sh", "-ec", "echo saved >/out/message"],
        json!({
            "NetworkMode":"none", "Mounts":[{"Type":"bind","Source":work,"Target":"/out",
                "BindOptions":{"Propagation":"rprivate","NonRecursive":true}}]
        }),
    );
    server.call("POST", &format!("{job}/start"), 204);
    assert_eq!(
        server.call("POST", &format!("{job}/wait"), 200)["StatusCode"],
        0
    );
    assert_eq!(
        fs::read(project.0.join("work/message")).unwrap(),
        b"saved\n"
    );
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS, Linux user namespaces and mount_setattr"]
fn docker_mounts_persist_across_containers_and_report_effective_modes() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let project = Project::new("docker");
    let work = project.path("work");
    let source = project.path("work/project files");
    fs::create_dir(&source).unwrap();
    fs::write(project.0.join("work/project files/input"), b"one\n").unwrap();
    let mut server = Server::with_demo_options("mount-client", &["--allow-bind-ro", &work]);
    let write = r#"
        if touch /src/new 2>/dev/null; then exit 71; fi
        cp /src/input /data/kept
        cat /data/kept
    "#;
    let out = docker(
        &server,
        &[
            "run",
            "--network",
            "none",
            "--pull",
            "never",
            "--name",
            "writer",
            "-v",
            "cache:/data",
            "-v",
            &format!("{source}:/src:ro"),
            "demo",
            "sh",
            "-ec",
            write,
        ],
    );
    assert_eq!(out, "one\n");
    let raw = docker(
        &server,
        &["inspect", "--format", "{{json .Mounts}}", "writer"],
    );
    let mounts: Vec<Value> = serde_json::from_str(&raw).unwrap();
    assert_eq!(mounts.len(), 2);
    let volume = mounts.iter().find(|m| m["Destination"] == "/data").unwrap();
    assert_eq!(volume["Type"], "volume");
    assert_eq!(volume["Name"], "cache");
    assert_eq!(volume["RW"], true);
    let bind = mounts.iter().find(|m| m["Destination"] == "/src").unwrap();
    assert_eq!(bind["Type"], "bind");
    assert_eq!(bind["Source"], source);
    assert_eq!(bind["RW"], false);
    let list = server.call("GET", "/containers/json?all=1", 200);
    assert_eq!(
        list[0]["Mounts"],
        server.call("GET", "/containers/writer/json", 200)["Mounts"]
    );
    let summary = docker(
        &server,
        &["ps", "-a", "--no-trunc", "--format", "{{.Mounts}}"],
    );
    assert!(
        summary.contains("cache") && summary.contains(&source),
        "{summary}"
    );
    for (filter, expected) in [
        ("volume=cache", "writer\n"),
        ("volume=/data", "writer\n"),
        ("volume=not-cache", ""),
        ("volume=/data-extra", ""),
    ] {
        assert_eq!(
            docker(
                &server,
                &["ps", "-a", "--filter", filter, "--format", "{{.Names}}"]
            ),
            expected,
            "{filter}"
        );
    }
    // -v requests cleanup of anonymous volumes. The named volume must survive.
    assert_eq!(docker(&server, &["rm", "-v", "writer"]), "writer\n");
    server.call("GET", "/containers/writer/json", 404);

    let read = r#"
        cmp /src/input /data/kept
        if touch /data/new 2>/dev/null || touch /src/new 2>/dev/null; then exit 72; fi
        cat /data/kept
    "#;
    let out = docker(
        &server,
        &[
            "run",
            "--network",
            "none",
            "--pull",
            "never",
            "--rm",
            "--mount",
            "type=volume,src=cache,target=/data,readonly,volume-nocopy",
            "--mount",
            &format!("type=bind,source={source},target=/src,readonly"),
            "demo",
            "sh",
            "-ec",
            read,
        ],
    );
    assert_eq!(out, "one\n");
    assert!(!project.0.join("work/project files/new").exists());
    assert!(!server.base.join("volumes/cache/new").exists());
    assert_eq!(
        docker(
            &server,
            &[
                "run",
                "--network",
                "none",
                "--pull",
                "never",
                "--rm",
                "-v",
                "cache:/data:rw,nocopy",
                "demo",
                "cat",
                "/data/kept",
            ]
        ),
        "one\n"
    );
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS, Linux user namespaces and mount_setattr"]
fn docker_mounts_single_files_and_nested_targets() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let project = Project::new("file");
    let work = project.path("work");
    let config = project.path("work/app.conf");
    fs::write(&config, "configured\n").unwrap();
    let mut server = Server::with_demo_options("file-client", &["--allow-bind", &work]);
    let script = "cat /data/conf/app.conf; echo x >/data/conf/state; ! echo x >/data/conf/app.conf";
    for name in ["first", "second"] {
        let out = docker(
            &server,
            &[
                "run",
                "--network",
                "none",
                "--pull",
                "never",
                "--name",
                name,
                "-v",
                &format!("{config}:/data/conf/app.conf:ro"),
                "--mount",
                "type=volume,src=cache,dst=/data/",
                "demo",
                "sh",
                "-ec",
                script,
            ],
        );
        assert_eq!(out, "configured\n");
    }
    let format = "{{range .Mounts}}{{.Type}} {{.Destination}} {{.RW}},{{end}}";
    let shown = docker(&server, &["inspect", "--format", format, "first"]);
    assert_eq!(shown, "bind /data/conf/app.conf false,volume /data true,\n");
    // The file is mounted again when the same container restarts.
    docker(&server, &["start", "first"]);
    assert_eq!(docker(&server, &["wait", "first"]), "0\n");
    assert_eq!(fs::read_to_string(&config).unwrap(), "configured\n");
    assert!(server.base.join("volumes/cache/conf/state").is_file());
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS, Linux user namespaces and mount_setattr"]
fn docker_volumes_start_with_image_content_only_when_created() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let mut server = Server::with_demo_options("content-client", &[]);
    let run = |name: &str, mount: &str, script: &str| {
        let options = ["run", "--network", "none", "--pull", "never", "--name"];
        let rest = [name, "--mount", mount, "demo", "sh", "-ec", script];
        docker(&server, &[&options[..], &rest].concat())
    };
    let script = "ls /etc/apk | wc -l; rm -rf /etc/apk/*";
    let filled = run("first", "type=volume,src=apk,dst=/etc/apk", script);
    assert_ne!(filled.trim(), "0");
    // The same container continues with its own, now empty, volume.
    docker(&server, &["start", "first"]);
    assert_eq!(docker(&server, &["wait", "first"]), "0\n");
    let logs = docker(&server, &["logs", "first"]);
    assert_eq!(logs.lines().last(), Some("0"), "{logs}");
    let bare = run(
        "bare",
        "type=volume,src=none,dst=/etc/apk,volume-nocopy",
        script,
    );
    assert_eq!(bare.trim(), "0");
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS, Linux user namespaces and mount_setattr"]
fn docker_removes_anonymous_volumes_only_on_request() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let mut server = Server::with_demo_options("anonymous", &[]);
    let run = |options: &[&str], script: &str| {
        let common = ["run", "--network", "none", "--pull", "never"];
        let rest = ["demo", "sh", "-ec", script];
        docker(&server, &[&common[..], options, &rest].concat())
    };
    let volumes = || docker(&server, &["volume", "ls", "-q"]);
    // A container started with --rm takes its volumes along, with their data.
    let write = "echo x >/one/data; echo x >/two/data; cat /etc/apk/arch >/dev/null";
    let mounts = [
        "-v",
        "/one",
        "--mount",
        "type=volume,dst=/two",
        "-v",
        "/etc/apk",
    ];
    run(&[&["--rm"][..], &mounts].concat(), write);
    assert_eq!(volumes(), "");
    // Without it they stay, also across a restart of the same container.
    run(
        &["--name", "kept", "-v", "/one", "-v", "named:/two"],
        "echo x >>/one/data",
    );
    docker(&server, &["start", "kept"]);
    docker(&server, &["wait", "kept"]);
    let list = volumes();
    assert_eq!(list.lines().count(), 2, "{list}");
    let name = list
        .lines()
        .find(|name| *name != "named")
        .unwrap()
        .to_owned();
    let data = server.base.join("volumes").join(&name).join("data");
    assert_eq!(fs::read(&data).unwrap(), b"x\nx\n");
    let labels = docker(
        &server,
        &["volume", "inspect", "-f", "{{json .Labels}}", &name],
    );
    assert_eq!(labels, "{\"com.docker.volume.anonymous\":\"\"}\n");
    let shown = docker(
        &server,
        &["inspect", "-f", "{{json .Config.Volumes}}", "kept"],
    );
    assert_eq!(shown, "{\"/one\":{}}\n");
    docker(&server, &["rm", "kept"]);
    assert_eq!(volumes(), list);
    // Another container can use it, and then protects it.
    let reuse = format!("{name}:/old");
    run(
        &["--name", "second", "-v", &reuse, "-v", "/one"],
        "cat /old/data",
    );
    docker(&server, &["volume", "prune", "--force"]);
    assert!(data.exists());
    docker(&server, &["rm", "-v", "second"]);
    assert_eq!(volumes(), list);
    let report = docker(&server, &["volume", "prune", "--force"]);
    assert!(report.contains(&name) && report.contains("4B"), "{report}");
    assert_eq!(volumes(), "named\n");
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS, Linux user namespaces and mount_setattr"]
fn docker_mounts_files_in_memory() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let mut server = Server::with_demo_options("tmpfs", &[]);
    let options = [
        "create", "--name", "memory", "--network", "none", "--pull", "never",
        "--tmpfs", "/a:size=1m,exec", "--tmpfs", "/tmp",
        "--mount", "type=tmpfs,dst=/b,tmpfs-size=4k,tmpfs-mode=700", "demo", "sh", "-ec",
        "stat -f -c %T /a /b /tmp; stat -c %a /a /b /tmp; grep -c ' /a rw,nosuid,nodev,relatime ' /proc/self/mountinfo
         ls /a; echo x >/a/file",
    ];
    docker(&server, &options);
    let shown = docker(
        &server,
        &[
            "inspect",
            "-f",
            "{{json .Mounts}} {{json .HostConfig.Tmpfs}}",
            "memory",
        ],
    );
    assert_eq!(
        shown,
        "[{\"Type\":\"tmpfs\",\"Source\":\"\",\"Destination\":\"/b\",\"Mode\":\"\",\"RW\":true,\"Propagation\":\"\"}] {\"/a\":\"size=1m,exec\",\"/tmp\":\"\"}\n"
    );
    // Every start has empty ones, and nothing reaches the store.
    for _ in 0..2 {
        docker(&server, &["start", "memory"]);
        assert_eq!(docker(&server, &["wait", "memory"]), "0\n");
    }
    // The first start creates /a, and the second one takes its mode. Docker
    // does the same.
    assert_eq!(
        docker(&server, &["logs", "memory"]),
        "tmpfs\ntmpfs\ntmpfs\n1777\n700\n1777\n1\ntmpfs\ntmpfs\ntmpfs\n755\n700\n1777\n1\n"
    );
    assert_eq!(docker(&server, &["volume", "ls", "-q"]), "");
    docker(&server, &["rm", "memory"]);
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS, Linux user namespaces and mount_setattr"]
fn grants_apply_to_the_real_path_of_a_source() {
    let project = Project::new("links");
    let work = project.path("work");
    symlink("inside", project.0.join("work/link")).unwrap();
    fs::create_dir(project.0.join("work/inside")).unwrap();
    symlink(project.0.join("work"), project.0.join("entry")).unwrap();
    symlink(project.0.join("work-other"), project.0.join("work/out")).unwrap();
    let mut server = Server::with_demo_options("links", &["--allow-bind", &work]);
    let start = |source: &str, options: &str, command: &str| {
        let job = server.create(
            &["sh", "-ec", command],
            json!({"NetworkMode":"none","Binds":[format!("{source}:/w{options}")]}),
        );
        server.call("POST", &format!("{job}/start"), 204);
        server.call("POST", &format!("{job}/wait"), 200)["StatusCode"].clone()
    };
    assert_eq!(start(&project.path("work/link"), ":z", "echo x >/w/one"), 0);
    assert_eq!(
        start(&project.path("entry/inside"), "", "echo x >/w/two"),
        0
    );
    // A missing folder is made below a writable share and nowhere else.
    assert_eq!(
        start(&project.path("work/link/new/deep"), "", "echo x >/w/three"),
        0
    );
    for file in ["one", "two", "new/deep/three"] {
        assert!(project.0.join("work/inside").join(file).is_file(), "{file}");
    }
    for source in ["work/out", "work/out/new", "work-other/new", "new"] {
        reject(
            &server,
            json!({"Binds":[format!("{}:/w", project.path(source))]}),
        );
    }
    reject(
        &server,
        json!({"Mounts":[{"Type":"bind","Source":project.path("work/none"),"Target":"/w"}]}),
    );
    assert!(!project.0.join("work-other/new").exists() && !project.0.join("new").exists());
    // A link that changes after the check is not followed again.
    let job = server.create(
        &["touch", "/w/leak"],
        json!({"NetworkMode":"none","Binds":[format!("{}:/w", project.path("work/link"))]}),
    );
    fs::remove_file(project.0.join("work/link")).unwrap();
    symlink(project.0.join("work-other"), project.0.join("work/link")).unwrap();
    server.call("POST", &format!("{job}/start"), 204);
    server.call("POST", &format!("{job}/wait"), 200);
    assert!(project.0.join("work/inside/leak").is_file());
    assert!(!project.0.join("work-other/leak").exists());
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS, Linux user namespaces and mount_setattr"]
fn docker_shares_the_volumes_of_another_container() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let mut server = Server::with_demo_options("volumes-from", &[]);
    let run = |options: &[&str], script: &str| {
        let common = ["run", "--network", "none", "--pull", "never"];
        docker(
            &server,
            &[&common[..], options, &["demo", "sh", "-ec", script]].concat(),
        )
    };
    run(
        &[
            "--name",
            "first",
            "-v",
            "/one",
            "-v",
            "named:/two",
            "--tmpfs",
            "/three",
        ],
        "echo one >/one/file; echo two >/two/file",
    );
    // Its own mounts win, and its declared volumes do not.
    let script = "cat /one/file; ls /two; ! test -e /three; ! touch /one/x 2>/dev/null";
    run(
        &[
            "--rm",
            "--volumes-from",
            "first:ro",
            "-v",
            "/one",
            "-v",
            "other:/two",
        ],
        script,
    );
    let shown = run(
        &["--rm", "--volumes-from", "first"],
        "cat /one/file /two/file",
    );
    assert_eq!(shown, "one\ntwo\n");
    // Its end left the volumes alone, because the first container has them.
    assert_eq!(
        run(&["--rm", "--volumes-from", "first"], "cat /one/file"),
        "one\n"
    );
    for (from, code) in [("nobody", 404), ("first:up", 400)] {
        let body = json!({"Image":"demo","Cmd":["true"],"HostConfig":{"NetworkMode":"none","VolumesFrom":[from]}});
        read_reply(
            server.request("POST", "/containers/create", &body.to_string()),
            code,
        );
    }
    docker(&server, &["rm", "-v", "first"]);
    assert_eq!(docker(&server, &["volume", "ls", "-q"]), "named\nother\n");
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS, Linux user namespaces and mount_setattr"]
fn the_api_socket_reaches_a_container_only_with_a_grant() {
    let project = Project::new("engine");
    let folder = project.path("work-other");
    for granted in [false, true] {
        let options: &[&str] = if granted {
            &["--allow-api-socket"]
        } else {
            &[]
        };
        let mut server = Server::with_demo_options("engine", options);
        let socket = server.base.join("api.sock");
        let bind = format!("{}:/var/run/docker.sock", socket.display());
        let beside = format!("{}:/w", server.base.display());
        for source in [beside, format!("{folder}:/w")] {
            reject(&server, json!({"Binds":[source]}));
        }
        if !granted {
            reject(&server, json!({"Binds":[bind]}));
            server.shutdown();
            continue;
        }
        let custom = server.create_body(&json!({
            "Image":"demo", "Cmd":["true"], "Env":["container=custom"],
            "HostConfig":{"NetworkMode":"none","Binds":[bind]}
        }));
        let ordinary = server.create(&["true"], json!({"NetworkMode":"none"}));
        for (path, expected) in [(&custom, vec!["container=custom"]), (&ordinary, vec![])] {
            let info = server.call("GET", &format!("{path}/json"), 200);
            let markers: Vec<_> = info["Config"]["Env"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|v| v.starts_with("container="))
                .collect();
            assert_eq!(markers, expected);
        }
        let request = "printf 'GET /v1.44/containers/json HTTP/1.1\\r\\nHost: x\\r\\nConnection: close\\r\\n\\r\\n'";
        let script =
            format!("test \"$container\" = bolt; test -S /var/run/docker.sock; {request} | nc -w 5 local:/var/run/docker.sock");
        let job = server.create(
            &["sh", "-ec", &script],
            json!({"NetworkMode":"none","Binds":[bind]}),
        );
        server.call("POST", &format!("{job}/start"), 204);
        assert_eq!(
            server.call("POST", &format!("{job}/wait"), 200)["StatusCode"],
            0
        );
        let id = job.rsplit('/').next().unwrap();
        // Log frames have binary headers.
        let mut logs = server.request("GET", &format!("{job}/logs?stdout=1"), "");
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut logs, &mut bytes).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("200 OK") && text.contains(id), "{text}");
        server.shutdown();
    }
}
