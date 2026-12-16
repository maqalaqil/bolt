//! Push, login and logout with a small registry on loopback.
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    process::{Output, Stdio},
    sync::atomic::Ordering,
};

#[path = "common/registry.rs"]
mod registry;
use registry::{noise, tar, Registry, Store};

fn login(store: &Store, args: &[&str], password: &str) -> Output {
    let mut child = store
        .command(&[&["login", "-u", "me", "--password-stdin"], args].concat())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _ = writeln!(child.stdin.take().unwrap(), "{password}");
    child.wait_with_output().unwrap()
}

#[test]
fn a_pulled_image_moves_to_another_registry_unchanged() {
    let (store, from, to) = (Store::new(), Registry::new(), Registry::new());
    let empty = tar(&[]);
    from.image(
        "app",
        "1",
        &[
            tar(&[("data", &noise(600_000))]),
            empty.clone(),
            tar(&[("b", b"2")]),
            empty,
        ],
    );
    let (source, target) = (
        format!("{}/app:1", from.host),
        format!("{}/team/copy:v2", to.host),
    );
    store.ok(&["pull", &source]);
    store.ok(&["tag", &source, &target]);
    // Servers have bad moments.
    to.content.lock().unwrap().busy = 2;
    let pushed = store.ok(&["push", &target]);
    let digest = pushed.trim().strip_prefix(&format!("{target} ")).unwrap();
    let (original, copy) = {
        let (a, b) = (from.content.lock().unwrap(), to.content.lock().unwrap());
        (
            a.paths["/v2/app/manifests/native"].clone(),
            b.paths["/v2/team/copy/manifests/v2"].clone(),
        )
    };
    assert_eq!(original, copy);
    assert!(to
        .content
        .lock()
        .unwrap()
        .paths
        .contains_key(&format!("/v2/team/copy/manifests/{digest}")));

    // Everything is there already, so only the manifest is sent again. The
    // plain HTTP address is found once, not on every parallel connection.
    to.log();
    to.handshakes.store(0, Ordering::Relaxed);
    store.ok(&["push", &target]);
    assert_eq!(to.handshakes.load(Ordering::Relaxed), 1);
    let sent: Vec<_> = to
        .log()
        .into_iter()
        .filter(|line| !line.starts_with("HEAD "))
        .collect();
    assert_eq!(sent, ["PUT /v2/team/copy/manifests/v2 "]);

    // The copy is a complete image for somebody else.
    let other = Store::new();
    other.ok(&["pull", &target, "copy"]);
    let layers = other.layers("copy");
    let data = fs::read(layers.last().unwrap().join("data")).unwrap();
    assert_eq!(data, noise(600_000));
    assert_eq!(other.inspect("copy")["Id"], store.inspect(&source)["Id"]);
}

#[test]
fn a_push_waits_for_a_busy_registry_but_a_login_does_not() {
    let (store, from, to) = (Store::new(), Registry::new(), Registry::new());
    from.image("app", "1", &[tar(&[("a", b"b")])]);
    let source = format!("{}/app:1", from.host);
    let target = format!("{}/app:1", to.host);
    store.ok(&["pull", &source, &target]);
    to.refuse("/uploads/", 2, "429 Too Many Requests", "");
    store.ok(&["push", &target]);
    to.refuse(
        "/manifests/",
        9,
        "429 Too Many Requests",
        "Retry-After: 7200\r\n",
    );
    to.log();
    let error = store.fails(&["push", &target]);
    assert!(error.contains("Try again in 2 hours"), "{error}");
    let puts = to.log().iter().filter(|l| l.starts_with("PUT ")).count();
    assert_eq!(puts, 1);

    to.refuse("/v2/", 9, "429 Too Many Requests", "");
    let out = login(&store, &[&to.host], "secret");
    assert_eq!(out.status.code(), Some(125));
    let error = String::from_utf8(out.stderr).unwrap();
    assert!(error.contains("HTTP 429"), "{error}");
    assert_eq!(to.log().len(), 1);
}

#[test]
fn login_checks_saves_and_forgets_credentials() {
    let (store, registry) = (Store::new(), Registry::new());
    registry.image("private", "1", &[tar(&[("a", b"b")])]);
    registry.content.lock().unwrap().password = Some("secret");
    let name = format!("{}/private:1", registry.host);
    let path = store.0.join("home/.docker/config.json");

    let out = login(&store, &[&registry.host], "wrong");
    assert_eq!(out.status.code(), Some(125));
    let error = String::from_utf8(out.stderr).unwrap();
    assert!(error.contains("incorrect username or password"), "{error}");
    assert!(!path.exists());

    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, json!({"currentContext": "mine"}).to_string()).unwrap();
    let address = format!("http://{}/v2/", registry.host);
    let out = login(&store, &[&address], "secret");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"Login Succeeded\n");
    assert!(!String::from_utf8(out.stderr).unwrap().contains("secret"));
    let config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(config["currentContext"], "mine");
    assert_eq!(config["auths"][&registry.host]["auth"], "bWU6c2VjcmV0");
    let mode = path.metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    store.ok(&["pull", &name]);

    let removed = store.ok(&["logout", &registry.host]);
    assert!(removed.starts_with("Removed"), "{removed}");
    let error = store.fails(&["push", &name]);
    assert!(error.contains("authentication required"), "{error}");
    assert!(store
        .ok(&["logout", &registry.host])
        .starts_with("Not logged in"));
}

