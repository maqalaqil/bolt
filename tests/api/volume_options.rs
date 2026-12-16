//! Volumes that show a folder need the same grant as a bind mount.
use super::{docker, read_reply, Server};
use serde_json::{json, Value};
use std::{
    env, fs,
    os::unix::fs::{symlink, DirBuilderExt},
    path::PathBuf,
};

struct Folders(PathBuf);

impl Folders {
    fn new(case: &str) -> Self {
        let root = env::temp_dir().join(format!("bolt-options-{case}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        for name in ["shared", "fixed", "secret"] {
            fs::create_dir(root.join(name)).unwrap();
        }
        Self(root.canonicalize().unwrap())
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_owned()
    }
}

impl Drop for Folders {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn options(device: &str) -> Value {
    json!({"type":"none","o":"bind","device":device})
}

fn volume(server: &Server, name: &str, options: Value, status: u16) -> Value {
    let body = json!({"Name":name,"DriverOpts":options});
    read_reply(
        server.request("POST", "/volumes/create", &body.to_string()),
        status,
    )
}

fn container(server: &Server, host: Value, status: u16) -> Value {
    let mut host = host;
    host["NetworkMode"] = json!("none");
    let body = json!({"Image":"demo","Cmd":["sh","-ec","cat /w/file; echo out >/w/new"],"HostConfig":host});
    read_reply(
        server.request("POST", "/containers/create", &body.to_string()),
        status,
    )
}

fn run(server: &Server, id: &str) -> i64 {
    server.call("POST", &format!("/containers/{id}/start"), 204);
    let reply = server.call("POST", &format!("/containers/{id}/wait"), 200);
    reply["StatusCode"].as_i64().unwrap()
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS, Linux user namespaces and mount_setattr"]
fn folders_behind_volumes_need_a_grant() {
    let folders = Folders::new("grant");
    for name in ["shared", "fixed", "secret"] {
        fs::write(folders.0.join(name).join("file"), name).unwrap();
    }
    symlink(folders.path("secret"), folders.0.join("shared/link")).unwrap();
    let (shared, fixed) = (folders.path("shared"), folders.path("fixed"));
    let mut server = Server::with_demo_options(
        "volume-options",
        &["--allow-bind", &shared, "--allow-bind-ro", &fixed],
    );
    let found = volume(&server, "good", options(&shared), 201);
    assert_eq!(found["Options"], options(&shared));
    volume(&server, "odd", json!({"size":"1m"}), 400);
    volume(&server, "secret", options(&folders.path("secret")), 201);
    volume(
        &server,
        "linked",
        options(&folders.path("shared/link")),
        201,
    );
    volume(&server, "fixed", options(&fixed), 201);
    volume(
        &server,
        "absent",
        options(&folders.path("shared/none")),
        201,
    );
    for bind in ["secret:/w", "linked:/w", "fixed:/w", "absent:/w"] {
        container(&server, json!({"Binds":[bind]}), 400);
    }
    let inline = |device: &str| {
        json!({"Mounts":[{"Type":"volume","Source":"inline","Target":"/w",
            "VolumeOptions":{"DriverConfig":{"Name":"local","Options":options(device)}}}]})
    };
    container(&server, inline(&folders.path("secret")), 400);

    let id = container(&server, json!({"Binds":["good:/w"]}), 201);
    let id = id["Id"].as_str().unwrap();
    assert_eq!(run(&server, id), 0);
    assert_eq!(fs::read(folders.0.join("shared/new")).unwrap(), b"out\n");
    let id = container(&server, inline(&shared), 201);
    assert_eq!(run(&server, id["Id"].as_str().unwrap()), 0);
    // Reading works with a read-only grant, writing does not.
    let id = container(&server, json!({"Binds":["fixed:/w:ro"]}), 201);
    assert_ne!(run(&server, id["Id"].as_str().unwrap()), 0);
    assert!(!folders.0.join("fixed/new").exists());

    // The folder is approved once. Swapping it for a link leads nowhere.
    let id = container(&server, json!({"Binds":["good:/w"]}), 201);
    fs::rename(&shared, folders.0.join("moved")).unwrap();
    symlink(folders.path("secret"), &shared).unwrap();
    let path = format!("/containers/{}/start", id["Id"].as_str().unwrap());
    let reply = server.request("POST", &path, "");
    drop(reply);
    assert!(!folders.0.join("secret/new").exists());
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS and Linux user namespaces"]
fn docker_cli_creates_a_volume_that_shows_a_folder() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let folders = Folders::new("cli");
    let shared = folders.path("shared");
    let mut server = Server::with_demo_options("volume-cli", &["--allow-bind", &shared]);
    let device = format!("device={shared}");
    let args = [
        "volume",
        "create",
        "-o",
        "type=none",
        "-o",
        "o=bind",
        "-o",
        &device,
        "work",
    ];
    docker(&server, &args);
    let script = "echo kept >/w/result";
    let args = [
        "run",
        "--rm",
        "--network",
        "none",
        "--pull",
        "never",
        "-v",
        "work:/w",
        "demo",
        "sh",
        "-c",
        script,
    ];
    docker(&server, &args);
    docker(&server, &["volume", "rm", "work"]);
    assert_eq!(
        fs::read_to_string(folders.0.join("shared/result")).unwrap(),
        "kept\n"
    );
    server.shutdown();
}
