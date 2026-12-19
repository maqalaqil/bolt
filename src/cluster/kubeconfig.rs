//! Access for kubectl. k3s writes a file for its own machine. Bolt gives the
//! entries a name of their own and adds them to the user's configuration.
use anyhow::{bail, ensure, Context, Result};
use std::{
    env,
    fs::{self, DirBuilder, File},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};
use yaml_serde::{Mapping, Value};

const NAME: &str = "bolt";
/// The lists of a configuration, and the key with the content of an entry.
const LISTS: [(&str, &str); 3] = [
    ("clusters", "cluster"),
    ("contexts", "context"),
    ("users", "user"),
];
const MARK: &str = "bolt-k8s";

/// Rename k3s's generic entries and point them at the published port.
pub(super) fn rewrite(text: &str, port: u16) -> Result<String> {
    let server = "server: https://127.0.0.1:6443";
    ensure!(text.contains(server), "unexpected kubeconfig from k3s");
    let mut out = String::new();
    for line in text.lines() {
        let trimmed = line.trim_start_matches([' ', '-']);
        let start = &line[..line.len() - trimmed.len()];
        let line = match trimmed.split_once(": ") {
            _ if trimmed == server => format!("{start}server: https://127.0.0.1:{port}"),
            Some((key @ ("name" | "cluster" | "user" | "current-context"), "default")) => {
                format!("{start}{key}: {NAME}")
            }
            _ => line.to_owned(),
        };
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}

/// The file that kubectl changes: the first one in KUBECONFIG, or the usual.
fn path() -> Result<PathBuf> {
    let listed = env::var_os("KUBECONFIG").unwrap_or_default();
    let first = env::split_paths(&listed).find(|path| !path.as_os_str().is_empty());
    let home = || Some(PathBuf::from(env::var_os("HOME")?).join(".kube/config"));
    first.or_else(home).context("HOME is not set")
}

fn parse(text: &str) -> Result<Mapping> {
    Ok(match yaml_serde::from_str(text)? {
        Value::Null => Mapping::new(),
        Value::Mapping(entries) => entries,
        _ => bail!("not a kubeconfig"),
    })
}

/// Every list entry can carry extensions, which other programs keep. This one
/// tells our entries from a cluster that the user also named `bolt`.
fn mark() -> Value {
    let pair = |key: &str, value: Value| (Value::from(key), value);
    let version = env!("CARGO_PKG_VERSION");
    let content = Mapping::from_iter([pair("version", version.into())]);
    let entry = [pair("name", MARK.into()), pair("extension", content.into())];
    Value::Sequence(vec![Mapping::from_iter(entry).into()])
}

fn marked(entry: &Value, kind: &str) -> bool {
    let extensions = entry.get(kind).and_then(|inner| inner.get("extensions"));
    extensions
        .and_then(Value::as_sequence)
        .into_iter()
        .flatten()
        .any(|found| found.get("name").and_then(Value::as_str) == Some(MARK))
}

/// Take Bolt's entries out of one list, and leave everybody else's alone.
fn without(config: &mut Mapping, (list, kind): (&str, &str)) -> Result<Vec<Value>> {
    let entries = match config.get(list) {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Sequence(entries)) => entries.clone(),
        Some(_) => bail!("{list} is not a list"),
    };
    let others = entries.into_iter().filter(|entry| !marked(entry, kind));
    Ok(others.collect())
}

/// `select` also makes the cluster kubectl's current one.
fn merge(text: &str, ours: &str, select: bool) -> Result<String> {
    let (mut config, ours) = (parse(text)?, parse(ours)?);
    for (key, value) in [("apiVersion", "v1"), ("kind", "Config")] {
        if !config.contains_key(key) {
            config.insert(key.into(), value.into());
        }
    }
    for (list, kind) in LISTS {
        let mut entries = without(&mut config, (list, kind))?;
        let named = |entry: &Value| entry.get("name").and_then(Value::as_str) == Some(NAME);
        ensure!(
            !entries.iter().any(named),
            "{list} already has an entry named {NAME} that Bolt did not add"
        );
        let new = ours.get(list).and_then(Value::as_sequence);
        for entry in new.context("unexpected kubeconfig from k3s")? {
            let mut entry = entry.clone();
            let inner = entry.get_mut(kind).and_then(Value::as_mapping_mut);
            let inner = inner.context("unexpected kubeconfig from k3s")?;
            inner.insert("extensions".into(), mark());
            entries.push(entry);
        }
        config.insert(list.into(), Value::Sequence(entries));
    }
    if select {
        config.insert("current-context".into(), NAME.into());
    }
    Ok(yaml_serde::to_string(&config)?)
}

