use super::{damage, distort, reached, run, Random};
use crate::compose;
use serde_json::{json, Value};
use std::{env, fs, path::PathBuf};

const TEXT: &str = r#"
name: ${NAME:-shop}
x-common: &common
  image: "demo:${TAG-1}"
  environment: {A: "1", B: "${B:+set}", C: "$$kept"}
services:
  web:
    <<: *common
    command: ["sh", "-c", "exec sleep 60"]
    ports: ["127.0.0.1:8080:80", "9000-9002:9000-9002/tcp"]
    volumes: ["data:/data:ro", "./site:/site"]
    depends_on: {db: {condition: service_healthy}}
    restart: unless-stopped
    mem_reservation: 32m
    shm_size: 128m
    ulimits: {nofile: {soft: 128, hard: 256}, core: 0}
    extra_hosts: ["cache.test=192.0.2.1", "api.test=[2001:db8::1]"]
  db:
    <<: [*common]
    command: sleep "60"
    env_file: [{path: app.env, required: false}]
    healthcheck: {test: ["CMD", "true"], interval: 1m30s, timeout: 5s, retries: 3}
    stop_grace_period: 1.5s
volumes: {data: {}}
"#;
const ENV: &str = "NAME=shop\nexport TAG='2'\nB=\"x ${NAME} \\n\" # note\nC=a b\nD\n";

fn documents() -> Vec<Value> {
    vec![
        json!({
            "services": {
                "web": {
                    "build": {"context": ".", "dockerfile": "Dockerfile", "args": {"A": "1"}, "target": "run"},
                    "image": "demo", "entrypoint": "sh -c", "command": ["true"], "user": "1:1",
                    "working_dir": "/w", "environment": ["A=1", "B"], "labels": ["a=b"],
                    "cap_add": ["NET_ADMIN"], "cap_drop": ["ALL"], "read_only": true,
                    "security_opt": ["no-new-privileges:true", "seccomp:unconfined"],
                    "ports": [{"target": 80, "published": "8080", "host_ip": "127.0.0.1"}],
                    "volumes": [{"type": "bind", "source": "./a", "target": "/a", "read_only": true},
                        {"type": "volume", "source": "v", "target": "/v"}, "v:/w"],
                    "networks": {"back": {"aliases": ["api"]}}, "profiles": ["dev"],
                    "depends_on": ["db"], "stop_grace_period": "1m", "tty": true, "init": true
                },
                "db": {"image": "demo", "extends": {"service": "web"}, "group_add": ["10"], "privileged": false}
            },
            "volumes": {"v": {"name": "kept", "external": true}},
            "networks": {"back": {"internal": true}, "default": null},
            "configs": {"c": {"content": "x"}}, "secrets": {"s": {"file": "./s"}}
        }),
        json!({"name": "a", "services": {"a": {"image": "demo", "network_mode": "none",
            "healthcheck": {"test": "true", "disable": false}}}}),
    ]
}

/// A Compose file and the .env file next to it.
fn project(random: &mut Random, documents: &[Value]) -> (String, String) {
    let mut file = if random.chance(2) {
        TEXT.as_bytes().to_vec()
    } else {
        let mut document = random.pick(documents).clone();
        // Leave some valid, so that the last steps see damaged text too.
        if !random.chance(4) {
            distort(random, &mut document);
        }
        document.to_string().into_bytes()
    };
    if random.chance(2) {
        damage(random, &mut file);
    }
    let mut variables = ENV.as_bytes().to_vec();
    if random.chance(2) {
        damage(random, &mut variables);
    }
    let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
    (text(file), text(variables))
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn fuzz_compose_projects_never_panic() {
    let folder = Folder(env::temp_dir().join(format!("bolt-fuzz-compose-{}", std::process::id())));
    fs::create_dir(&folder.0).unwrap();
    let file = folder.0.join("compose.yaml");
    let documents = documents();
    let mut accepted = 0;
    run(
        5_000,
        |random| project(random, &documents),
        |(text, variables)| {
            fs::write(&file, text).unwrap();
            fs::write(folder.0.join(".env"), variables).unwrap();
            accepted += u64::from(compose::fuzz(&folder.0, &file).is_ok());
        },
    );
    reached(accepted, "projects accepted");
}
