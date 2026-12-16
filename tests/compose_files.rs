//! Projects made of several files. Docker Compose 5.8.1 gave the expected values.
use serde_json::{json, Value};
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicU32, Ordering},
};

static NEXT: AtomicU32 = AtomicU32::new(0);

struct Project(PathBuf);

impl Project {
    fn new(files: &[(&str, &str)]) -> Self {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("bolt-files-{}-{id}", std::process::id()));
        for (name, text) in files {
            let path = dir.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        Self(dir.canonicalize().unwrap())
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bolt"));
        command
            .env_clear()
            .env("BOLT_HOME", self.0.join("store"))
            .current_dir(&self.0)
            .stdin(Stdio::null())
            .arg("compose")
            .args(args);
        command
    }

    fn config(&self, args: &[&str]) -> Value {
        let out = self
            .command(&[args, &["config", "--format", "json"]].concat())
            .output()
            .unwrap();
        project(out, &self.0)
    }

    fn fails(&self, args: &[&str], reason: &str) {
        let out = self
            .command(&[args, &["config"]].concat())
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(125), "{error}");
        assert!(error.contains(reason), "expected {reason:?} in {error}");
    }
}

fn project(out: Output, root: &std::path::Path) -> Value {
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    serde_json::from_str(&text.replace(root.to_str().unwrap(), "/ROOT")).unwrap()
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const BASE: &str = r#"
services:
  a:
    image: one
    command: [x, y]
    entrypoint: [e]
    privileged: true
    environment: {A: "1", B: "2"}
    labels: [l=1]
    ports: ["80:80", "90:90"]
    volumes: ["v:/data", "./x:/x"]
    cap_add: [NET_ADMIN]
    dns: 1.1.1.1
    networks: [n1]
    depends_on: [b]
    healthcheck: {test: [CMD, a], interval: 5s}
    logging: {driver: json-file, options: {max-size: 1m}}
    ulimits: {nofile: 5, nproc: {soft: 1, hard: 2}}
    secrets: [s]
    devices: ["/dev/a:/dev/a"]
    build: {context: ., args: {X: "1"}, tags: [t1]}
    deploy: {resources: {limits: {cpus: "1"}}}
  b: {image: b}
volumes: {v: {}}
networks: {n1: {}, n2: {}}
secrets: {s: {file: ./s}, s2: {file: ./s2}}
"#;

const OVERRIDE: &str = r#"
services:
  a:
    image: two
    command: z
    entrypoint: null
    privileged: false
    environment: [B=3, C]
    labels: {l: "2", m: "3"}
    ports: ["80:80", "127.0.0.1:90:90", "91:90"]
    volumes: ["w:/data:ro", "./y:/y"]
    cap_add: [NET_ADMIN, SYS_TIME]
    dns: [2.2.2.2, 1.1.1.1]
    networks: {n2: {aliases: [z]}}
    depends_on: {c: {condition: service_healthy}}
    healthcheck: {test: echo hi, retries: 2}
    logging: {options: {max-file: "2"}}
    ulimits: {nofile: {soft: 6, hard: 7}, nproc: 9}
    secrets: [{source: s2, target: /run/secrets/s}, s2]
    devices: ["/dev/b:/dev/a"]
    build: {args: [X=2, Y=3], tags: [t2]}
    deploy: {resources: {limits: {memory: 5m}}}
  c: {image: c, healthcheck: {test: x}}
volumes: {w: {}}
"#;

#[test]
fn override_files_merge_like_docker_compose() {
    let files = Project::new(&[("compose.yaml", BASE), ("compose.override.yaml", OVERRIDE)]);
    let merged = files.config(&[]);
    let a = &merged["services"]["a"];
    for (field, expected) in [
        ("image", json!("two")),
        ("command", json!(["z"])),
        ("entrypoint", json!(null)),
        ("privileged", json!(null)),
        ("environment", json!({"A": "1", "B": "3", "C": null})),
        ("labels", json!({"l": "2", "m": "3"})),
        ("cap_add", json!(["NET_ADMIN", "SYS_TIME"])),
        ("dns", json!(["1.1.1.1", "2.2.2.2"])),
        ("networks", json!({"n1": null, "n2": {"aliases": ["z"]}})),
        (
            "healthcheck",
            json!({"test": ["CMD-SHELL", "echo hi"], "interval": "5s", "retries": 2}),
        ),
        (
            "logging",
            json!({"driver": "json-file", "options": {"max-size": "1m", "max-file": "2"}}),
        ),
        (
            "ulimits",
            json!({"nofile": {"soft": 6, "hard": 7}, "nproc": 9}),
        ),
        (
            "secrets",
            json!([
                {"source": "s2", "target": "/run/secrets/s"},
                {"source": "s2", "target": "/run/secrets/s2"},
            ]),
        ),
        (
            "devices",
            json!([{"source": "/dev/b", "target": "/dev/a", "permissions": "rwm"}]),
        ),
        (
            "build",
            json!({"context": "/ROOT", "dockerfile": "Dockerfile", "args": {"X": "2", "Y": "3"}, "tags": ["t1", "t2"]}),
        ),
        (
            "volumes",
            json!([
                {"type": "volume", "source": "w", "target": "/data", "read_only": true, "volume": {}},
                {"type": "bind", "source": "/ROOT/x", "target": "/x", "bind": {}},
                {"type": "bind", "source": "/ROOT/y", "target": "/y", "bind": {}},
            ]),
        ),
        (
            "deploy",
            json!({"resources": {"limits": {"cpus": 1, "memory": "5242880"}}}),
        ),
    ] {
        assert_eq!(a[field], expected, "{field}");
    }
    let ports: Vec<_> = a["ports"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["host_ip"].as_str(), p["published"].as_str().unwrap()))
        .collect();
    assert_eq!(
        ports,
        [
            (None, "80"),
            (None, "90"),
            (Some("127.0.0.1"), "90"),
            (None, "91")
        ]
    );
    assert_eq!(a["depends_on"]["b"]["condition"], "service_started");
    assert_eq!(a["depends_on"]["c"]["condition"], "service_healthy");
    // Naming a file turns the automatic override off.
    let single = files.config(&["-f", "compose.yaml"]);
    assert_eq!(single["services"]["a"]["image"], "one");
    assert_eq!(single["services"]["a"]["privileged"], true);
}