struct Removed {
    text: String,
    /// kubectl has no current context any more.
    current: bool,
}

/// None if the file has nothing of ours.
fn remove(text: &str) -> Result<Option<Removed>> {
    let mut config = parse(text)?;
    let mut found = [false; LISTS.len()];
    for (found, (list, kind)) in found.iter_mut().zip(LISTS) {
        let others = without(&mut config, (list, kind))?;
        let before = config.get(list).and_then(Value::as_sequence);
        if before.is_some_and(|before| before.len() != others.len()) {
            *found = true;
            config.insert(list.into(), Value::Sequence(others));
        }
    }
    if found == [false; LISTS.len()] {
        return Ok(None);
    }
    let context = config.get("current-context").and_then(Value::as_str);
    let current = found[1] && context == Some(NAME);
    if current {
        config.insert("current-context".into(), "".into());
    }
    let text = yaml_serde::to_string(&config)?;
    Ok(Some(Removed { text, current }))
}

/// kubectl uses the same file to take turns with other programs.
struct Lock(PathBuf);

impl Lock {
    fn take(path: &Path) -> Result<Self> {
        let mut name = path.as_os_str().to_owned();
        name.push(".lock");
        let name = PathBuf::from(name);
        for _ in 0..100 {
            match File::options().write(true).create_new(true).open(&name) {
                Ok(_) => return Ok(Self(name)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(e.into()),
            }
        }
        bail!(
            "another program is changing it. If none is, remove {}",
            name.display()
        )
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Replace the file in one step and keep it private.
fn store(path: &Path, text: &str) -> Result<()> {
    let folder = path.parent().context("no folder")?;
    let draft = folder.join(format!(".bolt-kubeconfig-{}", std::process::id()));
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&draft)?;
    let written = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&draft, path));
    if written.is_err() {
        let _ = fs::remove_file(&draft);
    }
    Ok(written?)
}