#[test]
fn credential_helpers_keep_the_password() {
    let (store, registry) = (Store::new(), Registry::new());
    registry.content.lock().unwrap().password = Some("secret");
    let bin = store.0.join("bin");
    fs::create_dir(&bin).unwrap();
    let helper = bin.join("docker-credential-test");
    fs::write(
        &helper,
        "#!/bin/sh\nf=\"$HOME/vault\"\ncase \"$1\" in\nstore) cat > \"$f\" ;;\n\
         get) cat > /dev/null; [ -e \"$f\" ] && cat \"$f\" || { echo credentials not found; exit 1; } ;;\n\
         erase) cat > /dev/null; rm \"$f\" ;;\nesac\n",
    )
    .unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
    let path = store.0.join("home/.docker/config.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let config = json!({"credsStore": "test"}).to_string();
    fs::write(&path, &config).unwrap();
    let run = |args: &[&str], input: &str| {
        let mut child = store
            .command(args)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let host = registry.host.as_str();
    run(&["login", "-u", "me", "--password-stdin", host], "secret");
    let saved: Value =
        serde_json::from_slice(&fs::read(store.0.join("home/vault")).unwrap()).unwrap();
    assert_eq!(saved["ServerURL"], host);
    assert_eq!(saved["Secret"], "secret");
    assert_eq!(fs::read_to_string(&path).unwrap(), config);
    assert!(run(&["logout", host], "").starts_with("Removed"));
    assert!(!store.0.join("home/vault").exists());
    assert!(run(&["logout", host], "").starts_with("Not logged in"));
}

#[test]
fn refused_pushes_say_why() {
    let store = Store::new();
    for (args, message) in [
        (&["push"][..], "usage: bolt push"),
        (&["push", "--all-tags", "x"], "usage: bolt push"),
        (&["push", "localhost:1/missing:1"], "does not exist locally"),
        (&["login", "-u"], "usage: bolt login"),
        (&["logout", "a", "b"], "usage: bolt logout"),
    ] {
        let error = store.fails(args);
        assert!(error.contains(message), "{args:?}: {error}");
    }
}

#[test]
fn an_imported_image_can_be_pushed() {
    let (store, registry) = (Store::new(), Registry::new());
    let root = tar(&[
        ("bin/x", b"program"),
        ("dev/x", b""),
        ("proc/x", b""),
        ("tmp/x", b""),
    ]);
    let archive = store.0.join("root.tar");
    fs::write(&archive, root).unwrap();
    let name = format!("{}/made:1", registry.host);
    store.ok(&["import", &name, archive.to_str().unwrap()]);
    store.ok(&["push", &name]);
    let other = Store::new();
    other.ok(&["pull", &name]);
    assert_eq!(
        fs::read(other.root(&name).join("bin/x")).unwrap(),
        b"program"
    );

    // An unchanged layer is not packed again for the same registry.
    registry.log();
    store.ok(&["push", &name]);
    let sent = registry.log();
    assert!(
        sent.iter().all(|line| !line.starts_with("PATCH ")),
        "{sent:?}"
    );
    // Another registry gets the same file.
    let second = Registry::new();
    let copy = format!("{}/made:1", second.host);
    store.ok(&["tag", &name, &copy]);
    store.ok(&["push", &copy]);
    let manifest = |registry: &Registry| {
        registry.content.lock().unwrap().paths["/v2/made/manifests/1"].clone()
    };
    assert_eq!(manifest(&registry), manifest(&second));
}

#[test]
fn plain_layers_of_an_archive_are_pushed_compressed() {
    let (store, registry) = (Store::new(), Registry::new());
    let (data, empty) = (tar(&[("text", &[b'a'; 400_000])]), tar(&[]));
    registry.image("app", "1", &[data, empty.clone(), empty]);
    let name = format!("{}/app:1", registry.host);
    store.ok(&["pull", &name]);
    let id = store.inspect(&name)["Id"].clone();
    let file = store.0.join("app.tar");
    store.ok(&["save", "-o", file.to_str().unwrap(), &name]);
    let (other, target) = (Store::new(), Registry::new());
    other.ok(&["load", "-i", file.to_str().unwrap()]);
    let copy = format!("{}/copy:1", target.host);
    other.ok(&["tag", &name, &copy]);
    other.ok(&["push", &copy]);
    let manifest = target.content.lock().unwrap().paths["/v2/copy/manifests/1"].clone();
    let manifest: Value = serde_json::from_slice(&manifest.1).unwrap();
    let layers = manifest["layers"].as_array().unwrap();
    assert_eq!(layers.len(), 3);
    assert!(layers[0]["size"].as_u64().unwrap() < 10_000);
    assert_eq!(layers[1], layers[2]);
    let third = Store::new();
    third.ok(&["pull", &copy]);
    assert_eq!(third.inspect(&copy)["Id"], id);
}