#[test]
fn reset_and_override_tags_discard_earlier_values() {
    let files = Project::new(&[
        ("compose.yaml", BASE),
        (
            "compose.override.yaml",
            r#"
services:
  a:
    image: !reset null
    ports: !override ["1:1"]
    environment: {A: !reset null}
    volumes: !reset []
    depends_on: !override {c: {condition: service_started}}
    labels: !reset {x: "1"}
    build: !override {context: ./z}
  b: !reset null
  c: {image: c}
"#,
        ),
    ]);
    let project = files.config(&[]);
    let a = &project["services"]["a"];
    assert_eq!(a["environment"], json!({"B": "2"}));
    for field in ["image", "volumes", "labels"] {
        assert!(a.get(field).is_none(), "{field}");
    }
    assert_eq!(a["ports"].as_array().unwrap().len(), 1);
    assert_eq!(
        a["build"],
        json!({"context": "/ROOT/z", "dockerfile": "Dockerfile"})
    );
    assert_eq!(a["depends_on"].as_object().unwrap().len(), 1);
    assert!(project["services"].get("b").is_none());
    // Later documents in one file behave like later files.
    let stream = Project::new(&[(
        "compose.yaml",
        "name: one\nservices: {a: {image: x, ports: ['1:1']}}\n---\nname: two\nservices: {a: {ports: !reset []}}\n---\nservices: {a: }\n",
    )]);
    assert_eq!(
        stream.config(&[]),
        json!({"name": "two", "services": {"a": {"image": "x"}}})
    );
    Project::new(&[("compose.yaml", "services: {a: !vault {image: x}}")])
        .fails(&[], "unsupported YAML tag");
}