fn read(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// A link stays a link.
fn target(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

fn add(path: &Path, ours: &str, select: bool) -> Result<()> {
    let path = target(path);
    let folder = path.parent().context("no folder")?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    let _lock = Lock::take(&path)?;
    let text = read(&path)?.unwrap_or_default();
    store(&path, &merge(&text, ours, select)?)
}

/// Whether kubectl has no current context any more.
fn take(path: &Path) -> Result<bool> {
    let path = target(path);
    if !path.exists() {
        return Ok(false);
    }
    let _lock = Lock::take(&path)?;
    let Some(removed) = remove(&read(&path)?.unwrap_or_default())? else {
        return Ok(false);
    };
    store(&path, &removed.text)?;
    Ok(removed.current)
}

/// Add the cluster as context `bolt`.
pub(super) fn install(ours: &str, select: bool) -> Result<()> {
    let path = path()?;
    add(&path, ours, select).with_context(|| format!("adding the cluster to {}", path.display()))
}

pub(super) fn uninstall() -> Result<()> {
    let path = path()?;
    let current =
        take(&path).with_context(|| format!("removing the cluster from {}", path.display()))?;
    if current {
        eprintln!("bolt: kubectl used this cluster and has no current context now. Choose one with: kubectl config use-context NAME");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const K3S: &str = "apiVersion: v1\nclusters:\n- cluster:\n    \
        certificate-authority-data: ZGVmYXVsdA==\n    \
        server: https://127.0.0.1:6443\n  name: default\ncontexts:\n- context:\n    \
        cluster: default\n    user: default\n  name: default\n\
        current-context: default\nusers:\n- name: default\n  user:\n    \
        client-key-data: a2V5\n";
    const WORK: &str = "apiVersion: v1\nkind: Config\nclusters:\n- name: work\n  \
        cluster: {server: 'https://work.test', future: [1, 2]}\ncontexts:\n- name: work\n  \
        context: {cluster: work, user: me}\ncurrent-context: work\nusers:\n- name: me\n  \
        user: {token: abc}\npreferences: {colors: true}\nunknown: {kept: yes}\n";

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir = env::temp_dir().join(format!("bolt-kube-{name}-{}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn ours() -> String {
        rewrite(K3S, 28443).unwrap()
    }

    fn current(text: &str) -> Value {
        let config = parse(text).unwrap();
        config.get("current-context").cloned().unwrap_or_default()
    }

    #[test]
    fn entries_name_the_cluster_and_its_published_port() {
        let out = ours();
        assert!(out.contains("    server: https://127.0.0.1:28443\n  name: bolt\n"));
        assert!(out.contains("    cluster: bolt\n    user: bolt\n  name: bolt\n"));
        assert!(out.contains("current-context: bolt\nusers:\n- name: bolt\n  user:\n"));
        assert!(out.contains("ZGVmYXVsdA==") && !out.contains("default"));
        assert!(rewrite("apiVersion: v1", 1).is_err());
    }

    #[test]
    fn other_entries_and_unknown_fields_stay() {
        let both = merge(WORK, &ours(), false).unwrap();
        let config = parse(&both).unwrap();
        for (list, _) in LISTS {
            let entries = config[list].as_sequence().unwrap();
            assert_eq!(entries.len(), 2, "{list}");
            assert_eq!(entries[0], parse(WORK).unwrap()[list][0], "{list}");
        }
        assert_eq!(config["unknown"], parse(WORK).unwrap()["unknown"]);
        // Another start replaces our entries instead of adding more.
        assert_eq!(merge(&both, &ours(), false).unwrap(), both);
        let removed = remove(&both).unwrap().unwrap();
        assert_eq!(parse(&removed.text).unwrap(), parse(WORK).unwrap());
        assert!(!removed.current);
    }

    #[test]
    fn the_current_context_changes_only_on_request() {
        assert_eq!(current(&merge("", &ours(), false).unwrap()), Value::Null);
        assert_eq!(
            current(&merge(WORK, &ours(), false).unwrap()),
            Value::from("work")
        );
        let chosen = merge(WORK, &ours(), true).unwrap();
        assert_eq!(current(&chosen), Value::from("bolt"));
        // A later start without --use does not change it back.
        assert_eq!(
            current(&merge(&chosen, &ours(), false).unwrap()),
            Value::from("bolt")
        );
        let removed = remove(&chosen).unwrap().unwrap();
        assert!(removed.current);
        assert_eq!(current(&removed.text), Value::from(""));
    }

    #[test]
    fn a_cluster_that_the_user_named_bolt_is_safe() {
        let theirs = WORK.replace("work", "bolt");
        let error = merge(&theirs, &ours(), false).unwrap_err().to_string();
        assert!(error.contains("did not add"), "{error}");
        assert!(remove(&theirs).unwrap().is_none());
        assert!(remove(WORK).unwrap().is_none());
    }

    #[test]
    fn a_damaged_file_is_left_alone() {
        let dir = Dir::new("damaged");
        let path = dir.0.join("config");
        for text in ["[]", "clusters: 3", "a: b: c"] {
            fs::write(&path, text).unwrap();
            assert!(add(&path, &ours(), true).is_err(), "{text}");
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
            assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
        }
    }

    #[test]
    fn the_file_stays_linked_and_private() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = Dir::new("linked");
        let (real, link) = (dir.0.join("real"), dir.0.join("config"));
        fs::write(&real, WORK).unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
        symlink("real", &link).unwrap();
        add(&link, &ours(), false).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        let mode = || fs::metadata(&real).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(), 0o600);
        assert!(!take(&link).unwrap());
        assert_eq!(mode(), 0o600);
        let left = fs::read_to_string(&real).unwrap();
        assert_eq!(parse(&left).unwrap(), parse(WORK).unwrap());
        // Neither a draft nor a lock stays behind.
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2);
        let new = dir.0.join("new/config");
        add(&new, &ours(), false).unwrap();
        assert_eq!(
            fs::metadata(&new).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn changes_wait_for_kubectl() {
        let dir = Dir::new("lock");
        let path = dir.0.join("config");
        let held = Lock::take(&path).unwrap();
        let other = thread::spawn({
            let path = path.clone();
            move || add(&path, &ours(), false).unwrap()
        });
        thread::sleep(Duration::from_millis(100));
        assert!(!path.exists());
        drop(held);
        other.join().unwrap();
        assert!(path.exists());
    }
}
