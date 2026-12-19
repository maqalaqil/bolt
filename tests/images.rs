//! Remove, save, load and measure images. No namespaces, no internet.
use serde_json::{json, Value};
use std::{collections::BTreeSet, fs};

#[path = "common/registry.rs"]
mod registry;
use registry::{noise, tar, Registry, Server, Store};

fn pulled(store: &Store, registry: &Registry, name: &str, data: &[u8]) -> String {
    let base = tar(&[("system", &noise(300_000))]);
    registry.image(name, "1", &[base, tar(&[("own", data)])]);
    let name = format!("{}/{name}:1", registry.host);
    store.ok(&["pull", &name]);
    flat_trees(store);
    name
}

/// Wait until every image with several layers has its flat tree, which a
/// detached process makes after the pull.
fn flat_trees(store: &Store) {
    let images = store.0.join("store/images");
    for _ in 0..300 {
        let lists = fs::read_dir(&images).unwrap().map(|e| e.unwrap().path());
        let mut lists = lists.filter(|p| p.extension().is_some_and(|e| e == "stack"));
        if lists.all(|list| fs::read_to_string(list).unwrap().starts_with("view ")) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!(
        "no flat trees: {:?}",
        fs::read_to_string(store.0.join("store/run/views.log"))
    );
}

/// Every file name below the store, without locks and empty directories.
fn files(store: &Store) -> BTreeSet<String> {
    [
        "images",
        "layers",
        "owners",
        "diffs",
        "tags",
        "blobs/sha256",
    ]
    .iter()
    .filter_map(|part| fs::read_dir(store.0.join("store").join(part)).ok())
    .flatten()
    .map(|entry| entry.unwrap().path().to_str().unwrap().to_owned())
    .collect()
}

fn chunks(reply: &[u8]) -> Vec<u8> {
    let start = reply.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    let (head, mut rest) = reply.split_at(start);
    assert!(
        head.starts_with(b"HTTP/1.1 200 "),
        "{:?}",
        String::from_utf8_lossy(reply)
    );
    let mut data = Vec::new();
    loop {
        let end = rest.windows(2).position(|w| w == b"\r\n").unwrap();
        let size = std::str::from_utf8(&rest[..end]).unwrap();
        let size = usize::from_str_radix(size, 16).unwrap();
        if size == 0 {
            return data;
        }
        data.extend_from_slice(&rest[end + 2..end + 2 + size]);
        rest = &rest[end + 2 + size + 2..];
    }
}

#[test]
fn commands_remove_images_and_everything_only_they_need() {
    let (store, registry) = (Store::new(), Registry::new());
    let one = pulled(&store, &registry, "one", b"1");
    let before = files(&store);
    let two = pulled(&store, &registry, "two", b"2");
    store.ok(&["tag", &two, "copy:1"]);
    assert_eq!(store.ok(&["rmi", "copy:1"]), "Untagged: copy:1\n");
    let removed = store.ok(&["rmi", &two]);
    assert!(
        removed.starts_with(&format!("Untagged: {two}\nDeleted: sha256:")),
        "{removed}"
    );
    assert_eq!(files(&store), before);

    let out = store.run(&["rmi", &two, &one]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8(out.stderr)
        .unwrap()
        .contains("No such image"));
    assert_eq!(files(&store), BTreeSet::new());

    pulled(&store, &registry, "one", b"1");
    assert!(store
        .ok(&["image", "prune"])
        .starts_with("Total reclaimed space: "));
    assert_eq!(files(&store), before);
    let pruned = store.ok(&["image", "prune", "--all"]);
    assert!(pruned.contains("Untagged: "), "{pruned}");
    assert_eq!(files(&store), BTreeSet::new());
    for args in [&["rmi"][..], &["rmi", "-x", "a"], &["image", "prune", "a"]] {
        assert!(store.fails(args).contains("usage: bolt rmi"), "{args:?}");
    }
}

#[test]
fn saved_images_keep_every_digest() {
    let (store, registry, other) = (Store::new(), Registry::new(), Store::new());
    let one = pulled(&store, &registry, "one", b"1");
    let two = pulled(&store, &registry, "two", b"2");
    let file = store.0.join("images.tar");
    let path = file.to_str().unwrap();
    store.ok(&["save", "-o", path, &one, &two]);
    assert_eq!(other.ok(&["load", "-i", path]).lines().count(), 2);
    for name in [&one, &two] {
        assert_eq!(other.inspect(name)["Id"], store.inspect(name)["Id"]);
    }
    // Both images have the same lowest layer, which is stored once.
    assert!(file.metadata().unwrap().len() < 400_000);

    // The other store can send the exact same image back.
    registry
        .content
        .lock()
        .unwrap()
        .paths
        .retain(|path, _| !path.contains("/two/"));
    other.ok(&["push", &two]);
    let third = Store::new();
    third.ok(&["pull", &two]);
    assert_eq!(third.inspect(&two)["Id"], store.inspect(&two)["Id"]);
    let error = store.fails(&["save", "-o", path, "missing"]);
    assert!(error.contains("No such image"), "{error}");
    let history = store.ok(&["history", &one]);
    assert!(history.lines().count() >= 2, "{history}");
}

#[test]
fn clients_load_save_measure_and_remove() {
    let (store, registry) = (Store::new(), Registry::new());
    let one = pulled(&store, &registry, "one", b"1");
    let id = store.inspect(&one)["Id"].as_str().unwrap().to_owned();
    let other = Store::new();
    let (from, to) = (Server::new(&store), Server::new(&other));
    let archive = chunks(&from.send("GET", &format!("/v1.44/images/{one}/get"), "", &[]));
    assert!(archive.len() > 300_000);
    let length = format!("Content-Length: {}\r\n", archive.len());
    let reply = to.send("POST", "/v1.44/images/load?quiet=0", &length, &archive);
    let reply = String::from_utf8(chunks(&reply)).unwrap();
    assert!(reply.contains(&format!("Loaded image: {one}")), "{reply}");
    assert_eq!(other.inspect(&one)["Id"], id);

    // The same with an unknown length and a client that asks first.
    let mut body = format!("{:x}\r\n", archive.len()).into_bytes();
    body.extend_from_slice(&archive);
    body.extend_from_slice(b"\r\n0\r\n\r\n");
    let header = "Transfer-Encoding: chunked\r\nExpect: 100-continue\r\n";
    let reply = to.send("POST", "/images/load", header, &body);
    assert!(reply.starts_with(b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK"));
    let reply = to.send("POST", "/images/load", "Content-Length: 4\r\n", b"nope");
    assert!(
        reply.starts_with(b"HTTP/1.1 500 "),
        "{:?}",
        String::from_utf8_lossy(&reply)
    );

    let (status, steps) = to.json("GET", &format!("/images/{one}/history"));
    assert_eq!((status, &steps[0]["Id"]), (200, &json!(id)));
    let (status, usage) = to.json("GET", "/system/df");
    assert_eq!((status, &usage["Images"][0]["Id"]), (200, &json!(id)));
    assert!(usage["LayersSize"].as_u64().unwrap() >= 300_000);
    assert_eq!(
        to.json("GET", "/system/df?type=volume").1["Images"],
        json!([])
    );

    let (status, error) = to.json("DELETE", "/images/missing:1");
    assert_eq!(
        (status, &error["message"]),
        (404, &json!("No such image: missing:1"))
    );
    assert_eq!(to.json("DELETE", &format!("/images/{one}?foo=1")).0, 400);
    let filter = |text: &str| format!("/images/prune?filters={}", text.replace('"', "%22"));
    let (status, pruned) = to.json("POST", &filter(r#"{"dangling":["true"]}"#));
    assert_eq!((status, &pruned["ImagesDeleted"]), (200, &json!([])));
    let none = r#"{"dangling":["false"],"label":["x"]}"#;
    assert_eq!(to.json("POST", &filter(none)).1["ImagesDeleted"], json!([]));
    assert_eq!(to.json("POST", &filter(r#"{"x":["y"]}"#)).0, 400);
    let (status, removed) = to.json("DELETE", &format!("/images/{one}"));
    let removed: Vec<Value> = serde_json::from_value(removed).unwrap();
    assert_eq!((status, &removed[0]), (200, &json!({"Untagged": one})));
    assert_eq!(removed[1], json!({"Deleted": id}));
    assert_eq!(files(&other), BTreeSet::new());
    // The trees go after the answer, in a process of their own.
    let trash = other.0.join("store/.trash");
    let empty = || fs::read_dir(&trash).map_or(true, |mut dir| dir.next().is_none());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(empty(), "the trash was not emptied");
}