#[test]
fn files_come_from_options_variables_or_the_nearest_directory() {
    let files = Project::new(&[
        (
            "d/one.yaml",
            "services: {a: {image: x, volumes: ['./r:/r']}}",
        ),
        (
            "e/two.yaml",
            "services: {a: {image: y, volumes: ['./q:/q']}}",
        ),
        (
            "e/.env",
            "COMPOSE_FILE=two.yaml,../d/one.yaml\nCOMPOSE_PATH_SEPARATOR=,\n",
        ),
        ("compose.yml", "services: {a: {image: root}}"),
        (
            "docker-compose.override.yaml",
            "services: {a: {command: hi}}",
        ),
        ("deep/er/.env", ""),
    ]);
    let found = files.config(&["-f", "d/one.yaml", "-f", "e/two.yaml"]);
    assert_eq!(found["name"], "d");
    let a = &found["services"]["a"];
    assert_eq!(a["image"], "y");
    // Every file resolves paths against the directory of the first.
    assert_eq!(a["volumes"][0]["source"], "/ROOT/d/r");
    assert_eq!(a["volumes"][1]["source"], "/ROOT/d/q");
    let image = |out: Output| project(out, &files.0)["services"]["a"].clone();
    let config = ["config", "--format", "json"];
    let out = files
        .command(&config)
        .env("COMPOSE_FILE", "e/two.yaml:d/one.yaml")
        .output();
    assert_eq!(image(out.unwrap())["image"], "x");
    let out = files
        .command(&config)
        .current_dir(files.0.join("e"))
        .output();
    assert_eq!(image(out.unwrap())["image"], "x");
    let out = files
        .command(&config)
        .current_dir(files.0.join("deep/er"))
        .output();
    assert_eq!(
        image(out.unwrap()),
        json!({"image": "root", "command": ["hi"]})
    );
    let input = fs::File::open(files.0.join("d/one.yaml")).unwrap();
    let out = files
        .command(&["-p", "piped", "-f", "-", "config", "--format", "json"])
        .stdin(input)
        .output();
    assert_eq!(image(out.unwrap())["volumes"][0]["source"], "/ROOT/r");
    files.fails(&["-f", "absent.yaml"], "absent.yaml");
}

#[test]
fn extends_copies_a_service_from_the_same_or_another_file() {
    let files = Project::new(&[
        (
            "compose.yaml",
            r#"
services:
  base: {image: x, depends_on: [d], environment: {A: "1"}, ports: ["1:1"], networks: [n], restart: always, labels: {z: "1"}}
  a: {extends: base, environment: {B: "2"}, command: foo}
  b: {extends: {service: a}, image: y, ports: !reset [], environment: !override {C: "3"}}
  far: {extends: {file: sub/base.yaml, service: web}, image: "${T}"}
  d: {image: d}
volumes: {n: }
networks: {n: }
"#,
        ),
        (".env", "T=top\n"),
        (
            "compose.override.yaml",
            "services: {base: {image: changed}}",
        ),
        (
            "sub/base.yaml",
            r#"
services:
  web: {extends: deep, env_file: e.env, build: {context: ./c, args: {V: "${T}"}}, volumes: ["./v:/v", "n:/n"]}
  deep: {cap_add: [NET_RAW]}
"#,
        ),
        ("sub/e.env", "Q=1\n"),
    ]);
    let project = files.config(&[]);
    let a = &project["services"]["a"];
    // A later file changes the original only.
    assert_eq!(a["image"], "x");
    assert_eq!(project["services"]["base"]["image"], "changed");
    assert_eq!(a["environment"], json!({"A": "1", "B": "2"}));
    assert_eq!(a["networks"], json!({"n": null}));
    assert!(a["depends_on"]["d"].is_object());
    assert!(a.get("extends").is_none());
    let b = &project["services"]["b"];
    assert_eq!(b["image"], "y");
    assert_eq!(b["command"], json!(["foo"]));
    assert_eq!(b["environment"], json!({"C": "3"}));
    assert!(b.get("ports").is_none());
    let far = &project["services"]["far"];
    assert_eq!(far["image"], "top");
    assert_eq!(far["cap_add"], json!(["NET_RAW"]));
    assert_eq!(far["build"]["context"], "/ROOT/sub/c");
    assert_eq!(far["build"]["args"], json!({"V": "top"}));
    assert_eq!(far["volumes"][0]["source"], "/ROOT/sub/v");
    assert_eq!(far["env_file"][0]["path"], "/ROOT/sub/e.env");
    for (yaml, reason) in [
        (
            "services: {a: {extends: b}, b: {extends: a}}",
            "extends cycle",
        ),
        ("services: {a: {extends: a}}", "extends cycle"),
        ("services: {a: {image: x, extends: z}}", "does not define"),
        (
            "services: {a: {image: x, extends: {service: z, file: no.yaml}}}",
            "no.yaml",
        ),
        (
            "services: {a: {extends: {service: a, file: compose.yaml}}}",
            "extends cycle",
        ),
    ] {
        Project::new(&[("compose.yaml", yaml)]).fails(&[], reason);
    }
}

