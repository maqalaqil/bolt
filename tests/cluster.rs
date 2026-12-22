//! `bolt k8s` with a stand-in for k3s, so that no test downloads a cluster.
use std::{
    env, fs,
    io::Read,
    net::{TcpListener, TcpStream},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::PathBuf,
    process::{Command, Output},
    time::Duration,
};

/// Says what it was started with, and is ready once it serves its port.
const K3S: &str = r#"#!/bin/sh
case "$*" in *--broken*) echo "no such option" >&2; exit 1;; esac
test "$1" = server
test "$(cat /proc/sys/net/ipv4/ip_forward)" = 1
mkdir -p /etc/rancher/k3s /sys/fs/cgroup/pod
cat /sys/fs/cgroup/pod/cgroup.controllers >/etc/rancher/controllers
echo "$@" >/etc/rancher/arguments
cat >/etc/rancher/k3s/k3s.yaml <<'YAML'
apiVersion: v1
clusters:
- cluster:
    server: https://127.0.0.1:6443
  name: default
contexts:
- context:
    cluster: default
    user: default
  name: default
current-context: default
users:
- name: default
  user:
    token: secret
YAML
printf '#!/bin/sh\nprintf "HTTP/1.0 200 OK\\r\\nContent-Length: 2\\r\\n\\r\\nok"\n' >/tmp/ok
chmod +x /tmp/ok
(sleep 1; touch /tmp/kubelet; exec nc -lk -p 10248 -e /tmp/ok) &
# The service that the balancer test publishes.
[ ! -f /etc/rancher/service ] || nc -lk -p "$(cat /etc/rancher/service)" -e echo service &
exec nc -lk -p 6443 -e echo hello
"#;
const KUBECTL: &str = r#"#!/bin/sh
case "$1" in
  wait) nc -z 127.0.0.1 6443 ;;
  get)
    [ "$2" != --raw ] || test -e /tmp/kubelet || exit 1
    if [ "$2" = services ] && [ -f /etc/rancher/service ]; then
      spec='"type":"LoadBalancer","clusterIP":"127.0.0.1","ports":[{"port":'$(cat /etc/rancher/service)'}]'
      web='{"metadata":{"namespace":"default","name":"web"},"spec":{'$spec'},"status":{}}'
      case "$*" in
        *--watch*) echo '{"type":"ADDED","object":'"$web"'}'; exec sleep 100000 ;;
        *) echo '{"items":['"$web"']}'; exit ;;
      esac
    fi
    echo "$@" ;;
  patch)
    # The TCP listener can already serve while Kubernetes processes the patch.
    while [ -f /etc/rancher/hold-patch ]; do sleep .05; done
    echo "$@" >>/etc/rancher/patches ;;
  *) echo "$@" ;;
esac
"#;
/// Stands in for containerd's importer, which reads an archive.
const CTR: &str = r#"#!/bin/sh
[ ! -e /etc/rancher/full ] || { echo "no space left" >&2; exit 1; }
echo "$@" >/etc/rancher/import
tar -xOf - manifest.json >/etc/rancher/manifest.json
"#;

struct Cluster(PathBuf);

impl Cluster {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("bolt-k8s-{name}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let cluster = Self(path);
        let rootfs = env::var("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS");
        cluster.call(&["import", "demo", &rootfs], 0);
        let setup = format!(
            "cat >/usr/bin/k3s <<'END'\n{K3S}END\ncat >/usr/bin/kubectl <<'END'\n{KUBECTL}END\n\
             cat >/usr/bin/ctr <<'END'\n{CTR}END\n\
             chmod +x /usr/bin/k3s /usr/bin/kubectl /usr/bin/ctr"
        );
        cluster.call(&["snapshot", "demo", "node", "/bin/sh", "-ec", &setup], 0);
        cluster
    }

    fn bolt(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bolt"));
        command
            .args(args)
            .env("BOLT_HOME", self.0.join("store"))
            .env("HOME", &self.0)
            .env("KUBECONFIG", self.0.join("kube/config"))
            .env_remove("BOLT_CGROUP_PARENT");
        command
    }

    fn call(&self, args: &[&str], code: i32) -> Output {
        let out = self.bolt(args).output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
        out
    }

    fn text(&self, args: &[&str]) -> String {
        String::from_utf8(self.call(args, 0).stdout).unwrap()
    }

    fn refused(&self, args: &[&str]) -> String {
        String::from_utf8(self.call(args, 125).stderr).unwrap()
    }

    fn node_file(&self, name: &str) -> String {
        let config = self.0.join("store/volumes/bolt-k8s-config");
        fs::read_to_string(config.join(name)).unwrap()
    }

