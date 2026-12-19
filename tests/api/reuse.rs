//! Containers that end leave their network namespace to the next container
//! of the same networks, if nothing in it survived. A privileged container
//! plants one leftover; the next container must not see it.
use super::{read_reply, Server};
use serde_json::json;
use std::{env, fs, io::Read as _, path::PathBuf, process::Command, thread, time::Duration};

/// The probe, compiled for the container.
fn probe() -> PathBuf {
    let folder = env::temp_dir().join(format!("bolt-plant-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    let target = format!("{}-unknown-linux-musl", env::consts::ARCH);
    let source = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/plant.rs");
    let build = Command::new("rustc")
        .args(["--edition", "2021", "--target", &target])
        .args(["-C", "linker=rust-lld", "-o"])
        .arg(folder.join("plant"))
        .arg(source)
        .output()
        .unwrap();
    assert!(build.status.success(), "{build:?}");
    folder
}

/// Run a script in a privileged container of the network and return its
/// output once it has been removed.
fn run(server: &Server, folder: &str, script: &str) -> String {
    let host = json!({
        "NetworkMode": "reuse",
        "Privileged": true,
        "Binds": [format!("{folder}:/probe:ro")],
    });
    let path = server.create(&["sh", "-c", script], host);
    server.call("POST", &format!("{path}/start"), 204);
    let mut wait = server.request("POST", &format!("{path}/wait"), "");
    let mut reply = String::new();
    wait.read_to_string(&mut reply).unwrap();
    let [out, err] = server.logs(&path, "stdout=1&stderr=1", false);
    server.call("DELETE", &format!("{path}?force=1"), 204);
    // The checks run after the end, off the start path.
    thread::sleep(Duration::from_millis(700));
    String::from_utf8_lossy(&[out, err].concat()).into_owned()
}

/// The report without the namespace's identity, and the identity.
fn split(output: &str) -> (String, String) {
    let mut seen = Vec::new();
    let mut identity = String::new();
    for line in output.lines() {
        if let Some(rest) = line.strip_prefix("identity: ") {
            identity = rest.to_owned();
        } else if !line.starts_with("planted") && !line.starts_with("not planted") {
            seen.push(line.to_owned());
        }
    }
    (seen.join("\n"), identity)
}

/// The namespace itself: its cookie never repeats.
fn cookie(identity: &str) -> &str {
    identity.split_whitespace().next().unwrap_or_default()
}

#[test]
#[ignore = "requires rootless Linux bridges, rustc for the musl target and BOLT_TEST_ROOTFS"]
fn no_leftover_reaches_the_next_container() {
    if !cfg!(debug_assertions) {
        // Only debug builds let privileged containers take part.
        println!("release build: privileged containers never reuse namespaces");
        return;
    }
    let folder = probe();
    let folder_text = folder.to_str().unwrap().to_owned();
    let options = ["--allow-bind-ro", folder_text.as_str()];
    let mut server =
        Server::start_with("reuse", &options, &[("BOLT_TEST_REUSE_ANY", "1")]).import_demo();
    let network = json!({"Name":"reuse"}).to_string();
    read_reply(server.request("POST", "/networks/create", &network), 201);

    let (expected, first) = split(&run(&server, &folder_text, "/probe/plant report"));
    assert!(!expected.contains("report failed"), "{expected}");
    // A clean namespace serves the next container.
    let (again, second) = split(&run(&server, &folder_text, "/probe/plant report"));
    assert_eq!(again, expected);
    assert_eq!(cookie(&first), cookie(&second), "{first} / {second}");

    let found = [
        "link", "address", "route", "rule", "qdisc", "ipsec", "nftables", "sysctl", "loopback",
        "timewait",
    ];
    let mut report = String::new();
    for item in found.iter().chain(&["neighbour"]) {
        let script = format!("/probe/plant {item}; /probe/plant report");
        let planted = run(&server, &folder_text, &script);
        let (_, used) = split(&planted);
        let (seen, next) = split(&run(&server, &folder_text, "/probe/plant report"));
        let reused = cookie(&used) == cookie(&next);
        if !planted.contains(&format!("planted {item}")) || planted.contains("not planted") {
            report += &format!("{item}: not planted here: {planted}\n");
            continue;
        }
        if seen != expected || (reused && found.contains(item)) {
            report += &format!("{item}: reused {reused}, next container saw:\n{seen}\n");
        }
    }
    server.shutdown();
    let _ = fs::remove_dir_all(folder);
    let missing = [
        "link", "address", "route", "rule", "qdisc", "sysctl", "loopback", "timewait",
    ];
    for item in missing {
        assert!(
            !report.contains(&format!("{item}: not planted")),
            "{report}"
        );
    }
    assert!(!report.contains("reused"), "{report}");
    println!("{report}");
}