#[test]
fn include_adds_projects_with_their_own_directory_and_variables() {
    let files = Project::new(&[
        (
            "compose.yaml",
            r#"
include:
  - sub/c.yaml
  - path: [l/one.yaml, l/two.yaml]
    project_directory: other
    env_file: [x.env, y.env]
services:
  a: {image: "${T}", depends_on: [i]}
  i: {command: changed}
"#,
        ),
        (".env", "T=top\n"),
        ("sub/.env", "T=sub\nU=u\n"),
        (
            "sub/c.yaml",
            r#"
name: ignored
include: [t/d.yaml]
services:
  i: {image: "${T}-${U}", environment: [U], volumes: ["./v:/v", "n:/n"], build: {context: ., args: [U]}, networks: [m]}
volumes: {n: }
networks: {m: }
"#,
        ),
        ("sub/t/d.yaml", "services: {d: {image: d, build: .}}"),
        ("x.env", "V=x\nW=x\n"),
        ("y.env", "W=y\n"),
        (
            "l/one.yaml",
            "services: {o: {image: \"o:${T}-${V}-${W}\", volumes: ['./v:/v']}}",
        ),
        ("l/two.yaml", "services: {o: {command: hi}}"),
    ]);
    let project = files.config(&["-p", "all"]);
    assert_eq!(project["name"], "all");
    let services = &project["services"];
    let i = &services["i"];
    assert_eq!(i["image"], "top-u");
    assert_eq!(i["command"], json!(["changed"]));
    assert_eq!(i["environment"], json!({"U": "u"}));
    assert_eq!(i["build"]["context"], "/ROOT/sub");
    assert_eq!(i["build"]["args"], json!({"U": "u"}));
    assert_eq!(i["volumes"][0]["source"], "/ROOT/sub/v");
    assert_eq!(services["d"]["build"]["context"], "/ROOT/sub/t");
    assert_eq!(services["o"]["image"], "o:top-x-y");
    assert_eq!(services["o"]["command"], json!(["hi"]));
    assert_eq!(services["o"]["volumes"][0]["source"], "/ROOT/other/v");
    assert_eq!(project["volumes"]["n"]["name"], "all_n");
    // The first of two includes wins, and the project itself wins over both.
    let both = Project::new(&[
        ("compose.yaml", "include: [b.yaml, c.yaml]\n"),
        ("b.yaml", "services: {d: {image: b, command: b}}"),
        ("c.yaml", "services: {d: {image: c, hostname: c}}"),
    ]);
    assert_eq!(
        both.config(&[])["services"]["d"],
        json!({"image": "b", "command": ["b"], "hostname": "c"})
    );
    Project::new(&[
        ("compose.yaml", "include: [c.yaml]\nservices: {}"),
        ("c.yaml", "include: [compose.yaml]\n"),
    ])
    .fails(&[], "include cycle");
    Project::new(&[("compose.yaml", "include: [none.yaml]\n")]).fails(&[], "none.yaml");
    // A few small files must not turn into an unbounded amount of work.
    let mut bomb = vec![("compose.yaml".to_owned(), "include: [0.yaml]\n".to_owned())];
    for level in 0..12 {
        let next = format!("{}.yaml", level + 1);
        bomb.push((
            format!("{level}.yaml"),
            format!(
                "include: [{next}, {{path: {next}, env_file: a.env}}, {{path: {next}, env_file: b.env}}]\n"
            ),
        ));
    }
    bomb.extend(["a.env", "b.env"].map(|name| (name.into(), String::new())));
    bomb.push(("12.yaml".into(), "services: {a: {image: x}}".into()));
    let bomb: Vec<_> = bomb.iter().map(|(n, t)| (n.as_str(), t.as_str())).collect();
    Project::new(&bomb).fails(&[], "more than 256 files");
}