    fn kubeconfig(&self) -> String {
        fs::read_to_string(self.0.join("kube/config")).unwrap()
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        let _ = self.bolt(&["stop", "-t", "0", "bolt-k8s"]).output();
        let _ = self
            .bolt(&["unshare", "rm", "-rf"])
            .arg(self.0.join("store"))
            .output();
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Whether this account can ask systemd for a delegated cgroup.
fn session() -> bool {
    let uid = fs::metadata("/proc/self").unwrap().uid();
    let base = env::var_os("XDG_RUNTIME_DIR")
        .map_or_else(|| PathBuf::from(format!("/run/user/{uid}")), PathBuf::from);
    let found = base.join("systemd/private").exists();
    // A skip passes like a test that ran, so CI must have the session.
    assert!(
        found || env::var_os("CI").is_none(),
        "CI has no systemd user session"
    );
    found
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

#[test]
#[ignore = "requires outbound networking, a systemd user session and BOLT_TEST_ROOTFS"]
fn a_cluster_survives_a_stop_and_leaves_nothing_after_delete() {
    if !session() {
        eprintln!("skipped: no systemd user session");
        return;
    }
    let cluster = Cluster::new("life");
    assert_eq!(cluster.call(&["k8s", "status"], 1).stdout, b"stopped\n");
    assert!(cluster
        .refused(&["k8s", "kubectl", "get", "pods"])
        .contains("not running"));

    let port = free_port();
    let listen = format!("--port={port}");
    cluster.call(
        &[
            "k8s",
            "start",
            "--image=node",
            &listen,
            "--tls-san=dev.test",
            "--k3s-arg=--debug",
        ],
        0,
    );
    // The API answers before the kubelet does.
    let kubelet = ["exec", "bolt-k8s", "test", "-e", "/tmp/kubelet"];
    cluster.call(&kubelet, 0);
    let ready = format!("ready at https://127.0.0.1:{port}\n");
    assert_eq!(cluster.text(&["k8s", "status"]), ready);
    let started = cluster.node_file("arguments");
    assert!(
        started.ends_with("--tls-san dev.test --debug\n"),
        "{started}"
    );
    let controllers = cluster.node_file("controllers");
    for name in ["cpu", "cpuset", "memory", "pids"] {
        assert!(
            controllers.split_whitespace().any(|c| c == name),
            "{controllers}"
        );
    }
    let mut answer = String::new();
    let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    client.read_to_string(&mut answer).unwrap();
    assert_eq!(answer, "hello\n");
    assert_eq!(
        cluster.text(&["k8s", "kubectl", "get", "pods", "-A"]),
        "get pods -A\n"
    );
    let config = cluster.kubeconfig();
    assert!(
        config.contains(&format!("https://127.0.0.1:{port}")),
        "{config}"
    );
    assert!(!config.contains("current-context"), "{config}");
    assert!(cluster
        .refused(&["k8s", "start"])
        .contains("running already"));

    cluster.call(&["k8s", "stop"], 0);
    assert_eq!(cluster.call(&["k8s", "status"], 1).stdout, b"stopped\n");
    // The options of the first start still apply.
    cluster.call(&["k8s", "start", "--use"], 0);
    cluster.call(&kubelet, 0);
    let config = cluster.kubeconfig();
    assert!(config.contains("current-context: bolt"), "{config}");
    assert_eq!(cluster.text(&["k8s", "status"]), ready);
    assert_eq!(cluster.node_file("arguments"), started);

    assert!(cluster.refused(&["k8s", "delete"]).contains("--force"));
    let deleted = cluster.call(&["k8s", "delete", "--force"], 0);
    let notice = String::from_utf8(deleted.stderr).unwrap();
    assert!(notice.contains("no current context"), "{notice}");
    assert_eq!(cluster.text(&["volume", "ls"]), "");
    assert_eq!(cluster.text(&["ps", "--json"]).trim(), "[]");
    assert!(!cluster.kubeconfig().contains("bolt"));
    assert!(!cluster.0.join("store/k8s.json").exists());
}

#[test]
#[ignore = "requires outbound networking, a systemd user session and BOLT_TEST_ROOTFS"]
fn a_node_that_fails_says_why_and_keeps_no_options() {
    if !session() {
        eprintln!("skipped: no systemd user session");
        return;
    }
    let cluster = Cluster::new("fail");
    // Hold the port from the start: one chosen and given back first could be
    // taken meanwhile by a test that runs in parallel.
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let listen = format!("--port={port}");
    cluster.refused(&["k8s", "start", "--image=node", &listen]);
    drop(taken);
    cluster.refused(&[
        "k8s",
        "start",
        "--image=node",
        &listen,
        "--k3s-arg=--broken",
    ]);
    assert!(!cluster.0.join("store/k8s.json").exists());
    // Without ip, the node finds no address and reports it.
    cluster.call(&["snapshot", "node", "bare", "/bin/rm", "/sbin/ip"], 0);
    let error = cluster.refused(&["k8s", "start", "--image=bare", &listen]);
    assert!(error.contains("no network address"), "{error}");
    cluster.call(&["k8s", "delete", "--force"], 0);
    assert_eq!(cluster.text(&["volume", "ls"]), "");
}

#[test]
#[ignore = "requires slirp4netns, a systemd user session and BOLT_TEST_ROOTFS"]
fn local_images_reach_the_node() {
    if !session() {
        eprintln!("skipped: no systemd user session");
        return;
    }
    let cluster = Cluster::new("load");
    assert!(cluster
        .refused(&["k8s", "load", "demo"])
        .contains("not running"));
    let listen = format!("--port={}", free_port());
    cluster.call(&["tag", "demo", "team/app:v1"], 0);
    cluster.call(&["k8s", "start", "--image=node", &listen], 0);

    let loaded = cluster.call(&["k8s", "load", "team/app:v1"], 0);
    assert_eq!(loaded.stdout, b"Loaded team/app:v1\n");
    assert_eq!(loaded.stderr, b"");
    assert_eq!(
        cluster.node_file("import"),
        "--namespace k8s.io images import -\n"
    );
    let index = cluster.node_file("manifest.json");
    assert!(index.contains("docker.io/team/app:v1"), "{index}");
    // Kubernetes would ask a registry for this tag.
    let latest = cluster.call(&["k8s", "load", "demo"], 0);
    let notice = String::from_utf8(latest.stderr).unwrap();
    assert!(notice.contains("imagePullPolicy"), "{notice}");

    let missing = cluster.refused(&["k8s", "load", "team/app:v1", "absent:v1"]);
    assert!(missing.contains("absent"), "{missing}");
    cluster.call(&["exec", "bolt-k8s", "touch", "/etc/rancher/full"], 0);
    let full = cluster.refused(&["k8s", "load", "team/app:v1"]);
    assert!(full.contains("no space left"), "{full}");
    assert!(cluster.refused(&["k8s", "load"]).contains("usage"));
}

fn answer(port: u16) -> Option<String> {
    let mut client = TcpStream::connect(("127.0.0.1", port)).ok()?;
    let timeout = Some(Duration::from_secs(5));
    client.set_read_timeout(timeout).unwrap();
    let mut answer = String::new();
    client.read_to_string(&mut answer).ok()?;
    Some(answer)
}

fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..300 {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("{what} did not happen in 30 s");
}

#[test]
#[ignore = "requires slirp4netns, a systemd user session and BOLT_TEST_ROOTFS"]
fn load_balancer_services_answer_on_localhost() {
    if !session() {
        eprintln!("skipped: no systemd user session");
        return;
    }
    let cluster = Cluster::new("balance");
    // Another program holds the port at first. Holding it from the start also
    // keeps tests that run in parallel away from it.
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let service = taken.local_addr().unwrap().port();
    cluster.call(&["volume", "create", "bolt-k8s-config"], 0);
    let config = cluster.0.join("store/volumes/bolt-k8s-config");
    fs::write(config.join("service"), service.to_string()).unwrap();
    let listen = format!("--port={}", free_port());
    cluster.call(&["k8s", "start", "--image=node", &listen], 0);
    let problem = format!("service default/web, port {service}: ");
    eventually("the report of a taken port", || {
        cluster.text(&["k8s", "status"]).contains(&problem)
    });
    let status = cluster.text(&["k8s", "status"]);
    assert!(status.contains("already allocated"), "{status}");

    // Exercise the ordering that used to race the read of "patches".
    // The service must answer even with its status update still pending.
    let hold = config.join("hold-patch");
    fs::write(&hold, b"").unwrap();
    drop(taken);
    eventually("the answer of the service", || {
        answer(service).as_deref() == Some("service\n")
    });
    assert!(!config.join("patches").try_exists().unwrap());
    fs::remove_file(hold).unwrap();

    // The balancer clears the recorded conflict after kubectl returns.
    eventually("the service port conflict to clear", || {
        !cluster.text(&["k8s", "status"]).contains(&problem)
    });
    let patches = cluster.node_file("patches");
    let last = patches.lines().last().unwrap();
    assert!(
        last.contains("service web --namespace default"),
        "{patches}"
    );
    assert!(last.contains(r#""hostname":"localhost""#), "{patches}");
    let (_, patch) = last.split_once(" --patch ").unwrap();
    let patch: serde_json::Value = serde_json::from_str(patch).unwrap();
    let ingress = &patch["status"]["loadBalancer"]["ingress"][0];
    assert_eq!(ingress["hostname"], "localhost");
    assert_eq!(
        ingress["ports"],
        serde_json::json!([{"port": service, "protocol": "TCP"}]),
    );

    cluster.call(&["k8s", "stop"], 0);
    eventually("the end of the port", || {
        TcpStream::connect(("127.0.0.1", service)).is_err()
    });
}
